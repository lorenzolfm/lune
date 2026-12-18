mod budget;
mod worker;

use std::fmt::Write as _;
use std::fs::{self, File};
use std::num::NonZeroU32;
use std::path::Path;
use std::time::SystemTime;

use lune_domain::projects::Dir;
use lune_protocol::github::{GitHubIssuePage, IssueNumber, NameWithOwner};
use rustix::fs::{Mode, OFlags};
use serde::{Deserialize, Serialize};

use super::config::{self, QueueLimits};
use super::store::{read_private_file, write_private_atomic};
use super::tz::{self, LocalDate, LocalDateTime};
use crate::journal::{self, Kind, Noted};
use crate::{links, projects};

pub(crate) use worker::follow;

const FILE: &str = "ship-queue.json";
const ORDERS_MAX: usize = 128;
const BYTES_MAX: usize = 1024 * 1024;

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct Order {
    repo: String,
    issue: String,
    night: LocalDate,
    state: State,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case", deny_unknown_fields)]
enum State {
    Queued,
    Held { why: String, prepared: Option<u64> },
    Starting,
    Left(String),
}

impl Order {
    fn note(&self, action: &str, detail: &str) -> Noted {
        Noted::of(Kind::TalkQueue)
            .issue(&self.issue)
            .worktree(&self.repo)
            .action(action)
            .detail(detail)
    }

    fn prepared(&self) -> Option<u64> {
        match self.state {
            State::Held { prepared, .. } => prepared,
            _ => None,
        }
    }
}

fn limits() -> Result<QueueLimits, String> {
    let config = config::load();
    if let Some(warning) = config.warnings.first() {
        return Err(format!("check Talk settings before shipping: {warning}"));
    }
    Ok(config.queue)
}

fn night(now: LocalDateTime, limits: QueueLimits) -> LocalDate {
    if now.time < limits.until.time() {
        LocalDate::from_days_since_epoch(now.date.days_since_epoch() - 1)
    } else {
        now.date
    }
}

fn open(now: LocalDateTime, limits: QueueLimits) -> bool {
    now.time >= limits.from.time() || now.time < limits.until.time()
}

fn origin(repo: &Dir) -> Result<NameWithOwner, String> {
    let remotes = links::remotes(repo)?.unwrap_or_default();
    let mut urls = remotes
        .lines()
        .filter_map(|line| line.strip_prefix("remote.origin.url "));
    let url = urls.next().ok_or_else(|| format!("{repo} has no origin"))?;
    if urls.next().is_some() {
        return Err(format!("{repo} has more than one origin URL"));
    }
    links::github_repository_of(url, links::ssh_host)
        .ok_or_else(|| format!("{repo} needs a github.com origin"))
}

fn read(root: &Path) -> Result<Vec<Order>, String> {
    let Some(bytes) = read_private_file(&root.join(FILE), BYTES_MAX)? else {
        return Ok(Vec::new());
    };
    let orders: Vec<Order> =
        serde_json::from_slice(&bytes).map_err(|error| format!("{FILE}: {error}"))?;
    if orders.len() > ORDERS_MAX {
        return Err(format!("{FILE} exceeds {ORDERS_MAX} orders"));
    }
    for order in &orders {
        Dir::parse(&order.repo)?;
        if !GitHubIssuePage::parse(&order.issue)?.is_on_github() {
            return Err(format!("{FILE} contains a non-GitHub issue"));
        }
    }
    Ok(orders)
}

fn edit<T>(
    root: &Path,
    change: impl FnOnce(&mut Vec<Order>) -> Result<T, String>,
) -> Result<T, String> {
    fs::create_dir_all(root).map_err(|e| e.to_string())?;
    let flags =
        OFlags::CREATE | OFlags::RDWR | OFlags::NOFOLLOW | OFlags::CLOEXEC | OFlags::NONBLOCK;
    let lock = File::from(
        rustix::fs::open(root.join("ship-queue.lock"), flags, Mode::RUSR | Mode::WUSR)
            .map_err(|e| e.to_string())?,
    );
    lock.lock().map_err(|error| error.to_string())?;
    let before = read(root)?;
    let mut orders = before.clone();
    let changed = change(&mut orders)?;
    if before != orders {
        let bytes = serde_json::to_vec(&orders).map_err(|error| error.to_string())?;
        if orders.len() > ORDERS_MAX || bytes.len() > BYTES_MAX {
            return Err(format!("Talk's queue is full (up to {ORDERS_MAX} orders)"));
        }
        write_private_atomic(&root.join(FILE), &bytes)?;
    }
    Ok(changed)
}

pub fn add(repo: &str, numbers: &[NonZeroU32]) -> Result<String, String> {
    let repo = projects::found(repo)?;
    let remote = origin(&repo)?;
    let limits = limits()?;
    let night = night(tz::local_now(SystemTime::now()), limits);
    let root = super::folder()?;
    let added = edit(&root, |orders| {
        let mut added = Vec::new();
        for &number in numbers {
            let issue = GitHubIssuePage::on_github(remote.clone(), IssueNumber::new(number));
            if let Some(index) = orders
                .iter()
                .position(|o| o.issue.eq_ignore_ascii_case(issue.url()))
            {
                if !matches!(orders[index].state, State::Left(_)) {
                    continue;
                }
                orders.remove(index);
            }
            let order = Order {
                repo: repo.to_string(),
                issue: issue.url().to_owned(),
                night,
                state: State::Queued,
            };
            added.push(order.note("queued", "ship tonight"));
            orders.push(order);
        }
        Ok(added)
    })?;
    record(added);
    list()
}

pub fn remove(url: &str) -> Result<String, String> {
    let note = edit(&super::folder()?, |orders| {
        let index = orders
            .iter()
            .position(|o| o.issue.eq_ignore_ascii_case(url))
            .ok_or_else(|| format!("{url} isn't in the queue"))?;
        if orders[index].state == State::Starting {
            return Err(format!("{url} is already starting"));
        }
        Ok(orders
            .remove(index)
            .note("removed", "removed from Talk's queue"))
    })?;
    record(vec![note]);
    list()
}

fn record(events: Vec<Noted>) {
    for event in events {
        if let Err(why) = journal::note_by_lune(event) {
            eprintln!("lune: queue saved, but journal unavailable: {why}");
        }
    }
}

pub fn list() -> Result<String, String> {
    let orders = read(&super::folder()?)?;
    let mut text = match limits() {
        Ok(limits) => format!(
            "Overnight queue, {}–{} local, {} GiB floor, {}% minimum per window",
            limits.from, limits.until, limits.free_gib, limits.min_percent
        ),
        Err(why) => format!("Overnight queue stopped: {why}"),
    };
    if orders.is_empty() {
        text.push_str("\nempty");
    }
    for order in orders {
        let day = order.night;
        let state = match order.state {
            State::Queued => "queued".to_owned(),
            State::Held { why, .. } => format!("held: {why}"),
            State::Starting => "starting".to_owned(),
            State::Left(why) => format!("needs you: {why}"),
        };
        write!(
            text,
            "\n{:04}-{:02}-{:02} {} {} ({})",
            day.year(),
            day.month(),
            day.day(),
            order.issue,
            state,
            order.repo
        )
        .expect("writing a String");
    }
    Ok(text)
}

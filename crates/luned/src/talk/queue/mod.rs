mod budget;
mod worker;

use std::collections::BTreeSet;
use std::fmt::Write as _;
use std::fs::{self, File};
use std::num::{NonZeroU32, NonZeroU64};
use std::path::Path;
use std::time::SystemTime;

use lune_domain::flows::{GitOid, checkout_folder, git_oid, overnight_issue, worktree_id};
use lune_domain::projects::{Dir, WorktreeId};
use lune_protocol::github::{GitHubIssuePage, IssueNumber, NameWithOwner};
use rustix::fs::{Mode, OFlags};
use serde::{Deserialize, Serialize};

use super::config::{self, QueueLimits};
use super::store::{read_private_file, write_private_atomic};
use super::tz::{self, LocalDate, LocalDateTime};
use crate::journal::{self, Kind, Noted};
use crate::{git, links, projects};

pub use worker::Admission;
pub(crate) use worker::follow;

const FILE: &str = "ship-queue.json";
const ORDERS_MAX: usize = 128;
const BYTES_MAX: usize = 1024 * 1024;

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct Order {
    #[serde(with = "checkout_folder")]
    repo: Dir,
    #[serde(with = "overnight_issue")]
    issue: GitHubIssuePage,
    night: LocalDate,
    state: State,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case", deny_unknown_fields)]
enum State {
    Queued,
    Held {
        why: String,
        prepared: Option<Prepared>,
    },
    Starting,
    Left(String),
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(untagged, deny_unknown_fields)]
enum Prepared {
    Checkout {
        #[serde(with = "worktree_id")]
        worktree: WorktreeId,
        #[serde(with = "git_oid")]
        head: GitOid,
    },
    Legacy(NonZeroU64),
}

impl Order {
    fn note(&self, action: &str, detail: &str) -> Noted {
        Noted::of(Kind::TalkQueue)
            .issue(self.issue.url())
            .worktree(self.repo.as_str())
            .action(action)
            .detail(detail)
    }

    fn prepared(&self) -> Option<Prepared> {
        match &self.state {
            State::Held { prepared, .. } => prepared.clone(),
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
    let urls = git::says(
        repo,
        "config",
        &["--null", "--get-all"],
        &["remote.origin.url"],
    )?;
    let Some(url) = urls.strip_suffix('\0') else {
        return Err(format!("{repo} has no origin"));
    };
    if url.contains(['\0', '\r', '\n']) {
        return Err(format!("{repo} needs exactly one origin URL"));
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
    validate(&orders)?;
    Ok(orders)
}

fn validate(orders: &[Order]) -> Result<(), String> {
    if orders.len() > ORDERS_MAX {
        return Err(format!("{FILE} exceeds {ORDERS_MAX} orders"));
    }
    let mut issues = BTreeSet::new();
    for order in orders {
        if !issues.insert(order.issue.url().to_ascii_lowercase()) {
            return Err(format!(
                "{FILE} contains duplicate orders for {}",
                order.issue.url()
            ));
        }
    }
    Ok(())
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
        validate(&orders)?;
        let bytes = serde_json::to_vec(&orders).map_err(|error| error.to_string())?;
        if bytes.len() > BYTES_MAX {
            return Err(format!("Talk's queue is full (up to {ORDERS_MAX} orders)"));
        }
        write_private_atomic(&root.join(FILE), &bytes)?;
    }
    Ok(changed)
}

pub fn add(repo: &str, numbers: &[NonZeroU32]) -> Result<String, String> {
    if numbers.is_empty() || numbers.len() > ORDERS_MAX {
        return Err(format!("supply 1..={ORDERS_MAX} issue numbers"));
    }
    let repo = projects::found(repo)?;
    links::overnight_clone(&repo)?;
    let remote = origin(&repo)?;
    let limits = limits()?;
    let night = night(tz::local_now(SystemTime::now()), limits);
    let root = super::folder()?;
    let added = edit(&root, |orders| {
        let mut added = Vec::new();
        for &number in numbers {
            let issue = GitHubIssuePage::on_github(remote.clone(), IssueNumber::new(number));
            if let Some(index) = orders.iter().position(|o| o.issue == issue) {
                if !matches!(orders[index].state, State::Left(_)) {
                    continue;
                }
                orders.remove(index);
            }
            if orders.len() == ORDERS_MAX {
                return Err(format!("Talk's queue is full (up to {ORDERS_MAX} orders)"));
            }
            let order = Order {
                repo: repo.clone(),
                issue,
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
    let issue = GitHubIssuePage::parse(url)?;
    let note = edit(&super::folder()?, |orders| {
        let index = orders
            .iter()
            .position(|o| o.issue == issue)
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
            order.issue.url(),
            state,
            order.repo
        )
        .expect("writing a String");
    }
    Ok(text)
}

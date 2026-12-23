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
use super::tz::{self, LocalDate, LocalDateTime};
use crate::journal::{self, Kind, Noted};
use crate::state::{self, PrivateFileSpec, WriteDurability};
use crate::{git, links, projects};

pub(crate) use budget::ClaudeUsageCache;
pub use worker::Admission;
pub(crate) use worker::follow;

pub const PER_BUILD_RESERVATION_GIB: u32 = budget::PER_BUILD_GIB;

const FILE: &str = "ship-queue.json";
const ORDERS_MAX: usize = 128;
const BYTES_MAX: usize = 1024 * 1024;
const QUEUE_FILE_SPEC: PrivateFileSpec = PrivateFileSpec::new("talk queue", ".talk", BYTES_MAX);

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum OvernightOrderState {
    Queued,
    Held(String),
    Starting,
    Left(String),
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct OvernightOrderInfo {
    pub repo: Dir,
    pub issue: GitHubIssuePage,
    pub night: LocalDate,
    pub state: OvernightOrderState,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct OvernightQueueSnapshot {
    pub orders: Vec<OvernightOrderInfo>,
    pub limits: Result<QueueLimits, String>,
    pub notices: Vec<String>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
struct AddOutcome {
    added: Vec<GitHubIssuePage>,
    skipped: Vec<GitHubIssuePage>,
}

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

    fn info(&self) -> OvernightOrderInfo {
        let state = match &self.state {
            State::Queued => OvernightOrderState::Queued,
            State::Held { why, .. } => OvernightOrderState::Held(why.clone()),
            State::Starting => OvernightOrderState::Starting,
            State::Left(why) => OvernightOrderState::Left(why.clone()),
        };
        OvernightOrderInfo {
            repo: self.repo.clone(),
            issue: self.issue.clone(),
            night: self.night,
            state,
        }
    }
}

fn limits_from(config: &config::TalkConfig) -> Result<QueueLimits, String> {
    if let Some(warning) = config.queue_warnings.first() {
        return Err(format!("check Talk settings before shipping: {warning}"));
    }
    Ok(config.queue)
}

fn limits() -> Result<QueueLimits, String> {
    limits_from(&config::load())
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

fn parse_main_worktree(porcelain: &str) -> Option<&str> {
    let mut worktrees = porcelain
        .split("\0\0")
        .map(|entry| entry.split('\0'))
        .filter_map(|fields| {
            let path = fields
                .clone()
                .find_map(|field| field.strip_prefix("worktree "))?;
            Some((path, fields))
        });
    let (main, mut fields) = worktrees.next()?;
    if !fields.any(|field| field == "bare") {
        return Some(main);
    }
    let mut first = None;
    for (path, mut fields) in worktrees {
        if fields
            .clone()
            .any(|field| field.split(' ').next() == Some("prunable"))
        {
            continue;
        }
        if fields
            .any(|field| matches!(field, "branch refs/heads/main" | "branch refs/heads/master"))
        {
            return Some(path);
        }
        first = first.or(Some(path));
    }
    first
}

fn main_worktree_in(dir: &Dir) -> Result<Dir, String> {
    let top = git::says(dir, "rev-parse", &["--show-toplevel"], &[] as &[&str])
        .map_err(|_| format!("{dir} is not inside a Git repository"))?;
    let top = top.trim_end_matches(['\r', '\n']);
    let top = projects::found(top)?;
    if let Ok(listed) = git::says(
        &top,
        "worktree",
        &["list", "--porcelain", "-z"],
        &[] as &[&str],
    ) && let Some(main) = parse_main_worktree(&listed)
        && let Ok(found) = projects::found(main)
    {
        return Ok(found);
    }
    Ok(top)
}

fn current_repo() -> Result<Dir, String> {
    let cwd = std::env::current_dir()
        .map_err(|error| format!("cannot read current directory: {error}"))?;
    let cwd = cwd
        .to_str()
        .ok_or_else(|| format!("{} is not UTF-8", cwd.display()))?;
    main_worktree_in(&projects::found(cwd)?)
}

fn read(root: &Path) -> Result<Vec<Order>, String> {
    let Some(bytes) = state::read_private_in_standard_dir(&root.join(FILE), QUEUE_FILE_SPEC)?
    else {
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
        let path = root.join(FILE);
        state::write_private_in_standard_dir(
            &path,
            &bytes,
            QUEUE_FILE_SPEC,
            WriteDurability::Durable,
        )
        .map_err(|error| format!("{}: {error}", path.display()))?;
    }
    Ok(changed)
}

fn add_in(
    root: &Path,
    repo: &Dir,
    remote: &NameWithOwner,
    night: LocalDate,
    numbers: &[NonZeroU32],
) -> Result<(AddOutcome, Vec<Noted>), String> {
    edit(root, |orders| {
        let mut added = Vec::new();
        let mut skipped = Vec::new();
        let mut notes = Vec::new();
        for &number in numbers {
            let issue = GitHubIssuePage::on_github(remote.clone(), IssueNumber::new(number));
            if let Some(index) = orders.iter().position(|o| o.issue == issue) {
                if !matches!(orders[index].state, State::Left(_)) {
                    if !added.contains(&issue) && !skipped.contains(&issue) {
                        skipped.push(issue);
                    }
                    continue;
                }
                orders.remove(index);
            }
            if orders.len() == ORDERS_MAX {
                return Err(format!("Talk's queue is full (up to {ORDERS_MAX} orders)"));
            }
            let order = Order {
                repo: repo.clone(),
                issue: issue.clone(),
                night,
                state: State::Queued,
            };
            notes.push(order.note("queued", "ship tonight"));
            added.push(issue);
            orders.push(order);
        }
        Ok((AddOutcome { added, skipped }, notes))
    })
}

fn add_orders(repo: &str, numbers: &[NonZeroU32]) -> Result<AddOutcome, String> {
    if numbers.is_empty() || numbers.len() > ORDERS_MAX {
        return Err(format!("supply 1..={ORDERS_MAX} issue numbers"));
    }
    let repo = projects::found(repo)?;
    links::overnight_clone(&repo)?;
    let remote = origin(&repo)?;
    let limits = limits()?;
    let night = night(tz::local_now(SystemTime::now()), limits);
    let root = super::folder()?;
    let (outcome, notes) = add_in(&root, &repo, &remote, night, numbers)?;
    record(notes);
    Ok(outcome)
}

fn numbered(issues: &[GitHubIssuePage]) -> String {
    let numbers: Vec<String> = issues
        .iter()
        .map(|issue| format!("#{}", issue.number().get()))
        .collect();
    numbers.join(", ")
}

pub fn add(repo: Option<&str>, numbers: &[NonZeroU32]) -> Result<String, String> {
    let current;
    let repo = if let Some(repo) = repo {
        repo
    } else {
        current = current_repo().map_err(|why| format!("{why}; pass --repo <WORKTREE>"))?;
        current.as_str()
    };
    let outcome = add_orders(repo, numbers)?;
    let mut prefix = String::new();
    if !outcome.added.is_empty() {
        writeln!(prefix, "Queued: {}", numbered(&outcome.added)).expect("writing a String");
    }
    if !outcome.skipped.is_empty() {
        writeln!(
            prefix,
            "Already queued (skipped): {}",
            numbered(&outcome.skipped)
        )
        .expect("writing a String");
    }
    let listed = list()?;
    Ok(format!("{prefix}{listed}"))
}

fn parse_target(
    raw: &str,
    default_origin: &mut Option<Result<NameWithOwner, String>>,
) -> Result<GitHubIssuePage, String> {
    let trimmed = raw.trim();
    let number_part = trimmed.strip_prefix('#').unwrap_or(trimmed);
    if let Ok(number) = number_part.parse::<NonZeroU32>() {
        let remote = default_origin
            .get_or_insert_with(|| current_repo().and_then(|dir| origin(&dir)))
            .clone()
            .map_err(|why| format!("{why}; pass the URL of issue {number}"))?;
        return Ok(GitHubIssuePage::on_github(remote, IssueNumber::new(number)));
    }
    GitHubIssuePage::parse(trimmed)
}

fn remove_in(
    root: &Path,
    issues: &[GitHubIssuePage],
) -> Result<(Vec<GitHubIssuePage>, Vec<Noted>), String> {
    if issues.is_empty() || issues.len() > ORDERS_MAX {
        return Err(format!("supply 1..={ORDERS_MAX} issues to remove"));
    }
    let mut unique = Vec::with_capacity(issues.len());
    for issue in issues {
        if !unique.contains(issue) {
            unique.push(issue.clone());
        }
    }
    edit(root, |orders| {
        for issue in &unique {
            let Some(order) = orders.iter().find(|o| o.issue == *issue) else {
                return Err(format!("{} isn't in the queue", issue.url()));
            };
            if order.state == State::Starting {
                return Err(format!("{} is already starting", issue.url()));
            }
        }
        let mut removed = Vec::with_capacity(unique.len());
        let mut notes = Vec::with_capacity(unique.len());
        for issue in unique {
            let index = orders
                .iter()
                .position(|o| o.issue == issue)
                .expect("validated order is present");
            let order = orders.remove(index);
            notes.push(order.note("removed", "removed from Talk's queue"));
            removed.push(order.issue);
        }
        Ok((removed, notes))
    })
}

pub fn remove_urls(urls: &[String]) -> Result<Vec<GitHubIssuePage>, String> {
    if urls.is_empty() || urls.len() > ORDERS_MAX {
        return Err(format!("supply 1..={ORDERS_MAX} issues to remove"));
    }
    let mut parsed = Vec::with_capacity(urls.len());
    for url in urls {
        parsed.push(GitHubIssuePage::parse(url.trim())?);
    }
    let (removed, notes) = remove_in(&super::folder()?, &parsed)?;
    record(notes);
    Ok(removed)
}

pub fn remove(targets: &[String]) -> Result<String, String> {
    if targets.is_empty() || targets.len() > ORDERS_MAX {
        return Err(format!("supply 1..={ORDERS_MAX} issues to remove"));
    }
    let mut default_origin = None;
    let mut parsed = Vec::with_capacity(targets.len());
    for target in targets {
        parsed.push(parse_target(target, &mut default_origin)?);
    }
    let (_, notes) = remove_in(&super::folder()?, &parsed)?;
    record(notes);
    list()
}

fn prune_in(root: &Path) -> Result<(u32, Vec<Noted>), String> {
    edit(root, |orders| {
        let mut notes = Vec::new();
        orders.retain(|order| {
            if matches!(order.state, State::Left(_)) {
                notes.push(order.note("pruned", "cleared from Talk's queue"));
                false
            } else {
                true
            }
        });
        let count = u32::try_from(notes.len()).expect("ORDERS_MAX fits u32");
        Ok((count, notes))
    })
}

pub fn prune_left() -> Result<u32, String> {
    let (count, notes) = prune_in(&super::folder()?)?;
    record(notes);
    Ok(count)
}

pub fn prune() -> Result<String, String> {
    let count = prune_left()?;
    let summary = match count {
        0 => "No order needs you\n".to_owned(),
        1 => "Cleared 1 order that needed you\n".to_owned(),
        n => format!("Cleared {n} orders that needed you\n"),
    };
    let listed = list()?;
    Ok(format!("{summary}{listed}"))
}

fn record(events: Vec<Noted>) {
    for event in events {
        if let Err(why) = journal::note_by_lune(event) {
            eprintln!("lune: queue saved, but journal unavailable: {why}");
        }
    }
}

pub fn snapshot() -> Result<OvernightQueueSnapshot, String> {
    let orders = read(&super::folder()?)?;
    let config = config::load();
    Ok(OvernightQueueSnapshot {
        orders: orders.iter().map(Order::info).collect(),
        limits: limits_from(&config),
        notices: config.general_warnings,
    })
}

fn format_snapshot(snapshot: &OvernightQueueSnapshot) -> String {
    let mut text = match &snapshot.limits {
        Ok(limits) => format!(
            "Overnight queue, {}–{} local, {} GiB floor (+{} GiB/build), {}% minimum per window",
            limits.from,
            limits.until,
            limits.free_gib,
            PER_BUILD_RESERVATION_GIB,
            limits.min_percent
        ),
        Err(why) => format!("Overnight queue stopped: {why}"),
    };
    for notice in &snapshot.notices {
        write!(text, "\nnotice: {notice}").expect("writing a String");
    }
    if snapshot.orders.is_empty() {
        text.push_str("\nempty");
    }
    for order in &snapshot.orders {
        let day = order.night;
        let state = match &order.state {
            OvernightOrderState::Queued => "queued".to_owned(),
            OvernightOrderState::Held(why) => format!("held: {why}"),
            OvernightOrderState::Starting => "starting".to_owned(),
            OvernightOrderState::Left(why) => format!("needs you: {why}"),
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
    text
}

pub fn list() -> Result<String, String> {
    Ok(format_snapshot(&snapshot()?))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn remote() -> NameWithOwner {
        NameWithOwner::parse("o", "r").unwrap()
    }

    fn issue(number: u32) -> GitHubIssuePage {
        GitHubIssuePage::on_github(remote(), IssueNumber::of(number).unwrap())
    }

    fn num(number: u32) -> NonZeroU32 {
        NonZeroU32::new(number).unwrap()
    }

    #[test]
    fn limits_from_ignores_unrelated_talk_warnings_and_surfaces_them_as_notices() {
        let config = config::parse_toml("[talk]\nbrief_at = \"bad\"\nunknown = 1\n");
        assert!(limits_from(&config).is_ok());
        assert_eq!(config.general_warnings.len(), 2);

        let bad_queue = config::parse_toml("[talk]\nqueue_from = \"99:00\"\n");
        assert!(limits_from(&bad_queue).is_err());
    }

    #[test]
    fn the_main_worktree_is_git_s_own_and_in_a_bare_clone_the_one_on_main() {
        let git_clone = "worktree /c/repo\0HEAD abc\0branch refs/heads/feat\0\0worktree /c/linked\0HEAD def\0branch refs/heads/main\0\0";
        assert_eq!(parse_main_worktree(git_clone), Some("/c/repo"));

        let bare = "worktree /c/.bare\0bare\0\0";
        let gone = "worktree /c/gone\0HEAD abc\0branch refs/heads/main\0prunable gone\0\0";
        let feat = "worktree /c/feat\0HEAD abc\0branch refs/heads/feat\0\0";
        let main = "worktree /c/main\0HEAD abc\0branch refs/heads/main\0\0";
        let found = |entries: &[&str]| parse_main_worktree(&entries.concat()).map(str::to_owned);
        assert_eq!(found(&[bare, gone, feat, main]), Some("/c/main".to_owned()));
        assert_eq!(found(&[bare, gone, feat]), Some("/c/feat".to_owned()));
        assert_eq!(found(&[bare]), None);
        assert_eq!(found(&["HEAD abc\0"]), None);
    }

    #[test]
    fn add_in_reports_duplicates_and_remove_in_protects_starting_and_prune_clears_left() {
        let dir = tempfile::tempdir().unwrap();
        let repo = Dir::parse("/tmp/repo").unwrap();
        let day = LocalDate::new(2026, 6, 1).unwrap();

        let (first, _) =
            add_in(dir.path(), &repo, &remote(), day, &[num(1), num(2), num(2)]).unwrap();
        assert_eq!(first.added.len(), 2);
        assert_eq!(first.skipped, Vec::new());

        let (second, _) = add_in(dir.path(), &repo, &remote(), day, &[num(2), num(3)]).unwrap();
        assert_eq!(second.added.len(), 1);
        assert_eq!(second.skipped.len(), 1);
        assert_eq!(second.skipped[0].url(), "https://github.com/o/r/issues/2");

        let mut orders = read(dir.path()).unwrap();
        orders[0].state = State::Starting;
        orders[1].state = State::Left("night ended".to_owned());
        let path = dir.path().join(FILE);
        let bytes = serde_json::to_vec(&orders).unwrap();
        fs::write(&path, bytes).unwrap();

        let err = remove_in(dir.path(), &[issue(1)]).unwrap_err();
        assert!(err.contains("already starting"), "{err}");

        let (pruned, _) = prune_in(dir.path()).unwrap();
        assert_eq!(pruned, 1);

        let after_prune = read(dir.path()).unwrap();
        assert_eq!(after_prune.len(), 2);
        assert!(
            after_prune
                .iter()
                .all(|order| !matches!(order.state, State::Left(_)))
        );

        let (removed, _) = remove_in(dir.path(), &[issue(3)]).unwrap();
        assert_eq!(removed.len(), 1);
        assert_eq!(read(dir.path()).unwrap().len(), 1);
    }

    #[test]
    fn format_snapshot_shows_disk_floor_per_build_and_notices() {
        let snapshot = OvernightQueueSnapshot {
            orders: Vec::new(),
            limits: Ok(QueueLimits::default()),
            notices: vec!["brief_at invalid".to_owned()],
        };
        let rendered = format_snapshot(&snapshot);
        assert!(
            rendered.contains("20 GiB floor (+20 GiB/build)"),
            "{rendered}"
        );
        assert!(rendered.contains("notice: brief_at invalid"), "{rendered}");
    }
}

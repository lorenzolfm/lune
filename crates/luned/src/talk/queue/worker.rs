use std::path::Path;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::SyncSender;
use std::time::{Duration, Instant, SystemTime};

use lune_domain::agent::FlowHarness;
use lune_domain::projects::{Ask, Change, CloneTarget, Dir, ShipAt};
use lune_protocol::github::{IssuePage, IssueState};

use super::{
    Order, Prepared, QueueLimits, State, budget, edit, limits, night, open, origin, read, tz,
};
use crate::{core, flows, git, github, journal, layouts, links, log, projects};

const POLL: Duration = Duration::from_secs(5);
const RETRY: Duration = Duration::from_mins(1);

#[derive(Clone)]
struct Worker {
    core: SyncSender<core::Command>,
    layouts: SyncSender<layouts::Command>,
    flows: SyncSender<flows::Command>,
}

pub(crate) async fn follow(
    core: SyncSender<core::Command>,
    layouts: SyncSender<layouts::Command>,
    flows: SyncSender<flows::Command>,
    pending: Arc<AtomicBool>,
) {
    let worker = Worker {
        core,
        layouts,
        flows,
    };
    let mut last_error = None;
    loop {
        let worker = worker.clone();
        let pending = Arc::clone(&pending);
        let result = tokio::task::spawn_blocking(move || {
            let root = crate::talk::folder()?;
            let orders = read(&root)?;
            let waiting = orders
                .iter()
                .any(|order| !matches!(order.state, State::Left(_)));
            pending.store(waiting, Ordering::Release);
            if !waiting {
                return Ok(POLL);
            }
            worker.tick(&root, &orders, limits()?)
        })
        .await;
        let delay = match result {
            Ok(Ok(delay)) => {
                last_error = None;
                delay
            }
            Ok(Err(why)) => {
                if last_error.as_ref() != Some(&why) {
                    log::say(&format!("Talk queue: {why}"));
                    last_error = Some(why);
                }
                RETRY
            }
            Err(error) => {
                log::say(&format!("Talk queue stopped: {error}"));
                return;
            }
        };
        assert!(delay >= POLL);
        assert!(delay <= RETRY);
        tokio::time::sleep(delay).await;
    }
}

fn now() -> tz::LocalDateTime {
    tz::local_now(SystemTime::now())
}

pub struct Admission {
    choice: budget::Choice,
    night: tz::LocalDate,
    policy: QueueLimits,
    running: usize,
    checked: Instant,
}

impl Admission {
    pub(crate) fn current(&self, running: usize) -> Result<Option<FlowHarness>, String> {
        let local = now();
        if running > self.running
            || self.checked.elapsed() >= RETRY
            || self.choice.expires <= SystemTime::now()
            || !open(local, self.policy)
            || self.night != night(local, self.policy)
            || limits()? != self.policy
        {
            return Ok(None);
        }
        Ok(Some(self.choice.harness))
    }
}

fn leave_overdue(root: &Path, limits: QueueLimits, local: tz::LocalDateTime) -> Result<(), String> {
    let events = edit(root, |orders| {
        let mut events = Vec::new();
        for order in orders {
            let why = match &order.state {
                State::Starting => {
                    "start interrupted, check lune flow list before requeuing".to_owned()
                }
                State::Left(_) => continue,
                _ if order.night >= night(local, limits) => continue,
                State::Held { why, .. } => format!("night ended while held: {why}"),
                State::Queued => "night ended before this issue could start".to_owned(),
            };
            events.push(order.note("needs you", &why));
            order.state = State::Left(why);
        }
        Ok(events)
    })?;
    for event in events {
        journal::note(event);
    }
    Ok(())
}

fn check_push_target(dir: &Dir, branch: &git::ShortBranch, order: &Order) -> Result<(), String> {
    if git::push_remote(dir, branch)?.as_str() != "origin" {
        return Err(format!("{branch} would push to another remote"));
    }
    let fetch = git::says(dir, "remote", &["get-url", "origin"], &[] as &[&str])?;
    let push = git::says(
        dir,
        "remote",
        &["get-url", "--push", "--all", "origin"],
        &[] as &[&str],
    )?;
    let repository = order.issue.repository();
    let github = |url: &str| links::github_repository_of(url, links::ssh_host);
    if push.contains(['\r', '\n'])
        || github(&fetch).is_some_and(|found| found != *repository)
        || (push != fetch && github(&push).as_ref() != Some(repository))
    {
        return Err(format!("check the fetch and push URLs for origin in {dir}"));
    }
    Ok(())
}

impl Worker {
    fn tick(&self, root: &Path, orders: &[Order], limits: QueueLimits) -> Result<Duration, String> {
        let local = now();
        let tonight = night(local, limits);
        if orders.iter().any(|order| {
            order.state == State::Starting
                || (order.night < tonight && !matches!(order.state, State::Left(_)))
        }) {
            leave_overdue(root, limits, local)?;
            return Ok(POLL);
        }
        let Some(order) = orders
            .iter()
            .find(|order| order.night == tonight && !matches!(order.state, State::Left(_)))
        else {
            return Ok(POLL);
        };
        if !open(local, limits) {
            return Ok(POLL);
        }
        let mut prepared = order.prepared();
        let mut expected = order.clone();
        let outcome = match self.choose(order, limits) {
            Err(why) => Ok(Decision::Hold(why)),
            Ok(admission) => {
                let claimed = edit(root, |orders| {
                    let Some(current) = orders.iter_mut().find(|current| *current == order) else {
                        return Ok(false);
                    };
                    current.state = State::Starting;
                    Ok(true)
                })?;
                if !claimed {
                    return Ok(POLL);
                }
                expected.state = State::Starting;
                self.start(order, admission, &mut prepared)
            }
        };
        let (state, event, delay) = match outcome {
            Ok(Decision::Started(harness, dir)) => (
                None,
                order
                    .note("started", harness.program())
                    .worktree(dir.as_str())
                    .agent(harness.program()),
                POLL,
            ),
            Ok(Decision::Hold(why)) => (
                Some(State::Held {
                    why: why.clone(),
                    prepared,
                }),
                order.note("held", &why),
                RETRY,
            ),
            Err(why) => (
                Some(State::Left(journal::clamped(&why))),
                order.note("needs you", &why),
                POLL,
            ),
        };
        let changed = edit(root, |orders| {
            let Some(index) = orders.iter().position(|current| *current == expected) else {
                return Ok(false);
            };
            orders.remove(index);
            if let Some(state) = state {
                let changed = state != order.state;
                orders.push(Order {
                    state,
                    ..order.clone()
                });
                return Ok(changed);
            }
            Ok(true)
        })?;
        if changed {
            journal::note(event);
        }
        Ok(delay)
    }

    fn running(&self, root: Dir) -> Result<Vec<FlowHarness>, String> {
        let target = layouts::ask(&self.layouts, |answer| layouts::Command::CloneTarget {
            root,
            answer,
        })
        .ok_or("layouts stopped")??;
        let project = match target {
            CloneTarget::Existing(project) => Some(project),
            CloneTarget::New => None,
        };
        flows::ask(&self.flows, |answer| flows::Command::OvernightLoad {
            project,
            answer,
        })
        .map_err(|error| error.to_string())?
    }

    fn choose(&self, order: &Order, limits: QueueLimits) -> Result<Admission, String> {
        let running = self.running(links::overnight_clone(&order.repo)?)?;
        budget::check_disk(budget::disk(&order.repo), limits, &running)?;
        let agy = if running.contains(&FlowHarness::Antigravity) {
            None
        } else {
            budget::agy()
        };
        let agents =
            core::ask(&self.core, core::Command::List).ok_or("luned cannot read agents")?;
        let live_claude: Vec<_> = agents
            .agents
            .iter()
            .filter(|agent| agent.runs_in() == crate::api::Harness::ClaudeCode)
            .filter_map(|agent| {
                lune_protocol::telemetry::AgentUsage::of_api(
                    agent.telemetry.as_ref()?.usage.as_ref()?,
                )
            })
            .collect();
        if !live_claude.is_empty() {
            budget::save_claude_usage(&live_claude);
        }
        let cached_claude = budget::load_claude_usage();
        let checked = Instant::now();
        let choice = budget::pick(
            limits,
            &running,
            agy.as_deref(),
            &agents.agents,
            cached_claude.as_ref(),
            SystemTime::now(),
        )?;
        Ok(Admission {
            choice,
            night: order.night,
            policy: limits,
            running: running.len(),
            checked,
        })
    }

    fn start(
        &self,
        order: &Order,
        mut admission: Admission,
        prepared: &mut Option<Prepared>,
    ) -> Result<Decision, String> {
        let repo = &order.repo;
        let issue = &order.issue;
        if origin(repo)? != *issue.repository() {
            return Err(format!("the origin of {repo} changed"));
        }
        let (found, state) = match github::issue_state(repo, issue) {
            Ok(issue) => issue,
            Err(why) => return Ok(Decision::Hold(journal::clamped(&why))),
        };
        if found != *issue || state != IssueState::Open {
            return Err("issue closed or moved, check it before requeuing".to_owned());
        }
        if admission.current(admission.running)?.is_none() {
            return Ok(Decision::Hold(
                "overnight window, quota or settings changed".to_owned(),
            ));
        }
        if prepared.is_none() {
            let (dir, head) = links::fresh_issue(repo, issue).map_err(|e| e.to_string())?;
            let change = Ask::Change(Change::PrepareShip {
                spot: projects::spot(dir.as_str())?,
                target: ShipAt::Join,
            });
            let changed = layouts::ask(&self.layouts, |answer| layouts::Command::Change {
                change,
                answer,
            })
            .ok_or("layouts stopped")?
            .map_err(projects::Failed::said)?;
            let projects::Outcome::Worktree { worktree, .. } = changed.outcome else {
                return Err(format!("{dir} was already open, check it before shipping"));
            };
            *prepared = Some(Prepared::Checkout { worktree, head });
        }
        let Some(Prepared::Checkout { worktree, head }) = prepared.as_ref() else {
            return Err(
                "the prepared worktree has no saved base commit, check it before shipping"
                    .to_owned(),
            );
        };
        let worktree = *worktree;
        let folder = layouts::ask(&self.layouts, |answer| layouts::Command::WorktreeFolder {
            worktree,
            answer,
        })
        .ok_or("layouts stopped")?
        .map_err(|e| e.to_string())?;
        let dir = folder.dir.clone();
        let branch = format!("issue-{}", issue.number().get());
        let root = links::overnight_clone(repo)?;
        if origin(&dir)? != *issue.repository() || links::overnight_clone(&dir)? != root {
            return Err(format!("check {dir}, expected a worktree of {repo}"));
        }
        match links::issue_pushed(&dir, &branch) {
            Ok(true) => {
                return Err(format!(
                    "{branch} already exists on origin, check it before shipping"
                ));
            }
            Ok(false) => {}
            Err(why) => return Ok(Decision::Hold(journal::clamped(&why))),
        }
        match flows::ops::poll_pr_checked(&dir, "flows::poll_pr", None) {
            Ok(flows::ops::PrPoll::NoPullRequest) => {}
            Ok(_) => {
                return Err(format!(
                    "check the branch and pull request for {dir} before shipping"
                ));
            }
            Err(why) => return Ok(Decision::Hold(journal::clamped(&why.to_string()))),
        }
        let current = flows::ops::refuse_default_branch(&dir)?;
        if current.as_str() != branch
            || git::head_oid(&dir)? != *head
            || !git::is_clean(&dir)?
            || github::stored_issue(&dir, &branch)? != Some(IssuePage::GitHub(issue.clone()))
        {
            return Err(format!(
                "check {dir}, expected an unchanged {branch} at {head} for {}",
                issue.url()
            ));
        }
        check_push_target(&dir, current.as_branch(), order)?;
        let running = match self.running(root) {
            Ok(running) => running,
            Err(why) => return Ok(Decision::Hold(why)),
        };
        if let Err(why) = budget::check_disk(budget::disk(&dir), admission.policy, &running) {
            return Ok(Decision::Hold(why));
        }
        admission.running = running.len();
        let harness = admission.choice.harness;
        let local = core::ask(&self.core, core::Command::HostLocal)
            .ok_or("core stopped")?
            .into_local();
        if local
            .held_views
            .as_ref()
            .as_ref()
            .map_err(Clone::clone)?
            .iter()
            .any(|view| view.worktree == worktree && !view.ship_log)
        {
            return Err(format!("a terminal is already using {dir}"));
        }
        let started = flows::ask(&self.flows, |answer| flows::Command::StartOvernight {
            worktree,
            folder,
            issue: issue.clone(),
            admission,
            answer,
        })
        .map_err(|e| format!("check lune flow list before retrying: {e}"))??;
        match started {
            flows::OvernightStart::Started => Ok(Decision::Started(harness, dir)),
            flows::OvernightStart::Held(why) => Ok(Decision::Hold(why)),
        }
    }
}

enum Decision {
    Hold(String),
    Started(FlowHarness, Dir),
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::talk::config::parse_toml;
    use crate::talk::queue::FILE;
    use lune_protocol::github::GitHubIssuePage;
    use std::os::unix::fs::PermissionsExt as _;

    fn local(hour: u8, minute: u8) -> tz::LocalDateTime {
        tz::LocalDateTime::from_unix_with_offset(3600 * i64::from(hour) + 60 * i64::from(minute), 0)
    }

    fn order(number: u32, state: State) -> Order {
        Order {
            repo: Dir::parse("/repo/main").unwrap(),
            issue: GitHubIssuePage::parse(&format!(
                "https://github.com/owner/repo/issues/{number}"
            ))
            .unwrap(),
            night: local(20, 0).date,
            state,
        }
    }

    #[test]
    fn overnight_window_and_floor_are_local_and_configurable() {
        let config = parse_toml(
            "[talk]\nqueue_from='21:00'\nqueue_until='06:30'\nqueue_free_gib=45\nqueue_min_percent=30\n",
        );
        assert_eq!(config.warnings, Vec::<String>::new());
        let limits = config.queue;
        assert_eq!(limits.free_gib, 45);
        assert_eq!(limits.min_percent, 30);
        assert!(!open(local(20, 59), limits));
        assert!(open(local(21, 0), limits));
        assert!(open(local(6, 29), limits));
        assert_eq!(night(local(6, 29), limits).days_since_epoch(), -1);
        assert!(!open(local(6, 30), limits));
        assert_eq!(night(local(6, 30), limits).days_since_epoch(), 0);
        for bad in [
            "queue_from='07:00'",
            "queue_until='24:00'",
            "queue_min_percent=0",
            "queue_min_percent=101",
            "queue_free_gib=-1",
        ] {
            assert!(
                !parse_toml(&format!("[talk]\n{bad}")).warnings.is_empty(),
                "{bad}"
            );
        }
    }

    #[test]
    fn interrupted_claims_and_expired_holds_are_left_for_review() {
        let root = tempfile::tempdir().unwrap();
        let limits = QueueLimits::default();
        let root = root.path();
        edit(root, |orders| {
            orders.push(order(1, State::Starting));
            orders.push(order(
                2,
                State::Held {
                    why: "low disk".to_owned(),
                    prepared: None,
                },
            ));
            Ok(())
        })
        .unwrap();
        let file = root.join(FILE);
        assert_eq!(file.metadata().unwrap().permissions().mode() & 0o777, 0o600);
        leave_overdue(root, limits, local(23, 59)).unwrap();
        let orders = read(root).unwrap();
        assert!(matches!(&orders[0].state,State::Left(why) if why.contains("interrupted")));
        assert!(matches!(&orders[1].state, State::Held { .. }));
        let next = tz::LocalDateTime::from_unix_with_offset(86400 + 8 * 3600, 0);
        leave_overdue(root, limits, next).unwrap();
        let orders = read(root).unwrap();
        assert!(matches!(&orders[1].state,State::Left(why) if why.contains("low disk")));
        std::fs::write(&file, "invalid").unwrap();
        assert!(
            edit(root, |orders| {
                orders.clear();
                Ok(())
            })
            .is_err()
        );
        assert_eq!(std::fs::read_to_string(file).unwrap(), "invalid");
    }

    #[test]
    fn overnight_shipping_checks_the_push_remote_and_every_push_url() {
        let scratch = tempfile::tempdir().unwrap();
        let dir = Dir::parse(scratch.path().to_str().unwrap()).unwrap();
        let git = |args: &[&str]| git::scratch(dir.as_path(), args).unwrap();
        git(&["init", "-q"]);
        git(&["remote", "add", "origin", "git@github.com:owner/repo.git"]);
        let order = order(1, State::Queued);
        let branch = git::ShortBranch::parse("issue-1").unwrap();
        let check = || check_push_target(&dir, &branch, &order);
        assert_eq!(origin(&dir).unwrap(), *order.issue.repository());
        assert_eq!(check(), Ok(()));
        git(&["config", "branch.issue-1.pushRemote", "fork"]);
        assert!(check().is_err());
        git(&["config", "--unset", "branch.issue-1.pushRemote"]);
        let key = "remote.origin.pushurl";
        git(&["config", key, "https://github.com/other/repo.git"]);
        assert!(check().is_err());
        git(&["config", key, "https://github.com/owner/repo.git"]);
        assert_eq!(check(), Ok(()));
        git(&["config", "--add", key, "https://github.com/other/repo.git"]);
        assert!(check().is_err());
        git(&[
            "config",
            "--add",
            "remote.origin.url",
            "git@github.com:owner/repo.git",
        ]);
        assert!(origin(&dir).is_err());
    }

    #[test]
    fn invalid_overnight_orders_cannot_be_saved_or_loaded() {
        let root = tempfile::tempdir().unwrap();
        let file = root.path().join(FILE);
        let first = order(1, State::Queued);
        let mut second = first.clone();
        second.issue = GitHubIssuePage::parse("https://github.com/OWNER/repo/issues/1").unwrap();
        let duplicate = vec![first.clone(), second];
        let error = edit(root.path(), |orders| {
            orders.extend(duplicate.clone());
            Ok(())
        })
        .unwrap_err();
        assert!(error.contains("duplicate"));
        assert!(!file.exists());
        super::super::write_private_atomic(&file, &serde_json::to_vec(&duplicate).unwrap())
            .unwrap();
        assert_eq!(read(root.path()).unwrap_err(), error);

        let mut saved = serde_json::to_value(first).unwrap();
        saved["state"] = serde_json::json!({"held": {"why": "offline", "prepared": 1}});
        let legacy: Order = serde_json::from_value(saved.clone()).unwrap();
        assert!(matches!(legacy.prepared(), Some(Prepared::Legacy(_))));
        for invalid in [
            serde_json::json!(0),
            serde_json::json!({"worktree": 0, "head": "a".repeat(40)}),
            serde_json::json!({"worktree": 1, "head": "invalid"}),
        ] {
            saved["state"]["held"]["prepared"] = invalid;
            assert!(serde_json::from_value::<Order>(saved.clone()).is_err());
        }
        saved["state"] = serde_json::json!("queued");
        saved["issue"] = serde_json::json!("https://elsewhere.example/owner/repo/issues/1");
        assert!(serde_json::from_value::<Order>(saved).is_err());
    }

    #[test]
    fn concurrent_queue_edits_keep_both_orders() {
        let root = tempfile::tempdir().unwrap();
        std::thread::scope(|scope| {
            for n in [1, 2] {
                let path = root.path();
                scope.spawn(move || {
                    edit(path, |orders| {
                        orders.push(order(n, State::Queued));
                        Ok(())
                    })
                    .unwrap();
                });
            }
        });
        let orders = read(root.path()).unwrap();
        assert_eq!(orders.len(), 2);
        assert_ne!(orders[0].issue, orders[1].issue);
    }
}

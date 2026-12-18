use std::path::Path;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::SyncSender;
use std::time::{Duration, Instant, SystemTime};

use lune_domain::agent::FlowHarness;
use lune_domain::projects::{Ask, Change, Dir, ShipAt, WorktreeId};
use lune_protocol::github::{GitHubIssuePage, IssueState};

use super::{FILE, Order, QueueLimits, State, budget, edit, limits, night, open, origin, read, tz};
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
            if !root.join(FILE).exists() {
                pending.store(false, Ordering::Release);
                return Ok(POLL);
            }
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
        tokio::time::sleep(delay).await;
    }
}

fn now() -> tz::LocalDateTime {
    tz::local_now(SystemTime::now())
}

fn still_open(order: &Order, policy: QueueLimits) -> Result<bool, String> {
    let local = now();
    Ok(open(local, policy) && order.night == night(local, policy) && limits()? == policy)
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
        let repo = Dir::parse(&order.repo)?;
        let issue = GitHubIssuePage::parse(&order.issue)?;
        let mut prepared = order.prepared();
        let mut expected = order.clone();
        let checked = Instant::now();
        let outcome = match self.choose(&repo, limits) {
            Err(why) => Ok(Decision::Hold(why)),
            Ok(harness) => {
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
                self.start(
                    &repo,
                    &issue,
                    order,
                    limits,
                    harness,
                    checked,
                    &mut prepared,
                )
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

    fn choose(&self, repo: &Dir, limits: QueueLimits) -> Result<FlowHarness, String> {
        let running =
            flows::ask(&self.flows, flows::Command::OvernightLoad).map_err(|e| e.to_string())?;
        budget::check_disk(budget::disk(repo), limits, &running)?;
        let agy = if running.contains(&FlowHarness::Antigravity) {
            None
        } else {
            budget::agy()
        };
        let agents =
            core::ask(&self.core, core::Command::List).ok_or("luned cannot read agents")?;
        budget::pick(
            limits,
            &running,
            agy.as_deref(),
            &agents.agents,
            SystemTime::now(),
        )
    }

    fn start(
        &self,
        repo: &Dir,
        issue: &GitHubIssuePage,
        order: &Order,
        policy: QueueLimits,
        harness: FlowHarness,
        checked: Instant,
        prepared: &mut Option<u64>,
    ) -> Result<Decision, String> {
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
        if !still_open(order, policy)? {
            return Ok(Decision::Hold(
                "overnight window or settings changed".to_owned(),
            ));
        }
        let worktree = if let Some(id) = *prepared {
            WorktreeId::of(id).ok_or("invalid worktree id")?
        } else {
            let dir = links::fresh_issue(repo, issue).map_err(|e| e.to_string())?;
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
            *prepared = Some(worktree.get());
            worktree
        };
        let folder = layouts::ask(&self.layouts, |answer| layouts::Command::WorktreeFolder {
            worktree,
            answer,
        })
        .ok_or("layouts stopped")?
        .map_err(|e| e.to_string())?;
        let dir = folder.dir.clone();
        let branch = format!("issue-{}", issue.number().get());
        if origin(&dir)? != *issue.repository()
            || flows::ops::refuse_default_branch(&dir)?.as_str() != branch
            || !git::is_clean(&dir)?
        {
            return Err(format!(
                "check {dir}, expected a clean {branch} for {}",
                issue.repository()
            ));
        }
        match flows::ops::poll_pr(&dir) {
            Ok(flows::ops::PrPoll::NoPullRequest) => {}
            Ok(_) => {
                return Err(format!(
                    "check the branch and pull request for {dir} before shipping"
                ));
            }
            Err(why) => return Ok(Decision::Hold(journal::clamped(&why))),
        }
        let harness = if checked.elapsed() >= RETRY {
            match self.choose(&dir, policy) {
                Ok(harness) => harness,
                Err(why) => return Ok(Decision::Hold(why)),
            }
        } else {
            harness
        };
        if !still_open(order, policy)? {
            return Ok(Decision::Hold(
                "overnight window or settings changed".to_owned(),
            ));
        }
        let running =
            flows::ask(&self.flows, flows::Command::OvernightLoad).map_err(|e| e.to_string())?;
        if let Err(why) = budget::check_disk(budget::disk(&dir), policy, &running) {
            return Ok(Decision::Hold(why));
        }
        let local = core::ask(&self.core, core::Command::HostLocal)
            .ok_or("core stopped")?
            .into_local();
        if local
            .held_views
            .as_ref()
            .as_ref()
            .map_err(Clone::clone)?
            .iter()
            .any(|view| view.worktree == worktree)
        {
            return Err(format!("a terminal is already using {dir}"));
        }
        let started = flows::ask(&self.flows, |answer| flows::Command::StartOvernight {
            worktree,
            folder,
            issue: issue.clone(),
            harness,
            answer,
        })
        .map_err(|e| format!("check lune flow list before retrying: {e}"))??;
        if started {
            Ok(Decision::Started(harness, dir))
        } else {
            Ok(Decision::Hold("waiting for a free flow slot".to_owned()))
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
    use std::os::unix::fs::PermissionsExt as _;

    fn local(hour: u8, minute: u8) -> tz::LocalDateTime {
        tz::LocalDateTime::from_unix_with_offset(3600 * i64::from(hour) + 60 * i64::from(minute), 0)
    }

    fn order(number: u32, state: State) -> Order {
        Order {
            repo: "/repo/main".to_owned(),
            issue: format!("https://github.com/owner/repo/issues/{number}"),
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

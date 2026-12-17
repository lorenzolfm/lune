use std::collections::{BTreeMap, HashMap};
use std::io;
use std::process::Command;
use std::sync::mpsc::{self, RecvTimeoutError, SyncSender, TrySendError};
use std::thread;
use std::time::{Duration, Instant};

use lune_domain::projects::Dir;
use lune_protocol::said::Said;
use wt::cmd::follow::Upstream;

use crate::core::{self, Branch};
use crate::git;
use crate::github;
use crate::links;
use crate::log;
use crate::program::{self, Ran};
use crate::watch::Troubles;

const FETCHING: Duration = Duration::from_mins(1);

const AT_ONCE: usize = 4;

const LOOK: Duration = Duration::from_secs(5);

const HEARD_MAX: usize = 16;

const _: () = assert!(AT_ONCE + github::ASKS_AT_ONCE <= HEARD_MAX);

const QUIET: [(&str, &str); 7] = [
    ("core.hooksPath", "/dev/null"),
    ("core.fsmonitor", "false"),
    ("gc.auto", "0"),
    ("maintenance.auto", "false"),
    ("fetch.writeCommitGraph", "false"),
    ("fetch.recurseSubmodules", "false"),
    ("credential.interactive", "false"),
];

struct Fetched {
    at: Instant,
    found: Result<Upstream, String>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
enum Due {
    Now,
    Sweep,
}

enum Fetch {
    Running { last: Option<Fetched>, then: Due },
    Resting { last: Fetched, due: Due },
    Gone,
}

impl Fetch {
    fn ended(found: Result<Upstream, String>, then: Due) -> Fetch {
        if found == Ok(Upstream::Gone) {
            return Fetch::Gone;
        }
        let last = Fetched {
            at: Instant::now(),
            found,
        };
        Fetch::Resting { last, due: then }
    }

    fn last(&self) -> Option<&Fetched> {
        match self {
            Fetch::Running { last, .. } => last.as_ref(),
            Fetch::Resting { last, .. } => Some(last),
            Fetch::Gone => None,
        }
    }

    fn into_last(self) -> Option<Fetched> {
        match self {
            Fetch::Running { last, .. } => last,
            Fetch::Resting { last, .. } => Some(last),
            Fetch::Gone => None,
        }
    }

    fn due(&self, sweep: Duration) -> Option<(Due, Instant)> {
        match self {
            Fetch::Resting {
                last,
                due: Due::Now,
            } => Some((Due::Now, last.at)),
            Fetch::Resting {
                last,
                due: Due::Sweep,
            } => Some((Due::Sweep, last.at + sweep)),
            Fetch::Running { .. } | Fetch::Gone => None,
        }
    }

    fn head_moved(&mut self) {
        match self {
            Fetch::Running { then, .. } => *then = Due::Now,
            Fetch::Resting { due, .. } => *due = Due::Now,
            Fetch::Gone => {}
        }
    }
}

enum Heard {
    Fetched(Branch, Result<Upstream, String>),
    HeadMoved { dir: Dir, name: Said },
}

#[derive(Clone)]
pub struct Wake(SyncSender<Heard>);

impl Wake {
    pub fn head_moved(&self, dir: &Dir, name: &Said) {
        let moved = Heard::HeadMoved {
            dir: dir.clone(),
            name: name.clone(),
        };
        match self.0.try_send(moved) {
            Ok(()) | Err(TrySendError::Disconnected(_)) => {}
            Err(TrySendError::Full(_)) => log::say(&format!(
                "fetches holds {HEARD_MAX} unheard already: the upstream of {name} in {dir} \
                 waits for the sweep",
                dir = dir.as_str()
            )),
        }
    }

    #[cfg(test)]
    pub(crate) fn test_wake() -> (Wake, mpsc::Receiver<(Dir, Said)>) {
        let (tell, hearing) = mpsc::sync_channel::<Heard>(HEARD_MAX);
        let (seen_tx, seen_rx) = mpsc::channel();
        let _ = thread::Builder::new()
            .name("test-fetches-wake".to_owned())
            .spawn(move || {
                while let Ok(heard) = hearing.recv() {
                    if let Heard::HeadMoved { dir, name } = heard
                        && seen_tx.send((dir, name)).is_err()
                    {
                        break;
                    }
                }
            });
        (Wake(tell), seen_rx)
    }
}

pub fn follow(core: SyncSender<core::Command>, sweep: Duration) -> io::Result<Wake> {
    let (tell, hearing) = mpsc::sync_channel::<Heard>(HEARD_MAX);
    let wake = Wake(tell.clone());
    thread::Builder::new()
        .name("fetches".to_owned())
        .spawn(move || {
            let mut fetches: HashMap<Branch, Fetch> = HashMap::new();
            let mut troubles = Troubles::default();
            loop {
                let Some(tracking) = core::ask(&core, core::Command::Tracking) else {
                    return;
                };
                let mut wanted: BTreeMap<Branch, Dir> = BTreeMap::new();
                for (dir, branch) in &tracking {
                    wanted.entry(branch.clone()).or_insert_with(|| dir.clone());
                }
                let running = |fetch: &Fetch| matches!(fetch, Fetch::Running { .. });
                fetches.retain(|branch, fetch| wanted.contains_key(branch) || running(fetch));
                let now = Instant::now();
                let mut due = Vec::new();
                for (branch, dir) in &wanted {
                    let order = match fetches.get(branch).map(|fetch| fetch.due(sweep)) {
                        None => (Due::Sweep, None),
                        Some(Some((why, at))) if at <= now => (why, Some(at)),
                        Some(Some(_) | None) => continue,
                    };
                    due.push((order, branch, dir));
                }
                due.sort_by_key(|(order, _, _)| *order);
                let room = AT_ONCE.saturating_sub(fetches.values().filter(|f| running(f)).count());
                let mut ended = Vec::new();
                let starting: Vec<(Branch, Dir)> = due
                    .into_iter()
                    .take(room)
                    .map(|(_, branch, dir)| (branch.clone(), dir.clone()))
                    .collect();
                for (branch, dir) in starting {
                    let name = branch.name.as_str();
                    let about = format!(
                        "git did not fetch the upstream of {name} in {dir}",
                        dir = dir.as_str()
                    );
                    let (tell, of) = (tell.clone(), branch.clone());
                    let fetch = move || {
                        let found = fetch(&dir, of.name.as_str());
                        let found = found.map_err(|why| format!("{about}: {why}"));
                        let _ = tell.send(Heard::Fetched(of, found));
                    };
                    match thread::Builder::new().name("fetch".to_owned()).spawn(fetch) {
                        Ok(_) => {
                            let last = fetches.remove(&branch).and_then(Fetch::into_last);
                            let then = Due::Sweep;
                            fetches.insert(branch, Fetch::Running { last, then });
                        }
                        Err(error) => {
                            let trouble = format!("no thread to fetch {name} in: {error}");
                            ended.push((branch, Err(trouble), Due::Sweep));
                        }
                    }
                }
                let running_now = fetches.values().filter(|fetch| running(fetch)).count();
                assert!(
                    running_now <= AT_ONCE,
                    "at most AT_ONCE fetches run at once"
                );
                let next = if running_now >= AT_ONCE {
                    LOOK
                } else {
                    wanted
                        .keys()
                        .filter_map(|branch| fetches.get(branch)?.due(sweep))
                        .map(|(_, due)| due.saturating_duration_since(now))
                        .fold(LOOK, Duration::min)
                };
                let mut heard = Vec::new();
                match hearing.recv_timeout(next) {
                    Ok(one) => heard.push(one),
                    Err(RecvTimeoutError::Timeout | RecvTimeoutError::Disconnected) => {}
                }
                let room = HEARD_MAX.saturating_sub(heard.len());
                heard.extend(hearing.try_iter().take(room));
                for one in heard {
                    match one {
                        Heard::Fetched(branch, found) => {
                            let Some(Fetch::Running { then, .. }) = fetches.remove(&branch) else {
                                unreachable!("a fetch that ends is one that began");
                            };
                            ended.push((branch, found, then));
                        }
                        Heard::HeadMoved { dir, name } => {
                            let woken = woken_branch(&tracking, &dir, &name);
                            if let Some(fetch) = woken.and_then(|branch| fetches.get_mut(branch)) {
                                fetch.head_moved();
                            }
                        }
                    }
                }
                for (branch, found, then) in ended {
                    let fetch = Fetch::ended(found, then);
                    if matches!(fetch, Fetch::Gone) {
                        let (name, repository) = (&branch.name, &branch.repository);
                        log::say(&format!(
                            "the remote no longer has the upstream of {} in {}: it is not fetched \
                         again while a view works on it",
                            name.as_str(),
                            repository.as_str()
                        ));
                    }
                    fetches.insert(branch, fetch);
                }
                let last = fetches.values().filter_map(Fetch::last);
                for trouble in last.filter_map(|was| was.found.clone().err()) {
                    troubles.say(trouble);
                }
                troubles.done();
            }
        })?;
    Ok(wake)
}

fn woken_branch<'a>(
    tracking: &'a BTreeMap<Dir, Branch>,
    dir: &Dir,
    name: &Said,
) -> Option<&'a Branch> {
    tracking.get(dir).filter(|branch| branch.name == *name)
}

fn fetch(dir: &Dir, branch: &str) -> Result<Upstream, String> {
    let unrun = |why| format!("luned fetch-upstream could not be run: {why}");
    let mut luned = Command::new(program::luned().map_err(unrun)?);
    git::local(git::configured(&mut luned, &QUIET).args([
        "fetch-upstream",
        "--",
        dir.as_str(),
        branch,
    ]))
    .env("GIT_TERMINAL_PROMPT", "0")
    .env("SSH_ASKPASS_REQUIRE", "never")
    .env("GIT_OPTIONAL_LOCKS", "0");
    let ran = program::run_alone(&mut luned, FETCHING)
        .map_err(|error| format!("luned fetch-upstream could not be run: {error}"))?;
    match ran {
        Ran::Ended { status, stdout, .. } if status.success() => {
            let printed = String::from_utf8_lossy(&stdout);
            let word = printed.trim_end();
            links::upstream_of_word(word)
                .ok_or_else(|| format!("luned fetch-upstream said {word:?}, which is no answer"))
        }
        Ran::Ended { status, stderr, .. } => {
            let said = String::from_utf8_lossy(&stderr);
            Err(links::failure(&said).unwrap_or_else(|| format!("luned fetch-upstream: {status}")))
        }
        Ran::Stuck => Err("it did not end in time".to_owned()),
    }
}

#[cfg(test)]
mod tests {
    use std::time::{Duration, Instant};

    use wt::cmd::follow::Upstream;

    use super::{Due, Fetch};

    #[test]
    fn a_moved_head_makes_a_branch_due_at_once_but_never_one_whose_upstream_is_gone() {
        let sweep = Duration::from_mins(5);
        let due_now = |fetch: &Fetch| fetch.due(sweep).is_some_and(|(_, at)| at <= Instant::now());

        let mut resting = Fetch::ended(Ok(Upstream::Current), Due::Sweep);
        assert!(!due_now(&resting), "a fetched branch waits for the sweep");
        resting.head_moved();
        assert!(due_now(&resting), "a moved head makes it due at once");

        let mut running = Fetch::Running {
            last: None,
            then: Due::Sweep,
        };
        running.head_moved();
        assert!(running.due(sweep).is_none(), "a running fetch is not due");
        let Fetch::Running { then, .. } = running else {
            unreachable!("a moved head leaves a fetch running");
        };
        let ended = Fetch::ended(Ok(Upstream::Current), then);
        assert!(
            due_now(&ended),
            "a head moved mid-fetch fetches again once that fetch ends"
        );

        let mut gone = Fetch::ended(Ok(Upstream::Gone), Due::Now);
        gone.head_moved();
        assert!(gone.due(sweep).is_none(), "a gone upstream stays unfetched");
    }
}

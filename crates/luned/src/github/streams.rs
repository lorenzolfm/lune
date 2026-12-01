use std::collections::{BTreeMap, HashMap};
use std::io::{self, BufRead, BufReader, Read};
use std::process::{Command, ExitStatus, Stdio};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::{Sender, SyncSender};
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};
use std::thread;
use std::time::{Duration, Instant};

use lune_protocol::github::PullPage;
use rustix::process::Signal;

use super::Answered;
use crate::git;
use crate::log;
use crate::program::Alone;

pub(super) const EVENTS: [&str; 4] = [
    "com.github.pull_request.check_suite.status.changed.v1",
    "com.github.pull_request.head.changed.v1",
    "com.github.pull_request.merge_conflict.v1",
    "com.github.pull_request.state.changed.v1",
];

pub(super) const STREAMS_MAX: usize = 8;

pub(super) const GATHER: Duration = Duration::from_millis(750);

const LASTS: Duration = Duration::from_hours(1);

const RETRY_FIRST: Duration = Duration::from_secs(30);

const RETRY_MAX: Duration = Duration::from_mins(15);

const OFF: Duration = Duration::from_mins(30);

const LINE_MAX: u64 = 64 * 1024;

const SAID_KEPT: usize = 4;

const SAID_LINE_MAX: usize = 512;

const LISTENING: &str = "Listening for events";

const NOT_REPLAYED: &str = "Changes made before this point";

const LAPSED: &str = "Timed out waiting for events";

const UNSUPPORTED: &str = "unknown command \"event\"";

const REFUSED: [&str; 3] = ["HTTP 401", "HTTP 403", "HTTP 422"];

const GITHUB: &str = "github.com";

const _: () = assert!(STREAMS_MAX > 0);
const _: () = assert!(RETRY_FIRST.as_secs() <= RETRY_MAX.as_secs());
const _: () = assert!(GATHER.as_secs() < RETRY_FIRST.as_secs());
const _: () = assert!(SAID_KEPT > 0);

pub(super) type Id = u64;

#[derive(Debug, PartialEq, Eq)]
pub(super) enum Heard {
    Listening,
    Event,
    Ended { said: Vec<String> },
}

#[derive(Default)]
struct Children {
    ended: bool,
    running: HashMap<Id, Alone>,
}

#[derive(Clone, Default)]
pub struct Listeners(Arc<Mutex<Children>>);

impl Listeners {
    pub fn end(&self) {
        let mut children = locked(&self.0);
        children.ended = true;
        for (_, alone) in children.running.drain() {
            stop(alone);
        }
    }
}

struct Live {
    id: Id,
    listening: bool,
    told: Arc<AtomicBool>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
struct Retry {
    at: Instant,
    wait: Duration,
    why: String,
}

#[derive(Debug, PartialEq, Eq)]
enum Failure {
    Lapsed,
    Refused(String),
    Broke(String),
}

pub(super) struct Streams {
    children: Listeners,
    tell: Sender<Answered>,
    wake: SyncSender<()>,
    ids: Id,
    live: HashMap<String, Live>,
    retries: HashMap<String, Retry>,
    off: Option<Retry>,
}

#[must_use]
pub(super) fn streamable(page: &PullPage) -> bool {
    page.host().eq_ignore_ascii_case(GITHUB)
}

impl Streams {
    pub(super) fn new(tell: Sender<Answered>, wake: SyncSender<()>) -> Streams {
        Streams {
            children: Listeners::default(),
            tell,
            wake,
            ids: 0,
            live: HashMap::new(),
            retries: HashMap::new(),
            off: None,
        }
    }

    pub(super) fn listeners(&self) -> Listeners {
        self.children.clone()
    }

    pub(super) fn listening(&self, page: &PullPage) -> bool {
        self.live.get(page.url()).is_some_and(|live| live.listening)
    }

    pub(super) fn want(&mut self, wanted: &[(PullPage, bool)], now: Instant) {
        let is_wanted = |url: &str| wanted.iter().any(|(page, _)| page.url() == url);
        let unwanted: Vec<String> = self
            .live
            .keys()
            .filter(|url| !is_wanted(url))
            .cloned()
            .collect();
        for url in unwanted {
            let live = self.live.remove(&url).expect("an unwanted stream is live");
            self.stop(live.id);
        }
        self.retries.retain(|url, _| is_wanted(url));
        if self.off.as_ref().is_some_and(|off| now < off.at) {
            return;
        }
        let most = if self.off.is_some() { 1 } else { STREAMS_MAX };
        let waiting = |url: &str| self.retries.get(url).is_some_and(|retry| now < retry.at);
        let mut fresh: BTreeMap<&str, (&PullPage, bool)> = BTreeMap::new();
        for (page, pending) in wanted {
            let url = page.url();
            if !streamable(page) || self.live.contains_key(url) || waiting(url) {
                continue;
            }
            fresh.entry(url).or_insert((page, false)).1 |= pending;
        }
        let mut fresh: Vec<(&PullPage, bool)> = fresh.into_values().collect();
        fresh.sort_by_key(|(_, pending)| !pending);
        for (page, _) in fresh {
            if self.live.len() >= most {
                break;
            }
            self.start(page, now);
        }
        assert!(self.live.len() <= STREAMS_MAX, "streams are bounded");
    }

    pub(super) fn heard(&mut self, id: Id, heard: Heard, now: Instant) -> Option<PullPage> {
        let url = self
            .live
            .iter()
            .find(|(_, live)| live.id == id)
            .map(|(url, _)| url.clone())?;
        let page = PullPage::parse(&url).expect("a stream listens to a pull request's page");
        match heard {
            Heard::Listening => {
                let live = self.live.get_mut(&url).expect("the stream heard is live");
                live.listening = true;
                self.retries.remove(&url);
                self.off = None;
                Some(page)
            }
            Heard::Event => {
                let live = self.live.get(&url).expect("the stream heard is live");
                live.told.store(false, Ordering::Release);
                Some(page)
            }
            Heard::Ended { said } => {
                self.live.remove(&url);
                if self.stop(id) {
                    self.failed(&page, &said, now);
                }
                None
            }
        }
    }

    pub(super) fn troubles(&self) -> impl Iterator<Item = &str> {
        let off = self.off.iter().map(|off| off.why.as_str());
        off.chain(self.retries.values().map(|retry| retry.why.as_str()))
    }

    pub(super) fn next(&self, now: Instant) -> Option<Instant> {
        let retries = self.retries.values().map(|retry| retry.at);
        self.off
            .iter()
            .map(|off| off.at)
            .chain(retries)
            .filter(|at| now < *at)
            .min()
    }

    fn failed(&mut self, page: &PullPage, said: &[String], now: Instant) {
        let url = page.url();
        match failure(said) {
            Failure::Lapsed => {}
            Failure::Refused(why) => {
                let why = format!("gh event listen said {why:?}, so pull requests are polled");
                self.off = Some(Retry {
                    at: now + OFF,
                    wait: OFF,
                    why,
                });
            }
            Failure::Broke(why) => {
                let longer = |retry: &Retry| retry.wait.saturating_mul(2).min(RETRY_MAX);
                let wait = self.retries.get(url).map_or(RETRY_FIRST, longer);
                let why = format!(
                    "gh event listen on {url} said {why:?}, so it is polled until it listens again"
                );
                let retry = Retry {
                    at: now + wait,
                    wait,
                    why,
                };
                self.retries.insert(url.to_owned(), retry);
            }
        }
    }

    fn stop(&self, id: Id) -> bool {
        let alone = locked(&self.children.0).running.remove(&id);
        let running = alone.is_some();
        if let Some(alone) = alone {
            stop(alone);
        }
        running
    }

    fn start(&mut self, page: &PullPage, now: Instant) {
        let url = page.url().to_owned();
        let lasts = format!("{}s", LASTS.as_secs());
        let events = EVENTS.join(",");
        let mut gh = Command::new("gh");
        git::local(gh.args(["event", "listen", "--follow", "--resource", &url]))
            .args(["--event", &events, "--timeout", &lasts])
            .stdin(Stdio::null())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped());
        #[cfg(target_os = "linux")]
        crate::program::ends_with_its_starter(&mut gh);
        let id = self.ids;
        self.ids = self.ids.checked_add(1).expect("stream ids fit a u64");
        let told = Arc::new(AtomicBool::new(false));
        let mut children = locked(&self.children.0);
        if children.ended {
            return;
        }
        let mut alone = match Alone::started(&mut gh) {
            Ok(alone) => alone,
            Err(error) => {
                drop(children);
                let why = format!("gh event listen could not start: {error}");
                self.off = Some(Retry {
                    at: now + OFF,
                    wait: OFF,
                    why: format!("{why}, so pull requests are polled"),
                });
                return;
            }
        };
        let child = alone.child();
        let stdout = child.stdout.take().expect("its stdout is piped");
        let stderr = child.stderr.take().expect("its stderr is piped");
        let (tell, wake) = (self.tell.clone(), self.wake.clone());
        let events = read_events(stdout, Arc::clone(&told), (id, tell.clone(), wake.clone()));
        let said = events.and_then(|()| read_said(stderr, (id, tell, wake)));
        if let Err(error) = said {
            drop(children);
            stop(alone);
            let said = [format!("its output could not be read: {error}")];
            self.failed(page, &said, now);
            return;
        }
        children.running.insert(id, alone);
        drop(children);
        let live = Live {
            id,
            listening: false,
            told,
        };
        self.live.insert(url, live);
    }
}

impl Drop for Streams {
    fn drop(&mut self) {
        self.children.end();
    }
}

fn failure(said: &[String]) -> Failure {
    if said.iter().any(|line| line.starts_with(LAPSED)) {
        return Failure::Lapsed;
    }
    let Some(first) = said.first() else {
        return Failure::Broke("nothing".to_owned());
    };
    let refused = REFUSED.iter().any(|code| first.contains(code));
    if first.starts_with(UNSUPPORTED) || refused {
        return Failure::Refused(first.clone());
    }
    Failure::Broke(first.clone())
}

fn stop(mut alone: Alone) -> Option<ExitStatus> {
    if let Err(error) = alone.signal(Signal::KILL) {
        log::say(&format!("gh event listen could not be ended: {error}"));
    }
    match alone.child().wait() {
        Ok(status) => Some(status),
        Err(error) => {
            log::say(&format!("gh event listen could not be waited for: {error}"));
            None
        }
    }
}

type Teller = (Id, Sender<Answered>, SyncSender<()>);

fn told((id, tell, wake): &Teller, heard: Heard) -> bool {
    let sent = tell.send(Answered::Stream { id: *id, heard }).is_ok();
    if sent {
        let _ = wake.try_send(());
    }
    sent
}

fn read_events(
    stdout: impl Read + Send + 'static,
    told_once: Arc<AtomicBool>,
    teller: Teller,
) -> io::Result<()> {
    thread::Builder::new()
        .name("gh event".to_owned())
        .spawn(move || {
            each_line(stdout, |line| {
                if line.is_empty() || told_once.swap(true, Ordering::AcqRel) {
                    return true;
                }
                told(&teller, Heard::Event)
            });
        })?;
    Ok(())
}

fn read_said(stderr: impl Read + Send + 'static, teller: Teller) -> io::Result<()> {
    thread::Builder::new()
        .name("gh event".to_owned())
        .spawn(move || {
            let mut said = Vec::new();
            each_line(stderr, |line| {
                let line = String::from_utf8_lossy(line);
                if line.starts_with(LISTENING) {
                    said.clear();
                    return told(&teller, Heard::Listening);
                }
                if !line.is_empty() && !line.starts_with(NOT_REPLAYED) && said.len() < SAID_KEPT {
                    said.push(line.chars().take(SAID_LINE_MAX).collect());
                }
                true
            });
            told(&teller, Heard::Ended { said });
        })?;
    Ok(())
}

fn each_line(pipe: impl Read, mut each: impl FnMut(&[u8]) -> bool) {
    let mut reader = BufReader::new(pipe);
    let mut line = Vec::new();
    loop {
        line.clear();
        match (&mut reader).take(LINE_MAX).read_until(b'\n', &mut line) {
            Ok(0) => return,
            Ok(_) => {
                if !each(line.trim_ascii()) {
                    return;
                }
            }
            Err(error) if error.kind() == io::ErrorKind::Interrupted => {}
            Err(_) => return,
        }
    }
}

fn locked(children: &Mutex<Children>) -> MutexGuard<'_, Children> {
    children.lock().unwrap_or_else(PoisonError::into_inner)
}

#[cfg(test)]
mod tests {
    use super::{EVENTS, Failure, each_line, failure};

    fn said(lines: &[&str]) -> Vec<String> {
        lines.iter().map(|line| (*line).to_owned()).collect()
    }

    #[test]
    fn the_events_listened_to_are_one_sorted_set() {
        let mut sorted = EVENTS.to_vec();
        sorted.sort_unstable();
        sorted.dedup();
        assert_eq!(
            sorted, EVENTS,
            "one subscription is shared by every listener"
        );
        assert!(
            !EVENTS.iter().any(|event| event.contains("review")),
            "reviews are not listened to until lune shows them"
        );
    }

    #[test]
    fn an_old_gh_or_a_refusal_turns_streams_off_and_anything_else_retries_one() {
        let old = said(&["unknown command \"event\" for \"gh\"", "", "Usage:"]);
        assert_eq!(
            failure(&old),
            Failure::Refused("unknown command \"event\" for \"gh\"".to_owned())
        );
        for code in ["401", "403", "422"] {
            let line = format!("HTTP {code}: no (https://api.github.com/event-subscriptions)");
            assert_eq!(failure(&said(&[&line])), Failure::Refused(line.clone()));
        }
        let lost = said(&["connection reset by peer"]);
        assert_eq!(
            failure(&lost),
            Failure::Broke("connection reset by peer".to_owned())
        );
        assert_eq!(failure(&[]), Failure::Broke("nothing".to_owned()));
        let lapsed = said(&["Timed out waiting for events."]);
        assert_eq!(failure(&lapsed), Failure::Lapsed);
    }

    #[test]
    fn lines_longer_than_their_bound_are_read_in_parts() {
        let long = vec![b'x'; usize::try_from(super::LINE_MAX).unwrap() + 10];
        let mut said = long.clone();
        said.extend_from_slice(b"\nnext\n");
        let mut heard = Vec::new();
        each_line(said.as_slice(), |line| {
            heard.push(line.len());
            true
        });
        assert_eq!(heard, [long.len() - 10, 10, 4]);
    }
}

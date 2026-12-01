use std::cmp::Reverse;
use std::collections::{BTreeMap, HashMap};
use std::io::{self, BufRead, BufReader, Read};
use std::mem;
use std::process::{Command, Stdio};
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

const LINE_BYTES_MAX: u64 = 64 * 1024;

const SAID_LINES_MAX: usize = 4;

const SAID_LINE_CHARS_MAX: usize = 512;

const LISTENING: &str = "Listening for events";

const NOT_REPLAYED: &str = "Changes made before this point";

const LAPSED: &str = "Timed out waiting for events";

const UNSUPPORTED: &str = "unknown command \"event\"";

const REFUSED: [&str; 3] = ["HTTP 401", "HTTP 403", "HTTP 422"];

const _: () = assert!(STREAMS_MAX > 0);
const _: () = assert!(RETRY_FIRST.as_nanos() <= RETRY_MAX.as_nanos());
const _: () = assert!(GATHER.as_nanos() < RETRY_FIRST.as_nanos());
const _: () = assert!(SAID_LINES_MAX > 0);

pub(super) type Id = u64;

#[derive(Debug, PartialEq, Eq)]
pub(super) enum Heard {
    Listening,
    Event,
    Ended(Failure),
}

pub(super) struct Wanted {
    pub(super) page: PullPage,
    pub(super) pending: bool,
}

enum Children {
    Running(HashMap<String, Live>),
    Ended,
}

#[derive(Clone)]
pub struct Listeners(Arc<Mutex<Children>>);

impl Default for Listeners {
    fn default() -> Listeners {
        Listeners(Arc::new(Mutex::new(Children::Running(HashMap::new()))))
    }
}

impl Listeners {
    pub fn end(&self) {
        let ended = mem::replace(&mut *locked(&self.0), Children::Ended);
        if let Children::Running(live) = ended {
            for (_, live) in live {
                stop(live.alone);
            }
        }
    }

    fn live<T>(&self, each: impl FnOnce(&mut HashMap<String, Live>) -> T) -> Option<T> {
        match &mut *locked(&self.0) {
            Children::Running(live) => Some(each(live)),
            Children::Ended => None,
        }
    }

    fn of<T>(&self, id: Id, each: impl FnOnce(&mut Live) -> T) -> Option<T> {
        let found =
            |live: &mut HashMap<String, Live>| live.values_mut().find(|it| it.id == id).map(each);
        self.live(found).flatten()
    }

    fn remove(&self, id: Id) -> Option<Live> {
        let removed = |live: &mut HashMap<String, Live>| {
            let url = live.iter().find(|(_, it)| it.id == id)?.0.clone();
            live.remove(&url)
        };
        self.live(removed).flatten()
    }
}

#[derive(Default)]
struct InFlight {
    event: AtomicBool,
    listening: AtomicBool,
}

struct Live {
    id: Id,
    page: PullPage,
    listening: bool,
    in_flight: Arc<InFlight>,
    alone: Alone,
}

#[derive(Clone, Debug, PartialEq, Eq)]
struct Retry {
    at: Instant,
    wait: Duration,
    why: String,
}

#[derive(Clone, Debug, PartialEq, Eq)]
struct Off {
    until: Instant,
    why: String,
}

#[derive(Debug, PartialEq, Eq)]
pub(super) enum Failure {
    Lapsed,
    Refused(String),
    Broke(String),
    Silent,
    Unread(String),
}

pub(super) struct Streams {
    children: Listeners,
    tell: Sender<Answered>,
    wake: SyncSender<()>,
    ids: Id,
    retries: HashMap<String, Retry>,
    off: Option<Off>,
}

impl Streams {
    pub(super) fn new(tell: Sender<Answered>, wake: SyncSender<()>) -> Streams {
        Streams {
            children: Listeners::default(),
            tell,
            wake,
            ids: 0,
            retries: HashMap::new(),
            off: None,
        }
    }

    pub(super) fn listeners(&self) -> Listeners {
        self.children.clone()
    }

    pub(super) fn listening(&self, page: &PullPage) -> bool {
        let listening = |live: &mut HashMap<String, Live>| {
            live.get(page.url()).is_some_and(|live| live.listening)
        };
        self.children.live(listening) == Some(true)
    }

    pub(super) fn want(&mut self, wanted: &[Wanted], now: Instant) {
        let is_wanted = |url: &str| wanted.iter().any(|it| it.page.url() == url);
        let unwanted = |live: &mut HashMap<String, Live>| {
            let unwanted: Vec<Live> = live
                .extract_if(|url, _| !is_wanted(url))
                .map(|(_, it)| it)
                .collect();
            unwanted
        };
        for live in self.children.live(unwanted).unwrap_or_default() {
            stop(live.alone);
        }
        self.retries.retain(|url, _| is_wanted(url));
        let most = match &self.off {
            None => STREAMS_MAX,
            Some(off) if now < off.until => 0,
            Some(_) => 1,
        };
        let mut fresh: BTreeMap<&str, (&PullPage, bool)> = BTreeMap::new();
        for it in wanted {
            if self.startable(&it.page, now) {
                fresh.entry(it.page.url()).or_insert((&it.page, false)).1 |= it.pending;
            }
        }
        let mut fresh: Vec<(&PullPage, bool)> = fresh.into_values().collect();
        fresh.sort_by_key(|&(_, pending)| Reverse(pending));
        for (page, _) in fresh {
            let room = |live: &mut HashMap<String, Live>| live.len() < most;
            if self.children.live(room) != Some(true) {
                break;
            }
            self.start(page, now);
        }
        self.children.live(|live| {
            assert!(live.len() <= STREAMS_MAX, "streams are bounded");
            assert!(
                live.keys().all(|url| is_wanted(url)),
                "only a wanted pull request is listened to"
            );
        });
    }

    pub(super) fn heard(&mut self, id: Id, heard: Heard, now: Instant) -> Option<PullPage> {
        match heard {
            Heard::Listening => {
                let page = self.children.of(id, |live| {
                    live.listening = true;
                    live.in_flight.listening.store(false, Ordering::Release);
                    live.page.clone()
                })?;
                self.retries.remove(page.url());
                self.off = None;
                Some(page)
            }
            Heard::Event => self.children.of(id, |live| {
                live.in_flight.event.store(false, Ordering::Release);
                live.page.clone()
            }),
            Heard::Ended(failure) => {
                if let Some(ended) = self.children.remove(id) {
                    stop(ended.alone);
                    self.failed(&ended.page, failure, now);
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
            .map(|off| off.until)
            .chain(retries)
            .filter(|at| now < *at)
            .min()
    }

    fn startable(&self, page: &PullPage, now: Instant) -> bool {
        if !page.is_on_github() {
            return false;
        }
        let live = |live: &mut HashMap<String, Live>| live.contains_key(page.url());
        if self.children.live(live) != Some(false) {
            return false;
        }
        self.retries
            .get(page.url())
            .is_none_or(|retry| retry.at <= now)
    }

    fn failed(&mut self, page: &PullPage, failure: Failure, now: Instant) {
        let url = page.url();
        let ended = match failure {
            Failure::Lapsed => return,
            Failure::Refused(why) => {
                let why = format!("gh event listen said {why:?}, so pull requests are polled");
                self.off = Some(Off {
                    until: now + OFF,
                    why,
                });
                return;
            }
            Failure::Broke(why) => format!("said {why:?}"),
            Failure::Silent => "ended saying nothing".to_owned(),
            Failure::Unread(error) => format!("could not be read: {error}"),
        };
        let longer = |retry: &Retry| retry.wait.saturating_mul(2).min(RETRY_MAX);
        let wait = self.retries.get(url).map_or(RETRY_FIRST, longer);
        assert!(RETRY_FIRST <= wait, "a retry waits at least its first wait");
        assert!(wait <= RETRY_MAX, "a retry waits at most its longest wait");
        let why =
            format!("gh event listen on {url} {ended}, so it is polled until it listens again");
        let retry = Retry {
            at: now + wait,
            wait,
            why,
        };
        self.retries.insert(url.to_owned(), retry);
    }

    fn start(&mut self, page: &PullPage, now: Instant) {
        assert!(page.is_on_github(), "only github.com sends events");
        let url = page.url();
        let lasts = format!("{}s", LASTS.as_secs());
        let events = EVENTS.join(",");
        let mut gh = Command::new("gh");
        git::local(gh.args(["event", "listen", "--follow", "--resource", url]))
            .args(["--event", &events, "--timeout", &lasts])
            .stdin(Stdio::null())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped());
        #[cfg(target_os = "linux")]
        crate::program::ends_with_its_starter(&mut gh);
        let id = self.ids;
        self.ids = self.ids.checked_add(1).expect("stream ids fit a u64");
        let in_flight = Arc::new(InFlight::default());
        let mut children = locked(&self.children.0);
        let Children::Running(live) = &mut *children else {
            return;
        };
        assert!(!live.contains_key(url), "a pull request has one stream");
        assert!(live.len() < STREAMS_MAX, "streams are bounded");
        let mut alone = match Alone::started(&mut gh) {
            Ok(alone) => alone,
            Err(error) => {
                drop(children);
                self.off = Some(Off {
                    until: now + OFF,
                    why: format!(
                        "gh event listen could not start: {error}, so pull requests are polled"
                    ),
                });
                return;
            }
        };
        let child = alone.child();
        let stdout = child.stdout.take().expect("its stdout is piped");
        let stderr = child.stderr.take().expect("its stderr is piped");
        let (tell, wake) = (self.tell.clone(), self.wake.clone());
        let teller = (id, tell, wake);
        let events = read_events(stdout, Arc::clone(&in_flight), teller.clone());
        let said = events.and_then(|()| read_said(stderr, Arc::clone(&in_flight), teller));
        if let Err(error) = said {
            drop(children);
            stop(alone);
            self.failed(page, Failure::Unread(error.to_string()), now);
            return;
        }
        let started = Live {
            id,
            page: page.clone(),
            listening: false,
            in_flight,
            alone,
        };
        live.insert(url.to_owned(), started);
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
        return Failure::Silent;
    };
    let refused = REFUSED.iter().any(|code| first.contains(code));
    if first.starts_with(UNSUPPORTED) || refused {
        return Failure::Refused(first.clone());
    }
    Failure::Broke(first.clone())
}

fn stop(alone: Alone) {
    let Err(error) = alone.signal(Signal::KILL) else {
        reap(alone);
        return;
    };
    log::say(&format!(
        "gh event listen could not be ended, so it ends at its timeout: {error}"
    ));
    let reaping = thread::Builder::new()
        .name("gh event".to_owned())
        .spawn(move || reap(alone));
    if let Err(error) = reaping {
        log::say(&format!("gh event listen could not be waited for: {error}"));
    }
}

fn reap(mut alone: Alone) {
    if let Err(error) = alone.child().wait() {
        log::say(&format!("gh event listen could not be waited for: {error}"));
    }
}

type Teller = (Id, Sender<Answered>, SyncSender<()>);

fn send_heard((id, tell, wake): &Teller, heard: Heard) -> bool {
    let sent = tell.send(Answered::Stream { id: *id, heard }).is_ok();
    if sent {
        let _ = wake.try_send(());
    }
    sent
}

fn send_once(in_flight: &AtomicBool, teller: &Teller, heard: Heard) -> bool {
    if in_flight.swap(true, Ordering::AcqRel) {
        return true;
    }
    send_heard(teller, heard)
}

fn read_events(
    stdout: impl Read + Send + 'static,
    in_flight: Arc<InFlight>,
    teller: Teller,
) -> io::Result<()> {
    thread::Builder::new()
        .name("gh event".to_owned())
        .spawn(move || {
            let read = each_line(stdout, |line| {
                if line.is_empty() {
                    return true;
                }
                send_once(&in_flight.event, &teller, Heard::Event)
            });
            if let Err(error) = read {
                send_heard(&teller, Heard::Ended(Failure::Unread(error.to_string())));
            }
        })?;
    Ok(())
}

fn read_said(
    stderr: impl Read + Send + 'static,
    in_flight: Arc<InFlight>,
    teller: Teller,
) -> io::Result<()> {
    thread::Builder::new()
        .name("gh event".to_owned())
        .spawn(move || {
            let mut said: Vec<String> = Vec::new();
            let read = each_line(stderr, |line| {
                let line = String::from_utf8_lossy(line);
                if line.starts_with(LISTENING) {
                    said.clear();
                    return send_once(&in_flight.listening, &teller, Heard::Listening);
                }
                if line.is_empty() {
                    return true;
                }
                if line.starts_with(NOT_REPLAYED) {
                    return true;
                }
                if said.len() < SAID_LINES_MAX {
                    said.push(line.chars().take(SAID_LINE_CHARS_MAX).collect());
                }
                true
            });
            assert!(said.len() <= SAID_LINES_MAX, "what gh said is bounded");
            let ended = match read {
                Err(error) if said.is_empty() => Failure::Unread(error.to_string()),
                Ok(()) | Err(_) => failure(&said),
            };
            send_heard(&teller, Heard::Ended(ended));
        })?;
    Ok(())
}

fn each_line(pipe: impl Read, mut each: impl FnMut(&[u8]) -> bool) -> io::Result<()> {
    let mut reader = BufReader::new(pipe);
    let mut line = Vec::new();
    loop {
        line.clear();
        match (&mut reader)
            .take(LINE_BYTES_MAX)
            .read_until(b'\n', &mut line)
        {
            Ok(0) => return Ok(()),
            Ok(_) => {
                if !each(line.trim_ascii()) {
                    return Ok(());
                }
            }
            Err(error) if error.kind() == io::ErrorKind::Interrupted => {}
            Err(error) => return Err(error),
        }
    }
}

fn locked(children: &Mutex<Children>) -> MutexGuard<'_, Children> {
    children.lock().unwrap_or_else(PoisonError::into_inner)
}

#[cfg(test)]
mod tests {
    use std::io::{self, Read};

    use super::{EVENTS, Failure, LINE_BYTES_MAX, each_line, failure};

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
        assert_eq!(failure(&[]), Failure::Silent);
        let lapsed = said(&["Timed out waiting for events."]);
        assert_eq!(failure(&lapsed), Failure::Lapsed);
    }

    #[test]
    fn lines_longer_than_their_bound_are_read_in_parts() {
        let long = vec![b'x'; usize::try_from(LINE_BYTES_MAX).unwrap() + 10];
        let mut said = long.clone();
        said.extend_from_slice(b"\nnext\n");
        let mut heard = Vec::new();
        each_line(said.as_slice(), |line| {
            heard.push(line.len());
            true
        })
        .unwrap();
        assert_eq!(heard, [long.len() - 10, 10, 4]);
    }

    struct Breaks {
        said: bool,
    }

    impl Read for Breaks {
        fn read(&mut self, buffer: &mut [u8]) -> io::Result<usize> {
            if self.said {
                return Err(io::Error::other("the pipe broke"));
            }
            self.said = true;
            buffer[..2].copy_from_slice(b"a\n");
            Ok(2)
        }
    }

    #[test]
    fn a_pipe_that_fails_says_why_its_lines_stopped() {
        let mut heard = Vec::new();
        let read = each_line(Breaks { said: false }, |line| {
            heard.push(line.to_vec());
            true
        });
        assert_eq!(heard, [b"a".to_vec()]);
        assert_eq!(read.unwrap_err().to_string(), "the pipe broke");
    }
}

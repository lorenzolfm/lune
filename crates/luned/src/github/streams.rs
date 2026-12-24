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
use serde::Deserialize;

use super::Answered;
use crate::git;
use crate::log;
use crate::program::Alone;

pub(super) const EVENTS: [&str; 5] = [
    "com.github.pull_request.check_suite.status.changed.v1",
    "com.github.pull_request.head.changed.v1",
    "com.github.pull_request.merge_conflict.v1",
    "com.github.pull_request.review.submitted.v1",
    "com.github.pull_request.state.changed.v1",
];

const EVENT_PREFIX: &str = "com.github.pull_request.";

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

const NOT_REPLAYED: [&str; 2] = [
    "Changes made before this point",
    "Changes made since the previous subscription ended",
];

const DETACHED: [&str; 4] = [
    "Event stream ",
    "Could not attach the event stream",
    "Could not create the subscription",
    "Subscription ",
];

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
    Detached,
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
                super::client::shared().set_stream_listening(live.page.url(), false);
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
struct Told {
    attached: AtomicBool,
    event: AtomicBool,
    listening: AtomicBool,
    detached: AtomicBool,
}

struct Live {
    id: Id,
    page: PullPage,
    told: Arc<Told>,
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
    checked: Option<Instant>,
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
            checked: None,
        }
    }

    pub(super) fn listeners(&self) -> Listeners {
        self.children.clone()
    }

    pub(super) fn listening(&self, page: &PullPage) -> bool {
        let listening = |live: &mut HashMap<String, Live>| {
            let attached = |live: &Live| live.told.attached.load(Ordering::Acquire);
            live.get(page.url()).is_some_and(attached)
        };
        self.children.live(listening) == Some(true)
    }

    pub(super) fn want(&mut self, wanted: &[Wanted], now: Instant) {
        assert!(
            self.checked.is_none_or(|was| was <= now),
            "stream checks move forward in time"
        );
        self.checked = Some(now);
        let is_wanted = |url: &str| wanted.iter().any(|it| it.page.url() == url);
        let unwanted = |live: &mut HashMap<String, Live>| {
            let unwanted: Vec<Live> = live
                .extract_if(|url, _| !is_wanted(url))
                .map(|(_, it)| it)
                .collect();
            unwanted
        };
        for live in self.children.live(unwanted).unwrap_or_default() {
            super::client::shared().set_stream_listening(live.page.url(), false);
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
                    live.told.listening.swap(false, Ordering::AcqRel);
                    live.page.clone()
                })?;
                super::client::shared().set_stream_listening(page.url(), true);
                super::client::shared().invalidate_pull(&page);
                self.retries.remove(page.url());
                self.off = None;
                Some(page)
            }
            Heard::Detached => {
                if let Some(page) = self.children.of(id, |live| {
                    live.told.detached.swap(false, Ordering::AcqRel);
                    live.page.clone()
                }) {
                    super::client::shared().set_stream_listening(page.url(), false);
                }
                None
            }
            Heard::Event => self.children.of(id, |live| {
                live.told.event.store(false, Ordering::Release);
                super::client::shared().invalidate_pull(&live.page);
                live.page.clone()
            }),
            Heard::Ended(failure) => {
                if let Some(ended) = self.children.remove(id) {
                    super::client::shared().set_stream_listening(ended.page.url(), false);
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

    pub(super) fn next(&self) -> Option<Instant> {
        let retries = self.retries.values().map(|retry| retry.at);
        self.off
            .iter()
            .map(|off| off.until)
            .chain(retries)
            .filter(|at| self.checked.is_none_or(|checked| checked < *at))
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
        let told = Arc::new(Told::default());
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
        let events = read_events(stdout, url.to_owned(), Arc::clone(&told), teller.clone());
        let said = events.and_then(|()| read_said(stderr, Arc::clone(&told), teller));
        if let Err(error) = said {
            drop(children);
            stop(alone);
            self.failed(page, Failure::Unread(error.to_string()), now);
            return;
        }
        let started = Live {
            id,
            page: page.clone(),
            told,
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

#[derive(Deserialize)]
struct Event {
    #[serde(rename = "type")]
    kind: String,
    #[serde(default)]
    data: Option<EventData>,
}

#[derive(Deserialize)]
struct EventData {
    #[serde(default)]
    conclusion: Option<String>,
}

fn event_said(line: &[u8], url: &str) -> String {
    let Ok(event) = serde_json::from_slice::<Event>(line) else {
        let line = bounded(&String::from_utf8_lossy(line));
        return format!("event that does not read on {url}: {line}");
    };
    let kind = event.kind.strip_prefix(EVENT_PREFIX).unwrap_or(&event.kind);
    let conclusion = event.data.and_then(|data| data.conclusion);
    let said = match conclusion {
        Some(conclusion) => format!("event {kind} ({conclusion}) on {url}"),
        None => format!("event {kind} on {url}"),
    };
    bounded(&said)
}

fn read_events(
    stdout: impl Read + Send + 'static,
    url: String,
    told: Arc<Told>,
    teller: Teller,
) -> io::Result<()> {
    thread::Builder::new()
        .name("gh event".to_owned())
        .spawn(move || {
            let read = each_line(stdout, |line| {
                if line.is_empty() {
                    return true;
                }
                log::say(&event_said(line, &url));
                send_once(&told.event, &teller, Heard::Event)
            });
            if let Err(error) = read {
                send_heard(&teller, Heard::Ended(Failure::Unread(error.to_string())));
            }
        })?;
    Ok(())
}

#[derive(Debug, PartialEq, Eq)]
enum Line {
    Listening,
    Detached,
    Other,
}

#[derive(Default)]
struct Stderr {
    said: Vec<String>,
    detached: Option<String>,
}

impl Stderr {
    fn hear(&mut self, line: &str) -> Line {
        if line.starts_with(LISTENING) {
            self.said.clear();
            self.detached = None;
            return Line::Listening;
        }
        if DETACHED.iter().any(|it| line.starts_with(it)) {
            self.detached = Some(bounded(line));
            return Line::Detached;
        }
        if line.is_empty() || NOT_REPLAYED.iter().any(|it| line.starts_with(it)) {
            return Line::Other;
        }
        if self.said.len() < SAID_LINES_MAX {
            self.said.push(bounded(line));
        }
        assert!(self.said.len() <= SAID_LINES_MAX, "what gh said is bounded");
        Line::Other
    }

    fn ended(self, read: io::Result<()>) -> Failure {
        let ended = match read {
            Err(error) if self.said.is_empty() => Failure::Unread(error.to_string()),
            Ok(()) | Err(_) => failure(&self.said),
        };
        match (ended, self.detached) {
            (Failure::Lapsed, Some(detached)) => Failure::Broke(detached),
            (ended, _) => ended,
        }
    }
}

fn bounded(line: &str) -> String {
    line.chars().take(SAID_LINE_CHARS_MAX).collect()
}

fn read_said(
    stderr: impl Read + Send + 'static,
    told: Arc<Told>,
    teller: Teller,
) -> io::Result<()> {
    thread::Builder::new()
        .name("gh event".to_owned())
        .spawn(move || {
            let mut heard = Stderr::default();
            let read = each_line(stderr, |line| {
                match heard.hear(&String::from_utf8_lossy(line)) {
                    Line::Listening => {
                        told.attached.store(true, Ordering::Release);
                        send_once(&told.listening, &teller, Heard::Listening)
                    }
                    Line::Detached => {
                        told.attached.store(false, Ordering::Release);
                        send_once(&told.detached, &teller, Heard::Detached)
                    }
                    Line::Other => true,
                }
            });
            send_heard(&teller, Heard::Ended(heard.ended(read)));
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
    use std::process::{Command, Stdio};
    use std::sync::{Arc, mpsc};
    use std::time::{Duration, Instant};

    use lune_domain::flows::GitOid;
    use lune_protocol::github::{PullPage, PullRequest, State};

    use super::{
        EVENTS, Failure, Heard, LINE_BYTES_MAX, Line, Live, OFF, RETRY_FIRST, SAID_LINE_CHARS_MAX,
        Stderr, Streams, Told, Wanted, each_line, event_said, failure,
    };
    use crate::github::{Closes, Pulled, RepositoryName, client};
    use crate::program::Alone;

    fn said(lines: &[&str]) -> Vec<String> {
        lines.iter().map(|line| (*line).to_owned()).collect()
    }

    #[test]
    fn an_event_is_said_by_its_type_and_conclusion() {
        let url = "https://github.com/owner/repo/pull/7";
        let said = |line: &str| event_said(line.as_bytes(), url);
        let suite = r#"{"type":"com.github.pull_request.check_suite.status.changed.v1",
            "data":{"api_url":"https://api.github.com/repos/owner/repo/check-suites/1",
            "conclusion":"failure"}}"#;
        assert_eq!(
            said(&suite.replace('\n', "")),
            format!("event check_suite.status.changed.v1 (failure) on {url}")
        );
        assert_eq!(
            said(r#"{"type":"com.github.pull_request.head.changed.v1","data":{}}"#),
            format!("event head.changed.v1 on {url}")
        );
        assert_eq!(
            said(r#"{"type":"dev.other.event"}"#),
            format!("event dev.other.event on {url}")
        );
        assert_eq!(
            said("not an event"),
            format!("event that does not read on {url}: not an event")
        );
        let long = format!(r#"{{"type":"{}"}}"#, "x".repeat(2 * SAID_LINE_CHARS_MAX));
        assert_eq!(said(&long).chars().count(), SAID_LINE_CHARS_MAX);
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
            EVENTS.contains(&"com.github.pull_request.review.submitted.v1"),
            "submitted reviews are listened to for watched PR review cycles"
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

    fn heard(lines: &[&str]) -> (Vec<Line>, Stderr) {
        let mut stderr = Stderr::default();
        let heard = lines.iter().map(|line| stderr.hear(line)).collect();
        (heard, stderr)
    }

    #[test]
    fn gh_is_detached_from_its_reconnect_until_it_listens_again() {
        let (lines, stderr) = heard(&[
            "Listening for events.",
            "Changes made before this point are not reported; read the current state now.",
            "Event stream closed, reconnecting.",
            "Could not attach the event stream, retrying: HTTP 502 (https://api.github.com)",
            "Subscription expired, creating it again.",
            "Listening for events on a new subscription.",
            "Changes made since the previous subscription ended are not reported; read the current state now.",
        ]);
        assert_eq!(
            lines,
            [
                Line::Listening,
                Line::Other,
                Line::Detached,
                Line::Detached,
                Line::Detached,
                Line::Listening,
                Line::Other,
            ]
        );
        assert_eq!(stderr.ended(Ok(())), Failure::Silent);
    }

    #[test]
    fn what_gh_says_as_it_reconnects_does_not_hide_why_it_ended() {
        let (_, after_reconnects) = heard(&[
            "Listening for events.",
            "Event stream ended (server_shutdown), reconnecting.",
            "Event stream failed, reconnecting: unexpected EOF",
            "Event stream closed, reconnecting.",
            "Could not attach the event stream, retrying: HTTP 503",
            "access forbidden: HTTP 403: Forbidden (https://api.github.com/event-subscriptions)",
        ]);
        assert_eq!(
            after_reconnects.ended(Ok(())),
            Failure::Refused(
                "access forbidden: HTTP 403: Forbidden (https://api.github.com/event-subscriptions)"
                    .to_owned()
            )
        );
        let reconnects = [
            "Listening for events.",
            "Event stream closed, reconnecting.",
            "Listening for events.",
            "Event stream closed, reconnecting.",
            "Listening for events.",
            "Event stream closed, reconnecting.",
            "Event stream closed, reconnecting.",
            "Event stream closed, reconnecting.",
            "Event stream closed, reconnecting.",
            "Listening for events.",
            "Timed out waiting for events.",
        ];
        assert_eq!(heard(&reconnects).1.ended(Ok(())), Failure::Lapsed);
    }

    #[test]
    fn a_stream_that_times_out_while_detached_broke() {
        let (_, stderr) = heard(&[
            "Listening for events.",
            "Event stream failed, reconnecting: no data received for 45s",
            "Could not attach the event stream, retrying: HTTP 503",
            "Timed out waiting for events.",
        ]);
        assert_eq!(
            stderr.ended(Ok(())),
            Failure::Broke("Could not attach the event stream, retrying: HTTP 503".to_owned())
        );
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

    #[test]
    fn a_retry_or_off_deadline_crossing_between_want_and_sleep_is_not_dropped() {
        let (tell, _answers) = mpsc::channel();
        let (wake, _woken) = mpsc::sync_channel(1);
        let mut streams = Streams::new(tell, wake);
        let page = PullPage::parse("https://github.com/owner/repo/pull/7").unwrap();
        let wanted = [Wanted {
            page: page.clone(),
            pending: false,
        }];
        let t0 = Instant::now();
        streams.failed(&page, Failure::Broke("reset".to_owned()), t0);
        let retry_at = t0 + RETRY_FIRST;
        let before = retry_at.checked_sub(Duration::from_millis(1)).unwrap();
        let after = retry_at + Duration::from_millis(1);

        streams.want(&wanted, before);
        assert_eq!(
            streams.next(),
            Some(retry_at),
            "retry skipped by want(before) must still wake when now has crossed retry_at"
        );
        assert_eq!(retry_at.saturating_duration_since(after), Duration::ZERO);

        streams.children.end();
        streams.want(&wanted, retry_at);
        assert_eq!(
            streams.next(),
            None,
            "retry already checked at retry_at must not spin-wake"
        );

        let (tell, _answers) = mpsc::channel();
        let (wake, _woken) = mpsc::sync_channel(1);
        let mut streams = Streams::new(tell, wake);
        streams.failed(&page, Failure::Refused("HTTP 403".to_owned()), t0);
        let off_until = t0 + OFF;
        streams.want(
            &wanted,
            off_until.checked_sub(Duration::from_millis(1)).unwrap(),
        );
        assert_eq!(
            streams.next(),
            Some(off_until),
            "off deadline skipped by want must still wake"
        );
        streams.want(&[], off_until);
        assert_eq!(
            streams.next(),
            None,
            "off deadline already checked must not spin-wake"
        );
    }

    #[test]
    fn hearing_listening_invalidates_cached_pull_and_ignores_stale_ids() {
        let (tell, _answers) = mpsc::channel();
        let (wake, _woken) = mpsc::sync_channel(1);
        let mut streams = Streams::new(tell, wake);
        let page =
            PullPage::parse("https://github.com/owner/streams-listening-cache-invalidation/pull/7")
                .unwrap();
        let repo = RepositoryName::of_page(&page);
        let pulled = Pulled {
            pull_request: PullRequest {
                page: page.clone(),
                state: State::Open {
                    draft: false,
                    checks: None,
                    mergeability: None,
                },
                stale: false,
            },
            base_name: "main".to_owned(),
            head_name: "fix".to_owned(),
            head: GitOid::parse("abcabcabcabcabcabcabcabcabcabcabcabcabca").unwrap(),
            author: None,
            head_repository: Some(repo.clone()),
            mergeable: lune_domain::flows::Mergeable::Unknown,
            merge_state: lune_domain::flows::MergeStateStatus::Unknown,
            closes: Closes::default(),
            statuses_pending: false,
            title: None,
        };
        let ttl = Duration::from_secs(15);
        client::shared().cache_pulled(&pulled);
        assert!(client::shared().cached_pull_by_page(&page, ttl).is_some());
        assert!(
            client::shared()
                .cached_pull_by_branch(&repo, &pulled.head_name, ttl)
                .is_some()
        );

        let now = Instant::now();
        streams.failed(&page, Failure::Broke("reset".to_owned()), now);
        streams.failed(&page, Failure::Refused("HTTP 403".to_owned()), now);
        assert!(streams.troubles().next().is_some());

        let mut command = Command::new("cat");
        command
            .stdin(Stdio::piped())
            .stdout(Stdio::null())
            .stderr(Stdio::null());
        let alone = Alone::started(&mut command).unwrap();
        let id = 42;
        streams.children.live(|live| {
            live.insert(
                page.url().to_owned(),
                Live {
                    id,
                    page: page.clone(),
                    told: Arc::new(Told::default()),
                    alone,
                },
            );
        });

        assert_eq!(streams.heard(id + 1, Heard::Listening, now), None);
        assert!(!client::shared().is_stream_listening(&page));
        assert!(client::shared().cached_pull_by_page(&page, ttl).is_some());
        assert!(
            client::shared()
                .cached_pull_by_branch(&repo, &pulled.head_name, ttl)
                .is_some()
        );

        assert_eq!(streams.heard(id, Heard::Listening, now), Some(page.clone()));
        assert!(client::shared().is_stream_listening(&page));
        assert!(client::shared().cached_pull_by_page(&page, ttl).is_none());
        assert!(
            client::shared()
                .cached_pull_by_branch(&repo, &pulled.head_name, ttl)
                .is_none()
        );
        assert!(streams.troubles().next().is_none());

        streams.children.end();
        assert!(!client::shared().is_stream_listening(&page));
        client::shared().invalidate_pull(&page);
    }
}

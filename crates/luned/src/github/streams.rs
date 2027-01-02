use std::cmp::Reverse;
use std::collections::{BTreeMap, HashMap, HashSet};
use std::io::{self, BufRead, BufReader, Read};
use std::mem;
use std::path::PathBuf;
use std::process::{Command, ExitStatus, Stdio};
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::mpsc::{Sender, SyncSender};
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};
use std::thread;
use std::time::{Duration, Instant};

use lune_protocol::github::{GitHubPullPage, PullPage};
use rustix::process::Signal;
use serde::Deserialize;

use super::Answered;
use crate::git;
use crate::log;
use crate::panics::{self, Panicked};
use crate::program::{self, Alone, Cancel, Ran, Wanted as ProgramWanted};

pub(super) const EVENTS: [&str; 6] = [
    "com.github.pull_request.check_suite.status.changed.v1",
    "com.github.pull_request.comment.created.v1",
    "com.github.pull_request.head.changed.v1",
    "com.github.pull_request.merge_conflict.v1",
    "com.github.pull_request.review.submitted.v1",
    "com.github.pull_request.state.changed.v1",
];

const EVENT_PREFIX: &str = "com.github.pull_request.";

pub(super) const STREAMS_MAX: usize = 32;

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

const LIMIT_EXCEEDED: &str = "subscription limit exceeded";

const REFUSED: [&str; 3] = ["HTTP 401", "HTTP 403", "HTTP 422"];

const SUBSCRIPTIONS_LIMIT: usize = 500;

const CLEANUP_PAGES_MAX: usize = 512;

const FOLLOWED_MAX: usize = 512;

const SUBSCRIPTION_ID_BYTES_MAX: usize = 256;

const CLEANUP_LIMIT: Duration = Duration::from_secs(30);

const CLEANUP_BATCH_LIMIT: Duration = Duration::from_secs(60);

const CLEANUP_WORKERS_MAX: usize = 8;

const _: () = assert!(STREAMS_MAX > 0);
const _: () = assert!(STREAMS_MAX <= 32);
const _: () = assert!(RETRY_FIRST.as_nanos() <= RETRY_MAX.as_nanos());
const _: () = assert!(GATHER.as_nanos() < RETRY_FIRST.as_nanos());
const _: () = assert!(SAID_LINES_MAX > 0);
const _: () = assert!(SUBSCRIPTIONS_LIMIT > 0);
const _: () = assert!(CLEANUP_PAGES_MAX > 0);
const _: () = assert!(super::client::FINISHED_PULLS_MAX <= CLEANUP_PAGES_MAX);
const _: () = assert!(FOLLOWED_MAX > 0);
const _: () = assert!(SUBSCRIPTION_ID_BYTES_MAX > 0);
const _: () = assert!(CLEANUP_LIMIT.as_secs() > 0);
const _: () = assert!(CLEANUP_LIMIT.as_secs() <= CLEANUP_BATCH_LIMIT.as_secs());
const _: () = assert!(CLEANUP_WORKERS_MAX > 0);
const _: () = assert!(CLEANUP_WORKERS_MAX <= 8);

pub(super) type Id = u64;

#[derive(Debug, PartialEq, Eq)]
pub(super) enum Heard {
    Listening,
    Detached,
    Event,
    Ended(Failure),
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub(super) enum Priority {
    Watched,
    PendingChecks,
    FlowWaiting,
    Landing,
}

pub(super) struct Wanted {
    pub(super) page: PullPage,
    pub(super) priority: Priority,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum CleanKind {
    Targeted,
    Sweep,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum FollowedState {
    Tentative,
    Confirmed,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct Followed {
    order: u64,
    state: FollowedState,
}

enum Children {
    Running(HashMap<String, Live>),
    Ended,
}

#[derive(Clone)]
pub struct Listeners {
    children: Arc<Mutex<Children>>,
    cancel: Arc<Cancel>,
}

impl Default for Listeners {
    fn default() -> Listeners {
        Listeners::new().0
    }
}

impl Listeners {
    fn new() -> (Listeners, ProgramWanted) {
        let (cancel, wanted) = program::cancel();
        let listeners = Listeners {
            children: Arc::new(Mutex::new(Children::Running(HashMap::new()))),
            cancel: Arc::new(cancel),
        };
        (listeners, wanted)
    }

    pub fn end(&self) {
        self.cancel.give_up();
        let ended = mem::replace(&mut *locked(&self.children), Children::Ended);
        if let Children::Running(live) = ended {
            for (_, live) in live {
                super::client::shared().set_stream_listening(live.page.url(), false);
                stop(live.alone);
            }
        }
    }

    fn live<T>(&self, each: impl FnOnce(&mut HashMap<String, Live>) -> T) -> Option<T> {
        match &mut *locked(&self.children) {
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

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
enum CleanupWorker {
    #[default]
    Idle,
    Running {
        sweep: bool,
    },
}

#[derive(Default)]
struct CleanupState {
    targets: HashSet<GitHubPullPage>,
    worker: CleanupWorker,
}

impl CleanupState {
    fn enqueue(&mut self, pages: &[GitHubPullPage]) {
        for page in pages {
            if self.targets.len() >= CLEANUP_PAGES_MAX {
                break;
            }
            self.targets.insert(page.clone());
        }
        assert!(self.targets.len() <= CLEANUP_PAGES_MAX);
    }
}

struct CleanupGuard {
    state: Arc<Mutex<CleanupState>>,
    wanted: ProgramWanted,
    tell: Sender<Answered>,
    wake: SyncSender<()>,
    pending_sweep: bool,
    finished: bool,
}

impl CleanupGuard {
    fn finish(mut self) {
        self.finished = true;
    }
}

impl Drop for CleanupGuard {
    fn drop(&mut self) {
        if self.finished {
            return;
        }
        let queued_sweep = {
            let mut state = locked_cleanup(&self.state);
            let queued = matches!(state.worker, CleanupWorker::Running { sweep: true });
            state.worker = CleanupWorker::Idle;
            queued
        };
        if (self.pending_sweep || queued_sweep)
            && self.wanted.still()
            && self
                .tell
                .send(Answered::StreamCleaned {
                    kind: CleanKind::Sweep,
                    deleted: 0,
                })
                .is_ok()
        {
            let _ = self.wake.try_send(());
        }
    }
}

struct Cleanup {
    state: Arc<Mutex<CleanupState>>,
    wanted: ProgramWanted,
    tell: Sender<Answered>,
    wake: SyncSender<()>,
}

impl Cleanup {
    fn new(wanted: ProgramWanted, tell: Sender<Answered>, wake: SyncSender<()>) -> Cleanup {
        Cleanup {
            state: Arc::new(Mutex::new(CleanupState::default())),
            wanted,
            tell,
            wake,
        }
    }

    fn drop_wanted(&self, wanted: &HashSet<GitHubPullPage>) {
        if wanted.is_empty() {
            return;
        }
        let mut state = locked_cleanup(&self.state);
        state.targets.retain(|page| !wanted.contains(page));
    }

    fn delete_all(&self, pages: &[GitHubPullPage]) {
        if pages.is_empty() || !self.wanted.still() {
            return;
        }
        let spawn = {
            let mut state = locked_cleanup(&self.state);
            state.enqueue(pages);
            if state.targets.is_empty() || matches!(state.worker, CleanupWorker::Running { .. }) {
                false
            } else {
                state.worker = CleanupWorker::Running { sweep: false };
                true
            }
        };
        if spawn && !self.spawn_worker() {
            locked_cleanup(&self.state).worker = CleanupWorker::Idle;
        }
    }

    fn sweep(&self, pages: &[GitHubPullPage]) -> bool {
        if !self.wanted.still() {
            return false;
        }
        let spawn = {
            let mut state = locked_cleanup(&self.state);
            state.enqueue(pages);
            let empty = state.targets.is_empty();
            match &mut state.worker {
                CleanupWorker::Idle if empty => return false,
                CleanupWorker::Idle => {
                    state.worker = CleanupWorker::Running { sweep: true };
                    true
                }
                CleanupWorker::Running { sweep } => {
                    *sweep = true;
                    false
                }
            }
        };
        if spawn && !self.spawn_worker() {
            locked_cleanup(&self.state).worker = CleanupWorker::Idle;
            return false;
        }
        true
    }

    fn spawn_worker(&self) -> bool {
        let state = Arc::clone(&self.state);
        let wanted = self.wanted.clone();
        let tell = self.tell.clone();
        let wake = self.wake.clone();
        let spawned = thread::Builder::new()
            .name("gh event clean".to_owned())
            .spawn(move || {
                let mut guard = CleanupGuard {
                    state,
                    wanted,
                    tell,
                    wake,
                    pending_sweep: false,
                    finished: false,
                };
                loop {
                    let (targets, kind) = {
                        let mut state = locked_cleanup(&guard.state);
                        let sweep = match &mut state.worker {
                            CleanupWorker::Running { sweep } => mem::replace(sweep, false),
                            CleanupWorker::Idle => {
                                unreachable!("a running cleanup worker owns the running state");
                            }
                        };
                        if !guard.wanted.still() || (state.targets.is_empty() && !sweep) {
                            state.worker = CleanupWorker::Idle;
                            drop(state);
                            guard.finish();
                            return;
                        }
                        let kind = if sweep {
                            CleanKind::Sweep
                        } else {
                            CleanKind::Targeted
                        };
                        (mem::take(&mut state.targets), kind)
                    };
                    assert!(
                        !targets.is_empty() || kind == CleanKind::Sweep,
                        "cleanup worker wakes only for targets or a sweep"
                    );
                    guard.pending_sweep = kind == CleanKind::Sweep;
                    let deleted = if targets.is_empty() {
                        0
                    } else {
                        panics::contained(|| delete_subscriptions(&targets, &guard.wanted))
                            .unwrap_or_else(|Panicked| {
                                log::say("gh event subscription cleanup panicked");
                                0
                            })
                    };
                    if !guard.wanted.still() {
                        locked_cleanup(&guard.state).worker = CleanupWorker::Idle;
                        guard.finish();
                        return;
                    }
                    if kind == CleanKind::Sweep || deleted > 0 {
                        let sent = guard
                            .tell
                            .send(Answered::StreamCleaned { kind, deleted })
                            .is_ok();
                        guard.pending_sweep = false;
                        if sent {
                            let _ = guard.wake.try_send(());
                        } else {
                            locked_cleanup(&guard.state).worker = CleanupWorker::Idle;
                            guard.finish();
                            return;
                        }
                    } else {
                        guard.pending_sweep = false;
                    }
                }
            });
        match spawned {
            Ok(_) => true,
            Err(error) => {
                log::say(&format!(
                    "gh event subscription cleanup could not start: {error}"
                ));
                false
            }
        }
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
enum Off {
    Refused {
        until: Instant,
        why: String,
        probe: Option<Id>,
        since_id: Id,
    },
    Sweeping {
        fallback_until: Instant,
        why: String,
        freed: bool,
    },
    ProbingAfterSweep {
        why: String,
        probe: Option<Id>,
        since_id: Id,
    },
    LimitExhausted {
        until: Instant,
        why: String,
        probe: Option<Id>,
        since_id: Id,
    },
}

impl Off {
    fn why(&self) -> &str {
        match self {
            Off::Refused { why, .. }
            | Off::Sweeping { why, .. }
            | Off::ProbingAfterSweep { why, .. }
            | Off::LimitExhausted { why, .. } => why.as_str(),
        }
    }

    fn wake_at(&self) -> Option<Instant> {
        match self {
            Off::Refused { until, .. } | Off::LimitExhausted { until, .. } => Some(*until),
            Off::Sweeping { .. } | Off::ProbingAfterSweep { .. } => None,
        }
    }

    fn probe_slot(&mut self, now: Instant, live_has: impl Fn(Id) -> bool) -> bool {
        match self {
            Off::Sweeping { .. } => false,
            Off::Refused { until, .. } | Off::LimitExhausted { until, .. } if now < *until => false,
            Off::Refused { probe, .. }
            | Off::ProbingAfterSweep { probe, .. }
            | Off::LimitExhausted { probe, .. } => {
                if let Some(id) = *probe
                    && !live_has(id)
                {
                    *probe = None;
                }
                probe.is_none()
            }
        }
    }

    fn set_probe(&mut self, id: Id) {
        match self {
            Off::Refused { probe, .. }
            | Off::ProbingAfterSweep { probe, .. }
            | Off::LimitExhausted { probe, .. } => {
                assert!(probe.is_none(), "at most one probe stream runs at a time");
                *probe = Some(id);
            }
            Off::Sweeping { .. } => unreachable!("no stream starts while sweeping"),
        }
    }

    fn allows_clear_on_listening(&self, id: Id) -> bool {
        match self {
            Off::Sweeping { .. } => false,
            Off::Refused {
                probe, since_id, ..
            }
            | Off::ProbingAfterSweep {
                probe, since_id, ..
            }
            | Off::LimitExhausted {
                probe, since_id, ..
            } => probe.map_or(id >= *since_id, |probe_id| id == probe_id),
        }
    }
}

#[derive(Debug, PartialEq, Eq)]
pub(super) enum Failure {
    Lapsed,
    LimitExceeded(String),
    Refused(String),
    Broke(String),
    Silent,
    Unread(String),
}

pub(super) struct Streams {
    children: Listeners,
    cleanup: Cleanup,
    tell: Sender<Answered>,
    wake: SyncSender<()>,
    gh_program: PathBuf,
    ids: Id,
    followed: HashMap<GitHubPullPage, Followed>,
    followed_order: u64,
    wanted_keys: HashSet<GitHubPullPage>,
    retries: HashMap<String, Retry>,
    off: Option<Off>,
    swept_before_id: Id,
    checked: Option<Instant>,
}

impl Streams {
    pub(super) fn new(tell: Sender<Answered>, wake: SyncSender<()>) -> Streams {
        Streams::with_gh(tell, wake, PathBuf::from("gh"))
    }

    pub(super) fn with_gh(
        tell: Sender<Answered>,
        wake: SyncSender<()>,
        gh_program: PathBuf,
    ) -> Streams {
        let (children, cleanup_wanted) = Listeners::new();
        let cleanup = Cleanup::new(cleanup_wanted, tell.clone(), wake.clone());
        Streams {
            children,
            cleanup,
            tell,
            wake,
            gh_program,
            ids: 0,
            followed: HashMap::new(),
            followed_order: 0,
            wanted_keys: HashSet::new(),
            retries: HashMap::new(),
            off: None,
            swept_before_id: 0,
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
        self.wanted_keys.clear();
        for it in wanted {
            if let Ok(page) = GitHubPullPage::from_pull_page(it.page.clone()) {
                self.wanted_keys.insert(page);
            }
        }
        self.cleanup.drop_wanted(&self.wanted_keys);
        let mut wanted_by_url: BTreeMap<&str, (&PullPage, Priority)> = BTreeMap::new();
        for it in wanted {
            let entry = wanted_by_url
                .entry(it.page.url())
                .or_insert((&it.page, it.priority));
            if it.priority > entry.1 {
                entry.1 = it.priority;
            }
        }
        let is_wanted = |url: &str| wanted_by_url.contains_key(url);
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
        let client = super::client::shared();
        let mut to_delete = Vec::new();
        self.followed.retain(|page, _| {
            if !self.wanted_keys.contains(page) && client.is_pull_finished(page) {
                to_delete.push(page.clone());
                return false;
            }
            true
        });
        if !to_delete.is_empty() {
            self.cleanup.delete_all(&to_delete);
        }
        self.retries.retain(|url, _| is_wanted(url));
        let start_limit = match &mut self.off {
            None => STREAMS_MAX,
            Some(off) => {
                let live_has = |id: Id| {
                    self.children
                        .live(|live| live.values().any(|it| it.id == id))
                        == Some(true)
                };
                usize::from(off.probe_slot(now, live_has))
            }
        };
        let mut fresh: Vec<(&PullPage, Priority)> = wanted_by_url
            .values()
            .copied()
            .filter(|&(page, _)| self.startable(page, now))
            .collect();
        fresh.sort_by(|(a_page, a_priority), (b_page, b_priority)| {
            Reverse(*a_priority)
                .cmp(&Reverse(*b_priority))
                .then_with(|| a_page.url().cmp(b_page.url()))
        });
        let mut started: usize = 0;
        for (page, priority) in fresh {
            if started >= start_limit {
                break;
            }
            let room = |live: &mut HashMap<String, Live>| live.len() < STREAMS_MAX;
            if self.children.live(room) != Some(true) {
                if self.off.is_some() {
                    break;
                }
                let preempted = self
                    .children
                    .live(|live| {
                        let victim_url = live
                            .keys()
                            .filter_map(|url| {
                                let &(_, live_priority) = wanted_by_url
                                    .get(url.as_str())
                                    .expect("every live stream is wanted");
                                (live_priority < priority).then_some((live_priority, url.as_str()))
                            })
                            .min_by(|(a_priority, a_url), (b_priority, b_url)| {
                                a_priority.cmp(b_priority).then_with(|| b_url.cmp(a_url))
                            })
                            .map(|(_, url)| url.to_owned())?;
                        live.remove(&victim_url)
                    })
                    .flatten();
                if let Some(live) = preempted {
                    super::client::shared().set_stream_listening(live.page.url(), false);
                    stop(live.alone);
                } else {
                    break;
                }
            }
            if let Some(id) = self.start(page, now) {
                started += 1;
                if let Some(off) = &mut self.off {
                    off.set_probe(id);
                }
            } else if self.off.is_some() {
                break;
            }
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
                if let Ok(github_page) = GitHubPullPage::from_pull_page(page.clone()) {
                    self.note_followed(&github_page, FollowedState::Confirmed);
                }
                super::client::shared().set_stream_listening(page.url(), true);
                super::client::shared().invalidate_pull(&page);
                self.retries.remove(page.url());
                if self
                    .off
                    .as_ref()
                    .is_some_and(|off| off.allows_clear_on_listening(id))
                {
                    self.off = None;
                }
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
                    if matches!(failure, Failure::Refused(_) | Failure::LimitExceeded(_))
                        && let Ok(github_page) = GitHubPullPage::from_pull_page(ended.page.clone())
                        && self
                            .followed
                            .get(&github_page)
                            .is_some_and(|entry| entry.state == FollowedState::Tentative)
                    {
                        self.followed.remove(&github_page);
                    }
                    self.failed(ended.id, &ended.page, failure, now);
                }
                None
            }
        }
    }

    pub(super) fn cleaned(&mut self, kind: CleanKind, deleted: usize, now: Instant) {
        assert!(
            self.checked.is_none_or(|was| was <= now),
            "cleanup completions move forward in time"
        );
        assert!(deleted <= SUBSCRIPTIONS_LIMIT);
        if deleted > 0 {
            self.swept_before_id = self.ids;
        }
        let Some(off) = self.off.take() else {
            return;
        };
        self.off = Some(match off {
            Off::Sweeping {
                fallback_until,
                why,
                mut freed,
            } => {
                if deleted > 0 {
                    freed = true;
                }
                match kind {
                    CleanKind::Targeted => Off::Sweeping {
                        fallback_until,
                        why,
                        freed,
                    },
                    CleanKind::Sweep if freed => {
                        self.swept_before_id = self.ids;
                        Off::ProbingAfterSweep {
                            why,
                            probe: None,
                            since_id: self.ids,
                        }
                    }
                    CleanKind::Sweep => Off::LimitExhausted {
                        until: fallback_until,
                        why,
                        probe: None,
                        since_id: self.ids,
                    },
                }
            }
            Off::LimitExhausted { why, .. } if deleted > 0 => Off::ProbingAfterSweep {
                why,
                probe: None,
                since_id: self.ids,
            },
            other @ (Off::Refused { .. }
            | Off::ProbingAfterSweep { .. }
            | Off::LimitExhausted { .. }) => other,
        });
    }

    pub(super) fn troubles(&self) -> impl Iterator<Item = &str> {
        let off = self.off.iter().map(Off::why);
        off.chain(self.retries.values().map(|retry| retry.why.as_str()))
    }

    pub(super) fn next(&self) -> Option<Instant> {
        let retries = self.retries.values().map(|retry| retry.at);
        self.off
            .iter()
            .filter_map(Off::wake_at)
            .chain(retries)
            .filter(|at| self.checked.is_none_or(|checked| checked < *at))
            .min()
    }

    fn note_followed(&mut self, page: &GitHubPullPage, state: FollowedState) {
        self.followed_order = self
            .followed_order
            .checked_add(1)
            .expect("followed pull order fits a u64");
        let order = self.followed_order;
        if let Some(entry) = self.followed.get_mut(page) {
            entry.order = order;
            if state == FollowedState::Confirmed {
                entry.state = FollowedState::Confirmed;
            }
            return;
        }
        if self.followed.len() >= FOLLOWED_MAX
            && let Some(oldest) = self
                .followed
                .iter()
                .min_by_key(|(_, entry)| entry.order)
                .map(|(oldest, _)| oldest.clone())
        {
            self.followed.remove(&oldest);
            assert!(self.followed.len() < FOLLOWED_MAX);
        }
        self.followed
            .insert(page.clone(), Followed { order, state });
        assert!(self.followed.contains_key(page));
        assert!(self.followed.len() <= FOLLOWED_MAX);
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

    fn sweep_candidates(&self) -> Vec<GitHubPullPage> {
        let live_keys: HashSet<GitHubPullPage> = self
            .children
            .live(|live| {
                live.values()
                    .filter_map(|it| GitHubPullPage::from_pull_page(it.page.clone()).ok())
                    .collect()
            })
            .unwrap_or_default();
        super::client::shared()
            .finished_pulls()
            .into_iter()
            .filter(|page| !self.wanted_keys.contains(page) && !live_keys.contains(page))
            .collect()
    }

    fn failed(&mut self, id: Id, page: &PullPage, failure: Failure, now: Instant) {
        let url = page.url();
        let ended = match failure {
            Failure::Lapsed => return,
            Failure::LimitExceeded(why) => {
                if id < self.swept_before_id {
                    return;
                }
                if matches!(self.off, Some(Off::Sweeping { .. })) {
                    return;
                }
                let why = format!("gh event listen said {why:?}, so pull requests are polled");
                if matches!(self.off, Some(Off::ProbingAfterSweep { .. })) {
                    self.off = Some(Off::LimitExhausted {
                        until: now + OFF,
                        why,
                        probe: None,
                        since_id: self.ids,
                    });
                    return;
                }
                let finished = self.sweep_candidates();
                let started = self.cleanup.sweep(&finished);
                self.off = Some(if started {
                    Off::Sweeping {
                        fallback_until: now + OFF,
                        why,
                        freed: false,
                    }
                } else {
                    Off::LimitExhausted {
                        until: now + OFF,
                        why,
                        probe: None,
                        since_id: self.ids,
                    }
                });
                return;
            }
            Failure::Refused(why) => {
                let why = format!("gh event listen said {why:?}, so pull requests are polled");
                self.off = Some(Off::Refused {
                    until: now + OFF,
                    why,
                    probe: None,
                    since_id: self.ids,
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

    fn start(&mut self, page: &PullPage, now: Instant) -> Option<Id> {
        let github_page =
            GitHubPullPage::from_pull_page(page.clone()).expect("only github.com sends events");
        let url = page.url();
        let lasts = format!("{}s", LASTS.as_secs());
        let events = EVENTS.join(",");
        let mut gh = Command::new(&self.gh_program);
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
        let mut children = locked(&self.children.children);
        let Children::Running(live) = &mut *children else {
            return None;
        };
        assert!(!live.contains_key(url), "a pull request has one stream");
        assert!(live.len() < STREAMS_MAX, "streams are bounded");
        let mut alone = match Alone::started(&mut gh) {
            Ok(alone) => alone,
            Err(error) => {
                drop(children);
                self.off = Some(Off::Refused {
                    until: now + OFF,
                    why: format!(
                        "gh event listen could not start: {error}, so pull requests are polled"
                    ),
                    probe: None,
                    since_id: self.ids,
                });
                return None;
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
            self.failed(id, page, Failure::Unread(error.to_string()), now);
            return None;
        }
        let started = Live {
            id,
            page: page.clone(),
            told,
            alone,
        };
        live.insert(url.to_owned(), started);
        drop(children);
        self.note_followed(&github_page, FollowedState::Tentative);
        Some(id)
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
    if said
        .iter()
        .any(|line| line.to_ascii_lowercase().contains(LIMIT_EXCEEDED))
    {
        return Failure::LimitExceeded(first.clone());
    }
    let refused = REFUSED.iter().any(|code| first.contains(code));
    if first.starts_with(UNSUPPORTED) || refused {
        return Failure::Refused(first.clone());
    }
    Failure::Broke(first.clone())
}

#[derive(Debug, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "camelCase")]
struct ListedSubscription {
    #[serde(default)]
    id: Option<String>,
    #[serde(default)]
    resource_url: Option<String>,
}

#[derive(Clone, Debug, PartialEq, Eq, Hash)]
struct SubscriptionId(String);

impl SubscriptionId {
    fn parse(raw: &str) -> Option<SubscriptionId> {
        let valid = !raw.is_empty()
            && raw.len() <= SUBSCRIPTION_ID_BYTES_MAX
            && raw.is_ascii()
            && !raw.starts_with('-')
            && !raw.chars().any(|c| {
                c.is_control() || c.is_whitespace() || matches!(c, '/' | '\\' | '?' | '#' | '%')
            });
        valid.then(|| SubscriptionId(raw.to_owned()))
    }

    fn as_str(&self) -> &str {
        &self.0
    }
}

#[derive(Debug, PartialEq, Eq)]
struct MatchedSubscription {
    id: SubscriptionId,
    page: GitHubPullPage,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum DeleteResult {
    Deleted,
    Failed,
    Stop,
}

fn matching_subscriptions(
    listed: Vec<ListedSubscription>,
    targets: &HashSet<GitHubPullPage>,
) -> Vec<MatchedSubscription> {
    assert!(targets.len() <= CLEANUP_PAGES_MAX);
    let mut seen = HashSet::new();
    let mut matched = Vec::new();
    for item in listed.into_iter().take(SUBSCRIPTIONS_LIMIT) {
        let (Some(raw_id), Some(raw_url)) = (item.id, item.resource_url) else {
            continue;
        };
        let Some(id) = SubscriptionId::parse(&raw_id) else {
            continue;
        };
        let Ok(page) = GitHubPullPage::parse(&raw_url) else {
            continue;
        };
        if targets.contains(&page) && seen.insert(id.clone()) {
            matched.push(MatchedSubscription { id, page });
        }
    }
    assert!(matched.len() <= SUBSCRIPTIONS_LIMIT);
    matched
}

fn error_said(stderr: &[u8], status: ExitStatus) -> String {
    let text = String::from_utf8_lossy(stderr);
    let first = text
        .lines()
        .map(str::trim)
        .find(|line| !line.is_empty())
        .map(bounded);
    first.unwrap_or_else(|| format!("exited with {status}"))
}

fn list_subscriptions(wanted: &ProgramWanted) -> Option<Vec<ListedSubscription>> {
    let limit = SUBSCRIPTIONS_LIMIT.to_string();
    let mut gh = Command::new("gh");
    git::local(gh.args([
        "event",
        "subscription",
        "list",
        "--limit",
        &limit,
        "--json",
        "id,resourceUrl",
    ]));
    let ran = match program::run_while(&mut gh, CLEANUP_LIMIT, wanted) {
        Ok(Some(ran)) => ran,
        Ok(None) => return None,
        Err(error) => {
            log::say(&format!(
                "gh event subscription list could not start: {error}"
            ));
            return None;
        }
    };
    match ran {
        Ran::Stuck => {
            log::say("gh event subscription list did not answer in time");
            None
        }
        Ran::Ended { status, stdout, .. } if status.success() => {
            match serde_json::from_slice::<Vec<ListedSubscription>>(&stdout) {
                Ok(listed) => Some(listed),
                Err(error) => {
                    log::say(&format!(
                        "gh event subscription list said what does not read: {error}"
                    ));
                    None
                }
            }
        }
        Ran::Ended { status, stderr, .. } => {
            log::say(&format!(
                "gh event subscription list failed: {}",
                error_said(&stderr, status)
            ));
            None
        }
    }
}

fn delete_subscription(
    subscription: &MatchedSubscription,
    limit: Duration,
    wanted: &ProgramWanted,
) -> DeleteResult {
    assert!(!limit.is_zero());
    assert!(limit <= CLEANUP_LIMIT);
    let id = subscription.id.as_str();
    let resource_url = subscription.page.url();
    let mut gh = Command::new("gh");
    git::local(gh.args(["event", "subscription", "delete", id]));
    let ran = match program::run_while(&mut gh, limit, wanted) {
        Ok(Some(ran)) => ran,
        Ok(None) => return DeleteResult::Stop,
        Err(error) => {
            log::say(&format!(
                "gh event subscription delete {id} for {resource_url} could not start: {error}"
            ));
            return DeleteResult::Stop;
        }
    };
    match ran {
        Ran::Stuck => {
            log::say(&format!(
                "gh event subscription delete {id} for {resource_url} did not answer in time"
            ));
            DeleteResult::Stop
        }
        Ran::Ended { status, .. } if status.success() => DeleteResult::Deleted,
        Ran::Ended { status, stderr, .. } => {
            log::say(&format!(
                "gh event subscription delete {id} for {resource_url} failed: {}",
                error_said(&stderr, status)
            ));
            DeleteResult::Failed
        }
    }
}

struct DeletionBatch<'a> {
    wanted: &'a ProgramWanted,
    deadline: Instant,
    stopped: AtomicBool,
}

impl<'a> DeletionBatch<'a> {
    fn new(wanted: &'a ProgramWanted, deadline: Instant) -> Self {
        Self {
            wanted,
            deadline,
            stopped: AtomicBool::new(false),
        }
    }

    fn limit(&self) -> Option<Duration> {
        if self.stopped.load(Ordering::Acquire) || !self.wanted.still() {
            return None;
        }
        let remaining = self.deadline.saturating_duration_since(Instant::now());
        (!remaining.is_zero()).then_some(CLEANUP_LIMIT.min(remaining))
    }

    fn delete_matching<const WORKERS: usize>(
        &self,
        matched: Vec<MatchedSubscription>,
        still_target: impl Fn(&GitHubPullPage) -> bool + Sync,
        delete: impl Fn(&MatchedSubscription, Duration) -> DeleteResult + Sync,
    ) -> usize {
        const {
            assert!(WORKERS > 0);
            assert!(WORKERS <= CLEANUP_WORKERS_MAX);
        }
        let count = matched.len();
        assert!(count <= SUBSCRIPTIONS_LIMIT);
        let workers = count.min(WORKERS);
        let queue = Mutex::new(matched.into_iter());
        let deleted = AtomicUsize::new(0);
        let drain = || {
            for _ in 0..count {
                if self.limit().is_none() {
                    break;
                }
                let next = queue.lock().unwrap_or_else(PoisonError::into_inner).next();
                let Some(subscription) = next else {
                    break;
                };
                if !still_target(&subscription.page) {
                    continue;
                }
                let Some(limit) = self.limit() else {
                    break;
                };
                match delete(&subscription, limit) {
                    DeleteResult::Deleted => {
                        deleted.fetch_add(1, Ordering::Relaxed);
                    }
                    DeleteResult::Failed => {}
                    DeleteResult::Stop => {
                        self.stopped.store(true, Ordering::Release);
                        break;
                    }
                }
            }
        };
        let worker = || {
            if let Err(Panicked) = panics::contained(drain) {
                self.stopped.store(true, Ordering::Release);
                log::say("gh event subscription cleanup panicked");
            }
        };
        if workers <= 1 {
            worker();
        } else {
            thread::scope(|scope| {
                for _ in 1..workers {
                    let spawned = thread::Builder::new()
                        .name("gh event clean".to_owned())
                        .spawn_scoped(scope, worker);
                    if let Err(error) = spawned {
                        log::say(&format!("could not spawn gh event clean worker: {error}"));
                        break;
                    }
                }
                worker();
            });
        }
        let deleted = deleted.load(Ordering::Relaxed);
        assert!(deleted <= count);
        deleted
    }
}

fn delete_subscriptions(targets: &HashSet<GitHubPullPage>, wanted: &ProgramWanted) -> usize {
    assert!(!targets.is_empty());
    assert!(targets.len() <= CLEANUP_PAGES_MAX);
    let client = super::client::shared();
    let still_target = |page: &GitHubPullPage| {
        client.is_pull_finished(page) && !client.is_stream_listening(page.as_pull_page())
    };
    let active_targets: HashSet<GitHubPullPage> = targets
        .iter()
        .filter(|page| still_target(page))
        .cloned()
        .collect();
    if active_targets.is_empty() {
        return 0;
    }
    let Some(listed) = list_subscriptions(wanted) else {
        return 0;
    };
    let batch = DeletionBatch::new(wanted, Instant::now() + CLEANUP_BATCH_LIMIT);
    batch.delete_matching::<CLEANUP_WORKERS_MAX>(
        matching_subscriptions(listed, &active_targets),
        still_target,
        |subscription, limit| delete_subscription(subscription, limit, wanted),
    )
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

fn locked_cleanup(state: &Mutex<CleanupState>) -> MutexGuard<'_, CleanupState> {
    state.lock().unwrap_or_else(PoisonError::into_inner)
}

#[cfg(test)]
mod tests {
    use std::collections::HashSet;
    use std::io::{self, Read};
    use std::process::{Command, Stdio};
    use std::sync::atomic::{AtomicUsize, Ordering};
    use std::sync::{Arc, Mutex, mpsc};
    use std::time::{Duration, Instant};

    use lune_domain::flows::GitOid;
    use lune_protocol::github::{GitHubPullPage, PullPage, PullRequest, State};

    use super::{
        CLEANUP_BATCH_LIMIT, CLEANUP_LIMIT, CLEANUP_WORKERS_MAX, CleanKind, DeleteResult,
        DeletionBatch, EVENTS, Failure, FollowedState, Heard, LINE_BYTES_MAX, Line,
        ListedSubscription, Live, MatchedSubscription, OFF, Off, Priority, RETRY_FIRST,
        SAID_LINE_CHARS_MAX, STREAMS_MAX, Stderr, Streams, SubscriptionId, Told, Wanted, each_line,
        event_said, failure, locked_cleanup, matching_subscriptions,
    };
    use crate::github::{Closes, Pulled, RepositoryName, client};
    use crate::program::{self, Alone, Wanted as ProgramWanted};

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
            priority: Priority::Watched,
        }];
        let t0 = Instant::now();
        streams.failed(0, &page, Failure::Broke("reset".to_owned()), t0);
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
        streams.failed(0, &page, Failure::Refused("HTTP 403".to_owned()), t0);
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
            posts: Vec::new(),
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
        streams.failed(0, &page, Failure::Broke("reset".to_owned()), now);
        streams.failed(0, &page, Failure::Refused("HTTP 403".to_owned()), now);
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

    #[test]
    fn a_subscription_limit_refusal_is_distinct_from_other_refusals() {
        let limit = "invalid subscription request: HTTP 422: Subscription limit exceeded. \
            Delete a subscription, or wait for one to expire.";
        assert_eq!(
            failure(&said(&[limit])),
            Failure::LimitExceeded(limit.to_owned())
        );
        let other = "HTTP 422: Validation Failed (https://api.github.com/event-subscriptions)";
        assert_eq!(failure(&said(&[other])), Failure::Refused(other.to_owned()));
    }

    #[test]
    fn matching_subscriptions_picks_only_target_github_pull_requests() {
        let merged = GitHubPullPage::parse("https://github.com/Owner/Repo/pull/7").unwrap();
        let closed = GitHubPullPage::parse("https://github.com/owner/repo/pull/8").unwrap();
        let targets = HashSet::from([merged, closed]);
        let listed = vec![
            ListedSubscription {
                id: Some("sub_7".to_owned()),
                resource_url: Some("https://github.com/owner/repo/pull/7".to_owned()),
            },
            ListedSubscription {
                id: Some("sub_7".to_owned()),
                resource_url: Some("https://github.com/owner/repo/pull/7".to_owned()),
            },
            ListedSubscription {
                id: Some("sub_8".to_owned()),
                resource_url: Some("https://github.com/OWNER/REPO/pull/8".to_owned()),
            },
            ListedSubscription {
                id: Some("sub_open".to_owned()),
                resource_url: Some("https://github.com/owner/repo/pull/9".to_owned()),
            },
            ListedSubscription {
                id: Some("sub_issue".to_owned()),
                resource_url: Some("https://github.com/owner/repo/issues/7".to_owned()),
            },
            ListedSubscription {
                id: Some("sub_ghe".to_owned()),
                resource_url: Some("https://ghe.example.com/owner/repo/pull/7".to_owned()),
            },
            ListedSubscription {
                id: Some("-flag".to_owned()),
                resource_url: Some("https://github.com/owner/repo/pull/7".to_owned()),
            },
            ListedSubscription {
                id: Some("bad id".to_owned()),
                resource_url: Some("https://github.com/owner/repo/pull/7".to_owned()),
            },
            ListedSubscription {
                id: Some("../other".to_owned()),
                resource_url: Some("https://github.com/owner/repo/pull/7".to_owned()),
            },
            ListedSubscription {
                id: Some("sub_null_url".to_owned()),
                resource_url: None,
            },
            ListedSubscription {
                id: None,
                resource_url: Some("https://github.com/owner/repo/pull/7".to_owned()),
            },
        ];
        let matched = matching_subscriptions(listed, &targets);
        assert_eq!(
            matched,
            vec![
                MatchedSubscription {
                    id: SubscriptionId::parse("sub_7").unwrap(),
                    page: GitHubPullPage::parse("https://github.com/owner/repo/pull/7").unwrap(),
                },
                MatchedSubscription {
                    id: SubscriptionId::parse("sub_8").unwrap(),
                    page: GitHubPullPage::parse("https://github.com/OWNER/REPO/pull/8").unwrap(),
                },
            ]
        );
    }

    #[test]
    fn limit_exceeded_sweep_retries_soon_when_freed_and_backs_off_otherwise() {
        let (tell, _answers) = mpsc::channel();
        let (wake, _woken) = mpsc::sync_channel(1);
        let mut streams = Streams::new(tell, wake);
        let page = PullPage::parse("https://github.com/owner/repo/pull/77").unwrap();
        let t0 = Instant::now();
        let t1 = t0 + Duration::from_secs(1);
        let t2 = t0 + Duration::from_secs(2);
        let t3 = t0 + Duration::from_secs(3);

        streams.ids = 5;
        streams.off = Some(Off::Sweeping {
            fallback_until: t0 + OFF,
            why: "limit".to_owned(),
            freed: false,
        });
        assert_eq!(
            streams.next(),
            None,
            "a running sweep waits for its result rather than scheduling OFF"
        );

        streams.cleaned(CleanKind::Targeted, 1, t1);
        assert_eq!(
            streams.off,
            Some(Off::Sweeping {
                fallback_until: t0 + OFF,
                why: "limit".to_owned(),
                freed: true,
            })
        );
        streams.cleaned(CleanKind::Sweep, 0, t2);
        assert_eq!(
            streams.off,
            Some(Off::ProbingAfterSweep {
                why: "limit".to_owned(),
                probe: None,
                since_id: 5,
            }),
            "a subscription freed during the sweep triggers an immediate probe"
        );
        assert_eq!(streams.swept_before_id, 5);
        assert!(
            streams.off.as_mut().unwrap().probe_slot(t2, |id| id == 1),
            "another live listener does not block probing after a sweep"
        );
        streams.off.as_mut().unwrap().set_probe(5);
        assert!(
            !streams.off.as_mut().unwrap().probe_slot(t2, |id| id == 5),
            "a running probe prevents starting a second probe concurrently"
        );
        assert!(
            streams.off.as_mut().unwrap().probe_slot(t2, |_| false),
            "once the probe stream ends, another probe may run"
        );

        streams.failed(4, &page, Failure::LimitExceeded("limit".to_owned()), t2);
        assert_eq!(
            streams.off,
            Some(Off::ProbingAfterSweep {
                why: "limit".to_owned(),
                probe: None,
                since_id: 5,
            }),
            "a stale pre-sweep refusal does not cancel the post-sweep probe"
        );

        streams.failed(5, &page, Failure::LimitExceeded("limit".to_owned()), t3);
        assert_eq!(
            streams.off,
            Some(Off::LimitExhausted {
                until: t3 + OFF,
                why: "gh event listen said \"limit\", so pull requests are polled".to_owned(),
                probe: None,
                since_id: 5,
            }),
            "a post-sweep probe that still hits the limit backs off for OFF"
        );

        let t4 = t0 + Duration::from_secs(4);
        streams.cleaned(CleanKind::Targeted, 1, t4);
        assert_eq!(
            streams.off,
            Some(Off::ProbingAfterSweep {
                why: "gh event listen said \"limit\", so pull requests are polled".to_owned(),
                probe: None,
                since_id: 5,
            }),
            "a later merge delete frees a place and probes again"
        );

        streams.off = Some(Off::Sweeping {
            fallback_until: t0 + OFF,
            why: "limit".to_owned(),
            freed: false,
        });
        streams.cleaned(CleanKind::Sweep, 0, t4);
        assert_eq!(
            streams.off,
            Some(Off::LimitExhausted {
                until: t0 + OFF,
                why: "limit".to_owned(),
                probe: None,
                since_id: 5,
            }),
            "a sweep that frees nothing keeps waiting out OFF"
        );

        streams.off = None;
        streams.ids = 10;
        streams.cleaned(CleanKind::Targeted, 1, t4);
        assert_eq!(streams.swept_before_id, 10);
        streams.failed(9, &page, Failure::LimitExceeded("limit".to_owned()), t4);
        assert_eq!(
            streams.off, None,
            "a refusal from before a completed targeted delete does not trip OFF"
        );
    }

    #[test]
    fn confirmed_followed_pull_survives_later_refusal_and_reopened_target_is_dropped() {
        let (tell, _answers) = mpsc::channel();
        let (wake, _woken) = mpsc::sync_channel(1);
        let mut streams = Streams::new(tell, wake);
        let confirmed_page =
            GitHubPullPage::parse("https://github.com/owner/repo/pull/81").unwrap();
        let tentative_page =
            GitHubPullPage::parse("https://github.com/owner/repo/pull/82").unwrap();
        let now = Instant::now();

        streams.note_followed(&confirmed_page, FollowedState::Confirmed);
        streams.note_followed(&confirmed_page, FollowedState::Tentative);
        assert_eq!(
            streams
                .followed
                .get(&confirmed_page)
                .map(|entry| entry.state),
            Some(FollowedState::Confirmed),
            "restarting a listener never downgrades a confirmed subscription"
        );

        streams.note_followed(&tentative_page, FollowedState::Tentative);

        let mut first = Command::new("cat");
        first
            .stdin(Stdio::piped())
            .stdout(Stdio::null())
            .stderr(Stdio::null());
        let mut second = Command::new("cat");
        second
            .stdin(Stdio::piped())
            .stdout(Stdio::null())
            .stderr(Stdio::null());
        let first_alone = Alone::started(&mut first).unwrap();
        let second_alone = Alone::started(&mut second).unwrap();
        streams.children.live(|live| {
            live.insert(
                confirmed_page.url().to_owned(),
                Live {
                    id: 1,
                    page: confirmed_page.as_pull_page().clone(),
                    told: Arc::new(Told::default()),
                    alone: first_alone,
                },
            );
            live.insert(
                tentative_page.url().to_owned(),
                Live {
                    id: 2,
                    page: tentative_page.as_pull_page().clone(),
                    told: Arc::new(Told::default()),
                    alone: second_alone,
                },
            );
        });

        streams.heard(
            1,
            Heard::Ended(Failure::Refused("HTTP 403".to_owned())),
            now,
        );
        streams.heard(
            2,
            Heard::Ended(Failure::Refused("HTTP 403".to_owned())),
            now,
        );
        assert!(
            streams.followed.contains_key(&confirmed_page),
            "a previously confirmed subscription stays tracked for cleanup"
        );
        assert!(
            !streams.followed.contains_key(&tentative_page),
            "an unconfirmed refused listener is not kept for cleanup"
        );

        locked_cleanup(&streams.cleanup.state)
            .targets
            .insert(confirmed_page.clone());
        streams
            .cleanup
            .drop_wanted(&HashSet::from([confirmed_page.clone()]));
        assert!(
            !locked_cleanup(&streams.cleanup.state)
                .targets
                .contains(&confirmed_page),
            "reopening a pull request drops it from queued cleanup targets"
        );
        streams.children.end();
    }

    #[test]
    fn landing_flows_get_streams_first_and_streams_stay_bounded() {
        use std::os::unix::fs::PermissionsExt as _;

        let dir = tempfile::tempdir().unwrap();
        let fake_gh = dir.path().join("gh");
        std::fs::write(
            &fake_gh,
            "#!/bin/sh\necho 'Listening for events.' >&2\nexec sleep 60\n",
        )
        .unwrap();
        std::fs::set_permissions(&fake_gh, std::fs::Permissions::from_mode(0o755)).unwrap();

        let (tell, _answers) = mpsc::channel();
        let (wake, _woken) = mpsc::sync_channel(128);
        let mut streams = Streams::with_gh(tell, wake, fake_gh);
        let now = Instant::now();

        let landing_count = 16usize;
        let watched_count = STREAMS_MAX;
        let mut wanted = Vec::with_capacity(landing_count + watched_count);
        let mut landing_urls = HashSet::new();
        for n in 1..=watched_count {
            let page = PullPage::parse(&format!("https://github.com/acme/repo/pull/{n}")).unwrap();
            wanted.push(Wanted {
                page,
                priority: Priority::Watched,
            });
        }
        for n in 1..=landing_count {
            let num = watched_count + n;
            let page =
                PullPage::parse(&format!("https://github.com/acme/repo/pull/{num}")).unwrap();
            landing_urls.insert(page.url().to_owned());
            wanted.push(Wanted {
                page,
                priority: Priority::Landing,
            });
        }

        streams.want(&wanted, now);
        let live_urls: HashSet<String> = streams
            .children
            .live(|live| live.keys().cloned().collect())
            .unwrap();
        assert_eq!(live_urls.len(), STREAMS_MAX);
        const { assert!(STREAMS_MAX >= 16 && STREAMS_MAX <= 32) };
        for url in &landing_urls {
            assert!(
                live_urls.contains(url),
                "landing pull request {url} must get a stream before watched ones"
            );
        }

        let mut watched_only = Vec::with_capacity(STREAMS_MAX);
        for n in 1..=STREAMS_MAX {
            let page = PullPage::parse(&format!("https://github.com/acme/repo/pull/{n}")).unwrap();
            watched_only.push(Wanted {
                page,
                priority: Priority::Watched,
            });
        }
        streams.want(&watched_only, now + Duration::from_secs(1));
        assert_eq!(
            streams.children.live(|live| live.len()),
            Some(STREAMS_MAX),
            "watched pull requests fill available stream slots"
        );

        let mut with_late_landing = watched_only;
        let mut late_landing_urls = HashSet::new();
        for n in 1..=10 {
            let num = 1000 + n;
            let page =
                PullPage::parse(&format!("https://github.com/acme/repo/pull/{num}")).unwrap();
            late_landing_urls.insert(page.url().to_owned());
            with_late_landing.push(Wanted {
                page,
                priority: Priority::Landing,
            });
        }
        streams.want(&with_late_landing, now + Duration::from_secs(2));
        let after_preempt: HashSet<String> = streams
            .children
            .live(|live| live.keys().cloned().collect())
            .unwrap();
        assert_eq!(after_preempt.len(), STREAMS_MAX);
        for url in &late_landing_urls {
            assert!(
                after_preempt.contains(url),
                "late landing pull request {url} must preempt watched streams"
            );
        }

        streams.children.end();
    }

    fn matched_subscriptions(count: usize) -> Vec<MatchedSubscription> {
        assert!(count <= super::SUBSCRIPTIONS_LIMIT);
        (1..=count)
            .map(|n| MatchedSubscription {
                id: SubscriptionId::parse(&format!("sub_{n}")).unwrap(),
                page: GitHubPullPage::parse(&format!("https://github.com/owner/repo/pull/{n}"))
                    .unwrap(),
            })
            .collect()
    }

    #[test]
    fn delete_matching_subscriptions_runs_concurrently_up_to_worker_limit() {
        let matched = matched_subscriptions(CLEANUP_WORKERS_MAX * 3);
        let total = matched.len();
        let active = AtomicUsize::new(0);
        let peak = AtomicUsize::new(0);
        let attempted = Mutex::new(HashSet::with_capacity(total));
        let (_cancel, wanted) = program::cancel();
        let deadline = Instant::now() + CLEANUP_BATCH_LIMIT;

        let deleted = DeletionBatch::new(&wanted, deadline).delete_matching::<CLEANUP_WORKERS_MAX>(
            matched,
            |_| true,
            |subscription, limit| {
                assert!(!limit.is_zero());
                assert!(limit <= CLEANUP_LIMIT);
                let _watching = wanted.on_give_up(|| {});
                let current = active.fetch_add(1, Ordering::SeqCst) + 1;
                peak.fetch_max(current, Ordering::SeqCst);
                lune_waits::eventually("all cleanup workers started", || {
                    (peak.load(Ordering::SeqCst) >= CLEANUP_WORKERS_MAX).then_some(())
                });
                assert!(attempted.lock().unwrap().insert(subscription.id.clone()));
                active.fetch_sub(1, Ordering::SeqCst);
                if subscription.id.as_str() == "sub_2" {
                    DeleteResult::Failed
                } else {
                    DeleteResult::Deleted
                }
            },
        );

        assert_eq!(peak.load(Ordering::SeqCst), CLEANUP_WORKERS_MAX);
        assert_eq!(active.load(Ordering::SeqCst), 0);
        assert_eq!(attempted.into_inner().unwrap().len(), total);
        assert_eq!(deleted, total - 1);
        assert_eq!(
            DeletionBatch::new(&wanted, deadline).delete_matching::<CLEANUP_WORKERS_MAX>(
                Vec::new(),
                |_| true,
                |_, _| DeleteResult::Deleted,
            ),
            0
        );
        assert_eq!(
            DeletionBatch::new(&wanted, deadline).delete_matching::<CLEANUP_WORKERS_MAX>(
                matched_subscriptions(1),
                |_| true,
                |_, _| DeleteResult::Deleted,
            ),
            1
        );
    }

    #[test]
    fn delete_matching_subscriptions_propagates_stop_across_workers() {
        let wanted = ProgramWanted::always();
        let deadline = Instant::now() + CLEANUP_BATCH_LIMIT;

        let single_started = AtomicUsize::new(0);
        let single_deleted = DeletionBatch::new(&wanted, deadline).delete_matching::<1>(
            matched_subscriptions(8),
            |_| true,
            |_, _| {
                let index = single_started.fetch_add(1, Ordering::SeqCst);
                if index == 1 {
                    DeleteResult::Stop
                } else {
                    DeleteResult::Deleted
                }
            },
        );
        assert_eq!(single_started.load(Ordering::SeqCst), 2);
        assert_eq!(single_deleted, 1);

        assert_worker_stops_batch(|| DeleteResult::Stop);
    }

    #[test]
    fn a_panicking_cleanup_worker_stops_the_batch_and_preserves_in_flight_successes() {
        assert_worker_stops_batch(|| panic!("cleanup worker panicked"));
    }

    fn assert_worker_stops_batch(stop: impl Fn() -> DeleteResult + Sync) {
        let wanted = ProgramWanted::always();
        let batch = DeletionBatch::new(&wanted, Instant::now() + CLEANUP_BATCH_LIMIT);
        let caller = std::thread::current().id();
        let started = AtomicUsize::new(0);
        let deleted = batch.delete_matching::<2>(
            matched_subscriptions(32),
            |_| true,
            |_, _| {
                started.fetch_add(1, Ordering::SeqCst);
                if std::thread::current().id() == caller {
                    lune_waits::eventually("the worker stopped the batch", || {
                        batch.stopped.load(Ordering::Acquire).then_some(())
                    });
                    DeleteResult::Deleted
                } else {
                    lune_waits::eventually("the caller started a deletion", || {
                        (started.load(Ordering::SeqCst) == 2).then_some(())
                    });
                    stop()
                }
            },
        );
        assert_eq!(started.load(Ordering::SeqCst), 2);
        assert_eq!(deleted, 1);
    }

    #[test]
    fn delete_matching_subscriptions_respects_deadline_and_clamps_per_call_limit() {
        let wanted = ProgramWanted::always();
        let expired = Instant::now();
        let expired_calls = AtomicUsize::new(0);
        let deleted = DeletionBatch::new(&wanted, expired).delete_matching::<CLEANUP_WORKERS_MAX>(
            matched_subscriptions(4),
            |_| true,
            |_, _| {
                expired_calls.fetch_add(1, Ordering::SeqCst);
                DeleteResult::Deleted
            },
        );
        assert_eq!(deleted, 0);
        assert_eq!(expired_calls.load(Ordering::SeqCst), 0);

        let short_budget = Duration::from_secs(5);
        let short_limits = Mutex::new(Vec::new());
        let deleted = DeletionBatch::new(&wanted, Instant::now() + short_budget)
            .delete_matching::<CLEANUP_WORKERS_MAX>(
                matched_subscriptions(3),
                |_| true,
                |_, limit| {
                    short_limits.lock().unwrap().push(limit);
                    DeleteResult::Deleted
                },
            );
        assert_eq!(deleted, 3);
        let recorded = short_limits.into_inner().unwrap();
        assert_eq!(recorded.len(), 3);
        for limit in recorded {
            assert!(!limit.is_zero());
            assert!(limit <= short_budget);
            assert!(limit < CLEANUP_LIMIT);
        }

        let long_limits = Mutex::new(Vec::new());
        let deadline = Instant::now() + CLEANUP_BATCH_LIMIT;
        let deleted = DeletionBatch::new(&wanted, deadline).delete_matching::<CLEANUP_WORKERS_MAX>(
            matched_subscriptions(2),
            |_| true,
            |_, limit| {
                long_limits.lock().unwrap().push(limit);
                DeleteResult::Deleted
            },
        );
        assert_eq!(deleted, 2);
        for limit in long_limits.into_inner().unwrap() {
            assert_eq!(limit, CLEANUP_LIMIT);
        }
    }

    #[test]
    fn delete_matching_subscriptions_stops_when_wanted_is_cancelled() {
        let (cancel, wanted) = program::cancel();
        let started = AtomicUsize::new(0);
        let deadline = Instant::now() + CLEANUP_BATCH_LIMIT;

        let deleted = DeletionBatch::new(&wanted, deadline).delete_matching::<1>(
            matched_subscriptions(16),
            |_| true,
            |_, _| {
                let index = started.fetch_add(1, Ordering::SeqCst);
                if index == 1 {
                    cancel.give_up();
                }
                DeleteResult::Deleted
            },
        );

        assert_eq!(started.load(Ordering::SeqCst), 2);
        assert_eq!(deleted, 2);
    }

    #[test]
    fn delete_matching_subscriptions_rechecks_target_before_each_deletion() {
        let wanted = ProgramWanted::always();
        let deadline = Instant::now() + CLEANUP_BATCH_LIMIT;
        let matched = matched_subscriptions(8);
        let skipped_page = matched[2].page.clone();
        let reopened_page = matched[5].page.clone();
        let deleted_pages = Mutex::new(HashSet::new());

        let deleted = DeletionBatch::new(&wanted, deadline).delete_matching::<CLEANUP_WORKERS_MAX>(
            matched,
            |page| page != &skipped_page && page != &reopened_page,
            |subscription, _| {
                deleted_pages
                    .lock()
                    .unwrap()
                    .insert(subscription.page.clone());
                DeleteResult::Deleted
            },
        );

        assert_eq!(deleted, 6);
        let deleted_pages = deleted_pages.into_inner().unwrap();
        assert_eq!(deleted_pages.len(), 6);
        assert!(!deleted_pages.contains(&skipped_page));
        assert!(!deleted_pages.contains(&reopened_page));
    }
}

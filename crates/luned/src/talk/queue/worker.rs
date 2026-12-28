use std::collections::BTreeSet;
use std::ffi::{OsStr, OsString};
use std::fs;
use std::io::{self, ErrorKind};
use std::os::unix::fs::MetadataExt as _;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::{Receiver, SyncSender, sync_channel};
use std::time::{Duration, Instant, SystemTime};

use lune_domain::agent::FlowHarness;
use lune_domain::projects::{Ask, Change, CloneTarget, Dir, ShipAt};
use lune_protocol::github::{IssuePage, IssueState};
use notify::Event;
use tokio::sync::watch as tokio_watch;

use super::super::config::{self, CachedConfig};
use super::{
    FILE, ORDERS_MAX, Order, Prepared, QueueLimits, State, budget, edit, limits, limits_from,
    night, open, origin, read, tz,
};
use crate::stamp::FileStamp;
use crate::watch::{Placed, Placing};
use crate::{core, flows, git, github, journal, layouts, links, log, projects};

const POLL: Duration = Duration::from_secs(5);
const RETRY: Duration = Duration::from_mins(1);
const MIN_WAIT: Duration = Duration::from_secs(1);
const WINDOW_WAIT_MAX: Duration = Duration::from_mins(15);
const PLACED_WITHIN: Duration = Duration::from_secs(1);

const _: () = assert!(MIN_WAIT.as_secs() > 0);
const _: () = assert!(PLACED_WITHIN.as_millis() < crate::watch::RECONCILE.as_millis());
const _: () = assert!(POLL.as_secs() >= MIN_WAIT.as_secs());
const _: () = assert!(RETRY.as_secs() >= POLL.as_secs());
const _: () = assert!(WINDOW_WAIT_MAX.as_secs() >= RETRY.as_secs());
const _: () = assert!(WINDOW_WAIT_MAX.as_secs() >= crate::watch::RECONCILE.as_secs());

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Wait {
    Idle,
    Window(Duration),
    RetryOnChange(Duration),
    Backoff(Duration),
    Error,
}

#[derive(PartialEq, Eq)]
enum PathProbe {
    Missing,
    Present(FileStamp),
    Unknown,
}

fn probe_no_follow(path: &Path) -> PathProbe {
    match fs::symlink_metadata(path) {
        Ok(meta) => PathProbe::Present(FileStamp::of(&meta)),
        Err(error) if error.kind() == ErrorKind::NotFound => PathProbe::Missing,
        Err(_) => PathProbe::Unknown,
    }
}

#[derive(Default)]
enum QueueCache {
    #[default]
    Empty,
    Transient(Vec<Order>),
    Missing {
        root: PathBuf,
    },
    Loaded {
        root: PathBuf,
        stamp: FileStamp,
        orders: Vec<Order>,
    },
}

impl QueueCache {
    fn load_with(
        &mut self,
        root: &Path,
        read_orders: impl FnOnce(&Path) -> Result<Vec<Order>, String>,
    ) -> Result<&[Order], String> {
        assert!(!root.as_os_str().is_empty());
        let path = root.join(FILE);
        let before = probe_no_follow(&path);
        let hit = match (&*self, &before) {
            (Self::Missing { root: cached }, PathProbe::Missing) => cached == root,
            (
                Self::Loaded {
                    root: cached,
                    stamp,
                    ..
                },
                PathProbe::Present(current),
            ) => cached == root && current == stamp,
            _ => false,
        };
        if !hit {
            let orders = match read_orders(root) {
                Ok(orders) => orders,
                Err(why) => {
                    *self = Self::Empty;
                    return Err(why);
                }
            };
            assert!(orders.len() <= ORDERS_MAX);
            let after = probe_no_follow(&path);
            *self = match (before, after) {
                (PathProbe::Missing, PathProbe::Missing) if orders.is_empty() => Self::Missing {
                    root: root.to_path_buf(),
                },
                (PathProbe::Present(before), PathProbe::Present(after)) if before == after => {
                    Self::Loaded {
                        root: root.to_path_buf(),
                        stamp: after,
                        orders,
                    }
                }
                _ => Self::Transient(orders),
            };
        }
        match self {
            Self::Missing { .. } => Ok(&[]),
            Self::Loaded { orders, .. } | Self::Transient(orders) => {
                assert!(orders.len() <= ORDERS_MAX);
                Ok(orders)
            }
            Self::Empty => unreachable!("cache hit or load always populates state"),
        }
    }
}

#[derive(Default)]
struct FollowState {
    orders: QueueCache,
    config_path: Option<PathBuf>,
    config: CachedConfig,
}

#[derive(Clone, Copy, PartialEq, Eq)]
struct DirIdentity {
    link: (u64, u64),
    target: (u64, u64),
}

struct DirWatch {
    dir: PathBuf,
    target: OsString,
    identity: DirIdentity,
    invalid: Arc<AtomicBool>,
    placing: Placing,
    told: Receiver<()>,
}

enum SlotState {
    Absent,
    Watching(DirWatch),
    Failed(String),
}

struct WatchSlot {
    changed: tokio_watch::Sender<u64>,
    events: tokio_watch::Receiver<u64>,
    state: SlotState,
}

impl WatchSlot {
    fn new() -> Self {
        let (changed, events) = tokio_watch::channel(0_u64);
        Self {
            changed,
            events,
            state: SlotState::Absent,
        }
    }

    fn sync(&mut self, spec: Option<(&Path, &OsStr)>) {
        let Some((dir, target)) = spec else {
            self.state = SlotState::Absent;
            return;
        };
        assert!(!dir.as_os_str().is_empty());
        assert!(!target.is_empty());
        let identity = match dir_identity(dir) {
            Ok(Some(identity)) => identity,
            Ok(None) => {
                self.state = SlotState::Absent;
                return;
            }
            Err(error) => {
                self.record_failure(dir, error.to_string());
                return;
            }
        };
        if let SlotState::Watching(current) = &self.state
            && current.dir == dir
            && current.target == target
            && current.identity == identity
            && !current.invalid.load(Ordering::Acquire)
        {
            return;
        }
        if matches!(self.state, SlotState::Watching(_)) {
            self.state = SlotState::Absent;
        }
        let invalid = Arc::new(AtomicBool::new(false));
        match attach_dir_watch(dir, target, self.changed.clone(), Arc::clone(&invalid)) {
            Ok((placing, told)) => {
                self.state = SlotState::Watching(DirWatch {
                    dir: dir.to_path_buf(),
                    target: target.to_os_string(),
                    identity,
                    invalid,
                    placing,
                    told,
                });
            }
            Err(error) => {
                self.record_failure(dir, error.to_string());
            }
        }
    }

    fn wait_until_placed(&mut self, deadline: Instant) {
        let SlotState::Watching(watch) = &self.state else {
            return;
        };
        let left = deadline.saturating_duration_since(Instant::now());
        let _ = watch.told.recv_timeout(left);
        let Placed::Refused(error) = watch.placing.placed() else {
            return;
        };
        if crate::watch::missing(error) {
            self.state = SlotState::Absent;
        } else {
            let (dir, message) = (watch.dir.clone(), error.to_string());
            self.record_failure(&dir, message);
        }
    }

    fn record_failure(&mut self, dir: &Path, message: String) {
        let already_logged = matches!(&self.state, SlotState::Failed(prev) if prev == &message);
        if !already_logged {
            log::say(&format!(
                "Talk queue watch on {} fell back to polling: {message}",
                dir.display()
            ));
        }
        self.state = SlotState::Failed(message);
    }

    fn mark_unchanged(&mut self) {
        self.events.mark_unchanged();
    }

    async fn changed(&mut self) {
        let Ok(()) = self.events.changed().await else {
            unreachable!("WatchSlot holds its own sender");
        };
    }
}

struct QueueWatches {
    queue: WatchSlot,
    config: WatchSlot,
}

impl QueueWatches {
    fn new() -> Self {
        Self {
            queue: WatchSlot::new(),
            config: WatchSlot::new(),
        }
    }

    fn sync(
        &mut self,
        queue_dir: Option<&Path>,
        config_path: Option<&Path>,
        placed_within: Duration,
    ) {
        self.queue
            .sync(queue_dir.map(|dir| (dir, OsStr::new(FILE))));
        self.config.sync(config_path.and_then(watch_target));
        let deadline = Instant::now() + placed_within;
        self.queue.wait_until_placed(deadline);
        self.config.wait_until_placed(deadline);
    }

    fn mark_unchanged(&mut self) {
        self.queue.mark_unchanged();
        self.config.mark_unchanged();
    }

    async fn queue_changed(&mut self) {
        self.queue.changed().await;
    }

    async fn config_changed(&mut self) {
        self.config.changed().await;
    }

    async fn any_changed(&mut self) {
        tokio::select! {
            () = self.queue.changed() => {}
            () = self.config.changed() => {}
        }
    }
}

fn watch_target(path: &Path) -> Option<(&Path, &OsStr)> {
    let dir = path
        .parent()
        .filter(|parent| !parent.as_os_str().is_empty())?;
    let name = path.file_name().filter(|name| !name.is_empty())?;
    Some((dir, name))
}

fn dir_identity(path: &Path) -> io::Result<Option<DirIdentity>> {
    let link_meta = match fs::symlink_metadata(path) {
        Ok(meta) => meta,
        Err(error) if error.kind() == ErrorKind::NotFound => return Ok(None),
        Err(error) => return Err(error),
    };
    let link = (link_meta.dev(), link_meta.ino());
    let target = if link_meta.file_type().is_symlink() {
        let target_meta = match fs::metadata(path) {
            Ok(meta) => meta,
            Err(error) if error.kind() == ErrorKind::NotFound => return Ok(None),
            Err(error) => return Err(error),
        };
        if !target_meta.is_dir() {
            return Ok(None);
        }
        (target_meta.dev(), target_meta.ino())
    } else {
        if !link_meta.is_dir() {
            return Ok(None);
        }
        link
    };
    Ok(Some(DirIdentity { link, target }))
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum EventAction {
    Ignore,
    Wake,
    Invalidate,
}

fn classify_event(
    event: &notify::Result<Event>,
    root: &Path,
    canonical: &Path,
    target: &OsStr,
) -> EventAction {
    assert!(!target.is_empty());
    let Ok(event) = event else {
        return EventAction::Invalidate;
    };
    if event.need_rescan() {
        return EventAction::Invalidate;
    }
    if event.kind.is_access() {
        return EventAction::Ignore;
    }
    if event
        .paths
        .iter()
        .any(|path| path == root || path == canonical)
    {
        return EventAction::Invalidate;
    }
    if event.paths.is_empty() {
        return EventAction::Wake;
    }
    if event
        .paths
        .iter()
        .any(|path| path.file_name() == Some(target))
    {
        return EventAction::Wake;
    }
    EventAction::Ignore
}

fn attach_dir_watch(
    dir: &Path,
    target: &OsStr,
    changed: tokio_watch::Sender<u64>,
    invalid: Arc<AtomicBool>,
) -> io::Result<(Placing, Receiver<()>)> {
    assert!(!dir.as_os_str().is_empty());
    assert!(!target.is_empty());
    let root = dir.to_path_buf();
    let canonical = fs::canonicalize(dir).unwrap_or_else(|_| root.clone());
    let target_name = target.to_os_string();
    let read_again = changed.clone();
    let hears = move |event: &notify::Result<Event>| match classify_event(
        event,
        &root,
        &canonical,
        &target_name,
    ) {
        EventAction::Ignore => {}
        EventAction::Wake => {
            changed.send_modify(|generation| {
                *generation = generation.wrapping_add(1);
            });
        }
        EventAction::Invalidate => {
            if let Err(error) = event {
                log::say(&format!("Talk queue watch on {}: {error}", root.display()));
            }
            invalid.store(true, Ordering::Release);
            changed.send_modify(|generation| {
                *generation = generation.wrapping_add(1);
            });
        }
    };
    let (tell, told) = sync_channel(1);
    let placed = move |_: Placed<'_>| {
        read_again.send_modify(|generation| {
            *generation = generation.wrapping_add(1);
        });
        let _ = tell.try_send(());
    };
    let folders = BTreeSet::from([dir.to_path_buf()]);
    let placing = crate::watch::shared()?.watch(folders, hears, placed)?;
    Ok((placing, told))
}

#[must_use]
fn next_boundary_wait(local: tz::LocalDateTime, limits: QueueLimits) -> Duration {
    const DAY_SECS: i64 = 24 * 60 * 60;
    let now_secs = local.seconds_since_midnight();
    let from_secs = limits.from.time().seconds_since_midnight();
    let until_secs = limits.until.time().seconds_since_midnight();
    assert!(from_secs > until_secs);
    assert!((0..DAY_SECS).contains(&now_secs));
    let remaining = if open(local, limits) {
        if now_secs < until_secs {
            until_secs - now_secs
        } else {
            DAY_SECS - now_secs + until_secs
        }
    } else {
        from_secs - now_secs
    };
    assert!(remaining > 0);
    assert!(remaining < DAY_SECS);
    let secs = u64::try_from(remaining).expect("positive seconds fit u64");
    let wait = Duration::from_secs(secs).clamp(MIN_WAIT, WINDOW_WAIT_MAX);
    assert!(wait >= MIN_WAIT);
    assert!(wait <= WINDOW_WAIT_MAX);
    wait
}

type QueueRootFn = Arc<dyn Fn() -> Result<PathBuf, String> + Send + Sync>;
type ConfigPathFn = Arc<dyn Fn() -> Option<PathBuf> + Send + Sync>;
type NowFn = Arc<dyn Fn() -> tz::LocalDateTime + Send + Sync>;
type ReadOrdersFn = Arc<dyn Fn(&Path) -> Result<Vec<Order>, String> + Send + Sync>;

#[derive(Clone)]
struct FollowHooks {
    queue_root: QueueRootFn,
    config_path: ConfigPathFn,
    now: NowFn,
    read_orders: ReadOrdersFn,
    fallback: Duration,
    placed_within: Duration,
}

impl FollowHooks {
    fn production() -> Self {
        Self {
            queue_root: Arc::new(crate::talk::folder),
            config_path: Arc::new(config::config_path),
            now: Arc::new(now),
            read_orders: Arc::new(read),
            fallback: crate::watch::RECONCILE,
            placed_within: PLACED_WITHIN,
        }
    }
}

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
    follow_with(
        Worker {
            core,
            layouts,
            flows,
        },
        pending,
        FollowHooks::production(),
    )
    .await;
}

async fn follow_with(worker: Worker, pending: Arc<AtomicBool>, hooks: FollowHooks) {
    assert!(!hooks.fallback.is_zero());
    assert!(hooks.fallback <= WINDOW_WAIT_MAX);
    let queue_root = Arc::clone(&hooks.queue_root);
    if let Err(error) = tokio::task::spawn_blocking(move || make_queue_dir(&queue_root)).await {
        log::say(&format!("Talk queue stopped: {error}"));
        return;
    }
    let mut watches = QueueWatches::new();
    let mut state = FollowState::default();
    let mut last_error = None;
    loop {
        let worker = worker.clone();
        let pending = Arc::clone(&pending);
        let hooks_step = hooks.clone();
        let result = tokio::task::spawn_blocking(move || {
            let queue_root = (hooks_step.queue_root)();
            let config_path = (hooks_step.config_path)();
            let queue_dir = queue_root.as_ref().ok().map(PathBuf::as_path);
            watches.sync(queue_dir, config_path.as_deref(), hooks_step.placed_within);
            watches.mark_unchanged();
            let outcome = follow_step(
                &worker,
                &mut state,
                &pending,
                queue_root,
                config_path.as_deref(),
                &hooks_step,
            );
            (state, watches, outcome)
        })
        .await;
        let wait = match result {
            Ok((next_state, next_watches, Ok(wait))) => {
                state = next_state;
                watches = next_watches;
                last_error = None;
                wait
            }
            Ok((next_state, next_watches, Err(why))) => {
                state = next_state;
                watches = next_watches;
                if last_error.as_ref() != Some(&why) {
                    log::say(&format!("Talk queue: {why}"));
                    last_error = Some(why);
                }
                Wait::Error
            }
            Err(error) => {
                log::say(&format!("Talk queue stopped: {error}"));
                return;
            }
        };
        match wait {
            Wait::Idle => {
                tokio::select! {
                    () = watches.queue_changed() => {}
                    () = tokio::time::sleep(hooks.fallback) => {}
                }
            }
            Wait::Window(delay) => {
                assert!(delay >= MIN_WAIT);
                assert!(delay <= WINDOW_WAIT_MAX);
                tokio::select! {
                    () = watches.any_changed() => {}
                    () = tokio::time::sleep(delay.min(hooks.fallback)) => {}
                }
            }
            Wait::RetryOnChange(delay) => {
                assert!(delay >= MIN_WAIT);
                assert!(delay <= WINDOW_WAIT_MAX);
                tokio::select! {
                    () = watches.any_changed() => {}
                    () = tokio::time::sleep(delay) => {}
                }
            }
            Wait::Backoff(delay) => {
                assert!(delay >= MIN_WAIT);
                assert!(delay <= WINDOW_WAIT_MAX);
                tokio::select! {
                    () = watches.config_changed() => {}
                    () = tokio::time::sleep(delay) => {}
                }
            }
            Wait::Error => {
                tokio::select! {
                    () = watches.any_changed() => {}
                    () = tokio::time::sleep(hooks.fallback) => {}
                }
            }
        }
    }
}

fn make_queue_dir(queue_root: &QueueRootFn) {
    let Ok(dir) = queue_root() else {
        return;
    };
    if let Err(error) = fs::create_dir_all(&dir) {
        log::say(&format!(
            "Talk queue cannot make {}: {error}",
            dir.display()
        ));
    }
}

fn follow_step(
    worker: &Worker,
    state: &mut FollowState,
    pending: &AtomicBool,
    queue_root: Result<PathBuf, String>,
    config_path: Option<&Path>,
    hooks: &FollowHooks,
) -> Result<Wait, String> {
    let root = queue_root?;
    let orders = state
        .orders
        .load_with(&root, |path| (hooks.read_orders)(path))?;
    let waiting = orders
        .iter()
        .any(|order| !matches!(order.state, State::Left(_)));
    pending.store(waiting, Ordering::Release);
    if !waiting {
        return Ok(Wait::Idle);
    }
    let limits = if let Some(path) = config_path {
        if state.config_path.as_deref() != Some(path) {
            state.config_path = Some(path.to_path_buf());
            state.config = CachedConfig::default();
        }
        limits_from(state.config.current_at(path))?
    } else {
        if state.config_path.is_some() {
            state.config_path = None;
            state.config = CachedConfig::default();
        }
        QueueLimits::default()
    };
    worker.tick_at(&root, orders, limits, (hooks.now)())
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
    fn tick_at(
        &self,
        root: &Path,
        orders: &[Order],
        limits: QueueLimits,
        local: tz::LocalDateTime,
    ) -> Result<Wait, String> {
        let tonight = night(local, limits);
        if orders.iter().any(|order| {
            order.state == State::Starting
                || (order.night < tonight && !matches!(order.state, State::Left(_)))
        }) {
            leave_overdue(root, limits, local)?;
            return Ok(Wait::Backoff(POLL));
        }
        let Some(order) = orders
            .iter()
            .find(|order| order.night == tonight && !matches!(order.state, State::Left(_)))
        else {
            return Ok(Wait::Window(next_boundary_wait(local, limits)));
        };
        if !open(local, limits) {
            return Ok(Wait::Window(next_boundary_wait(local, limits)));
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
                    return Ok(Wait::RetryOnChange(POLL));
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
        Ok(Wait::Backoff(delay))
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
        let cached_claude = budget::ClaudeUsageCache::read();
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
        assert_eq!(config.warnings().count(), 0);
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
            let config = parse_toml(&format!("[talk]\n{bad}"));
            assert_eq!(config.queue_warnings.len(), 1, "{bad}");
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
        crate::state::write_private_in_standard_dir(
            &file,
            &serde_json::to_vec(&duplicate).unwrap(),
            super::super::QUEUE_FILE_SPEC,
            crate::state::WriteDurability::Durable,
        )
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

    fn local_at(hour: u8, minute: u8, second: u8) -> tz::LocalDateTime {
        tz::LocalDateTime::from_unix_with_offset(
            3600 * i64::from(hour) + 60 * i64::from(minute) + i64::from(second),
            0,
        )
    }

    fn dummy_worker() -> Worker {
        let (core, _) = std::sync::mpsc::sync_channel(1);
        let (layouts, _) = std::sync::mpsc::sync_channel(1);
        let (flows, _) = std::sync::mpsc::sync_channel(1);
        Worker {
            core,
            layouts,
            flows,
        }
    }

    const CONFIG_FILE: &str = "config.toml";
    const BEYOND_POLL: lune_waits::Span = lune_waits::Span::of(Duration::from_secs(6));
    const SHORT_QUIET: lune_waits::Span = lune_waits::Span::of(Duration::from_millis(500));

    const UNTOLD: Duration = if cfg!(target_os = "macos") {
        RETRY
    } else {
        WINDOW_WAIT_MAX
    };

    const _: () = assert!(
        UNTOLD.as_secs() < lune_waits::PATIENCE.as_secs()
            || UNTOLD.as_secs() > lune_waits::OUTLASTING.as_secs(),
        "a queue is read again well before a wait runs out, or not at all in a test"
    );

    async fn told_so_far(within: &Path) {
        let within = within.to_path_buf();
        let (told, heard) = tokio::sync::oneshot::channel();
        std::thread::spawn(move || {
            crate::watch::told_so_far(&within);
            told.send(()).unwrap();
        });
        let () = lune_waits::awaited("the writes so far are told of", heard)
            .await
            .unwrap();
    }

    #[test]
    fn queue_cache_skips_redundant_reads_and_recovers_after_errors() {
        let root = tempfile::tempdir().unwrap();
        let mut cache = QueueCache::default();
        let reads = std::sync::atomic::AtomicUsize::new(0);
        let count_read = |dir: &Path| {
            reads.fetch_add(1, Ordering::AcqRel);
            read(dir)
        };

        assert_eq!(cache.load_with(root.path(), count_read).unwrap(), []);
        assert_eq!(reads.load(Ordering::Acquire), 1);
        assert_eq!(cache.load_with(root.path(), count_read).unwrap(), []);
        assert_eq!(reads.load(Ordering::Acquire), 1);

        edit(root.path(), |orders| {
            orders.push(order(1, State::Queued));
            Ok(())
        })
        .unwrap();
        assert_eq!(cache.load_with(root.path(), count_read).unwrap().len(), 1);
        assert_eq!(reads.load(Ordering::Acquire), 2);
        assert_eq!(cache.load_with(root.path(), count_read).unwrap().len(), 1);
        assert_eq!(reads.load(Ordering::Acquire), 2);

        let file = root.path().join(FILE);
        fs::write(&file, "not json").unwrap();
        assert!(cache.load_with(root.path(), count_read).is_err());
        assert_eq!(reads.load(Ordering::Acquire), 3);
        assert!(cache.load_with(root.path(), count_read).is_err());
        assert_eq!(reads.load(Ordering::Acquire), 4);

        fs::remove_file(&file).unwrap();
        assert_eq!(cache.load_with(root.path(), count_read).unwrap(), []);
        assert_eq!(reads.load(Ordering::Acquire), 5);
        assert_eq!(cache.load_with(root.path(), count_read).unwrap(), []);
        assert_eq!(reads.load(Ordering::Acquire), 5);
    }

    #[test]
    fn next_boundary_wait_respects_window_edges_and_fifteen_minute_cap() {
        let limits = QueueLimits::default();
        assert_eq!(
            next_boundary_wait(local_at(12, 0, 0), limits),
            WINDOW_WAIT_MAX
        );
        assert_eq!(
            next_boundary_wait(local_at(19, 50, 15), limits),
            Duration::from_secs(585)
        );
        assert_eq!(
            next_boundary_wait(local_at(19, 59, 59), limits),
            Duration::from_secs(1)
        );
        assert_eq!(
            next_boundary_wait(local_at(20, 0, 0), limits),
            WINDOW_WAIT_MAX
        );
        assert_eq!(
            next_boundary_wait(local_at(7, 55, 30), limits),
            Duration::from_secs(270)
        );
        let midnight = parse_toml("[talk]\nqueue_from='23:50'\nqueue_until='00:05'\n").queue;
        assert_eq!(
            next_boundary_wait(local_at(23, 55, 0), midnight),
            Duration::from_secs(600)
        );

        let worker = dummy_worker();
        let root = tempfile::tempdir().unwrap();
        let tonight_order = order(1, State::Queued);
        assert_eq!(
            worker
                .tick_at(root.path(), &[tonight_order], limits, local_at(19, 50, 0))
                .unwrap(),
            Wait::Window(Duration::from_mins(10))
        );
        let mut future_order = order(2, State::Queued);
        future_order.night =
            tz::LocalDate::from_days_since_epoch(future_order.night.days_since_epoch() + 1);
        assert_eq!(
            worker
                .tick_at(root.path(), &[future_order], limits, local_at(7, 55, 0))
                .unwrap(),
            Wait::Window(Duration::from_mins(5))
        );
    }

    #[tokio::test]
    async fn idle_watcher_wakes_on_external_edits_with_zero_redundant_parses() {
        let root = tempfile::tempdir().unwrap();
        let config_dir = tempfile::tempdir().unwrap();
        let queue_dir = root.path().to_path_buf();
        let config_file = config_dir.path().join(CONFIG_FILE);
        let parses = Arc::new(std::sync::atomic::AtomicUsize::new(0));
        let parses_hook = Arc::clone(&parses);
        let pending = Arc::new(AtomicBool::new(false));
        let hooks = FollowHooks {
            queue_root: Arc::new(move || Ok(queue_dir.clone())),
            config_path: Arc::new(move || Some(config_file.clone())),
            now: Arc::new(|| local_at(12, 0, 0)),
            read_orders: Arc::new(move |dir| {
                parses_hook.fetch_add(1, Ordering::AcqRel);
                read(dir)
            }),
            fallback: UNTOLD,
            placed_within: lune_waits::PATIENCE,
        };
        let task = tokio::spawn(follow_with(dummy_worker(), Arc::clone(&pending), hooks));

        lune_waits::eventually_async("initial idle check completes", async || {
            (parses.load(Ordering::Acquire) >= 1).then_some(())
        })
        .await;
        let baseline = parses.load(Ordering::Acquire);
        assert!(!pending.load(Ordering::Acquire));

        lune_waits::through_async(
            BEYOND_POLL,
            "unchanged idle queue does not re-parse",
            || {
                let current = parses.load(Ordering::Acquire);
                (current > baseline).then_some(current)
            },
        )
        .await;

        edit(root.path(), |orders| {
            orders.push(order(1, State::Queued));
            Ok(())
        })
        .unwrap();
        lune_waits::eventually_async("external add wakes worker and sets pending", async || {
            pending.load(Ordering::Acquire).then_some(())
        })
        .await;

        edit(root.path(), |orders| {
            orders.clear();
            Ok(())
        })
        .unwrap();
        lune_waits::eventually_async(
            "external clear wakes worker and clears pending",
            async || (!pending.load(Ordering::Acquire)).then_some(()),
        )
        .await;
        task.abort();
    }

    #[tokio::test]
    async fn a_queue_is_read_before_its_watch_stands_and_again_once_it_does() {
        let root = tempfile::tempdir().unwrap();
        let queue_dir = root.path().to_path_buf();
        let steps = Arc::new(std::sync::atomic::AtomicUsize::new(0));
        let steps_hook = Arc::clone(&steps);
        let pending = Arc::new(AtomicBool::new(false));
        let hooks = FollowHooks {
            queue_root: Arc::new(move || {
                steps_hook.fetch_add(1, Ordering::AcqRel);
                Ok(queue_dir.clone())
            }),
            config_path: Arc::new(|| None),
            now: Arc::new(|| local_at(12, 0, 0)),
            read_orders: Arc::new(|dir| {
                let orders = read(dir)?;
                if orders.is_empty() {
                    edit(dir, |orders| {
                        orders.push(order(1, State::Queued));
                        Ok(())
                    })?;
                }
                Ok(orders)
            }),
            fallback: UNTOLD,
            placed_within: Duration::ZERO,
        };
        let task = tokio::spawn(follow_with(dummy_worker(), Arc::clone(&pending), hooks));

        lune_waits::eventually_async("the order added after the read is seen", async || {
            pending.load(Ordering::Acquire).then_some(())
        })
        .await;
        assert!(steps.load(Ordering::Acquire) >= 2);
        task.abort();
    }

    #[tokio::test]
    async fn daytime_wait_caches_orders_and_wakes_on_config_update() {
        let root = tempfile::tempdir().unwrap();
        let config_dir = tempfile::tempdir().unwrap();
        let config_file = config_dir.path().join(CONFIG_FILE);
        fs::write(
            &config_file,
            "[talk]\nqueue_from='20:00'\nqueue_until='08:00'\n",
        )
        .unwrap();
        fs::set_permissions(&config_file, fs::Permissions::from_mode(0o600)).unwrap();

        edit(root.path(), |orders| {
            for n in 1..=128 {
                orders.push(order(n, State::Queued));
            }
            Ok(())
        })
        .unwrap();

        told_so_far(root.path()).await;

        let queue_dir = root.path().to_path_buf();
        let config_path_hook = config_file.clone();
        let parses = Arc::new(std::sync::atomic::AtomicUsize::new(0));
        let parses_hook = Arc::clone(&parses);
        let config_checks = Arc::new(std::sync::atomic::AtomicUsize::new(0));
        let config_checks_hook = Arc::clone(&config_checks);
        let pending = Arc::new(AtomicBool::new(false));
        let hooks = FollowHooks {
            queue_root: Arc::new(move || Ok(queue_dir.clone())),
            config_path: Arc::new(move || {
                config_checks_hook.fetch_add(1, Ordering::AcqRel);
                Some(config_path_hook.clone())
            }),
            now: Arc::new(|| local_at(12, 0, 0)),
            read_orders: Arc::new(move |dir| {
                parses_hook.fetch_add(1, Ordering::AcqRel);
                read(dir)
            }),
            fallback: UNTOLD,
            placed_within: lune_waits::PATIENCE,
        };
        let task = tokio::spawn(follow_with(dummy_worker(), Arc::clone(&pending), hooks));

        lune_waits::eventually_async("daytime wait loads 128 orders", async || {
            pending.load(Ordering::Acquire).then_some(())
        })
        .await;
        let baseline_parses = parses.load(Ordering::Acquire);
        let baseline_checks = config_checks.load(Ordering::Acquire);

        lune_waits::through_async(
            BEYOND_POLL,
            "unchanged daytime wait does not re-parse queue or config",
            || {
                let current_parses = parses.load(Ordering::Acquire);
                if current_parses > baseline_parses {
                    return Some(("parses", current_parses));
                }
                let current_checks = config_checks.load(Ordering::Acquire);
                if current_checks > baseline_checks {
                    return Some(("checks", current_checks));
                }
                None
            },
        )
        .await;

        crate::state::write_private_in_standard_dir(
            &config_file,
            b"[talk]\nqueue_from='21:00'\nqueue_until='07:00'\n",
            super::super::QUEUE_FILE_SPEC,
            crate::state::WriteDurability::Durable,
        )
        .unwrap();
        lune_waits::eventually_async("config update wakes worker", async || {
            (config_checks.load(Ordering::Acquire) > baseline_checks).then_some(())
        })
        .await;
        assert_eq!(parses.load(Ordering::Acquire), baseline_parses);
        task.abort();
    }

    #[tokio::test]
    async fn missing_directory_is_made_and_watched_before_the_first_check() {
        let base = tempfile::tempdir().unwrap();
        let queue_dir = base.path().join("Talk");
        let config_file = base.path().join("config").join(CONFIG_FILE);
        let queue_dir_hook = queue_dir.clone();
        let config_hook = config_file.clone();
        let parses = Arc::new(std::sync::atomic::AtomicUsize::new(0));
        let parses_hook = Arc::clone(&parses);
        let pending = Arc::new(AtomicBool::new(false));
        let hooks = FollowHooks {
            queue_root: Arc::new(move || Ok(queue_dir_hook.clone())),
            config_path: Arc::new(move || Some(config_hook.clone())),
            now: Arc::new(|| local_at(12, 0, 0)),
            read_orders: Arc::new(move |dir| {
                parses_hook.fetch_add(1, Ordering::AcqRel);
                read(dir)
            }),
            fallback: UNTOLD,
            placed_within: lune_waits::PATIENCE,
        };
        let task = tokio::spawn(follow_with(dummy_worker(), Arc::clone(&pending), hooks));

        lune_waits::eventually_async("missing directory initial check runs", async || {
            (parses.load(Ordering::Acquire) >= 1).then_some(())
        })
        .await;
        assert!(!pending.load(Ordering::Acquire));

        edit(&queue_dir, |orders| {
            orders.push(order(1, State::Queued));
            Ok(())
        })
        .unwrap();
        lune_waits::eventually_async("watch wakes on the first order", async || {
            pending.load(Ordering::Acquire).then_some(())
        })
        .await;

        edit(&queue_dir, |orders| {
            orders.clear();
            Ok(())
        })
        .unwrap();
        lune_waits::eventually_async("attached watch wakes on clear", async || {
            (!pending.load(Ordering::Acquire)).then_some(())
        })
        .await;
        let settled = parses.load(Ordering::Acquire);
        lune_waits::through_async(
            SHORT_QUIET,
            "attached watch does not poll once idle",
            || {
                let current = parses.load(Ordering::Acquire);
                (current > settled).then_some(current)
            },
        )
        .await;
        task.abort();
    }

    #[test]
    fn queue_cache_rejects_dangling_symlink_and_concurrent_creation() {
        let root = tempfile::tempdir().unwrap();
        let file = root.path().join(FILE);
        let mut cache = QueueCache::default();
        let reads = std::sync::atomic::AtomicUsize::new(0);
        let count_read = |dir: &Path| {
            reads.fetch_add(1, Ordering::AcqRel);
            read(dir)
        };

        assert_eq!(cache.load_with(root.path(), count_read).unwrap(), []);
        assert_eq!(reads.load(Ordering::Acquire), 1);

        std::os::unix::fs::symlink(root.path().join("does-not-exist"), &file).unwrap();
        assert!(cache.load_with(root.path(), count_read).is_err());
        assert_eq!(reads.load(Ordering::Acquire), 2);
        fs::remove_file(&file).unwrap();

        let created = cache
            .load_with(root.path(), |dir| {
                reads.fetch_add(1, Ordering::AcqRel);
                edit(dir, |orders| {
                    orders.push(order(1, State::Queued));
                    Ok(())
                })
                .unwrap();
                read(dir)
            })
            .unwrap();
        assert_eq!(created.len(), 1);
        assert_eq!(reads.load(Ordering::Acquire), 3);

        fs::remove_file(&file).unwrap();
        assert_eq!(cache.load_with(root.path(), count_read).unwrap(), []);
        assert_eq!(reads.load(Ordering::Acquire), 4);
    }

    #[tokio::test]
    async fn held_orders_respect_backoff_without_self_waking_and_wake_on_config_edit() {
        let root = tempfile::tempdir().unwrap();
        let config_dir = tempfile::tempdir().unwrap();
        let config_file = config_dir.path().join(CONFIG_FILE);
        fs::write(
            &config_file,
            "[talk]\nqueue_from='20:00'\nqueue_until='08:00'\n",
        )
        .unwrap();
        fs::set_permissions(&config_file, fs::Permissions::from_mode(0o600)).unwrap();

        edit(root.path(), |orders| {
            orders.push(order(1, State::Queued));
            orders.push(order(2, State::Queued));
            Ok(())
        })
        .unwrap();

        told_so_far(root.path()).await;

        let queue_dir = root.path().to_path_buf();
        let config_hook = config_file.clone();
        let parses = Arc::new(std::sync::atomic::AtomicUsize::new(0));
        let parses_hook = Arc::clone(&parses);
        let steps = Arc::new(std::sync::atomic::AtomicUsize::new(0));
        let steps_hook = Arc::clone(&steps);
        let pending = Arc::new(AtomicBool::new(false));
        let hooks = FollowHooks {
            queue_root: Arc::new(move || Ok(queue_dir.clone())),
            config_path: Arc::new(move || {
                steps_hook.fetch_add(1, Ordering::AcqRel);
                Some(config_hook.clone())
            }),
            now: Arc::new(|| local_at(22, 0, 0)),
            read_orders: Arc::new(move |dir| {
                parses_hook.fetch_add(1, Ordering::AcqRel);
                read(dir)
            }),
            fallback: UNTOLD,
            placed_within: lune_waits::PATIENCE,
        };
        let task = tokio::spawn(follow_with(dummy_worker(), Arc::clone(&pending), hooks));

        lune_waits::eventually_async("first order is held and rotated to back", async || {
            let orders = read(root.path()).ok()?;
            matches!(orders.get(1).map(|o| &o.state), Some(State::Held { .. })).then_some(())
        })
        .await;
        let baseline_steps = steps.load(Ordering::Acquire);
        let baseline_parses = parses.load(Ordering::Acquire);

        lune_waits::through_async(
            SHORT_QUIET,
            "self-written ship-queue.json does not cancel hold backoff",
            || {
                let current_steps = steps.load(Ordering::Acquire);
                if current_steps > baseline_steps {
                    return Some(("steps", current_steps));
                }
                let current_parses = parses.load(Ordering::Acquire);
                if current_parses > baseline_parses {
                    return Some(("parses", current_parses));
                }
                None
            },
        )
        .await;

        crate::state::write_private_in_standard_dir(
            &config_file,
            b"[talk]\nqueue_from='21:00'\nqueue_until='07:00'\n",
            super::super::QUEUE_FILE_SPEC,
            crate::state::WriteDurability::Durable,
        )
        .unwrap();
        lune_waits::eventually_async("config edit wakes held worker immediately", async || {
            let orders = read(root.path()).ok()?;
            orders
                .iter()
                .all(|o| matches!(o.state, State::Held { .. }))
                .then_some(())
        })
        .await;
        task.abort();
    }

    #[tokio::test]
    async fn removed_and_recreated_queue_dir_reattaches_watch_from_idle() {
        let base = tempfile::tempdir().unwrap();
        let queue_dir = base.path().join("Talk");
        fs::create_dir(&queue_dir).unwrap();
        let queue_dir_hook = queue_dir.clone();
        let parses = Arc::new(std::sync::atomic::AtomicUsize::new(0));
        let parses_hook = Arc::clone(&parses);
        let checks = Arc::new(std::sync::atomic::AtomicUsize::new(0));
        let checks_hook = Arc::clone(&checks);
        let pending = Arc::new(AtomicBool::new(false));
        let hooks = FollowHooks {
            queue_root: Arc::new(move || {
                checks_hook.fetch_add(1, Ordering::AcqRel);
                Ok(queue_dir_hook.clone())
            }),
            config_path: Arc::new(|| None),
            now: Arc::new(|| local_at(12, 0, 0)),
            read_orders: Arc::new(move |dir| {
                parses_hook.fetch_add(1, Ordering::AcqRel);
                read(dir)
            }),
            fallback: Duration::from_millis(50),
            placed_within: lune_waits::PATIENCE,
        };
        let task = tokio::spawn(follow_with(dummy_worker(), Arc::clone(&pending), hooks));

        lune_waits::eventually_async("initial idle check completes on existing dir", async || {
            (parses.load(Ordering::Acquire) >= 1).then_some(())
        })
        .await;
        let baseline = parses.load(Ordering::Acquire);
        lune_waits::through_async(SHORT_QUIET, "idle dir does not poll", || {
            let current = parses.load(Ordering::Acquire);
            (current > baseline).then_some(current)
        })
        .await;

        let checked = checks.load(Ordering::Acquire);
        fs::remove_dir_all(&queue_dir).unwrap();
        lune_waits::eventually_async("removed queue dir is checked", async || {
            (checks.load(Ordering::Acquire) > checked).then_some(())
        })
        .await;
        edit(&queue_dir, |orders| {
            orders.push(order(1, State::Queued));
            Ok(())
        })
        .unwrap();
        lune_waits::eventually_async(
            "recreated queue dir wakes worker and sets pending",
            async || pending.load(Ordering::Acquire).then_some(()),
        )
        .await;
        task.abort();
    }

    fn symlinked_config(config_dir: &Path, target_dir: &Path) -> PathBuf {
        let target = target_dir.join("real-config.toml");
        fs::write(&target, "[talk]\nqueue_from='20:00'\nqueue_until='08:00'\n").unwrap();
        fs::set_permissions(&target, fs::Permissions::from_mode(0o600)).unwrap();
        let link = config_dir.join(CONFIG_FILE);
        std::os::unix::fs::symlink(&target, &link).unwrap();
        link
    }

    #[tokio::test]
    async fn symlinked_config_falls_back_to_polling_for_target_edits() {
        let root = tempfile::tempdir().unwrap();
        let config_dir = tempfile::tempdir().unwrap();
        let target_dir = tempfile::tempdir().unwrap();
        let config_link = symlinked_config(config_dir.path(), target_dir.path());

        edit(root.path(), |orders| {
            orders.push(order(1, State::Queued));
            Ok(())
        })
        .unwrap();

        let queue_dir = root.path().to_path_buf();
        let config_hook = config_link.clone();
        let steps = Arc::new(std::sync::atomic::AtomicUsize::new(0));
        let steps_hook = Arc::clone(&steps);
        let pending = Arc::new(AtomicBool::new(false));
        let hooks = FollowHooks {
            queue_root: Arc::new(move || Ok(queue_dir.clone())),
            config_path: Arc::new(move || {
                steps_hook.fetch_add(1, Ordering::AcqRel);
                Some(config_hook.clone())
            }),
            now: Arc::new(|| local_at(12, 0, 0)),
            read_orders: Arc::new(read),
            fallback: Duration::from_millis(50),
            placed_within: lune_waits::PATIENCE,
        };
        let task = tokio::spawn(follow_with(dummy_worker(), Arc::clone(&pending), hooks));

        lune_waits::eventually_async("symlinked config daytime wait loads", async || {
            pending.load(Ordering::Acquire).then_some(())
        })
        .await;
        let baseline = steps.load(Ordering::Acquire);
        lune_waits::eventually_async("symlinked config polls on fallback cadence", async || {
            (steps.load(Ordering::Acquire) > baseline).then_some(())
        })
        .await;
        task.abort();
    }

    #[tokio::test]
    async fn idle_worker_ignores_unrelated_config_edits() {
        let root = tempfile::tempdir().unwrap();
        let config_dir = tempfile::tempdir().unwrap();
        let config_file = config_dir.path().join(CONFIG_FILE);
        fs::write(
            &config_file,
            "[talk]\nqueue_from='20:00'\nqueue_until='08:00'\n",
        )
        .unwrap();
        fs::set_permissions(&config_file, fs::Permissions::from_mode(0o600)).unwrap();

        told_so_far(root.path()).await;

        let queue_dir = root.path().to_path_buf();
        let config_hook = config_file.clone();
        let steps = Arc::new(std::sync::atomic::AtomicUsize::new(0));
        let steps_hook = Arc::clone(&steps);
        let pending = Arc::new(AtomicBool::new(false));
        let hooks = FollowHooks {
            queue_root: Arc::new(move || Ok(queue_dir.clone())),
            config_path: Arc::new(move || {
                steps_hook.fetch_add(1, Ordering::AcqRel);
                Some(config_hook.clone())
            }),
            now: Arc::new(|| local_at(12, 0, 0)),
            read_orders: Arc::new(read),
            fallback: UNTOLD,
            placed_within: lune_waits::PATIENCE,
        };
        let task = tokio::spawn(follow_with(dummy_worker(), Arc::clone(&pending), hooks));

        lune_waits::eventually_async("initial idle check runs", async || {
            (steps.load(Ordering::Acquire) >= 1).then_some(())
        })
        .await;
        let baseline = steps.load(Ordering::Acquire);

        crate::state::write_private_in_standard_dir(
            &config_file,
            b"[talk]\nqueue_from='21:00'\nqueue_until='07:00'\n",
            super::super::QUEUE_FILE_SPEC,
            crate::state::WriteDurability::Durable,
        )
        .unwrap();
        lune_waits::through_async(
            SHORT_QUIET,
            "config edits do not wake an idle queue worker",
            || {
                let current = steps.load(Ordering::Acquire);
                (current > baseline).then_some(current)
            },
        )
        .await;
        task.abort();
    }
}

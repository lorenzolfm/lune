use std::collections::BTreeMap;
use std::ffi::OsStr;
use std::fs;
use std::hash::{BuildHasher, RandomState};
use std::io::ErrorKind;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::mpsc::{self, TrySendError};
use std::sync::{Arc, Condvar, Mutex};
use std::thread;
use std::time::Duration;

pub use luned::state::Unset;
use notify::{RecommendedWatcher, RecursiveMode, Watcher};

use luned::log;

use crate::host::{Event, ToLoop};

pub const PATHS_MAX: usize = 64;
pub const LOCAL_WRITES_MAX: usize = 1024;
pub const READ_RETRIES_MAX: usize = 8;
const RACE_REQUEUE_DELAY: Duration = Duration::from_millis(1);

const _: () = assert!(PATHS_MAX > 0);
const _: () = assert!(LOCAL_WRITES_MAX > 0);
const _: () = assert!(READ_RETRIES_MAX > 0);

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, PartialOrd, Ord)]
pub struct Observed(u64);

impl Observed {
    #[cfg(test)]
    pub const LATEST: Self = Self(u64::MAX - 1);
    pub const ZERO: Self = Self(0);

    fn settled(generation: u64) -> Self {
        assert_eq!(generation % 2, 0, "a settled write generation must be even");
        Self(generation)
    }
}

#[cfg(test)]
const _: () = assert!(Observed::LATEST.0.is_multiple_of(2));

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum ReadOutcome<T> {
    Settled(Observed, T),
    Raced(Observed, T),
    Empty,
    RacedEmpty,
}

#[derive(Clone, Debug)]
pub struct WriteClock(Arc<AtomicU64>);

impl WriteClock {
    #[cfg(test)]
    #[must_use]
    pub fn load(&self) -> Observed {
        let raw = self.0.load(Ordering::Acquire);
        Observed::settled(raw - (raw % 2))
    }

    pub fn read_stable<T>(&self, mut read: impl FnMut() -> Option<T>) -> ReadOutcome<T> {
        for _ in 1..READ_RETRIES_MAX {
            let before = self.0.load(Ordering::Acquire);
            if before.is_multiple_of(2) {
                let value = read();
                let after = self.0.load(Ordering::Acquire);
                if before == after {
                    return match value {
                        Some(value) => ReadOutcome::Settled(Observed::settled(before), value),
                        None => ReadOutcome::Empty,
                    };
                }
            }
            thread::yield_now();
        }
        let before = self.0.load(Ordering::Acquire);
        let value = read();
        let after = self.0.load(Ordering::Acquire);
        let settled = Observed::settled(before - (before % 2));
        if before.is_multiple_of(2) && before == after {
            match value {
                Some(value) => ReadOutcome::Settled(settled, value),
                None => ReadOutcome::Empty,
            }
        } else {
            match value {
                Some(value) => ReadOutcome::Raced(settled, value),
                None => ReadOutcome::RacedEmpty,
            }
        }
    }
}

pub struct WriteGuard<'a> {
    clock: &'a AtomicU64,
    finished: bool,
}

impl<'a> WriteGuard<'a> {
    fn begin(clock: &'a AtomicU64) -> Self {
        let previous = clock.fetch_add(1, Ordering::AcqRel);
        assert!(previous <= u64::MAX - 2, "write generation counter ran out");
        let started = previous + 1;
        assert_eq!(started % 2, 1, "a local write must enter an odd generation");
        Self {
            clock,
            finished: false,
        }
    }

    #[must_use]
    pub fn finish(mut self) -> Observed {
        self.finished = true;
        let ended = self.clock.fetch_add(1, Ordering::AcqRel) + 1;
        Observed::settled(ended)
    }
}

impl Drop for WriteGuard<'_> {
    fn drop(&mut self) {
        if !self.finished {
            let ended = self.clock.fetch_add(1, Ordering::AcqRel) + 1;
            assert_eq!(
                ended % 2,
                0,
                "a local write must exit to an even generation"
            );
        }
    }
}

pub struct LocalWrites<K> {
    clock: Arc<AtomicU64>,
    entries: BTreeMap<K, Observed>,
    stale_before: Observed,
}

impl<K> Default for LocalWrites<K> {
    fn default() -> Self {
        Self {
            clock: Arc::new(AtomicU64::new(0)),
            entries: BTreeMap::new(),
            stale_before: Observed::ZERO,
        }
    }
}

impl<K: Ord> LocalWrites<K> {
    #[must_use]
    pub fn clock(&self) -> WriteClock {
        WriteClock(Arc::clone(&self.clock))
    }

    #[must_use]
    pub fn begin(&self) -> WriteGuard<'_> {
        WriteGuard::begin(&self.clock)
    }

    pub fn record(&mut self, key: K, settled: Observed) {
        assert!(
            self.entries.len() <= LOCAL_WRITES_MAX,
            "local writes never exceed LOCAL_WRITES_MAX"
        );
        if !self.entries.contains_key(&key) && self.entries.len() == LOCAL_WRITES_MAX {
            let compacted = self
                .entries
                .values()
                .copied()
                .max()
                .unwrap_or(self.stale_before);
            self.stale_before = self.stale_before.max(compacted);
            self.entries.clear();
        }
        self.entries.insert(key, settled);
        assert!(
            self.entries.len() <= LOCAL_WRITES_MAX,
            "local writes stay within LOCAL_WRITES_MAX"
        );
    }

    #[must_use]
    pub fn accept(&mut self, observed: Observed) -> bool {
        if observed < self.stale_before {
            return false;
        }
        self.entries.retain(|_, written_at| *written_at > observed);
        assert!(
            self.entries.len() <= LOCAL_WRITES_MAX,
            "local writes stay within LOCAL_WRITES_MAX"
        );
        true
    }

    #[must_use]
    pub fn protects(&self, key: &K) -> bool {
        self.entries.contains_key(key)
    }

    pub fn protected(&self) -> impl Iterator<Item = &K> + '_ {
        self.entries.keys()
    }

    pub fn clear(&mut self) {
        self.entries.clear();
        self.stale_before = Observed::ZERO;
    }
}

pub struct DirTarget {
    dir: PathBuf,
    canonical: Option<PathBuf>,
}

impl DirTarget {
    #[must_use]
    pub fn new(dir: PathBuf) -> Self {
        let canonical = fs::canonicalize(&dir).ok();
        Self { dir, canonical }
    }

    #[must_use]
    pub fn dir(&self) -> &Path {
        &self.dir
    }

    #[must_use]
    pub fn matches_dir(&self, path: &Path) -> bool {
        path == self.dir || self.canonical.as_deref() == Some(path)
    }

    #[must_use]
    pub fn owns(&self, path: &Path) -> bool {
        path.parent().is_some_and(|parent| self.matches_dir(parent))
    }
}

#[must_use]
pub fn path_present(path: &Path) -> Option<bool> {
    match fs::symlink_metadata(path) {
        Ok(_) => Some(true),
        Err(error) if error.kind() == ErrorKind::NotFound => Some(false),
        Err(_) => None,
    }
}

pub struct Loaded {
    pub event: Option<Event>,
    pub raced: bool,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Changes {
    Paths(Vec<PathBuf>),
    Rescan,
}

#[derive(Default)]
enum Pending {
    #[default]
    Idle,
    Dirty(Changes),
    Closed,
}

impl Pending {
    fn record(&mut self, change: notify::Result<notify::Event>) -> bool {
        if matches!(self, Pending::Closed) {
            return false;
        }
        match change {
            Err(_) => {
                *self = Pending::Dirty(Changes::Rescan);
                true
            }
            Ok(change) => {
                if change.kind.is_access() {
                    return false;
                }
                if change.need_rescan() || change.paths.is_empty() {
                    *self = Pending::Dirty(Changes::Rescan);
                    return true;
                }
                for path in change.paths {
                    self.push_path(path);
                    if matches!(self, Pending::Dirty(Changes::Rescan)) {
                        break;
                    }
                }
                true
            }
        }
    }

    fn push_path(&mut self, path: PathBuf) {
        match self {
            Pending::Closed | Pending::Dirty(Changes::Rescan) => {}
            Pending::Idle => {
                *self = Pending::Dirty(Changes::Paths(vec![path]));
            }
            Pending::Dirty(Changes::Paths(paths)) => {
                assert!(!paths.is_empty(), "pending paths are never empty");
                assert!(
                    paths.len() <= PATHS_MAX,
                    "pending paths never exceed PATHS_MAX"
                );
                if paths.contains(&path) {
                    return;
                }
                if paths.len() == PATHS_MAX {
                    *self = Pending::Dirty(Changes::Rescan);
                } else {
                    paths.push(path);
                }
            }
        }
    }

    fn requeue(&mut self, changes: Changes) {
        match changes {
            Changes::Rescan => {
                if !matches!(self, Pending::Closed) {
                    *self = Pending::Dirty(Changes::Rescan);
                }
            }
            Changes::Paths(paths) => {
                assert!(!paths.is_empty(), "requeued paths are never empty");
                assert!(
                    paths.len() <= PATHS_MAX,
                    "requeued paths never exceed PATHS_MAX"
                );
                for path in paths {
                    self.push_path(path);
                    if matches!(self, Pending::Closed | Pending::Dirty(Changes::Rescan)) {
                        break;
                    }
                }
            }
        }
    }

    fn take(&mut self) -> Option<Changes> {
        let Pending::Dirty(_) = self else {
            return None;
        };
        let Pending::Dirty(changes) = std::mem::replace(self, Pending::Idle) else {
            return None;
        };
        if let Changes::Paths(paths) = &changes {
            assert!(!paths.is_empty(), "taken paths are never empty");
            assert!(
                paths.len() <= PATHS_MAX,
                "taken paths never exceed PATHS_MAX"
            );
        }
        Some(changes)
    }
}

struct Queue {
    pending: Mutex<Pending>,
    wake: Condvar,
}

impl Queue {
    fn new() -> Arc<Self> {
        Arc::new(Self {
            pending: Mutex::new(Pending::default()),
            wake: Condvar::new(),
        })
    }

    fn push(&self, change: notify::Result<notify::Event>) {
        let mut pending = self
            .pending
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        if matches!(*pending, Pending::Closed) {
            log::say("a change was not heard: lune's events are gone");
            return;
        }
        let was_idle = matches!(*pending, Pending::Idle);
        if pending.record(change) && was_idle {
            self.wake.notify_one();
        }
    }

    fn requeue(&self, changes: Changes) {
        let mut pending = self
            .pending
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let was_idle = matches!(*pending, Pending::Idle);
        pending.requeue(changes);
        if was_idle && matches!(*pending, Pending::Dirty(_)) {
            self.wake.notify_one();
        }
    }

    fn take(&self) -> Option<Changes> {
        let mut pending = self
            .pending
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        while matches!(*pending, Pending::Idle) {
            pending = self
                .wake
                .wait(pending)
                .unwrap_or_else(std::sync::PoisonError::into_inner);
        }
        pending.take()
    }

    fn close(&self) {
        let mut pending = self
            .pending
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        *pending = Pending::Closed;
        self.wake.notify_one();
    }
}

struct CloseOnDrop(Arc<Queue>);

impl Drop for CloseOnDrop {
    fn drop(&mut self) {
        self.0.close();
    }
}

#[derive(Clone, Debug)]
pub struct Folder(Result<PathBuf, Unset>);

impl Folder {
    #[must_use]
    pub fn of_user() -> Folder {
        Folder(luned::state::folder())
    }

    #[must_use]
    pub fn at(folder: PathBuf) -> Folder {
        assert!(
            folder.is_absolute(),
            "{} is no absolute state folder",
            folder.display()
        );
        Folder(Ok(folder))
    }

    pub fn root(&self) -> Result<&Path, Unset> {
        let root = self.0.as_deref().map_err(|unset| *unset)?;
        assert!(
            root.is_absolute(),
            "state folder root must be absolute: {}",
            root.display()
        );
        Ok(root)
    }

    pub fn path(&self, name: &str) -> Result<PathBuf, Unset> {
        let file = Path::new(name).file_name();
        assert_eq!(
            file,
            Some(OsStr::new(name)),
            "lune keeps its state in the folder itself"
        );
        self.0
            .as_ref()
            .map(|folder| folder.join(name))
            .map_err(|unset| *unset)
    }
}

pub fn unfinished() -> String {
    format!("{:016x}.new", RandomState::new().hash_one(()))
}

pub fn watch(
    dirs: &[&Path],
    events: ToLoop,
    mut load: impl FnMut(&Changes) -> Loaded + Send + 'static,
) -> notify::Result<RecommendedWatcher> {
    if dirs.is_empty() {
        return notify::recommended_watcher(|_| {});
    }
    let queue = Queue::new();
    let close = CloseOnDrop(Arc::clone(&queue));
    let mut watcher = notify::recommended_watcher(move |change: notify::Result<notify::Event>| {
        close.0.push(change);
    })?;
    for dir in dirs {
        watcher.watch(dir, RecursiveMode::NonRecursive)?;
    }
    let worker_queue = Arc::clone(&queue);
    thread::spawn(move || {
        while let Some(changes) = worker_queue.take() {
            let loaded = load(&changes);
            if loaded.raced {
                thread::sleep(RACE_REQUEUE_DELAY);
                worker_queue.requeue(changes);
            }
            let Some(event) = loaded.event else {
                continue;
            };
            if events.send(event).is_err() {
                worker_queue.close();
                return;
            }
        }
    });
    Ok(watcher)
}

pub fn watch_file(
    file: &Path,
    events: ToLoop,
    event: fn() -> Event,
) -> notify::Result<RecommendedWatcher> {
    let dir = file
        .parent()
        .ok_or_else(|| notify::Error::generic("a file in no folder"))?;
    let name = file
        .file_name()
        .ok_or_else(|| notify::Error::generic("a file with no name"))?;
    let name = name.to_owned();
    let wanted = move |change: &notify::Event| {
        let named = |path: &PathBuf| path.file_name() == Some(name.as_os_str());
        change.paths.is_empty() || change.paths.iter().any(named)
    };
    watching(&[dir], wanted, events, event)
}

fn watching(
    dirs: &[&Path],
    wanted: impl Fn(&notify::Event) -> bool + Send + 'static,
    events: ToLoop,
    event: fn() -> Event,
) -> notify::Result<RecommendedWatcher> {
    let (nudge, nudged) = mpsc::sync_channel::<()>(1);
    thread::spawn(move || {
        for () in nudged {
            if events.send(event()).is_err() {
                return;
            }
        }
    });
    let mut watcher = notify::recommended_watcher(move |change: notify::Result<notify::Event>| {
        if change.is_ok_and(|change| change.kind.is_access() || !wanted(&change)) {
            return;
        }
        match nudge.try_send(()) {
            Ok(()) | Err(TrySendError::Full(())) => {}
            Err(TrySendError::Disconnected(())) => {
                log::say("a change was not heard: lune's events are gone");
            }
        }
    })?;
    for dir in dirs {
        watcher.watch(dir, RecursiveMode::NonRecursive)?;
    }
    Ok(watcher)
}

#[cfg(test)]
mod tests {
    use notify::event::{AccessKind, CreateKind, Flag, ModifyKind};
    use notify::{Event as NotifyEvent, EventKind};

    use super::*;

    fn modify(paths: Vec<PathBuf>) -> NotifyEvent {
        let mut event = NotifyEvent::new(EventKind::Modify(ModifyKind::Any));
        event.paths = paths;
        event
    }

    #[test]
    fn pending_coalesces_paths_and_ignores_access_events() {
        let mut pending = Pending::default();
        let access =
            NotifyEvent::new(EventKind::Access(AccessKind::Any)).add_path(PathBuf::from("/tmp/a"));
        assert!(!pending.record(Ok(access)));
        assert!(pending.take().is_none());

        assert!(pending.record(Ok(modify(vec![PathBuf::from("/tmp/a")]))));
        assert!(pending.record(Ok(modify(vec![
            PathBuf::from("/tmp/a"),
            PathBuf::from("/tmp/b"),
        ]))));
        assert_eq!(
            pending.take(),
            Some(Changes::Paths(vec![
                PathBuf::from("/tmp/a"),
                PathBuf::from("/tmp/b"),
            ]))
        );
        assert!(pending.take().is_none());
    }

    #[test]
    fn pending_falls_back_to_rescan_on_error_empty_flag_or_overflow() {
        let mut pending = Pending::default();
        assert!(pending.record(Err(notify::Error::generic("boom"))));
        assert_eq!(pending.take(), Some(Changes::Rescan));

        assert!(pending.record(Ok(modify(Vec::new()))));
        assert_eq!(pending.take(), Some(Changes::Rescan));

        let flagged = NotifyEvent::new(EventKind::Create(CreateKind::Any))
            .add_path(PathBuf::from("/tmp/a"))
            .set_flag(Flag::Rescan);
        assert!(pending.record(Ok(flagged)));
        assert_eq!(pending.take(), Some(Changes::Rescan));

        for index in 0..=PATHS_MAX {
            assert!(pending.record(Ok(modify(vec![PathBuf::from(format!("/tmp/{index}"))]))));
        }
        assert_eq!(pending.take(), Some(Changes::Rescan));
    }

    #[test]
    fn pending_closed_stops_delivering_queued_work() {
        let queue = Queue::new();
        queue.push(Ok(modify(vec![PathBuf::from("/tmp/a")])));
        queue.close();
        assert_eq!(queue.take(), None);
    }

    #[test]
    fn write_clock_detects_overlapping_write_and_recovers_after_finish_or_drop() {
        let mut writes = LocalWrites::<u64>::default();
        let clock = writes.clock();
        assert_eq!(
            clock.read_stable(|| Some(1_u32)),
            ReadOutcome::Settled(Observed::ZERO, 1)
        );

        {
            let _aborted = writes.begin();
            assert_eq!(
                clock.read_stable(|| Some(2_u32)),
                ReadOutcome::Raced(Observed::ZERO, 2)
            );
        }
        let after_drop = clock.load();
        assert!(after_drop > Observed::ZERO);
        assert_eq!(
            clock.read_stable(|| Some(3_u32)),
            ReadOutcome::Settled(after_drop, 3)
        );

        let guard = writes.begin();
        assert_eq!(
            clock.read_stable(|| Some(4_u32)),
            ReadOutcome::Raced(after_drop, 4)
        );
        let settled = guard.finish();
        assert!(settled > after_drop);
        writes.record(1, settled);
        assert_eq!(
            clock.read_stable(|| Some(5_u32)),
            ReadOutcome::Settled(settled, 5)
        );
    }

    #[test]
    fn local_writes_compacts_at_bound_and_rejects_older_updates() {
        let mut writes = LocalWrites::<usize>::default();
        let mut oldest = Observed::ZERO;
        let mut latest = Observed::ZERO;
        for key in 0..(LOCAL_WRITES_MAX + 32) {
            let settled = writes.begin().finish();
            if key == 0 {
                oldest = settled;
            }
            latest = settled;
            writes.record(key, settled);
            assert!(writes.entries.len() <= LOCAL_WRITES_MAX);
        }
        assert!(!writes.accept(oldest));
        assert!(writes.accept(latest));
        assert!(writes.entries.is_empty());
    }

    #[test]
    fn path_present_treats_broken_symlink_as_present_and_missing_as_absent() {
        let scratch = tempfile::tempdir().unwrap();
        let file = scratch.path().join("kept");
        let missing = scratch.path().join("missing");
        let broken = scratch.path().join("broken");
        fs::write(&file, "").unwrap();
        std::os::unix::fs::symlink(scratch.path().join("nowhere"), &broken).unwrap();
        assert_eq!(path_present(&file), Some(true));
        assert_eq!(path_present(&broken), Some(true));
        assert_eq!(path_present(&missing), Some(false));
    }
}

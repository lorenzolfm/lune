use std::ffi::OsStr;
use std::hash::{BuildHasher, RandomState};
use std::path::{Path, PathBuf};
use std::sync::mpsc::{self, TrySendError};
use std::sync::{Arc, Condvar, Mutex};
use std::thread;

pub use luned::state::Unset;
use notify::{RecommendedWatcher, RecursiveMode, Watcher};

use luned::log;

use crate::host::{Event, ToLoop};

pub const PATHS_MAX: usize = 64;

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Changes {
    Paths(Vec<PathBuf>),
    Rescan,
}

#[derive(Default)]
struct Pending {
    paths: Vec<PathBuf>,
    rescan: bool,
    awake: bool,
    closed: bool,
}

impl Pending {
    fn record(&mut self, change: notify::Result<notify::Event>) -> bool {
        match change {
            Err(_) => {
                self.mark_rescan();
                true
            }
            Ok(change) => {
                if change.kind.is_access() {
                    return false;
                }
                if change.need_rescan() || change.paths.is_empty() {
                    self.mark_rescan();
                } else {
                    for path in change.paths {
                        self.push_path(path);
                    }
                }
                self.awake = true;
                true
            }
        }
    }

    fn mark_rescan(&mut self) {
        self.rescan = true;
        self.paths.clear();
        self.awake = true;
    }

    fn push_path(&mut self, path: PathBuf) {
        if self.rescan || self.paths.contains(&path) {
            return;
        }
        if self.paths.len() >= PATHS_MAX {
            self.mark_rescan();
        } else {
            self.paths.push(path);
        }
    }

    fn take(&mut self) -> Changes {
        self.awake = false;
        if self.rescan {
            self.rescan = false;
            self.paths.clear();
            Changes::Rescan
        } else {
            Changes::Paths(std::mem::take(&mut self.paths))
        }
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
        if pending.closed {
            log::say("a change was not heard: lune's events are gone");
            return;
        }
        if pending.record(change) {
            self.wake.notify_one();
        }
    }

    fn take(&self) -> Option<Changes> {
        let mut pending = self
            .pending
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        while !pending.awake && !pending.closed {
            pending = self
                .wake
                .wait(pending)
                .unwrap_or_else(std::sync::PoisonError::into_inner);
        }
        if pending.closed && !pending.awake {
            return None;
        }
        Some(pending.take())
    }

    fn close(&self) {
        let mut pending = self
            .pending
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        pending.closed = true;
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
    mut load: impl FnMut(Changes) -> Option<Event> + Send + 'static,
) -> notify::Result<RecommendedWatcher> {
    let queue = Queue::new();
    let worker_queue = Arc::clone(&queue);
    thread::spawn(move || {
        while let Some(changes) = worker_queue.take() {
            let Some(event) = load(changes) else {
                continue;
            };
            if events.send(event).is_err() {
                worker_queue.close();
                return;
            }
        }
    });
    let close = CloseOnDrop(Arc::clone(&queue));
    let mut watcher = notify::recommended_watcher(move |change: notify::Result<notify::Event>| {
        close.0.push(change);
    })?;
    for dir in dirs {
        watcher.watch(dir, RecursiveMode::NonRecursive)?;
    }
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
        assert!(!pending.awake);

        assert!(pending.record(Ok(modify(vec![PathBuf::from("/tmp/a")]))));
        assert!(pending.record(Ok(modify(vec![
            PathBuf::from("/tmp/a"),
            PathBuf::from("/tmp/b"),
        ]))));
        assert_eq!(
            pending.take(),
            Changes::Paths(vec![PathBuf::from("/tmp/a"), PathBuf::from("/tmp/b")])
        );
        assert!(!pending.awake);
    }

    #[test]
    fn pending_falls_back_to_rescan_on_error_empty_flag_or_overflow() {
        let mut pending = Pending::default();
        assert!(pending.record(Err(notify::Error::generic("boom"))));
        assert_eq!(pending.take(), Changes::Rescan);

        assert!(pending.record(Ok(modify(Vec::new()))));
        assert_eq!(pending.take(), Changes::Rescan);

        let flagged = NotifyEvent::new(EventKind::Create(CreateKind::Any))
            .add_path(PathBuf::from("/tmp/a"))
            .set_flag(Flag::Rescan);
        assert!(pending.record(Ok(flagged)));
        assert_eq!(pending.take(), Changes::Rescan);

        for index in 0..=PATHS_MAX {
            assert!(pending.record(Ok(modify(vec![PathBuf::from(format!("/tmp/{index}"))]))));
        }
        assert_eq!(pending.take(), Changes::Rescan);
    }
}

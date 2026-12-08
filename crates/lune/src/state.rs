use std::ffi::OsStr;
use std::hash::{BuildHasher, RandomState};
use std::path::{Path, PathBuf};
use std::sync::mpsc::{self, TrySendError};
use std::thread;

pub use luned::state::Unset;
use notify::{RecommendedWatcher, RecursiveMode, Watcher};

use luned::log;

use crate::host::{Event, ToLoop};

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
    event: fn() -> Event,
) -> notify::Result<RecommendedWatcher> {
    watching(dirs, |_| true, events, event)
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

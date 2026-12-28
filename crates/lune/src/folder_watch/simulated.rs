use std::collections::{BTreeMap, BTreeSet};
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Condvar, Mutex, MutexGuard, PoisonError};

use notify::{Config, Event, EventHandler, EventKind, PathsMut, RecursiveMode, Watcher};

use super::{Hears, System};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Answer {
    Stands,
    Refuses,
    Stalls,
}

#[derive(Clone)]
pub struct Simulated(Arc<Shared>);

struct Shared {
    state: Mutex<State>,
    answered: Condvar,
}

struct State {
    answer: Answer,
    placing: usize,
    made: u64,
    streams: BTreeMap<u64, Stream>,
}

struct Stream {
    folders: BTreeMap<PathBuf, PathBuf>,
    hears: Arc<Mutex<Hears>>,
    stands: bool,
}

impl Stream {
    fn covers(&self, path: &Path) -> bool {
        self.stands
            && self
                .folders
                .values()
                .any(|folder| path == folder || path.parent() == Some(folder.as_path()))
    }
}

impl Shared {
    fn locked(&self) -> MutexGuard<'_, State> {
        self.state.lock().unwrap_or_else(PoisonError::into_inner)
    }
}

impl Simulated {
    #[must_use]
    pub fn that(answer: Answer) -> Simulated {
        Simulated(Arc::new(Shared {
            state: Mutex::new(State {
                answer,
                placing: 0,
                made: 0,
                streams: BTreeMap::new(),
            }),
            answered: Condvar::new(),
        }))
    }

    #[must_use]
    pub fn system(&self) -> System {
        let shared = Arc::clone(&self.0);
        System(Arc::new(move |hears| {
            let mut state = shared.locked();
            let id = state.made;
            state.made += 1;
            let stream = Stream {
                folders: BTreeMap::new(),
                hears: Arc::new(Mutex::new(hears)),
                stands: false,
            };
            state.streams.insert(id, stream);
            Ok(Box::new(Watched {
                shared: Arc::clone(&shared),
                id,
            }))
        }))
    }

    pub fn answers(&self, answer: Answer) {
        self.0.locked().answer = answer;
        self.0.answered.notify_all();
    }

    #[must_use]
    pub fn is_placing(&self) -> bool {
        self.0.locked().placing > 0
    }

    #[must_use]
    pub fn watched(&self) -> BTreeSet<PathBuf> {
        let state = self.0.locked();
        let standing = state.streams.values().filter(|stream| stream.stands);
        standing
            .flat_map(|stream| stream.folders.values().cloned())
            .collect()
    }

    #[must_use]
    pub fn watches(&self, folder: &Path) -> bool {
        self.watched().contains(&real(folder))
    }

    #[must_use]
    pub fn tells(&self, kind: EventKind, path: &Path) -> bool {
        let path = real(path);
        let hearing: Vec<Arc<Mutex<Hears>>> = self
            .0
            .locked()
            .streams
            .values()
            .filter(|stream| stream.covers(&path))
            .map(|stream| Arc::clone(&stream.hears))
            .collect();
        for hears in &hearing {
            let mut hears = hears.lock().unwrap_or_else(PoisonError::into_inner);
            hears(Ok(Event::new(kind).add_path(path.clone())));
        }
        !hearing.is_empty()
    }
}

fn real(path: &Path) -> PathBuf {
    let folder = path
        .parent()
        .and_then(|folder| fs::canonicalize(folder).ok());
    match (folder, path.file_name()) {
        (Some(folder), Some(name)) => folder.join(name),
        _ => path.to_owned(),
    }
}

struct Watched {
    shared: Arc<Shared>,
    id: u64,
}

impl Watched {
    fn edited<T>(&self, edit: impl FnOnce(&mut Stream) -> T) -> T {
        let mut state = self.shared.locked();
        let stream = state.streams.get_mut(&self.id);
        edit(stream.expect("a stream lasts as long as its watcher"))
    }
}

impl Drop for Watched {
    fn drop(&mut self) {
        self.shared.locked().streams.remove(&self.id);
    }
}

impl Watcher for Watched {
    fn new<F: EventHandler>(_: F, _: Config) -> notify::Result<Self> {
        unreachable!("made by the system it asks")
    }

    fn watch(&mut self, _: &Path, _: RecursiveMode) -> notify::Result<()> {
        unreachable!("paths are watched a batch at a time")
    }

    fn unwatch(&mut self, _: &Path) -> notify::Result<()> {
        unreachable!("paths are let go a batch at a time")
    }

    fn paths_mut<'me>(&'me mut self) -> Box<dyn PathsMut + 'me> {
        self.edited(|stream| stream.stands = false);
        Box::new(Edits(self))
    }

    fn kind() -> notify::WatcherKind {
        notify::WatcherKind::NullWatcher
    }
}

struct Edits<'a>(&'a Watched);

impl PathsMut for Edits<'_> {
    fn add(&mut self, path: &Path, mode: RecursiveMode) -> notify::Result<()> {
        assert_eq!(mode, RecursiveMode::NonRecursive);
        let found = fs::canonicalize(path)
            .map_err(|error| notify::Error::io(error).add_path(path.to_owned()))?;
        self.0
            .edited(|stream| stream.folders.insert(path.to_owned(), found));
        Ok(())
    }

    fn remove(&mut self, path: &Path) -> notify::Result<()> {
        match self.0.edited(|stream| stream.folders.remove(path)) {
            Some(_) => Ok(()),
            None => Err(notify::Error::watch_not_found().add_path(path.to_owned())),
        }
    }

    fn commit(self: Box<Self>) -> notify::Result<()> {
        let Watched { shared, id } = self.0;
        let mut state = shared.locked();
        state.placing += 1;
        let mut state = shared
            .answered
            .wait_while(state, |state| state.answer == Answer::Stalls)
            .unwrap_or_else(PoisonError::into_inner);
        state.placing -= 1;
        let answer = state.answer;
        let stream = state.streams.get_mut(id);
        let stream = stream.expect("a stream lasts as long as its watcher");
        if stream.folders.is_empty() {
            return Ok(());
        }
        if answer == Answer::Refuses {
            return Err(notify::Error::generic("unable to start FSEvent stream"));
        }
        stream.stands = true;
        Ok(())
    }
}

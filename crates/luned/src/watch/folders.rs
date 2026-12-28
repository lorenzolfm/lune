use std::collections::{BTreeMap, BTreeSet};
use std::fs;
use std::io;
use std::path::{Path, PathBuf};
use std::sync::mpsc::{self, Receiver, SyncSender, TrySendError};
use std::sync::{Arc, Mutex, MutexGuard, OnceLock, PoisonError};
use std::thread;

use notify::event::Flag;
use notify::{Event, EventKind, RecommendedWatcher, RecursiveMode, Watcher as _};

use super::settle;

const STREAM_FOLLOWS_PATHS: bool = cfg!(target_os = "macos");

static SHARED: Mutex<Option<Folders>> = Mutex::new(None);

pub type Missed = BTreeMap<PathBuf, Arc<notify::Error>>;

type Outcome = Result<Missed, Arc<notify::Error>>;
type Hears = Arc<dyn Fn(&notify::Result<Event>) + Send + Sync>;
type Told = Box<dyn FnOnce(Placed<'_>) + Send>;

pub struct Started<W> {
    pub watcher: W,
    pub missed: Vec<(PathBuf, notify::Error)>,
}

pub fn start<'a>(
    paths: impl IntoIterator<Item = (&'a Path, RecursiveMode)>,
    handler: impl notify::EventHandler,
) -> notify::Result<Started<RecommendedWatcher>> {
    let config = notify::Config::default().with_follow_symlinks(false);
    let mut watcher = RecommendedWatcher::new(handler, config)?;
    let mut missed = Vec::new();
    let mut adding = watcher.paths_mut();
    for (path, mode) in paths {
        if let Err(error) = adding.add(path, mode) {
            missed.push((path.to_owned(), error));
        }
    }
    adding.commit()?;
    Ok(Started { watcher, missed })
}

pub fn shared() -> io::Result<Folders> {
    let mut shared = SHARED.lock().unwrap_or_else(PoisonError::into_inner);
    if let Some(folders) = &*shared {
        return Ok(folders.clone());
    }
    let folders = Folders::begun(|folders, routes| {
        let each = folders.iter();
        start(
            each.map(|folder| (folder.as_path(), RecursiveMode::NonRecursive)),
            routes,
        )
    })?;
    Ok(shared.insert(folders).clone())
}

#[derive(Clone)]
pub struct Folders {
    routes: Routes,
    edited: SyncSender<()>,
}

impl Folders {
    pub fn begun<W: 'static>(
        start: impl FnMut(&BTreeSet<PathBuf>, Routes) -> notify::Result<Started<W>> + Send + 'static,
    ) -> io::Result<Folders> {
        let routes = Routes::default();
        let (edited, heard) = mpsc::sync_channel(1);
        let of = routes.clone();
        thread::Builder::new()
            .name("folder watch".to_owned())
            .spawn(move || {
                let stream = Stream {
                    routes: of,
                    start,
                    standing: None,
                    covers: BTreeSet::new(),
                };
                stream.follow(&heard);
            })?;
        Ok(Folders { routes, edited })
    }

    pub fn watch(
        &self,
        folders: BTreeSet<PathBuf>,
        hears: impl Fn(&notify::Result<Event>) + Send + Sync + 'static,
        told: impl FnOnce(Placed<'_>) + Send + 'static,
    ) -> io::Result<Placing> {
        assert_ne!(folders.len(), 0, "a watch is on some folder");
        let outcome = Arc::new(OnceLock::new());
        let placing = Placing {
            asked: folders.len(),
            outcome: Arc::clone(&outcome),
            routes: self.routes.clone(),
            id: self.routes.ask(Watch {
                folders,
                found: BTreeMap::new(),
                hears: Arc::new(hears),
                told: Some(Box::new(told)),
                outcome,
            }),
        };
        match self.edited.try_send(()) {
            Ok(()) | Err(TrySendError::Full(())) => Ok(placing),
            Err(TrySendError::Disconnected(())) => {
                Err(io::Error::other("the thread that watches folders ended"))
            }
        }
    }
}

pub struct Placing {
    id: u64,
    asked: usize,
    outcome: Arc<OnceLock<Outcome>>,
    routes: Routes,
}

pub enum Placed<'a> {
    NotYet,
    Stands(&'a Missed),
    Refused(&'a notify::Error),
}

impl Placed<'_> {
    fn of(outcome: &Outcome, asked: usize) -> Placed<'_> {
        match outcome {
            Err(error) => Placed::Refused(error),
            Ok(missed) => {
                assert!(missed.len() <= asked, "a folder is missed once");
                match missed.values().next() {
                    Some(error) if missed.len() == asked => Placed::Refused(error),
                    Some(_) | None => Placed::Stands(missed),
                }
            }
        }
    }
}

impl Placing {
    #[must_use]
    pub fn placed(&self) -> Placed<'_> {
        match self.outcome.get() {
            None => Placed::NotYet,
            Some(outcome) => Placed::of(outcome, self.asked),
        }
    }

    #[cfg(test)]
    pub fn waited_for(&self) -> Placed<'_> {
        Placed::of(self.outcome.wait(), self.asked)
    }
}

impl Drop for Placing {
    fn drop(&mut self) {
        let let_go = self.routes.locked().asked.remove(&self.id);
        drop(let_go);
    }
}

#[derive(Clone, Default)]
pub struct Routes(Arc<Mutex<Watches>>);

#[derive(Default)]
struct Watches {
    made: u64,
    asked: BTreeMap<u64, Watch>,
}

struct Watch {
    folders: BTreeSet<PathBuf>,
    found: BTreeMap<PathBuf, PathBuf>,
    hears: Hears,
    told: Option<Told>,
    outcome: Arc<OnceLock<Outcome>>,
}

struct Found {
    id: u64,
    folders: BTreeMap<PathBuf, PathBuf>,
    missed: Missed,
}

impl Watch {
    fn heard(&self, event: &Event) -> Option<Event> {
        let paths: Vec<PathBuf> = event
            .paths
            .iter()
            .filter_map(|path| self.named(path))
            .collect();
        (!paths.is_empty()).then(|| Event {
            paths,
            ..event.clone()
        })
    }

    fn named(&self, path: &Path) -> Option<PathBuf> {
        if let Some(folder) = self.found.get(path) {
            return Some(folder.clone());
        }
        let folder = self.found.get(path.parent()?)?;
        Some(folder.join(path.file_name()?))
    }

    fn placed(&mut self, outcome: Outcome) -> impl FnOnce() + use<> {
        let (asked, set) = (self.folders.len(), Arc::clone(&self.outcome));
        let told = self.told.take().expect("a watch is placed once");
        assert!(set.set(outcome).is_ok(), "a watch is placed once");
        move || {
            let outcome = set.get().expect("its outcome was just set");
            told(Placed::of(outcome, asked));
        }
    }
}

impl notify::EventHandler for Routes {
    fn handle_event(&mut self, event: notify::Result<Event>) {
        self.tell(&event);
    }
}

impl Routes {
    fn locked(&self) -> MutexGuard<'_, Watches> {
        self.0.lock().unwrap_or_else(PoisonError::into_inner)
    }

    fn ask(&self, watch: Watch) -> u64 {
        let mut watches = self.locked();
        let id = watches.made;
        watches.made += 1;
        let before = watches.asked.insert(id, watch);
        assert!(before.is_none(), "each watch has an id of its own");
        id
    }

    fn tell(&self, event: &notify::Result<Event>) {
        let named = event
            .as_ref()
            .ok()
            .filter(|event| !event.need_rescan() && !event.paths.is_empty());
        let told: Vec<(Hears, Option<notify::Result<Event>>)> = self
            .locked()
            .asked
            .values()
            .filter(|watch| !watch.found.is_empty())
            .filter_map(|watch| {
                let heard = match named {
                    Some(event) => Some(Ok(watch.heard(event)?)),
                    None => None,
                };
                Some((Arc::clone(&watch.hears), heard))
            })
            .collect();
        for (hears, heard) in &told {
            hears(heard.as_ref().unwrap_or(event));
        }
    }

    fn tell_restarted(&self, covers: &BTreeSet<PathBuf>) {
        let read_again = Ok(Event::new(EventKind::Any));
        let lost = Ok(Event::new(EventKind::Other).set_flag(Flag::Rescan));
        let told: Vec<(Hears, bool)> = self
            .locked()
            .asked
            .values()
            .filter(|watch| !watch.found.is_empty())
            .map(|watch| {
                let covered = watch.found.keys().all(|folder| covers.contains(folder));
                (Arc::clone(&watch.hears), covered)
            })
            .collect();
        for (hears, covered) in told {
            hears(if covered { &read_again } else { &lost });
        }
    }

    fn found(&self) -> Vec<Found> {
        let unplaced: Vec<(u64, BTreeSet<PathBuf>)> = self
            .locked()
            .asked
            .iter()
            .filter(|(_, watch)| watch.outcome.get().is_none())
            .map(|(&id, watch)| (id, watch.folders.clone()))
            .collect();
        unplaced
            .into_iter()
            .map(|(id, folders)| {
                let (mut found, mut missed) = (BTreeMap::new(), Missed::new());
                for folder in folders {
                    match fs::canonicalize(&folder) {
                        Ok(real) => {
                            found.insert(real, folder);
                        }
                        Err(error) => {
                            let error = notify::Error::io(error).add_path(folder.clone());
                            missed.insert(folder, Arc::new(error));
                        }
                    }
                }
                Found {
                    id,
                    folders: found,
                    missed,
                }
            })
            .collect()
    }

    fn standing(&self) -> BTreeSet<PathBuf> {
        let watches = self.locked();
        let folders = watches.asked.values().flat_map(|watch| watch.found.keys());
        folders.cloned().collect()
    }

    fn stand(&self, placed: Vec<Found>, missed: &Missed) {
        let mut told = Vec::new();
        {
            let mut watches = self.locked();
            for found in placed {
                let Some(watch) = watches.asked.get_mut(&found.id) else {
                    continue;
                };
                let mut lacks = found.missed;
                for (real, folder) in found.folders {
                    if let Some(error) = missed.get(&real) {
                        lacks.insert(folder, Arc::clone(error));
                    } else {
                        watch.found.insert(real, folder);
                    }
                }
                told.push(watch.placed(Ok(lacks)));
            }
        }
        for tell in told {
            tell();
        }
    }

    fn refuse(&self, refused: &[Found], error: notify::Error) {
        let error = Arc::new(error);
        let mut told = Vec::new();
        {
            let mut watches = self.locked();
            for found in refused {
                if let Some(watch) = watches.asked.get_mut(&found.id) {
                    told.push(watch.placed(Err(Arc::clone(&error))));
                }
            }
        }
        for tell in told {
            tell();
        }
    }
}

struct Stream<W, S> {
    routes: Routes,
    start: S,
    standing: Option<W>,
    covers: BTreeSet<PathBuf>,
}

impl<W, S> Stream<W, S>
where
    S: FnMut(&BTreeSet<PathBuf>, Routes) -> notify::Result<Started<W>>,
{
    fn follow(mut self, edited: &Receiver<()>) {
        while let Ok(()) = edited.recv() {
            settle(edited);
            self.place();
        }
    }

    fn place(&mut self) {
        let found = self.routes.found();
        let mut wanted: BTreeSet<PathBuf> = found
            .iter()
            .flat_map(|found| found.folders.keys().cloned())
            .collect();
        if wanted.is_empty() || (STREAM_FOLLOWS_PATHS && wanted.is_subset(&self.covers)) {
            self.routes.stand(found, &Missed::new());
            return;
        }
        wanted.extend(self.routes.standing());
        match (self.start)(&wanted, self.routes.clone()) {
            Ok(Started { watcher, missed }) => {
                let missed: Missed = missed
                    .into_iter()
                    .map(|(folder, error)| (folder, Arc::new(error)))
                    .collect();
                wanted.retain(|folder| !missed.contains_key(folder));
                self.covers = wanted;
                let before = self.standing.replace(watcher);
                self.routes.tell_restarted(&self.covers);
                self.routes.stand(found, &missed);
                drop(before);
            }
            Err(error) => self.routes.refuse(&found, error),
        }
    }
}

#[cfg(test)]
mod tests {
    use std::sync::mpsc::{Sender, channel};

    use lune_waits::{eventually, eventually_told, heard, never};
    use notify::event::{CreateKind, ModifyKind, RenameMode};

    use super::*;

    type Answer = notify::Result<Started<Standing>>;

    struct Standing(Sender<()>);

    impl Drop for Standing {
        fn drop(&mut self) {
            let _ = self.0.send(());
        }
    }

    struct System {
        folders: Folders,
        asked: Receiver<(BTreeSet<PathBuf>, Routes)>,
        answers: Sender<Answer>,
        dropped: Receiver<()>,
        drops: Sender<()>,
    }

    impl System {
        fn begun() -> System {
            let (ask, asked) = channel();
            let (answers, answered) = channel::<Answer>();
            let (drops, dropped) = channel();
            let folders = Folders::begun(move |folders, routes| {
                ask.send((folders.clone(), routes)).unwrap();
                heard("the system answers", &answered)
            })
            .unwrap();
            System {
                folders,
                asked,
                answers,
                dropped,
                drops,
            }
        }

        fn starts(&self, missed: Vec<(PathBuf, notify::Error)>) {
            let watcher = Standing(self.drops.clone());
            self.answers.send(Ok(Started { watcher, missed })).unwrap();
        }

        fn watch(&self, folder: &Path) -> (Placing, Receiver<Event>, Receiver<bool>) {
            let (tell, events) = channel();
            let (told, stands) = channel();
            let hears = move |event: &notify::Result<Event>| {
                let _ = tell.send(event.as_ref().unwrap().clone());
            };
            let placing = self
                .folders
                .watch(BTreeSet::from([folder.to_owned()]), hears, move |placed| {
                    let _ = told.send(matches!(placed, Placed::Stands(_)));
                })
                .unwrap();
            (placing, events, stands)
        }
    }

    fn folder(scratch: &Path, name: &str) -> PathBuf {
        let folder = fs::canonicalize(scratch).unwrap().join(name);
        fs::create_dir(&folder).unwrap();
        folder
    }

    fn made(path: PathBuf) -> Event {
        Event::new(EventKind::Create(CreateKind::File)).add_path(path)
    }

    #[test]
    fn watches_asked_for_together_share_one_stream_and_hold_nobody_up() {
        let (scratch, system) = (tempfile::tempdir().unwrap(), System::begun());
        let [first, second] = ["first", "second"].map(|name| folder(scratch.path(), name));
        let (one, heard_one, one_stands) = system.watch(&first);
        let (two, heard_two, two_stands) = system.watch(&second);
        assert!(matches!(one.placed(), Placed::NotYet));

        let (asked, routes) = heard("one stream is asked for", &system.asked);
        assert_eq!(asked, BTreeSet::from([first.clone(), second.clone()]));
        assert!(matches!(two.placed(), Placed::NotYet));
        system.starts(Vec::new());
        assert!(heard("the first stands", &one_stands));
        assert!(heard("the second stands", &two_stands));
        assert!(matches!(one.waited_for(), Placed::Stands(missed) if missed.is_empty()));

        routes.tell(&Ok(made(first.join("file"))));
        let event = heard("a file in the first", &heard_one);
        assert_eq!(event.paths, [first.join("file")]);
        assert!(heard_two.try_recv().is_err());
        routes.tell(&Ok(made(first.join("deep").join("file"))));
        assert!(heard_one.try_recv().is_err());

        let moved = EventKind::Modify(ModifyKind::Name(RenameMode::Both));
        let both = Event::new(moved)
            .add_path(first.join("file"))
            .add_path(second.join("file"));
        routes.tell(&Ok(both));
        let left = heard("the file left the first", &heard_one);
        assert_eq!(left.paths, [first.join("file")]);
        let came = heard("the file came to the second", &heard_two);
        assert_eq!(came.paths, [second.join("file")]);

        drop(one);
        routes.tell(&Ok(made(first.join("later"))));
        assert!(heard_one.try_recv().is_err());
        assert!(system.asked.try_recv().is_err());
    }

    #[test]
    fn a_later_watch_starts_a_new_stream_before_the_old_goes_and_all_read_again() {
        let (scratch, system) = (tempfile::tempdir().unwrap(), System::begun());
        let [first, second] = ["first", "second"].map(|name| folder(scratch.path(), name));
        let (one, heard_one, one_stands) = system.watch(&first);
        let _ = heard("a stream is asked for", &system.asked);
        system.starts(Vec::new());
        assert!(heard("the first stands", &one_stands));
        assert!(heard_one.try_recv().is_err());

        let (two, heard_two, two_stands) = system.watch(&second);
        let (asked, _) = heard("another stream is asked for", &system.asked);
        assert_eq!(asked, BTreeSet::from([first.clone(), second]));
        assert!(matches!(one.placed(), Placed::Stands(_)));
        assert!(system.dropped.try_recv().is_err());
        system.starts(Vec::new());
        assert!(heard("the second stands", &two_stands));
        let () = heard("the first stream goes", &system.dropped);
        let again = heard("the first is read again", &heard_one);
        assert!(again.paths.is_empty() && !again.need_rescan());
        assert!(heard_two.try_recv().is_err());

        fs::remove_dir(&first).unwrap();
        let third = folder(scratch.path(), "third");
        let (_three, _, three_stands) = system.watch(&third);
        let _ = heard("a third stream is asked for", &system.asked);
        system.starts(vec![(first, notify::Error::path_not_found())]);
        assert!(heard("the third stands", &three_stands));
        let lost = heard("the first is told its folder went", &heard_one);
        assert!(lost.need_rescan());
        assert!(!heard("the second is read again", &heard_two).need_rescan());
        drop(two);
    }

    #[test]
    fn a_refusal_is_told_to_those_who_asked_and_leaves_what_stands() {
        let (scratch, system) = (tempfile::tempdir().unwrap(), System::begun());
        let [first, second] = ["first", "second"].map(|name| folder(scratch.path(), name));
        let (one, heard_one, one_stands) = system.watch(&first);
        let (_, routes) = heard("a stream is asked for", &system.asked);
        system.starts(Vec::new());
        assert!(heard("the first stands", &one_stands));

        let (two, _, two_stands) = system.watch(&second);
        let _ = heard("another stream is asked for", &system.asked);
        let refusal = notify::Error::generic("unable to start FSEvent stream");
        assert!(system.answers.send(Err(refusal)).is_ok());
        assert!(!heard("the second is refused", &two_stands));
        assert!(matches!(two.placed(), Placed::Refused(_)));
        assert!(matches!(one.placed(), Placed::Stands(_)));
        assert!(system.dropped.try_recv().is_err());
        routes.tell(&Ok(made(first.join("file"))));
        let _ = heard("the first still hears", &heard_one);

        let missing = scratch.path().join("missing");
        let (none, _, none_stands) = system.watch(&missing);
        assert!(!heard("a missing folder is refused", &none_stands));
        assert!(matches!(none.placed(), Placed::Refused(error) if super::super::missing(error)));
        assert!(system.asked.try_recv().is_err());
    }

    #[test]
    fn a_folder_that_did_not_start_is_missed_alone() {
        let (scratch, system) = (tempfile::tempdir().unwrap(), System::begun());
        let [first, second] = ["first", "second"].map(|name| folder(scratch.path(), name));
        let (told, stands) = channel();
        let both = BTreeSet::from([first.clone(), second.clone()]);
        let placing = system
            .folders
            .watch(both, |_| {}, move |_| told.send(()).unwrap())
            .unwrap();
        let _ = heard("a stream is asked for", &system.asked);
        system.starts(vec![(second.clone(), notify::Error::generic("no room"))]);
        let () = heard("the watch stands", &stands);
        let Placed::Stands(missed) = placing.placed() else {
            panic!("one of its folders is watched");
        };
        assert!(missed.keys().eq([&second]));
    }

    #[test]
    fn a_linked_folder_is_told_of_by_the_name_it_was_asked_by() {
        let scratch = tempfile::tempdir().unwrap();
        let real = folder(scratch.path(), "real");
        let link = real.with_file_name("link");
        std::os::unix::fs::symlink(&real, &link).unwrap();
        let (tell, events) = channel();
        let hears = move |event: &notify::Result<Event>| {
            let _ = tell.send(event.as_ref().unwrap().paths.clone());
        };
        let folders = shared().unwrap();
        let watch = folders
            .watch(BTreeSet::from([link.clone()]), hears, |_| {})
            .unwrap();
        assert!(matches!(watch.waited_for(), Placed::Stands(_)));
        let write = || fs::write(real.join("file"), "").unwrap();
        write();
        eventually_told("a file in the linked folder", write, || {
            let paths = events.try_recv().ok()?;
            paths.contains(&link.join("file")).then_some(())
        });
        drop(watch);
        while events.try_recv().is_ok() {}
        write();
        never("a watch let go hears", || events.try_recv().ok());
    }

    #[test]
    fn a_folder_made_again_is_heard_by_the_watch_that_asks_again() {
        let scratch = tempfile::tempdir().unwrap();
        let folder = folder(scratch.path(), "folder");
        let folders = shared().unwrap();
        let first = folders
            .watch(BTreeSet::from([folder.clone()]), |_| {}, |_| {})
            .unwrap();
        assert!(matches!(first.waited_for(), Placed::Stands(_)));
        super::super::make_again(&folder);
        let (tell, events) = channel();
        let hears = move |event: &notify::Result<Event>| {
            let _ = tell.send(event.as_ref().unwrap().paths.clone());
        };
        let second = folders
            .watch(BTreeSet::from([folder.clone()]), hears, |_| {})
            .unwrap();
        assert!(matches!(second.waited_for(), Placed::Stands(_)));
        let write = || fs::write(folder.join("file"), "").unwrap();
        write();
        eventually_told("a file in the folder made again", write, || {
            let paths = events.try_recv().ok()?;
            paths.contains(&folder.join("file")).then_some(())
        });
    }

    #[test]
    fn a_dropped_set_of_folders_lets_its_thread_and_stream_go() {
        let (scratch, system) = (tempfile::tempdir().unwrap(), System::begun());
        let (_watch, _, stands) = system.watch(&folder(scratch.path(), "folder"));
        let _ = heard("a stream is asked for", &system.asked);
        system.starts(Vec::new());
        assert!(heard("the watch stands", &stands));
        let System {
            folders, dropped, ..
        } = system;
        drop(folders);
        eventually("the stream goes with its folders", || {
            dropped.try_recv().ok()
        });
    }
}

use std::collections::BTreeMap;
use std::io;
use std::path::{Path, PathBuf};
use std::sync::mpsc::{self, Receiver, RecvTimeoutError, SyncSender, TrySendError};
use std::sync::{Arc, Mutex, PoisonError};
use std::thread;
use std::time::Duration;

use notify::{PathsMut, RecommendedWatcher, RecursiveMode, Watcher as _};

use crate::watch::{self, Started, Troubles};

pub type Paths = BTreeMap<PathBuf, RecursiveMode>;

pub trait Stream: Send {
    fn edits(&mut self) -> Box<dyn PathsMut + '_>;

    #[cfg(test)]
    fn stands(&self) -> bool {
        true
    }
}

impl Stream for RecommendedWatcher {
    fn edits(&mut self) -> Box<dyn PathsMut + '_> {
        self.paths_mut()
    }
}

pub fn place(
    paths: &Paths,
    handler: impl notify::EventHandler,
) -> notify::Result<Started<RecommendedWatcher>> {
    let each = paths.iter();
    watch::start(each.map(|(path, &mode)| (path.as_path(), mode)), handler)
}

#[derive(Default)]
struct Asked {
    paths: Option<Paths>,
    edits: u64,
    stood: u64,
}

pub struct RestartedAside {
    paths: Paths,
    asked: Arc<Mutex<Asked>>,
    edited: SyncSender<()>,
}

impl RestartedAside {
    pub fn begun<W: 'static>(
        place: impl FnMut(&Paths) -> notify::Result<Started<W>> + Send + 'static,
        stands: impl Fn() + Send + 'static,
        again: Duration,
    ) -> io::Result<RestartedAside> {
        assert!(
            !again.is_zero(),
            "a refused stream is not asked for at once"
        );
        let asked = Arc::new(Mutex::new(Asked::default()));
        let (edited, heard) = mpsc::sync_channel(1);
        let restarts = Restarts {
            asked: Arc::clone(&asked),
            place,
            stands,
            again,
        };
        thread::Builder::new()
            .name("git watch".to_owned())
            .spawn(move || restarts.follow(&heard))?;
        Ok(RestartedAside {
            paths: Paths::new(),
            asked,
            edited,
        })
    }
}

impl Stream for RestartedAside {
    fn edits(&mut self) -> Box<dyn PathsMut + '_> {
        Box::new(Edits {
            paths: self.paths.clone(),
            stream: self,
        })
    }

    #[cfg(test)]
    fn stands(&self) -> bool {
        let asked = self.asked.lock().unwrap_or_else(PoisonError::into_inner);
        asked.stood == asked.edits
    }
}

struct Edits<'a> {
    paths: Paths,
    stream: &'a mut RestartedAside,
}

impl PathsMut for Edits<'_> {
    fn add(&mut self, path: &Path, mode: RecursiveMode) -> notify::Result<()> {
        if !path.exists() {
            return Err(notify::Error::path_not_found().add_path(path.to_owned()));
        }
        self.paths.insert(path.to_owned(), mode);
        Ok(())
    }

    fn remove(&mut self, path: &Path) -> notify::Result<()> {
        match self.paths.remove(path) {
            Some(_) => Ok(()),
            None => Err(notify::Error::watch_not_found().add_path(path.to_owned())),
        }
    }

    fn commit(self: Box<Self>) -> notify::Result<()> {
        let Edits { paths, stream } = *self;
        {
            let mut asked = stream.asked.lock().unwrap_or_else(PoisonError::into_inner);
            asked.paths = Some(paths.clone());
            asked.edits += 1;
        }
        stream.paths = paths;
        match stream.edited.try_send(()) {
            Ok(()) | Err(TrySendError::Full(())) => Ok(()),
            Err(TrySendError::Disconnected(())) => {
                Err(notify::Error::generic("the thread that restarts it ended"))
            }
        }
    }
}

struct Restarts<P, S> {
    asked: Arc<Mutex<Asked>>,
    place: P,
    stands: S,
    again: Duration,
}

enum Lacks {
    Nothing,
    Folders(Vec<PathBuf>),
    Everything,
}

impl Lacks {
    fn may_stand_now(&self) -> bool {
        match self {
            Lacks::Nothing => false,
            Lacks::Folders(missed) => missed.iter().any(|path| path.exists()),
            Lacks::Everything => true,
        }
    }
}

impl<W, P, S> Restarts<P, S>
where
    P: FnMut(&Paths) -> notify::Result<Started<W>>,
    S: Fn(),
{
    fn follow(mut self, edited: &Receiver<()>) {
        let mut paths = Paths::new();
        let mut standing = None;
        let mut lacks = Lacks::Nothing;
        let mut troubles = Troubles::default();
        loop {
            let woken = match lacks {
                Lacks::Nothing => edited.recv().map_err(RecvTimeoutError::from),
                Lacks::Folders(_) | Lacks::Everything => edited.recv_timeout(self.again),
            };
            let tried_again = match woken {
                Ok(()) => false,
                Err(RecvTimeoutError::Timeout) => lacks.may_stand_now(),
                Err(RecvTimeoutError::Disconnected) => return,
            };
            let (latest, edits) = {
                let mut asked = self.asked.lock().unwrap_or_else(PoisonError::into_inner);
                (asked.paths.take(), asked.edits)
            };
            if latest.is_none() && !tried_again {
                continue;
            }
            paths = latest.unwrap_or(paths);
            let before = match (self.place)(&paths) {
                Ok(Started { watcher, missed }) => {
                    for (path, error) in &missed {
                        if !watch::missing(error) {
                            troubles.say(watch::swept_alone(path, error));
                        }
                    }
                    lacks = if missed.is_empty() {
                        Lacks::Nothing
                    } else {
                        Lacks::Folders(missed.into_iter().map(|(path, _)| path).collect())
                    };
                    standing.replace(watcher)
                }
                Err(error) => {
                    lacks = Lacks::Everything;
                    troubles.say(format!("git is read on the sweep alone: {error}"));
                    troubles.done();
                    continue;
                }
            };
            troubles.done();
            (self.stands)();
            self.asked
                .lock()
                .unwrap_or_else(PoisonError::into_inner)
                .stood = edits;
            drop(before);
        }
    }
}

#[cfg(test)]
mod tests {
    use std::{fs, slice};

    use lune_waits::{OUTLASTING, eventually, heard};

    use super::*;

    const SOON: Duration = Duration::from_millis(50);

    struct System {
        asked: Receiver<Vec<PathBuf>>,
        answers: SyncSender<notify::Result<Vec<PathBuf>>>,
        stood: Receiver<()>,
        dropped: Receiver<usize>,
    }

    struct Standing(usize, mpsc::Sender<usize>);

    impl Drop for Standing {
        fn drop(&mut self) {
            let _ = self.1.send(self.0);
        }
    }

    fn slow(again: Duration) -> (RestartedAside, System) {
        let (ask, asked) = mpsc::channel();
        let (answers, answered) = mpsc::sync_channel(8);
        let (told, stood) = mpsc::channel();
        let (drops, dropped) = mpsc::channel();
        let mut starts = 0;
        let place = move |paths: &Paths| {
            let _ = ask.send(paths.keys().cloned().collect());
            let missed: Vec<PathBuf> = heard("the system answers", &answered)?;
            let gone = |path| (path, notify::Error::path_not_found());
            starts += 1;
            Ok(Started {
                watcher: Standing(starts, drops.clone()),
                missed: missed.into_iter().map(gone).collect(),
            })
        };
        let stands = move || {
            let _ = told.send(());
        };
        let stream = RestartedAside::begun(place, stands, again).unwrap();
        let system = System {
            asked,
            answers,
            stood,
            dropped,
        };
        (stream, system)
    }

    fn add(stream: &mut RestartedAside, path: &Path) {
        let mut edits = stream.edits();
        edits.add(path, RecursiveMode::NonRecursive).unwrap();
        edits.commit().unwrap();
    }

    fn folders<const N: usize>(within: &Path) -> [PathBuf; N] {
        std::array::from_fn(|n| {
            let folder = within.join(n.to_string());
            fs::create_dir(&folder).unwrap();
            folder
        })
    }

    #[test]
    fn edits_made_while_it_restarts_wait_for_nothing_and_are_one_restart() {
        let dir = tempfile::tempdir().unwrap();
        let [one, two, three] = folders(dir.path());
        let (mut stream, system) = slow(OUTLASTING);
        assert!(stream.stands());
        add(&mut stream, &one);
        let first = heard("the first restart", &system.asked);
        assert_eq!(first, *slice::from_ref(&one));

        add(&mut stream, &two);
        add(&mut stream, &three);
        let mut edits = stream.edits();
        edits.remove(&one).unwrap();
        edits.commit().unwrap();
        assert!(!stream.stands());
        assert!(system.stood.try_recv().is_err());

        system.answers.send(Ok(Vec::new())).unwrap();
        let () = heard("the first stream stands", &system.stood);
        assert_eq!(heard("one restart more", &system.asked), [two, three]);
        assert!(!stream.stands());
        assert!(
            system.dropped.try_recv().is_err(),
            "the first stream is kept until the next stands"
        );

        system.answers.send(Ok(Vec::new())).unwrap();
        let () = heard("the last stream stands", &system.stood);
        assert_eq!(heard("the first stream is let go", &system.dropped), 1);
        eventually("every edit stands", || stream.stands().then_some(()));
        assert!(system.asked.try_recv().is_err());

        drop(stream);
        assert_eq!(heard("the last goes with it", &system.dropped), 2);
    }

    #[test]
    fn a_refused_stream_is_asked_for_again_and_keeps_the_one_before() {
        let dir = tempfile::tempdir().unwrap();
        let [one, two] = folders(dir.path());
        let (mut stream, system) = slow(SOON);
        add(&mut stream, &one);
        assert_eq!(heard("the first restart", &system.asked).len(), 1);
        system.answers.send(Ok(Vec::new())).unwrap();
        let () = heard("the first stream stands", &system.stood);

        add(&mut stream, &two);
        let refusal = notify::Error::generic("unable to start FSEvent stream");
        system.answers.send(Err(refusal)).unwrap();
        assert_eq!(heard("the refused restart", &system.asked).len(), 2);
        assert_eq!(heard("the next try", &system.asked), [one, two]);
        assert!(!stream.stands());
        assert!(system.stood.try_recv().is_err());
        assert!(system.dropped.try_recv().is_err());

        system.answers.send(Ok(Vec::new())).unwrap();
        let () = heard("the next stream stands", &system.stood);
        assert_eq!(heard("the first stream is let go", &system.dropped), 1);
    }

    #[test]
    fn a_folder_missed_by_a_restart_is_watched_once_it_is_back() {
        let dir = tempfile::tempdir().unwrap();
        let [gone] = folders(dir.path());
        let (mut stream, system) = slow(SOON);
        add(&mut stream, &gone);
        assert_eq!(heard("the first restart", &system.asked).len(), 1);
        fs::remove_dir(&gone).unwrap();
        system.answers.send(Ok(vec![gone.clone()])).unwrap();
        let () = heard("the first stream stands", &system.stood);
        lune_waits::never("a folder still gone is not asked for", || {
            system.asked.try_recv().ok()
        });

        fs::create_dir(&gone).unwrap();
        assert_eq!(heard("the folder is back", &system.asked), [gone]);
        system.answers.send(Ok(Vec::new())).unwrap();
        let () = heard("the next stream stands", &system.stood);
    }

    #[test]
    fn a_wake_with_nothing_edited_restarts_nothing() {
        let (edited, heard) = mpsc::sync_channel(1);
        edited.send(()).unwrap();
        drop(edited);
        let restarts = Restarts {
            asked: Arc::default(),
            place: |_: &Paths| -> notify::Result<Started<()>> {
                unreachable!("no path was asked for")
            },
            stands: || unreachable!("no stream was started"),
            again: OUTLASTING,
        };
        restarts.follow(&heard);
    }

    #[test]
    fn a_path_that_is_not_there_is_refused_as_it_is_added_or_removed() {
        let dir = tempfile::tempdir().unwrap();
        let (mut stream, _system) = slow(OUTLASTING);
        let gone = dir.path().join("gone");
        let mut edits = stream.edits();
        let added = edits.add(&gone, RecursiveMode::NonRecursive).unwrap_err();
        assert!(matches!(added.kind, notify::ErrorKind::PathNotFound));
        assert_eq!(added.paths, *slice::from_ref(&gone));
        let removed = edits.remove(&gone).unwrap_err();
        assert!(matches!(removed.kind, notify::ErrorKind::WatchNotFound));
    }
}

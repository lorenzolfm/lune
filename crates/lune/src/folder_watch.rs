use std::fs;
use std::hash::{DefaultHasher, Hash as _, Hasher as _};
use std::os::unix::fs::MetadataExt as _;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::mpsc::{self, Receiver, RecvTimeoutError, SyncSender, TrySendError};
use std::thread;
use std::time::{Duration, Instant, SystemTime};

use luned::log;
use notify::{RecursiveMode, Watcher};

#[cfg(test)]
pub mod simulated;

pub const POLL: Duration = Duration::from_secs(2);

pub const WATCHED_POLL: Option<Duration> = if cfg!(target_os = "macos") {
    Some(luned::RECONCILE)
} else {
    None
};

const POLL_SHARE: u32 = 10;

const FILE_TIME_GRAIN: Duration = Duration::from_millis(100);

pub const ENTRIES_MAX: usize = 4096;

const _: () = assert!(!POLL.is_zero());
const _: () = assert!(POLL_SHARE > 1);
const _: () = assert!(!FILE_TIME_GRAIN.is_zero());
const _: () = assert!(FILE_TIME_GRAIN.as_millis() < POLL.as_millis());
const _: () = assert!(ENTRIES_MAX > 0);

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct Stamp(u64);

impl Stamp {
    fn of<'a>(
        dirs: impl IntoIterator<Item = &'a Path>,
        wanted: &dyn Fn(&Path) -> bool,
        now: SystemTime,
    ) -> Stamp {
        let settled = settled_by(now);
        let mut sum = 0_u64;
        for dir in dirs {
            let Ok(entries) = fs::read_dir(dir) else {
                sum = sum.wrapping_add(unread_hash(dir));
                continue;
            };
            for entry in entries.take(ENTRIES_MAX).flatten() {
                let path = entry.path();
                if wanted(&path) {
                    sum = sum.wrapping_add(entry_hash(&path, settled));
                }
            }
        }
        Stamp(sum)
    }
}

fn unread_hash(dir: &Path) -> u64 {
    let mut hasher = DefaultHasher::new();
    dir.hash(&mut hasher);
    hasher.finish()
}

fn settled_by(now: SystemTime) -> Duration {
    now.duration_since(SystemTime::UNIX_EPOCH)
        .unwrap_or_default()
        .saturating_sub(FILE_TIME_GRAIN)
}

fn changed_at(meta: &fs::Metadata) -> Duration {
    let secs = u64::try_from(meta.ctime()).unwrap_or(0);
    let nanos = u64::try_from(meta.ctime_nsec()).unwrap_or(0);
    Duration::from_secs(secs).saturating_add(Duration::from_nanos(nanos))
}

fn entry_hash(path: &Path, settled: Duration) -> u64 {
    let Ok(meta) = fs::symlink_metadata(path) else {
        return 0;
    };
    let mut hasher = DefaultHasher::new();
    path.hash(&mut hasher);
    meta.ino().hash(&mut hasher);
    if !meta.is_dir() {
        (meta.size(), meta.ctime(), meta.ctime_nsec()).hash(&mut hasher);
        let may_change_unseen = changed_at(&meta) > settled;
        may_change_unseen.hash(&mut hasher);
    }
    hasher.finish()
}

pub struct Poll {
    stamp: Stamp,
    rest: Duration,
}

impl Poll {
    pub fn begun<'a>(
        dirs: impl IntoIterator<Item = &'a Path>,
        wanted: &dyn Fn(&Path) -> bool,
    ) -> Poll {
        Self::begun_at(Instant::now(), dirs, wanted)
    }

    pub fn begun_at<'a>(
        began: Instant,
        dirs: impl IntoIterator<Item = &'a Path>,
        wanted: &dyn Fn(&Path) -> bool,
    ) -> Poll {
        let stamp = Stamp::of(dirs, wanted, SystemTime::now());
        Poll {
            stamp,
            rest: rest_after(began.elapsed()),
        }
    }

    pub fn rest(&self) -> Duration {
        assert!(self.rest >= POLL);
        self.rest
    }

    pub fn changed<'a>(
        &mut self,
        began: Instant,
        dirs: impl IntoIterator<Item = &'a Path>,
        wanted: &dyn Fn(&Path) -> bool,
    ) -> bool {
        let stamp = Stamp::of(dirs, wanted, SystemTime::now());
        self.rest = rest_after(began.elapsed());
        let changed = stamp != self.stamp;
        self.stamp = stamp;
        changed
    }
}

fn rest_after(took: Duration) -> Duration {
    POLL.max(took.saturating_mul(POLL_SHARE))
}

type Hears = Box<dyn FnMut(notify::Result<notify::Event>) + Send>;
type Watching = Box<dyn Watcher + Send>;

#[derive(Clone)]
pub struct System(Arc<dyn Fn(Hears) -> notify::Result<Watching> + Send + Sync>);

impl System {
    #[must_use]
    pub fn native() -> System {
        System(Arc::new(|hears| {
            Ok(Box::new(notify::recommended_watcher(hears)?))
        }))
    }

    pub fn watcher(
        &self,
        hears: impl FnMut(notify::Result<notify::Event>) + Send + 'static,
    ) -> notify::Result<Watching> {
        (self.0)(Box::new(hears))
    }

    fn placed(
        &self,
        dirs: &[PathBuf],
        hears: impl FnMut(notify::Result<notify::Event>) + Send + 'static,
    ) -> notify::Result<Watching> {
        let mut watcher = self.watcher(hears)?;
        let mut adding = watcher.paths_mut();
        for dir in dirs {
            adding.add(dir, RecursiveMode::NonRecursive)?;
        }
        adding.commit()?;
        Ok(watcher)
    }
}

enum Told {
    Placed(notify::Result<Watching>),
    LetGo,
}

const TOLD_MAX: usize = 2;

pub struct Watch {
    held: Option<SyncSender<Told>>,
    #[cfg(test)]
    ready: Receiver<()>,
}

impl Drop for Watch {
    fn drop(&mut self) {
        let Some(held) = &self.held else {
            return;
        };
        match held.try_send(Told::LetGo) {
            Ok(()) | Err(TrySendError::Disconnected(_)) => {}
            Err(TrySendError::Full(_)) => {
                unreachable!("a watch is told of one placement at a time and let go once")
            }
        }
    }
}

impl Watch {
    pub fn idle() -> Watch {
        Watch {
            held: None,
            #[cfg(test)]
            ready: mpsc::channel().1,
        }
    }

    #[cfg(test)]
    pub fn wait_until_ready(&self) {
        let () = lune_waits::heard("the watch stands and its first scan is done", &self.ready);
    }

    pub fn on(
        system: &System,
        dirs: &[&Path],
        wanted: impl Fn(&Path) -> bool + Send + 'static,
        heard: impl Fn(notify::Result<notify::Event>) + Clone + Send + 'static,
        changed: impl Fn() + Send + 'static,
    ) -> notify::Result<Watch> {
        Watch::resting(system, dirs, WATCHED_POLL, wanted, heard, changed)
    }

    fn resting(
        system: &System,
        dirs: &[&Path],
        watched_poll: Option<Duration>,
        wanted: impl Fn(&Path) -> bool + Send + 'static,
        heard: impl Fn(notify::Result<notify::Event>) + Clone + Send + 'static,
        changed: impl Fn() + Send + 'static,
    ) -> notify::Result<Watch> {
        assert_ne!(dirs.len(), 0, "a watch is on some folder");
        assert!(watched_poll.is_none_or(|rest| !rest.is_zero()));
        for dir in dirs {
            fs::read_dir(dir)
                .map_err(|error| notify::Error::io(error).add_path(dir.to_path_buf()))?;
        }
        let dirs: Vec<PathBuf> = dirs.iter().map(|&dir| dir.to_owned()).collect();
        let poll = Poll::begun(paths(&dirs), &wanted);
        let (held, told) = mpsc::sync_channel(TOLD_MAX);
        let (ask, asked) = mpsc::sync_channel::<()>(1);
        ask.try_send(())
            .expect("the first placement is asked for before any other");
        let placer = {
            let (system, dirs, tell) = (system.clone(), dirs.clone(), held.clone());
            move || {
                for () in asked {
                    let placed = system.placed(&dirs, heard.clone());
                    if tell.send(Told::Placed(placed)).is_err() {
                        return;
                    }
                }
            }
        };
        #[cfg(test)]
        let (standing, ready) = mpsc::channel();
        let folders = Folders {
            #[cfg(test)]
            standing,
            dirs,
            poll,
            watched_poll,
            wanted,
            changed,
        };
        thread::Builder::new()
            .name("folder-place".to_owned())
            .spawn(placer)
            .map_err(notify::Error::io)?;
        thread::Builder::new()
            .name("folder-poll".to_owned())
            .spawn(move || folders.follow(ask, &told))
            .map_err(notify::Error::io)?;
        Ok(Watch {
            held: Some(held),
            #[cfg(test)]
            ready,
        })
    }
}

enum Placement {
    Underway { ask: SyncSender<()>, again: bool },
    Refused { ask: SyncSender<()> },
    Stands { _watching: Watching },
}

struct Folders<W, C> {
    #[cfg(test)]
    standing: mpsc::Sender<()>,
    dirs: Vec<PathBuf>,
    poll: Poll,
    watched_poll: Option<Duration>,
    wanted: W,
    changed: C,
}

impl<W: Fn(&Path) -> bool, C: Fn()> Folders<W, C> {
    fn follow(mut self, ask: SyncSender<()>, told: &Receiver<Told>) {
        let mut placement = Placement::Underway { ask, again: false };
        loop {
            let heard = match self.rest(&placement) {
                Some(rest) => told.recv_timeout(rest),
                None => told.recv().map_err(RecvTimeoutError::from),
            };
            let began = Instant::now();
            #[cfg(test)]
            let stands = matches!(heard, Ok(Told::Placed(Ok(_))));
            placement = match (heard, placement) {
                (Ok(Told::LetGo) | Err(RecvTimeoutError::Disconnected), _) => return,
                (Err(RecvTimeoutError::Timeout), Placement::Refused { ask }) => {
                    ask.try_send(())
                        .expect("the placer awaits one retry after a refusal");
                    Placement::Underway { ask, again: true }
                }
                (Err(RecvTimeoutError::Timeout), placement) => placement,
                (Ok(Told::Placed(placed)), Placement::Underway { ask, again }) => {
                    match self.stood(placed, again) {
                        Some(watching) => Placement::Stands {
                            _watching: watching,
                        },
                        None => Placement::Refused { ask },
                    }
                }
                (Ok(Told::Placed(_)), Placement::Refused { .. } | Placement::Stands { .. }) => {
                    unreachable!("only a watch that is being placed is told where it stands")
                }
            };
            if self.poll.changed(began, paths(&self.dirs), &self.wanted) {
                (self.changed)();
            }
            #[cfg(test)]
            if stands {
                let _ = self.standing.send(());
            }
        }
    }

    fn rest(&self, placement: &Placement) -> Option<Duration> {
        match (placement, self.watched_poll) {
            (Placement::Underway { .. } | Placement::Refused { .. }, _) => Some(self.poll.rest()),
            (Placement::Stands { .. }, Some(rest)) => Some(rest.max(self.poll.rest())),
            (Placement::Stands { .. }, None) => None,
        }
    }

    fn stood(&self, placed: notify::Result<Watching>, again: bool) -> Option<Watching> {
        let named = || {
            let names: Vec<String> = paths(&self.dirs)
                .map(|dir| dir.display().to_string())
                .collect();
            names.join(", ")
        };
        match placed {
            Ok(watching) => {
                if again {
                    log::say(&format!("{}: watched again", named()));
                }
                Some(watching)
            }
            Err(refused) => {
                if !again {
                    let named = named();
                    log::say(&format!("{named}: polled, as no watch starts: {refused}"));
                }
                None
            }
        }
    }
}

fn paths(dirs: &[PathBuf]) -> impl Iterator<Item = &Path> {
    dirs.iter().map(PathBuf::as_path)
}

#[cfg(test)]
mod tests {
    use lune_waits::{Span, eventually, goes_quiet, heard, through};
    use notify::EventKind;
    use notify::event::ModifyKind;

    use super::simulated::{Answer, Simulated};
    use super::*;
    use crate::state::DirTarget;

    const POLLS: Span = Span::of(POLL.saturating_mul(2));

    const WRITTEN: EventKind = EventKind::Modify(ModifyKind::Any);

    fn all(_: &Path) -> bool {
        true
    }

    struct Listening {
        watch: Watch,
        polled: Receiver<()>,
        native: Receiver<notify::Event>,
        held: Arc<()>,
    }

    fn listening(simulated: &Simulated, dir: &Path, watched_poll: Option<Duration>) -> Listening {
        let (told, polled) = mpsc::channel();
        let (tell, native) = mpsc::channel();
        let held = Arc::new(());
        let of_heard = Arc::clone(&held);
        let heard = move |event: notify::Result<notify::Event>| {
            assert!(Arc::strong_count(&of_heard) > 1);
            let _ = tell.send(event.unwrap());
        };
        let of_changed = Arc::clone(&held);
        let changed = move || {
            assert!(Arc::strong_count(&of_changed) > 1);
            let _ = told.send(());
        };
        let system = simulated.system();
        let watch = Watch::resting(&system, &[dir], watched_poll, all, heard, changed).unwrap();
        Listening {
            watch,
            polled,
            native,
            held,
        }
    }

    impl Listening {
        fn lets_its_threads_go(self) {
            let Listening {
                watch,
                polled,
                native,
                held,
            } = self;
            drop(watch);
            eventually("a dropped watch lets its threads go", || {
                (Arc::strong_count(&held) == 1).then_some(())
            });
            drop((polled, native));
        }
    }

    #[test]
    fn a_refused_watch_polls_until_there_is_room_and_then_hears() {
        let scratch = tempfile::tempdir().unwrap();
        let dir = scratch.path();
        let simulated = Simulated::that(Answer::Refuses);
        let listening = listening(&simulated, dir, None);
        through(POLLS, "a quiet folder is told of", || {
            listening.polled.try_recv().ok()
        });

        let file = dir.join("file");
        fs::write(&file, "1").unwrap();
        let () = heard("a file made while no watch starts", &listening.polled);
        fs::write(&file, "2").unwrap();
        let () = heard("a file written while no watch starts", &listening.polled);
        fs::remove_file(&file).unwrap();
        let () = heard("a file removed while no watch starts", &listening.polled);
        assert!(!simulated.tells(WRITTEN, &file));

        simulated.answers(Answer::Stands);
        listening.watch.wait_until_ready();
        assert!(simulated.watches(dir));
        fs::write(&file, "3").unwrap();
        assert!(simulated.tells(WRITTEN, &file));
        let _ = heard("a write once there is room", &listening.native);
        goes_quiet("the poll stops as the watch starts", || {
            listening.polled.try_recv().ok()
        });
        fs::write(&file, "4").unwrap();
        through(POLLS, "a watched folder is polled", || {
            listening.polled.try_recv().ok()
        });
        listening.lets_its_threads_go();
        assert!(simulated.watched().is_empty());
    }

    #[test]
    fn a_change_the_watch_tells_nobody_of_is_polled() {
        let scratch = tempfile::tempdir().unwrap();
        let dir = scratch.path();
        let simulated = Simulated::that(Answer::Stands);
        let listening = listening(&simulated, dir, Some(POLL));
        listening.watch.wait_until_ready();
        fs::write(dir.join("file"), "").unwrap();
        let () = heard("a file the watch says nothing of", &listening.polled);
        listening.lets_its_threads_go();
    }

    #[test]
    fn a_folder_is_polled_while_the_system_takes_its_time_to_watch_it() {
        let scratch = tempfile::tempdir().unwrap();
        let dir = scratch.path();
        let simulated = Simulated::that(Answer::Stalls);
        let listening = listening(&simulated, dir, None);
        eventually("the watch is asked for", || {
            simulated.is_placing().then_some(())
        });
        fs::write(dir.join("first"), "").unwrap();
        let () = heard("a file made before the watch stood", &listening.polled);
        fs::write(dir.join("second"), "").unwrap();
        let () = heard("one more before it stood", &listening.polled);
        assert!(simulated.is_placing());
        assert!(!simulated.watches(dir));

        simulated.answers(Answer::Stands);
        listening.watch.wait_until_ready();
        assert!(simulated.tells(WRITTEN, &dir.join("second")));
        let _ = heard("a write once the watch stands", &listening.native);
        listening.lets_its_threads_go();
    }

    #[test]
    fn a_change_as_the_watch_is_placed_is_told_of_once_it_stands() {
        let scratch = tempfile::tempdir().unwrap();
        let dir = scratch.path();
        let poll = Poll::begun([dir], &all);
        fs::write(dir.join("file"), "").unwrap();
        let (told, polled) = mpsc::channel();
        let folders = Folders {
            standing: mpsc::channel().0,
            dirs: vec![dir.to_owned()],
            poll,
            watched_poll: None,
            wanted: all,
            changed: move || told.send(()).unwrap(),
        };
        let (ask, _asked) = mpsc::sync_channel(1);
        let (tell, told) = mpsc::sync_channel(TOLD_MAX);
        let system = Simulated::that(Answer::Stands).system();
        let placed = system.placed(&folders.dirs, drop);
        assert!(tell.send(Told::Placed(placed)).is_ok());
        assert!(tell.send(Told::LetGo).is_ok());
        folders.follow(ask, &told);
        assert_eq!(polled.try_iter().count(), 1);
    }

    #[test]
    fn a_dropped_watch_that_still_polls_lets_its_threads_go() {
        let scratch = tempfile::tempdir().unwrap();
        let simulated = Simulated::that(Answer::Refuses);
        listening(&simulated, scratch.path(), None).lets_its_threads_go();
    }

    #[test]
    fn a_watch_dropped_as_it_is_placed_is_let_go_once_the_system_answers() {
        let scratch = tempfile::tempdir().unwrap();
        let simulated = Simulated::that(Answer::Stalls);
        let Listening { watch, held, .. } = listening(&simulated, scratch.path(), None);
        eventually("the watch is asked for", || {
            simulated.is_placing().then_some(())
        });
        drop(watch);
        simulated.answers(Answer::Stands);
        eventually("the threads end", || {
            (Arc::strong_count(&held) == 1).then_some(())
        });
        assert!(simulated.watched().is_empty());
    }

    #[test]
    fn the_real_system_tells_of_a_change_in_a_linked_folder_lune_knows_by_its_path() {
        let scratch = tempfile::tempdir().unwrap();
        let (dir, link) = (scratch.path().join("folder"), scratch.path().join("link"));
        fs::create_dir(&dir).unwrap();
        std::os::unix::fs::symlink(&dir, &link).unwrap();
        let (tell, native) = mpsc::channel();
        let hears = move |event: notify::Result<notify::Event>| {
            let _ = tell.send(event.unwrap());
        };
        let standing = System::native()
            .placed(std::slice::from_ref(&link), hears)
            .unwrap();
        let known = DirTarget::new(link);
        let files: Vec<_> = (0..16).map(|i| dir.join(format!("{i}.rs"))).collect();
        for file in &files {
            fs::write(file, "").unwrap();
            lune_waits::apart(const { lune_waits::Gap::of(Duration::from_millis(250)) });
        }
        eventually("a file in a watched folder", || {
            let event = native.try_recv().ok()?;
            let written = |path: &PathBuf| {
                known.owns(path)
                    && files
                        .iter()
                        .any(|file| file.file_name() == path.file_name())
            };
            event.paths.iter().any(written).then_some(())
        });
        drop(standing);
    }

    #[test]
    fn a_folder_that_neither_watches_nor_reads_is_refused() {
        let scratch = tempfile::tempdir().unwrap();
        let missing = scratch.path().join("missing");
        let system = Simulated::that(Answer::Stands).system();
        let refused = Watch::on(&system, &[&missing], all, |_| {}, || {});
        assert!(refused.is_err());
    }

    #[test]
    fn a_file_stamped_in_the_grain_of_its_write_is_told_of_again_once_it_settles() {
        let scratch = tempfile::tempdir().unwrap();
        let dir = scratch.path();
        let file = dir.join("file");
        fs::write(&file, "1").unwrap();
        let written = SystemTime::UNIX_EPOCH + changed_at(&fs::metadata(&file).unwrap());
        let stamp_after = |after: Duration| Stamp::of([dir], &all, written + after);

        let settled = stamp_after(POLL);
        assert_ne!(stamp_after(Duration::ZERO), settled);
        let in_the_grain = FILE_TIME_GRAIN.saturating_sub(Duration::from_nanos(1));
        assert_ne!(stamp_after(in_the_grain), settled);
        assert_eq!(stamp_after(FILE_TIME_GRAIN), settled);
        assert_eq!(stamp_after(POLL.saturating_mul(2)), settled);
    }

    #[test]
    fn a_poll_passes_over_what_is_not_wanted_and_rests_longer_where_it_is_slow() {
        let scratch = tempfile::tempdir().unwrap();
        let dir = scratch.path();
        let wanted = |path: &Path| path.ends_with("wanted");
        let mut poll = Poll::begun([dir], &wanted);
        fs::write(dir.join("other"), "").unwrap();
        assert!(!poll.changed(Instant::now(), [dir], &wanted));
        fs::write(dir.join("wanted"), "").unwrap();
        assert!(poll.changed(Instant::now(), [dir], &wanted));
        eventually("a file left alone is told of no more", || {
            (!poll.changed(Instant::now(), [dir], &wanted)).then_some(())
        });
        fs::remove_dir_all(dir).unwrap();
        assert!(poll.changed(Instant::now(), [dir], &wanted));

        assert_eq!(rest_after(Duration::ZERO), POLL);
        assert_eq!(rest_after(Duration::from_secs(1)), Duration::from_secs(10));
    }
}

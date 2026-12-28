use std::convert::Infallible;
use std::fs;
use std::hash::{DefaultHasher, Hash as _, Hasher as _};
use std::os::unix::fs::MetadataExt as _;
use std::path::{Path, PathBuf};
use std::sync::mpsc::{self, RecvTimeoutError, SyncSender};
use std::thread;
use std::time::{Duration, Instant, SystemTime};

use luned::log;
use notify::{RecommendedWatcher, RecursiveMode, Watcher as _};

const POLL: Duration = Duration::from_secs(2);

const WATCHED_POLL: Option<Duration> = if cfg!(target_os = "macos") {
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
        let began = Instant::now();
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

pub struct Watch {
    _held: Option<SyncSender<Infallible>>,
}

impl Watch {
    pub fn idle() -> Watch {
        Watch { _held: None }
    }

    pub fn on(
        dirs: &[&Path],
        wanted: impl Fn(&Path) -> bool + Send + 'static,
        heard: impl Fn(notify::Result<notify::Event>) + Clone + Send + 'static,
        changed: impl Fn() + Send + 'static,
    ) -> notify::Result<Watch> {
        let arm = move |dirs: &[PathBuf]| native(dirs, heard.clone());
        Watch::armed_by(arm, dirs, WATCHED_POLL, wanted, changed)
    }

    fn armed_by(
        mut arm: impl FnMut(&[PathBuf]) -> notify::Result<RecommendedWatcher> + Send + 'static,
        dirs: &[&Path],
        watched_poll: Option<Duration>,
        wanted: impl Fn(&Path) -> bool + Send + 'static,
        changed: impl Fn() + Send + 'static,
    ) -> notify::Result<Watch> {
        assert_ne!(dirs.len(), 0, "a watch is on some folder");
        assert!(watched_poll.is_none_or(|rest| !rest.is_zero()));
        for dir in dirs {
            fs::read_dir(dir)
                .map_err(|error| notify::Error::io(error).add_path(dir.to_path_buf()))?;
        }
        let dirs: Vec<PathBuf> = dirs.iter().map(|&dir| dir.to_owned()).collect();
        let named = dirs
            .iter()
            .map(|dir| dir.display().to_string())
            .collect::<Vec<_>>()
            .join(", ");
        let mut poll = Poll::begun(paths(&dirs), &wanted);
        let (held, dropped) = mpsc::sync_channel::<Infallible>(0);
        thread::Builder::new()
            .name("folder-poll".to_owned())
            .spawn(move || {
                let mut watcher = match arm(&dirs) {
                    Ok(armed) => Some(armed),
                    Err(refused) => {
                        log::say(&format!("{named}: polled, as no watch starts: {refused}"));
                        None
                    }
                };
                if poll.changed(Instant::now(), paths(&dirs), &wanted) {
                    changed();
                }
                loop {
                    let rest = match (&watcher, watched_poll) {
                        (None, _) => poll.rest(),
                        (Some(_), Some(rest)) => rest.max(poll.rest()),
                        (Some(_), None) => {
                            let Err(mpsc::RecvError) = dropped.recv();
                            return;
                        }
                    };
                    match dropped.recv_timeout(rest) {
                        Err(RecvTimeoutError::Timeout) => {}
                        Err(RecvTimeoutError::Disconnected) => return,
                    }
                    let began = Instant::now();
                    if watcher.is_none()
                        && let Ok(armed) = arm(&dirs)
                    {
                        log::say(&format!("{named}: watched again"));
                        watcher = Some(armed);
                    }
                    if poll.changed(began, paths(&dirs), &wanted) {
                        changed();
                    }
                }
            })
            .map_err(notify::Error::io)?;
        Ok(Watch { _held: Some(held) })
    }
}

fn paths(dirs: &[PathBuf]) -> impl Iterator<Item = &Path> {
    dirs.iter().map(PathBuf::as_path)
}

fn native(
    dirs: &[PathBuf],
    heard: impl Fn(notify::Result<notify::Event>) + Send + 'static,
) -> notify::Result<RecommendedWatcher> {
    let mut watcher = notify::recommended_watcher(heard)?;
    let mut adding = watcher.paths_mut();
    for dir in dirs {
        adding.add(dir, RecursiveMode::NonRecursive)?;
    }
    adding.commit()?;
    Ok(watcher)
}

#[cfg(test)]
mod tests {
    use std::sync::Arc;
    use std::sync::atomic::{AtomicBool, Ordering};

    use lune_waits::{Span, eventually, goes_quiet, heard, through};

    use super::*;

    const POLLS: Span = Span::of(POLL.saturating_mul(2));

    fn all(_: &Path) -> bool {
        true
    }

    #[test]
    fn a_refused_watch_polls_until_there_is_room_and_then_hears() {
        let scratch = tempfile::tempdir().unwrap();
        let dir = scratch.path();
        let full = Arc::new(AtomicBool::new(true));
        let (told, polled) = mpsc::channel();
        let (tell, native_heard) = mpsc::channel();
        let arm = {
            let full = Arc::clone(&full);
            move |dirs: &[PathBuf]| {
                if full.load(Ordering::SeqCst) {
                    return Err(notify::Error::generic("unable to start FSEvent stream"));
                }
                let tell = tell.clone();
                native(dirs, move |event| drop(tell.send(event)))
            }
        };
        let changed = move || {
            let _ = told.send(());
        };
        let watch = Watch::armed_by(arm, &[dir], None, all, changed).unwrap();
        through(POLLS, "a quiet folder is told of", || {
            polled.try_recv().ok()
        });

        let file = dir.join("file");
        fs::write(&file, "1").unwrap();
        let () = heard("a file made while no watch starts", &polled);
        fs::write(&file, "2").unwrap();
        let () = heard("a file written while no watch starts", &polled);
        fs::remove_file(&file).unwrap();
        let () = heard("a file removed while no watch starts", &polled);
        assert!(native_heard.try_recv().is_err());

        full.store(false, Ordering::SeqCst);
        let _ = eventually("the watch starts once there is room", || {
            fs::write(&file, "3").unwrap();
            native_heard.try_recv().ok()
        });
        goes_quiet("the poll stops as the watch starts", || {
            polled.try_recv().ok()
        });
        fs::write(&file, "4").unwrap();
        through(POLLS, "a watched folder is polled", || {
            polled.try_recv().ok()
        });

        drop(watch);
        eventually("a dropped watch lets its thread go", || {
            (Arc::strong_count(&full) == 1).then_some(())
        });
    }

    #[test]
    fn a_change_the_watch_tells_nobody_of_is_polled() {
        let (scratch, elsewhere) = (tempfile::tempdir().unwrap(), tempfile::tempdir().unwrap());
        let (dir, held) = (scratch.path(), Arc::new(()));
        let arm = {
            let (elsewhere, held) = ([elsewhere.path().to_owned()], Arc::clone(&held));
            move |_: &[PathBuf]| {
                assert!(Arc::strong_count(&held) > 1);
                native(&elsewhere, drop)
            }
        };
        let (told, polled) = mpsc::channel();
        let changed = move || {
            let _ = told.send(());
        };
        let watch = Watch::armed_by(arm, &[dir], Some(POLL), all, changed).unwrap();
        fs::write(dir.join("file"), "").unwrap();
        let () = heard("a file the watch says nothing of", &polled);
        drop(watch);
        eventually("a dropped watch lets its thread go", || {
            (Arc::strong_count(&held) == 1).then_some(())
        });
    }

    #[test]
    fn a_watch_that_takes_its_time_holds_up_nobody_and_misses_no_change() {
        let scratch = tempfile::tempdir().unwrap();
        let dir = scratch.path();
        let (place, placed) = mpsc::channel::<()>();
        let arm = move |dirs: &[PathBuf]| {
            let () = heard("the system places the watch", &placed);
            native(dirs, drop)
        };
        let (told, polled) = mpsc::channel();
        let changed = move || {
            let _ = told.send(());
        };
        let _watch = Watch::armed_by(arm, &[dir], None, all, changed).unwrap();
        fs::write(dir.join("file"), "").unwrap();
        assert!(polled.try_recv().is_err());
        place.send(()).unwrap();
        let () = heard("a file made before the watch stood", &polled);
    }

    #[test]
    fn a_dropped_watch_that_still_polls_lets_its_thread_go() {
        let scratch = tempfile::tempdir().unwrap();
        let held = Arc::new(());
        let arm = {
            let held = Arc::clone(&held);
            move |_: &[PathBuf]| {
                assert!(Arc::strong_count(&held) > 1);
                Err(notify::Error::generic("unable to start FSEvent stream"))
            }
        };
        let watch = Watch::armed_by(arm, &[scratch.path()], None, all, || {}).unwrap();
        assert_eq!(Arc::strong_count(&held), 2);
        drop(watch);
        eventually("the thread that polls ends", || {
            (Arc::strong_count(&held) == 1).then_some(())
        });
    }

    #[test]
    fn a_folder_that_neither_watches_nor_reads_is_refused() {
        let scratch = tempfile::tempdir().unwrap();
        let missing = scratch.path().join("missing");
        let refused = Watch::on(&[&missing], all, |_| {}, || {});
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

use std::collections::hash_map::Entry;
use std::collections::{BTreeSet, HashMap, HashSet};
use std::ffi::{OsStr, OsString};
use std::fmt;
use std::fs;
use std::io::{self, ErrorKind};
use std::mem;
use std::os::unix::fs::MetadataExt as _;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::{self, Receiver, RecvTimeoutError, SyncSender, TrySendError};
use std::thread::{self, JoinHandle};
use std::time::{Duration, Instant};

use notify::event::{AccessKind, AccessMode};
use notify::{Event, EventKind};
#[cfg(test)]
use notify::{RecursiveMode, Watcher as _};
use tokio::sync::watch as tokio_watch;

use crate::statuses::SOURCE_AGENTS_MAX;
use crate::{log, process};

mod folders;

pub use folders::{Missed, Placed, Placing, Started, shared, start};

pub const SETTLE: Duration = Duration::from_millis(25);

pub(crate) const SETTLE_MAX: Duration = Duration::from_millis(250);

pub const RECONCILE: Duration = if cfg!(target_os = "macos") {
    Duration::from_secs(10)
} else {
    Duration::from_mins(1)
};

const _: () = assert!(SETTLE.as_millis() < SETTLE_MAX.as_millis());
const _: () = assert!(!RECONCILE.is_zero());
const _: () = assert!(
    !cfg!(target_os = "macos") || 2 * RECONCILE.as_millis() < crate::ALONE.as_millis(),
    "a change macOS told nobody of is read before a luned left alone ends"
);

#[derive(Clone, Copy)]
pub struct Rests {
    unwatched: Duration,
    watched: Duration,
}

impl Rests {
    #[must_use]
    pub const fn sweeping(unwatched: Duration) -> Rests {
        let watched = if unwatched.as_nanos() > RECONCILE.as_nanos() {
            unwatched
        } else {
            RECONCILE
        };
        Rests::of(unwatched, watched)
    }

    const fn of(unwatched: Duration, watched: Duration) -> Rests {
        assert!(!unwatched.is_zero());
        assert!(unwatched.as_nanos() <= watched.as_nanos());
        Rests { unwatched, watched }
    }
}

#[derive(Default)]
pub struct Repairs {
    last: Option<Instant>,
}

impl Repairs {
    pub fn defer(&mut self, now: Instant) -> bool {
        if self
            .last
            .is_some_and(|last| now.saturating_duration_since(last) < crate::SWEEP)
        {
            return true;
        }
        self.last = Some(now);
        false
    }
}

pub enum Target {
    Directory(PathBuf),
    Files {
        dir: PathBuf,
        names: &'static [&'static str],
    },
}

pub fn watch_ending<T: 'static>(
    name: &str,
    primary: Target,
    extra: Option<Target>,
    rests: Rests,
    mut read: impl FnMut() -> (T, bool) + Send + 'static,
    pids: fn(&T) -> Vec<u32>,
    mut tell: impl FnMut(T) -> bool + Send + 'static,
) -> io::Result<()> {
    let (changed, heard) = mpsc::sync_channel(1);
    let mut ends = Ends::new(changed.clone());
    let mut primary = TargetWatch::new(primary);
    let mut extra = extra.map(TargetWatch::new);
    let mut scan = move || {
        let watched = primary.sync(&changed);
        let extra_watched = extra.as_mut().is_none_or(|extra| extra.sync(&changed));
        let (found, retry) = read();
        ends.hear(&pids(&found));
        if !tell(found) {
            return None;
        }
        if watched && extra_watched && ends.all_watched() && !retry {
            Some(rests.watched)
        } else {
            Some(rests.unwatched)
        }
    };
    let Some(mut wait) = scan() else {
        return Ok(());
    };
    thread::Builder::new()
        .name(name.to_owned())
        .spawn(move || {
            loop {
                assert!(wait >= rests.unwatched);
                match heard.recv_timeout(wait) {
                    Ok(()) => settle(&heard),
                    Err(RecvTimeoutError::Timeout) => {}
                    Err(RecvTimeoutError::Disconnected) => return,
                }
                let Some(next) = scan() else {
                    return;
                };
                wait = next;
            }
        })?;
    Ok(())
}

pub struct TargetWatch {
    target: Target,
    attached: Option<Attachment>,
    refused: Option<String>,
    troubles: Troubles,
}

struct Attachment {
    anchor: Anchor,
    placing: Placing,
    invalid: Arc<AtomicBool>,
}

#[derive(PartialEq, Eq)]
struct Anchor {
    dir: PathBuf,
    child: Option<OsString>,
    device: u64,
    inode: u64,
}

impl Target {
    fn anchor(&self) -> io::Result<Option<Anchor>> {
        let target = match self {
            Self::Directory(dir) | Self::Files { dir, .. } => dir,
        };
        let mut child = None;
        for dir in target.ancestors() {
            match fs::metadata(dir) {
                Ok(meta) if meta.is_dir() => {
                    return Ok(Some(Anchor {
                        dir: dir.to_owned(),
                        child,
                        device: meta.dev(),
                        inode: meta.ino(),
                    }));
                }
                Err(error) if error.kind() != ErrorKind::NotFound => return Err(error),
                Ok(_) | Err(_) => {}
            }
            if matches!(self, Self::Directory(_)) || dir.is_symlink() {
                return Ok(None);
            }
            let Some(name) = dir.file_name() else {
                return Ok(None);
            };
            child = Some(name.to_owned());
        }
        Ok(None)
    }

    fn covered(&self, anchor: &Anchor) -> bool {
        if anchor.dir.is_symlink() {
            return false;
        }
        match self {
            Self::Files { dir, names } if anchor.child.is_none() => {
                names.iter().all(|name| !dir.join(name).is_symlink())
            }
            _ => true,
        }
    }
}

impl TargetWatch {
    pub fn new(target: Target) -> Self {
        if let Target::Files { names, .. } = &target {
            assert_ne!(names.len(), 0);
            assert!(names.iter().all(|name| is_entry_name(name)));
        }
        Self {
            target,
            attached: None,
            refused: None,
            troubles: Troubles::default(),
        }
    }

    pub fn sync(&mut self, changed: &SyncSender<()>) -> bool {
        let covered = self.attach(changed);
        if let Some(why) = &self.refused {
            self.troubles.say(why.clone());
        }
        self.troubles.done();
        covered
    }

    fn attach(&mut self, changed: &SyncSender<()>) -> bool {
        let anchor = match self.target.anchor() {
            Ok(Some(anchor)) => anchor,
            Ok(None) => {
                self.attached = None;
                self.refused = None;
                return false;
            }
            Err(error) => {
                self.attached = None;
                self.refused = Some(format!("finding a directory to watch: {error}"));
                return false;
            }
        };
        if let Some(attached) = &self.attached
            && attached.anchor == anchor
            && !attached.invalid.load(Ordering::Acquire)
        {
            match attached.placing.placed() {
                Placed::NotYet => return false,
                Placed::Stands(_) => {
                    self.refused = None;
                    return self.target.covered(&anchor);
                }
                Placed::Refused(error) if missing(error) => {}
                Placed::Refused(error) => self.refused = Some(swept_alone(&anchor.dir, error)),
            }
        }
        self.attached = match self.place(&anchor, changed) {
            Ok((placing, invalid)) => Some(Attachment {
                anchor,
                placing,
                invalid,
            }),
            Err(error) => {
                self.refused = Some(swept_alone(&anchor.dir, &error));
                None
            }
        };
        false
    }

    fn place(
        &self,
        anchor: &Anchor,
        changed: &SyncSender<()>,
    ) -> io::Result<(Placing, Arc<AtomicBool>)> {
        let names = match self.target {
            Target::Files { names, .. } => Some(names),
            Target::Directory(_) => None,
        };
        let child = anchor.child.clone();
        let wanted = move |path: &Path| match &child {
            Some(name) => path.file_name() == Some(name.as_os_str()),
            None => names.is_none_or(|names| {
                path.file_name()
                    .and_then(OsStr::to_str)
                    .is_some_and(|name| names.contains(&name))
            }),
        };
        let invalid = Arc::new(AtomicBool::new(false));
        let root = anchor.dir.clone();
        let hears = heard_by(root.clone(), wanted, changed.clone(), Arc::clone(&invalid));
        let changed = changed.clone();
        let placing = shared()?.watch(BTreeSet::from([root]), hears, move |placed| {
            if let Placed::Stands(_) = placed {
                wake(&changed);
            }
        })?;
        Ok((placing, invalid))
    }
}

pub(crate) fn swept_alone(dir: &Path, error: &dyn fmt::Display) -> String {
    format!("{} is read on the sweep alone: {error}", dir.display())
}

fn heard_by(
    root: PathBuf,
    wanted: impl Fn(&Path) -> bool + Send + Sync + 'static,
    changed: SyncSender<()>,
    invalid: Arc<AtomicBool>,
) -> impl Fn(&notify::Result<Event>) + Send + Sync + 'static {
    move |event| {
        match event {
            Ok(event) if event.need_rescan() => invalid.store(true, Ordering::Release),
            Ok(event) if event.kind.is_access() => return,
            Ok(event) if event.paths.contains(&root) => invalid.store(true, Ordering::Release),
            Ok(event) if event.paths.is_empty() || event.paths.iter().any(|path| wanted(path)) => {}
            Ok(_) => return,
            Err(error) => {
                invalid.store(true, Ordering::Release);
                log::say(&format!("watching {}: {error}", root.display()));
            }
        }
        wake(&changed);
    }
}

fn wake(changed: &SyncSender<()>) {
    match changed.try_send(()) {
        Ok(()) | Err(TrySendError::Full(()) | TrySendError::Disconnected(())) => {}
    }
}

struct Watching {
    thread: JoinHandle<()>,
    ended: Arc<AtomicBool>,
}

struct Ends {
    changed: SyncSender<()>,
    hearing: HashMap<u32, Watching>,
    unheard: bool,
    troubles: Troubles,
}

impl Ends {
    fn new(changed: SyncSender<()>) -> Self {
        Ends {
            changed,
            hearing: HashMap::new(),
            unheard: false,
            troubles: Troubles::default(),
        }
    }

    fn all_watched(&self) -> bool {
        !self.unheard
            && self
                .hearing
                .values()
                .all(|watching| !watching.ended.load(Ordering::Acquire))
    }

    fn hear(&mut self, pids: &[u32]) {
        assert!(pids.len() <= SOURCE_AGENTS_MAX);
        self.hearing
            .retain(|pid, watching| !watching.thread.is_finished() || pids.contains(pid));
        self.unheard = false;
        for &pid in pids {
            if self.hearing.len() == SOURCE_AGENTS_MAX && !self.hearing.contains_key(&pid) {
                self.unheard = true;
                continue;
            }
            let Entry::Vacant(place) = self.hearing.entry(pid) else {
                continue;
            };
            let changed = self.changed.clone();
            let ended = Arc::new(AtomicBool::new(false));
            let signal = Arc::clone(&ended);
            let hearing = move || {
                if let Err(error) = process::ends(pid) {
                    log::say(&unheard(pid, &error));
                }
                signal.store(true, Ordering::Release);
                wake(&changed);
            };
            match thread::Builder::new()
                .name("ends".to_owned())
                .spawn(hearing)
            {
                Ok(thread) => {
                    place.insert(Watching { thread, ended });
                }
                Err(error) => {
                    self.unheard = true;
                    self.troubles.say(unheard(pid, &error));
                }
            }
        }
        assert!(self.hearing.len() <= SOURCE_AGENTS_MAX);
        self.troubles.done();
    }
}

fn unheard(pid: u32, error: &io::Error) -> String {
    format!("the end of process {pid} is left to the sweep: {error}")
}

pub fn missing(error: &notify::Error) -> bool {
    match &error.kind {
        notify::ErrorKind::PathNotFound => true,
        notify::ErrorKind::Io(error) => error.kind() == ErrorKind::NotFound,
        _ => false,
    }
}

pub fn settle(heard: &Receiver<()>) {
    let deadline = Instant::now() + SETTLE_MAX;
    while Instant::now() < deadline {
        match heard.recv_timeout(SETTLE) {
            Ok(()) => {}
            Err(RecvTimeoutError::Timeout | RecvTimeoutError::Disconnected) => return,
        }
    }
}

pub fn listed(dir: &Path) -> io::Result<Vec<PathBuf>> {
    let entries = match fs::read_dir(dir) {
        Ok(entries) => entries,
        Err(error) if error.kind() == ErrorKind::NotFound => return Ok(Vec::new()),
        Err(error) => return Err(error),
    };
    entries.map(|entry| Ok(entry?.path())).collect()
}

#[derive(Debug, Default)]
pub struct Troubles {
    said: HashSet<String>,
    now: HashSet<String>,
}

impl Troubles {
    pub fn say(&mut self, what: String) {
        if !self.said.contains(&what) && !self.now.contains(&what) {
            log::say(&what);
        }
        self.now.insert(what);
    }

    pub fn done(&mut self) {
        self.said = mem::take(&mut self.now);
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct FolderNames {
    socket: &'static str,
    lock: &'static str,
}

impl FolderNames {
    #[must_use]
    pub const fn try_new(socket: &'static str, lock: &'static str) -> Option<Self> {
        if !is_entry_name(socket)
            || !is_entry_name(lock)
            || same_bytes(socket.as_bytes(), lock.as_bytes())
        {
            return None;
        }
        Some(Self { socket, lock })
    }

    #[must_use]
    pub const fn socket(self) -> &'static str {
        self.socket
    }

    #[must_use]
    pub const fn lock(self) -> &'static str {
        self.lock
    }
}

const fn is_entry_name(name: &str) -> bool {
    let bytes = name.as_bytes();
    if bytes.is_empty() || same_bytes(bytes, b".") || same_bytes(bytes, b"..") {
        return false;
    }
    let mut at = 0;
    while at < bytes.len() {
        if bytes[at] == b'/' || bytes[at] == 0 {
            return false;
        }
        at += 1;
    }
    true
}

const fn same_bytes(left: &[u8], right: &[u8]) -> bool {
    if left.len() != right.len() {
        return false;
    }
    let mut at = 0;
    while at < left.len() {
        if left[at] != right[at] {
            return false;
        }
        at += 1;
    }
    true
}

pub struct FolderWatch {
    placing: Option<Placing>,
    _sender: tokio_watch::Sender<u64>,
    events: tokio_watch::Receiver<u64>,
}

pub struct FolderMark<'a>(&'a mut tokio_watch::Receiver<u64>);

impl FolderWatch {
    #[must_use]
    pub fn on(folder: &Path, names: FolderNames) -> FolderWatch {
        let (changed, events) = tokio_watch::channel(0_u64);
        let generations = changed.clone();
        let hears = move |event: &notify::Result<Event>| {
            if folder_event(event, names) {
                generations.send_modify(|generation| {
                    *generation = generation.wrapping_add(1);
                });
            }
        };
        let at = folder.to_owned();
        let placing = shared()
            .and_then(|shared| {
                shared.watch(BTreeSet::from([folder.to_owned()]), hears, move |placed| {
                    if let Placed::Refused(error) = placed {
                        log::say(&polled_alone(&at, error));
                    }
                })
            })
            .inspect_err(|error| log::say(&polled_alone(folder, error)))
            .ok();
        FolderWatch {
            placing,
            _sender: changed,
            events,
        }
    }

    #[must_use]
    pub fn mark(&mut self) -> Option<FolderMark<'_>> {
        self.events.mark_unchanged();
        let placing = self.placing.as_ref()?;
        matches!(placing.placed(), Placed::Stands(_)).then_some(FolderMark(&mut self.events))
    }
}

fn polled_alone(folder: &Path, error: &dyn fmt::Display) -> String {
    format!("{} is polled on fallback alone: {error}", folder.display())
}

impl FolderMark<'_> {
    pub async fn changed(self) {
        let Ok(()) = self.0.changed().await else {
            unreachable!("FolderWatch holds its own sender");
        };
    }
}

fn folder_event(event: &notify::Result<Event>, names: FolderNames) -> bool {
    let Ok(event) = event else {
        return true;
    };
    if event.need_rescan() || event.paths.is_empty() {
        return true;
    }
    let matches_name = |target: &str| {
        event
            .paths
            .iter()
            .any(|path| path.file_name().and_then(OsStr::to_str) == Some(target))
    };
    if matches!(
        event.kind,
        EventKind::Access(AccessKind::Close(AccessMode::Write))
    ) {
        return matches_name(names.lock);
    }
    if event.kind.is_access() {
        return false;
    }
    matches_name(names.socket)
}

#[cfg(test)]
pub(crate) fn told_folder(within: &Path) -> PathBuf {
    let folder = within.join("told");
    let (told, heard) = mpsc::channel::<notify::Result<Event>>();
    let mut watcher = notify::recommended_watcher(move |event| {
        let _ = told.send(event);
    })
    .unwrap();
    watcher.watch(within, RecursiveMode::NonRecursive).unwrap();
    fs::create_dir(&folder).unwrap();
    lune_waits::eventually_told(
        "the folder's own making is told before a watch on it starts",
        || make_again(&folder),
        || {
            heard.try_iter().find_map(|event| {
                let paths = event.unwrap().paths;
                let made = paths.iter().any(|path| path.ends_with("told"));
                made.then_some(())
            })
        },
    );
    folder
}

#[cfg(test)]
pub(crate) fn told_so_far(within: &Path) {
    let marker = told_folder(within);
    fs::remove_dir(marker).unwrap();
}

#[cfg(test)]
pub(crate) fn make_again(folder: &Path) {
    fs::remove_dir(folder).unwrap();
    fs::create_dir(folder).unwrap();
}

#[cfg(test)]
mod tests {
    use std::future::Future as _;
    use std::process::{Command, Stdio};
    use std::task::{Context, Waker};

    use lune_waits::{OUTLASTING, eventually, eventually_told, goes_quiet, never};

    use super::*;

    const WATCHED_ALONE: Rests = Rests::of(Duration::from_millis(50), OUTLASTING);

    #[test]
    fn repeated_hook_repairs_wait_for_a_sweep_without_postponing_it() {
        let now = Instant::now();
        let mut repairs = Repairs::default();
        assert!(!repairs.defer(now));
        assert!(repairs.defer(now));
        let before = crate::SWEEP.checked_sub(Duration::from_nanos(1)).unwrap();
        assert!(repairs.defer(now + before));
        assert!(!repairs.defer(now + crate::SWEEP));
    }

    fn stands(watch: &mut TargetWatch, changed: &SyncSender<()>) {
        eventually("the watch stands", || watch.sync(changed).then_some(()));
    }

    #[test]
    fn a_linked_settings_file_needs_sweeps_until_replaced() {
        let dir = tempfile::tempdir().unwrap();
        let file = dir.path().join("settings.json");
        std::os::unix::fs::symlink("../elsewhere", &file).unwrap();
        let (changed, _heard) = mpsc::sync_channel(1);
        let mut watch = TargetWatch::new(Target::Files {
            dir: dir.path().to_owned(),
            names: &["settings.json"],
        });
        eventually(
            "the watch is placed, though a link is covered by none",
            || {
                assert!(!watch.sync(&changed));
                let attached = watch.attached.as_ref()?;
                matches!(attached.placing.placed(), Placed::Stands(_)).then_some(())
            },
        );
        assert!(!watch.sync(&changed));
        fs::remove_file(&file).unwrap();
        fs::write(&file, "{}").unwrap();
        stands(&mut watch, &changed);
    }

    #[test]
    fn a_process_wakes_the_reader_as_it_ends_and_no_more() {
        let (changed, heard) = mpsc::sync_channel(1);
        let mut ends = Ends::new(changed);
        let mut child = Command::new("sleep").arg("60").spawn().unwrap();
        let pid = child.id();
        ends.hear(&[pid]);
        ends.hear(&[pid]);
        never("an end is heard while it runs", || heard.try_recv().ok());

        child.kill().unwrap();
        child.wait().unwrap();
        let () = lune_waits::heard("it ended", &heard);
        eventually("its hearing ends", || {
            ends.hearing[&pid].thread.is_finished().then_some(())
        });
        ends.hear(&[pid]);
        assert!(!ends.all_watched());
        never("one end is heard twice", || heard.try_recv().ok());

        ends.hear(&[]);
        ends.hear(&[pid]);
        let () = lune_waits::heard("no process by that pid has ended", &heard);
    }

    #[test]
    fn a_change_as_the_first_read_is_told_is_read_before_the_sweep() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().to_owned();
        let read = move || fs::read_dir(&path).unwrap().count();
        let made = dir.path().join("made");
        let (found, heard) = mpsc::sync_channel(4);
        let tell = move |count| {
            if count == 0 {
                fs::write(&made, "").unwrap();
            }
            found.send(count).is_ok()
        };
        watch_ending(
            "test",
            Target::Directory(dir.path().to_owned()),
            None,
            Rests::of(OUTLASTING, OUTLASTING),
            move || (read(), false),
            |_| Vec::new(),
            tell,
        )
        .unwrap();
        assert_eq!(lune_waits::heard("the first read", &heard), 0);
        assert_eq!(lune_waits::heard("the read as the watch stands", &heard), 1);
    }

    #[test]
    fn a_change_the_watch_tells_nobody_of_is_read_after_a_rest() {
        let dir = tempfile::tempdir().unwrap();
        let folder = told_folder(dir.path());
        let elsewhere = dir.path().join("elsewhere");
        let read = {
            let elsewhere = elsewhere.clone();
            move || (elsewhere.exists(), false)
        };
        let (found, heard) = mpsc::sync_channel(4);
        let tell = move |exists| found.send(exists).is_ok();
        let rests = Rests::of(Duration::from_millis(50), Duration::from_millis(200));
        let watched = Target::Directory(folder);
        watch_ending("test-untold", watched, None, rests, read, |_| vec![], tell).unwrap();
        assert!(!lune_waits::heard("the first read", &heard));

        fs::write(&elsewhere, "").unwrap();
        let () = lune_waits::Patience::begun().heard_first(
            "a change outside the watched folder is read",
            &heard,
            |exists| exists.then_some(()),
        );
    }

    #[test]
    fn a_folder_watch_hears_its_socket_and_lock_release_alone() {
        use notify::event::{AccessKind, AccessMode, CreateKind, DataChange, ModifyKind};

        let names = FolderNames::try_new("luned.sock", "luned.lock").unwrap();
        let read = |kind, name: &str| {
            let event = Ok(Event::new(kind).add_path(PathBuf::from("/run/lune").join(name)));
            folder_event(&event, names)
        };
        assert!(read(EventKind::Create(CreateKind::File), "luned.sock"));
        assert!(!read(
            EventKind::Modify(ModifyKind::Data(DataChange::Any)),
            "luned.log"
        ));
        assert!(read(
            EventKind::Access(AccessKind::Close(AccessMode::Write)),
            "luned.lock"
        ));
        assert!(!read(
            EventKind::Access(AccessKind::Close(AccessMode::Read)),
            "luned.lock"
        ));
        assert!(!read(
            EventKind::Access(AccessKind::Close(AccessMode::Write)),
            "luned.log"
        ));
        assert!(!read(EventKind::Create(CreateKind::File), "other"));
    }

    #[test]
    fn folder_names_reject_empty_duplicate_dot_slash_and_nul() {
        assert_eq!(FolderNames::try_new("", "luned.lock"), None);
        assert_eq!(FolderNames::try_new("luned.sock", ""), None);
        assert_eq!(FolderNames::try_new("same", "same"), None);
        assert_eq!(FolderNames::try_new("a/b", "luned.lock"), None);
        assert_eq!(FolderNames::try_new(".", "luned.lock"), None);
        assert_eq!(FolderNames::try_new("luned.sock", ".."), None);
        assert_eq!(FolderNames::try_new("a\0b", "luned.lock"), None);
        assert!(FolderNames::try_new("luned.sock", "luned.lock").is_some());
    }

    #[test]
    fn a_folder_watch_wakes_on_a_marked_socket_creation() {
        let scratch = tempfile::tempdir().unwrap();
        let names = FolderNames::try_new("luned.sock", "luned.lock").unwrap();
        let mut watch = FolderWatch::on(scratch.path(), names);
        eventually("the scratch folder is watched", || watch.mark().map(drop));
        let mark = watch.mark().expect("a folder watched stays so");
        let mut changed = std::pin::pin!(mark.changed());
        let socket = scratch.path().join("luned.sock");
        fs::write(&socket, "").unwrap();
        let mut waiting = Context::from_waker(Waker::noop());
        eventually_told(
            "creating the watched socket wakes FolderWatch",
            || {
                fs::remove_file(&socket).unwrap();
                fs::write(&socket, "").unwrap();
            },
            || changed.as_mut().poll(&mut waiting).is_ready().then_some(()),
        );
        let mut missing = FolderWatch::on(&scratch.path().join("missing"), names);
        eventually("a missing folder is refused", || {
            let placing = missing.placing.as_ref().unwrap();
            matches!(placing.placed(), Placed::Refused(_)).then_some(())
        });
        assert!(missing.mark().is_none());
    }

    #[test]
    fn troubles_tracks_active_messages_until_they_clear() {
        let mut troubles = Troubles::default();
        troubles.say("bad entry".to_owned());
        troubles.say("bad entry".to_owned());
        assert_eq!(troubles.now.len(), 1);
        assert!(troubles.said.is_empty());
        troubles.done();
        assert!(troubles.said.contains("bad entry"));
        assert!(troubles.now.is_empty());
        troubles.say("bad entry".to_owned());
        troubles.say("another bad entry".to_owned());
        troubles.done();
        assert_eq!(troubles.said.len(), 2);
        troubles.done();
        assert!(troubles.said.is_empty());
    }

    #[test]
    fn active_watcher_stays_idle_across_sweeps_and_wakes_on_write_and_exit() {
        use std::sync::atomic::AtomicUsize;

        let root = tempfile::tempdir().unwrap();
        let dir = told_folder(root.path());
        let mut child = Command::new("cat").stdin(Stdio::piped()).spawn().unwrap();
        let pid = child.id();
        let reads = Arc::new(AtomicUsize::new(0));
        let path = dir.clone();
        let reads_in = Arc::clone(&reads);
        let read = move || {
            reads_in.fetch_add(1, Ordering::SeqCst);
            let count = fs::read_dir(&path).map_or(0, Iterator::count);
            let alive = process::start(pid).is_some();
            (count, alive.then_some(pid))
        };
        let (found, heard) = mpsc::sync_channel(4);
        let tell = move |state| found.send(state).is_ok();
        let pids = |state: &(usize, Option<u32>)| state.1.into_iter().collect();
        watch_ending(
            "test-idle",
            Target::Directory(dir.clone()),
            None,
            WATCHED_ALONE,
            move || (read(), false),
            pids,
            tell,
        )
        .unwrap();

        assert_eq!(lune_waits::heard("initial read", &heard), (0, Some(pid)));
        goes_quiet("the watch stands", || heard.try_recv().ok());
        let read_as_it_stood = reads.load(Ordering::SeqCst);
        never("active watcher stays idle across sweep intervals", || {
            heard.try_recv().ok()
        });
        assert_eq!(reads.load(Ordering::SeqCst), read_as_it_stood);

        let write = || fs::write(dir.join("written"), "").unwrap();
        write();
        let written = eventually_told("file write wakes watcher immediately", write, || {
            heard.try_recv().ok()
        });
        assert_eq!(written, (1, Some(pid)));

        child.kill().unwrap();
        child.wait().unwrap();
        let count = lune_waits::Patience::begun().heard_first(
            "process exit wakes watcher immediately",
            &heard,
            |(count, alive)| alive.is_none().then_some(count),
        );
        assert_eq!(count, 1);
    }

    #[test]
    fn replacing_a_watched_directory_reattaches_before_the_next_read() {
        let root = tempfile::tempdir().unwrap();
        let dir = root.path().join("primary");
        fs::create_dir(&dir).unwrap();
        let (changed, heard) = mpsc::sync_channel(1);
        let mut watch = TargetWatch::new(Target::Directory(dir.clone()));
        stands(&mut watch, &changed);
        fs::rename(&dir, root.path().join("old")).unwrap();
        assert!(!watch.sync(&changed));
        assert!(watch.attached.is_none());

        fs::create_dir(&dir).unwrap();
        stands(&mut watch, &changed);
        fs::rename(&dir, root.path().join("second")).unwrap();
        fs::create_dir(&dir).unwrap();
        stands(&mut watch, &changed);
        let anchor = &watch.attached.as_ref().unwrap().anchor;
        assert_eq!(anchor.inode, dir.metadata().unwrap().ino());
        settle(&heard);
        let write = || fs::write(dir.join("probe"), "").unwrap();
        write();
        eventually_told("replacement write", write, || heard.try_recv().ok());
    }

    #[test]
    fn missing_dir_sweeps_until_created_then_switches_to_slow_reconciliation() {
        let root = tempfile::tempdir().unwrap();
        let dir = root.path().join("missing");
        let path = dir.clone();
        let read = move || {
            let exists = path.exists();
            let count = fs::read_dir(&path).map_or(0, Iterator::count);
            (exists, count)
        };
        let (found, heard) = mpsc::sync_channel(4);
        let tell = move |state| found.send(state).is_ok();
        watch_ending(
            "test-missing",
            Target::Directory(dir.clone()),
            None,
            WATCHED_ALONE,
            move || (read(), false),
            |_| Vec::new(),
            tell,
        )
        .unwrap();

        assert_eq!(
            lune_waits::heard("initial missing read", &heard),
            (false, 0)
        );
        assert_eq!(
            lune_waits::heard("first fallback sweep", &heard),
            (false, 0)
        );
        assert_eq!(
            lune_waits::heard("second fallback sweep", &heard),
            (false, 0)
        );

        fs::create_dir(&dir).unwrap();
        let () = lune_waits::Patience::begun().heard_first(
            "dir creation is observed",
            &heard,
            |(exists, _)| exists.then_some(()),
        );

        let write = || fs::write(dir.join("probe"), "").unwrap();
        write();
        eventually_told("probe write is observed after dir attaches", write, || {
            heard
                .try_iter()
                .find(|&(exists, count)| exists && count == 1)
        });

        goes_quiet(
            "watched dir stops sweeping on the fast interval once attached",
            || heard.try_recv().ok(),
        );
    }

    #[test]
    fn ends_reports_unwatched_pids_until_they_leave_the_tracked_set() {
        let (changed, heard) = mpsc::sync_channel(1);
        let mut ends = Ends::new(changed);
        assert!(ends.all_watched());
        let invalid = u32::MAX;
        ends.hear(&[invalid]);
        let () = lune_waits::heard("failed process monitor", &heard);
        assert!(!ends.all_watched());
        eventually("hearing thread finishes", || {
            ends.hearing[&invalid].thread.is_finished().then_some(())
        });
        ends.hear(&[invalid]);
        assert!(!ends.all_watched());
        ends.hear(&[]);
        assert!(ends.all_watched());
    }

    #[test]
    fn pending_work_sweeps_until_it_clears() {
        use std::sync::atomic::AtomicUsize;

        const SWEPT: usize = 10;

        let root = tempfile::tempdir().unwrap();
        let dir = told_folder(root.path());
        let pending = Arc::new(AtomicBool::new(false));
        let pending_in = Arc::clone(&pending);
        let reads = AtomicUsize::new(0);
        let read = move || {
            let pending = pending_in.load(Ordering::SeqCst);
            let count = reads.fetch_add(1, Ordering::SeqCst) + 1;
            ((count, pending), pending)
        };
        let (found, heard) = mpsc::sync_channel(4);
        let tell = move |read| found.send(read).is_ok();
        watch_ending(
            "test-retry",
            Target::Directory(dir.clone()),
            None,
            WATCHED_ALONE,
            read,
            |_| Vec::new(),
            tell,
        )
        .unwrap();
        goes_quiet(
            "with nothing pending it rests once its watch stands",
            || heard.try_recv().ok(),
        );

        pending.store(true, Ordering::SeqCst);
        let change = || fs::write(dir.join("change"), "made").unwrap();
        change();
        let first = eventually_told("a change is read with work pending", change, || {
            heard
                .try_iter()
                .find_map(|(count, pending)| pending.then_some(count))
        });
        let () = lune_waits::Patience::begun().heard_first(
            "pending work is read again on every sweep",
            &heard,
            |(count, pending)| (pending && count >= first + SWEPT).then_some(()),
        );

        pending.store(false, Ordering::SeqCst);
        goes_quiet("it stops sweeping once nothing is pending", || {
            heard.try_recv().ok()
        });
    }

    #[test]
    fn a_missing_hook_directory_stays_idle_and_wakes_on_nested_creation() {
        let root = tempfile::tempdir().unwrap();
        let primary = told_folder(root.path());
        let extra_target = root.path().join("nested").join("config");
        let target_in = extra_target.clone();
        let read = move || {
            let dir_exists = target_in.is_dir();
            let hook_exists = target_in.join("settings.json").is_file();
            ((dir_exists, hook_exists), false)
        };
        let (found, heard) = mpsc::sync_channel(4);
        let tell = move |state| found.send(state).is_ok();
        let extra = Target::Files {
            dir: extra_target.clone(),
            names: &["settings.json"],
        };
        watch_ending(
            "test-extra",
            Target::Directory(primary),
            Some(extra),
            WATCHED_ALONE,
            read,
            |_| Vec::new(),
            tell,
        )
        .unwrap();

        assert_eq!(
            lune_waits::heard("initial read before extra exists", &heard),
            (false, false)
        );
        goes_quiet("what made the folders is heard", || heard.try_recv().ok());
        fs::write(root.path().join("unrelated"), "").unwrap();
        never(
            "missing extra target stays idle and ignores unrelated ancestor writes",
            || heard.try_recv().ok(),
        );

        let make = || fs::create_dir_all(&extra_target).unwrap();
        make();
        eventually_told(
            "nested extra target creation wakes watcher immediately",
            || {
                fs::remove_dir_all(extra_target.parent().unwrap()).unwrap();
                make();
            },
            || heard.try_iter().find(|&(dir_exists, _)| dir_exists),
        );
        goes_quiet("what made the extra target is heard", || {
            heard.try_recv().ok()
        });

        fs::write(extra_target.join("ignored.txt"), "").unwrap();
        never(
            "unwanted file in extra target does not wake watcher",
            || heard.try_recv().ok(),
        );

        let write = || fs::write(extra_target.join("settings.json"), "{}").unwrap();
        write();
        eventually_told(
            "wanted file in extra target wakes watcher immediately",
            write,
            || {
                heard
                    .try_iter()
                    .find(|&(dir_exists, hook_exists)| dir_exists && hook_exists)
            },
        );

        goes_quiet("stays idle after extra target settles", || {
            heard.try_recv().ok()
        });
    }
}

use std::collections::hash_map::Entry;
use std::collections::{HashMap, HashSet};
use std::ffi::{OsStr, OsString};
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
use notify::{Event, EventKind, RecommendedWatcher, RecursiveMode, Watcher};
use tokio::sync::watch as tokio_watch;

use crate::{log, process};

pub const SETTLE: Duration = Duration::from_millis(25);

pub(crate) const SETTLE_MAX: Duration = Duration::from_millis(250);

pub const RECONCILE: Duration = Duration::from_mins(1);

const ANCHOR_TRIES_MAX: usize = 8;

const _: () = assert!(SETTLE.as_millis() < SETTLE_MAX.as_millis());
const _: () = assert!(!RECONCILE.is_zero());
const _: () = assert!(ANCHOR_TRIES_MAX > 0);

pub struct ExtraDir {
    pub dir: PathBuf,
    pub wanted: fn(&Path) -> bool,
}

pub fn watch<T: 'static>(
    name: &str,
    dir: PathBuf,
    mode: RecursiveMode,
    wanted: fn(&Path) -> bool,
    sweep: Duration,
    read: impl FnMut() -> T + Send + 'static,
    tell: impl FnMut(T) -> bool + Send + 'static,
) -> io::Result<()> {
    watch_ending(name, dir, mode, wanted, sweep, read, |_| Vec::new(), tell)
}

pub fn watch_ending<T: 'static>(
    name: &str,
    dir: PathBuf,
    mode: RecursiveMode,
    wanted: fn(&Path) -> bool,
    sweep: Duration,
    mut read: impl FnMut() -> T + Send + 'static,
    pids: fn(&T) -> Vec<u32>,
    tell: impl FnMut(T) -> bool + Send + 'static,
) -> io::Result<()> {
    watch_ending_retry(
        name,
        dir,
        mode,
        wanted,
        sweep,
        move || (read(), false),
        pids,
        tell,
    )
}

pub fn watch_ending_retry<T: 'static>(
    name: &str,
    dir: PathBuf,
    mode: RecursiveMode,
    wanted: fn(&Path) -> bool,
    sweep: Duration,
    read: impl FnMut() -> (T, bool) + Send + 'static,
    pids: fn(&T) -> Vec<u32>,
    tell: impl FnMut(T) -> bool + Send + 'static,
) -> io::Result<()> {
    watch_ending_extra(name, dir, mode, wanted, sweep, None, read, pids, tell)
}

pub fn watch_ending_extra<T: 'static>(
    name: &str,
    dir: PathBuf,
    mode: RecursiveMode,
    wanted: fn(&Path) -> bool,
    sweep: Duration,
    extra: Option<ExtraDir>,
    mut read: impl FnMut() -> (T, bool) + Send + 'static,
    pids: fn(&T) -> Vec<u32>,
    mut tell: impl FnMut(T) -> bool + Send + 'static,
) -> io::Result<()> {
    let (changed, heard) = mpsc::sync_channel(1);
    let mut ends = Ends::new(changed.clone());
    let mut troubles = Troubles::default();
    let mut watcher = watching(&dir, mode, wanted, &changed, &mut troubles);
    troubles.done();
    let mut extra = extra.map(TargetWatch::new);
    if let Some(extra) = extra.as_mut() {
        extra.sync(&changed);
    }
    let (found, mut retry) = read();
    ends.hear(&pids(&found));
    if !tell(found) {
        return Ok(());
    }
    let idle = sweep.max(RECONCILE);
    thread::Builder::new()
        .name(name.to_owned())
        .spawn(move || {
            loop {
                let extra_watched = extra.as_ref().is_none_or(TargetWatch::is_watched);
                let wait = if !retry && watcher.is_some() && extra_watched && ends.all_watched() {
                    idle
                } else {
                    sweep
                };
                match heard.recv_timeout(wait) {
                    Ok(()) => settle(&heard),
                    Err(RecvTimeoutError::Timeout | RecvTimeoutError::Disconnected) => {}
                }
                if watcher.is_none() {
                    watcher = watching(&dir, mode, wanted, &changed, &mut troubles);
                    troubles.done();
                }
                if let Some(extra) = extra.as_mut() {
                    extra.sync(&changed);
                }
                let (found, next_retry) = read();
                retry = next_retry;
                ends.hear(&pids(&found));
                if !tell(found) {
                    return;
                }
            }
        })?;
    Ok(())
}

struct TargetWatch {
    target: PathBuf,
    wanted: fn(&Path) -> bool,
    anchored: Option<(PathBuf, Option<OsString>)>,
    anchor_id: Option<(u64, u64)>,
    watcher: Option<RecommendedWatcher>,
    troubles: Troubles,
}

impl TargetWatch {
    fn new(extra: ExtraDir) -> Self {
        Self {
            target: extra.dir,
            wanted: extra.wanted,
            anchored: None,
            anchor_id: None,
            watcher: None,
            troubles: Troubles::default(),
        }
    }

    fn is_watched(&self) -> bool {
        self.watcher.is_some()
    }

    fn sync(&mut self, changed: &SyncSender<()>) {
        for _ in 0..ANCHOR_TRIES_MAX {
            let desired = anchor(&self.target);
            let current_id = desired.as_ref().and_then(|(dir, _)| dir_id(dir));
            if self.watcher.is_some() && self.anchored == desired && self.anchor_id == current_id {
                self.troubles.done();
                return;
            }
            self.watcher = None;
            self.anchored = None;
            self.anchor_id = None;
            let Some((dir, child)) = desired else {
                self.troubles.done();
                return;
            };
            let attached = if let Some(child_name) = child.clone() {
                let dir_name = dir.file_name().map(OsStr::to_os_string);
                watcher_with(
                    &dir,
                    RecursiveMode::NonRecursive,
                    changed.clone(),
                    move |path| {
                        let name = path.file_name();
                        name == Some(child_name.as_os_str())
                            || (dir_name.is_some() && name == dir_name.as_deref())
                    },
                )
            } else {
                let wanted = self.wanted;
                let dir_name = dir.file_name().map(OsStr::to_os_string);
                watcher_with(
                    &dir,
                    RecursiveMode::NonRecursive,
                    changed.clone(),
                    move |path| {
                        wanted(path)
                            || (dir_name.is_some() && path.file_name() == dir_name.as_deref())
                    },
                )
            };
            match attached {
                Ok(attached) => {
                    self.watcher = Some(attached);
                    self.anchor_id = dir_id(&dir);
                    self.anchored = Some((dir, child));
                    let after = anchor(&self.target);
                    let after_id = after.as_ref().and_then(|(d, _)| dir_id(d));
                    if after == self.anchored && after_id == self.anchor_id {
                        self.troubles.done();
                        return;
                    }
                }
                Err(error) if missing(&error) => {}
                Err(error) => {
                    self.troubles.say(format!(
                        "{} is read on the sweep alone: {error}",
                        dir.display()
                    ));
                    self.troubles.done();
                    return;
                }
            }
        }
        self.troubles.done();
    }
}

fn anchor(target: &Path) -> Option<(PathBuf, Option<OsString>)> {
    let mut cursor = target;
    let mut child: Option<OsString> = None;
    loop {
        if cursor.is_dir() {
            return Some((cursor.to_owned(), child));
        }
        let name = cursor.file_name()?.to_os_string();
        cursor = cursor.parent()?;
        child = Some(name);
    }
}

fn dir_id(dir: &Path) -> Option<(u64, u64)> {
    fs::metadata(dir).ok().map(|meta| (meta.dev(), meta.ino()))
}

pub fn watching(
    dir: &Path,
    mode: RecursiveMode,
    wanted: fn(&Path) -> bool,
    changed: &SyncSender<()>,
    troubles: &mut Troubles,
) -> Option<RecommendedWatcher> {
    match watcher(dir, mode, wanted, changed.clone()) {
        Ok(watcher) => Some(watcher),
        Err(error) if missing(&error) => None,
        Err(error) => {
            troubles.say(format!(
                "{} is read on the sweep alone: {error}",
                dir.display()
            ));
            None
        }
    }
}

fn watcher(
    dir: &Path,
    mode: RecursiveMode,
    wanted: fn(&Path) -> bool,
    changed: SyncSender<()>,
) -> notify::Result<RecommendedWatcher> {
    watcher_with(dir, mode, changed, wanted)
}

fn watcher_with(
    dir: &Path,
    mode: RecursiveMode,
    changed: SyncSender<()>,
    wanted: impl Fn(&Path) -> bool + Send + 'static,
) -> notify::Result<RecommendedWatcher> {
    let mut watcher = notify::recommended_watcher(move |event: notify::Result<Event>| {
        if event.is_ok_and(|event| !worth_a_read(&event, &wanted)) {
            return;
        }
        wake(&changed);
    })?;
    watcher.watch(dir, mode)?;
    Ok(watcher)
}

fn wake(changed: &SyncSender<()>) {
    match changed.try_send(()) {
        Ok(()) | Err(TrySendError::Full(()) | TrySendError::Disconnected(())) => {}
    }
}

struct Watching {
    thread: JoinHandle<()>,
    failed: Arc<AtomicBool>,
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
                .all(|watching| !watching.failed.load(Ordering::Acquire))
    }

    fn hear(&mut self, pids: &[u32]) {
        self.hearing
            .retain(|pid, watching| !watching.thread.is_finished() || pids.contains(pid));
        self.unheard = false;
        for &pid in pids {
            let Entry::Vacant(place) = self.hearing.entry(pid) else {
                continue;
            };
            let changed = self.changed.clone();
            let failed = Arc::new(AtomicBool::new(false));
            let failed_in_thread = Arc::clone(&failed);
            let hearing = move || match process::ends(pid) {
                Ok(()) => wake(&changed),
                Err(error) => {
                    failed_in_thread.store(true, Ordering::Release);
                    log::say(&unheard(pid, &error));
                    wake(&changed);
                }
            };
            match thread::Builder::new()
                .name("ends".to_owned())
                .spawn(hearing)
            {
                Ok(thread) => {
                    place.insert(Watching { thread, failed });
                }
                Err(error) => {
                    self.unheard = true;
                    self.troubles.say(unheard(pid, &error));
                }
            }
        }
        self.troubles.done();
    }
}

fn unheard(pid: u32, error: &io::Error) -> String {
    format!("the end of process {pid} is left to the sweep: {error}")
}

pub fn worth_a_read(event: &Event, wanted: impl Fn(&Path) -> bool) -> bool {
    if event.kind.is_access() {
        return false;
    }
    event.paths.is_empty() || event.paths.iter().any(|path| wanted(path))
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
    _watcher: RecommendedWatcher,
    _sender: tokio_watch::Sender<u64>,
    events: tokio_watch::Receiver<u64>,
}

pub struct FolderMark<'a>(&'a mut tokio_watch::Receiver<u64>);

impl FolderWatch {
    #[must_use]
    pub fn on(folder: &Path, names: FolderNames) -> Option<FolderWatch> {
        let (changed, events) = tokio_watch::channel(0_u64);
        let notify = changed.clone();
        let handler = move |event: notify::Result<Event>| {
            if folder_event(&event, names) {
                notify.send_modify(|generation| {
                    *generation = generation.wrapping_add(1);
                });
            }
        };
        let config = notify::Config::default().with_follow_symlinks(false);
        let watcher = match RecommendedWatcher::new(handler, config) {
            Ok(mut watcher) => match watcher.watch(folder, RecursiveMode::NonRecursive) {
                Ok(()) => watcher,
                Err(error) => {
                    log::say(&format!(
                        "{} is polled on fallback alone: {error}",
                        folder.display()
                    ));
                    return None;
                }
            },
            Err(error) => {
                log::say(&format!(
                    "{} is polled on fallback alone: {error}",
                    folder.display()
                ));
                return None;
            }
        };
        Some(FolderWatch {
            _watcher: watcher,
            _sender: changed,
            events,
        })
    }

    #[must_use]
    pub fn mark(&mut self) -> FolderMark<'_> {
        self.events.mark_unchanged();
        FolderMark(&mut self.events)
    }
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
mod tests {
    use std::process::Command;

    use lune_waits::{OUTLASTING, eventually, never};

    use super::*;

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
        let (found, heard) = mpsc::channel();
        let tell = move |count| {
            if count == 0 {
                fs::write(&made, "").unwrap();
            }
            found.send(count).is_ok()
        };
        let any = |_: &Path| true;
        watch(
            "test",
            dir.path().to_owned(),
            RecursiveMode::NonRecursive,
            any,
            OUTLASTING,
            read,
            tell,
        )
        .unwrap();
        assert_eq!(lune_waits::heard("the first read", &heard), 0);
        assert_eq!(lune_waits::heard("the read before the sweep", &heard), 1);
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
        let mut watch = FolderWatch::on(scratch.path(), names).expect("scratch folder is watched");
        let mark = watch.mark();
        fs::write(scratch.path().join("luned.sock"), "").unwrap();
        let runtime = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .unwrap();
        runtime.block_on(lune_waits::awaited(
            "creating the watched socket wakes FolderWatch",
            mark.changed(),
        ));
        assert!(FolderWatch::on(&scratch.path().join("missing"), names).is_none());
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

        let dir = tempfile::tempdir().unwrap();
        let mut child = Command::new("sleep").arg("60").spawn().unwrap();
        let pid = child.id();
        let reads = Arc::new(AtomicUsize::new(0));
        let path = dir.path().to_owned();
        let reads_in = Arc::clone(&reads);
        let read = move || {
            reads_in.fetch_add(1, Ordering::SeqCst);
            let count = fs::read_dir(&path).unwrap().count();
            let alive = process::start(pid).is_some();
            (count, alive.then_some(pid))
        };
        let (found, heard) = mpsc::channel();
        let tell = move |state| found.send(state).is_ok();
        let pids = |state: &(usize, Option<u32>)| state.1.into_iter().collect();
        watch_ending(
            "test-idle",
            dir.path().to_owned(),
            RecursiveMode::NonRecursive,
            |_| true,
            Duration::from_millis(50),
            read,
            pids,
            tell,
        )
        .unwrap();

        assert_eq!(lune_waits::heard("initial read", &heard), (0, Some(pid)));
        never("active watcher stays idle across sweep intervals", || {
            heard.try_recv().ok()
        });
        assert_eq!(reads.load(Ordering::SeqCst), 1);

        fs::write(dir.path().join("written"), "").unwrap();
        assert_eq!(
            lune_waits::heard("file write wakes watcher immediately", &heard),
            (1, Some(pid))
        );

        child.kill().unwrap();
        child.wait().unwrap();
        assert_eq!(
            lune_waits::heard("process exit wakes watcher immediately", &heard),
            (1, None)
        );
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
        let (found, heard) = mpsc::channel();
        let tell = move |state| found.send(state).is_ok();
        watch_ending(
            "test-missing",
            dir.clone(),
            RecursiveMode::NonRecursive,
            |_| true,
            Duration::from_millis(50),
            read,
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

        fs::write(dir.join("probe"), "").unwrap();
        let () = lune_waits::Patience::begun().heard_first(
            "probe write is observed after dir attaches",
            &heard,
            |(exists, count)| (exists && count == 1).then_some(()),
        );

        never(
            "watched dir stops sweeping on the fast interval once attached",
            || heard.try_recv().ok(),
        );
    }

    #[test]
    fn ends_reports_unwatched_pids_until_they_leave_the_tracked_set() {
        let (changed, _heard) = mpsc::sync_channel(1);
        let mut ends = Ends::new(changed);
        assert!(ends.all_watched());

        let mut child = Command::new("sleep").arg("60").spawn().unwrap();
        let pid = child.id();
        ends.hear(&[pid]);
        assert!(ends.all_watched());

        ends.hearing[&pid].failed.store(true, Ordering::Release);
        assert!(!ends.all_watched());

        child.kill().unwrap();
        child.wait().unwrap();
        eventually("hearing thread finishes", || {
            ends.hearing[&pid].thread.is_finished().then_some(())
        });

        ends.hear(&[pid]);
        assert!(!ends.all_watched());

        ends.hear(&[]);
        assert!(ends.all_watched());
    }

    #[test]
    fn watch_ending_retry_sweeps_while_pending_then_switches_to_slow_reconciliation() {
        use std::sync::atomic::AtomicUsize;

        let dir = tempfile::tempdir().unwrap();
        let reads = Arc::new(AtomicUsize::new(0));
        let reads_in = Arc::clone(&reads);
        let read = move || {
            let count = reads_in.fetch_add(1, Ordering::SeqCst) + 1;
            (count, count < 3)
        };
        let (found, heard) = mpsc::channel();
        let tell = move |count| found.send(count).is_ok();
        watch_ending_retry(
            "test-retry",
            dir.path().to_owned(),
            RecursiveMode::NonRecursive,
            |_| true,
            Duration::from_millis(50),
            read,
            |_| Vec::new(),
            tell,
        )
        .unwrap();

        assert_eq!(lune_waits::heard("initial pending read", &heard), 1);
        assert_eq!(lune_waits::heard("first retry sweep", &heard), 2);
        assert_eq!(lune_waits::heard("final retry sweep", &heard), 3);

        never("stops sweeping once retry clears", || heard.try_recv().ok());
        assert_eq!(reads.load(Ordering::SeqCst), 3);
    }

    #[test]
    fn watch_ending_extra_stays_idle_for_missing_target_and_wakes_on_nested_creation() {
        let root = tempfile::tempdir().unwrap();
        let primary = root.path().join("primary");
        fs::create_dir(&primary).unwrap();
        let extra_target = root.path().join("nested").join("config");
        let target_in = extra_target.clone();
        let read = move || {
            let dir_exists = target_in.is_dir();
            let hook_exists = target_in.join("settings.json").is_file();
            ((dir_exists, hook_exists), false)
        };
        let (found, heard) = mpsc::channel();
        let tell = move |state| found.send(state).is_ok();
        let extra = ExtraDir {
            dir: extra_target.clone(),
            wanted: |path| path.file_name().and_then(OsStr::to_str) == Some("settings.json"),
        };
        watch_ending_extra(
            "test-extra",
            primary,
            RecursiveMode::NonRecursive,
            |_| true,
            Duration::from_millis(50),
            Some(extra),
            read,
            |_| Vec::new(),
            tell,
        )
        .unwrap();

        assert_eq!(
            lune_waits::heard("initial read before extra exists", &heard),
            (false, false)
        );
        fs::write(root.path().join("unrelated"), "").unwrap();
        never(
            "missing extra target stays idle and ignores unrelated ancestor writes",
            || heard.try_recv().ok(),
        );

        fs::create_dir_all(&extra_target).unwrap();
        let () = lune_waits::Patience::begun().heard_first(
            "nested extra target creation wakes watcher immediately",
            &heard,
            |(dir_exists, _)| dir_exists.then_some(()),
        );

        fs::write(extra_target.join("ignored.txt"), "").unwrap();
        never(
            "unwanted file in extra target does not wake watcher",
            || heard.try_recv().ok(),
        );

        fs::write(extra_target.join("settings.json"), "{}").unwrap();
        let () = lune_waits::Patience::begun().heard_first(
            "wanted file in extra target wakes watcher immediately",
            &heard,
            |(dir_exists, hook_exists)| (dir_exists && hook_exists).then_some(()),
        );

        never("stays idle after extra target settles", || {
            heard.try_recv().ok()
        });
    }
}

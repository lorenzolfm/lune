use std::collections::{BTreeMap, BTreeSet};
use std::fs::{self, File};
use std::io::{self, ErrorKind, Read as _};
use std::path::{Path, PathBuf};
use std::sync::mpsc::{Receiver, RecvTimeoutError, SyncSender, TrySendError};
use std::sync::{Arc, Mutex, PoisonError};
use std::thread;
use std::time::{Duration, Instant};

use lune_domain::projects::{Ask, BARE, Change, Dir, Id, Listed, PROJECTS_MAX, Spot, WorktreeId};
use notify::event::ModifyKind;
use notify::{Event, EventKind, RecommendedWatcher, RecursiveMode, Watcher as _};

use crate::api;
use crate::core::{self, Command};
use crate::layouts;
use crate::watch::{self, Troubles};

mod file;
pub(crate) mod spot;

pub(crate) use file::HELD_WAIT_MAX;
#[cfg(test)]
pub(crate) use file::tests::store_at;
pub use file::{Changed, Elsewhere, Failed, Forgotten, Lock, Revision, forget, holder, kept, take};
pub use file::{Opened, Outcome, Store, Unheld};
pub use spot::{LOOK as SPOT_LOOK, Unlisted, clone_of, subfolders, subfolders_checked};

const RANDOM_TRIES: u32 = 8;

pub fn random_id() -> io::Result<Id> {
    random(Id::of)
}

pub(crate) fn random<T>(of: fn(u64) -> Option<T>) -> io::Result<T> {
    let mut urandom = File::open("/dev/urandom")?;
    for _ in 0..RANDOM_TRIES {
        let mut bytes = [0; 8];
        urandom.read_exact(&mut bytes)?;
        if let Some(id) = of(u64::from_ne_bytes(bytes)) {
            return Ok(id);
        }
    }
    Err(io::Error::other(format!(
        "/dev/urandom gave {RANDOM_TRIES} zeros in a row"
    )))
}

pub fn found(path: &str) -> Result<Dir, String> {
    found_in(path, std::env::var("HOME").ok().as_deref())
}

fn found_in(path: &str, home: Option<&str>) -> Result<Dir, String> {
    let home = || {
        let unset = format!("{path}: HOME is not set to an absolute path");
        home.filter(|home| home.starts_with('/'))
            .map(str::to_owned)
            .ok_or(unset)
    };
    let path = match Dir::below_home(path) {
        Some(below) => format!("{}{below}", home()?),
        None => path.to_owned(),
    };
    let path = path.as_str();
    if !path.starts_with('/') {
        return Err(format!("{path:?} is no absolute path"));
    }
    let found = fs::canonicalize(path).map_err(|error| format!("{path}: {error}"))?;
    if !found.is_dir() {
        return Err(format!("{path} is no folder"));
    }
    let text = found
        .to_str()
        .ok_or_else(|| format!("{} is not UTF-8", found.display()))?;
    Dir::parse(text)
}

pub(crate) fn spot(path: &str) -> Result<Spot, String> {
    found(path).and_then(|it| spot::of(&it, SPOT_LOOK))
}

pub fn asked(change: api::change_projects_request::Change) -> Result<Ask, String> {
    Ask::of_api(change, spot)
}

pub fn start_ask(folder: &Dir) -> Result<Ask, String> {
    let dir = found(folder.as_str())?;
    let spot = spot::of(&dir, SPOT_LOOK)?;
    Ok(Ask::Change(Change::Start { spot, name: None }))
}

pub fn follow(
    core: SyncSender<Command>,
    layouts: SyncSender<layouts::Command>,
    wake: SyncSender<()>,
    woken: Receiver<()>,
    sweep: Duration,
) -> io::Result<()> {
    thread::Builder::new()
        .name("folders".to_owned())
        .spawn(move || {
            let started = Instant::now();
            let mut troubles = Troubles::default();
            let mut watches = WorktreeWatches::default();
            let mut cache = CloneCache::default();
            loop {
                let Some(folders) = core::ask(&core, Command::ProjectFolders) else {
                    return;
                };
                let mut missing = BTreeSet::new();
                for folder in folders {
                    match gone(&folder) {
                        Ok(true) => {
                            missing.insert(folder);
                        }
                        Ok(false) => {}
                        Err(error) => {
                            let folder = folder.as_str();
                            let why =
                                format!("{folder}: {error}, and so it is not said to be missing");
                            troubles.say(why);
                        }
                    }
                }
                let Some(plain) = core::ask(&core, Command::Plain) else {
                    return;
                };
                for root in plain
                    .into_iter()
                    .filter(|it| !missing.contains(it) && spot::holds_bare(it))
                {
                    let spot = match spot::of(&root, SPOT_LOOK) {
                        Ok(spot) => spot,
                        Err(why) => {
                            let root = root.as_str();
                            troubles.say(format!("{root}: whose clone it is is unknown: {why}"));
                            continue;
                        }
                    };
                    let held = |it: &&Listed| *spot.dir() == root && !it.subfolders().is_empty();
                    let Some(listed) = spot.listed().filter(held).cloned() else {
                        continue;
                    };
                    if layouts
                        .send(layouts::Command::Rooted { root, listed })
                        .is_err()
                    {
                        return;
                    }
                }
                let Some(clones) = core::ask(&core, Command::Clones) else {
                    return;
                };
                assert!(
                    clones.len() <= PROJECTS_MAX,
                    "clones never exceed kept projects"
                );
                let present = clones.keys().filter(|root| !missing.contains(*root));
                let watch = watches.sync(present, &wake, &mut troubles);
                let swept = cache.sweep(
                    &clones,
                    &missing,
                    &watch,
                    started.elapsed(),
                    &mut troubles,
                    |root| spot::subfolders(root, SPOT_LOOK),
                );
                for (root, listed, seen) in swept.worktrees {
                    if layouts
                        .send(layouts::Command::Worktrees { root, listed, seen })
                        .is_err()
                    {
                        return;
                    }
                }
                assert!(
                    swept.listings.len() <= PROJECTS_MAX,
                    "a sweep lists the worktrees of kept clones"
                );
                troubles.done();
                if core.send(Command::Missing(missing)).is_err() {
                    return;
                }
                if core.send(Command::Listed(swept.listings)).is_err() {
                    return;
                }
                match woken.recv_timeout(sweep) {
                    Ok(()) => watch::settle(&woken),
                    Err(RecvTimeoutError::Timeout) => {}
                    Err(RecvTimeoutError::Disconnected) => {
                        unreachable!("follow holds its own wake sender");
                    }
                }
            }
        })?;
    Ok(())
}

const WORKTREES_FOLDER: &str = "worktrees";

const WATCHED_PATHS_MAX: usize = 2 * PROJECTS_MAX;

const SAFETY_RESYNC: Duration = Duration::from_secs(30);

const _: () = assert!(WATCHED_PATHS_MAX == 2 * PROJECTS_MAX);
const _: () = assert!(!SAFETY_RESYNC.is_zero());

struct TrackedClone {
    listing: core::Listing,
    sent: Option<(Listed, BTreeSet<WorktreeId>)>,
    synced_at: Duration,
}

#[derive(Default)]
struct CloneCache {
    clones: BTreeMap<Dir, TrackedClone>,
    missing: BTreeSet<Dir>,
}

struct SweepResult {
    listings: BTreeMap<Dir, core::Listing>,
    worktrees: Vec<(Dir, Listed, BTreeSet<WorktreeId>)>,
}

impl CloneCache {
    fn sweep(
        &mut self,
        clones: &BTreeMap<Dir, BTreeSet<WorktreeId>>,
        missing: &BTreeSet<Dir>,
        watch: &WatchSync,
        now: Duration,
        troubles: &mut Troubles,
        mut list: impl FnMut(&Dir) -> Result<Listed, String>,
    ) -> SweepResult {
        assert!(
            clones.len() <= PROJECTS_MAX,
            "clones never exceed kept projects"
        );
        self.clones.retain(|root, _| clones.contains_key(root));
        let mut listings = BTreeMap::new();
        let mut worktrees = Vec::new();
        for (root, seen) in clones {
            if missing.contains(root) {
                let gone = format!("{} is missing", root.as_str());
                let listing = core::Listing::Unlisted(gone);
                listings.insert(root.clone(), listing.clone());
                self.clones.insert(
                    root.clone(),
                    TrackedClone {
                        listing,
                        sent: None,
                        synced_at: now,
                    },
                );
                continue;
            }
            let cached = self.clones.get(root);
            let safety_resync =
                cached.is_some_and(|entry| now.saturating_sub(entry.synced_at) >= SAFETY_RESYNC);
            let missing_changed = missing
                .symmetric_difference(&self.missing)
                .any(|folder| root.below(folder).is_some());
            let needs_scan = cached.is_none()
                || watch.all
                || watch.dirty.contains(root)
                || missing_changed
                || !watch.watched.contains(root)
                || safety_resync;
            if !needs_scan && let Some(entry) = self.clones.get_mut(root) {
                match &entry.listing {
                    core::Listing::Listed(listed) => {
                        let same = entry.sent.as_ref().is_some_and(|(last_listed, last_seen)| {
                            last_listed == listed && last_seen == seen
                        });
                        if !same {
                            worktrees.push((root.clone(), listed.clone(), seen.clone()));
                            entry.sent = Some((listed.clone(), seen.clone()));
                        }
                    }
                    core::Listing::Unlisted(why) => {
                        let at = root.as_str();
                        troubles.say(format!("{at}: its worktrees are not listed: {why}"));
                    }
                }
                listings.insert(root.clone(), entry.listing.clone());
                continue;
            }
            match list(root) {
                Ok(listed) => {
                    let previous_sent = self.clones.get(root).and_then(|entry| entry.sent.as_ref());
                    let changed = !previous_sent.is_some_and(|(last_listed, last_seen)| {
                        last_listed == &listed && last_seen == seen
                    });
                    let sent = if changed || safety_resync {
                        worktrees.push((root.clone(), listed.clone(), seen.clone()));
                        Some((listed.clone(), seen.clone()))
                    } else {
                        previous_sent.cloned()
                    };
                    let listing = core::Listing::Listed(listed);
                    listings.insert(root.clone(), listing.clone());
                    self.clones.insert(
                        root.clone(),
                        TrackedClone {
                            listing,
                            sent,
                            synced_at: now,
                        },
                    );
                }
                Err(why) => {
                    let at = root.as_str();
                    troubles.say(format!("{at}: its worktrees are not listed: {why}"));
                    let listing = core::Listing::Unlisted(why);
                    let previous_sent = self.clones.get(root).and_then(|entry| entry.sent.clone());
                    listings.insert(root.clone(), listing.clone());
                    self.clones.insert(
                        root.clone(),
                        TrackedClone {
                            listing,
                            sent: previous_sent,
                            synced_at: now,
                        },
                    );
                }
            }
        }
        assert!(
            self.clones.len() <= PROJECTS_MAX,
            "cached clones stay within kept projects"
        );
        self.missing.clone_from(missing);
        SweepResult {
            listings,
            worktrees,
        }
    }
}

struct WatchedFolders {
    bare: BTreeMap<PathBuf, Dir>,
    worktrees: BTreeMap<PathBuf, Dir>,
}

enum PathState {
    Watched,
    Failed(String),
}

#[derive(Default)]
struct WatchEvents {
    rebuild: bool,
    all: bool,
    dirty: BTreeSet<Dir>,
}

impl WatchEvents {
    fn mark_all(&mut self) {
        self.all = true;
        self.dirty.clear();
    }

    fn mark_clones(&mut self, roots: BTreeSet<Dir>) {
        if self.all {
            return;
        }
        for root in roots {
            if self.dirty.len() < PROJECTS_MAX {
                self.dirty.insert(root);
            } else {
                self.mark_all();
                return;
            }
        }
    }

    fn take(&mut self) -> TakenEvents {
        TakenEvents {
            rebuild: std::mem::take(&mut self.rebuild),
            all: std::mem::take(&mut self.all),
            dirty: std::mem::take(&mut self.dirty),
        }
    }
}

#[derive(Default)]
struct TakenEvents {
    rebuild: bool,
    all: bool,
    dirty: BTreeSet<Dir>,
}

#[derive(Debug, Default, PartialEq, Eq)]
struct WatchSync {
    all: bool,
    dirty: BTreeSet<Dir>,
    watched: BTreeSet<Dir>,
}

#[derive(Default)]
enum WorktreeWatches {
    #[default]
    Idle,
    Watching {
        _watcher: RecommendedWatcher,
        events: Arc<Mutex<WatchEvents>>,
        paths: BTreeMap<PathBuf, PathState>,
    },
    Unwatched {
        failed: BTreeMap<PathBuf, String>,
    },
}

fn fully_watched(
    clone_paths: &[(Dir, PathBuf, Option<PathBuf>)],
    paths: &BTreeMap<PathBuf, PathState>,
) -> BTreeSet<Dir> {
    let is_watched = |path: &PathBuf| matches!(paths.get(path), Some(PathState::Watched));
    clone_paths
        .iter()
        .filter(|(_, bare, worktrees)| {
            is_watched(bare) && worktrees.as_ref().is_none_or(is_watched)
        })
        .map(|(root, _, _)| root.clone())
        .collect()
}

impl WorktreeWatches {
    #[cfg(test)]
    fn is_watching(&self, path: &Path) -> bool {
        matches!(
            self,
            WorktreeWatches::Watching { paths, .. }
                if matches!(paths.get(path), Some(PathState::Watched))
        )
    }

    fn sync<'a>(
        &mut self,
        clones: impl IntoIterator<Item = &'a Dir>,
        wake: &SyncSender<()>,
        troubles: &mut Troubles,
    ) -> WatchSync {
        let mut folders = WatchedFolders {
            bare: BTreeMap::new(),
            worktrees: BTreeMap::new(),
        };
        let mut desired = BTreeSet::new();
        let mut clone_paths = Vec::new();
        let mut clones_seen = 0_usize;
        for root in clones {
            clones_seen += 1;
            assert!(
                clones_seen <= PROJECTS_MAX,
                "clones watched never exceed kept projects"
            );
            let bare_at = Path::new(root.as_str()).join(BARE);
            let bare = match fs::canonicalize(&bare_at) {
                Ok(bare) => bare,
                Err(error) if error.kind() == ErrorKind::NotFound => continue,
                Err(error) => {
                    troubles.say(format!(
                        "{} is read on the sweep alone: {error}",
                        bare_at.display()
                    ));
                    continue;
                }
            };
            let worktrees_at = bare.join(WORKTREES_FOLDER);
            let (worktrees, worktrees_ok) = match fs::canonicalize(&worktrees_at) {
                Ok(worktrees) => (worktrees, true),
                Err(error) if error.kind() == ErrorKind::NotFound => (worktrees_at, true),
                Err(error) => {
                    troubles.say(format!(
                        "{} is read on the sweep alone: {error}",
                        worktrees_at.display()
                    ));
                    (worktrees_at, false)
                }
            };
            folders.bare.insert(bare.clone(), root.clone());
            folders.worktrees.insert(worktrees.clone(), root.clone());
            desired.insert(bare.clone());
            let wanted_worktrees = worktrees.is_dir().then(|| {
                desired.insert(worktrees.clone());
                worktrees
            });
            if worktrees_ok {
                clone_paths.push((root.clone(), bare, wanted_worktrees));
            }
        }
        assert!(
            desired.len() <= WATCHED_PATHS_MAX,
            "at most bare and worktrees folders for each kept clone"
        );
        if desired.is_empty() {
            *self = WorktreeWatches::Idle;
            return WatchSync::default();
        }
        let mut taken = TakenEvents::default();
        let mut rebuilt = false;
        match self {
            WorktreeWatches::Idle => {}
            WorktreeWatches::Watching { events, paths, .. } => {
                taken = events.lock().unwrap_or_else(PoisonError::into_inner).take();
                if !taken.rebuild && paths.keys().eq(desired.iter()) {
                    for state in paths.values() {
                        if let PathState::Failed(trouble) = state {
                            troubles.say(trouble.clone());
                        }
                    }
                    let watched = fully_watched(&clone_paths, paths);
                    return WatchSync {
                        all: taken.all,
                        dirty: taken.dirty,
                        watched,
                    };
                }
                rebuilt = true;
            }
            WorktreeWatches::Unwatched { failed } => {
                if failed.keys().eq(desired.iter()) {
                    for trouble in failed.values() {
                        troubles.say(trouble.clone());
                    }
                    return WatchSync::default();
                }
                rebuilt = true;
            }
        }
        if rebuilt {
            taken.all = true;
            taken.dirty.clear();
        }
        *self = WorktreeWatches::Idle;
        let events = Arc::new(Mutex::new(WatchEvents::default()));
        let handler_events = Arc::clone(&events);
        let wake = wake.clone();
        let handler = move |event: notify::Result<Event>| {
            match worktree_word(&event, &folders) {
                WorktreeWord::Quiet => return,
                WorktreeWord::Changed(roots) => {
                    handler_events
                        .lock()
                        .unwrap_or_else(PoisonError::into_inner)
                        .mark_clones(roots);
                }
                WorktreeWord::All => {
                    handler_events
                        .lock()
                        .unwrap_or_else(PoisonError::into_inner)
                        .mark_all();
                }
                WorktreeWord::Rescan => {
                    let mut state = handler_events
                        .lock()
                        .unwrap_or_else(PoisonError::into_inner);
                    state.rebuild = true;
                    state.mark_all();
                }
            }
            match wake.try_send(()) {
                Ok(()) | Err(TrySendError::Full(()) | TrySendError::Disconnected(())) => {}
            }
        };
        let config = notify::Config::default().with_follow_symlinks(false);
        let mut watcher = match RecommendedWatcher::new(handler, config) {
            Ok(watcher) => watcher,
            Err(error) => {
                troubles.say(format!("worktrees are read on the sweep alone: {error}"));
                return WatchSync {
                    all: taken.all,
                    dirty: taken.dirty,
                    watched: BTreeSet::new(),
                };
            }
        };
        let mut paths = BTreeMap::new();
        let mut watched_any = false;
        let mut adding = watcher.paths_mut();
        for path in &desired {
            match adding.add(path, RecursiveMode::NonRecursive) {
                Ok(()) => {
                    paths.insert(path.clone(), PathState::Watched);
                    watched_any = true;
                }
                Err(error) if watch::missing(&error) => {}
                Err(error) => {
                    let why = format!("{} is read on the sweep alone: {error}", path.display());
                    paths.insert(path.clone(), PathState::Failed(why));
                }
            }
        }
        if let Err(error) = adding.commit() {
            troubles.say(format!("worktrees are read on the sweep alone: {error}"));
            return WatchSync {
                all: taken.all,
                dirty: taken.dirty,
                watched: BTreeSet::new(),
            };
        }
        assert!(
            paths.len() <= WATCHED_PATHS_MAX,
            "watched and unwatched folders stay within bound"
        );
        for state in paths.values() {
            if let PathState::Failed(trouble) = state {
                troubles.say(trouble.clone());
            }
        }
        let covered = if watched_any {
            let covered = fully_watched(&clone_paths, &paths);
            *self = WorktreeWatches::Watching {
                _watcher: watcher,
                events,
                paths,
            };
            covered
        } else if paths.is_empty() {
            *self = WorktreeWatches::Idle;
            BTreeSet::new()
        } else {
            let failed = paths
                .into_iter()
                .filter_map(|(path, state)| match state {
                    PathState::Failed(why) => Some((path, why)),
                    PathState::Watched => None,
                })
                .collect();
            *self = WorktreeWatches::Unwatched { failed };
            BTreeSet::new()
        };
        WatchSync {
            all: taken.all,
            dirty: taken.dirty,
            watched: covered,
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
enum WorktreeWord {
    Quiet,
    Changed(BTreeSet<Dir>),
    All,
    Rescan,
}

fn worktree_word(event: &notify::Result<Event>, folders: &WatchedFolders) -> WorktreeWord {
    let Ok(event) = event else {
        return WorktreeWord::Rescan;
    };
    if event.need_rescan() {
        return WorktreeWord::Rescan;
    }
    if matches!(
        event.kind,
        EventKind::Access(_) | EventKind::Modify(ModifyKind::Data(_) | ModifyKind::Metadata(_))
    ) {
        return WorktreeWord::Quiet;
    }
    if event.paths.is_empty() {
        return WorktreeWord::All;
    }
    let structural = matches!(
        event.kind,
        EventKind::Create(_) | EventKind::Remove(_) | EventKind::Modify(ModifyKind::Name(_))
    );
    let mut dirty = BTreeSet::new();
    for path in &event.paths {
        if folders.worktrees.contains_key(path) || (structural && folders.bare.contains_key(path)) {
            return WorktreeWord::Rescan;
        }
        if let Some(root) = path
            .parent()
            .and_then(|parent| folders.worktrees.get(parent))
        {
            dirty.insert(root.clone());
        }
    }
    if dirty.is_empty() {
        WorktreeWord::Quiet
    } else {
        WorktreeWord::Changed(dirty)
    }
}

fn gone(folder: &Dir) -> io::Result<bool> {
    match fs::metadata(folder.as_str()) {
        Ok(metadata) => Ok(!metadata.is_dir()),
        Err(error) if matches!(error.kind(), ErrorKind::NotFound | ErrorKind::NotADirectory) => {
            Ok(true)
        }
        Err(error) => Err(error),
    }
}

#[cfg(test)]
mod tests {
    use std::os::unix::fs::PermissionsExt as _;
    use std::path::Path;

    use super::*;

    fn dir(text: &str) -> Dir {
        Dir::parse(text).unwrap()
    }

    #[test]
    fn a_random_id_reads_back_as_it_is_written() {
        let id = random_id().unwrap();
        assert_eq!(id.to_string().parse::<Id>(), Ok(id));
    }

    #[test]
    fn a_folder_asked_for_is_found_where_it_really_is() {
        let scratch = tempfile::tempdir().unwrap();
        let real = fs::canonicalize(scratch.path()).unwrap().join("real");
        fs::create_dir(&real).unwrap();
        std::os::unix::fs::symlink(&real, real.with_file_name("link")).unwrap();
        let link = real.with_file_name("link");
        assert_eq!(
            found(link.to_str().unwrap()).unwrap().as_str(),
            real.to_str().unwrap()
        );
        fs::write(real.join("file"), "").unwrap();
        let file = real.join("file");
        assert!(
            found(file.to_str().unwrap())
                .unwrap_err()
                .ends_with("is no folder")
        );
        assert!(found("real").unwrap_err().contains("no absolute path"));
        assert!(found("~me/real").unwrap_err().contains("no absolute path"));
        let home = real.to_str();
        for at in ["~", "~/"] {
            assert_eq!(found_in(at, home).unwrap().as_str(), real.to_str().unwrap());
        }
        let below = found_in("~/file", home).unwrap_err();
        assert!(below.ends_with("is no folder"), "{below}");
        let unset = found_in("~", None).unwrap_err();
        assert!(unset.contains("HOME is not set"), "{unset}");
        let nowhere = real.join("nowhere");
        assert!(
            found(nowhere.to_str().unwrap())
                .unwrap_err()
                .contains("No such file")
        );
    }

    #[test]
    fn a_folder_is_gone_only_when_nothing_or_no_folder_is_there() {
        let scratch = tempfile::tempdir().unwrap();
        let at = |path: &Path| dir(path.to_str().unwrap());
        let real = fs::canonicalize(scratch.path()).unwrap();
        let (file, locked) = (real.join("file"), real.join("locked"));
        fs::write(&file, "").unwrap();
        fs::create_dir_all(locked.join("inner")).unwrap();
        assert!(!gone(&at(&real)).unwrap());
        assert!(gone(&at(&file)).unwrap());
        assert!(gone(&at(&real.join("nowhere"))).unwrap());
        assert!(gone(&at(&file.join("below"))).unwrap());
        let permissions = |mode| fs::Permissions::from_mode(mode);
        fs::set_permissions(&locked, permissions(0o000)).unwrap();
        let unread = gone(&at(&locked.join("inner")));
        fs::set_permissions(&locked, permissions(0o755)).unwrap();
        assert_eq!(unread.unwrap_err().kind(), ErrorKind::PermissionDenied);
    }

    #[test]
    fn only_worktrees_changes_wake_a_clone_s_watch() {
        use notify::event::{
            AccessKind, CreateKind, DataChange, Flag, MetadataKind, ModifyKind, RemoveKind,
        };

        let root = dir("/w/lune");
        let other = dir("/w/other");
        let bare = PathBuf::from("/w/lune/.bare");
        let other_bare = PathBuf::from("/w/other/.bare");
        let worktrees = bare.join(WORKTREES_FOLDER);
        let other_worktrees = other_bare.join(WORKTREES_FOLDER);
        let folders = WatchedFolders {
            bare: BTreeMap::from([(bare.clone(), root.clone()), (other_bare, other.clone())]),
            worktrees: BTreeMap::from([
                (worktrees.clone(), root.clone()),
                (other_worktrees, other),
            ]),
        };
        let read = |kind, path: PathBuf| {
            let event = Ok(Event::new(kind).add_path(path));
            worktree_word(&event, &folders)
        };
        assert_eq!(
            read(
                EventKind::Create(CreateKind::Folder),
                worktrees.join("feat")
            ),
            WorktreeWord::Changed(BTreeSet::from([root.clone()]))
        );
        assert_eq!(
            read(
                EventKind::Remove(RemoveKind::Folder),
                worktrees.join("feat")
            ),
            WorktreeWord::Changed(BTreeSet::from([root]))
        );
        assert_eq!(
            read(EventKind::Create(CreateKind::Folder), worktrees.clone()),
            WorktreeWord::Rescan
        );
        assert_eq!(
            read(EventKind::Remove(RemoveKind::Folder), worktrees.clone()),
            WorktreeWord::Rescan
        );
        assert_eq!(
            read(EventKind::Remove(RemoveKind::Folder), bare.clone()),
            WorktreeWord::Rescan
        );
        assert_eq!(
            read(
                EventKind::Modify(ModifyKind::Data(DataChange::Any)),
                worktrees.join("main/index")
            ),
            WorktreeWord::Quiet
        );
        assert_eq!(
            read(
                EventKind::Modify(ModifyKind::Data(DataChange::Any)),
                bare.join("refs/heads/main")
            ),
            WorktreeWord::Quiet
        );
        assert_eq!(
            read(EventKind::Access(AccessKind::Any), worktrees.join("feat")),
            WorktreeWord::Quiet
        );
        assert_eq!(
            read(
                EventKind::Modify(ModifyKind::Metadata(MetadataKind::Extended)),
                worktrees.join("feat")
            ),
            WorktreeWord::Quiet
        );
        assert_eq!(
            read(
                EventKind::Modify(ModifyKind::Metadata(MetadataKind::Extended)),
                worktrees.clone()
            ),
            WorktreeWord::Quiet
        );
        assert_eq!(
            worktree_word(
                &Ok(Event::new(EventKind::Create(CreateKind::Any))),
                &folders
            ),
            WorktreeWord::All
        );
        assert_eq!(
            worktree_word(
                &Ok(Event::new(EventKind::Any).set_flag(Flag::Rescan)),
                &folders
            ),
            WorktreeWord::Rescan
        );
        assert_eq!(
            worktree_word(&Err(notify::Error::generic("full")), &folders),
            WorktreeWord::Rescan
        );
    }

    #[test]
    fn a_clone_s_worktrees_folder_wakes_as_worktrees_come_and_go() {
        use std::sync::mpsc;

        use lune_waits::{QUIET, Span};

        let scratch = tempfile::tempdir().unwrap();
        let clone = fs::canonicalize(scratch.path()).unwrap().join("lune");
        let bare = clone.join(BARE);
        fs::create_dir_all(&bare).unwrap();
        let root = dir(clone.to_str().unwrap());
        let (wake, woken) = mpsc::sync_channel(1);
        let mut watches = WorktreeWatches::default();
        let mut troubles = Troubles::default();
        let quiet = || {
            lune_waits::seen_within(const { Span::of(QUIET) }, || woken.try_recv().ok()).is_none()
        };
        let settles = || lune_waits::eventually("the watch goes quiet", || quiet().then_some(()));
        let first = watches.sync([&root], &wake, &mut troubles);
        assert!(first.watched.contains(&root));
        settles();

        let worktrees = bare.join(WORKTREES_FOLDER);
        fs::create_dir(&worktrees).unwrap();
        let () = lune_waits::heard("creating worktrees wakes the watch", &woken);
        let rebuilt = watches.sync([&root], &wake, &mut troubles);
        assert!(rebuilt.all);
        assert!(rebuilt.watched.contains(&root));
        assert!(watches.is_watching(&worktrees));
        settles();

        let feat = worktrees.join("feat");
        fs::create_dir(&feat).unwrap();
        let () = lune_waits::heard("adding a worktree wakes the watch", &woken);
        settles();
        let added = watches.sync([&root], &wake, &mut troubles);
        assert!(!added.all);
        assert_eq!(added.dirty, BTreeSet::from([root.clone()]));
        fs::write(feat.join("index"), "staged").unwrap();
        lune_waits::never("an edit inside a worktree does not wake the watch", || {
            woken.try_recv().ok()
        });
        fs::remove_dir_all(&feat).unwrap();
        let () = lune_waits::heard("removing a worktree wakes the watch", &woken);
        let removed = watches.sync([&root], &wake, &mut troubles);
        assert!(!removed.all);
        assert_eq!(removed.dirty, BTreeSet::from([root]));

        let empty = watches.sync([], &wake, &mut troubles);
        assert!(empty.watched.is_empty());
        assert!(matches!(watches, WorktreeWatches::Idle));
    }

    #[test]
    fn a_worktree_event_in_one_clone_marks_only_that_clone_dirty() {
        use std::sync::mpsc;

        use lune_waits::{QUIET, Span};

        let scratch = tempfile::tempdir().unwrap();
        let base = fs::canonicalize(scratch.path()).unwrap();
        let first = base.join("alpha");
        let second = base.join("beta");
        let first_worktrees = first.join(BARE).join(WORKTREES_FOLDER);
        let second_worktrees = second.join(BARE).join(WORKTREES_FOLDER);
        fs::create_dir_all(&first_worktrees).unwrap();
        fs::create_dir_all(&second_worktrees).unwrap();
        let alpha = dir(first.to_str().unwrap());
        let beta = dir(second.to_str().unwrap());
        let (wake, woken) = mpsc::sync_channel(1);
        let mut watches = WorktreeWatches::default();
        let mut troubles = Troubles::default();
        let quiet = || {
            lune_waits::seen_within(const { Span::of(QUIET) }, || woken.try_recv().ok()).is_none()
        };
        let settles = || lune_waits::eventually("the watch goes quiet", || quiet().then_some(()));

        let initial = watches.sync([&alpha, &beta], &wake, &mut troubles);
        assert_eq!(
            initial.watched,
            BTreeSet::from([alpha.clone(), beta.clone()])
        );
        settles();

        let idle = watches.sync([&alpha, &beta], &wake, &mut troubles);
        assert!(!idle.all);
        assert!(idle.dirty.is_empty());
        assert_eq!(idle.watched, BTreeSet::from([alpha.clone(), beta.clone()]));

        let feat = first_worktrees.join("feat");
        fs::create_dir(&feat).unwrap();
        let () = lune_waits::heard("adding a worktree in alpha wakes the watch", &woken);
        settles();
        let changed = watches.sync([&alpha, &beta], &wake, &mut troubles);
        assert!(!changed.all);
        assert_eq!(changed.dirty, BTreeSet::from([alpha.clone()]));
        assert!(!changed.dirty.contains(&beta));
        assert_eq!(
            changed.watched,
            BTreeSet::from([alpha.clone(), beta.clone()])
        );

        let after = watches.sync([&alpha, &beta], &wake, &mut troubles);
        assert!(!after.all);
        assert!(after.dirty.is_empty());
    }

    fn listed(names: &[&str]) -> Listed {
        use lune_domain::projects::Subfolder;

        let subfolders = names
            .iter()
            .map(|name| Subfolder::parse(name).unwrap())
            .collect();
        Listed::of(subfolders).unwrap()
    }

    #[test]
    fn quiet_sweeps_skip_rescan_and_layout_updates_for_watched_clones() {
        let alpha = dir("/w/alpha");
        let beta = dir("/w/beta");
        let seen_one = BTreeSet::from([WorktreeId::of(1).unwrap()]);
        let seen_two = BTreeSet::from([WorktreeId::of(1).unwrap(), WorktreeId::of(2).unwrap()]);
        let mut clones = BTreeMap::from([
            (alpha.clone(), seen_one.clone()),
            (beta.clone(), BTreeSet::new()),
        ]);
        let missing = BTreeSet::new();
        let watched = BTreeSet::from([alpha.clone(), beta.clone()]);
        let mut cache = CloneCache::default();
        let mut troubles = Troubles::default();
        let alpha_listed = listed(&["main"]);
        let beta_listed = listed(&["main", "feat"]);

        let mut scanned = Vec::new();
        let first = cache.sweep(
            &clones,
            &missing,
            &WatchSync {
                all: false,
                dirty: BTreeSet::new(),
                watched: watched.clone(),
            },
            Duration::ZERO,
            &mut troubles,
            |root| {
                scanned.push(root.clone());
                if root == &alpha {
                    Ok(alpha_listed.clone())
                } else {
                    Ok(beta_listed.clone())
                }
            },
        );
        assert_eq!(scanned, vec![alpha.clone(), beta.clone()]);
        assert_eq!(first.worktrees.len(), 2);
        assert_eq!(
            first.listings.get(&alpha),
            Some(&core::Listing::Listed(alpha_listed.clone()))
        );
        assert_eq!(
            first.listings.get(&beta),
            Some(&core::Listing::Listed(beta_listed.clone()))
        );

        scanned.clear();
        let idle = cache.sweep(
            &clones,
            &missing,
            &WatchSync {
                all: false,
                dirty: BTreeSet::new(),
                watched: watched.clone(),
            },
            Duration::from_secs(2),
            &mut troubles,
            |root| {
                scanned.push(root.clone());
                Ok(alpha_listed.clone())
            },
        );
        assert_eq!(scanned, Vec::new());
        assert_eq!(idle.worktrees, Vec::new());
        assert_eq!(idle.listings, first.listings);

        clones.insert(alpha.clone(), seen_two.clone());
        scanned.clear();
        let seen_changed = cache.sweep(
            &clones,
            &missing,
            &WatchSync {
                all: false,
                dirty: BTreeSet::new(),
                watched: watched.clone(),
            },
            Duration::from_secs(4),
            &mut troubles,
            |root| {
                scanned.push(root.clone());
                Ok(alpha_listed.clone())
            },
        );
        assert_eq!(scanned, Vec::new());
        assert_eq!(
            seen_changed.worktrees,
            vec![(alpha.clone(), alpha_listed.clone(), seen_two.clone())]
        );

        let alpha_updated = listed(&["main", "new"]);
        scanned.clear();
        let dirty_alpha = cache.sweep(
            &clones,
            &missing,
            &WatchSync {
                all: false,
                dirty: BTreeSet::from([alpha.clone()]),
                watched: watched.clone(),
            },
            Duration::from_secs(6),
            &mut troubles,
            |root| {
                scanned.push(root.clone());
                Ok(alpha_updated.clone())
            },
        );
        assert_eq!(scanned, vec![alpha.clone()]);
        assert_eq!(
            dirty_alpha.worktrees,
            vec![(alpha.clone(), alpha_updated.clone(), seen_two)]
        );
        assert_eq!(
            dirty_alpha.listings.get(&alpha),
            Some(&core::Listing::Listed(alpha_updated))
        );
        assert_eq!(
            dirty_alpha.listings.get(&beta),
            Some(&core::Listing::Listed(beta_listed))
        );

        clones.remove(&beta);
        scanned.clear();
        let pruned = cache.sweep(
            &clones,
            &missing,
            &WatchSync {
                all: false,
                dirty: BTreeSet::from([beta.clone()]),
                watched: BTreeSet::from([alpha.clone()]),
            },
            Duration::from_secs(8),
            &mut troubles,
            |root| {
                scanned.push(root.clone());
                Ok(alpha_listed.clone())
            },
        );
        assert_eq!(scanned, Vec::new());
        assert_eq!(pruned.worktrees, Vec::new());
        assert!(!cache.clones.contains_key(&beta));
        assert!(cache.clones.contains_key(&alpha));
    }

    #[test]
    fn rescans_trigger_on_all_missing_changes_unwatched_and_safety_resync() {
        let alpha = dir("/w/alpha");
        let beta = dir("/w/beta");
        let clones = BTreeMap::from([
            (alpha.clone(), BTreeSet::new()),
            (beta.clone(), BTreeSet::new()),
        ]);
        let watched = BTreeSet::from([alpha.clone(), beta.clone()]);
        let main = listed(&["main"]);
        let mut cache = CloneCache::default();
        let mut troubles = Troubles::default();

        let _ = cache.sweep(
            &clones,
            &BTreeSet::new(),
            &WatchSync {
                all: false,
                dirty: BTreeSet::new(),
                watched: watched.clone(),
            },
            Duration::ZERO,
            &mut troubles,
            |_| Ok(main.clone()),
        );

        let mut scanned = Vec::new();
        let on_all = cache.sweep(
            &clones,
            &BTreeSet::new(),
            &WatchSync {
                all: true,
                dirty: BTreeSet::new(),
                watched: watched.clone(),
            },
            Duration::from_secs(2),
            &mut troubles,
            |root| {
                scanned.push(root.clone());
                Ok(main.clone())
            },
        );
        assert_eq!(scanned, vec![alpha.clone(), beta.clone()]);
        assert_eq!(on_all.worktrees, Vec::new());

        let missing_worktree = BTreeSet::from([dir("/w/alpha/feat")]);
        scanned.clear();
        let on_missing_added = cache.sweep(
            &clones,
            &missing_worktree,
            &WatchSync {
                all: false,
                dirty: BTreeSet::new(),
                watched: watched.clone(),
            },
            Duration::from_secs(4),
            &mut troubles,
            |root| {
                scanned.push(root.clone());
                Ok(main.clone())
            },
        );
        assert_eq!(scanned, vec![alpha.clone()]);
        assert_eq!(on_missing_added.worktrees, Vec::new());

        scanned.clear();
        let steady_missing = cache.sweep(
            &clones,
            &missing_worktree,
            &WatchSync {
                all: false,
                dirty: BTreeSet::new(),
                watched: watched.clone(),
            },
            Duration::from_secs(6),
            &mut troubles,
            |root| {
                scanned.push(root.clone());
                Ok(main.clone())
            },
        );
        assert_eq!(scanned, Vec::new());
        assert_eq!(steady_missing.worktrees, Vec::new());

        scanned.clear();
        let on_missing_cleared = cache.sweep(
            &clones,
            &BTreeSet::new(),
            &WatchSync {
                all: false,
                dirty: BTreeSet::new(),
                watched: watched.clone(),
            },
            Duration::from_secs(8),
            &mut troubles,
            |root| {
                scanned.push(root.clone());
                Ok(main.clone())
            },
        );
        assert_eq!(scanned, vec![alpha.clone()]);
        assert_eq!(on_missing_cleared.worktrees, Vec::new());

        scanned.clear();
        let on_unwatched_beta = cache.sweep(
            &clones,
            &BTreeSet::new(),
            &WatchSync {
                all: false,
                dirty: BTreeSet::new(),
                watched: BTreeSet::from([alpha.clone()]),
            },
            Duration::from_secs(10),
            &mut troubles,
            |root| {
                scanned.push(root.clone());
                Ok(main.clone())
            },
        );
        assert_eq!(scanned, vec![beta.clone()]);
        assert_eq!(on_unwatched_beta.worktrees, Vec::new());

        scanned.clear();
        let on_safety_resync = cache.sweep(
            &clones,
            &BTreeSet::new(),
            &WatchSync {
                all: false,
                dirty: BTreeSet::new(),
                watched: watched.clone(),
            },
            Duration::from_secs(8) + SAFETY_RESYNC,
            &mut troubles,
            |root| {
                scanned.push(root.clone());
                Ok(main.clone())
            },
        );
        assert_eq!(scanned, vec![alpha.clone()]);
        assert_eq!(
            on_safety_resync.worktrees,
            vec![(alpha.clone(), main.clone(), BTreeSet::new())]
        );

        scanned.clear();
        let after_resync = cache.sweep(
            &clones,
            &BTreeSet::new(),
            &WatchSync {
                all: false,
                dirty: BTreeSet::new(),
                watched,
            },
            Duration::from_secs(10) + SAFETY_RESYNC,
            &mut troubles,
            |root| {
                scanned.push(root.clone());
                Ok(main.clone())
            },
        );
        assert_eq!(scanned, vec![beta.clone()]);
        assert_eq!(after_resync.worktrees, vec![(beta, main, BTreeSet::new())]);
    }
}

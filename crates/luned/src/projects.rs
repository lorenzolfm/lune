use std::collections::{BTreeMap, BTreeSet};
use std::fs::{self, File};
use std::io::{self, ErrorKind, Read as _};
use std::path::{Path, PathBuf};
use std::sync::mpsc::{Receiver, RecvTimeoutError, SyncSender, TrySendError};
use std::sync::{Arc, Mutex, PoisonError};
use std::thread;
use std::time::{Duration, Instant};

use lune_domain::projects::{
    Ask, BARE, Change, Dir, Id, Listed, Opens, PROJECTS_MAX, Spot, WorktreeId,
};
use notify::event::ModifyKind;
use notify::{Event, EventKind};

use crate::api;
use crate::core::{self, Command};
use crate::layouts;
use crate::mux::own::server::MADE;
use crate::watch::{self, Missed, Placed, Placing, Troubles};

mod file;
pub(crate) mod spot;

pub(crate) use file::HELD_WAIT_MAX;
#[cfg(test)]
pub(crate) use file::tests::store_at;
pub use file::{Changed, Elsewhere, Failed, Forgotten, Lock, Revision, forget, holder, kept, take};
pub use file::{Opened, Outcome, Store, Unheld};
pub use spot::{
    ASKED as SPOT_ASKED, LOOK as SPOT_LOOK, Unlisted, clone_of, subfolders, subfolders_checked,
};

const RANDOM_TRIES: u32 = 8;

pub const CHANGE_MAX: Duration = SPOT_ASKED.saturating_add(MADE);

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
    spot_within(path, SPOT_ASKED)
}

pub(crate) fn spot_within(path: &str, look: Duration) -> Result<Spot, String> {
    found(path).and_then(|it| spot::of(&it, look))
}

pub fn asked(change: api::change_projects_request::Change) -> Result<Ask, String> {
    let mut ask = Ask::of_api(change, spot)?;
    if let Ask::Change(Change::OpenScratch { dir, name, .. }) = &mut ask {
        *dir = crate::repositories::scratch::validate_scratch_dir(dir)
            .map_err(|why| format!("dir: {why}"))?;
        if name.is_none() {
            let display = crate::repositories::scratch::display_from_folder_name(dir.last());
            *name = lune_domain::projects::ProjectName::parse(&display).ok();
        }
    }
    Ok(ask)
}

pub fn start_ask(folder: &Dir, opens: Opens) -> Result<Ask, String> {
    let spot = spot(folder.as_str())?;
    let in_worktree = spot.subfolder().is_some() || spot.worktree_dir().is_some();
    if !in_worktree || spot.place() != *folder {
        return Err(format!("{folder} is no longer the worktree that was made"));
    }
    Ok(Ask::Change(Change::Join { spot, opens }))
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
                for root in plain.into_iter().filter(|it| {
                    !missing.contains(it) && spot::clone_metadata(it.as_path()).is_some()
                }) {
                    let spot = match spot::of(&root, SPOT_LOOK) {
                        Ok(spot) => spot,
                        Err(why) => {
                            let root = root.as_str();
                            troubles.say(format!("{root}: whose clone it is is unknown: {why}"));
                            continue;
                        }
                    };
                    let held = |it: &&Listed| *spot.dir() == root && !it.is_empty();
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
    listed: Listed,
    seen: BTreeSet<WorktreeId>,
    sent_at: Duration,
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
        self.clones
            .retain(|root, _| clones.contains_key(root) && !missing.contains(root));
        let changed_folders: Vec<_> = missing.symmetric_difference(&self.missing).collect();
        let mut listings = BTreeMap::new();
        let mut worktrees = Vec::with_capacity(clones.len());
        for (root, seen) in clones {
            if missing.contains(root) {
                let gone = format!("{} is missing", root.as_str());
                listings.insert(root.clone(), core::Listing::Unlisted(gone));
                continue;
            }
            let cached = self.clones.get(root);
            let resync = cached.is_some_and(|entry| {
                assert!(now >= entry.sent_at, "sweep time is monotonic");
                now.saturating_sub(entry.sent_at) >= SAFETY_RESYNC
            });
            if let Some(entry) = cached
                && !resync
                && entry.seen == *seen
                && watch.watched.contains(root)
                && !watch.all
                && !watch.dirty.contains(root)
                && changed_folders
                    .iter()
                    .all(|folder| root.below(folder).is_none())
            {
                listings.insert(root.clone(), core::Listing::Listed(entry.listed.clone()));
                continue;
            }
            let listed = match list(root) {
                Ok(listed) => listed,
                Err(why) => {
                    self.clones.remove(root);
                    let at = root.as_str();
                    troubles.say(format!("{at}: its worktrees are not listed: {why}"));
                    listings.insert(root.clone(), core::Listing::Unlisted(why));
                    continue;
                }
            };
            let changed = cached.is_none_or(|entry| entry.listed != listed || entry.seen != *seen);
            if changed || resync {
                worktrees.push((root.clone(), listed.clone(), seen.clone()));
                self.clones.insert(
                    root.clone(),
                    TrackedClone {
                        listed: listed.clone(),
                        seen: seen.clone(),
                        sent_at: now,
                    },
                );
            }
            listings.insert(root.clone(), core::Listing::Listed(listed));
        }
        assert_eq!(
            listings.len(),
            clones.len(),
            "every clone has a listing outcome"
        );
        assert!(worktrees.len() <= self.clones.len());
        assert!(self.clones.len() <= clones.len());
        self.missing.clone_from(missing);
        SweepResult {
            listings,
            worktrees,
        }
    }
}

#[derive(Default, PartialEq, Eq)]
struct WatchedFolders {
    bare: BTreeSet<PathBuf>,
    worktrees: BTreeMap<PathBuf, BTreeSet<Dir>>,
}

enum PathState {
    Watched,
    Failed(String),
}

#[derive(Debug, Default, PartialEq, Eq)]
struct WatchSync {
    all: bool,
    dirty: BTreeSet<Dir>,
    watched: BTreeSet<Dir>,
}

impl WatchSync {
    fn unwatched() -> WatchSync {
        WatchSync {
            all: true,
            ..WatchSync::default()
        }
    }
}

#[derive(Default)]
enum WorktreeWatches {
    #[default]
    Idle,
    Watching {
        placing: Placing,
        events: Arc<Mutex<WorktreeWord>>,
        folders: Arc<WatchedFolders>,
        desired: BTreeSet<PathBuf>,
        refused: Option<String>,
    },
}

fn fully_watched(
    clone_paths: &[(Dir, PathBuf, Option<PathBuf>)],
    paths: &BTreeMap<PathBuf, PathState>,
) -> BTreeSet<Dir> {
    assert!(clone_paths.len() <= PROJECTS_MAX);
    assert!(paths.len() <= WATCHED_PATHS_MAX);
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
            WorktreeWatches::Watching { placing, desired, .. }
                if desired.contains(path)
                    && matches!(placing.placed(), Placed::Stands(missed) if !missed.contains_key(path))
        )
    }

    fn sync<'a>(
        &mut self,
        clones: impl IntoIterator<Item = &'a Dir>,
        wake: &SyncSender<()>,
        troubles: &mut Troubles,
    ) -> WatchSync {
        let mut folders = WatchedFolders::default();
        let mut desired = BTreeSet::new();
        let mut clone_paths = Vec::new();
        let mut clones_seen = 0_usize;
        for root in clones {
            clones_seen += 1;
            assert!(
                clones_seen <= PROJECTS_MAX,
                "clones watched never exceed kept projects"
            );
            let root_path = Path::new(root.as_str());
            let git_dir_at = root_path.join(spot::clone_metadata(root_path).unwrap_or(BARE));
            let bare = match fs::canonicalize(&git_dir_at) {
                Ok(bare) => bare,
                Err(error) if error.kind() == ErrorKind::NotFound => continue,
                Err(error) => {
                    troubles.say(format!(
                        "{} is read on the sweep alone: {error}",
                        git_dir_at.display()
                    ));
                    continue;
                }
            };
            let worktrees_at = bare.join(WORKTREES_FOLDER);
            let worktrees = match fs::canonicalize(&worktrees_at) {
                Ok(worktrees) => Some(worktrees),
                Err(error) if error.kind() == ErrorKind::NotFound => None,
                Err(error) => {
                    troubles.say(format!(
                        "{} is read on the sweep alone: {error}",
                        worktrees_at.display()
                    ));
                    continue;
                }
            };
            folders.bare.insert(bare.clone());
            folders
                .worktrees
                .entry(worktrees.clone().unwrap_or(worktrees_at))
                .or_default()
                .insert(root.clone());
            desired.insert(bare.clone());
            if let Some(path) = &worktrees {
                desired.insert(path.clone());
            }
            clone_paths.push((root.clone(), bare, worktrees));
        }
        assert!(
            desired.len() <= WATCHED_PATHS_MAX,
            "at most bare and worktrees folders for each kept clone"
        );
        if desired.is_empty() {
            *self = WorktreeWatches::Idle;
            return WatchSync::default();
        }
        let mut now_refused = None;
        if let WorktreeWatches::Watching {
            placing,
            events,
            folders: active,
            desired: asked,
            refused,
        } = self
            && **active == folders
            && *asked == desired
        {
            match placing.placed() {
                Placed::NotYet => {
                    if let Some(why) = refused {
                        troubles.say(why.clone());
                    }
                    return WatchSync::unwatched();
                }
                Placed::Stands(missed) => {
                    let taken =
                        std::mem::take(&mut *events.lock().unwrap_or_else(PoisonError::into_inner));
                    let paths = path_states(&desired, missed);
                    if taken != WorktreeWord::Rescan && paths.keys().eq(desired.iter()) {
                        for state in paths.values() {
                            if let PathState::Failed(trouble) = state {
                                troubles.say(trouble.clone());
                            }
                        }
                        return WatchSync {
                            all: taken == WorktreeWord::All,
                            dirty: match taken {
                                WorktreeWord::Changed(roots) => roots,
                                _ => BTreeSet::new(),
                            },
                            watched: fully_watched(&clone_paths, &paths),
                        };
                    }
                }
                Placed::Refused(error) if watch::missing(error) => {}
                Placed::Refused(error) => {
                    let why = format!("worktrees are read on the sweep alone: {error}");
                    troubles.say(why.clone());
                    now_refused = Some(why);
                }
            }
        }
        *self = match WorktreeWatches::placed(folders, desired, wake, now_refused) {
            Ok(placed) => placed,
            Err(error) => {
                troubles.say(format!("worktrees are read on the sweep alone: {error}"));
                WorktreeWatches::Idle
            }
        };
        WatchSync::unwatched()
    }

    fn placed(
        folders: WatchedFolders,
        desired: BTreeSet<PathBuf>,
        wake: &SyncSender<()>,
        refused: Option<String>,
    ) -> io::Result<WorktreeWatches> {
        let events = Arc::new(Mutex::new(WorktreeWord::Quiet));
        let folders = Arc::new(folders);
        let take = {
            let (events, wake) = (Arc::clone(&events), wake.clone());
            move |word| {
                events
                    .lock()
                    .unwrap_or_else(PoisonError::into_inner)
                    .merge(word);
                match wake.try_send(()) {
                    Ok(()) | Err(TrySendError::Full(()) | TrySendError::Disconnected(())) => {}
                }
            }
        };
        let hears = {
            let (take, folders) = (take.clone(), Arc::clone(&folders));
            move |event: &notify::Result<Event>| {
                let word = worktree_word(event, &folders);
                if word != WorktreeWord::Quiet {
                    take(word);
                }
            }
        };
        let stands = move |placed: Placed<'_>| {
            if let Placed::Stands(missed) = placed
                && !missed.values().any(|error| watch::missing(error))
            {
                take(WorktreeWord::All);
            }
        };
        Ok(WorktreeWatches::Watching {
            placing: watch::shared()?.watch(desired.clone(), hears, stands)?,
            events,
            folders,
            desired,
            refused,
        })
    }
}

fn path_states(desired: &BTreeSet<PathBuf>, missed: &Missed) -> BTreeMap<PathBuf, PathState> {
    let paths: BTreeMap<PathBuf, PathState> = desired
        .iter()
        .filter_map(|path| {
            let state = match missed.get(path) {
                None => PathState::Watched,
                Some(error) if watch::missing(error) => return None,
                Some(error) => {
                    let why = format!("{} is read on the sweep alone: {error}", path.display());
                    PathState::Failed(why)
                }
            };
            Some((path.clone(), state))
        })
        .collect();
    assert!(
        paths.len() <= WATCHED_PATHS_MAX,
        "watched and unwatched folders stay within bound"
    );
    paths
}

#[derive(Debug, Default, PartialEq, Eq)]
enum WorktreeWord {
    #[default]
    Quiet,
    Changed(BTreeSet<Dir>),
    All,
    Rescan,
}

impl WorktreeWord {
    fn merge(&mut self, next: Self) {
        assert_ne!(next, Self::Quiet);
        match (&mut *self, next) {
            (Self::Rescan, _) => {}
            (_, Self::Rescan) => *self = Self::Rescan,
            (Self::All, _) => {}
            (Self::Changed(dirty), Self::Changed(roots)) => {
                dirty.extend(roots);
                assert!(
                    dirty.len() <= PROJECTS_MAX,
                    "one watcher covers only kept clones"
                );
            }
            (_, word) => *self = word,
        }
    }
}

fn worktree_word(event: &notify::Result<Event>, folders: &WatchedFolders) -> WorktreeWord {
    let Ok(event) = event else {
        return WorktreeWord::Rescan;
    };
    if event.need_rescan() || event.paths.len() > WATCHED_PATHS_MAX {
        return WorktreeWord::Rescan;
    }
    if event.paths.is_empty() {
        return WorktreeWord::All;
    }
    if matches!(
        event.kind,
        EventKind::Access(_) | EventKind::Modify(ModifyKind::Data(_) | ModifyKind::Metadata(_))
    ) {
        return WorktreeWord::Quiet;
    }
    let structural = matches!(
        event.kind,
        EventKind::Create(_) | EventKind::Remove(_) | EventKind::Modify(ModifyKind::Name(_))
    );
    let mut dirty = BTreeSet::new();
    for path in &event.paths {
        if folders.worktrees.contains_key(path) || (structural && folders.bare.contains(path)) {
            return WorktreeWord::Rescan;
        }
        if let Some(roots) = path
            .parent()
            .and_then(|parent| folders.worktrees.get(parent))
        {
            dirty.extend(roots.iter().cloned());
        }
    }
    assert!(dirty.len() <= PROJECTS_MAX);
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

    fn made_and_heard(what: &str, folder: &Path, woken: &Receiver<()>) {
        fs::create_dir(folder).unwrap();
        lune_waits::eventually_told(what, || watch::make_again(folder), || woken.try_recv().ok());
    }

    fn stood(
        watches: &mut WorktreeWatches,
        roots: &[&Dir],
        wake: &SyncSender<()>,
        troubles: &mut Troubles,
    ) -> WatchSync {
        lune_waits::eventually("the watch stands", || {
            let synced = watches.sync(roots.iter().copied(), wake, troubles);
            (!synced.watched.is_empty()).then_some(synced)
        })
    }

    fn settled(
        within: &Path,
        watches: &mut WorktreeWatches,
        roots: &[&Dir],
        wake: &SyncSender<()>,
        woken: &Receiver<()>,
        troubles: &mut Troubles,
    ) {
        use lune_waits::{QUIET, Span};

        watch::told_so_far(within);
        lune_waits::eventually("the watch settles", || {
            let quiet =
                lune_waits::seen_within(const { Span::of(QUIET) }, || woken.try_recv().ok())
                    .is_none();
            let synced = watches.sync(roots.iter().copied(), wake, troubles);
            let stands = !synced.watched.is_empty();
            (quiet && stands && !synced.all && synced.dirty.is_empty()).then_some(())
        });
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
            bare: BTreeSet::from([bare.clone(), other_bare]),
            worktrees: BTreeMap::from([
                (worktrees.clone(), BTreeSet::from([root.clone()])),
                (other_worktrees, BTreeSet::from([other])),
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

        let scratch = tempfile::tempdir().unwrap();
        let clone = fs::canonicalize(scratch.path()).unwrap().join("lune");
        let bare = clone.join(BARE);
        fs::create_dir_all(&bare).unwrap();
        let root = dir(clone.to_str().unwrap());
        let (wake, woken) = mpsc::sync_channel(1);
        let mut watches = WorktreeWatches::default();
        let mut troubles = Troubles::default();
        let settles = || {
            watch::told_so_far(scratch.path());
            lune_waits::goes_quiet("the watch goes quiet", || woken.try_recv().ok());
        };
        let first = stood(&mut watches, &[&root], &wake, &mut troubles);
        assert!(first.all);
        assert!(first.watched.contains(&root));
        settled(
            scratch.path(),
            &mut watches,
            &[&root],
            &wake,
            &woken,
            &mut troubles,
        );

        let worktrees = bare.join(WORKTREES_FOLDER);
        made_and_heard("creating worktrees wakes the watch", &worktrees, &woken);
        let rebuilt = stood(&mut watches, &[&root], &wake, &mut troubles);
        assert!(rebuilt.all);
        assert!(rebuilt.watched.contains(&root));
        assert!(watches.is_watching(&worktrees));
        settled(
            scratch.path(),
            &mut watches,
            &[&root],
            &wake,
            &woken,
            &mut troubles,
        );

        let feat = worktrees.join("feat");
        made_and_heard("adding a worktree wakes the watch", &feat, &woken);
        settles();
        let added = watches.sync([&root], &wake, &mut troubles);
        assert!(!added.all);
        assert_eq!(added.dirty, BTreeSet::from([root.clone()]));
        fs::write(feat.join("index"), "staged").unwrap();
        lune_waits::never("an edit inside a worktree does not wake the watch", || {
            woken.try_recv().ok()
        });
        fs::remove_dir_all(&feat).unwrap();
        lune_waits::eventually_told(
            "removing a worktree wakes the watch",
            || {
                fs::create_dir(&feat).unwrap();
                fs::remove_dir(&feat).unwrap();
            },
            || woken.try_recv().ok(),
        );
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
        let settles = || {
            watch::told_so_far(scratch.path());
            lune_waits::goes_quiet("the watch goes quiet", || woken.try_recv().ok());
        };

        let initial = stood(&mut watches, &[&alpha, &beta], &wake, &mut troubles);
        assert_eq!(
            initial.watched,
            BTreeSet::from([alpha.clone(), beta.clone()])
        );
        settled(
            scratch.path(),
            &mut watches,
            &[&alpha, &beta],
            &wake,
            &woken,
            &mut troubles,
        );

        let idle = watches.sync([&alpha, &beta], &wake, &mut troubles);
        assert!(!idle.all);
        assert!(idle.dirty.is_empty());
        assert_eq!(idle.watched, BTreeSet::from([alpha.clone(), beta.clone()]));

        let feat = first_worktrees.join("feat");
        made_and_heard("adding a worktree in alpha wakes the watch", &feat, &woken);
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

    #[test]
    fn changes_accumulate_until_a_full_scan_or_rebuild_supersedes_them() {
        let alpha = dir("/w/alpha");
        let beta = dir("/w/beta");
        let changed = |root| WorktreeWord::Changed(BTreeSet::from([root]));
        let mut pending = WorktreeWord::Quiet;
        pending.merge(changed(alpha.clone()));
        pending.merge(changed(beta.clone()));
        assert_eq!(
            pending,
            WorktreeWord::Changed(BTreeSet::from([alpha.clone(), beta.clone()]))
        );
        pending.merge(WorktreeWord::All);
        pending.merge(changed(alpha));
        assert_eq!(pending, WorktreeWord::All);
        pending.merge(WorktreeWord::Rescan);
        pending.merge(WorktreeWord::All);
        pending.merge(changed(beta));
        assert_eq!(std::mem::take(&mut pending), WorktreeWord::Rescan);
        assert_eq!(pending, WorktreeWord::Quiet);
    }

    #[test]
    fn a_shared_watch_tracks_all_current_roots_even_when_paths_stay_the_same() {
        use std::os::unix::fs::symlink;

        let scratch = tempfile::tempdir().unwrap();
        let base = fs::canonicalize(scratch.path()).unwrap();
        let worktrees = base.join(BARE).join(WORKTREES_FOLDER);
        fs::create_dir_all(&worktrees).unwrap();
        let alias = base.join("alias");
        symlink(&base, &alias).unwrap();
        let alpha = dir(base.to_str().unwrap());
        let beta = dir(alias.to_str().unwrap());
        let (wake, woken) = std::sync::mpsc::sync_channel(1);
        let mut watches = WorktreeWatches::default();
        let mut troubles = Troubles::default();
        assert!(watches.sync([&alpha, &beta], &wake, &mut troubles).all);
        settled(
            scratch.path(),
            &mut watches,
            &[&alpha, &beta],
            &wake,
            &woken,
            &mut troubles,
        );
        made_and_heard("both roots share a watch", &worktrees.join("first"), &woken);
        let both = watches.sync([&alpha, &beta], &wake, &mut troubles);
        assert_eq!(both.dirty, BTreeSet::from([alpha.clone(), beta]));
        assert!(watches.sync([&alpha], &wake, &mut troubles).all);
        settled(
            scratch.path(),
            &mut watches,
            &[&alpha],
            &wake,
            &woken,
            &mut troubles,
        );
        let second = worktrees.join("second");
        fs::create_dir(&second).unwrap();
        lune_waits::eventually_told(
            "the remaining root hears changes",
            || watch::make_again(&second),
            || {
                let changed = watches.sync([&alpha], &wake, &mut troubles);
                (changed.dirty == BTreeSet::from([alpha.clone()])).then_some(())
            },
        );
    }

    #[test]
    fn a_failed_listing_is_retried_on_the_next_quiet_sweep() {
        let alpha = dir("/w/alpha");
        let clones = BTreeMap::from([(alpha.clone(), BTreeSet::new())]);
        let mut cache = CloneCache::default();
        let mut troubles = Troubles::default();
        let watch = WatchSync {
            watched: BTreeSet::from([alpha.clone()]),
            ..WatchSync::default()
        };
        let mut sweep = |seconds, result: Result<Listed, String>| {
            cache.sweep(
                &clones,
                &BTreeSet::new(),
                &watch,
                Duration::from_secs(seconds),
                &mut troubles,
                |_| result.clone(),
            )
        };
        let failed = sweep(0, Err("timed out".to_owned()));
        assert_eq!(failed.worktrees, Vec::new());
        assert_eq!(
            failed.listings[&alpha],
            core::Listing::Unlisted("timed out".to_owned())
        );
        let recovered = sweep(2, Ok(listed(&["main"])));
        assert_eq!(
            recovered.worktrees,
            vec![(alpha, listed(&["main"]), BTreeSet::new())]
        );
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
        let with_new_worktree = listed(&["main", "feat"]);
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
                Ok(with_new_worktree.clone())
            },
        );
        assert_eq!(scanned, vec![alpha.clone()]);
        assert_eq!(
            seen_changed.worktrees,
            vec![(alpha.clone(), with_new_worktree.clone(), seen_two.clone())]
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
            SAFETY_RESYNC,
            &mut troubles,
            |root| {
                scanned.push(root.clone());
                Ok(main.clone())
            },
        );
        assert_eq!(scanned, vec![alpha.clone(), beta.clone()]);
        assert_eq!(
            on_safety_resync.worktrees,
            vec![
                (alpha.clone(), main.clone(), BTreeSet::new()),
                (beta.clone(), main.clone(), BTreeSet::new())
            ]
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
        assert_eq!(scanned, Vec::new());
        assert_eq!(after_resync.worktrees, Vec::new());
    }
}

use std::collections::{BTreeMap, BTreeSet};
use std::fmt::{self, Debug};
use std::fs;
use std::io::{self, ErrorKind};
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{Duration, SystemTime};

use lune_domain::projects::{ProjectId, ViewId};
use serde::{Deserialize, Serialize};

use crate::state;

#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[serde(into = "String", try_from = "String")]
pub enum Session {
    Project(ProjectId),
}

const PROJECT_PREFIX: &str = "project-";

pub trait Mark: Copy + Ord + Debug {
    fn name(self) -> String;
    fn read(name: &str) -> Option<Self>;
}

fn of_file<M: Mark>(name: &str) -> Option<M> {
    M::read(name.split_once('.').map_or(name, |(mark, _)| mark))
}

impl Mark for Session {
    fn name(self) -> String {
        match self {
            Session::Project(project) => format!("{PROJECT_PREFIX}{project}"),
        }
    }

    fn read(name: &str) -> Option<Self> {
        let session = Session::Project(name.strip_prefix(PROJECT_PREFIX)?.parse().ok()?);
        (session.name() == name).then_some(session)
    }
}

impl From<Session> for String {
    fn from(session: Session) -> Self {
        session.name()
    }
}

impl TryFrom<String> for Session {
    type Error = String;

    fn try_from(name: String) -> Result<Self, Self::Error> {
        Session::read(&name).ok_or_else(|| format!("no session is named {name:?}"))
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[serde(into = "String", try_from = "String")]
pub struct Key {
    pub session: Session,
    pub view: ViewId,
}

impl Mark for Key {
    fn name(self) -> String {
        format!("{}-{}", self.session.name(), self.view)
    }

    fn read(name: &str) -> Option<Self> {
        let (session, view) = name.rsplit_once('-')?;
        let key = Key {
            session: Session::read(session)?,
            view: view.parse().ok()?,
        };
        (key.name() == name).then_some(key)
    }
}

impl From<Key> for String {
    fn from(key: Key) -> Self {
        key.name()
    }
}

impl TryFrom<String> for Key {
    type Error = String;

    fn try_from(name: String) -> Result<Self, Self::Error> {
        Key::read(&name).ok_or_else(|| format!("no view is named {name:?}"))
    }
}

fn swept_of_old_names<M: Mark>(dir: &Path) {
    let Ok(entries) = fs::read_dir(dir) else {
        return;
    };
    for entry in entries.flatten() {
        if entry.file_name().to_str().and_then(of_file::<M>).is_none() {
            let _ = fs::remove_file(entry.path());
        }
    }
}

fn nanos(at: SystemTime) -> Option<u64> {
    u64::try_from(at.duration_since(SystemTime::UNIX_EPOCH).ok()?.as_nanos()).ok()
}

pub fn moment(nanos: u64) -> SystemTime {
    SystemTime::UNIX_EPOCH + Duration::from_nanos(nanos)
}

#[derive(Debug)]
pub enum Lost {
    Io(PathBuf, io::Error),
    Moment(PathBuf),
}

impl fmt::Display for Lost {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Lost::Io(path, error) => write!(f, "{}: {error}", path.display()),
            Lost::Moment(dir) => {
                write!(
                    f,
                    "{}: a moment from before 1970 or after 2554",
                    dir.display()
                )
            }
        }
    }
}

impl std::error::Error for Lost {
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        match self {
            Lost::Io(_, error) => Some(error),
            Lost::Moment(_) => None,
        }
    }
}

enum Backing<M> {
    Through {
        dir: PathBuf,
        unfinished: String,
        leftovers: BTreeSet<M>,
    },
    Lost(Lost),
}

pub struct Marks<M> {
    moments: BTreeMap<M, SystemTime>,
    kept_revision: u64,
}

impl<M> Default for Marks<M> {
    fn default() -> Self {
        Marks {
            moments: BTreeMap::new(),
            kept_revision: 0,
        }
    }
}

impl<M: Mark> Marks<M> {
    pub fn get(&self, mark: M) -> Option<SystemTime> {
        self.moments.get(&mark).copied()
    }

    pub fn kept(&self) -> impl Iterator<Item = M> + '_ {
        self.moments.keys().copied()
    }

    pub fn kept_revision(&self) -> u64 {
        self.kept_revision
    }

    fn kept_changed(&mut self) {
        self.kept_revision = self
            .kept_revision
            .checked_add(1)
            .expect("a ledger's kept revision does not run out");
    }

    pub fn set(&mut self, mark: M, moment: Option<SystemTime>) {
        let kept_changed = match moment {
            Some(moment) => self.moments.insert(mark, moment).is_none(),
            None => self.moments.remove(&mark).is_some(),
        };
        if kept_changed {
            self.kept_changed();
        }
    }

    pub fn forget(&mut self, gone: &BTreeSet<M>) {
        for mark in gone {
            if self.moments.contains_key(mark) {
                self.set(*mark, None);
            }
        }
        assert!(
            self.kept().all(|mark| !gone.contains(&mark)),
            "a ledger keeps no mark it forgot"
        );
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Change<M> {
    Moment(M, SystemTime),
    Invalid(M),
    Removed(M),
    Leftover { mark: M, present: bool },
}

impl<M: Copy> Change<M> {
    fn mark(&self) -> M {
        match *self {
            Change::Moment(mark, _)
            | Change::Invalid(mark)
            | Change::Removed(mark)
            | Change::Leftover { mark, .. } => mark,
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Update<M> {
    Delta {
        observed: u64,
        changes: Vec<Change<M>>,
    },
    Snapshot {
        observed: u64,
        moments: BTreeMap<M, SystemTime>,
        leftovers: BTreeSet<M>,
    },
}

pub fn read_path<M: Mark>(path: &Path) -> Option<Change<M>> {
    let name = path.file_name()?.to_str()?;
    if let Some(mark) = M::read(name) {
        return match fs::read_to_string(path) {
            Ok(contents) => match contents.trim_end().parse() {
                Ok(nanos) => Some(Change::Moment(mark, moment(nanos))),
                Err(_) => Some(Change::Invalid(mark)),
            },
            Err(error) if error.kind() == ErrorKind::NotFound => Some(Change::Removed(mark)),
            Err(_) => Some(Change::Invalid(mark)),
        };
    }
    let mark = of_file::<M>(name)?;
    Some(Change::Leftover {
        mark,
        present: path.exists(),
    })
}

pub fn scan<M: Mark>(dir: &Path) -> Option<(BTreeMap<M, SystemTime>, BTreeSet<M>)> {
    let entries = fs::read_dir(dir).ok()?;
    let mut moments = BTreeMap::new();
    let mut leftovers = BTreeSet::new();
    for entry in entries.flatten() {
        let name = entry.file_name();
        let Some(name) = name.to_str() else {
            continue;
        };
        let kept = M::read(name).and_then(|mark| {
            let nanos = fs::read_to_string(entry.path())
                .ok()?
                .trim_end()
                .parse()
                .ok()?;
            Some((mark, moment(nanos)))
        });
        match kept {
            Some((mark, moment)) => {
                moments.insert(mark, moment);
            }
            None => leftovers.extend(of_file::<M>(name)),
        }
    }
    Some((moments, leftovers))
}

pub struct Ledger<M> {
    marks: Marks<M>,
    backing: Backing<M>,
    write_gen: Arc<AtomicU64>,
    local_writes: BTreeMap<M, u64>,
}

impl<M: Mark> Ledger<M> {
    pub fn within(dir: PathBuf) -> Self {
        let backing = match fs::create_dir_all(&dir) {
            Ok(()) => {
                swept_of_old_names::<M>(&dir);
                Backing::Through {
                    dir,
                    unfinished: state::unfinished(),
                    leftovers: BTreeSet::new(),
                }
            }
            Err(error) => Backing::Lost(Lost::Io(dir, error)),
        };
        let mut ledger = Ledger {
            marks: Marks::default(),
            backing,
            write_gen: Arc::new(AtomicU64::new(0)),
            local_writes: BTreeMap::new(),
        };
        ledger.reload();
        ledger
    }

    pub fn dir(&self) -> Option<&Path> {
        match &self.backing {
            Backing::Through { dir, .. } => Some(dir),
            Backing::Lost(_) => None,
        }
    }

    pub fn write_gen(&self) -> Arc<AtomicU64> {
        Arc::clone(&self.write_gen)
    }

    pub fn lost(&self) -> Option<&Lost> {
        match &self.backing {
            Backing::Lost(why) => Some(why),
            Backing::Through { .. } => None,
        }
    }

    pub fn get(&self, mark: M) -> Option<SystemTime> {
        self.marks.get(mark)
    }

    pub fn kept(&self) -> impl Iterator<Item = M> + '_ {
        let leftovers = match &self.backing {
            Backing::Through { leftovers, .. } => Some(leftovers.iter().copied()),
            Backing::Lost(_) => None,
        };
        self.marks.kept().chain(leftovers.into_iter().flatten())
    }

    pub fn kept_revision(&self) -> u64 {
        self.marks.kept_revision()
    }

    fn record_local_write(&mut self, mark: M) {
        let generation = self.write_gen.fetch_add(1, Ordering::AcqRel) + 1;
        self.local_writes.insert(mark, generation);
    }

    pub fn set(&mut self, mark: M, moment: Option<SystemTime>) -> bool {
        let mut lost = false;
        let mut wrote = false;
        if let Backing::Through {
            dir,
            unfinished,
            leftovers,
        } = &self.backing
        {
            match write(dir, unfinished, mark, moment) {
                Ok(()) => wrote = true,
                Err(why) => {
                    let had_leftovers = !leftovers.is_empty();
                    self.backing = Backing::Lost(why);
                    self.local_writes.clear();
                    if had_leftovers {
                        self.marks.kept_changed();
                    }
                    lost = true;
                }
            }
        }
        self.marks.set(mark, moment);
        if wrote {
            self.record_local_write(mark);
        }
        lost
    }

    pub fn apply(&mut self, update: Update<M>) -> bool {
        let Backing::Through { leftovers, .. } = &mut self.backing else {
            return false;
        };
        match update {
            Update::Delta { observed, changes } => {
                self.local_writes
                    .retain(|_, written_at| *written_at > observed);
                let mut changed = false;
                for change in changes {
                    let mark = change.mark();
                    if self.local_writes.contains_key(&mark) {
                        continue;
                    }
                    let was_kept =
                        self.marks.moments.contains_key(&mark) || leftovers.contains(&mark);
                    match change {
                        Change::Moment(mark, at) => {
                            if self.marks.moments.insert(mark, at) != Some(at) {
                                changed = true;
                            }
                            leftovers.remove(&mark);
                        }
                        Change::Invalid(mark) => {
                            if self.marks.moments.remove(&mark).is_some() {
                                changed = true;
                            }
                            leftovers.insert(mark);
                        }
                        Change::Removed(mark) => {
                            if self.marks.moments.remove(&mark).is_some() {
                                changed = true;
                            }
                            leftovers.remove(&mark);
                        }
                        Change::Leftover { mark, present } => {
                            if present {
                                leftovers.insert(mark);
                            } else {
                                leftovers.remove(&mark);
                            }
                        }
                    }
                    let is_kept =
                        self.marks.moments.contains_key(&mark) || leftovers.contains(&mark);
                    if was_kept != is_kept {
                        self.marks.kept_changed();
                    }
                }
                changed
            }
            Update::Snapshot {
                observed,
                mut moments,
                leftovers: mut next_leftovers,
            } => {
                self.local_writes
                    .retain(|_, written_at| *written_at > observed);
                for &mark in self.local_writes.keys() {
                    match self.marks.moments.get(&mark).copied() {
                        Some(at) => {
                            moments.insert(mark, at);
                        }
                        None => {
                            moments.remove(&mark);
                        }
                    }
                    if leftovers.contains(&mark) {
                        next_leftovers.insert(mark);
                    } else {
                        next_leftovers.remove(&mark);
                    }
                }
                let kept_same = self
                    .marks
                    .moments
                    .keys()
                    .chain(leftovers.iter())
                    .copied()
                    .eq(moments.keys().chain(&next_leftovers).copied());
                if !kept_same {
                    self.marks.kept_changed();
                }
                *leftovers = next_leftovers;
                if moments == self.marks.moments {
                    return false;
                }
                self.marks.moments = moments;
                true
            }
        }
    }

    pub fn reload(&mut self) -> bool {
        let observed = self.write_gen.load(Ordering::Acquire);
        let Backing::Through { dir, .. } = &self.backing else {
            return false;
        };
        let Some((moments, leftovers)) = scan(dir) else {
            return false;
        };
        self.apply(Update::Snapshot {
            observed,
            moments,
            leftovers,
        })
    }

    pub fn forget(&mut self, gone: &BTreeSet<M>) -> bool {
        if gone.is_empty() {
            return false;
        }
        let mut lost = false;
        for mark in gone {
            if self.marks.moments.contains_key(mark) {
                lost |= self.set(*mark, None);
            }
        }
        if let Backing::Through { leftovers, .. } = &mut self.backing {
            let before = leftovers.len();
            leftovers.retain(|mark| !gone.contains(mark));
            if leftovers.len() < before {
                self.marks.kept_changed();
            }
        }
        assert!(
            self.kept().all(|mark| !gone.contains(&mark)),
            "a ledger keeps no mark it forgot"
        );
        let Backing::Through { dir, .. } = &self.backing else {
            return lost;
        };
        let Ok(entries) = fs::read_dir(dir) else {
            return lost;
        };
        for entry in entries.flatten() {
            let name = entry.file_name();
            let Some(name) = name.to_str() else {
                continue;
            };
            if of_file::<M>(name).is_some_and(|mark| gone.contains(&mark)) {
                let _ = fs::remove_file(entry.path());
            }
        }
        let generation = self.write_gen.fetch_add(1, Ordering::AcqRel) + 1;
        for &mark in gone {
            self.local_writes.insert(mark, generation);
        }
        lost
    }
}

fn write<M: Mark>(
    dir: &Path,
    unfinished: &str,
    mark: M,
    moment: Option<SystemTime>,
) -> Result<(), Lost> {
    let name = mark.name();
    assert_eq!(
        of_file(&name),
        Some(mark),
        "a ledger opening never sweeps a mark's file"
    );
    let file = dir.join(&name);
    let kept = match moment {
        Some(moment) => {
            let nanos = nanos(moment).ok_or_else(|| Lost::Moment(dir.to_owned()))?;
            let unfinished = format!("{name}.{unfinished}");
            let swept = of_file(&unfinished);
            assert_eq!(
                swept,
                Some(mark),
                "a ledger opening never sweeps a file half written"
            );
            let unfinished = dir.join(unfinished);
            fs::write(&unfinished, format!("{nanos}\n"))
                .and_then(|()| fs::rename(&unfinished, &file))
        }
        None => fs::remove_file(&file).or_else(|error| match error.kind() {
            ErrorKind::NotFound => Ok(()),
            _ => Err(error),
        }),
    };
    kept.map_err(|error| Lost::Io(file, error))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn at(secs: u64) -> SystemTime {
        SystemTime::UNIX_EPOCH + Duration::from_secs(secs)
    }

    fn session(project: u64) -> Session {
        Session::Project(ProjectId::of(project).unwrap())
    }

    fn key(project: u64, view: u64) -> Key {
        Key {
            session: session(project),
            view: ViewId::of(view).unwrap(),
        }
    }

    fn keys(ledger: &Ledger<Key>) -> Vec<Key> {
        ledger.marks.moments.keys().copied().collect()
    }

    #[test]
    fn a_moment_one_lune_keeps_is_read_by_every_other_and_the_next() {
        let scratch = tempfile::tempdir().unwrap();
        let dir = scratch.path().join("seen");
        let mut here = Ledger::within(dir.clone());
        let mut there = Ledger::within(dir.clone());
        let precise = at(100) + Duration::from_nanos(123_456_789);

        here.set(key(10, 3), Some(precise));
        here.set(key(20, u64::MAX), Some(at(7)));
        assert!(there.reload());
        let both = (there.get(key(10, 3)), there.get(key(20, u64::MAX)));
        assert_eq!(both, (Some(precise), Some(at(7))));
        assert_eq!(Ledger::within(dir.clone()).get(key(10, 3)), Some(precise));

        there.set(key(10, 3), None);
        here.set(key(10, 3), None);
        assert!(!here.reload());
        assert_eq!(
            (here.get(key(10, 3)), here.get(key(20, u64::MAX))),
            (None, Some(at(7)))
        );
        assert!(here.lost().is_none(), "{:?}", here.lost());
        assert!(there.lost().is_none(), "{:?}", there.lost());
    }

    #[test]
    fn only_a_view_s_file_that_reads_as_a_moment_is_one() {
        let scratch = tempfile::tempdir().unwrap();
        let mut ledger = Ledger::within(scratch.path().to_owned());
        ledger.set(key(10, 1), Some(at(5)));
        let name = |view| key(10, view).name();
        let other = |name: String| fs::write(scratch.path().join(name), "5").unwrap();
        fs::write(scratch.path().join(name(2)), "\n").unwrap();
        other(format!("{}.{}", name(3), state::unfinished()));
        other("4".to_owned());
        other(format!("+{}", name(5)));
        other(format!("0{}", name(6)));
        other(format!("{PROJECT_PREFIX}{}-7", nanos(at(10)).unwrap()));
        other(format!("{}-8", session(10).name()));
        ledger.reload();
        assert_eq!(keys(&ledger), [key(10, 1)]);
    }

    #[test]
    fn files_of_an_old_name_are_swept_when_a_ledger_opens() {
        let scratch = tempfile::tempdir().unwrap();
        let file = |name: String| scratch.path().join(name);
        let old = file(format!("{}-1-3", nanos(at(10)).unwrap()));
        let own = file(format!("own-{}-1-3", nanos(at(10)).unwrap()));
        let half = file(format!("own-10-1-3.{}", state::unfinished()));
        let by_mux_id = file(format!("{}-3", session(10).name()));
        let half_by_mux_id = file(format!("{}-3.{}", session(10).name(), state::unfinished()));
        let writing = file(format!("{}.{}", key(10, 2).name(), state::unfinished()));
        let swept = [&old, &own, &half, &by_mux_id, &half_by_mux_id];
        for file in swept.into_iter().chain([&writing]) {
            fs::write(file, "5").unwrap();
        }
        let mut ledger = Ledger::within(scratch.path().to_owned());
        ledger.set(key(10, 1), Some(at(5)));
        assert_eq!(swept.map(|file| file.exists()), [false; 5]);
        assert!(writing.exists());
        assert_eq!(
            Ledger::within(scratch.path().to_owned()).get(key(10, 1)),
            Some(at(5))
        );
        assert_eq!(
            Session::read(&format!("{}-1", nanos(at(10)).unwrap())),
            None
        );
    }

    #[test]
    fn a_project_s_views_are_named_for_its_id() {
        let project = session(0x2a);
        assert_eq!(project.name(), "project-000000000000002a");
        assert_eq!(Session::read("project-000000000000002a"), Some(project));
        assert_eq!(Session::read("project-2a"), None);
    }

    #[test]
    fn a_view_is_named_for_its_project_s_id_and_its_own() {
        let name = "project-000000000000002a-00000000000000ff";
        assert_eq!(key(0x2a, 0xff).name(), name);
        assert_eq!(Key::read(name), Some(key(0x2a, 0xff)));
        assert_eq!(Key::read("project-000000000000002a-255"), None);
        assert_eq!(Key::read("project-000000000000002a-0000000000000000"), None);
    }

    #[test]
    fn two_lunes_writing_one_view_at_once_both_go_on_sharing() {
        let scratch = tempfile::tempdir().unwrap();
        let start = std::sync::Arc::new(std::sync::Barrier::new(2));
        let writers: Vec<_> = (0..2)
            .map(|_| {
                let (dir, start) = (scratch.path().to_owned(), start.clone());
                std::thread::spawn(move || {
                    let mut ledger = Ledger::within(dir);
                    start.wait();
                    for nth in 0..2000 {
                        ledger.set(key(10, 3), Some(at(nth)));
                    }
                    ledger
                })
            })
            .collect();
        for writer in writers {
            let mut ledger = writer.join().unwrap();
            assert!(ledger.lost().is_none());
            ledger.set(key(10, 4), Some(at(1)));
            assert_eq!(
                Ledger::within(scratch.path().to_owned()).get(key(10, 4)),
                Some(at(1))
            );
        }
    }

    #[test]
    fn a_project_s_ledger_sweeps_the_files_of_its_views() {
        let scratch = tempfile::tempdir().unwrap();
        let file = |name: String| scratch.path().join(name);
        let (view, project) = (file(key(10, 1).name()), file(session(20).name()));
        let half = file(format!("{}.{}", key(10, 2).name(), state::unfinished()));
        for file in [&view, &project, &half] {
            fs::write(file, "5\n").unwrap();
        }
        let ledger: Ledger<Session> = Ledger::within(scratch.path().to_owned());
        assert_eq!(
            [&view, &project, &half].map(|file| file.exists()),
            [false, true, false]
        );
        assert_eq!(ledger.kept().collect::<Vec<_>>(), [session(20)]);
        assert_eq!(ledger.get(session(20)), Some(moment(5)));
    }

    #[test]
    fn a_view_forgotten_takes_its_moments_and_leaves_the_rest() {
        let scratch = tempfile::tempdir().unwrap();
        let mut here = Ledger::within(scratch.path().to_owned());
        let (gone, sibling, other) = (key(10, 1), key(10, 2), key(20, 1));
        for key in [gone, sibling, other] {
            here.set(key, Some(at(5)));
        }
        let left = [gone, sibling].map(|key| {
            scratch
                .path()
                .join(format!("{}.{}", key.name(), state::unfinished()))
        });
        for file in &left {
            fs::write(file, "5").unwrap();
        }
        here.forget(&BTreeSet::from([gone]));
        for ledger in [&here, &Ledger::within(scratch.path().to_owned())] {
            assert_eq!(keys(ledger), [sibling, other]);
        }
        assert_eq!(left.map(|file| file.exists()), [false, true]);
    }

    #[test]
    fn a_view_only_leftovers_are_named_for_is_one_to_forget() {
        let scratch = tempfile::tempdir().unwrap();
        let mut ledger = Ledger::within(scratch.path().to_owned());
        let half = format!("{}.{}", key(30, 1).name(), state::unfinished());
        let [half, empty] = [half, key(40, 1).name()].map(|name| scratch.path().join(name));
        fs::write(&half, "5").unwrap();
        fs::write(&empty, "").unwrap();
        ledger.reload();
        let gone = BTreeSet::from([key(30, 1), key(40, 1)]);
        assert_eq!(ledger.kept().collect::<BTreeSet<_>>(), gone);
        ledger.forget(&gone);
        assert_eq!(
            (half.exists(), empty.exists(), ledger.kept().count()),
            (false, false, 0)
        );
    }

    #[test]
    fn a_folder_that_fails_keeps_the_moments_here() {
        let scratch = tempfile::tempdir().unwrap();
        let file = scratch.path().join("not a folder");
        fs::write(&file, "").unwrap();
        let dir = file.join("seen");
        let mut ledger = Ledger::within(dir.clone());
        assert!(
            matches!(ledger.lost(), Some(Lost::Io(path, _)) if path == &dir),
            "{:?}",
            ledger.lost()
        );
        assert!(ledger.lost().and_then(std::error::Error::source).is_some());
        ledger.set(key(10, 1), Some(at(5)));
        assert_eq!(ledger.get(key(10, 1)), Some(at(5)));
    }

    #[test]
    fn a_moment_the_folder_cannot_spell_keeps_the_moments_here() {
        let scratch = tempfile::tempdir().unwrap();
        let mut ledger = Ledger::within(scratch.path().to_owned());
        ledger.set(key(10, 1), Some(at(5)));
        let before = SystemTime::UNIX_EPOCH - Duration::from_secs(1);
        ledger.set(key(10, 1), Some(before));
        assert!(
            matches!(ledger.lost(), Some(Lost::Moment(path)) if path == scratch.path()),
            "{:?}",
            ledger.lost()
        );
        assert!(ledger.lost().and_then(std::error::Error::source).is_none());
        assert_eq!(ledger.get(key(10, 1)), Some(before));
        assert_eq!(
            Ledger::within(scratch.path().to_owned()).get(key(10, 1)),
            Some(at(5))
        );
    }

    #[test]
    fn losing_a_ledger_with_leftovers_advances_its_kept_revision() {
        let scratch = tempfile::tempdir().unwrap();
        let mut ledger = Ledger::within(scratch.path().to_owned());
        ledger.set(key(10, 1), Some(at(5)));
        let half = scratch
            .path()
            .join(format!("{}.{}", key(30, 1).name(), state::unfinished()));
        fs::write(&half, "5").unwrap();
        ledger.reload();
        assert_eq!(
            ledger.kept().collect::<BTreeSet<_>>(),
            BTreeSet::from([key(10, 1), key(30, 1)])
        );
        let revision = ledger.kept_revision();

        let before = SystemTime::UNIX_EPOCH - Duration::from_secs(1);
        assert!(ledger.set(key(10, 1), Some(before)));
        assert_eq!(
            ledger.kept().collect::<BTreeSet<_>>(),
            BTreeSet::from([key(10, 1)])
        );
        assert!(
            ledger.kept_revision() > revision,
            "dropping leftovers when a ledger is lost advances kept_revision"
        );
    }

    #[test]
    fn incremental_path_updates_match_full_reload_for_upserts_deletions_leftovers_and_invalid_files()
     {
        let scratch = tempfile::tempdir().unwrap();
        let dir = scratch.path().join("seen");
        let mut incremental = Ledger::within(dir.clone());
        let mut full = Ledger::within(dir.clone());
        let mut writer = Ledger::within(dir.clone());

        let one = key(10, 1);
        let two = key(10, 2);
        let three = key(10, 3);
        let one_path = dir.join(one.name());
        let two_path = dir.join(two.name());
        let three_half = dir.join(format!("{}.{}", three.name(), state::unfinished()));

        writer.set(one, Some(at(10)));
        let change = read_path::<Key>(&one_path).unwrap();
        assert!(incremental.apply(Update::Delta {
            observed: incremental.write_gen().load(Ordering::Acquire),
            changes: vec![change.clone()],
        }));
        assert!(!incremental.apply(Update::Delta {
            observed: incremental.write_gen().load(Ordering::Acquire),
            changes: vec![change],
        }));
        assert!(full.reload());
        assert_eq!(incremental.get(one), full.get(one));

        fs::write(&two_path, "not-a-timestamp\n").unwrap();
        let rev_before = incremental.kept_revision();
        assert!(!incremental.apply(Update::Delta {
            observed: incremental.write_gen().load(Ordering::Acquire),
            changes: vec![read_path::<Key>(&two_path).unwrap()],
        }));
        assert!(incremental.kept_revision() > rev_before);
        full.reload();
        assert_eq!(
            incremental.kept().collect::<BTreeSet<_>>(),
            full.kept().collect::<BTreeSet<_>>()
        );

        fs::write(&three_half, "5\n").unwrap();
        let rev_before = incremental.kept_revision();
        assert!(!incremental.apply(Update::Delta {
            observed: incremental.write_gen().load(Ordering::Acquire),
            changes: vec![read_path::<Key>(&three_half).unwrap()],
        }));
        assert!(incremental.kept_revision() > rev_before);
        full.reload();
        assert_eq!(
            incremental.kept().collect::<BTreeSet<_>>(),
            full.kept().collect::<BTreeSet<_>>()
        );

        fs::remove_file(&three_half).unwrap();
        let rev_before = incremental.kept_revision();
        assert!(!incremental.apply(Update::Delta {
            observed: incremental.write_gen().load(Ordering::Acquire),
            changes: vec![read_path::<Key>(&three_half).unwrap()],
        }));
        assert!(incremental.kept_revision() > rev_before);
        full.reload();
        assert_eq!(
            incremental.kept().collect::<BTreeSet<_>>(),
            full.kept().collect::<BTreeSet<_>>()
        );

        writer.set(one, None);
        assert!(incremental.apply(Update::Delta {
            observed: incremental.write_gen().load(Ordering::Acquire),
            changes: vec![read_path::<Key>(&one_path).unwrap()],
        }));
        assert!(full.reload());
        assert_eq!(incremental.get(one), None);
        assert_eq!(
            incremental.kept().collect::<BTreeSet<_>>(),
            full.kept().collect::<BTreeSet<_>>()
        );

        writer.set(one, Some(at(42)));
        let (moments, leftovers) = scan::<Key>(&dir).unwrap();
        assert!(incremental.apply(Update::Snapshot {
            observed: incremental.write_gen().load(Ordering::Acquire),
            moments,
            leftovers,
        }));
        assert!(full.reload());
        assert_eq!(incremental.get(one), full.get(one));
        assert_eq!(
            incremental.kept().collect::<BTreeSet<_>>(),
            full.kept().collect::<BTreeSet<_>>()
        );
    }

    #[test]
    fn stale_background_read_never_clobbers_newer_local_write() {
        let scratch = tempfile::tempdir().unwrap();
        let dir = scratch.path().join("seen");
        let mut local = Ledger::within(dir.clone());
        let mark = key(10, 1);
        let other = key(10, 2);
        local.set(mark, Some(at(10)));

        let gen_before_write = local.write_gen().load(Ordering::Acquire);
        let mark_path = dir.join(mark.name());
        let stale_change = read_path::<Key>(&mark_path).unwrap();
        let (stale_moments, stale_leftovers) = scan::<Key>(&dir).unwrap();

        let write_gen = local.write_gen();
        let read_started = std::sync::Arc::new(std::sync::Barrier::new(2));
        let write_done = std::sync::Arc::new(std::sync::Barrier::new(2));
        let bg = {
            let dir = dir.clone();
            let read_started = Arc::clone(&read_started);
            let write_done = Arc::clone(&write_done);
            std::thread::spawn(move || {
                let observed = write_gen.load(Ordering::Acquire);
                let change = read_path::<Key>(&dir.join(mark.name())).unwrap();
                read_started.wait();
                write_done.wait();
                Update::Delta {
                    observed,
                    changes: vec![change],
                }
            })
        };

        read_started.wait();
        local.set(mark, Some(at(25)));
        write_done.wait();

        let raced = bg.join().unwrap();
        assert!(!local.apply(raced));
        assert_eq!(local.get(mark), Some(at(25)));

        assert!(!local.apply(Update::Delta {
            observed: gen_before_write,
            changes: vec![stale_change],
        }));
        assert_eq!(local.get(mark), Some(at(25)));

        assert!(!local.apply(Update::Snapshot {
            observed: gen_before_write,
            moments: stale_moments,
            leftovers: stale_leftovers,
        }));
        assert_eq!(local.get(mark), Some(at(25)));

        let mut peer = Ledger::within(dir.clone());
        peer.set(other, Some(at(30)));
        let fresh_gen = local.write_gen().load(Ordering::Acquire);
        let fresh = read_path::<Key>(&dir.join(other.name())).unwrap();
        assert!(local.apply(Update::Delta {
            observed: fresh_gen,
            changes: vec![fresh],
        }));
        assert_eq!(local.get(mark), Some(at(25)));
        assert_eq!(local.get(other), Some(at(30)));

        peer.set(mark, Some(at(99)));
        let settled_gen = local.write_gen().load(Ordering::Acquire);
        let settled = read_path::<Key>(&mark_path).unwrap();
        assert!(local.apply(Update::Delta {
            observed: settled_gen,
            changes: vec![settled],
        }));
        assert_eq!(local.get(mark), Some(at(99)));
    }

    #[test]
    fn apply_performs_zero_disk_io_on_the_ui_thread() {
        let scratch = tempfile::tempdir().unwrap();
        let dir = scratch.path().join("seen");
        let mut ledger = Ledger::within(dir.clone());
        let mark = key(10, 1);
        let update = Update::Delta {
            observed: ledger.write_gen().load(Ordering::Acquire),
            changes: vec![Change::Moment(mark, at(77))],
        };
        fs::remove_dir_all(&dir).unwrap();
        assert!(ledger.apply(update));
        assert_eq!(ledger.get(mark), Some(at(77)));
    }
}

use std::collections::{BTreeSet, HashMap};
use std::fmt::Write as _;
use std::fs;
use std::io::ErrorKind;
use std::path::{Path, PathBuf};

use lune_domain::projects::{ProjectId, WorktreeId};
use luned::Destination;
use notify::RecommendedWatcher;

use crate::host::{Event, ToLoop};
use crate::machines::Machine;
use crate::state::{
    self, Changes, DirTarget, Loaded, LocalWrites, Observed, ReadOutcome, WriteClock,
};

const LOCAL: &str = "-";

#[derive(Clone, Copy, Debug)]
pub enum Fold<'a> {
    Machine(&'a Machine),
    Project(&'a Machine, ProjectId),
    Worktree(&'a Machine, WorktreeId),
}

impl Fold<'_> {
    fn file(self) -> (Kept, String) {
        match self {
            Fold::Machine(Machine::Local) => (Kept::Machines, LOCAL.to_owned()),
            Fold::Machine(Machine::Remote(destination)) => {
                let name = spelled(destination);
                assert!(
                    !name.contains(':'),
                    "a machine's file is apart from its projects'"
                );
                assert_ne!(
                    name, LOCAL,
                    "another machine's file is apart from this one's"
                );
                (Kept::Machines, name)
            }
            Fold::Project(machine, project) => {
                kept_on(machine, format!("project-{:016x}", project.get()))
            }
            Fold::Worktree(machine, worktree) => {
                kept_on(machine, format!("worktree-{:016x}", worktree.get()))
            }
        }
    }
}

fn kept_on(machine: &Machine, name: String) -> (Kept, String) {
    match machine {
        Machine::Local => (Kept::Sessions, name),
        Machine::Remote(destination) => {
            (Kept::Machines, format!("{}:{name}", spelled(destination)))
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
enum Kept {
    Sessions,
    Machines,
}

fn spelled(destination: &Destination) -> String {
    let mut spelled = String::new();
    for (at, c) in destination.to_string().char_indices() {
        if matches!(c, '%' | '/' | ':') || (at == 0 && c == '.') {
            write!(spelled, "%{:02X}", u32::from(c)).expect("a string takes what is written");
        } else {
            spelled.push(c);
        }
    }
    spelled
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum FoldSet {
    Unchanged,
    Changed,
    SharingLost,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum FoldChange {
    Sessions { name: String, present: bool },
    Machines { name: String, present: bool },
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Update {
    Delta {
        observed: Observed,
        changes: Vec<FoldChange>,
    },
    Snapshot {
        observed: Observed,
        sessions: Option<BTreeSet<String>>,
        machines: Option<BTreeSet<String>>,
    },
}

#[cfg(test)]
impl Default for Update {
    fn default() -> Self {
        Update::Delta {
            observed: Observed::ZERO,
            changes: Vec::new(),
        }
    }
}

#[derive(Default)]
pub struct Folds {
    sessions: BTreeSet<String>,
    machines: BTreeSet<String>,
    heard: HashMap<Machine, BTreeSet<(Kept, String)>>,
    sharing: Sharing,
    writes: LocalWrites<(Kept, String)>,
}

#[derive(Default)]
enum Sharing {
    Folders {
        sessions: PathBuf,
        machines: PathBuf,
    },
    #[default]
    Alone,
    Lost(String),
}

impl Folds {
    pub fn shared(state_folder: &state::Folder) -> Self {
        let dirs = state_folder
            .path("folded")
            .and_then(|sessions| Ok((sessions, state_folder.path("folded-machines")?)));
        match dirs {
            Ok((sessions, machines)) => Folds::within(sessions, machines),
            Err(unset) => Folds {
                sharing: Sharing::Lost(unset.to_string()),
                ..Folds::default()
            },
        }
    }

    fn within(sessions: PathBuf, machines: PathBuf) -> Self {
        let made = [&sessions, &machines]
            .into_iter()
            .try_for_each(|dir| fs::create_dir_all(dir).map_err(|error| (dir.clone(), error)));
        let sharing = match made {
            Ok(()) => Sharing::Folders { sessions, machines },
            Err((dir, error)) => Sharing::Lost(format!("{}: {error}", dir.display())),
        };
        let mut folds = Folds {
            sharing,
            ..Folds::default()
        };
        folds.reload();
        folds
    }

    pub fn dirs(&self) -> Vec<&Path> {
        match &self.sharing {
            Sharing::Folders { sessions, machines } => vec![sessions, machines],
            Sharing::Alone | Sharing::Lost(_) => Vec::new(),
        }
    }

    pub fn lost(&self) -> Option<&str> {
        match &self.sharing {
            Sharing::Lost(why) => Some(why),
            Sharing::Folders { .. } | Sharing::Alone => None,
        }
    }

    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.sessions.is_empty() && self.machines.is_empty()
    }

    pub fn contains(&self, fold: Fold) -> bool {
        let (kept, name) = fold.file();
        self.names(kept).contains(&name)
    }

    pub fn set(&mut self, fold: Fold, folded: bool) -> FoldSet {
        let (kept, name) = fold.file();
        self.set_file(kept, name, folded)
    }

    pub fn listed(&mut self, machine: &Machine, live: &[Fold<'_>]) -> bool {
        let named: BTreeSet<(Kept, String)> = live.iter().map(|fold| fold.file()).collect();
        let heard = self
            .heard
            .insert(machine.clone(), named.clone())
            .unwrap_or_default();
        let folded = |(kept, name): &&(Kept, String)| self.names(*kept).contains(name);
        let gone: Vec<(Kept, String)> = heard.difference(&named).filter(folded).cloned().collect();
        for (kept, name) in &gone {
            let _ = self.set_file(*kept, name.clone(), false);
        }
        !gone.is_empty()
    }

    fn set_file(&mut self, kept: Kept, name: String, folded: bool) -> FoldSet {
        let mut lost = false;
        let mut wrote = None;
        if let Sharing::Folders { sessions, machines } = &self.sharing {
            let dir = match kept {
                Kept::Sessions => sessions,
                Kept::Machines => machines,
            };
            let path = dir.join(&name);
            let guard = self.writes.begin();
            let written = if folded {
                fs::write(&path, "")
            } else {
                fs::remove_file(&path).or_else(|error| match error.kind() {
                    ErrorKind::NotFound => Ok(()),
                    _ => Err(error),
                })
            };
            let settled = guard.finish();
            match written {
                Ok(()) => wrote = Some(settled),
                Err(error) => {
                    self.sharing = Sharing::Lost(format!("{}: {error}", path.display()));
                    self.writes.clear();
                    lost = true;
                }
            }
        }
        if let Some(settled) = wrote {
            self.writes.record((kept, name.clone()), settled);
        }
        let names = match kept {
            Kept::Sessions => &mut self.sessions,
            Kept::Machines => &mut self.machines,
        };
        let changed = if folded {
            names.insert(name)
        } else {
            names.remove(&name)
        };
        if changed {
            FoldSet::Changed
        } else if lost {
            FoldSet::SharingLost
        } else {
            FoldSet::Unchanged
        }
    }

    fn names(&self, kept: Kept) -> &BTreeSet<String> {
        match kept {
            Kept::Sessions => &self.sessions,
            Kept::Machines => &self.machines,
        }
    }

    fn apply_snapshot(
        &mut self,
        sessions: Option<BTreeSet<String>>,
        machines: Option<BTreeSet<String>>,
    ) -> bool {
        let mut changed = false;
        for (current, read) in [
            (&mut self.sessions, sessions),
            (&mut self.machines, machines),
        ] {
            let Some(read) = read else {
                continue;
            };
            if read != *current {
                *current = read;
                changed = true;
            }
        }
        changed
    }

    pub fn apply(&mut self, update: Update) -> bool {
        let Sharing::Folders { .. } = &self.sharing else {
            return false;
        };
        match update {
            Update::Delta { observed, changes } => {
                assert!(!changes.is_empty(), "a fold delta carries changes");
                if !self.writes.accept(observed) {
                    return false;
                }
                let mut changed = false;
                for change in changes {
                    let (kept, name, present) = match change {
                        FoldChange::Sessions { name, present } => (Kept::Sessions, name, present),
                        FoldChange::Machines { name, present } => (Kept::Machines, name, present),
                    };
                    if self.writes.protects(&(kept, name.clone())) {
                        continue;
                    }
                    let names = match kept {
                        Kept::Sessions => &mut self.sessions,
                        Kept::Machines => &mut self.machines,
                    };
                    changed |= if present {
                        names.insert(name)
                    } else {
                        names.remove(&name)
                    };
                }
                changed
            }
            Update::Snapshot {
                observed,
                mut sessions,
                mut machines,
            } => {
                if !self.writes.accept(observed) {
                    return false;
                }
                for (kept, current, read) in [
                    (Kept::Sessions, &self.sessions, &mut sessions),
                    (Kept::Machines, &self.machines, &mut machines),
                ] {
                    let Some(read) = read.as_mut() else {
                        continue;
                    };
                    for (local_kept, name) in self.writes.protected() {
                        if *local_kept != kept {
                            continue;
                        }
                        if current.contains(name) {
                            read.insert(name.clone());
                        } else {
                            read.remove(name);
                        }
                    }
                }
                self.apply_snapshot(sessions, machines)
            }
        }
    }

    pub fn reload(&mut self) -> bool {
        let Sharing::Folders { sessions, machines } = &self.sharing else {
            return false;
        };
        let sessions = scan_dir(sessions);
        let machines = scan_dir(machines);
        self.apply_snapshot(sessions, machines)
    }

    fn targets(&self) -> Option<Targets> {
        let Sharing::Folders { sessions, machines } = &self.sharing else {
            return None;
        };
        Some(Targets {
            sessions: DirTarget::new(sessions.clone()),
            machines: DirTarget::new(machines.clone()),
            write_clock: self.writes.clock(),
        })
    }
}

fn scan_dir(dir: &Path) -> Option<BTreeSet<String>> {
    let entries = fs::read_dir(dir).ok()?;
    Some(
        entries
            .filter_map(|entry| entry.ok()?.file_name().into_string().ok())
            .collect(),
    )
}

enum LoadedFolds {
    Delta(Vec<FoldChange>),
    Snapshot {
        sessions: Option<BTreeSet<String>>,
        machines: Option<BTreeSet<String>>,
    },
}

impl LoadedFolds {
    fn into_update(self, observed: Observed) -> Update {
        match self {
            LoadedFolds::Delta(changes) => Update::Delta { observed, changes },
            LoadedFolds::Snapshot { sessions, machines } => Update::Snapshot {
                observed,
                sessions,
                machines,
            },
        }
    }
}

struct Targets {
    sessions: DirTarget,
    machines: DirTarget,
    write_clock: WriteClock,
}

impl Targets {
    fn read_snapshot(&self) -> Option<LoadedFolds> {
        let sessions = scan_dir(self.sessions.dir());
        let machines = scan_dir(self.machines.dir());
        if sessions.is_none() && machines.is_none() {
            return None;
        }
        Some(LoadedFolds::Snapshot { sessions, machines })
    }

    fn read_changes(&self, changes: &Changes) -> Option<LoadedFolds> {
        match changes {
            Changes::Rescan => self.read_snapshot(),
            Changes::Paths(paths) => {
                assert!(!paths.is_empty(), "watched fold paths are never empty");
                assert!(
                    paths.len() <= state::PATHS_MAX,
                    "watched fold paths never exceed PATHS_MAX"
                );
                let mut rescan = false;
                let mut deltas = Vec::new();
                for path in paths {
                    if self.sessions.matches_dir(path) || self.machines.matches_dir(path) {
                        rescan = true;
                        break;
                    }
                    let Some(name) = path
                        .file_name()
                        .and_then(|name| name.to_os_string().into_string().ok())
                    else {
                        continue;
                    };
                    if self.sessions.owns(path) {
                        if let Some(present) = state::path_present(path) {
                            deltas.push(FoldChange::Sessions { name, present });
                        }
                    } else if self.machines.owns(path)
                        && let Some(present) = state::path_present(path)
                    {
                        deltas.push(FoldChange::Machines { name, present });
                    }
                }
                if rescan {
                    self.read_snapshot()
                } else if deltas.is_empty() {
                    None
                } else {
                    Some(LoadedFolds::Delta(deltas))
                }
            }
        }
    }

    fn load(&self, changes: &Changes) -> (Option<Update>, bool) {
        match self.write_clock.read_stable(|| self.read_changes(changes)) {
            ReadOutcome::Settled(observed, loaded) => (Some(loaded.into_update(observed)), false),
            ReadOutcome::Raced(observed, loaded) => (Some(loaded.into_update(observed)), true),
            ReadOutcome::Empty => (None, false),
            ReadOutcome::RacedEmpty => (None, true),
        }
    }
}

pub fn watch(folds: &Folds, events: ToLoop) -> notify::Result<RecommendedWatcher> {
    let dirs = folds.dirs();
    let targets = folds.targets();
    state::watch(&dirs, events, move |changes| {
        let Some(targets) = targets.as_ref() else {
            return Loaded {
                event: None,
                raced: false,
            };
        };
        let (update, raced) = targets.load(changes);
        Loaded {
            event: update.map(Event::Folds),
            raced,
        }
    })
}

#[cfg(test)]
mod tests {

    use lune_waits::{eventually, goes_quiet, never};

    use super::*;

    fn project(id: u64) -> Fold<'static> {
        Fold::Project(&Machine::Local, ProjectId::of(id).unwrap())
    }

    fn worktree(id: u64) -> Fold<'static> {
        Fold::Worktree(&Machine::Local, WorktreeId::of(id).unwrap())
    }

    fn within(root: &Path) -> Folds {
        Folds::within(root.join("folded"), root.join("folded-machines"))
    }

    #[test]
    fn a_fold_in_one_lune_shows_in_every_other_and_the_next() {
        let scratch = tempfile::tempdir().unwrap();
        let root = scratch.path().join("lune");
        let mut here = within(&root);
        let mut there = within(&root);

        assert_eq!(here.set(project(1), true), FoldSet::Changed);
        assert_eq!(here.set(worktree(2), true), FoldSet::Changed);
        assert!(there.reload());
        assert!(there.contains(project(1)) && there.contains(worktree(2)));
        assert!(within(&root).contains(project(1)));

        assert_eq!(there.set(project(1), false), FoldSet::Changed);
        assert!(here.reload());
        assert!(!here.contains(project(1)) && here.contains(worktree(2)));
        assert!(!here.reload());

        assert_eq!(here.set(project(1), false), FoldSet::Unchanged);
        assert_eq!(here.set(project(3), true), FoldSet::Changed);
        there.reload();
        assert!(there.contains(project(3)));
        assert_eq!((here.lost(), there.lost()), (None, None));
    }

    #[test]
    fn a_project_and_a_worktree_of_one_id_and_another_machine_s_fold_apart() {
        let scratch = tempfile::tempdir().unwrap();
        let mut here = within(scratch.path());
        let odd: Destination = "ssh://me@vps:22".parse().unwrap();
        let (vps, dot) = (Machine::Remote(odd), Machine::Remote(".".parse().unwrap()));
        let seven = ProjectId::of(7).unwrap();

        assert_eq!(here.set(Fold::Project(&vps, seven), true), FoldSet::Changed);
        assert_eq!(
            here.set(Fold::Worktree(&dot, WorktreeId::of(7).unwrap()), true),
            FoldSet::Changed
        );
        let next = within(scratch.path());
        assert!(next.contains(Fold::Project(&vps, seven)));
        assert!(!next.contains(project(7)));
        assert!(!next.contains(worktree(7)));
        assert!(!next.contains(Fold::Project(&dot, seven)));
        assert!(next.contains(Fold::Worktree(&dot, WorktreeId::of(7).unwrap())));
        assert_eq!(next.lost(), None);
    }

    #[test]
    fn a_machine_s_fold_lasts_and_folds_neither_another_machine_nor_its_projects() {
        let scratch = tempfile::tempdir().unwrap();
        let mut here = within(scratch.path());
        let vps = Machine::Remote("me@vps:22".parse().unwrap());

        assert_eq!(
            here.set(Fold::Machine(&Machine::Local), true),
            FoldSet::Changed
        );
        assert_eq!(here.set(Fold::Machine(&vps), true), FoldSet::Changed);
        assert_eq!(here.set(Fold::Machine(&vps), false), FoldSet::Changed);
        let next = within(scratch.path());
        assert!(next.contains(Fold::Machine(&Machine::Local)));
        assert!(!next.contains(Fold::Machine(&vps)));
        assert!(!next.contains(project(1)));
        assert!(!next.contains(Fold::Project(&vps, ProjectId::of(1).unwrap())));
        assert_eq!(next.lost(), None);
    }

    #[test]
    fn a_fold_of_what_a_listing_no_longer_holds_goes_once_this_lune_heard_it() {
        let scratch = tempfile::tempdir().unwrap();
        let mut here = within(scratch.path());
        let vps = Machine::Remote("vps".parse().unwrap());
        let far = Fold::Project(&vps, ProjectId::of(5).unwrap());
        for fold in [project(1), worktree(2), project(3), far] {
            let _ = here.set(fold, true);
        }
        assert!(!here.listed(&Machine::Local, &[project(1), worktree(2)]));
        assert!(
            here.contains(project(3)),
            "a fold this lune never heard of stays"
        );
        assert!(here.listed(&Machine::Local, &[project(1)]));
        assert!(!here.contains(worktree(2)));
        assert!(
            !within(scratch.path()).contains(worktree(2)),
            "its file goes too"
        );
        assert!(here.contains(project(1)) && here.contains(far));
        assert!(!here.listed(&Machine::Local, &[project(1)]));
    }

    #[test]
    fn a_folder_that_fails_keeps_the_folds_here() {
        let scratch = tempfile::tempdir().unwrap();
        let file = scratch.path().join("not a folder");
        fs::write(&file, "").unwrap();
        let mut folds = within(&file);
        assert!(
            folds
                .lost()
                .is_some_and(|lost| lost.contains("not a folder"))
        );
        assert_eq!(folds.set(project(1), true), FoldSet::Changed);
        assert!(folds.contains(project(1)));
    }

    #[test]
    fn losing_the_fold_folder_on_an_unchanged_fold_reports_sharing_lost() {
        let scratch = tempfile::tempdir().unwrap();
        let root = scratch.path().join("lune");
        let mut folds = within(&root);
        assert_eq!(folds.set(project(1), true), FoldSet::Changed);
        fs::remove_dir_all(root.join("folded")).unwrap();
        assert_eq!(folds.set(project(1), true), FoldSet::SharingLost);
        assert!(folds.lost().is_some());
        assert_eq!(folds.set(project(1), true), FoldSet::Unchanged);
    }

    #[test]
    fn a_fold_made_elsewhere_is_heard() {
        let scratch = tempfile::tempdir().unwrap();
        let mut here = within(scratch.path());
        let (events, heard) = crate::host::events();
        let _watcher = watch(&here, events.to_loop()).unwrap();
        let settles = || goes_quiet("the watch goes quiet", || heard.try_recv().ok());
        settles();
        here.reload();
        never("a reload here is heard as a change", || {
            heard.try_recv().ok().map(drop)
        });

        within(scratch.path()).set(project(1), true);
        let Event::Folds(update) = eventually("a fold made elsewhere", || heard.try_recv().ok())
        else {
            panic!("expected Event::Folds");
        };
        assert!(here.apply(update) && here.contains(project(1)));
        settles();
        let vps = Machine::Remote("vps".parse().unwrap());
        within(scratch.path()).set(Fold::Worktree(&vps, WorktreeId::of(2).unwrap()), true);
        let Event::Folds(far) =
            eventually("a fold made on another machine", || heard.try_recv().ok())
        else {
            panic!("expected Event::Folds");
        };
        let two = WorktreeId::of(2).unwrap();
        assert!(here.apply(far) && here.contains(Fold::Worktree(&vps, two)));
    }

    #[test]
    fn a_fold_made_while_lune_s_queue_is_full_is_heard_once_it_has_room() {
        let scratch = tempfile::tempdir().unwrap();
        let here = within(scratch.path());
        let (events, heard) = crate::host::events();
        let _watcher = watch(&here, events.to_loop()).unwrap();
        goes_quiet("the watch goes quiet", || heard.try_recv().ok());
        for _ in 0..crate::host::EVENTS_MAX {
            events.to_loop().send(Event::News(Box::default())).unwrap();
        }

        within(scratch.path()).set(project(1), true);
        for _ in 0..crate::host::EVENTS_MAX {
            assert!(matches!(heard.try_recv(), Ok(Event::News(_))));
        }
        assert!(matches!(
            eventually("a fold made while the queue was full", || heard
                .try_recv()
                .ok()),
            Event::Folds(_)
        ));
    }

    #[test]
    fn incremental_fold_deltas_and_rescan_match_reload() {
        let scratch = tempfile::tempdir().unwrap();
        let mut incremental = within(scratch.path());
        let mut full = within(scratch.path());
        let mut peer = within(scratch.path());
        let targets = incremental.targets().unwrap();

        peer.set(project(1), true);
        let path = scratch
            .path()
            .join("folded")
            .join("project-0000000000000001");
        let (delta, raced) = targets.load(&Changes::Paths(vec![path.clone()]));
        assert!(!raced);
        let delta = delta.unwrap();
        assert!(incremental.apply(delta.clone()));
        assert!(!incremental.apply(delta));
        assert!(full.reload());
        assert_eq!(incremental.contains(project(1)), full.contains(project(1)));

        peer.set(project(1), false);
        let (removed, raced) = targets.load(&Changes::Paths(vec![path]));
        assert!(!raced);
        assert!(incremental.apply(removed.unwrap()));
        assert!(full.reload());
        assert!(!incremental.contains(project(1)));

        let vps = Machine::Remote("vps".parse().unwrap());
        peer.set(Fold::Machine(&vps), true);
        let (snapshot, raced) = targets.load(&Changes::Rescan);
        assert!(!raced);
        assert!(incremental.apply(snapshot.unwrap()));
        assert!(full.reload());
        assert!(incremental.contains(Fold::Machine(&vps)));
    }

    #[test]
    fn stale_background_fold_read_never_clobbers_newer_local_write() {
        let scratch = tempfile::tempdir().unwrap();
        let mut local = within(scratch.path());
        let targets = local.targets().unwrap();
        local.set(project(1), true);

        let path = scratch
            .path()
            .join("folded")
            .join("project-0000000000000001");
        let stale_delta = targets.load(&Changes::Paths(vec![path.clone()])).0.unwrap();
        let stale_snapshot = targets.load(&Changes::Rescan).0.unwrap();

        let read_started = std::sync::Arc::new(std::sync::Barrier::new(2));
        let write_done = std::sync::Arc::new(std::sync::Barrier::new(2));
        let bg = {
            let targets = local.targets().unwrap();
            let path = path.clone();
            let read_started = std::sync::Arc::clone(&read_started);
            let write_done = std::sync::Arc::clone(&write_done);
            std::thread::spawn(move || {
                let update = targets.load(&Changes::Paths(vec![path])).0.unwrap();
                read_started.wait();
                write_done.wait();
                update
            })
        };

        read_started.wait();
        assert_eq!(local.set(project(1), false), FoldSet::Changed);
        write_done.wait();

        let raced = bg.join().unwrap();
        assert!(!local.apply(raced));
        assert!(!local.contains(project(1)));

        assert!(!local.apply(stale_delta));
        assert!(!local.contains(project(1)));

        assert!(!local.apply(stale_snapshot));
        assert!(!local.contains(project(1)));

        within(scratch.path()).set(project(1), true);
        let fresh = targets.load(&Changes::Paths(vec![path])).0.unwrap();
        assert!(local.apply(fresh));
        assert!(local.contains(project(1)));
    }

    #[test]
    fn fold_apply_performs_zero_disk_io_on_the_ui_thread() {
        let scratch = tempfile::tempdir().unwrap();
        let mut folds = within(scratch.path());
        let update = Update::Delta {
            observed: folds.writes.clock().load(),
            changes: vec![FoldChange::Sessions {
                name: "project-0000000000000001".to_owned(),
                present: true,
            }],
        };
        fs::remove_dir_all(scratch.path().join("folded")).unwrap();
        fs::remove_dir_all(scratch.path().join("folded-machines")).unwrap();
        assert!(folds.apply(update));
        assert!(folds.contains(project(1)));
    }

    #[test]
    fn reload_preserves_stale_fold_protection_and_missing_dirs_rescan_to_none() {
        let scratch = tempfile::tempdir().unwrap();
        let mut local = within(scratch.path());
        let targets = local.targets().unwrap();
        local.set(project(1), true);

        let path = scratch
            .path()
            .join("folded")
            .join("project-0000000000000001");
        let stale_delta = targets.load(&Changes::Paths(vec![path])).0.unwrap();

        assert_eq!(local.set(project(1), false), FoldSet::Changed);
        assert!(!local.reload());
        assert!(!local.apply(stale_delta));
        assert!(!local.contains(project(1)));

        fs::remove_dir_all(scratch.path().join("folded")).unwrap();
        fs::remove_dir_all(scratch.path().join("folded-machines")).unwrap();
        assert_eq!(targets.load(&Changes::Rescan), (None, false));
    }
}

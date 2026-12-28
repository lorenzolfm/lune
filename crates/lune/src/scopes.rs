use std::collections::BTreeSet;
use std::fmt::Write as _;
use std::fs;
use std::io::ErrorKind;
use std::path::{Path, PathBuf};

use lune_domain::projects::{ProjectId, WorktreeId};
use luned::Destination;

use crate::folder_watch::{System, Watch};
use crate::host::{Event, ToLoop};
use crate::machines::Machine;
use crate::state::{
    self, Changes, DirTarget, Loaded, LocalWrites, Observed, ReadOutcome, WriteClock,
};

const LOCAL: &str = "-";

#[derive(Clone, Copy, Debug)]
pub enum Scope<'a> {
    Machine(&'a Machine),
    Project(&'a Machine, ProjectId),
    Worktree(&'a Machine, WorktreeId),
}

impl Scope<'_> {
    pub fn file(self) -> ScopeFile {
        match self {
            Scope::Machine(Machine::Local) => (Kept::Machines, LOCAL.to_owned()),
            Scope::Machine(Machine::Remote(destination)) => {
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
            Scope::Project(machine, project) => {
                kept_on(machine, format!("project-{:016x}", project.get()))
            }
            Scope::Worktree(machine, worktree) => {
                kept_on(machine, format!("worktree-{:016x}", worktree.get()))
            }
        }
    }
}

fn kept_on(machine: &Machine, name: String) -> ScopeFile {
    match machine {
        Machine::Local => (Kept::Sessions, name),
        Machine::Remote(destination) => {
            (Kept::Machines, format!("{}:{name}", spelled(destination)))
        }
    }
}

pub type ScopeFile = (Kept, String);

#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub enum Kept {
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
pub struct Wrote {
    pub changed: bool,
    pub sharing_lost: bool,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Change {
    Sessions { name: String, present: bool },
    Machines { name: String, present: bool },
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Update {
    Delta {
        observed: Observed,
        changes: Vec<Change>,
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

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Folders {
    pub sessions: &'static str,
    pub machines: &'static str,
}

#[derive(Default)]
pub struct Scopes {
    sessions: BTreeSet<String>,
    machines: BTreeSet<String>,
    sharing: Sharing,
    writes: LocalWrites<ScopeFile>,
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

impl Scopes {
    pub fn shared(state_folder: &state::Folder, folders: Folders) -> Self {
        let dirs = state_folder
            .path(folders.sessions)
            .and_then(|sessions| Ok((sessions, state_folder.path(folders.machines)?)));
        match dirs {
            Ok((sessions, machines)) => Scopes::within(sessions, machines),
            Err(unset) => Scopes {
                sharing: Sharing::Lost(unset.to_string()),
                ..Scopes::default()
            },
        }
    }

    pub fn within(sessions: PathBuf, machines: PathBuf) -> Self {
        let made = [&sessions, &machines]
            .into_iter()
            .try_for_each(|dir| fs::create_dir_all(dir).map_err(|error| (dir.clone(), error)));
        let sharing = match made {
            Ok(()) => Sharing::Folders { sessions, machines },
            Err((dir, error)) => Sharing::Lost(format!("{}: {error}", dir.display())),
        };
        let mut scopes = Scopes {
            sharing,
            ..Scopes::default()
        };
        scopes.reload();
        scopes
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

    pub fn contains(&self, scope: Scope<'_>) -> bool {
        self.contains_file(&scope.file())
    }

    pub fn contains_file(&self, (kept, name): &ScopeFile) -> bool {
        self.names(*kept).contains(name)
    }

    pub fn set(&mut self, scope: Scope<'_>, present: bool) -> Wrote {
        self.set_file(scope.file(), present)
    }

    pub fn set_file(&mut self, (kept, name): ScopeFile, present: bool) -> Wrote {
        let mut sharing_lost = false;
        let mut wrote = None;
        if let Sharing::Folders { sessions, machines } = &self.sharing {
            let dir = match kept {
                Kept::Sessions => sessions,
                Kept::Machines => machines,
            };
            let path = dir.join(&name);
            let guard = self.writes.begin();
            let written = if present {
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
                    sharing_lost = true;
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
        let changed = if present {
            names.insert(name)
        } else {
            names.remove(&name)
        };
        Wrote {
            changed,
            sharing_lost,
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
                assert!(!changes.is_empty(), "a delta carries changes");
                if !self.writes.accept(observed) {
                    return false;
                }
                let mut changed = false;
                for change in changes {
                    let (kept, name, present) = match change {
                        Change::Sessions { name, present } => (Kept::Sessions, name, present),
                        Change::Machines { name, present } => (Kept::Machines, name, present),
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

enum LoadedScopes {
    Delta(Vec<Change>),
    Snapshot {
        sessions: Option<BTreeSet<String>>,
        machines: Option<BTreeSet<String>>,
    },
}

impl LoadedScopes {
    fn into_update(self, observed: Observed) -> Update {
        match self {
            LoadedScopes::Delta(changes) => Update::Delta { observed, changes },
            LoadedScopes::Snapshot { sessions, machines } => Update::Snapshot {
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
    fn read_snapshot(&self) -> Option<LoadedScopes> {
        let sessions = scan_dir(self.sessions.dir());
        let machines = scan_dir(self.machines.dir());
        if sessions.is_none() && machines.is_none() {
            return None;
        }
        Some(LoadedScopes::Snapshot { sessions, machines })
    }

    fn read_changes(&self, changes: &Changes) -> Option<LoadedScopes> {
        match changes {
            Changes::Rescan => self.read_snapshot(),
            Changes::Paths(paths) => {
                assert!(!paths.is_empty(), "watched scope paths are never empty");
                assert!(
                    paths.len() <= state::PATHS_MAX,
                    "watched scope paths never exceed PATHS_MAX"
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
                            deltas.push(Change::Sessions { name, present });
                        }
                    } else if self.machines.owns(path)
                        && let Some(present) = state::path_present(path)
                    {
                        deltas.push(Change::Machines { name, present });
                    }
                }
                if rescan {
                    self.read_snapshot()
                } else if deltas.is_empty() {
                    None
                } else {
                    Some(LoadedScopes::Delta(deltas))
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

pub fn watch(
    system: &System,
    scopes: &Scopes,
    events: ToLoop,
    heard: fn(Update) -> Event,
) -> notify::Result<Watch> {
    let dirs = scopes.dirs();
    let targets = scopes.targets();
    state::watch(system, &dirs, events, move |changes| {
        let Some(targets) = targets.as_ref() else {
            return Loaded {
                event: None,
                raced: false,
            };
        };
        let (update, raced) = targets.load(changes);
        Loaded {
            event: update.map(heard),
            raced,
        }
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn project(id: u64) -> Scope<'static> {
        Scope::Project(&Machine::Local, ProjectId::of(id).unwrap())
    }

    fn within(root: &Path) -> Scopes {
        Scopes::within(root.join("scoped"), root.join("scoped-machines"))
    }

    #[test]
    fn incremental_deltas_and_rescan_match_reload() {
        let scratch = tempfile::tempdir().unwrap();
        let mut incremental = within(scratch.path());
        let mut full = within(scratch.path());
        let mut peer = within(scratch.path());
        let targets = incremental.targets().unwrap();

        peer.set(project(1), true);
        let path = scratch
            .path()
            .join("scoped")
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
        peer.set(Scope::Machine(&vps), true);
        let (snapshot, raced) = targets.load(&Changes::Rescan);
        assert!(!raced);
        assert!(incremental.apply(snapshot.unwrap()));
        assert!(full.reload());
        assert!(incremental.contains(Scope::Machine(&vps)));
    }

    #[test]
    fn stale_background_read_never_clobbers_newer_local_write() {
        let scratch = tempfile::tempdir().unwrap();
        let mut local = within(scratch.path());
        let targets = local.targets().unwrap();
        local.set(project(1), true);

        let path = scratch
            .path()
            .join("scoped")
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
        assert!(local.set(project(1), false).changed);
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
    fn apply_performs_zero_disk_io_on_the_ui_thread() {
        let scratch = tempfile::tempdir().unwrap();
        let mut scopes = within(scratch.path());
        let update = Update::Delta {
            observed: scopes.writes.clock().load(),
            changes: vec![Change::Sessions {
                name: "project-0000000000000001".to_owned(),
                present: true,
            }],
        };
        fs::remove_dir_all(scratch.path().join("scoped")).unwrap();
        fs::remove_dir_all(scratch.path().join("scoped-machines")).unwrap();
        assert!(scopes.apply(update));
        assert!(scopes.contains(project(1)));
    }

    #[test]
    fn reload_preserves_stale_protection_and_missing_dirs_rescan_to_none() {
        let scratch = tempfile::tempdir().unwrap();
        let mut local = within(scratch.path());
        let targets = local.targets().unwrap();
        local.set(project(1), true);

        let path = scratch
            .path()
            .join("scoped")
            .join("project-0000000000000001");
        let stale_delta = targets.load(&Changes::Paths(vec![path])).0.unwrap();

        assert!(local.set(project(1), false).changed);
        assert!(!local.reload());
        assert!(!local.apply(stale_delta));
        assert!(!local.contains(project(1)));

        fs::remove_dir_all(scratch.path().join("scoped")).unwrap();
        fs::remove_dir_all(scratch.path().join("scoped-machines")).unwrap();
        assert_eq!(targets.load(&Changes::Rescan), (None, false));
    }
}

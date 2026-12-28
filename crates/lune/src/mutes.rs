use std::path::Path;
#[cfg(test)]
use std::path::PathBuf;

use lune_domain::projects::{ProjectId, WorktreeId};

use crate::folder_watch::{System, Watch};
use crate::host::{Event, ToLoop};
use crate::machines::Machine;
use crate::scopes::{self, Folders, Scope, Scopes, Update, Wrote};
use crate::state;

const FOLDERS: Folders = Folders {
    sessions: "muted",
    machines: "muted-machines",
};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Within {
    Machine,
    Project(ProjectId),
    Worktree(ProjectId, WorktreeId),
}

impl Within {
    fn scope(self, on: &Machine) -> Scope<'_> {
        match self {
            Within::Machine => Scope::Machine(on),
            Within::Project(project) => Scope::Project(on, project),
            Within::Worktree(_, worktree) => Scope::Worktree(on, worktree),
        }
    }

    fn widest_first(self) -> impl Iterator<Item = Within> {
        let (project, worktree) = match self {
            Within::Machine => (None, None),
            Within::Project(project) => (Some(project), None),
            Within::Worktree(project, worktree) => {
                (Some(project), Some(Within::Worktree(project, worktree)))
            }
        };
        [
            Some(Within::Machine),
            project.map(Within::Project),
            worktree,
        ]
        .into_iter()
        .flatten()
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[must_use]
pub struct Toggled {
    pub muted: bool,
    pub sharing_lost: bool,
}

#[derive(Default)]
pub struct Mutes {
    scopes: Scopes,
}

impl Mutes {
    #[must_use]
    pub fn shared(state_folder: &state::Folder) -> Self {
        Mutes {
            scopes: Scopes::shared(state_folder, FOLDERS),
        }
    }

    #[cfg(test)]
    pub fn within(sessions: PathBuf, machines: PathBuf) -> Self {
        Mutes {
            scopes: Scopes::within(sessions, machines),
        }
    }

    #[must_use]
    pub fn dirs(&self) -> Vec<&Path> {
        self.scopes.dirs()
    }

    #[must_use]
    pub fn lost(&self) -> Option<&str> {
        self.scopes.lost()
    }

    #[must_use]
    pub fn is_muted(&self, on: &Machine, within: Within) -> bool {
        self.scopes.contains(within.scope(on))
    }

    #[must_use]
    pub fn silencing(&self, on: &Machine, within: Within) -> Option<Within> {
        if self.scopes.is_empty() {
            return None;
        }
        within
            .widest_first()
            .find(|wider| self.scopes.contains(wider.scope(on)))
    }

    pub fn toggle(&mut self, on: &Machine, within: Within) -> Toggled {
        let scope = within.scope(on);
        let muted = !self.scopes.contains(scope);
        let Wrote {
            changed,
            sharing_lost,
        } = self.scopes.set(scope, muted);
        assert!(changed, "a toggle always changes the mute");
        Toggled {
            muted,
            sharing_lost,
        }
    }

    pub fn apply(&mut self, update: Update) -> bool {
        self.scopes.apply(update)
    }
}

pub fn watch(system: &System, mutes: &Mutes, events: ToLoop) -> notify::Result<Watch> {
    scopes::watch(system, &mutes.scopes, events, Event::Mutes)
}

#[cfg(test)]
mod tests {
    use std::fs;

    use lune_waits::eventually;
    use notify::EventKind;
    use notify::event::CreateKind;

    use super::*;
    use crate::folder_watch::simulated::{Answer, Simulated};

    fn within(root: &Path) -> Mutes {
        Mutes::within(root.join("muted"), root.join("muted-machines"))
    }

    fn project(id: u64) -> ProjectId {
        ProjectId::of(id).unwrap()
    }

    fn worktree(id: u64) -> WorktreeId {
        WorktreeId::of(id).unwrap()
    }

    #[test]
    fn a_mute_silences_what_it_holds_and_nothing_beside_it() {
        let scratch = tempfile::tempdir().unwrap();
        let mut mutes = within(scratch.path());
        let vps = Machine::Remote("me@vps:22".parse().unwrap());
        let seven = Within::Project(project(7));
        let inside = Within::Worktree(project(7), worktree(8));
        let beside = Within::Worktree(project(9), worktree(7));

        assert!(mutes.toggle(&vps, seven).muted);
        assert_eq!(mutes.silencing(&vps, inside), Some(seven));
        assert_eq!(mutes.silencing(&vps, seven), Some(seven));
        assert_eq!(mutes.silencing(&vps, beside), None);
        assert_eq!(mutes.silencing(&vps, Within::Machine), None);
        assert_eq!(mutes.silencing(&Machine::Local, inside), None);

        assert!(mutes.toggle(&vps, Within::Machine).muted);
        assert_eq!(mutes.silencing(&vps, inside), Some(Within::Machine));
        assert_eq!(mutes.silencing(&vps, beside), Some(Within::Machine));
        assert!(!mutes.toggle(&vps, seven).muted);
        assert!(!mutes.toggle(&vps, Within::Machine).muted);
        assert_eq!(mutes.silencing(&vps, inside), None);
    }

    #[test]
    fn a_mute_outlasts_this_lune_and_reaches_the_others() {
        let scratch = tempfile::tempdir().unwrap();
        let mut here = within(scratch.path());
        let (events, heard) = crate::host::events();
        let simulated = Simulated::that(Answer::Stands);
        let watcher = watch(&simulated.system(), &here, events.to_loop()).unwrap();
        watcher.wait_until_ready();
        eventually("the folders of the mutes are watched", || {
            let mut dirs = here.dirs().into_iter();
            dirs.all(|dir| simulated.watches(dir)).then_some(())
        });
        let inside = Within::Worktree(project(1), worktree(2));

        assert!(within(scratch.path()).toggle(&Machine::Local, inside).muted);
        let (_, name) = inside.scope(&Machine::Local).file();
        let made = EventKind::Create(CreateKind::File);
        assert!(simulated.tells(made, &here.dirs()[0].join(name)));
        let update = eventually("a mute made elsewhere", || match heard.try_recv().ok()? {
            Event::Mutes(update @ Update::Delta { .. }) => Some(update),
            Event::Mutes(Update::Snapshot { .. }) => None,
            _ => panic!("expected Event::Mutes"),
        });
        assert!(here.apply(update));
        assert_eq!(here.silencing(&Machine::Local, inside), Some(inside));
        let next = within(scratch.path());
        assert_eq!(next.silencing(&Machine::Local, inside), Some(inside));
    }

    #[test]
    fn a_mute_that_no_file_keeps_holds_here_and_says_so_once() {
        let scratch = tempfile::tempdir().unwrap();
        let mut mutes = within(scratch.path());
        fs::remove_dir_all(scratch.path().join("muted")).unwrap();
        let one = Within::Project(project(1));

        assert_eq!(
            mutes.toggle(&Machine::Local, one),
            Toggled {
                muted: true,
                sharing_lost: true,
            }
        );
        assert!(mutes.lost().is_some());
        assert_eq!(mutes.silencing(&Machine::Local, one), Some(one));
        assert_eq!(
            mutes.toggle(&Machine::Local, one),
            Toggled {
                muted: false,
                sharing_lost: false,
            }
        );
    }
}

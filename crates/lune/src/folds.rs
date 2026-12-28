use std::collections::{BTreeSet, HashMap};
use std::path::Path;
#[cfg(test)]
use std::path::PathBuf;

use crate::folder_watch::{System, Watch};
use crate::host::{Event, ToLoop};
use crate::machines::Machine;
pub use crate::scopes::Update;
use crate::scopes::{self, Folders, ScopeFile, Scopes, Wrote};
use crate::state;

const FOLDERS: Folders = Folders {
    sessions: "folded",
    machines: "folded-machines",
};

pub type Fold<'a> = scopes::Scope<'a>;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum FoldSet {
    Unchanged,
    Changed,
    SharingLost,
}

impl FoldSet {
    fn of(wrote: Wrote) -> FoldSet {
        match wrote {
            Wrote { changed: true, .. } => FoldSet::Changed,
            Wrote {
                changed: false,
                sharing_lost: true,
            } => FoldSet::SharingLost,
            Wrote {
                changed: false,
                sharing_lost: false,
            } => FoldSet::Unchanged,
        }
    }
}

#[derive(Default)]
pub struct Folds {
    scopes: Scopes,
    heard: HashMap<Machine, BTreeSet<ScopeFile>>,
}

impl Folds {
    pub fn shared(state_folder: &state::Folder) -> Self {
        Folds::of(Scopes::shared(state_folder, FOLDERS))
    }

    #[cfg(test)]
    fn within(sessions: PathBuf, machines: PathBuf) -> Self {
        Folds::of(Scopes::within(sessions, machines))
    }

    fn of(scopes: Scopes) -> Self {
        Folds {
            scopes,
            heard: HashMap::new(),
        }
    }

    pub fn dirs(&self) -> Vec<&Path> {
        self.scopes.dirs()
    }

    pub fn lost(&self) -> Option<&str> {
        self.scopes.lost()
    }

    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.scopes.is_empty()
    }

    pub fn contains(&self, fold: Fold<'_>) -> bool {
        self.scopes.contains(fold)
    }

    pub fn set(&mut self, fold: Fold<'_>, folded: bool) -> FoldSet {
        FoldSet::of(self.scopes.set(fold, folded))
    }

    pub fn listed(&mut self, machine: &Machine, live: &[Fold<'_>]) -> bool {
        let named: BTreeSet<ScopeFile> = live.iter().map(|fold| fold.file()).collect();
        let heard = self
            .heard
            .insert(machine.clone(), named.clone())
            .unwrap_or_default();
        let gone: Vec<ScopeFile> = heard
            .difference(&named)
            .filter(|file| self.scopes.contains_file(file))
            .cloned()
            .collect();
        for file in &gone {
            let _ = self.scopes.set_file(file.clone(), false);
        }
        !gone.is_empty()
    }

    pub fn apply(&mut self, update: Update) -> bool {
        self.scopes.apply(update)
    }

    #[cfg(test)]
    pub fn reload(&mut self) -> bool {
        self.scopes.reload()
    }
}

pub fn watch(system: &System, folds: &Folds, events: ToLoop) -> notify::Result<Watch> {
    scopes::watch(system, &folds.scopes, events, Event::Folds)
}

#[cfg(test)]
mod tests {
    use std::fs;

    use lune_domain::projects::{ProjectId, WorktreeId};
    use lune_waits::eventually;
    use luned::Destination;
    use notify::EventKind;
    use notify::event::CreateKind;

    use super::*;
    use crate::folder_watch::simulated::{Answer, Simulated};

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

    fn stands_on(simulated: &Simulated, folds: &Folds) {
        eventually("the folders of the folds are watched", || {
            let mut dirs = folds.dirs().into_iter();
            dirs.all(|dir| simulated.watches(dir)).then_some(())
        });
    }

    fn told_of(simulated: &Simulated, folds: &Folds, fold: Fold<'_>) {
        let (kept, name) = fold.file();
        let dirs = folds.dirs();
        let dir = match kept {
            scopes::Kept::Sessions => dirs[0],
            scopes::Kept::Machines => dirs[1],
        };
        assert!(simulated.tells(EventKind::Create(CreateKind::File), &dir.join(name)));
    }

    #[test]
    fn a_fold_made_elsewhere_is_heard() {
        let scratch = tempfile::tempdir().unwrap();
        let root = scratch.path().join("linked");
        fs::create_dir(scratch.path().join("kept")).unwrap();
        std::os::unix::fs::symlink(scratch.path().join("kept"), &root).unwrap();
        let mut here = within(&root);
        let (events, heard) = crate::host::events();
        let simulated = Simulated::that(Answer::Stands);
        let watcher = watch(&simulated.system(), &here, events.to_loop()).unwrap();
        watcher.wait_until_ready();
        stands_on(&simulated, &here);
        assert!(!here.reload());
        lune_waits::never("a reload is heard as a change", || {
            heard.try_recv().ok().map(drop)
        });

        let vps = Machine::Remote("vps".parse().unwrap());
        let far = Fold::Worktree(&vps, WorktreeId::of(2).unwrap());
        for fold in [project(1), far] {
            assert!(!here.contains(fold));
            within(&root).set(fold, true);
            told_of(&simulated, &here, fold);
            let update = eventually("a fold made elsewhere", || match heard.try_recv().ok()? {
                Event::Folds(update @ Update::Delta { .. }) => Some(update),
                Event::Folds(Update::Snapshot { .. }) => None,
                _ => panic!("expected Event::Folds"),
            });
            assert!(here.apply(update));
            assert!(here.contains(fold));
        }
    }

    #[test]
    fn a_fold_made_while_lune_s_queue_is_full_is_heard_once_it_has_room() {
        let scratch = tempfile::tempdir().unwrap();
        let here = within(scratch.path());
        let (events, heard) = crate::host::events();
        let simulated = Simulated::that(Answer::Stands);
        let watcher = watch(&simulated.system(), &here, events.to_loop()).unwrap();
        watcher.wait_until_ready();
        stands_on(&simulated, &here);
        for _ in 0..crate::host::EVENTS_MAX {
            events.to_loop().send(Event::News(Box::default())).unwrap();
        }

        within(scratch.path()).set(project(1), true);
        told_of(&simulated, &here, project(1));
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
}

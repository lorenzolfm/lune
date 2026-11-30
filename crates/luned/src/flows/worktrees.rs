use std::collections::BTreeMap;

use lune_domain::projects::{Dir, WorktreeId};

use crate::layouts::Rooted;
use crate::projects::Revision;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[must_use]
pub(super) enum Seen {
    Known,
    Gone,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[must_use]
pub(super) enum Snapshot {
    Taken,
    Older,
}

#[derive(Debug, Default)]
pub(super) struct Worktrees {
    known: Option<Known>,
    seen: BTreeMap<WorktreeId, Rooted>,
}

#[derive(Debug)]
struct Known {
    revision: Revision,
    dirs: BTreeMap<WorktreeId, Dir>,
}

impl Worktrees {
    pub(super) fn folder(&self, worktree: WorktreeId) -> Option<&Dir> {
        match self.seen.get(&worktree) {
            Some(seen) => Some(&seen.dir),
            None => self.known.as_ref()?.dirs.get(&worktree),
        }
    }

    pub(super) fn holds(&self, worktree: WorktreeId) -> bool {
        self.folder(worktree).is_some()
    }

    pub(super) fn saw(&mut self, worktree: WorktreeId, folder: Rooted) -> Seen {
        self.assert_seen_after_known();
        let newest = self
            .seen
            .get(&worktree)
            .is_none_or(|seen| seen.revision < folder.revision);
        if self.after_known(folder.revision) && newest {
            self.seen.insert(worktree, folder);
        }
        self.assert_seen_after_known();
        if self.holds(worktree) {
            Seen::Known
        } else {
            Seen::Gone
        }
    }

    pub(super) fn known_at(
        &mut self,
        dirs: BTreeMap<WorktreeId, Dir>,
        revision: Revision,
    ) -> Snapshot {
        self.assert_seen_after_known();
        if self
            .known
            .as_ref()
            .is_some_and(|known| revision < known.revision)
        {
            return Snapshot::Older;
        }
        self.seen.retain(|_, seen| revision < seen.revision);
        self.known = Some(Known { revision, dirs });
        self.assert_seen_after_known();
        Snapshot::Taken
    }

    fn after_known(&self, revision: Revision) -> bool {
        self.known
            .as_ref()
            .is_none_or(|known| known.revision < revision)
    }

    fn assert_seen_after_known(&self) {
        for seen in self.seen.values() {
            assert!(
                self.after_known(seen.revision),
                "a worktree is seen after the snapshot only at a later revision"
            );
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn wt(id: u64) -> WorktreeId {
        WorktreeId::of(id).unwrap()
    }

    fn revision(changes: u64) -> Revision {
        (0..changes).fold(Revision::default(), |revision, _| revision.next())
    }

    fn rooted(dir: &str, changes: u64) -> Rooted {
        Rooted {
            dir: Dir::parse(dir).unwrap(),
            revision: revision(changes),
        }
    }

    #[test]
    fn an_older_sighting_keeps_the_newer_sighting_s_folder() {
        let mut worktrees = Worktrees::default();
        let taken = worktrees.known_at(BTreeMap::new(), revision(3));
        assert_eq!(taken, Snapshot::Taken);

        assert_eq!(worktrees.saw(wt(1), rooted("/w/moved", 5)), Seen::Known);
        assert_eq!(worktrees.saw(wt(1), rooted("/w/was", 4)), Seen::Known);
        assert_eq!(worktrees.folder(wt(1)).map(Dir::as_str), Some("/w/moved"));

        let taken = worktrees.known_at(BTreeMap::new(), revision(4));
        assert_eq!(taken, Snapshot::Taken);
        assert_eq!(worktrees.folder(wt(1)).map(Dir::as_str), Some("/w/moved"));
        let taken = worktrees.known_at(BTreeMap::new(), revision(5));
        assert_eq!(taken, Snapshot::Taken);
        assert!(!worktrees.holds(wt(1)));
    }
}

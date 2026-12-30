use std::collections::BTreeMap;
use std::sync::mpsc::SyncSender;
use std::thread::{self, JoinHandle};
use std::time::{Duration, Instant};

use lune_domain::flows::{FlowRegistry, MergedCleanup, SubmittedMerge};
use lune_domain::projects::{Dir, WorktreeId};

use super::{GITHUB_WATCH_INTERVAL, LAND_POLL_INTERVAL, flow_said, worktrees::Worktrees};
use crate::github::{self, MergeConfirmation};
use crate::prune_config::{PruneConfig, RebuildableRules};
use crate::prunes::{self, BranchError};
use crate::{core, layouts, panics};

const CLEANUP_WORKERS_MAX: usize = 4;

#[derive(Default)]
pub(super) struct Cleanups {
    workers: BTreeMap<WorktreeId, (MergedCleanup, u64, JoinHandle<Outcome>)>,
    retries: BTreeMap<WorktreeId, Instant>,
    config_generation: u64,
}

enum Outcome {
    Settled,
    Kept,
    Confirmed,
    Removed,
    BranchSettled,
    Retry(Duration),
}

impl Cleanups {
    pub(super) fn holds(&self, id: WorktreeId, folder: &Dir) -> bool {
        self.workers.contains_key(&id)
            || self
                .workers
                .values()
                .any(|(job, _, _)| job.folder() == folder)
    }

    pub(super) fn forget_retry(&mut self, id: WorktreeId) {
        self.retries.remove(&id);
    }

    pub(super) fn on_config_changed(&mut self) {
        self.config_generation = self.config_generation.wrapping_add(1);
        self.retries.clear();
    }

    pub(super) fn collect(&mut self, registry: &mut FlowRegistry, worktrees: &Worktrees) -> bool {
        let now = Instant::now();
        let mut changed = false;
        for (id, (_, started_gen, worker)) in self
            .workers
            .extract_if(.., |_, (_, _, worker)| worker.is_finished())
        {
            match worker.join().expect("cleanup worker contains panics") {
                Outcome::Settled => changed |= registry.settle_merged_checkout(id),
                Outcome::Kept => {
                    if started_gen == self.config_generation {
                        changed |= registry.keep_merged_checkout(id);
                    }
                }
                Outcome::Confirmed => changed |= registry.merge_confirmed(id),
                Outcome::Removed => changed |= registry.worktree_removed(id),
                Outcome::BranchSettled => changed |= registry.branch_settled(id),
                Outcome::Retry(wait) => {
                    self.retries.insert(id, now + wait);
                }
            }
            if worktrees.is_known()
                && !worktrees.holds(id)
                && registry
                    .get(id)
                    .is_some_and(|run| !run.recovers_missing_worktree())
            {
                let (_, effects) = registry.remove(id);
                assert_eq!(effects, [], "finished cleanup holds no landing turn");
                changed = true;
            }
        }
        self.retries.retain(|id, due| {
            *due > now
                && registry
                    .get(*id)
                    .is_some_and(|run| run.merged_cleanup().is_some_and(MergedCleanup::is_active))
        });
        changed
    }

    pub(super) fn start_due(
        &mut self,
        registry: &FlowRegistry,
        worktrees: &Worktrees,
        core: &SyncSender<core::Command>,
        layouts: &SyncSender<layouts::Command>,
        prune_config: &PruneConfig,
    ) {
        for (id, run) in registry.iter() {
            if self.workers.len() >= CLEANUP_WORKERS_MAX {
                break;
            }
            if let Some(cleanup) = run.merged_cleanup()
                && cleanup.is_active()
                && (worktrees.holds(id)
                    || (worktrees.is_known() && run.recovers_missing_worktree()))
                && !self.retries.contains_key(&id)
                && !self.holds(id, cleanup.folder())
                && !self.writing_repository(cleanup)
            {
                self.start(id, cleanup, core, layouts, prune_config);
            }
        }
    }

    fn writing_repository(&self, cleanup: &MergedCleanup) -> bool {
        fn repository(job: &MergedCleanup) -> Option<&crate::git::OsDir> {
            match job {
                MergedCleanup::Remove(checkout) | MergedCleanup::DeleteBranch(checkout) => {
                    Some(&checkout.location.common_dir)
                }
                MergedCleanup::Confirm { .. }
                | MergedCleanup::Kept(_)
                | MergedCleanup::CloseRow(_) => None,
            }
        }
        let Some(common) = repository(cleanup) else {
            return false;
        };
        self.workers
            .values()
            .any(|(job, _, _)| repository(job) == Some(common))
    }

    fn start(
        &mut self,
        id: WorktreeId,
        cleanup: &MergedCleanup,
        core: &SyncSender<core::Command>,
        layouts: &SyncSender<layouts::Command>,
        prune_config: &PruneConfig,
    ) {
        assert!(self.workers.len() < CLEANUP_WORKERS_MAX);
        assert!(!self.holds(id, cleanup.folder()));
        assert!(cleanup.is_active());
        let action = cleanup.clone();
        let rules = match cleanup {
            MergedCleanup::Remove(checkout) => {
                Some(prune_config.rules_for_common(&checkout.location.common_dir))
            }
            MergedCleanup::Confirm { .. }
            | MergedCleanup::Kept(_)
            | MergedCleanup::DeleteBranch(_)
            | MergedCleanup::CloseRow(_) => None,
        };
        let layouts = layouts.clone();
        let core = core.clone();
        let started_gen = self.config_generation;
        let worker = thread::Builder::new()
            .name("merged worktree cleanup".to_owned())
            .spawn(move || {
                panics::contained(|| clean(id, &action, rules.as_ref(), &core, &layouts))
                    .unwrap_or_else(|_| {
                        flow_said(action.folder().as_str(), "merged worktree cleanup panicked");
                        Outcome::Settled
                    })
            });
        match worker {
            Ok(worker) => {
                self.workers
                    .insert(id, (cleanup.clone(), started_gen, worker));
            }
            Err(error) => {
                flow_said(
                    cleanup.folder().as_str(),
                    &format!("could not start merged worktree cleanup: {error}"),
                );
                self.retries.insert(id, Instant::now() + LAND_POLL_INTERVAL);
            }
        }
    }
}

fn confirm(folder: &Dir, submitted: &SubmittedMerge) -> Outcome {
    match github::confirm_merge(&submitted.pr, &submitted.head) {
        Ok(MergeConfirmation::Merged) => Outcome::Confirmed,
        Ok(MergeConfirmation::NotMerged) => {
            flow_said(
                folder.as_str(),
                "worktree kept: GitHub did not confirm the submitted merge",
            );
            Outcome::Settled
        }
        Ok(MergeConfirmation::Pending) => Outcome::Retry(LAND_POLL_INTERVAL),
        Err(error) => {
            let wait = error
                .rate_limited()
                .map_or(GITHUB_WATCH_INTERVAL, |hit| hit.retry_after);
            flow_said(
                submitted.pr.url(),
                &format!("waiting for merge confirmation: {error}"),
            );
            Outcome::Retry(wait)
        }
    }
}

fn clean(
    id: WorktreeId,
    cleanup: &MergedCleanup,
    rules: Option<&RebuildableRules>,
    core: &SyncSender<core::Command>,
    layouts: &SyncSender<layouts::Command>,
) -> Outcome {
    let folder = cleanup.folder();
    match cleanup {
        MergedCleanup::Confirm { submitted, .. } => confirm(folder, submitted),
        MergedCleanup::Kept(_) => Outcome::Kept,
        MergedCleanup::Remove(checkout) => {
            let ready = layouts::ask(layouts, |answer| {
                layouts::Command::CanRemoveMergedWorktree {
                    worktree: id,
                    folder: folder.clone(),
                    answer,
                }
            });
            match ready {
                Some(Ok(layouts::MergedRow::Ready)) => {}
                Some(Ok(layouts::MergedRow::Gone)) => return Outcome::Removed,
                Some(Ok(layouts::MergedRow::Keep)) => {
                    flow_said(
                        folder.as_str(),
                        "merged worktree kept: its row changed or a terminal is busy",
                    );
                    return Outcome::Kept;
                }
                Some(Err(_)) | None => return Outcome::Retry(LAND_POLL_INTERVAL),
            }
            let Some(local) = core::ask(core, core::Command::HostLocal) else {
                return Outcome::Retry(LAND_POLL_INTERVAL);
            };
            let occupied = prunes::Lunes::running().and_then(|lunes| {
                prunes::Occupied::with_closing_row(&local.into_local(), lunes, Some(id))
            });
            let occupied = match occupied {
                Ok(occupied) => occupied,
                Err(why) => {
                    flow_said(
                        folder.as_str(),
                        &format!("cannot verify merged worktree occupancy: {why}"),
                    );
                    return Outcome::Retry(GITHUB_WATCH_INTERVAL);
                }
            };
            let default_rules = RebuildableRules::default();
            let rules = rules.unwrap_or(&default_rules);
            match prunes::remove_landed(checkout, &occupied, rules) {
                Err(why) => {
                    flow_said(folder.as_str(), &format!("merged worktree kept: {why}"));
                    Outcome::Kept
                }
                Ok(()) => Outcome::Removed,
            }
        }
        MergedCleanup::DeleteBranch(checkout) => match prunes::delete_landed_branch(checkout) {
            Ok(()) => Outcome::BranchSettled,
            Err(BranchError::Kept(why)) => {
                flow_said(folder.as_str(), &why);
                Outcome::BranchSettled
            }
            Err(BranchError::Retry(why)) => {
                flow_said(
                    folder.as_str(),
                    &format!("retrying local branch cleanup: {why}"),
                );
                Outcome::Retry(LAND_POLL_INTERVAL)
            }
        },
        MergedCleanup::CloseRow(folder) => {
            let closed = layouts::ask(layouts, |answer| layouts::Command::CloseMergedWorktree {
                worktree: id,
                folder: folder.clone(),
                answer,
            })
            .ok_or_else(|| "layouts stopped".to_owned())
            .and_then(|closed| closed.map(drop).map_err(crate::projects::Failed::said));
            match closed {
                Ok(()) => Outcome::Settled,
                Err(why) => {
                    flow_said(
                        folder.as_str(),
                        &format!("closing merged worktree row failed, retrying: {why}"),
                    );
                    Outcome::Retry(LAND_POLL_INTERVAL)
                }
            }
        }
    }
}

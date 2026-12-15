use std::collections::BTreeMap;
use std::fs;
use std::io;
use std::sync::mpsc::SyncSender;
use std::thread::{self, JoinHandle};
use std::time::{Duration, Instant};

use lune_domain::flows::{FlowRegistry, LandingCheckout, SubmittedMerge};
use lune_domain::projects::{Dir, WorktreeId};
use lune_protocol::github::State;

use super::{GITHUB_WATCH_INTERVAL, LAND_POLL_INTERVAL, flow_said, worktrees::Worktrees};
use crate::prunes::{self, Came};
use crate::{github, layouts};

#[derive(Default)]
pub(super) struct Cleanups {
    jobs: BTreeMap<WorktreeId, Job>,
}

struct Job {
    folder: Dir,
    state: JobState,
}

enum JobState {
    Working(JoinHandle<Outcome>),
    Retry(Retry, Instant),
}

#[derive(Clone, Copy)]
enum Retry {
    ConfirmMerge,
    CloseRow,
}

enum Outcome {
    Settled,
    Retry(Retry, Duration),
}

impl Cleanups {
    pub(super) fn holds(&self, folder: &Dir) -> bool {
        self.jobs.values().any(|job| {
            job.folder == *folder && !matches!(job.state, JobState::Retry(Retry::ConfirmMerge, _))
        })
    }

    pub(super) fn sweep(
        &mut self,
        registry: &mut FlowRegistry,
        worktrees: &Worktrees,
        layouts: &SyncSender<layouts::Command>,
    ) -> bool {
        let ready: Vec<_> = self
            .jobs
            .extract_if(.., |_, job| match &job.state {
                JobState::Working(worker) => worker.is_finished(),
                JobState::Retry(_, due) => *due <= Instant::now(),
            })
            .collect();
        let mut changed = false;
        for (id, job) in ready {
            match job.state {
                JobState::Working(worker) => {
                    match worker.join().expect("a merged worktree worker finished") {
                        Outcome::Settled => changed |= registry.settle_merged_checkout(id),
                        Outcome::Retry(retry, wait) => {
                            self.jobs.insert(
                                id,
                                Job {
                                    state: JobState::Retry(retry, Instant::now() + wait),
                                    ..job
                                },
                            );
                        }
                    }
                }
                JobState::Retry(Retry::CloseRow, _)
                    if worktrees.folder(id) == Some(&job.folder) =>
                {
                    self.start(id, job.folder, None, layouts);
                }
                JobState::Retry(_, _) => {}
            }
        }
        for (id, run) in registry.iter() {
            if let Some(checkout) = run.merged_checkout()
                && let Some(folder) = worktrees.folder(id)
                && !self.jobs.contains_key(&id)
                && !self.holds(folder)
            {
                self.start(id, folder.clone(), Some(checkout.clone()), layouts);
            }
        }
        changed
    }

    fn start(
        &mut self,
        id: WorktreeId,
        folder: Dir,
        checkout: Option<LandingCheckout>,
        layouts: &SyncSender<layouts::Command>,
    ) {
        let dir = folder.clone();
        let layouts = layouts.clone();
        let worker = thread::Builder::new()
            .name("merged worktree cleanup".to_owned())
            .spawn(move || clean(id, &dir, checkout.as_ref(), &layouts));
        match worker {
            Ok(worker) => {
                self.jobs.insert(
                    id,
                    Job {
                        folder,
                        state: JobState::Working(worker),
                    },
                );
            }
            Err(error) => flow_said(
                folder.as_str(),
                &format!("could not start merged worktree cleanup: {error}"),
            ),
        }
    }
}

fn confirmed(common_dir: &str, submitted: &SubmittedMerge) -> Result<(), Outcome> {
    let checked = Dir::parse(common_dir)
        .map_err(github::GitHubError::Failed)
        .and_then(|repo| github::pull_for_cleanup(&repo, &submitted.pr));
    match checked {
        Ok(Some(pull))
            if pull.pull_request.page.same_repository(&submitted.pr)
                && pull.pull_request.number() == submitted.pr.number()
                && pull.head == submitted.head =>
        {
            match pull.pull_request.state {
                State::Merged => Ok(()),
                State::Open { .. } => Err(Outcome::Retry(Retry::ConfirmMerge, LAND_POLL_INTERVAL)),
                State::Closed => Err(Outcome::Settled),
            }
        }
        Ok(_) => Err(Outcome::Settled),
        Err(error) => {
            let wait = error
                .rate_limited()
                .map_or(GITHUB_WATCH_INTERVAL, |hit| hit.retry_after);
            flow_said(
                submitted.pr.url(),
                &format!("waiting for merge confirmation: {error}"),
            );
            Err(Outcome::Retry(Retry::ConfirmMerge, wait))
        }
    }
}

fn clean(
    id: WorktreeId,
    folder: &Dir,
    checkout: Option<&LandingCheckout>,
    layouts: &SyncSender<layouts::Command>,
) -> Outcome {
    if let Some(checkout) = checkout {
        if let Some(submitted) = &checkout.submitted
            && let Err(next) = confirmed(&checkout.common_dir, submitted)
        {
            if matches!(next, Outcome::Settled) {
                flow_said(
                    folder.as_str(),
                    "worktree kept: GitHub did not confirm the submitted merge",
                );
            }
            return next;
        }
        match layouts::ask(layouts, |answer| layouts::Command::WorktreeFolder {
            worktree: id,
            answer,
        }) {
            Some(Ok(current)) if current.dir == *folder => {}
            Some(Ok(_) | Err(layouts::Unrooted::Unknown(_))) => return Outcome::Settled,
            Some(Err(layouts::Unrooted::Unkept(_))) | None => {
                return Outcome::Retry(Retry::ConfirmMerge, LAND_POLL_INTERVAL);
            }
        }
        match prunes::remove_landed(folder, checkout) {
            Came::Stays(why) => {
                flow_said(folder.as_str(), &format!("merged worktree kept: {why}"));
                return Outcome::Settled;
            }
            Came::WentBut(why) => flow_said(folder.as_str(), &why),
            Came::Gone => {}
        }
    }
    let closed = match fs::symlink_metadata(folder) {
        Err(error) if error.kind() == io::ErrorKind::NotFound => {
            layouts::ask(layouts, |answer| layouts::Command::CloseMergedWorktree {
                worktree: id,
                folder: folder.clone(),
                answer,
            })
            .ok_or_else(|| "layouts stopped".to_owned())
            .and_then(|closed| closed.map(drop).map_err(crate::projects::Failed::said))
        }
        Err(error) => Err(error.to_string()),
        Ok(_) => {
            flow_said(
                folder.as_str(),
                "keeping sidebar row: the worktree folder was recreated",
            );
            return Outcome::Settled;
        }
    };
    if let Err(why) = closed {
        flow_said(
            folder.as_str(),
            &format!("closing merged worktree row failed, retrying: {why}"),
        );
        return Outcome::Retry(Retry::CloseRow, LAND_POLL_INTERVAL);
    }
    Outcome::Settled
}

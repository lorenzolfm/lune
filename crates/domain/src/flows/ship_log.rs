use lune_protocol::github::PullPage;
use serde::{Deserialize, Serialize};

use super::{
    Dependency, FlowDone, FlowPhase, FlowRegistry, FlowRun, HeldLand, LandState, REASON_BYTES_MAX,
    WorktreeId, clamp_bytes,
};

pub const LOG_LINE_BYTES_MAX: usize = 2 * REASON_BYTES_MAX;

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum LogTone {
    Working,
    Waiting,
    NeedsYou,
    Done,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct LogLine {
    tone: LogTone,
    said: String,
}

impl LogLine {
    #[must_use]
    pub fn of(tone: LogTone, said: &str) -> LogLine {
        let said = clamp_bytes(said, LOG_LINE_BYTES_MAX);
        assert!(!said.is_empty(), "a line of a ship's log says something");
        LogLine { tone, said }
    }

    #[must_use]
    pub const fn tone(&self) -> LogTone {
        self.tone
    }

    #[must_use]
    pub fn said(&self) -> &str {
        &self.said
    }
}

impl FlowRegistry {
    #[must_use]
    pub fn log_line(&self, worktree: WorktreeId) -> Option<LogLine> {
        let run = self.flows.get(&worktree).filter(|run| run.is_ship())?;
        if let Some(waits) = self.queue_said(worktree) {
            let said = format!("Waiting to start · {waits}");
            return Some(LogLine::of(LogTone::Waiting, &said));
        }
        if let Some(wait) = run.network_wait() {
            let said = format!("Waiting for the network · {}", wait.why());
            return Some(LogLine::of(LogTone::Waiting, &said));
        }
        let in_line = self
            .ahead_said(worktree, run)
            .or_else(|| self.line_detail(worktree, run));
        run.log_line(in_line.as_deref())
    }
}

impl FlowRun {
    fn log_line(&self, in_line: Option<&str>) -> Option<LogLine> {
        let stage = format!(
            "{} {}",
            self.current_step(),
            self.current_stage().label.as_str()
        );
        let agent = self.harness().program();
        let (tone, said) = match &self.phase {
            FlowPhase::Queued { .. } => (LogTone::Waiting, "Waiting to start".to_owned()),
            FlowPhase::CatchingUp => (
                LogTone::Working,
                "Bringing the branch up to its base".to_owned(),
            ),
            FlowPhase::OpeningInteractive { .. } | FlowPhase::RunningStage(_) => {
                (LogTone::Working, format!("{stage} · running on {agent}"))
            }
            FlowPhase::WaitingInteractive { .. } => (
                LogTone::NeedsYou,
                format!("{stage} · {agent} is open for you; go on from the menu once it is done"),
            ),
            FlowPhase::CheckingStage(_) => (
                LogTone::Working,
                format!("{stage} ended · checking its work"),
            ),
            FlowPhase::StoppingForTakeOver { .. } => (
                LogTone::Working,
                format!("{stage} · stopping for you to take over"),
            ),
            FlowPhase::Paused(paused) if paused.is_taken_over() => (
                LogTone::NeedsYou,
                format!("Taken over · {}", self.pause_said(paused)),
            ),
            FlowPhase::Paused(paused) => {
                let (label, why) = (paused.reason.label(), self.pause_said(paused));
                let said = if why.starts_with(label) {
                    format!("Paused · {why}")
                } else {
                    format!("Paused, {label} · {why}")
                };
                (LogTone::NeedsYou, said)
            }
            FlowPhase::ConfirmingMerge { turn, .. } => (
                LogTone::NeedsYou,
                format!("Ready to merge, once you say so · {}", turn.pr.url()),
            ),
            FlowPhase::HeldLand { hold, .. } => match hold {
                HeldLand::Manual { reason: Some(why) } => (
                    LogTone::NeedsYou,
                    self.with_page(&format!("Held before land · {}", why.as_str())),
                ),
                HeldLand::Manual { reason: None } => {
                    (LogTone::NeedsYou, self.with_page("Held before land"))
                }
                HeldLand::After(Dependency::PullRequest { pr }) => (
                    LogTone::Waiting,
                    format!("Held before land · waiting for {} to merge", pr.url()),
                ),
                HeldLand::After(Dependency::Worktree { label, .. }) => (
                    LogTone::Waiting,
                    format!("Held before land · waiting for {label} to land"),
                ),
                HeldLand::WaitingSlot(Dependency::PullRequest { pr }) => (
                    LogTone::Waiting,
                    format!("Waiting for a free slot to land · {} merged", pr.url()),
                ),
                HeldLand::WaitingSlot(Dependency::Worktree { label, .. }) => (
                    LogTone::Waiting,
                    format!("Waiting for a free slot to land · {label} landed"),
                ),
            },
            FlowPhase::Landing(land) => return self.landing_line(land, in_line, agent),
            FlowPhase::Done(FlowDone::Merged) => (LogTone::Done, self.with_page("Landed")),
            FlowPhase::Done(FlowDone::PrOpen) => (
                LogTone::Done,
                self.with_page("Done, pull request left open"),
            ),
            FlowPhase::Done(FlowDone::Reviewed) => return None,
        };
        Some(LogLine::of(tone, &said))
    }

    fn landing_line(
        &self,
        land: &LandState,
        in_line: Option<&str>,
        agent: &str,
    ) -> Option<LogLine> {
        let placed = |what: &str| match in_line {
            Some(place) => (LogTone::Waiting, format!("{what} · {place}")),
            None => (LogTone::Waiting, what.to_owned()),
        };
        let together = |riders: usize| format!("{} pull requests", riders + 1);
        let (tone, said) = match land {
            LandState::Pushing { .. } => (LogTone::Working, "Pushing the branch".to_owned()),
            LandState::WaitingPush { .. } => placed("In line to push"),
            LandState::WaitingTurn { .. } => placed("In line to land"),
            LandState::WaitingPr { turn, .. } if turn.awaits() => placed("In line to land"),
            LandState::WaitingPr { .. } if self.last_pr_url().is_none() => {
                (LogTone::Working, "Looking at the pull request".to_owned())
            }
            LandState::WaitingPr { .. } => (LogTone::Waiting, self.with_page("Waiting for CI")),
            LandState::ReconcilingRemoteHead { .. } => return None,
            LandState::Rebasing { .. } => (LogTone::Working, "Rebasing".to_owned()),
            LandState::ResolvingRebase { onto, .. } => (
                LogTone::Working,
                format!("Rebasing onto {onto} · {agent} resolves the conflicts"),
            ),
            LandState::CheckingRebase { onto, .. } => (
                LogTone::Working,
                format!("Rebasing onto {onto} · checking the result"),
            ),
            LandState::PushingRebase { .. } => {
                (LogTone::Working, "Pushing the rebased branch".to_owned())
            }
            LandState::StackingBatch { riders, .. } => (
                LogTone::Working,
                format!("Stacking {} to land together", together(riders.len())),
            ),
            LandState::WaitingBatchPr { riders, .. } => {
                let said = format!("Waiting for CI of {} together", together(riders.len()));
                (LogTone::Waiting, self.with_page(&said))
            }
            LandState::MergingBatch { riders, .. } => (
                LogTone::Working,
                format!("Merging {} together", together(riders.len())),
            ),
            LandState::InBatch { .. } => placed("Waiting for CI"),
            LandState::FetchingChecks { .. } => (
                LogTone::Working,
                self.with_page("CI failed, reading what went wrong"),
            ),
            LandState::FixingChecks { .. } => {
                (LogTone::Working, format!("CI failed · {agent} fixes it"))
            }
            LandState::CheckingFixChecks { .. } => {
                (LogTone::Working, "CI's fix ended · checking it".to_owned())
            }
            LandState::Merging { .. } => (LogTone::Working, self.with_page("Merging")),
        };
        Some(LogLine::of(tone, &said))
    }

    fn with_page(&self, what: &str) -> String {
        match self.last_pr_url().map(PullPage::url) {
            Some(url) => format!("{what} · {url}"),
            None => what.to_owned(),
        }
    }
}

mod cleanup;
pub mod config;
mod harnesses;
pub mod ops;
pub mod review_store;
pub mod shared_turn;
pub mod ship_log;
mod ship_steps;
pub mod store;
mod titles;
mod tracked;
mod worktrees;

use std::collections::{BTreeMap, BTreeSet, VecDeque};
use std::fmt;
use std::fs;
use std::io;
use std::num::{NonZeroU32, NonZeroU64};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicU64, AtomicUsize, Ordering};
use std::sync::mpsc::{self, Receiver, RecvTimeoutError, SyncSender, TryRecvError, TrySendError};
use std::sync::{Arc, Mutex, PoisonError};
use std::thread;
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use lune_domain::agent::FlowHarness;
use lune_domain::flows::{
    AgentQuotaLimit, AgentStage, Alerted, AuditOutcome, BatchMember, BatchStackOutcome,
    DependencySummary, Effort, FLOW_NAME_DEFAULT, FLOW_NAME_FIX, FLOW_NAME_REVIEW, FLOWS_MAX,
    FlowBadgeKind, FlowControl, FlowEffect, FlowEntry, FlowEvent, FlowMode, FlowPhase, FlowPlace,
    FlowPolicy, FlowRegistry, FlowRun, FlowSpec, FlowStatus, FlowSummary, GitHubLimit, GitOid,
    Handoff, HarnessSwitch, LAND_BATCH_MAX, LandHold, LandHoldChange, LateView, MergeMethod,
    MergeOutcome, MoveTo, PR_INDEX_SECS_MAX, PR_UNKNOWN_GAP_SECS_MAX, PR_UNKNOWN_SNAPSHOTS_MIN,
    PauseReason, PullNamed, RemoteHeadOutcome, ReportStepEffect, ReviewContext, ReviewFixContext,
    ReviewSkills, ReviewStage, STEP_STAMP_ENV, STEP_SUBJECT_ENV, SessionId, SharedRepository,
    ShipReviewSkills, StackedMember, StartGate, StartTerms, StepFailure, StepLimits,
    StepLimitsUpdate, StepPromptText, StepSaid, StepStamp, TakeOverConfirmed, TakeOverOpens,
    TerminalExit, TurnHeard, TurnNeed, TurnStanding, TurnWait, UnattendedStage, review_stages_for,
    step_and_skill, utc_day_clock,
};
use lune_domain::harnesses::{
    AGENT_QUOTA_FALLBACK_WAIT_SECS, HarnessChoice, HarnessConfig, HarnessPolicy,
    HarnessQuotaSnapshot, HarnessStatus, QuotaMoveDecision, QuotaWakeDecision,
    choose_after_quota_wait, choose_for_next_step, choose_for_quota_move, choose_for_start,
    wait_until_for,
};
#[cfg(test)]
use lune_domain::harnesses::{AGENT_QUOTA_RESET_SPARE_SECS, AGENT_QUOTA_WAIT_SECS_MAX};
use lune_domain::projects::{Argv, Dir, ProjectId, ViewId, WorktreeId};
use lune_domain::reviews::ReviewArtifact;
use lune_protocol::env::{MuxEnv, MuxEnvVar};
use lune_protocol::github::{GitHubIssuePage, GitHubPullPage, PullPage};
#[cfg(test)]
use lune_protocol::telemetry::AgentUsage;
use tokio::runtime::Handle;
use tokio::sync::oneshot;

use crate::agy_auth::{AuthEnv, AuthResolution};
use crate::api;
use crate::core;
use crate::github::{self, quota};
use crate::journal::{self, Kind, Noted};
use crate::layouts::{self, FlowOpen, Home, Rooted};
use crate::log;
use crate::panics::{self, Panicked};
use crate::projects::Revision;
use crate::restart::{RestartFailure, SideOutcome};

pub use self::cleanup::ActiveCleanups;
use self::config::{LoadedFlows, StampedConfig};
use self::ship_log::{ShipLogs, StepOrder};
use self::store::FlowStore;
use self::titles::{PullsHeard, Titles};
use self::tracked::Tracked;
use self::worktrees::{Seen, Snapshot, Worktrees};

const COMMANDS_MAX: usize = 64;

const WORKERS_MAX: usize = FLOWS_MAX * 2;

const WORKER_QUEUE_MAX: usize = WORKERS_MAX;

const WORKER_DRAIN_MAX: usize = WORKERS_MAX;

const EFFECTS_DISPATCH_MAX: usize = 64;

const FLOW_SWEEP: Duration = Duration::from_secs(2);

const LAND_POLL_INTERVAL: Duration = Duration::from_secs(10);

const SELECTOR_CHECK_INTERVAL: Duration = Duration::from_secs(10);

const LAND_STREAMED_POLL_INTERVAL: Duration = Duration::from_secs(60);

const GITHUB_WATCH_INTERVAL: Duration = Duration::from_secs(60);

pub(crate) const ASK_PATIENCE: Duration = Duration::from_secs(10);

const UNCLAIMED_EXITS_MAX: usize = 64;

const TAKEOVER_WAIT_POLL: Duration = Duration::from_millis(200);

const TAKEOVER_WAIT_POLLS_MAX: u32 = 50;

const RESTART_RESUME_BATCH_MAX: usize = 2;

const RESTART_RESUME_PACE: Duration = Duration::from_secs(2);

const RESTART_RECOVERY_POLL: Duration = Duration::from_millis(200);

const RESTART_ORPHAN_CLOSE_TIMEOUT: Duration = Duration::from_secs(15);

const ORPHAN_LEAVES_ITSELF: Duration = Duration::from_secs(8);

const MUX_PROBE_ATTEMPTS_MAX: u32 = 15;

const MUX_LOOKED_ATTEMPTS_MAX: u32 = 150;

const NETWORK_RETRY_REFUSAL: &str =
    "a network retry is already in flight; wait for it to finish, or abort the flow";

const STEP_OPENING_REFUSAL: &str =
    "a step is still opening in this worktree; wait for its view to show, or abort the flow";

const EARLIER_STEP_OPENING_REFUSAL: &str =
    "an earlier flow's step is still opening in this worktree; wait for its view to close";

const _: () = assert!(COMMANDS_MAX > 0);
const _: () = assert!(WORKERS_MAX >= FLOWS_MAX);
const _: () = assert!(
    crate::agy_auth::AuthEnvVar::ALL.len() + 2 <= lune_protocol::MUX_ENV_VARS_MAX,
    "a step can pass its stamp and subject alongside all harness auth variables"
);
const _: () = assert!(WORKER_QUEUE_MAX >= WORKERS_MAX);
const _: () = assert!(WORKER_DRAIN_MAX > 0);
const _: () = assert!(EFFECTS_DISPATCH_MAX > 0);
const _: () = assert!(FLOW_SWEEP.as_secs() > 0);
const _: () = assert!(LAND_POLL_INTERVAL.as_secs() >= FLOW_SWEEP.as_secs());
const _: () = assert!(SELECTOR_CHECK_INTERVAL.as_secs() >= FLOW_SWEEP.as_secs());
const _: () = assert!(GITHUB_WATCH_INTERVAL.as_secs() > LAND_POLL_INTERVAL.as_secs());
const _: () =
    assert!(LAND_POLL_INTERVAL.as_secs() * PR_UNKNOWN_SNAPSHOTS_MIN as u64 <= PR_INDEX_SECS_MAX);
const _: () = assert!(LAND_POLL_INTERVAL.as_secs() * 3 <= PR_UNKNOWN_GAP_SECS_MAX);
const _: () = assert!(ASK_PATIENCE.as_secs() > 0);
const _: () = assert!(UNCLAIMED_EXITS_MAX > 0);
const _: () = assert!(TAKEOVER_WAIT_POLLS_MAX > 0);
const _: () = assert!(RESTART_RESUME_BATCH_MAX > 0);
const _: () = assert!(RESTART_RESUME_BATCH_MAX <= FLOWS_MAX);
const _: () = assert!(RESTART_RESUME_PACE.as_millis() > 0);
const _: () = assert!(RESTART_RECOVERY_POLL.as_millis() > 0);
const _: () = assert!(RESTART_ORPHAN_CLOSE_TIMEOUT.as_secs() > ORPHAN_LEAVES_ITSELF.as_secs());
const _: () = assert!(MUX_PROBE_ATTEMPTS_MAX > 0);
const _: () = assert!(MUX_LOOKED_ATTEMPTS_MAX > 0);

const TAKE_OVER_AUTH_ATTEMPTS_MAX: usize = 2;

const _: () = assert!(TAKE_OVER_AUTH_ATTEMPTS_MAX >= 2);

pub enum ControlRequest {
    Advance,
    AutoRest,
    Pause,
    Resume,
    RetryStep,
    SkipStep,
    TakeOver { agy_auth: Option<AuthResolution> },
    DismissNotice,
    Abort,
}

impl ControlRequest {
    #[must_use]
    pub const fn from_control(control: FlowControl) -> ControlRequest {
        match control {
            FlowControl::Advance => ControlRequest::Advance,
            FlowControl::AutoRest => ControlRequest::AutoRest,
            FlowControl::Pause => ControlRequest::Pause,
            FlowControl::Resume => ControlRequest::Resume,
            FlowControl::RetryStep => ControlRequest::RetryStep,
            FlowControl::SkipStep => ControlRequest::SkipStep,
            FlowControl::TakeOver => ControlRequest::TakeOver { agy_auth: None },
            FlowControl::DismissNotice => ControlRequest::DismissNotice,
            FlowControl::Abort => ControlRequest::Abort,
        }
    }

    #[must_use]
    fn split(self) -> (FlowControl, Option<AuthResolution>) {
        match self {
            ControlRequest::Advance => (FlowControl::Advance, None),
            ControlRequest::AutoRest => (FlowControl::AutoRest, None),
            ControlRequest::Pause => (FlowControl::Pause, None),
            ControlRequest::Resume => (FlowControl::Resume, None),
            ControlRequest::RetryStep => (FlowControl::RetryStep, None),
            ControlRequest::SkipStep => (FlowControl::SkipStep, None),
            ControlRequest::TakeOver { agy_auth } => (FlowControl::TakeOver, agy_auth),
            ControlRequest::DismissNotice => (FlowControl::DismissNotice, None),
            ControlRequest::Abort => (FlowControl::Abort, None),
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum ControlRefused {
    StepRunning(ViewId),
    Said(String),
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum BusyWait {
    Opening,
    NetworkRetry,
    StepEnding(ViewId),
    StepWithUser(ViewId),
}

impl BusyWait {
    fn refusal(self) -> ControlRefused {
        match self {
            BusyWait::Opening => ControlRefused::Said(STEP_OPENING_REFUSAL.to_owned()),
            BusyWait::NetworkRetry => ControlRefused::Said(NETWORK_RETRY_REFUSAL.to_owned()),
            BusyWait::StepEnding(view) | BusyWait::StepWithUser(view) => {
                ControlRefused::StepRunning(view)
            }
        }
    }

    fn status_note(self) -> &'static str {
        match self {
            BusyWait::Opening => "a step is still opening",
            BusyWait::NetworkRetry => "a network retry is still in flight",
            BusyWait::StepEnding(_) => "current step is still ending",
            BusyWait::StepWithUser(_) => "current step runs until you end it",
        }
    }
}

impl fmt::Display for ControlRefused {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            ControlRefused::StepRunning(view) => write!(
                f,
                "the step in view {view} is still running; wait for it to end, or abort the flow"
            ),
            ControlRefused::Said(why) => f.write_str(why),
        }
    }
}

pub enum ControlOutcome {
    Done(Box<Result<Option<api::FlowSummary>, ControlRefused>>),
    NeedsAgyAuth,
}

impl ControlOutcome {
    fn refused(why: String) -> ControlOutcome {
        ControlOutcome::done(Err(ControlRefused::Said(why)))
    }

    fn done(result: Result<Option<api::FlowSummary>, ControlRefused>) -> ControlOutcome {
        ControlOutcome::Done(Box::new(result))
    }
}

pub enum OvernightStart {
    Started,
    Held(String),
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum DependencyState {
    ActiveLanding,
    ActiveNonLanding,
    Merged,
    NoActiveFlow,
}

pub enum Command {
    OvernightLoad {
        project: Option<ProjectId>,
        answer: oneshot::Sender<Result<Vec<FlowHarness>, String>>,
    },
    StartOvernight {
        worktree: WorktreeId,
        folder: Rooted,
        admission: crate::talk::queue::Admission,
        issue: GitHubIssuePage,
        answer: oneshot::Sender<Result<OvernightStart, String>>,
    },
    Start {
        worktree: WorktreeId,
        folder: Rooted,
        flow_name: Option<String>,
        mode: FlowMode,
        harness: FlowHarness,
        harness_policy: HarnessPolicy,
        entry: FlowEntry,
        review_skills: ShipReviewSkills,
        effort: Option<Effort>,
        terms: StartTerms,
        answer: oneshot::Sender<Result<api::FlowSummary, String>>,
    },
    DependencyState {
        worktree: WorktreeId,
        answer: oneshot::Sender<DependencyState>,
    },
    FlowOfIssue {
        page: PullPage,
        answer: oneshot::Sender<Option<WorktreeId>>,
    },
    StartReview {
        worktree: WorktreeId,
        folder: Rooted,
        harness: FlowHarness,
        review: ReviewContext,
        review_skills: Option<ReviewSkills>,
        answer: oneshot::Sender<Result<api::FlowSummary, String>>,
    },
    StartReviewFix {
        worktree: WorktreeId,
        folder: Rooted,
        harness: FlowHarness,
        fix: ReviewFixContext,
        answer: oneshot::Sender<Result<api::FlowSummary, String>>,
    },
    Control {
        worktree: WorktreeId,
        folder: Option<Rooted>,
        request: ControlRequest,
        answer: oneshot::Sender<ControlOutcome>,
    },
    SetLimits {
        worktree: WorktreeId,
        folder: Rooted,
        update: StepLimitsUpdate,
        answer: oneshot::Sender<Result<api::FlowSummary, String>>,
    },
    SetHold {
        worktree: WorktreeId,
        folder: Rooted,
        hold: Option<LandHold>,
        answer: oneshot::Sender<Result<api::FlowSummary, String>>,
    },
    SetStartAfter {
        worktree: WorktreeId,
        folder: Rooted,
        gate: StartGate,
        answer: oneshot::Sender<Result<api::FlowSummary, String>>,
    },
    Move {
        worktree: WorktreeId,
        folder: Rooted,
        to: MoveTo,
        answer: oneshot::Sender<Result<api::FlowSummary, String>>,
    },
    Switch {
        worktree: WorktreeId,
        folder: Option<Rooted>,
        to: FlowHarness,
        then: FlowControl,
        answer: oneshot::Sender<Result<Option<api::FlowSummary>, String>>,
    },
    ReportStep {
        worktree: WorktreeId,
        folder: Rooted,
        reason: StepSaid,
        step_stamp: StepStamp,
        answer: oneshot::Sender<Result<api::ReportFlowStepResponse, String>>,
    },
    List {
        answer: oneshot::Sender<api::ListFlowsResponse>,
    },
    HarnessQuotas {
        answer: oneshot::Sender<Vec<api::HarnessQuotaStatus>>,
    },
    ActiveCleanups {
        answer: oneshot::Sender<ActiveCleanups>,
    },
    ShipUnstarted {
        worktree: WorktreeId,
        why: String,
    },
    TerminalExited {
        view: ViewId,
        exit: TerminalExit,
    },
    WorktreesKnown {
        dirs: BTreeMap<WorktreeId, Home>,
        revision: Revision,
    },
    AgentSessions(BTreeMap<ViewId, String>),
    AttachReviewWatch(SyncSender<crate::review_watch::Command>),
    GitHubEvent(PullPage),
    MuxReplaced {
        lost_views: BTreeSet<ViewId>,
    },
}

#[derive(Clone)]
pub struct Wake {
    commands: SyncSender<Command>,
    watched: Arc<Mutex<Vec<(PullPage, bool)>>>,
    pulls_named: PullsHeard,
}

impl Wake {
    pub(crate) fn name_pulls(&self, pulls: BTreeMap<Dir, PullNamed>) {
        self.pulls_named.tell(pulls);
    }

    pub fn event_on(&self, page: &PullPage) {
        match self.commands.try_send(Command::GitHubEvent(page.clone())) {
            Ok(()) | Err(TrySendError::Disconnected(_)) => {}
            Err(TrySendError::Full(_)) => {
                log::say(&format!(
                    "flows holds {COMMANDS_MAX} commands already: {} waits for poll",
                    page.url()
                ));
            }
        }
    }

    #[must_use]
    pub fn watched_pulls(&self) -> Vec<(PullPage, bool)> {
        self.watched
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .clone()
    }
}

#[derive(Clone, Debug)]
enum MergeKind {
    Single,
    Batch { riders: Vec<StackedMember> },
}

#[derive(Clone, Debug)]
struct MergeDispatch {
    pr_url: PullPage,
    merge_method: MergeMethod,
    expected_head: GitOid,
    kind: MergeKind,
}

impl MergeDispatch {
    fn single(pr_url: PullPage, merge_method: MergeMethod, expected_head: GitOid) -> MergeDispatch {
        MergeDispatch {
            pr_url,
            merge_method,
            expected_head,
            kind: MergeKind::Single,
        }
    }

    fn batch(
        pr_url: PullPage,
        merge_method: MergeMethod,
        expected_head: GitOid,
        riders: Vec<StackedMember>,
    ) -> MergeDispatch {
        assert!(!riders.is_empty(), "a batch merge has at least one rider");
        assert!(
            riders.len() < LAND_BATCH_MAX,
            "a batch merge stays within LAND_BATCH_MAX"
        );
        MergeDispatch {
            pr_url,
            merge_method,
            expected_head,
            kind: MergeKind::Batch { riders },
        }
    }

    fn into_flow_effect(self, worktree: WorktreeId) -> FlowEffect {
        match self.kind {
            MergeKind::Single => FlowEffect::MergePr {
                worktree,
                pr_url: self.pr_url,
                merge_method: self.merge_method,
                expected_head: self.expected_head,
            },
            MergeKind::Batch { riders } => FlowEffect::MergeBatch {
                worktree,
                pr_url: self.pr_url,
                merge_method: self.merge_method,
                expected_head: self.expected_head,
                riders,
            },
        }
    }

    fn run(
        &self,
        dir: &Dir,
        check_arrived: bool,
        still_current: impl Fn() -> bool,
    ) -> Result<MergeOutcome, github::RateLimitHit> {
        match &self.kind {
            MergeKind::Single => ops::merge_pr_checked(
                dir,
                &self.pr_url,
                self.merge_method,
                &self.expected_head,
                check_arrived,
                still_current,
            ),
            MergeKind::Batch { riders } => ops::merge_batch_checked(
                dir,
                &self.pr_url,
                self.merge_method,
                &self.expected_head,
                riders,
                check_arrived,
                still_current,
            ),
        }
    }
}

#[derive(Clone, Debug)]
enum RetryableGitHub {
    CheckStagePostConditions {
        require_open_pr: bool,
    },
    RunRebase,
    StackBatch {
        pr_url: PullPage,
        riders: Vec<BatchMember>,
        replacing_head: Option<GitOid>,
    },
    KeepChecks {
        pr_url: PullPage,
    },
    CheckFixChecksPostConditions {
        previous_head: GitOid,
    },
    Merge(MergeDispatch),
    PollPr,
    CheckDependency {
        pr: PullPage,
    },
    PushIfAhead {
        mark_ready: Option<PullPage>,
    },
}

struct PendingGitHubRetry {
    generation: NonZeroU64,
    retry_at: Instant,
    retry_at_secs: u64,
    why: String,
    effect: RetryableGitHub,
}

#[derive(Clone, Debug, PartialEq, Eq)]
enum SessionOut {
    Awaited { resumed: Option<SessionId> },
    Settled,
}

#[derive(Clone, Debug, PartialEq, Eq)]
struct StepRunFiles {
    stamp: StepStamp,
    files: ops::StepFiles,
    session: SessionOut,
    prior_text_outs: Vec<PathBuf>,
    output_view: Option<ViewId>,
}

impl StepRunFiles {
    fn all_text_outs(&self) -> Vec<PathBuf> {
        let mut paths = self.prior_text_outs.clone();
        if let Some(current) = &self.files.text_out {
            paths.push(current.clone());
        }
        paths
    }
}

struct WorkerDone {
    worktree: WorktreeId,
    generation: NonZeroU64,
    report: WorkerReport,
    slot: Option<WorkerSlot>,
}

enum WorkerReport {
    PrPoll(Option<FlowEvent>),
    AgentQuotaRead {
        harness: FlowHarness,
        resets_at_secs: u64,
        snapshot: HarnessQuotaSnapshot,
    },
    TrustCheck(Option<FlowEvent>),
    SelectorCheck {
        dir: Dir,
        result: Result<Option<github::LocalWorktreeIssue>, String>,
    },
    Operation(FlowEvent),
    GitHubRateLimited {
        effect: RetryableGitHub,
        hit: github::RateLimitHit,
    },
    OpenStep {
        view_name: String,
        agent: StepAgent,
        event: FlowEvent,
    },
    StepEnded(PreparedTakeOver),
    TakeOverFailed {
        why: String,
    },
    SharedTurn(shared_turn::TurnResult),
}

enum ActionGuard {
    NotNeeded,
    MustConfirm(shared_turn::TurnGuard),
    Refused(TurnWait),
    CheckLocalRepo(BTreeSet<SharedRepository>),
}

impl ActionGuard {
    fn check(&self, dir: Option<&Dir>) -> Result<(), TurnWait> {
        match self {
            ActionGuard::NotNeeded => Ok(()),
            ActionGuard::MustConfirm(guard) => guard.confirm(),
            ActionGuard::Refused(wait) => Err(wait.clone()),
            ActionGuard::CheckLocalRepo(shared) => match dir {
                None => Ok(()),
                Some(dir) => match ops::matches_shared_repository(dir, shared) {
                    Ok(true) => Err(TurnWait::Asked),
                    Ok(false) => Ok(()),
                    Err(why) => Err(TurnWait::Unreached(why)),
                },
            },
        }
    }
}

enum StepAgent {
    Interactive,
    Unattended {
        stop: PathBuf,
        order: Option<ship_steps::Order>,
    },
}

struct TakeOverTerminal {
    view_name: String,
    harness: FlowHarness,
    argv: Argv,
}

struct PreparedTakeOver {
    view_name: String,
    argv: Argv,
    auth: AuthResolution,
}

struct WorkerSlot {
    active: Arc<AtomicUsize>,
}

impl Drop for WorkerSlot {
    fn drop(&mut self) {
        let previous = self.active.fetch_sub(1, Ordering::AcqRel);
        assert!(previous > 0, "active worker count never underflows");
    }
}

fn try_acquire_worker(active: &Arc<AtomicUsize>) -> Option<WorkerSlot> {
    let acquired = active.try_update(Ordering::AcqRel, Ordering::Acquire, |current| {
        (current < WORKERS_MAX).then_some(current + 1)
    });
    acquired.ok().map(|_| WorkerSlot {
        active: Arc::clone(active),
    })
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Unreached {
    Stopped,
    TimedOut,
}

impl fmt::Display for Unreached {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Unreached::Stopped => f.write_str("the flows actor has stopped"),
            Unreached::TimedOut => write!(
                f,
                "the flows actor did not answer within {}s",
                ASK_PATIENCE.as_secs()
            ),
        }
    }
}

impl std::error::Error for Unreached {}

pub fn ask<T>(
    flows: &SyncSender<Command>,
    question: impl FnOnce(oneshot::Sender<T>) -> Command,
) -> Result<T, Unreached> {
    let (answer, answered) = oneshot::channel();
    flows
        .send(question(answer))
        .map_err(|_| Unreached::Stopped)?;
    let waited = Handle::current().block_on(tokio::time::timeout(ASK_PATIENCE, answered));
    match waited {
        Ok(Ok(answered)) => Ok(answered),
        Ok(Err(_)) => Err(Unreached::Stopped),
        Err(_) => Err(Unreached::TimedOut),
    }
}

pub fn control(
    flows: &SyncSender<Command>,
    worktree: WorktreeId,
    folder: Option<&Rooted>,
    control: FlowControl,
) -> Result<Result<Option<api::FlowSummary>, String>, Unreached> {
    let mut request = ControlRequest::from_control(control);
    for attempt in 0..TAKE_OVER_AUTH_ATTEMPTS_MAX {
        match ask(flows, |answer| Command::Control {
            worktree,
            folder: folder.cloned(),
            request,
            answer,
        })? {
            ControlOutcome::Done(result) => {
                return Ok(result.map_err(|refused| refused.to_string()));
            }
            ControlOutcome::NeedsAgyAuth => {
                assert_eq!(control, FlowControl::TakeOver);
                assert_eq!(
                    attempt, 0,
                    "NeedsAgyAuth is only returned before auth is resolved"
                );
                let resolved = crate::agy_auth::resolve_for_take_over();
                request = ControlRequest::TakeOver {
                    agy_auth: Some(resolved),
                };
            }
        }
    }
    unreachable!("second takeover attempt always carries resolved agy auth")
}

pub fn switch(
    flows: &SyncSender<Command>,
    worktree: WorktreeId,
    folder: Option<&Rooted>,
    to: FlowHarness,
    then: FlowControl,
) -> Result<Result<Option<api::FlowSummary>, String>, Unreached> {
    if !matches!(then, FlowControl::Resume | FlowControl::RetryStep) {
        return Ok(Err(format!(
            "a flow switches harness with Resume or Retry step, not {}",
            then.label()
        )));
    }
    ask(flows, |answer| Command::Switch {
        worktree,
        folder: folder.cloned(),
        to,
        then,
        answer,
    })
}

#[must_use]
pub(crate) fn open() -> Loaded {
    let (store, warning) = FlowStore::open();
    if let Some(why) = warning {
        log::say(&why);
    }
    loaded(store)
}

pub(crate) fn start(
    saved: Loaded,
    core: SyncSender<core::Command>,
    layouts: SyncSender<layouts::Command>,
    wake_github: SyncSender<()>,
    overnight: Arc<AtomicBool>,
    folders: crate::transcripts::Folders,
) -> io::Result<(SyncSender<Command>, Wake)> {
    let (send, commands) = mpsc::sync_channel(COMMANDS_MAX);
    let watched = Arc::new(Mutex::new(Vec::new()));
    let pulls_named = PullsHeard::default();
    let wake = Wake {
        commands: send.clone(),
        watched: Arc::clone(&watched),
        pulls_named: pulls_named.clone(),
    };
    let stamped_config = config::load_with_stamp();
    log_config_warnings(&stamped_config.loaded.warnings);
    let Loaded {
        store,
        mut registry,
        warning: load_warning,
        persist_blocked,
    } = saved;
    match store.clear_run_dir() {
        Ok(0) => {}
        Ok(cleared) => log::say(&format!("flows cleared {cleared} files of earlier steps")),
        Err(why) => log::say(&format!("flows could not clear earlier step files: {why}")),
    }
    let restart = registry.on_daemon_restarted_detailed();
    match store.clear_pi_sessions_except(&pi_sessions_kept(&registry)) {
        Ok(0) => {}
        Ok(cleared) => log::say(&format!(
            "flows cleared {cleared} pi sessions no flow holds"
        )),
        Err(why) => log::say(&format!("flows could not clear old pi sessions: {why}")),
    }
    let restarted = restart.changed;
    let mut actor = Actor::new(registry, store, stamped_config, core, layouts, wake_github);
    actor.folders = folders;
    if let Err(why) = actor.ship_logs.void_all() {
        log::say(&format!("ships' logs keep earlier orders: {why}"));
    }
    actor.watched_pulls = watched;
    actor.titles = Titles::hearing(pulls_named);
    actor.sync_watched_pulls();
    actor.hold_alerts(restart.effects);
    actor.begin_restart_recovery(restart.to_resume, restart.limit_reached);
    actor.stages_said = actor.stages();
    actor.dirty = restarted;
    actor.load_warning = load_warning;
    actor.persist_blocked = persist_blocked;
    thread::Builder::new()
        .name("flows".to_owned())
        .spawn(move || run(actor, &commands, &overnight))?;
    Ok((send, wake))
}

fn pi_sessions_kept(registry: &FlowRegistry) -> Vec<PathBuf> {
    registry
        .iter()
        .flat_map(|(_, run)| {
            let held = run
                .resume_session()
                .filter(|_| run.harness() == FlowHarness::Pi);
            let past = run
                .past_steps()
                .iter()
                .filter(|step| step.ran_on(run.harness()) == FlowHarness::Pi)
                .map(|step| &step.session_id);
            held.into_iter().chain(past)
        })
        .map(|session| PathBuf::from(session.as_str()))
        .collect()
}

fn write_stop(stop: &Path) -> Result<(), String> {
    fs::write(stop, b"").map_err(|error| format!("{}: {error}", stop.display()))
}

pub(crate) struct Loaded {
    store: FlowStore,
    registry: FlowRegistry,
    warning: Option<String>,
    persist_blocked: bool,
}

impl Loaded {
    #[must_use]
    pub(crate) fn ship_steps(&self) -> BTreeMap<WorktreeId, ViewId> {
        assert!(self.registry.len() <= FLOWS_MAX);
        self.registry
            .iter()
            .filter_map(|(worktree, run)| Some((worktree, run.log_view()?)))
            .collect()
    }
}

fn loaded(store: FlowStore) -> Loaded {
    match store.load() {
        Ok(registry) => Loaded {
            store,
            registry,
            warning: None,
            persist_blocked: false,
        },
        Err(why) => {
            let mut persist_blocked = false;
            let kept = match store.set_aside() {
                Ok(Some(aside)) => format!("kept it as {}", aside.display()),
                Ok(None) => "it is gone".to_owned(),
                Err(unmoved) => {
                    persist_blocked = true;
                    format!("{unmoved}, so flows are not saved until it is moved")
                }
            };
            let warning = format!("flows state unreadable ({why}); {kept}");
            log::say(&warning);
            Loaded {
                store,
                registry: FlowRegistry::default(),
                warning: Some(warning),
                persist_blocked,
            }
        }
    }
}

impl Actor {
    fn new(
        mut registry: FlowRegistry,
        store: FlowStore,
        config: StampedConfig,
        core: SyncSender<core::Command>,
        layouts: SyncSender<layouts::Command>,
        wake_github: SyncSender<()>,
    ) -> Actor {
        registry.set_slots(config.loaded.slots.effective());
        registry.share_turns_in(config.loaded.shared_turns.effective());
        let prune_config = config.loaded.prune.effective();
        let harnesses_config = config.loaded.harnesses.effective();
        let state_dir = store.state_dir();
        let harness_refusals = harnesses::HarnessRefusals::open(state_dir.as_deref());
        let ship_logs = ShipLogs::in_state(state_dir.clone());
        let shared_turns = shared_turn::SharedTurns::local_in(state_dir.as_deref());
        Actor {
            registry: Tracked::of(registry),
            store,
            folders: crate::transcripts::Folders::default(),
            config: config.loaded,
            prune_config,
            harnesses_config,
            harness_refusals,
            config_stamp: config.stamp,
            #[cfg(test)]
            config_path: None,
            #[cfg(test)]
            harness_snapshot_override: None,
            core,
            layouts,
            wake_github,
            review_watch: None,
            active_review_cycles: BTreeMap::new(),
            pending_watch_notices: Vec::new(),
            cleaning: cleanup::Cleanups::default(),
            shared_turns,
            worktrees: Tracked::default(),
            generations: Tracked::default(),
            generation_cells: BTreeMap::new(),
            last_push_generation: BTreeMap::new(),
            next_generation: NonZeroU64::MIN,
            steps_opened_count: 0,
            failure_files: BTreeMap::new(),
            step_files: BTreeMap::new(),
            stop_files: BTreeMap::new(),
            step_openings: Tracked::default(),
            ship_logs,
            ship_steps: BTreeMap::new(),
            ships_noted: BTreeMap::new(),
            ship_log_unkept: BTreeSet::new(),
            shown_ship_logs: BTreeSet::new(),
            unclaimed_exits: BTreeMap::new(),
            pr_poll_in_flight: BTreeMap::new(),
            trust_check_in_flight: BTreeMap::new(),
            selector_check_in_flight: BTreeMap::new(),
            network_retry_in_flight: Tracked::default(),
            last_pr_poll: BTreeMap::new(),
            last_selector_check: BTreeMap::new(),
            github_waits: Tracked::default(),
            watched_pulls: Arc::new(Mutex::new(Vec::new())),
            titles: Titles::hearing(PullsHeard::default()),
            limit_resumes_tried: BTreeMap::new(),
            told_summaries: None,
            badges_since: BTreeMap::new(),
            stages_said: BTreeMap::new(),
            held_alerts: Vec::new(),
            workers_active: Arc::new(AtomicUsize::new(0)),
            synced_changes: None,
            dirty: false,
            load_warning: None,
            persist_blocked: false,
            persist_failure: None,
            control_failure: None,
            restart_recovery: None,
            restart_resume_pace: RESTART_RESUME_PACE,
            #[cfg(test)]
            mux_probe_override: None,
            #[cfg(test)]
            summaries_built_count: std::cell::Cell::new(0),
            #[cfg(test)]
            session_file_reads: std::cell::Cell::new(0),
            #[cfg(test)]
            selector_check_dispatches: std::cell::Cell::new(0),
        }
    }
}

fn log_config_warnings(warnings: &[String]) {
    for warning in warnings {
        log::say(&format!("flows config: {warning}"));
    }
}

fn close_flow_view(layouts: &SyncSender<layouts::Command>, view: ViewId) {
    if layouts.send(layouts::Command::CloseFlowView(view)).is_err() {
        log::say(&format!(
            "flow view {view} did not close: the layouts actor stopped"
        ));
    }
}

fn unknown_worktree(worktree: WorktreeId) -> String {
    format!("no worktree has the id {worktree}")
}

#[derive(Debug, PartialEq, Eq)]
struct AlertSaid {
    worktree: WorktreeId,
    title: String,
    detail: String,
    about: Alerted,
}

fn alerts_said(effects: Vec<FlowEffect>) -> Vec<AlertSaid> {
    effects
        .into_iter()
        .map(|effect| {
            let FlowEffect::Alert {
                worktree,
                title,
                detail,
                about,
                ..
            } = effect
            else {
                unreachable!("this event only alerts: {effect:?}");
            };
            AlertSaid {
                worktree,
                title,
                detail,
                about,
            }
        })
        .collect()
}

fn alert_kind(about: Alerted) -> Option<Kind> {
    match about {
        Alerted::Paused(_) => Some(Kind::FlowPaused),
        Alerted::Resumed => Some(Kind::FlowResumed),
        Alerted::Done(lune_domain::flows::FlowDone::Merged) => Some(Kind::FlowLanded),
        Alerted::Done(
            lune_domain::flows::FlowDone::PrOpen | lune_domain::flows::FlowDone::Reviewed,
        ) => Some(Kind::FlowDone),
        Alerted::Notice => None,
    }
}

fn control_kind(control: FlowControl) -> Option<Kind> {
    match control {
        FlowControl::Resume => Some(Kind::FlowResumed),
        FlowControl::RetryStep => Some(Kind::FlowRetried),
        FlowControl::TakeOver => Some(Kind::FlowTakenOver),
        FlowControl::Abort => Some(Kind::FlowAborted),
        FlowControl::Advance
        | FlowControl::AutoRest
        | FlowControl::Pause
        | FlowControl::SkipStep
        | FlowControl::DismissNotice => None,
    }
}

fn stage_said(summary: &FlowSummary) -> String {
    match summary.stage_skills.as_ref() {
        Some(skills) if skills.is_single() => {
            format!(
                "{} {} (skill {})",
                summary.step,
                summary.stage_label,
                skills.primary()
            )
        }
        Some(skills) => format!(
            "{} {} (skills {})",
            summary.step,
            summary.stage_label,
            skills.comma_separated()
        ),
        None => format!("{} {}", summary.step, summary.stage_label),
    }
}

fn flow_said(named: &str, what: &str) {
    log::say(&format!("flow {named}: {what}"));
}

fn mode_word(mode: FlowMode) -> &'static str {
    match mode {
        FlowMode::Interactive => "interactive",
        FlowMode::Unattended => "unattended",
    }
}

fn entry_said(entry: &FlowEntry) -> &'static str {
    match entry {
        FlowEntry::Implement { .. } => "from a prompt",
        FlowEntry::PullRequest => "on its pull request",
    }
}

enum PendingWatchNotice {
    Finished {
        pr: GitHubPullPage,
        head: lune_domain::flows::GitOid,
    },
    Stopped {
        pr: GitHubPullPage,
    },
}

fn push_watch_notice(queue: &mut Vec<PendingWatchNotice>, notice: PendingWatchNotice) {
    if queue.len() < lune_domain::review_watch::WATCHED_PRS_MAX {
        queue.push(notice);
    }
}

struct Actor {
    registry: Tracked<FlowRegistry>,
    store: FlowStore,
    folders: crate::transcripts::Folders,
    config: LoadedFlows,
    prune_config: crate::prune_config::PruneConfig,
    harnesses_config: HarnessConfig,
    harness_refusals: harnesses::HarnessRefusals,
    config_stamp: Option<config::ConfigStamp>,
    #[cfg(test)]
    config_path: Option<PathBuf>,
    #[cfg(test)]
    harness_snapshot_override: Option<HarnessQuotaSnapshot>,
    core: SyncSender<core::Command>,
    layouts: SyncSender<layouts::Command>,
    wake_github: SyncSender<()>,
    review_watch: Option<SyncSender<crate::review_watch::Command>>,
    active_review_cycles: BTreeMap<WorktreeId, (GitHubPullPage, lune_domain::flows::GitOid)>,
    pending_watch_notices: Vec<PendingWatchNotice>,
    cleaning: cleanup::Cleanups,
    shared_turns: shared_turn::SharedTurns,
    worktrees: Tracked<Worktrees>,
    generations: Tracked<BTreeMap<WorktreeId, NonZeroU64>>,
    generation_cells: BTreeMap<WorktreeId, Arc<AtomicU64>>,
    last_push_generation: BTreeMap<WorktreeId, NonZeroU64>,
    next_generation: NonZeroU64,
    steps_opened_count: u64,
    failure_files: BTreeMap<WorktreeId, PathBuf>,
    step_files: BTreeMap<WorktreeId, StepRunFiles>,
    stop_files: BTreeMap<WorktreeId, PathBuf>,
    step_openings: Tracked<BTreeMap<WorktreeId, StepOpening>>,
    ship_logs: ShipLogs,
    ship_steps: BTreeMap<WorktreeId, ship_steps::ShipStep>,
    ships_noted: BTreeMap<WorktreeId, bool>,
    ship_log_unkept: BTreeSet<WorktreeId>,
    shown_ship_logs: BTreeSet<WorktreeId>,
    unclaimed_exits: BTreeMap<ViewId, TerminalExit>,
    pr_poll_in_flight: BTreeMap<WorktreeId, NonZeroU64>,
    trust_check_in_flight: BTreeMap<WorktreeId, NonZeroU64>,
    selector_check_in_flight: BTreeMap<WorktreeId, NonZeroU64>,
    network_retry_in_flight: Tracked<BTreeMap<WorktreeId, NonZeroU64>>,
    last_pr_poll: BTreeMap<WorktreeId, Instant>,
    last_selector_check: BTreeMap<WorktreeId, Instant>,
    github_waits: Tracked<BTreeMap<WorktreeId, PendingGitHubRetry>>,
    watched_pulls: Arc<Mutex<Vec<(PullPage, bool)>>>,
    titles: Titles,
    limit_resumes_tried: BTreeMap<WorktreeId, Instant>,
    told_summaries: Option<BTreeMap<WorktreeId, api::FlowSummary>>,
    badges_since: BTreeMap<WorktreeId, BadgeSince>,
    stages_said: BTreeMap<WorktreeId, String>,
    held_alerts: Vec<AlertSaid>,
    workers_active: Arc<AtomicUsize>,
    synced_changes: Option<u64>,
    dirty: bool,
    load_warning: Option<String>,
    persist_blocked: bool,
    persist_failure: Option<String>,
    control_failure: Option<String>,
    restart_recovery: Option<RestartRecovery>,
    restart_resume_pace: Duration,
    #[cfg(test)]
    mux_probe_override: Option<Result<(), String>>,
    #[cfg(test)]
    summaries_built_count: std::cell::Cell<usize>,
    #[cfg(test)]
    session_file_reads: std::cell::Cell<usize>,
    #[cfg(test)]
    selector_check_dispatches: std::cell::Cell<usize>,
}

enum MuxProbe {
    Waiting {
        in_flight: Option<oneshot::Receiver<Result<(), String>>>,
        attempts: u32,
        looked_attempts: u32,
        next_at: Option<Instant>,
    },
    Ready,
}

impl MuxProbe {
    fn waiting() -> Self {
        Self::Waiting {
            in_flight: None,
            attempts: 0,
            looked_attempts: 0,
            next_at: None,
        }
    }

    #[must_use]
    fn is_ready(&self) -> bool {
        matches!(self, MuxProbe::Ready)
    }
}

#[derive(Clone, Copy)]
struct Orphan {
    view: ViewId,
    since: Instant,
    closed: bool,
}

struct RestartRecovery {
    queue: VecDeque<WorktreeId>,
    closing_orphans: BTreeMap<WorktreeId, Orphan>,
    limit_orphans: Vec<WorktreeId>,
    resumed: usize,
    failed: Vec<(WorktreeId, String)>,
    last_batch_at: Option<Instant>,
    mux: MuxProbe,
}

impl RestartRecovery {
    fn new(to_resume: Vec<WorktreeId>, limit_reached: Vec<WorktreeId>) -> Self {
        let mut recovery = Self {
            queue: VecDeque::with_capacity(to_resume.len()),
            closing_orphans: BTreeMap::new(),
            limit_orphans: Vec::with_capacity(limit_reached.len()),
            resumed: 0,
            failed: Vec::with_capacity(limit_reached.len()),
            last_batch_at: None,
            mux: MuxProbe::waiting(),
        };
        recovery.merge(to_resume, limit_reached);
        recovery
    }

    fn record_failure(&mut self, worktree: WorktreeId, reason: String) {
        if let Some((_, existing)) = self.failed.iter_mut().find(|(id, _)| *id == worktree) {
            *existing = reason;
        } else if self.failed.len() < FLOWS_MAX {
            self.failed.push((worktree, reason));
        }
        assert!(self.failed.len() <= FLOWS_MAX);
    }

    fn merge(&mut self, to_resume: Vec<WorktreeId>, limit_reached: Vec<WorktreeId>) {
        for worktree in to_resume {
            if !self.queue.contains(&worktree) && !self.closing_orphans.contains_key(&worktree) {
                self.queue.push_back(worktree);
            }
        }
        for worktree in limit_reached {
            self.queue.retain(|&id| id != worktree);
            self.closing_orphans.remove(&worktree);
            if !self.limit_orphans.contains(&worktree) {
                self.limit_orphans.push(worktree);
            }
            self.record_failure(
                worktree,
                PauseReason::DaemonRestartAttemptsExhausted
                    .label()
                    .to_owned(),
            );
        }
        assert!(self.queue.len() <= FLOWS_MAX);
        assert!(self.closing_orphans.len() <= FLOWS_MAX);
        assert!(self.limit_orphans.len() <= FLOWS_MAX);
        assert!(self.failed.len() <= FLOWS_MAX);
    }

    fn fail_mux_probe(&mut self, now: Instant, why: &str) -> bool {
        let MuxProbe::Waiting {
            in_flight,
            attempts,
            next_at,
            ..
        } = &mut self.mux
        else {
            return true;
        };
        *in_flight = None;
        *attempts += 1;
        log::say(&format!(
            "flows waiting for lune-mux before resuming (try {attempts}/{MUX_PROBE_ATTEMPTS_MAX}): {why}"
        ));
        if *attempts >= MUX_PROBE_ATTEMPTS_MAX {
            let reason = format!("lune-mux did not answer: {why}");
            while let Some(worktree) = self.queue.pop_front() {
                self.record_failure(worktree, reason.clone());
            }
            self.mux = MuxProbe::Ready;
            return true;
        }
        *next_at = Some(now + FLOW_SWEEP);
        false
    }

    fn fail_mux_looked(&mut self) -> bool {
        let MuxProbe::Waiting {
            looked_attempts, ..
        } = &mut self.mux
        else {
            return true;
        };
        *looked_attempts += 1;
        if *looked_attempts >= MUX_LOOKED_ATTEMPTS_MAX {
            log::say("flows stopped waiting for layouts to list lune-mux before resuming");
            let reason = "lune-mux did not answer in time".to_owned();
            while let Some(worktree) = self.queue.pop_front() {
                self.record_failure(worktree, reason.clone());
            }
            self.limit_orphans.clear();
            self.mux = MuxProbe::Ready;
            return true;
        }
        false
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
struct BadgeSince {
    badge: String,
    badge_kind: FlowBadgeKind,
    secs: u64,
}

impl BadgeSince {
    fn of(summary: &FlowSummary, now: u64) -> BadgeSince {
        BadgeSince {
            badge: summary.badge.clone(),
            badge_kind: summary.status.kind(),
            secs: now,
        }
    }

    fn same(&self, other: &BadgeSince) -> bool {
        self.badge == other.badge && self.badge_kind == other.badge_kind
    }
}

struct StepOpening {
    stop: PathBuf,
    told_to_stop: bool,
}

struct Opening {
    view_name: String,
    harness: FlowHarness,
    replaces: Option<ViewId>,
    step_stamp: Option<StepStamp>,
    order: Option<(ship_steps::Order, PathBuf)>,
}

struct UnattendedStep {
    opening: Opening,
    work: StepWork,
    limits: StepLimits,
    handoff: Option<Handoff>,
}

enum StepWork {
    FreshShipStage {
        dir: Dir,
        stage: AgentStage,
        pr_url: Option<PullPage>,
    },
    FreshReviewStage {
        dir: Dir,
        review: Box<(ReviewContext, PathBuf)>,
        stage: ReviewStage,
        audits: Vec<(ReviewArtifact, AuditOutcome)>,
    },
    FreshReviewFixStage {
        dir: Dir,
        fix: Box<(ReviewFixContext, PathBuf)>,
    },
    FreshHelper(String),
    Continue {
        prompt: String,
        session: SessionId,
        wants_text_out: bool,
        access: ops::StepAccess,
    },
}

enum StepPrompt {
    ShipStage {
        dir: Dir,
        stage: AgentStage,
        pr_url: Option<PullPage>,
    },
    ReviewStage {
        dir: Dir,
        review: Box<(ReviewContext, PathBuf)>,
        stage: ReviewStage,
        audits: Vec<(ReviewArtifact, AuditOutcome)>,
    },
    ReviewFixStage {
        dir: Dir,
        fix: Box<(ReviewFixContext, PathBuf)>,
    },
    Helper(String),
    Continue(String),
}

impl StepPrompt {
    #[cfg(test)]
    fn text(
        self,
        harness: FlowHarness,
        limits: StepLimits,
        handoff: Option<&Handoff>,
        now: impl FnOnce() -> SystemTime,
    ) -> Result<StepPromptText, String> {
        self.text_with_handoff(harness, limits, handoff, None, now)
    }

    fn text_with_handoff(
        self,
        harness: FlowHarness,
        limits: StepLimits,
        handoff: Option<&Handoff>,
        handoff_context: Option<&str>,
        now: impl FnOnce() -> SystemTime,
    ) -> Result<StepPromptText, String> {
        assert!(
            handoff.is_none() || !matches!(self, StepPrompt::Continue(_)),
            "a handoff briefs a fresh step, never a resumed session"
        );
        let (raw, run) = match self {
            StepPrompt::ShipStage { dir, stage, pr_url } => {
                let prompt = ops::stage_prompt(&dir, harness, &stage, pr_url.as_ref())?;
                (prompt, ops::StepLimitsRun::Fresh)
            }
            StepPrompt::ReviewStage {
                dir,
                review,
                stage,
                audits,
            } => {
                let (context, review_dir) = *review;
                ops::prepare_fresh_review_stage(&review_dir, &stage, &context)?;
                if stage == ReviewStage::Triage {
                    for (artifact, outcome) in &audits {
                        if *outcome == AuditOutcome::Skipped {
                            ops::clear_review_artifact(&review_dir, artifact)?;
                        }
                    }
                }
                let prompt = StepPromptText::parse(ops::review_stage_prompt(
                    &dir,
                    harness,
                    &context,
                    &review_dir,
                    &stage,
                    &audits,
                )?)?;
                (prompt, ops::StepLimitsRun::Fresh)
            }
            StepPrompt::ReviewFixStage { dir, fix } => {
                let (context, review_dir) = *fix;
                ops::prepare_fresh_review_fix_stage(&review_dir)?;
                let prompt =
                    StepPromptText::parse(ops::review_fix_prompt(&dir, &review_dir, &context)?)?;
                (prompt, ops::StepLimitsRun::Fresh)
            }
            StepPrompt::Helper(prompt) => {
                (StepPromptText::parse(prompt)?, ops::StepLimitsRun::Fresh)
            }
            StepPrompt::Continue(prompt) => (
                StepPromptText::parse(prompt)?,
                ops::StepLimitsRun::Continued,
            ),
        };
        let raw = match handoff {
            Some(handoff) => {
                let lead = handoff.lead();
                let max_before_suffix = lune_domain::flows::STEP_PROMPT_BYTES_MAX
                    .saturating_sub(ops::STEP_PROMPT_SUFFIX_BYTES_MAX);
                let base_bytes = lead
                    .len()
                    .saturating_add(raw.as_str().len())
                    .saturating_add(4);
                let bundle_budget = max_before_suffix.saturating_sub(base_bytes);
                let fitted_bundle = handoff_context.and_then(|bundle| {
                    const ELLIPSIS: &str = "…";
                    const HANDOFF_INLINE_MIN_BYTES: usize = 64;
                    let cleaned = if bundle.as_bytes().contains(&0) {
                        bundle.replace('\0', "")
                    } else {
                        bundle.to_owned()
                    };
                    let trimmed = cleaned.trim();
                    if trimmed.is_empty() || bundle_budget == 0 {
                        return None;
                    }
                    if trimmed.len() <= bundle_budget {
                        return Some(trimmed.to_owned());
                    }
                    if bundle_budget < HANDOFF_INLINE_MIN_BYTES {
                        return None;
                    }
                    let limit = bundle_budget.saturating_sub(ELLIPSIS.len());
                    let cut = trimmed.floor_char_boundary(limit);
                    let mut out = trimmed[..cut].to_owned();
                    out.push_str(ELLIPSIS);
                    assert!(out.len() <= bundle_budget);
                    Some(out)
                });
                let combined = match fitted_bundle {
                    Some(bundle) => format!("{lead}\n\n{bundle}\n\n{}", raw.as_str()),
                    None => format!("{lead}\n\n{}", raw.as_str()),
                };
                StepPromptText::parse(combined)?
            }
            None => raw,
        };
        let with_report = ops::with_report_instruction(raw.as_str())?;
        let window = ops::StepClockWindow::of(now(), limits.timeout);
        if window.is_none() {
            log::say(
                "flows step prompt: system wall clock is pre-epoch or overflows deadline; \
                 omitting UTC timestamps from step limits notice",
            );
        }
        ops::with_step_limits(with_report.as_str(), limits, window, run)
    }
}

enum OwnedStepRunner {
    ClaudeCode(Option<SessionId>),
    Antigravity(Option<SessionId>),
    PiFresh(PathBuf),
    PiResume(SessionId),
    Codex(Option<SessionId>),
}

impl OwnedStepRunner {
    fn fresh(
        harness: FlowHarness,
        store: &store::FlowStore,
        stamp: &StepStamp,
    ) -> Result<OwnedStepRunner, String> {
        match harness {
            FlowHarness::ClaudeCode => Ok(OwnedStepRunner::ClaudeCode(None)),
            FlowHarness::Antigravity => Ok(OwnedStepRunner::Antigravity(None)),
            FlowHarness::Pi => store.pi_session_file(stamp).map(OwnedStepRunner::PiFresh),
            FlowHarness::Codex => Ok(OwnedStepRunner::Codex(None)),
        }
    }

    fn resume(harness: FlowHarness, session: SessionId) -> OwnedStepRunner {
        match harness {
            FlowHarness::ClaudeCode => OwnedStepRunner::ClaudeCode(Some(session)),
            FlowHarness::Antigravity => OwnedStepRunner::Antigravity(Some(session)),
            FlowHarness::Pi => OwnedStepRunner::PiResume(session),
            FlowHarness::Codex => OwnedStepRunner::Codex(Some(session)),
        }
    }
    fn as_runner(&self) -> ops::StepRunner<'_> {
        match self {
            OwnedStepRunner::ClaudeCode(session) => ops::StepRunner::ClaudeCode(session.as_ref()),
            OwnedStepRunner::Antigravity(session) => ops::StepRunner::Antigravity(session.as_ref()),
            OwnedStepRunner::PiFresh(path) => ops::StepRunner::Pi(ops::PiStep::Fresh(path)),
            OwnedStepRunner::PiResume(session) => ops::StepRunner::Pi(ops::PiStep::Resume(session)),
            OwnedStepRunner::Codex(session) => ops::StepRunner::Codex(session.as_ref()),
        }
    }

    fn resumed_session(&self) -> Option<&SessionId> {
        match self {
            OwnedStepRunner::ClaudeCode(session)
            | OwnedStepRunner::Antigravity(session)
            | OwnedStepRunner::Codex(session) => session.as_ref(),
            OwnedStepRunner::PiResume(session) => Some(session),
            OwnedStepRunner::PiFresh(_) => None,
        }
    }
}

fn run(mut actor: Actor, commands: &Receiver<Command>, overnight: &AtomicBool) {
    let (worker_tx, worker_rx) = mpsc::sync_channel::<WorkerDone>(WORKER_QUEUE_MAX);
    let summaries = actor.summaries();
    actor.tell_core(&summaries);
    let mut last_sweep = Instant::now();
    loop {
        assert!(actor.registry.len() <= FLOWS_MAX);
        overnight.store(
            actor.registry.overnight_load().next().is_some(),
            Ordering::Release,
        );
        assert!(actor.pr_poll_in_flight.len() <= FLOWS_MAX);
        assert!(actor.trust_check_in_flight.len() <= FLOWS_MAX);
        assert!(actor.selector_check_in_flight.len() <= FLOWS_MAX);
        assert!(actor.network_retry_in_flight.len() <= FLOWS_MAX);
        assert!(actor.step_openings.len() <= WORKERS_MAX);
        drain_workers(&mut actor, &worker_rx, &worker_tx);
        actor.flush_dirty();
        let mut wait = FLOW_SWEEP.saturating_sub(last_sweep.elapsed());
        if let Some(recovery_wait) = actor.restart_recovery_wait(Instant::now()) {
            wait = wait.min(recovery_wait);
        }
        if let Some(turn_wait) = actor.shared_turns.next_due(Instant::now()) {
            wait = wait.min(turn_wait);
        }
        match actor.next_command(commands, wait, &worker_rx, &worker_tx) {
            Ok(command) => actor.handle_command(command, &worker_tx),
            Err(RecvTimeoutError::Timeout) => {}
            Err(RecvTimeoutError::Disconnected) => {
                actor.say_held_alerts();
                actor.flush_dirty();
                actor.persist();
                return;
            }
        }
        drain_workers(&mut actor, &worker_rx, &worker_tx);
        actor.heard_ship_steps(Instant::now(), &worker_tx);
        if last_sweep.elapsed() >= FLOW_SWEEP {
            actor.sweep(&worker_tx);
            last_sweep = Instant::now();
        }
        actor.advance_restart_recovery(Instant::now(), &worker_tx);
        actor.admit_queued(&worker_tx);
        actor.drive_shared_turns(&worker_tx);
        actor.wake_next_in_line(&worker_tx);
        actor.name_flows();
        actor.flush_dirty();
        actor.sync_review_watch();
        actor.sync_watched_pulls();
        actor.sync_changes();
    }
}

fn drain_workers(
    actor: &mut Actor,
    worker_rx: &Receiver<WorkerDone>,
    worker_tx: &SyncSender<WorkerDone>,
) -> usize {
    for drained in 0..WORKER_DRAIN_MAX {
        match worker_rx.try_recv() {
            Ok(done) => actor.handle_worker_done(done, worker_tx),
            Err(TryRecvError::Empty | TryRecvError::Disconnected) => return drained,
        }
    }
    WORKER_DRAIN_MAX
}

impl Actor {
    fn named(&self, worktree: WorktreeId) -> String {
        match self.worktrees.folder(worktree) {
            Some(dir) => dir.as_str().to_owned(),
            None => format!("worktree {worktree}"),
        }
    }

    fn say(&self, worktree: WorktreeId, what: &str) {
        flow_said(&self.named(worktree), what);
    }

    fn noted(&self, worktree: WorktreeId, kind: Kind) -> Noted {
        let mut noted = Noted::of(kind).worktree(&self.named(worktree));
        if let Some(summary) = self.registry.summary(worktree) {
            noted = noted
                .flow(summary.flow_name.as_str())
                .step(summary.stage_label.as_str());
        }
        if let Some(issue) = self
            .registry
            .get(worktree)
            .and_then(FlowRun::overnight_issue)
        {
            noted = noted.issue(issue);
        }
        if let Some(pr) = self.registry.get(worktree).and_then(FlowRun::last_pr_url) {
            noted = noted.pr(pr.url());
        }
        noted
    }

    fn noted_landing(&self, worktree: WorktreeId) -> Noted {
        let noted = self.noted(worktree, Kind::FlowLanded);
        let title = self.registry.summary(worktree).and_then(|it| it.title);
        match title {
            Some(title) => noted.title(title.as_str()),
            None => noted,
        }
    }

    fn say_noted(&self, worktree: WorktreeId, what: &str, noted: Noted) {
        journal::say(&format!("flow {}: {what}", self.named(worktree)), noted);
    }

    fn say_alert(&self, alert: AlertSaid) {
        let AlertSaid {
            worktree,
            title,
            detail,
            about,
        } = alert;
        let said = format!("{title} — {detail}");
        let Some(kind) = alert_kind(about) else {
            self.say(worktree, &said);
            return;
        };
        let noted = match kind {
            Kind::FlowLanded => self.noted_landing(worktree),
            _ => self.noted(worktree, kind),
        };
        let mut noted = noted.detail(&detail);
        if let Alerted::Paused(reason) = about {
            noted = noted.reason(reason.label());
        }
        self.say_noted(worktree, &said, noted);
    }

    fn log_alerts(&self, effects: Vec<FlowEffect>) {
        for alert in alerts_said(effects) {
            self.say_alert(alert);
        }
    }

    fn hold_alerts(&mut self, effects: Vec<FlowEffect>) {
        assert!(
            self.held_alerts.is_empty(),
            "alerts are held once, at start"
        );
        self.held_alerts = alerts_said(effects);
        assert!(self.held_alerts.len() <= FLOWS_MAX);
    }

    fn say_held_alerts(&mut self) {
        for alert in std::mem::take(&mut self.held_alerts) {
            self.say_alert(alert);
        }
        assert_eq!(self.held_alerts, Vec::new());
    }

    fn stages(&self) -> BTreeMap<WorktreeId, String> {
        let stages: BTreeMap<WorktreeId, String> = self
            .registry
            .summaries()
            .iter()
            .map(|(worktree, summary)| (*worktree, stage_said(summary)))
            .collect();
        assert_eq!(stages.len(), self.registry.len());
        stages
    }

    fn say_stage(&mut self, worktree: WorktreeId) {
        let Some(summary) = self.registry.summary(worktree) else {
            self.stages_said.remove(&worktree);
            return;
        };
        self.say_stage_now(worktree, stage_said(&summary));
    }

    fn say_stage_now(&mut self, worktree: WorktreeId, stage: String) {
        if self.stages_said.get(&worktree) == Some(&stage) {
            return;
        }
        self.say(worktree, &format!("stage {stage}"));
        self.stages_said.insert(worktree, stage);
        assert!(self.stages_said.len() <= FLOWS_MAX);
    }

    fn say_stages(&mut self, summaries: &BTreeMap<WorktreeId, FlowSummary>) {
        self.stages_said
            .retain(|worktree, _| summaries.contains_key(worktree));
        for (worktree, summary) in summaries {
            self.say_stage_now(*worktree, stage_said(summary));
        }
        assert_eq!(self.stages_said.len(), summaries.len());
    }

    fn generation(&self, worktree: WorktreeId) -> Option<NonZeroU64> {
        self.generations.get(&worktree).copied()
    }

    fn current_generation(&mut self, worktree: WorktreeId) -> NonZeroU64 {
        match self.generation(worktree) {
            Some(generation) => generation,
            None => self.bump_generation(worktree),
        }
    }

    fn generation_cell(&mut self, worktree: WorktreeId, generation: NonZeroU64) -> Arc<AtomicU64> {
        let cell = self
            .generation_cells
            .entry(worktree)
            .or_insert_with(|| Arc::new(AtomicU64::new(generation.get())));
        cell.store(generation.get(), Ordering::Release);
        Arc::clone(cell)
    }

    fn bump_generation(&mut self, worktree: WorktreeId) -> NonZeroU64 {
        let minted = self.next_generation;
        self.next_generation = minted
            .checked_add(1)
            .expect("a u64 of generations is never used up");
        let earlier = self.generations.change().insert(worktree, minted);
        assert!(
            earlier.is_none_or(|earlier| earlier < minted),
            "a worktree's generations only move forward"
        );
        if let Some(cell) = self.generation_cells.get(&worktree) {
            cell.store(minted.get(), Ordering::Release);
        }
        self.pr_poll_in_flight.remove(&worktree);
        self.trust_check_in_flight.remove(&worktree);
        self.selector_check_in_flight.remove(&worktree);
        self.last_selector_check.remove(&worktree);
        self.github_waits.change().remove(&worktree);
        minted
    }

    fn state_changes(&self) -> u64 {
        [
            self.registry.changes(),
            self.worktrees.changes(),
            self.generations.changes(),
            self.step_openings.changes(),
            self.network_retry_in_flight.changes(),
            self.github_waits.changes(),
        ]
        .iter()
        .sum()
    }

    fn summaries_drift(&self) -> bool {
        let github_wait = self.github_waits.iter().any(|(worktree, pending)| {
            self.registry.get(*worktree).is_some()
                && self.generation(*worktree) == Some(pending.generation)
        });
        github_wait
            || self.registry.iter().any(|(_, run)| {
                let counts_down = run.network_wait().is_some();
                let asks_layouts =
                    matches!(run.phase(), FlowPhase::Paused(_)) && run.active_view().is_some();
                counts_down || asks_layouts
            })
    }

    fn sync_changes(&mut self) {
        let changes = self.state_changes();
        let unsynced = self.synced_changes != Some(changes);
        if unsynced || self.summaries_drift() {
            let summaries = self.summaries();
            self.say_stages(&summaries);
            self.tell_core(&summaries);
        }
        if unsynced || self.owes_ship_notes() {
            self.note_ships();
        }
        if unsynced {
            self.show_ship_logs();
        }
        assert_eq!(
            self.state_changes(),
            changes,
            "telling of the state changes none of it"
        );
        self.synced_changes = Some(changes);
    }

    fn bump_for_cross_worktree_effects(
        &mut self,
        source: Option<WorktreeId>,
        effects: &[FlowEffect],
    ) {
        for effect in effects {
            let target = effect.worktree();
            if Some(target) == source {
                continue;
            }
            if matches!(
                effect,
                FlowEffect::StackBatch { .. }
                    | FlowEffect::RunRebase { .. }
                    | FlowEffect::PushIfAhead { .. }
                    | FlowEffect::PushForceWithLease { .. }
                    | FlowEffect::CatchUpBranch { .. }
                    | FlowEffect::Alert {
                        about: Alerted::Resumed
                            | Alerted::Paused(
                                PauseReason::LandAfterFailed | PauseReason::StartAfterFailed
                            ),
                        ..
                    }
            ) {
                self.bump_generation(target);
            }
        }
    }

    fn summaries(&self) -> BTreeMap<WorktreeId, FlowSummary> {
        self.summaries_at(unix_now_secs())
    }

    fn summaries_at(&self, now_secs: u64) -> BTreeMap<WorktreeId, FlowSummary> {
        #[cfg(test)]
        self.summaries_built_count
            .set(self.summaries_built_count.get() + 1);
        let summaries = self.registry.summaries();
        assert!(summaries.len() <= FLOWS_MAX);
        summaries
            .into_iter()
            .map(|(worktree, summary)| {
                let decorated = self.decorate_summary(worktree, summary, now_secs);
                (worktree, decorated)
            })
            .collect()
    }

    fn summary_for(&self, worktree: WorktreeId, now_secs: u64) -> Option<FlowSummary> {
        let summary = self.registry.summary(worktree)?;
        Some(self.decorate_summary(worktree, summary, now_secs))
    }

    fn decorate_summary(
        &self,
        worktree: WorktreeId,
        mut summary: FlowSummary,
        now_secs: u64,
    ) -> FlowSummary {
        assert_eq!(
            summary.worktree, worktree,
            "a flow summary matches its worktree"
        );
        let run = self
            .registry
            .get(worktree)
            .expect("a flow summary comes from a tracked flow");
        if let Some(pending) = self.github_waits.get(&worktree)
            && self.generation(worktree) == Some(pending.generation)
        {
            let remaining = pending.retry_at_secs.saturating_sub(now_secs);
            let detail = if remaining > 0 {
                format!(
                    "waiting for GitHub (retry in {remaining}s): {}",
                    pending.why
                )
            } else {
                format!("waiting for GitHub: {}", pending.why)
            };
            summary = summary.waiting_for_github(&detail);
        } else if let Some(wait) = run.network_wait() {
            let remaining = wait.retry_at_secs().saturating_sub(now_secs);
            let detail = if remaining > 0 {
                format!(
                    "waiting for network (retry in {}): {}",
                    lune_domain::flows::format_wait_duration(remaining),
                    wait.why()
                )
            } else {
                format!("waiting for network: {}", wait.why())
            };
            summary = summary.waiting_for_network(&detail);
        }
        if let Some(busy) = self.paused_busy(worktree, run) {
            summary = summary.awaiting_idle(busy.status_note());
            assert!(
                summary
                    .controls
                    .iter()
                    .all(|control| !control.awaits_idle()),
                "a busy paused flow withholds idle-awaiting controls"
            );
        }
        summary
    }

    fn busy_wait(&self, worktree: WorktreeId, run: &FlowRun) -> Option<BusyWait> {
        if self.opens_a_step(worktree) {
            return Some(BusyWait::Opening);
        }
        if self.network_retry_in_flight.contains_key(&worktree) {
            return Some(BusyWait::NetworkRetry);
        }
        if let FlowPhase::Paused(paused) = run.phase()
            && let Some(view) = run.active_view()
            && self.step_running(view)
        {
            return Some(if paused.leaves_step_to_the_user() {
                BusyWait::StepWithUser(view)
            } else {
                BusyWait::StepEnding(view)
            });
        }
        None
    }

    fn paused_busy(&self, worktree: WorktreeId, run: &FlowRun) -> Option<BusyWait> {
        matches!(run.phase(), FlowPhase::Paused(_))
            .then(|| self.busy_wait(worktree, run))
            .flatten()
    }

    fn sync_watched_pulls(&self) {
        let next = self.registry.watched_pulls();
        let mut slot = self
            .watched_pulls
            .lock()
            .unwrap_or_else(PoisonError::into_inner);
        if *slot != next {
            *slot = next;
            drop(slot);
            let _ = self.wake_github.try_send(());
        }
    }

    fn wake_next_in_line(&mut self, worker_tx: &SyncSender<WorkerDone>) {
        let ready = self.registry.next_in_line_due();
        for worktree in ready {
            if !self.pr_poll_in_flight.contains_key(&worktree)
                && !self.github_waits.contains_key(&worktree)
                && self
                    .last_pr_poll
                    .get(&worktree)
                    .is_none_or(|at| at.elapsed() >= FLOW_SWEEP)
            {
                self.dispatch_pr_poll(worktree, worker_tx, None);
            }
        }
    }

    fn persist(&mut self) {
        if self.persist_blocked {
            return;
        }
        match self.store.save(&self.registry) {
            Ok(()) => {
                self.dirty = false;
                self.persist_failure = None;
            }
            Err(why) => {
                if self.persist_failure.as_ref() != Some(&why) {
                    log::say(&format!("flows state not saved, retrying: {why}"));
                }
                self.persist_failure = Some(why);
            }
        }
    }

    fn persist_transactional(&mut self, was_dirty: bool) -> Result<(), String> {
        if self.persist_blocked {
            self.dirty = was_dirty;
            return Err(
                "flows state cannot be saved until the unreadable flows file is moved".to_owned(),
            );
        }
        match self.store.save(&self.registry) {
            Ok(()) => {
                self.dirty = false;
                self.persist_failure = None;
                Ok(())
            }
            Err(why) => {
                if was_dirty {
                    if self.persist_failure.as_ref() != Some(&why) {
                        log::say(&format!("flows state not saved, retrying: {why}"));
                    }
                    self.persist_failure = Some(why.clone());
                }
                self.dirty = was_dirty;
                Err(format!("flows state not saved: {why}"))
            }
        }
    }

    fn warnings(&self) -> Vec<String> {
        let mut warnings = self.config.warnings.clone();
        warnings.extend(self.load_warning.clone());
        if let Some(why) = &self.persist_failure {
            warnings.push(format!("flows state not saved: {why}"));
        }
        warnings
    }

    fn flush_dirty(&mut self) {
        if self.dirty {
            self.persist();
        }
    }

    fn cleanup_step_files(&mut self, worktree: WorktreeId) {
        self.let_go_of_ship_step(worktree);
        self.failure_files.remove(&worktree);
        if let Some(files) = self.step_files.remove(&worktree) {
            store::remove_run_files(&files.prior_text_outs);
            store::remove_run_files(&files.files.transient());
        }
    }

    fn cleanup_step_files_keeping_text(&mut self, worktree: WorktreeId) -> Vec<PathBuf> {
        self.let_go_of_ship_step(worktree);
        self.failure_files.remove(&worktree);
        let Some(files) = self.step_files.remove(&worktree) else {
            return Vec::new();
        };
        let kept = files.all_text_outs();
        let mut transient = files.files.transient();
        transient.retain(|path| !kept.contains(path));
        store::remove_run_files(&transient);
        kept
    }

    fn forget_flow_files(&mut self, worktree: WorktreeId) {
        self.cleanup_step_files(worktree);
        if let Err(why) = self.store.remove_pi_sessions_of(worktree) {
            self.say(worktree, &format!("pi sessions not removed: {why}"));
        }
    }

    fn settle_ended(&mut self, worktree: WorktreeId) {
        match self.registry.get(worktree) {
            Some(run) if run.is_active() => return,
            Some(_) => self.cleanup_step_files(worktree),
            None => self.forget_flow_files(worktree),
        }
        self.last_pr_poll.remove(&worktree);
        self.pr_poll_in_flight.remove(&worktree);
        self.selector_check_in_flight.remove(&worktree);
        self.last_selector_check.remove(&worktree);
        self.network_retry_in_flight.change().remove(&worktree);
        self.github_waits.change().remove(&worktree);
        self.last_push_generation.remove(&worktree);
    }

    #[cfg(test)]
    fn resolved_config_path(&self) -> Option<PathBuf> {
        self.config_path.clone().or_else(config::config_path)
    }

    #[cfg(not(test))]
    #[expect(
        clippy::unused_self,
        reason = "test builds read an injected config_path on Actor"
    )]
    fn resolved_config_path(&self) -> Option<PathBuf> {
        config::config_path()
    }

    fn load_config(&mut self) {
        let previous_slots = self.registry.slots();
        let previous_shared = self.registry.repositories_sharing_turns().clone();
        let previous_prune = self.prune_config.clone();
        let previous_harnesses = self.harnesses_config.clone();
        let stamped = self.resolved_config_path().map_or_else(
            || StampedConfig {
                loaded: LoadedFlows::default(),
                stamp: None,
            },
            |path| config::load_from_with_stamp(&path),
        );
        let slots = stamped.loaded.slots.or_keep(previous_slots);
        let shared = stamped.loaded.shared_turns.or_keep(&previous_shared);
        let prune = stamped.loaded.prune.or_keep(&previous_prune);
        let harnesses_cfg = stamped.loaded.harnesses.or_keep(&previous_harnesses);
        self.config_stamp = stamped.stamp;
        self.config = stamped.loaded;
        self.harnesses_config = harnesses_cfg;
        if slots != previous_slots {
            self.registry.change().set_slots(slots);
        }
        if shared != previous_shared {
            self.registry.change().share_turns_in(shared);
            self.last_pr_poll.clear();
        }
        if prune != previous_prune {
            self.prune_config = prune;
            self.cleaning.on_config_changed();
            if self.registry.change().retry_kept_merged_checkouts() {
                self.dirty = true;
            }
        }
    }

    fn reload_config_if_changed(&mut self) {
        if self.registry.is_empty() {
            return;
        }
        self.reload_config_if_stale();
    }

    fn reload_config_if_stale(&mut self) {
        let stamp = self
            .resolved_config_path()
            .as_deref()
            .and_then(config::stamp_of);
        if stamp == self.config_stamp {
            return;
        }
        let previous = self.config.clone();
        self.load_config();
        if self.config != previous {
            log_config_warnings(&self.config.warnings);
        }
    }

    fn action_guard(&self, worktree: WorktreeId) -> ActionGuard {
        match self.registry.turn_need(worktree) {
            TurnNeed::Unshared => ActionGuard::NotNeeded,
            TurnNeed::Unsaid => {
                ActionGuard::CheckLocalRepo(self.registry.repositories_sharing_turns().clone())
            }
            TurnNeed::Shared => {
                let Some((page, base)) = self.registry.shared_base(worktree) else {
                    return ActionGuard::Refused(TurnWait::Asked);
                };
                let repository = SharedRepository::of_page(&page);
                match self.shared_turns.guard_for(worktree, &repository, &base) {
                    Some(guard) => ActionGuard::MustConfirm(guard),
                    None => ActionGuard::Refused(self.shared_turns.wait_for(&repository, &base)),
                }
            }
        }
    }

    fn drive_shared_turns(&mut self, worker_tx: &SyncSender<WorkerDone>) {
        self.drive_shared_turns_at(Instant::now(), worker_tx);
    }

    fn drive_shared_turns_at(&mut self, now: Instant, worker_tx: &SyncSender<WorkerDone>) {
        if !self.worktrees.is_known() {
            return;
        }
        let asks = self.registry.shared_asks();
        let worktrees = &self.worktrees;
        let (jobs, immediate) = self.shared_turns.plan(&asks, now, |worktree| {
            worktrees
                .folder(worktree)
                .cloned()
                .ok_or_else(|| unknown_worktree(worktree))
        });
        for update in immediate {
            self.apply_shared_turn_update(&update, false);
        }
        for job in jobs {
            self.spawn_shared_turn_job(job, worker_tx);
        }
    }

    fn spawn_shared_turn_job(
        &mut self,
        job: shared_turn::TurnJob,
        worker_tx: &SyncSender<WorkerDone>,
    ) {
        let key = job.key().clone();
        let Some(slot) = try_acquire_worker(&self.workers_active) else {
            self.shared_turns.cancel_in_flight(&key, Instant::now());
            return;
        };
        let worktree = job
            .worktree()
            .unwrap_or_else(|| WorktreeId::of(1).expect("1 is a valid WorktreeId"));
        let generation = NonZeroU64::MIN;
        let tx = worker_tx.clone();
        let panic_key = key.clone();
        let spawned = thread::Builder::new()
            .name("flow-shared-turn".to_owned())
            .spawn(move || {
                let turn_result = if let Ok(turn_result) =
                    panics::contained(|| job.run(Instant::now(), unix_now_secs()))
                {
                    turn_result
                } else {
                    log::say("flow shared turn worker panicked");
                    shared_turn::TurnResult::Panicked { key: panic_key }
                };
                let _ = tx.send(WorkerDone {
                    worktree,
                    generation,
                    report: WorkerReport::SharedTurn(turn_result),
                    slot: Some(slot),
                });
            });
        if let Err(error) = spawned {
            self.shared_turns.cancel_in_flight(&key, Instant::now());
            log::say(&format!("flow shared turn worker could not start: {error}"));
        }
    }

    fn apply_shared_turn_update(&mut self, update: &shared_turn::TurnUpdate, acquired: bool) {
        let standing = update.standing.clone();
        let heard = self.registry.change_if(|registry| {
            let heard = registry.hear_shared_turn(&update.ask, standing);
            (heard != TurnHeard::Unchanged, heard)
        });
        match heard {
            TurnHeard::Unchanged => {}
            TurnHeard::Changed => {
                if acquired || update.standing == TurnStanding::Held {
                    self.last_pr_poll.remove(&update.ask.worktree);
                }
            }
            TurnHeard::BackInLine => {
                self.bump_generation(update.ask.worktree);
                self.dirty = true;
                self.say(
                    update.ask.worktree,
                    "lost the shared landing turn and returned to the line",
                );
            }
        }
    }

    fn handle_shared_turn_result(
        &mut self,
        result: shared_turn::TurnResult,
        worker_tx: &SyncSender<WorkerDone>,
    ) {
        let applied = self.shared_turns.apply(result, Instant::now());
        if let Some(note) = applied.note {
            log::say(&format!("flows shared turn: {note}"));
        }
        if let Some(update) = applied.update {
            self.apply_shared_turn_update(&update, applied.acquired);
        }
        self.drive_shared_turns(worker_tx);
        self.wake_next_in_line(worker_tx);
    }

    fn admit_queued(&mut self, worker_tx: &SyncSender<WorkerDone>) {
        if !self.worktrees.is_known() {
            return;
        }
        let queued = self.registry.queued();
        let waiting_slot = self.registry.waiting_for_slot();
        if queued.is_empty() && waiting_slot.is_empty() {
            return;
        }
        let now_secs = unix_now_secs();
        let admittable = self.registry.admittable_queued();
        if self.harnesses_config.is_ordered()
            && admittable.iter().any(|&worktree| {
                self.registry.get(worktree).is_some_and(|run| {
                    run.harness_policy().allows_move() && run.harness_next().is_none()
                })
            })
        {
            let snapshot = self.harness_snapshot(now_secs);
            for worktree in admittable {
                self.prepare_queued_harness_for_admission(worktree, &snapshot);
            }
        }
        let (admitted, effects) = self.registry.change_if(|registry| {
            let effects = registry.admit_at(now_secs);
            let admitted =
                registry.queued() != queued || registry.waiting_for_slot() != waiting_slot;
            (admitted || !effects.is_empty(), (admitted, effects))
        });
        self.say_admitted(&queued);
        if admitted {
            self.dirty = true;
        }
        if effects.is_empty() {
            return;
        }
        self.dirty = true;
        self.bump_for_cross_worktree_effects(None, &effects);
        self.dispatch(effects, worker_tx);
    }

    fn say_admitted(&mut self, queued: &[WorktreeId]) {
        let still = self.registry.queued();
        for &worktree in queued.iter().filter(|worktree| !still.contains(worktree)) {
            self.say(worktree, "leaves the queue: a slot is free");
        }
    }

    fn place_worktrees(&mut self) {
        let Some(projects) = self.worktrees.projects() else {
            return;
        };
        let names = self.worktrees.project_names();
        let registry = self.registry.change();
        registry.place(projects);
        registry.name_projects(names);
    }

    fn saw(&mut self, worktree: WorktreeId, folder: Rooted) -> Seen {
        let seen = self.worktrees.change().saw(worktree, folder);
        self.place_worktrees();
        if seen == Seen::Gone {
            assert!(
                self.registry
                    .get(worktree)
                    .is_none_or(FlowRun::recovers_missing_worktree),
                "only a merged flow finishing Git cleanup can outlive its row"
            );
        }
        seen
    }

    fn step_running(&self, view: ViewId) -> bool {
        if let Some(running) = self.ship_step_running(view) {
            return running;
        }
        layouts::ask(&self.layouts, |answer| layouts::Command::StepRunning {
            view,
            answer,
        })
        .unwrap_or(true)
    }

    fn opens_a_step(&self, worktree: WorktreeId) -> bool {
        self.step_openings.contains_key(&worktree)
    }

    fn stop_step_opening(&mut self, worktree: WorktreeId) {
        assert!(
            self.registry
                .get(worktree)
                .is_none_or(|run| matches!(run.phase(), FlowPhase::Paused(_))),
            "only a flow that let go of its step stops the step still opening"
        );
        let Some(opening) = self.step_openings.change().get_mut(&worktree) else {
            return;
        };
        if opening.told_to_stop {
            return;
        }
        if let Err(error) = write_stop(&opening.stop) {
            let why = format!("the step still opening could not be told to stop ({error})");
            self.say(worktree, &why);
            self.control_failure = Some(why);
            return;
        }
        opening.told_to_stop = true;
    }

    fn remember_unclaimed_exit(&mut self, view: ViewId, exit: TerminalExit) {
        if !self.unclaimed_exits.contains_key(&view)
            && self.unclaimed_exits.len() >= UNCLAIMED_EXITS_MAX
        {
            self.unclaimed_exits.pop_first();
        }
        self.unclaimed_exits.insert(view, exit);
        assert!(self.unclaimed_exits.len() <= UNCLAIMED_EXITS_MAX);
    }

    fn check_start(&mut self, worktree: WorktreeId, folder: Rooted) -> Result<(), String> {
        if self.saw(worktree, folder) == Seen::Gone {
            return Err(unknown_worktree(worktree));
        }
        if self.cleaning.holds(worktree, &self.worktree_dir(worktree)?) {
            return Err("the merged flow is still removing its worktree".to_owned());
        }
        if self.registry.get(worktree).is_some_and(FlowRun::is_active) {
            return Err("worktree already has an active flow".to_owned());
        }
        if self.opens_a_step(worktree) {
            return Err(EARLIER_STEP_OPENING_REFUSAL.to_owned());
        }
        Ok(())
    }

    fn harness_snapshot(&self, now_secs: u64) -> HarnessQuotaSnapshot {
        #[cfg(test)]
        if let Some(snapshot) = &self.harness_snapshot_override {
            return snapshot.clone();
        }
        let agents = core::ask(&self.core, core::Command::List)
            .map(|listed| listed.agents)
            .unwrap_or_default();
        let cached_claude = crate::talk::queue::ClaudeUsageCache::read();
        let ship_models = harnesses::ShipModels::read(&self.folders);
        harnesses::build_snapshot(
            &self.harnesses_config,
            &agents,
            cached_claude.as_ref(),
            &self.harness_refusals,
            &ship_models,
            harnesses::is_installed,
            now_secs,
        )
    }

    fn api_harness_statuses(&self, now_secs: u64) -> Vec<api::HarnessQuotaStatus> {
        let snapshot = self.harness_snapshot(now_secs);
        snapshot
            .ordered_statuses(&self.harnesses_config)
            .into_iter()
            .map(HarnessStatus::to_api)
            .collect()
    }

    fn prepare_queued_harness_for_admission(
        &mut self,
        worktree: WorktreeId,
        snapshot: &HarnessQuotaSnapshot,
    ) {
        let Some(run) = self.registry.get(worktree) else {
            return;
        };
        if !run.harness_policy().allows_move() || run.harness_next().is_some() {
            return;
        }
        let policy = run.harness_policy();
        let current = run.harness();
        let overnight = run.is_overnight();
        match policy {
            HarnessPolicy::Auto => {
                if let HarnessChoice::Use { harness: to, why } =
                    choose_for_start(&self.harnesses_config, snapshot, |candidate| {
                        (!overnight || candidate.allowed_for_overnight())
                            && self
                                .registry
                                .get(worktree)
                                .is_some_and(|r| r.efforts_compatible(candidate))
                    })
                {
                    if to != current {
                        let switch_reason = format!("{} chosen at admission", to.program());
                        self.apply_next_step_harness_switch(worktree, to, why, &switch_reason);
                    } else if self
                        .registry
                        .change()
                        .set_flow_harness_reason(worktree, why)
                    {
                        self.dirty = true;
                    }
                }
            }
            HarnessPolicy::Fallback { .. } => {
                if let Some(next) = choose_for_next_step(
                    policy,
                    current,
                    overnight,
                    &self.harnesses_config,
                    snapshot,
                    |candidate| {
                        self.registry
                            .get(worktree)
                            .is_some_and(|r| r.efforts_compatible(candidate))
                    },
                ) {
                    self.apply_next_step_harness_switch(
                        worktree,
                        next.to,
                        next.harness_reason,
                        &next.switch_reason,
                    );
                }
            }
            HarnessPolicy::Pinned => {}
        }
    }

    fn apply_next_step_harness_switch(
        &mut self,
        worktree: WorktreeId,
        to: FlowHarness,
        harness_reason: Option<String>,
        switch_reason: &str,
    ) {
        let noted_switch = self.noted(worktree, Kind::FlowSwitched);
        match self
            .registry
            .change()
            .switch_harness_for_next_step(worktree, to, harness_reason)
        {
            Ok(Some(from)) => {
                self.dirty = true;
                let said = format!(
                    "switched from {} to {}: {switch_reason}",
                    from.program(),
                    to.program()
                );
                self.say_noted(worktree, &said, noted_switch.detail(&said));
            }
            Ok(None) => {}
            Err(why) => {
                self.say(
                    worktree,
                    &format!("next-step harness switch skipped: {why}"),
                );
            }
        }
    }

    fn maybe_prefer_earlier_harness_for_next_step(&mut self, worktree: WorktreeId, now_secs: u64) {
        if !self.harnesses_config.is_ordered() {
            return;
        }
        let Some(run) = self.registry.get(worktree) else {
            return;
        };
        if !run.harness_policy().allows_move() || run.harness_next().is_some() {
            return;
        }
        let policy = run.harness_policy();
        let current = run.harness();
        let overnight = run.is_overnight();
        let snapshot = self.harness_snapshot(now_secs);
        let Some(next) = choose_for_next_step(
            policy,
            current,
            overnight,
            &self.harnesses_config,
            &snapshot,
            |candidate| {
                self.registry
                    .get(worktree)
                    .is_some_and(|r| r.efforts_compatible(candidate))
            },
        ) else {
            return;
        };
        self.apply_next_step_harness_switch(
            worktree,
            next.to,
            next.harness_reason,
            &next.switch_reason,
        );
    }

    #[expect(
        clippy::too_many_arguments,
        reason = "flow start carries worktree, config overrides, harness policy, entry, terms, and worker channel"
    )]
    fn start_flow_on_terms(
        &mut self,
        worktree: WorktreeId,
        folder: Rooted,
        flow_name: Option<&str>,
        mode: FlowMode,
        harness: FlowHarness,
        harness_policy: HarnessPolicy,
        entry: FlowEntry,
        review_skills: &ShipReviewSkills,
        effort: Option<Effort>,
        terms: StartTerms,
        worker_tx: &SyncSender<WorkerDone>,
    ) -> Result<api::FlowSummary, String> {
        self.check_start(worktree, folder)?;
        let name = flow_name.unwrap_or(FLOW_NAME_DEFAULT);
        let mut spec = self
            .config
            .for_start(name)?
            .with_review_skills(review_skills)?;
        spec.effort_override = effort;
        let now_secs = unix_now_secs();
        let (chosen_harness, harness_reason, initial_quota_wait) =
            if harness_policy == HarnessPolicy::Auto && self.harnesses_config.is_ordered() {
                let preview_stages = spec.effective_stages(entry.clone())?;
                let snapshot = self.harness_snapshot(now_secs);
                match choose_for_start(&self.harnesses_config, &snapshot, |candidate| {
                    preview_stages
                        .iter()
                        .filter_map(|stage| stage.effort)
                        .all(|level| level.validate(candidate).is_ok())
                }) {
                    HarnessChoice::Use {
                        harness: picked,
                        why,
                    } => (picked, why, None),
                    HarnessChoice::AllOut {
                        earliest,
                        resets_at_secs,
                        why,
                    } => {
                        let wait_until = wait_until_for(
                            resets_at_secs,
                            now_secs.saturating_add(AGENT_QUOTA_FALLBACK_WAIT_SECS),
                            now_secs,
                        );
                        let detail = format!("all harnesses out of quota ({why})");
                        (earliest, Some(why), Some((wait_until, detail)))
                    }
                    HarnessChoice::NoneCompatible { why } => {
                        return Err(format!(
                            "none of the configured harnesses support the requested effort ({why})"
                        ));
                    }
                    HarnessChoice::NoneInstalled => {
                        let names: Vec<&str> = self
                            .harnesses_config
                            .order()
                            .iter()
                            .map(|h| h.program())
                            .collect();
                        return Err(format!(
                            "none of the configured harnesses ({}) are installed",
                            names.join(", ")
                        ));
                    }
                }
            } else {
                (harness, None, None)
            };
        if let Some(level) = effort {
            level.validate(chosen_harness)?;
        }
        let stage_labels: Vec<&str> = spec
            .stages
            .iter()
            .map(|stage| stage.label.as_str())
            .collect();
        let terms_said = terms.describe();
        let reason_said = harness_reason
            .as_deref()
            .map_or_else(String::new, |why| format!(" ({why})"));
        let started = format!(
            "{name} starts {} {}, on {}{reason_said}, through {}{terms_said}; a step without you \
             stops when it prints nothing for {}s, or after {}s",
            mode_word(mode),
            entry_said(&entry),
            chosen_harness.program(),
            stage_labels.join(", "),
            spec.policy.step_idle.secs(),
            spec.policy.step_timeout.secs(),
        );
        let queued = self.registry.queued();
        let effects = self.registry.change().start_with_harness_policy(
            worktree,
            spec,
            mode,
            chosen_harness,
            entry,
            now_secs,
            terms,
            harness_policy,
            harness_reason,
            initial_quota_wait,
        )?;
        self.say_admitted(&queued);
        self.finish_started(worktree, &started, effects, worker_tx)
    }

    #[cfg(test)]
    #[expect(
        clippy::too_many_arguments,
        reason = "convenience wrapper for unheld flow starts in tests"
    )]
    fn start_flow(
        &mut self,
        worktree: WorktreeId,
        folder: Rooted,
        flow_name: Option<&str>,
        mode: FlowMode,
        harness: FlowHarness,
        entry: FlowEntry,
        review_skills: &ShipReviewSkills,
        effort: Option<Effort>,
        worker_tx: &SyncSender<WorkerDone>,
    ) -> Result<api::FlowSummary, String> {
        self.start_flow_on_terms(
            worktree,
            folder,
            flow_name,
            mode,
            harness,
            HarnessPolicy::Pinned,
            entry,
            review_skills,
            effort,
            StartTerms::default(),
            worker_tx,
        )
    }

    fn start_review_flow(
        &mut self,
        worktree: WorktreeId,
        folder: Rooted,
        harness: FlowHarness,
        review: ReviewContext,
        review_skills: Option<&ReviewSkills>,
        worker_tx: &SyncSender<WorkerDone>,
    ) -> Result<api::FlowSummary, String> {
        self.check_start(worktree, folder)?;
        self.store.review_dir_path(review.pr(), review.head_sha())?;
        let policy = self
            .config
            .get(FLOW_NAME_DEFAULT)
            .map_or_else(FlowPolicy::default_policy, |spec| spec.policy.clone());
        let skills = review_skills.unwrap_or(&self.config.review.skills);
        let stage_labels: Vec<String> = review_stages_for(skills, review.has_new_commits())
            .into_iter()
            .map(|stage| stage.label.as_str().to_owned())
            .collect();
        let started = format!(
            "{FLOW_NAME_REVIEW} starts {} to review {}, on {}, through {}; a step without you \
             stops when it prints nothing for {}s, or after {}s",
            mode_word(FlowMode::Unattended),
            review.pr().url(),
            harness.program(),
            stage_labels.join(", "),
            policy.step_idle.secs(),
            policy.step_timeout.secs(),
        );
        let queued = self.registry.queued();
        let effects = self
            .registry
            .change()
            .start_review(worktree, policy, harness, review, skills)?;
        self.say_admitted(&queued);
        self.finish_started(worktree, &started, effects, worker_tx)
    }

    fn start_review_fix_flow(
        &mut self,
        worktree: WorktreeId,
        folder: Rooted,
        harness: FlowHarness,
        fix: ReviewFixContext,
        worker_tx: &SyncSender<WorkerDone>,
    ) -> Result<api::FlowSummary, String> {
        self.check_start(worktree, folder)?;
        let review_dir = self
            .store
            .review_dir_path(fix.pr(), fix.reviewed_head_sha())?;
        let report = match review_store::load_review_dir(&review_dir, fix.reviewed_head_sha()) {
            review_store::LoadReviewOutcome::Loaded { report, .. } => report,
            review_store::LoadReviewOutcome::Absent => {
                return Err(format!(
                    "no saved review found for {} at {}",
                    fix.pr().url(),
                    fix.reviewed_head_sha()
                ));
            }
            review_store::LoadReviewOutcome::Failed(why) => return Err(why),
        };
        if !report.mode().is_own_pr() {
            return Err(
                "only findings from your own pull request can be fixed locally; post comments instead"
                    .to_owned(),
            );
        }
        for id in fix.finding_ids() {
            let Some(finding) = report.finding(id) else {
                return Err(format!("finding {id} was not found in review.json"));
            };
            if finding.is_terminal() {
                return Err(format!(
                    "finding {id} is already fixed, posted, or filed and cannot be re-run"
                ));
            }
        }
        let policy = self
            .config
            .get(FLOW_NAME_DEFAULT)
            .map_or_else(FlowPolicy::default_policy, |spec| spec.policy.clone());
        let started = format!(
            "{FLOW_NAME_FIX} starts {} to fix {} finding(s) on {}, on {}; a step without you \
             stops when it prints nothing for {}s, or after {}s",
            mode_word(FlowMode::Unattended),
            fix.finding_ids().len(),
            fix.pr().url(),
            harness.program(),
            policy.step_idle.secs(),
            policy.step_timeout.secs(),
        );
        let queued = self.registry.queued();
        let effects = self
            .registry
            .change()
            .start_review_fix(worktree, policy, harness, fix)?;
        self.say_admitted(&queued);
        self.finish_started(worktree, &started, effects, worker_tx)
    }

    fn overnight_load(&self, project: Option<ProjectId>) -> Result<Vec<FlowHarness>, String> {
        if self.persist_blocked || self.persist_failure.is_some() {
            return Err("luned cannot save flows".to_owned());
        }
        if matches!(self.config.slots, config::LoadedSlots::Fallback) {
            return Err("waiting for valid flow limits".to_owned());
        }
        self.config.for_start(FLOW_NAME_DEFAULT)?;
        self.worktrees.projects().ok_or("waiting for worktrees")?;
        self.registry.check_overnight_capacity(project)?;
        Ok(self.registry.overnight_load().collect())
    }

    fn commit_overnight(&mut self, next: FlowRegistry) -> Result<(), String> {
        assert!(!self.persist_blocked);
        self.store
            .save(&next)
            .map_err(|why| format!("cannot save overnight flow: {why}"))?;
        *self.registry.change() = next;
        self.dirty = false;
        Ok(())
    }

    fn finish_started(
        &mut self,
        worktree: WorktreeId,
        started: &str,
        effects: Vec<FlowEffect>,
        worker_tx: &SyncSender<WorkerDone>,
    ) -> Result<api::FlowSummary, String> {
        self.cleaning.forget_retry(worktree);
        self.titles.forget(worktree);
        let queued = self
            .registry
            .summary(worktree)
            .filter(|summary| summary.status == FlowStatus::Queued)
            .and_then(|summary| summary.detail);
        let started = match queued {
            Some(waits) => format!("{started}; it waits, {waits}"),
            None => started.to_owned(),
        };
        let noted = self.noted(worktree, Kind::FlowStarted).detail(&started);
        self.say_noted(worktree, &started, noted);
        self.stages_said.remove(&worktree);
        self.bump_generation(worktree);
        self.forget_flow_files(worktree);
        self.dirty = true;
        self.dispatch(effects, worker_tx);
        self.flush_dirty();
        self.summary_for(worktree, unix_now_secs())
            .map(|summary| summary_to_api(&summary))
            .ok_or_else(|| "flow ended immediately on start".to_owned())
    }

    #[cfg(test)]
    fn control_flow(
        &mut self,
        worktree: WorktreeId,
        control: FlowControl,
        worker_tx: &SyncSender<WorkerDone>,
    ) -> Result<Option<api::FlowSummary>, String> {
        match self.control_request(worktree, ControlRequest::from_control(control), worker_tx) {
            ControlOutcome::Done(result) => result.map_err(|refused| refused.to_string()),
            ControlOutcome::NeedsAgyAuth => {
                panic!("paused Antigravity takeover requires pre-resolved auth")
            }
        }
    }

    fn control_request(
        &mut self,
        worktree: WorktreeId,
        request: ControlRequest,
        worker_tx: &SyncSender<WorkerDone>,
    ) -> ControlOutcome {
        let (control, agy_auth) = request.split();
        let summary = match self.applied_control(worktree, control, agy_auth, worker_tx) {
            ControlOutcome::NeedsAgyAuth => return ControlOutcome::NeedsAgyAuth,
            ControlOutcome::Done(result) => match *result {
                Ok(summary) => summary,
                Err(refused) => {
                    self.say(worktree, &format!("{} refused: {refused}", control.label()));
                    return ControlOutcome::done(Err(refused));
                }
            },
        };
        if let Some(why) = self.control_failure.take() {
            self.say(worktree, &format!("{}: {why}", control.label()));
            return ControlOutcome::refused(why);
        }
        ControlOutcome::done(Ok(summary))
    }

    fn set_flow_limits(
        &mut self,
        worktree: WorktreeId,
        update: StepLimitsUpdate,
    ) -> Result<api::FlowSummary, String> {
        let limits = match self.registry.change().set_step_limits(worktree, update) {
            Ok(limits) => limits,
            Err(why) => {
                self.say(worktree, &format!("step limits refused: {why}"));
                return Err(why);
            }
        };
        self.dirty = true;
        self.say(
            worktree,
            &format!(
                "step limits set to idle {}s, timeout {}s",
                limits.idle.secs(),
                limits.timeout.secs()
            ),
        );
        self.flush_dirty();
        let summary = self
            .summary_for(worktree, unix_now_secs())
            .expect("a paused flow whose limits just changed is active");
        assert_eq!(
            summary.step_limits, limits,
            "summary reports the applied step limits"
        );
        Ok(summary_to_api(&summary))
    }

    fn set_flow_hold(
        &mut self,
        worktree: WorktreeId,
        hold: Option<LandHold>,
        worker_tx: &SyncSender<WorkerDone>,
    ) -> Result<api::FlowSummary, String> {
        let was_held = self.registry.get(worktree).is_some_and(FlowRun::is_held);
        let effects = match self.registry.change().set_land_hold(worktree, hold) {
            Ok(LandHoldChange::Kept(effects)) => effects,
            Ok(LandHoldChange::Releases) => {
                let advance = ControlRequest::from_control(FlowControl::Advance);
                let ControlOutcome::Done(released) =
                    self.control_request(worktree, advance, worker_tx)
                else {
                    unreachable!("only a takeover needs Antigravity's sign-in");
                };
                return released
                    .map_err(|refused| refused.to_string())?
                    .ok_or_else(|| "flow ended when its land hold was released".to_owned());
            }
            Err(why) => {
                self.say(worktree, &format!("land hold refused: {why}"));
                return Err(why);
            }
        };
        self.dirty = true;
        if was_held {
            self.bump_generation(worktree);
        }
        self.dispatch(effects, worker_tx);
        self.flush_dirty();
        let summary = self
            .summary_for(worktree, unix_now_secs())
            .expect("a flow whose land hold just changed is active");
        let kept = if was_held {
            summary.detail.as_deref()
        } else {
            summary.pending_land_hold.as_deref()
        };
        self.say(worktree, &format!("land hold: {}", kept.unwrap_or("none")));
        Ok(summary_to_api(&summary))
    }

    fn set_start_after(
        &mut self,
        worktree: WorktreeId,
        gate: StartGate,
        worker_tx: &SyncSender<WorkerDone>,
    ) -> Result<api::FlowSummary, String> {
        let effects = self.registry.change().set_start_after(worktree, gate)?;
        self.dirty = true;
        self.bump_generation(worktree);
        self.dispatch(effects, worker_tx);
        self.flush_dirty();
        let summary = self
            .summary_for(worktree, unix_now_secs())
            .expect("a flow whose start dependency just changed is active");
        let waits = summary.detail.as_deref().unwrap_or("nothing");
        self.say(worktree, &format!("start dependency changed: {waits}"));
        Ok(summary_to_api(&summary))
    }

    fn move_flow(&mut self, worktree: WorktreeId, to: MoveTo) -> Result<api::FlowSummary, String> {
        let moved = self.registry.change().move_flow(worktree, to)?;
        let summary = self
            .summary_for(worktree, unix_now_secs())
            .expect("a flow that just moved is active");
        if moved {
            self.dirty = true;
            self.flush_dirty();
            self.say(
                worktree,
                &match summary.up_next {
                    Some(number) => format!("moves to number {number} of the flows that wait"),
                    None => "moves in the order".to_owned(),
                },
            );
        }
        Ok(summary_to_api(&summary))
    }

    fn report_flow_step(
        &mut self,
        worktree: WorktreeId,
        reason: &StepSaid,
        step_stamp: &StepStamp,
    ) -> Result<api::ReportFlowStepResponse, String> {
        self.read_session_file_for(worktree);
        if self
            .step_files
            .get(&worktree)
            .is_none_or(|run| run.stamp != *step_stamp)
        {
            let why =
                "step report does not match the currently running step on this flow".to_owned();
            self.say(worktree, &format!("report refused: {why}"));
            return Err(why);
        }
        let reported = match self.registry.change().report_step(worktree, reason.clone()) {
            Ok(reported) => reported,
            Err(why) => {
                self.say(worktree, &format!("report refused: {why}"));
                return Err(why);
            }
        };
        if reported.effect == ReportStepEffect::Recorded {
            let was_dirty = self.dirty;
            if let Err(why) = self.persist_transactional(was_dirty) {
                self.registry.change().revert_report_step(worktree);
                self.say(worktree, &format!("report not saved: {why}"));
                return Err(why);
            }
            let report_file = self
                .step_files
                .get(&worktree)
                .expect("a running unattended step has its step files tracked")
                .files
                .report_file
                .clone();
            if let Err(why) = store::write_step_report(&report_file, reason) {
                self.registry.change().revert_report_step(worktree);
                if let Err(revert_why) = self.store.save(&self.registry) {
                    self.dirty = true;
                    self.persist_failure = Some(revert_why);
                }
                let err = format!("step report file not written: {why}");
                self.say(worktree, &err);
                return Err(err);
            }
            let noted = self
                .noted(worktree, Kind::StepReported)
                .step(reported.step_name.as_str())
                .detail(reason.as_str());
            self.say_noted(
                worktree,
                &format!(
                    "{} reported: {}",
                    reported.step_name.as_str(),
                    reason.as_str()
                ),
                noted,
            );
        }
        let summary = self
            .summary_for(worktree, unix_now_secs())
            .expect("a flow whose running step just reported is active");
        Ok(api::ReportFlowStepResponse {
            flow: Some(summary_to_api(&summary)),
            step_name: reported.step_name.as_str().to_owned(),
            reason: reason.as_str().to_owned(),
        })
    }

    fn applied_switch(
        &mut self,
        worktree: WorktreeId,
        to: FlowHarness,
        then: FlowControl,
        worker_tx: &SyncSender<WorkerDone>,
    ) -> Result<Option<api::FlowSummary>, String> {
        self.read_session_file_for(worktree);
        let Some(run) = self.registry.get(worktree) else {
            return Err("worktree has no active flow".to_owned());
        };
        if let Some(busy) = self.paused_busy(worktree, run) {
            return Err(busy.refusal().to_string());
        }
        let before = run.phase().clone();
        let noted_switch = self.noted(worktree, Kind::FlowSwitched);
        let noted_control = control_kind(then).map(|kind| self.noted(worktree, kind));
        let switched =
            self.registry
                .change()
                .switch_harness(worktree, to, then, unix_now_secs())?;
        self.dirty = true;
        let after = self.registry.get(worktree);
        let moved = after.is_none_or(|run| *run.phase() != before);
        if moved {
            self.bump_generation(worktree);
        }
        let switch_said = match switched.switch {
            HarnessSwitch::Kept => format!("stays on {}", to.program()),
            HarnessSwitch::Now { from } => {
                format!("switched from {} to {}", from.program(), to.program())
            }
            HarnessSwitch::AtNextStep { from } => format!(
                "switches from {} to {} at its next step",
                from.program(),
                to.program()
            ),
        };
        self.say_noted(worktree, &switch_said, noted_switch.detail(&switch_said));
        self.bump_for_cross_worktree_effects(Some(worktree), &switched.effects);
        self.control_failure = None;
        self.dispatch_with_take_over_auth(switched.effects, None, worker_tx);
        if let Some(why) = self.control_failure.take() {
            self.say(worktree, &format!("{}: {why}", then.label()));
            self.settle_ended(worktree);
            self.flush_dirty();
            return Err(why);
        }
        if switched.controlled {
            let now = match self.registry.summary(worktree) {
                Some(summary) => summary.badge,
                None => "the flow is gone".to_owned(),
            };
            let said = format!("{} on {} — {now}", then.label(), to.program());
            match noted_control {
                Some(noted) => self.say_noted(worktree, &said, noted.detail(&now)),
                None => self.say(worktree, &said),
            }
        }
        self.settle_ended(worktree);
        self.flush_dirty();
        Ok(self
            .summary_for(worktree, unix_now_secs())
            .map(|summary| summary_to_api(&summary)))
    }

    fn applied_control(
        &mut self,
        worktree: WorktreeId,
        control: FlowControl,
        agy_auth: Option<AuthResolution>,
        worker_tx: &SyncSender<WorkerDone>,
    ) -> ControlOutcome {
        self.read_session_file_for(worktree);
        let Some(run) = self.registry.get(worktree) else {
            return ControlOutcome::refused("worktree has no active flow".to_owned());
        };
        let stops_the_step = matches!(control, FlowControl::Pause | FlowControl::Abort);
        let touches_execution = control != FlowControl::DismissNotice;
        let awaits_idle = control.awaits_idle();
        assert_eq!(
            awaits_idle,
            touches_execution && !stops_the_step,
            "idle-awaiting controls touch execution without stopping the step"
        );
        if awaits_idle && let Some(busy) = self.busy_wait(worktree, run) {
            return ControlOutcome::done(Err(busy.refusal()));
        }
        let network_retry = control == FlowControl::RetryStep && run.is_waiting_for_network();
        if control == FlowControl::TakeOver
            && agy_auth.is_none()
            && run.harness() == FlowHarness::Antigravity
            && run.take_over_opens_agent_immediately()
        {
            return ControlOutcome::NeedsAgyAuth;
        }
        let before = run.phase().clone();
        let was_dirty = self.dirty;
        let noted = control_kind(control).map(|kind| self.noted(worktree, kind));
        let effects = match self
            .registry
            .change()
            .control(worktree, control, unix_now_secs())
        {
            Ok(effects) => effects,
            Err(why) => return ControlOutcome::refused(why),
        };
        if !touches_execution {
            assert!(
                effects.is_empty(),
                "a control that does not touch execution emits no effects"
            );
        }
        self.dirty = true;
        if control == FlowControl::DismissNotice
            && let Err(why) = self.persist_transactional(was_dirty)
        {
            self.registry.change().revert_dismiss_notice(worktree);
            return ControlOutcome::refused(why);
        }
        let after = self.registry.get(worktree);
        let moved = after.is_none_or(|run| *run.phase() != before);
        if (touches_execution && moved) || control == FlowControl::TakeOver {
            self.bump_generation(worktree);
        }
        self.bump_for_cross_worktree_effects(Some(worktree), &effects);
        self.control_failure = None;
        if stops_the_step {
            self.stop_step_opening(worktree);
        }
        if network_retry {
            assert_eq!(
                effects.len(),
                1,
                "a manual network retry emits a single retry effect"
            );
            let effect = effects
                .into_iter()
                .next()
                .expect("a manual network retry emits one effect");
            self.github_waits.change().remove(&worktree);
            self.dispatch_tracked_network_retry(worktree, effect, worker_tx);
        } else {
            self.dispatch_with_take_over_auth(effects, agy_auth, worker_tx);
        }
        if self.control_failure.is_none() {
            let now = match self.registry.summary(worktree) {
                Some(summary) if control == FlowControl::TakeOver => {
                    assert!(
                        summary.status.is_stopping_for_take_over()
                            || summary.status.is_taken_over(),
                        "TakeOver leaves the flow stopping for take-over or taken over"
                    );
                    format!(
                        "{} ({})",
                        summary.badge,
                        step_and_skill(
                            summary.step,
                            &summary.stage_label,
                            summary.stage_skills.as_ref()
                        )
                    )
                }
                Some(summary) if control == FlowControl::DismissNotice => {
                    assert!(
                        summary.status.is_notice_dismissed(),
                        "DismissNotice leaves the flow paused or held with its notice dismissed"
                    );
                    summary.badge
                }
                Some(summary) => summary.badge,
                None => "the flow is gone".to_owned(),
            };
            let said = format!("{} — {now}", control.label());
            match noted {
                Some(noted) => self.say_noted(worktree, &said, noted.detail(&now)),
                None => self.say(worktree, &said),
            }
        }
        self.settle_ended(worktree);
        self.flush_dirty();
        ControlOutcome::done(Ok(self
            .summary_for(worktree, unix_now_secs())
            .map(|summary| summary_to_api(&summary))))
    }

    fn sync_review_watch(&mut self) {
        let Some(watch) = &self.review_watch else {
            return;
        };
        let mut remaining = Vec::new();
        for notice in std::mem::take(&mut self.pending_watch_notices) {
            let sent = match &notice {
                PendingWatchNotice::Finished { pr, head } => {
                    crate::review_watch::notify_flow_finished(watch, pr, head.clone())
                }
                PendingWatchNotice::Stopped { pr } => {
                    crate::review_watch::notify_flow_stopped(watch, pr)
                }
            };
            if !sent {
                push_watch_notice(&mut remaining, notice);
            }
        }
        self.pending_watch_notices = remaining;

        let mut live_ids = Vec::new();
        for (worktree, run) in self.registry.iter() {
            let Some(ctx) = run.review() else {
                continue;
            };
            live_ids.push(worktree);
            match run.phase() {
                FlowPhase::Done(lune_domain::flows::FlowDone::Reviewed) => {
                    if let Some((pr, head)) = self.active_review_cycles.remove(&worktree) {
                        if pr == *ctx.pr() && head == *ctx.head_sha() {
                            if !crate::review_watch::notify_flow_finished(watch, &pr, head.clone())
                            {
                                push_watch_notice(
                                    &mut self.pending_watch_notices,
                                    PendingWatchNotice::Finished { pr, head },
                                );
                            }
                        } else if !crate::review_watch::notify_flow_stopped(watch, &pr) {
                            push_watch_notice(
                                &mut self.pending_watch_notices,
                                PendingWatchNotice::Stopped { pr },
                            );
                        }
                    }
                }
                FlowPhase::Paused(_) => {
                    if let Some((pr, _)) = self.active_review_cycles.remove(&worktree)
                        && !crate::review_watch::notify_flow_stopped(watch, &pr)
                    {
                        push_watch_notice(
                            &mut self.pending_watch_notices,
                            PendingWatchNotice::Stopped { pr },
                        );
                    }
                }
                _ if run.is_active() => {
                    let next = (ctx.pr().clone(), ctx.head_sha().clone());
                    if let Some((old_pr, _)) = self.active_review_cycles.insert(worktree, next)
                        && old_pr != *ctx.pr()
                        && !crate::review_watch::notify_flow_stopped(watch, &old_pr)
                    {
                        push_watch_notice(
                            &mut self.pending_watch_notices,
                            PendingWatchNotice::Stopped { pr: old_pr },
                        );
                    }
                }
                _ => {
                    if let Some((pr, _)) = self.active_review_cycles.remove(&worktree)
                        && !crate::review_watch::notify_flow_stopped(watch, &pr)
                    {
                        push_watch_notice(
                            &mut self.pending_watch_notices,
                            PendingWatchNotice::Stopped { pr },
                        );
                    }
                }
            }
        }
        let dropped: Vec<(WorktreeId, GitHubPullPage)> = self
            .active_review_cycles
            .iter()
            .filter(|(wt, _)| !live_ids.contains(wt))
            .map(|(&wt, (pr, _))| (wt, pr.clone()))
            .collect();
        for (wt, pr) in dropped {
            self.active_review_cycles.remove(&wt);
            if !crate::review_watch::notify_flow_stopped(watch, &pr) {
                push_watch_notice(
                    &mut self.pending_watch_notices,
                    PendingWatchNotice::Stopped { pr },
                );
            }
        }
    }

    fn tell_core(&mut self, summaries: &BTreeMap<WorktreeId, FlowSummary>) {
        let now = unix_now_secs();
        self.badges_since
            .retain(|worktree, _| summaries.contains_key(worktree));
        let summaries: BTreeMap<WorktreeId, api::FlowSummary> = summaries
            .iter()
            .map(|(id, summary)| {
                let mut said = summary_to_api(summary);
                let since = BadgeSince::of(summary, now);
                let since = match self.badges_since.get(id) {
                    Some(kept) if kept.same(&since) => kept.secs,
                    Some(_) | None => {
                        self.badges_since.insert(*id, since.clone());
                        since.secs
                    }
                };
                said.since_secs = Some(since);
                (*id, said)
            })
            .collect();
        assert!(
            self.badges_since.len() == summaries.len(),
            "each flow told keeps when its badge last changed"
        );
        if self.told_summaries.as_ref() == Some(&summaries) {
            return;
        }
        if self
            .core
            .send(core::Command::Flows(summaries.clone()))
            .is_ok()
        {
            self.told_summaries = Some(summaries);
        }
    }

    fn handle_command(&mut self, command: Command, worker_tx: &SyncSender<WorkerDone>) {
        match command {
            Command::OvernightLoad { project, answer } => {
                self.load_config();
                let _ = answer.send(self.overnight_load(project));
            }
            Command::StartOvernight {
                worktree,
                folder,
                admission,
                issue,
                answer,
            } => {
                self.load_config();
                let result = (|| {
                    let dir = folder.dir.clone();
                    self.check_start(worktree, folder)?;
                    if self.worktree_dir(worktree)? != dir {
                        return Err(format!("the worktree moved from {dir}"));
                    }
                    if self.persist_blocked || self.persist_failure.is_some() {
                        return Err("luned cannot save flows".to_owned());
                    }
                    if !self.worktrees.is_known()
                        || matches!(self.config.slots, config::LoadedSlots::Fallback)
                    {
                        return Ok(OvernightStart::Held(
                            "waiting for worktrees and valid flow limits".to_owned(),
                        ));
                    }
                    self.admit_queued(worker_tx);
                    let spec = self.config.for_start(FLOW_NAME_DEFAULT)?.clone();
                    let Some(harness) =
                        admission.current(self.registry.overnight_load().count())?
                    else {
                        return Ok(OvernightStart::Held(
                            "checking the overnight window and budget again".to_owned(),
                        ));
                    };
                    let mut next = self.registry.clone();
                    let Some(effects) =
                        next.start_overnight(worktree, spec, harness, &issue, unix_now_secs())?
                    else {
                        return Ok(OvernightStart::Held(
                            "waiting for a free flow slot".to_owned(),
                        ));
                    };
                    if answer.is_closed() {
                        return Err("Talk stopped waiting for the start".to_owned());
                    }
                    self.commit_overnight(next)?;
                    let started = format!(
                        "Talk starts {} unattended on {}",
                        issue.url(),
                        harness.program()
                    );
                    self.finish_started(worktree, &started, effects, worker_tx)?;
                    Ok(OvernightStart::Started)
                })();
                let _ = answer.send(result);
            }
            Command::Start {
                worktree,
                folder,
                flow_name,
                mode,
                harness,
                harness_policy,
                entry,
                review_skills,
                effort,
                terms,
                answer,
            } => {
                self.load_config();
                log_config_warnings(&self.config.warnings);
                let result = self.start_flow_on_terms(
                    worktree,
                    folder,
                    flow_name.as_deref(),
                    mode,
                    harness,
                    harness_policy,
                    entry,
                    &review_skills,
                    effort,
                    terms,
                    worker_tx,
                );
                if let Err(why) = &result {
                    self.say(worktree, &format!("does not start: {why}"));
                    self.note_unstarted(worktree, why);
                }
                let _ = answer.send(result);
            }
            Command::DependencyState { worktree, answer } => {
                let state = match self.registry.get(worktree) {
                    Some(run)
                        if matches!(
                            run.phase(),
                            FlowPhase::Done(lune_domain::flows::FlowDone::Merged)
                        ) =>
                    {
                        DependencyState::Merged
                    }
                    Some(run) if !run.is_active() => DependencyState::NoActiveFlow,
                    Some(run) if run.can_land() => DependencyState::ActiveLanding,
                    Some(_) => DependencyState::ActiveNonLanding,
                    None => DependencyState::NoActiveFlow,
                };
                let _ = answer.send(state);
            }
            Command::FlowOfIssue { page, answer } => {
                let _ = answer.send(self.registry.flow_of_issue(&page));
            }
            Command::ShipUnstarted { worktree, why } => {
                self.say(worktree, &format!("does not start: {why}"));
                self.note_unstarted(worktree, &why);
            }
            Command::StartReview {
                worktree,
                folder,
                harness,
                review,
                review_skills,
                answer,
            } => {
                self.load_config();
                log_config_warnings(&self.config.warnings);
                let result = self.start_review_flow(
                    worktree,
                    folder,
                    harness,
                    review,
                    review_skills.as_ref(),
                    worker_tx,
                );
                if let Err(why) = &result {
                    self.say(worktree, &format!("does not start: {why}"));
                }
                let _ = answer.send(result);
            }
            Command::StartReviewFix {
                worktree,
                folder,
                harness,
                fix,
                answer,
            } => {
                self.load_config();
                log_config_warnings(&self.config.warnings);
                let result = self.start_review_fix_flow(worktree, folder, harness, fix, worker_tx);
                if let Err(why) = &result {
                    self.say(worktree, &format!("does not start: {why}"));
                }
                let _ = answer.send(result);
            }
            Command::Control {
                worktree,
                folder,
                request,
                answer,
            } => {
                let outcome = match folder.map(|folder| self.saw(worktree, folder)) {
                    Some(Seen::Gone) => {
                        let (control, _) = request.split();
                        let why = unknown_worktree(worktree);
                        self.say(worktree, &format!("{} refused: {why}", control.label()));
                        ControlOutcome::refused(why)
                    }
                    Some(Seen::Known) | None => self.control_request(worktree, request, worker_tx),
                };
                let _ = answer.send(outcome);
            }
            Command::Switch {
                worktree,
                folder,
                to,
                then,
                answer,
            } => {
                let result = match folder.map(|folder| self.saw(worktree, folder)) {
                    Some(Seen::Gone) => Err(unknown_worktree(worktree)),
                    Some(Seen::Known) | None => self.applied_switch(worktree, to, then, worker_tx),
                };
                if let Err(why) = &result {
                    self.say(
                        worktree,
                        &format!("Switch to {} refused: {why}", to.program()),
                    );
                }
                let _caller_dropped = answer.send(result);
            }
            Command::SetLimits {
                worktree,
                folder,
                update,
                answer,
            } => {
                let result = match self.saw(worktree, folder) {
                    Seen::Gone => {
                        let why = unknown_worktree(worktree);
                        self.say(worktree, &format!("step limits refused: {why}"));
                        Err(why)
                    }
                    Seen::Known => self.set_flow_limits(worktree, update),
                };
                let _caller_dropped = answer.send(result);
            }
            Command::SetHold {
                worktree,
                folder,
                hold,
                answer,
            } => {
                let result = match self.saw(worktree, folder) {
                    Seen::Gone => {
                        let why = unknown_worktree(worktree);
                        self.say(worktree, &format!("land hold refused: {why}"));
                        Err(why)
                    }
                    Seen::Known => self.set_flow_hold(worktree, hold, worker_tx),
                };
                let _caller_dropped = answer.send(result);
            }
            Command::SetStartAfter {
                worktree,
                folder,
                gate,
                answer,
            } => {
                let result = match self.saw(worktree, folder) {
                    Seen::Gone => Err(unknown_worktree(worktree)),
                    Seen::Known => self.set_start_after(worktree, gate, worker_tx),
                };
                if let Err(why) = &result {
                    self.say(worktree, &format!("start dependency refused: {why}"));
                }
                let _caller_dropped = answer.send(result);
            }
            Command::Move {
                worktree,
                folder,
                to,
                answer,
            } => {
                let result = match self.saw(worktree, folder) {
                    Seen::Gone => Err(unknown_worktree(worktree)),
                    Seen::Known => self.move_flow(worktree, to),
                };
                if let Err(why) = &result {
                    self.say(worktree, &format!("move refused: {why}"));
                }
                let _caller_dropped = answer.send(result);
            }
            Command::ReportStep {
                worktree,
                folder,
                reason,
                step_stamp,
                answer,
            } => {
                let result = match self.saw(worktree, folder) {
                    Seen::Gone => {
                        let why = unknown_worktree(worktree);
                        self.say(worktree, &format!("report refused: {why}"));
                        Err(why)
                    }
                    Seen::Known => self.report_flow_step(worktree, &reason, &step_stamp),
                };
                let _caller_dropped = answer.send(result);
            }
            Command::List { answer } => {
                self.load_config();
                let flows = self.summaries().values().map(summary_to_api).collect();
                let ship_review_skills = self
                    .config
                    .get(FLOW_NAME_DEFAULT)
                    .map(FlowSpec::default_review_skills)
                    .unwrap_or_default()
                    .into_iter()
                    .map(|skill| skill.as_str().to_owned())
                    .collect();
                let response = api::ListFlowsResponse {
                    flows,
                    defined_flows: self.config.names(),
                    config_warnings: self.warnings(),
                    flow_defaults: Some(api::FlowDefaults {
                        ship_review_skills,
                        review_skills: Some(api::ReviewSkillSelection {
                            skills: self.config.review.skills.to_api(),
                        }),
                    }),
                    github_budget: Some(github::client().snapshot().to_api()),
                    harnesses: self.api_harness_statuses(unix_now_secs()),
                };
                let _ = answer.send(response);
            }
            Command::HarnessQuotas { answer } => {
                self.reload_config_if_stale();
                let _ = answer.send(self.api_harness_statuses(unix_now_secs()));
            }
            Command::ActiveCleanups { answer } => {
                let _ = answer.send(self.cleaning.active(&self.registry));
            }
            Command::TerminalExited { view, exit } => {
                if self.ship_log_exited(view, exit) {
                    return;
                }
                let target = self
                    .registry
                    .iter()
                    .find(|(_, run)| run.active_view() == Some(view))
                    .map(|(worktree, _)| worktree);
                let Some(worktree) = target else {
                    self.remember_unclaimed_exit(view, exit);
                    return;
                };
                self.exited(worktree, view, exit, worker_tx);
            }
            Command::WorktreesKnown { dirs, revision } => {
                if self.worktrees.change().known_at(dirs, revision) == Snapshot::Older {
                    return;
                }
                self.place_worktrees();
                self.say_held_alerts();
                let before = self.registry.len();
                let mut removed_files: Vec<WorktreeId> = self
                    .step_files
                    .keys()
                    .copied()
                    .chain(self.registry.iter().map(|(id, _)| id))
                    .filter(|id| !self.worktrees.holds(*id))
                    .collect();
                removed_files.sort_unstable();
                removed_files.dedup();
                for worktree in removed_files {
                    self.forget_flow_files(worktree);
                }
                let worktrees = &self.worktrees;
                self.stop_files.retain(|id, _| worktrees.holds(*id));
                let retain_effects = self
                    .registry
                    .change()
                    .retain_worktrees(|id| worktrees.holds(id));
                self.generations
                    .change()
                    .retain(|id, _| worktrees.holds(*id));
                for (id, cell) in &self.generation_cells {
                    if !worktrees.holds(*id) {
                        cell.store(0, Ordering::Release);
                    }
                }
                self.generation_cells.retain(|id, _| worktrees.holds(*id));
                self.last_push_generation
                    .retain(|id, _| worktrees.holds(*id));
                self.failure_files.retain(|id, _| worktrees.holds(*id));
                self.last_pr_poll.retain(|id, _| worktrees.holds(*id));
                self.pr_poll_in_flight.retain(|id, _| worktrees.holds(*id));
                self.trust_check_in_flight
                    .retain(|id, _| worktrees.holds(*id));
                self.selector_check_in_flight
                    .retain(|id, _| worktrees.holds(*id));
                self.last_selector_check
                    .retain(|id, _| worktrees.holds(*id));
                self.network_retry_in_flight
                    .change()
                    .retain(|id, _| worktrees.holds(*id));
                self.github_waits
                    .change()
                    .retain(|id, _| worktrees.holds(*id));
                if self.registry.len() != before || !retain_effects.is_empty() {
                    self.dirty = true;
                }
                if !retain_effects.is_empty() {
                    self.bump_for_cross_worktree_effects(None, &retain_effects);
                    self.dispatch(retain_effects, worker_tx);
                }
                self.dispatch_due_network_retries(unix_now_secs(), worker_tx);
                self.keep_ship_logs();
            }
            Command::AttachReviewWatch(watch) => {
                self.review_watch = Some(watch);
            }
            Command::GitHubEvent(page) => {
                let matching_after: Vec<(WorktreeId, PullPage)> = self
                    .registry
                    .iter()
                    .filter_map(|(worktree, _)| {
                        let watched = self.registry.watched_dependency(worktree)?;
                        (watched.same_repository(&page) && watched.number() == page.number())
                            .then_some((worktree, watched))
                    })
                    .collect();
                for (worktree, watched) in matching_after {
                    if !self.pr_poll_in_flight.contains_key(&worktree)
                        && !self.github_waits.contains_key(&worktree)
                    {
                        self.dispatch_dependency_check(worktree, watched, worker_tx, None);
                    }
                }
                let matching: Vec<WorktreeId> = self
                    .registry
                    .iter()
                    .filter_map(|(worktree, run)| {
                        let (watched, _) = run.watched_pull_page()?;
                        (watched.same_repository(&page) && watched.number() == page.number())
                            .then_some(worktree)
                    })
                    .collect();
                for worktree in matching {
                    if !self.pr_poll_in_flight.contains_key(&worktree)
                        && !self.github_waits.contains_key(&worktree)
                    {
                        self.dispatch_pr_poll(worktree, worker_tx, None);
                    }
                }
            }
            Command::AgentSessions(sessions) => {
                let worktrees: Vec<(WorktreeId, ViewId)> = self
                    .registry
                    .iter()
                    .filter_map(|(wt, run)| Some((wt, run.active_view()?)))
                    .collect();
                for (worktree, view) in worktrees {
                    if let Some(session_id) = sessions.get(&view)
                        && self
                            .registry
                            .get(worktree)
                            .and_then(FlowRun::resume_session)
                            .map(SessionId::as_str)
                            != Some(session_id.as_str())
                    {
                        let effects = self.registry.change().handle(
                            worktree,
                            FlowEvent::SessionCaptured {
                                view,
                                session_id: session_id.clone(),
                            },
                            unix_now_secs(),
                        );
                        self.log_alerts(effects);
                        self.dirty = true;
                    }
                }
            }
            Command::MuxReplaced { lost_views } => {
                self.handle_mux_replaced(&lost_views);
            }
        }
    }

    fn handle_worker_done(&mut self, done: WorkerDone, worker_tx: &SyncSender<WorkerDone>) {
        self.handle_worker_done_at(done, unix_now_secs(), worker_tx);
    }

    fn handle_worker_done_at(
        &mut self,
        done: WorkerDone,
        now_secs: u64,
        worker_tx: &SyncSender<WorkerDone>,
    ) {
        let WorkerDone {
            worktree,
            generation,
            report,
            slot,
        } = done;
        drop(slot);
        if let WorkerReport::SharedTurn(result) = report {
            self.handle_shared_turn_result(result, worker_tx);
            return;
        }
        let told_to_stop = match &report {
            WorkerReport::OpenStep {
                agent: StepAgent::Unattended { stop, .. },
                ..
            } => {
                let opening = self
                    .step_openings
                    .change()
                    .remove(&worktree)
                    .expect("an opening step was tracked");
                assert_eq!(&opening.stop, stop, "a worktree opens one step at a time");
                opening.told_to_stop
            }
            WorkerReport::OpenStep {
                agent: StepAgent::Interactive,
                ..
            }
            | WorkerReport::PrPoll(_)
            | WorkerReport::AgentQuotaRead { .. }
            | WorkerReport::TrustCheck(_)
            | WorkerReport::SelectorCheck { .. }
            | WorkerReport::Operation(_)
            | WorkerReport::GitHubRateLimited { .. }
            | WorkerReport::StepEnded(_)
            | WorkerReport::TakeOverFailed { .. }
            | WorkerReport::SharedTurn(_) => false,
        };
        if told_to_stop {
            assert_ne!(
                Some(generation),
                self.generation(worktree),
                "a step told to stop belongs to a flow that moved on"
            );
        }
        let is_poll_report = matches!(
            report,
            WorkerReport::PrPoll(_)
                | WorkerReport::AgentQuotaRead { .. }
                | WorkerReport::GitHubRateLimited {
                    effect: RetryableGitHub::PollPr | RetryableGitHub::CheckDependency { .. },
                    ..
                }
        );
        if is_poll_report && self.pr_poll_in_flight.get(&worktree) == Some(&generation) {
            self.pr_poll_in_flight.remove(&worktree);
        }
        if matches!(report, WorkerReport::TrustCheck(_))
            && self.trust_check_in_flight.get(&worktree) == Some(&generation)
        {
            self.trust_check_in_flight.remove(&worktree);
        }
        let clears_network_retry = matches!(
            report,
            WorkerReport::Operation(_)
                | WorkerReport::GitHubRateLimited { .. }
                | WorkerReport::OpenStep { .. }
                | WorkerReport::StepEnded(_)
                | WorkerReport::TakeOverFailed { .. }
        );
        if clears_network_retry && self.network_retry_in_flight.get(&worktree) == Some(&generation)
        {
            self.network_retry_in_flight.change().remove(&worktree);
        }
        if Some(generation) != self.generation(worktree) {
            self.abandoned(worktree, generation, report, told_to_stop);
            return;
        }
        if let WorkerReport::GitHubRateLimited { effect, hit } = report {
            let now = Instant::now();
            let wait_secs = hit.retry_after.as_secs().max(1);
            let retry_at = now + hit.retry_after;
            let retry_at_secs = now_secs.saturating_add(wait_secs);
            self.say(
                worktree,
                &format!(
                    "waiting for GitHub ({}, retry in {wait_secs}s): {}",
                    hit.caller, hit.why
                ),
            );
            self.github_waits.change().insert(
                worktree,
                PendingGitHubRetry {
                    generation,
                    retry_at,
                    retry_at_secs,
                    why: hit.why,
                    effect,
                },
            );
            self.dirty = true;
            return;
        }
        if let WorkerReport::AgentQuotaRead {
            harness,
            resets_at_secs,
            snapshot,
        } = report
        {
            self.handle_agent_quota_read(
                worktree,
                harness,
                resets_at_secs,
                &snapshot,
                now_secs,
                worker_tx,
            );
            return;
        }
        if matches!(report, WorkerReport::TrustCheck(None)) {
            return;
        }
        let report = match report {
            WorkerReport::SelectorCheck { dir, result } => {
                if self.selector_check_in_flight.get(&worktree) != Some(&generation) {
                    return;
                }
                self.selector_check_in_flight.remove(&worktree);
                if self.worktrees.folder(worktree) != Some(&dir)
                    || !self.registry.awaits_turn_behind_another(worktree)
                {
                    return;
                }
                let why = match result {
                    Ok(None) => return,
                    Err(error) => {
                        self.say(worktree, &format!("in-line selector check failed: {error}"));
                        return;
                    }
                    Ok(Some(github::LocalWorktreeIssue::Detached)) => {
                        "the worktree is on no branch".to_owned()
                    }
                    Ok(Some(github::LocalWorktreeIssue::UnreadableSelector { branch })) => format!(
                        "gh pr view cannot read rebasing branch {:?} as a branch",
                        branch.as_str()
                    ),
                };
                self.say(worktree, &format!("in-line wait stopped: {why}"));
                WorkerReport::Operation(FlowEvent::WorkerFailed { why })
            }
            other => other,
        };
        if matches!(report, WorkerReport::PrPoll(None)) {
            if matches!(
                self.github_waits.get(&worktree),
                Some(PendingGitHubRetry {
                    effect: RetryableGitHub::PollPr | RetryableGitHub::CheckDependency { .. },
                    ..
                })
            ) {
                self.github_waits.change().remove(&worktree);
            }
            return;
        }
        self.github_waits.change().remove(&worktree);
        let mut report = report;
        if let WorkerReport::OpenStep {
            agent: StepAgent::Unattended { stop, order },
            event,
            ..
        } = &mut report
            && let &mut FlowEvent::ViewOpened { view } = event
        {
            let ordered = order.as_ref().map_or(Ok(()), |order| {
                self.ordered_step(worktree, view, order)
                    .map_err(|why| format!("the ship's log was not told of the step: {why}"))
            });
            match ordered {
                Ok(()) => self.output_opened_in(worktree, stop, view),
                Err(why) => *event = FlowEvent::ViewOpenFailed { why },
            }
        }
        let event = match report {
            WorkerReport::StepEnded(terminal) => {
                match self.take_over_terminal(worktree, terminal) {
                    Ok(()) => FlowEvent::TakeOverOpened(TakeOverConfirmed::Agent),
                    Err(why) => {
                        self.say(worktree, &format!("the takeover failed: {why}"));
                        FlowEvent::TakeOverFailed { why: Some(why) }
                    }
                }
            }
            WorkerReport::TakeOverFailed { why } => {
                self.say(worktree, &format!("the takeover failed: {why}"));
                FlowEvent::TakeOverFailed { why: Some(why) }
            }
            WorkerReport::PrPoll(None)
            | WorkerReport::AgentQuotaRead { .. }
            | WorkerReport::TrustCheck(None)
            | WorkerReport::SelectorCheck { .. }
            | WorkerReport::GitHubRateLimited { .. }
            | WorkerReport::SharedTurn(_) => return,
            WorkerReport::PrPoll(Some(event))
            | WorkerReport::TrustCheck(Some(event))
            | WorkerReport::Operation(event)
            | WorkerReport::OpenStep { event, .. } => event,
        };
        let opened = match &event {
            FlowEvent::ViewOpened { view } => Some(*view),
            _ => None,
        };
        let advances_remote_head = matches!(
            &event,
            FlowEvent::PushFinished { result: Ok(_), .. }
                | FlowEvent::LeasePushFinished { result: Ok(_), .. }
                | FlowEvent::BatchStacked {
                    outcome: BatchStackOutcome::Stacked { .. },
                    ..
                }
                | FlowEvent::RemoteHeadReconciled {
                    outcome: RemoteHeadOutcome::Adopted { .. },
                    ..
                }
                | FlowEvent::MergeFinished {
                    outcome: MergeOutcome::Merged,
                    ..
                }
        );
        if advances_remote_head {
            self.last_push_generation.insert(worktree, generation);
        }
        if let FlowEvent::LandingTurnLost(wait) = &event {
            self.shared_turns
                .on_turn_lost(worktree, wait, Instant::now());
        }
        if self
            .registry
            .get(worktree)
            .is_some_and(|run| run.enters_agent_step_on(&event))
        {
            self.maybe_prefer_earlier_harness_for_next_step(worktree, now_secs);
        }
        let prev_network_attempts = self
            .registry
            .get(worktree)
            .and_then(FlowRun::network_wait)
            .map(lune_domain::flows::NetworkWait::attempts);
        let effects = self.registry.change().handle(worktree, event, now_secs);
        self.dirty = true;
        if let Some(wait) = self.registry.get(worktree).and_then(FlowRun::network_wait)
            && Some(wait.attempts()) != prev_network_attempts
        {
            let wait_secs = wait.retry_at_secs().saturating_sub(now_secs);
            self.say(
                worktree,
                &format!(
                    "waiting for network (attempt {}, retry in {wait_secs}s): {}",
                    wait.attempts(),
                    wait.why()
                ),
            );
        }
        self.bump_for_cross_worktree_effects(Some(worktree), &effects);
        self.settle_ended(worktree);
        self.dispatch(effects, worker_tx);
        if let Some(view) = opened
            && let Some(exit) = self.unclaimed_exits.remove(&view)
            && self.registry.get(worktree).and_then(FlowRun::active_view) == Some(view)
        {
            self.exited(worktree, view, exit, worker_tx);
        }
    }

    fn abandoned(
        &mut self,
        worktree: WorktreeId,
        generation: NonZeroU64,
        report: WorkerReport,
        told_to_stop: bool,
    ) {
        if let WorkerReport::Operation(FlowEvent::BatchStacked {
            outcome: BatchStackOutcome::Stacked { stack_head, .. },
            ..
        }) = &report
        {
            let supersedes = self
                .last_push_generation
                .get(&worktree)
                .is_none_or(|&prev| generation > prev);
            if supersedes
                && self
                    .registry
                    .change()
                    .record_abandoned_batch_push(worktree, stack_head.clone())
            {
                self.last_push_generation.insert(worktree, generation);
                self.dirty = true;
            }
            return;
        }
        let (agent, view_name, view) = match report {
            WorkerReport::StepEnded(_) | WorkerReport::TakeOverFailed { .. } => {
                self.say(
                    worktree,
                    "the takeover did not open, as the flow moved on while its step stopped",
                );
                return;
            }
            WorkerReport::OpenStep {
                view_name,
                agent,
                event: FlowEvent::ViewOpened { view },
            } => (agent, view_name, view),
            WorkerReport::OpenStep { .. }
            | WorkerReport::PrPoll(_)
            | WorkerReport::AgentQuotaRead { .. }
            | WorkerReport::TrustCheck(_)
            | WorkerReport::SelectorCheck { .. }
            | WorkerReport::Operation(_)
            | WorkerReport::GitHubRateLimited { .. }
            | WorkerReport::SharedTurn(_) => {
                return;
            }
        };
        if matches!(&agent, StepAgent::Unattended { order: Some(_), .. }) {
            return;
        }
        if let StepAgent::Unattended { stop, .. } = &agent
            && !told_to_stop
            && let Err(why) = write_stop(stop)
        {
            self.say(
                worktree,
                &format!(
                    "the step in view {view} opened after the flow moved on, and could not be \
                     told to stop: {why}"
                ),
            );
        }
        match self
            .registry
            .change()
            .late_view_opened(worktree, view, &view_name)
        {
            LateView::HeldByPause => {
                self.dirty = true;
                if let StepAgent::Unattended { stop, .. } = &agent
                    && self
                        .step_files
                        .get(&worktree)
                        .is_some_and(|run| run.files.stop == *stop)
                {
                    self.output_opened_in(worktree, stop, view);
                }
            }
            LateView::Unheld => self.close_step_view(Some(view)),
        }
    }

    fn output_opened_in(&mut self, worktree: WorktreeId, stop: &Path, view: ViewId) {
        let Some(run) = self.step_files.get_mut(&worktree) else {
            return;
        };
        assert_eq!(run.files.stop, stop, "the files are the opened step's");
        assert!(run.output_view.is_none(), "a step's output is one view's");
        run.output_view = Some(view);
    }

    fn kept_output(&self, worktree: WorktreeId, view: ViewId) -> Option<&Path> {
        let run = self.step_files.get(&worktree)?;
        let output = run.files.output.as_path();
        (run.output_view == Some(view) && output.is_file()).then_some(output)
    }

    fn exited(
        &mut self,
        worktree: WorktreeId,
        view: ViewId,
        exit: TerminalExit,
        worker_tx: &SyncSender<WorkerDone>,
    ) {
        self.read_session_file_for(worktree);
        let kept = match self.kept_output(worktree, view) {
            Some(output) => format!("; {} keeps what it printed", output.display()),
            None => String::new(),
        };
        self.say(
            worktree,
            &format!("the step in view {view} ended with {exit}{kept}"),
        );
        let step_view = self.registry.get(worktree).and_then(FlowRun::active_view);
        let failure = if exit.is_success() || step_view != Some(view) {
            None
        } else {
            self.read_failure_file_for(worktree)
        };
        let effects = self.registry.change().handle(
            worktree,
            FlowEvent::TerminalExited {
                view,
                exit,
                failure,
            },
            unix_now_secs(),
        );
        self.dirty = true;
        self.dispatch(effects, worker_tx);
    }

    fn sweep(&mut self, worker_tx: &SyncSender<WorkerDone>) {
        self.sweep_at(Instant::now(), unix_now_secs(), worker_tx);
    }

    fn dispatch_tracked_network_retry(
        &mut self,
        worktree: WorktreeId,
        effect: FlowEffect,
        worker_tx: &SyncSender<WorkerDone>,
    ) {
        let generation = self.current_generation(worktree);
        self.network_retry_in_flight
            .change()
            .insert(worktree, generation);
        let more = self.dispatch_one(effect, &mut None, worker_tx);
        if !more.is_empty()
            || !self
                .registry
                .get(worktree)
                .is_some_and(FlowRun::is_waiting_for_network)
        {
            self.network_retry_in_flight.change().remove(&worktree);
        }
        assert!(self.network_retry_in_flight.len() <= FLOWS_MAX);
        self.dispatch(more, worker_tx);
    }

    fn dispatch_due_network_retries(&mut self, now_secs: u64, worker_tx: &SyncSender<WorkerDone>) {
        if !self.worktrees.is_known() {
            return;
        }
        let worktrees: Vec<WorktreeId> = self.registry.iter().map(|(id, _)| id).collect();
        assert!(worktrees.len() <= FLOWS_MAX);
        for worktree in worktrees {
            if self.network_retry_in_flight.contains_key(&worktree)
                || self.github_waits.contains_key(&worktree)
            {
                continue;
            }
            if let Some(effect) = self.registry.network_retry_effect(worktree, now_secs) {
                self.dispatch_tracked_network_retry(worktree, effect, worker_tx);
            }
        }
    }

    fn sweep_at(&mut self, now: Instant, now_secs: u64, worker_tx: &SyncSender<WorkerDone>) {
        self.reload_config_if_changed();
        self.dirty |= self.registry.change_if(|registry| {
            let changed = self.cleaning.collect(registry, &self.worktrees);
            (changed, changed)
        });
        if self.registry.iter().any(|(_, run)| {
            run.merged_cleanup()
                .is_some_and(lune_domain::flows::MergedCleanup::is_active)
        }) {
            self.flush_dirty();
            if !self.dirty && !self.persist_blocked {
                self.cleaning.start_due(
                    &self.registry,
                    &self.worktrees,
                    &self.core,
                    &self.layouts,
                    &self.prune_config,
                );
            }
        }
        let due_retries: Vec<WorktreeId> = self
            .github_waits
            .iter()
            .filter_map(|(&worktree, pending)| (pending.retry_at <= now).then_some(worktree))
            .collect();
        for worktree in due_retries {
            if let Some(pending) = self.github_waits.change().remove(&worktree)
                && self.generation(worktree) == Some(pending.generation)
            {
                self.dirty = true;
                self.retry_github_wait(worktree, pending.effect, worker_tx);
            }
        }
        self.dispatch_due_network_retries(now_secs, worker_tx);
        let worktrees: Vec<WorktreeId> = self.registry.iter().map(|(id, _)| id).collect();
        let registry = &self.registry;
        self.limit_resumes_tried.retain(|worktree, _| {
            registry.get(*worktree).is_some_and(|run| {
                run.github_limit().is_some() || run.agent_quota_limit().is_some()
            })
        });
        let active_landing_pollers = worktrees
            .iter()
            .filter(|&&wt| {
                if let Some(pr) = self.registry.watched_dependency(wt) {
                    return !github::client().is_stream_listening(&pr);
                }
                if self.registry.awaits_turn_behind_another(wt) {
                    return false;
                }
                match self.registry.get(wt) {
                    Some(run) if run.expects_pr_snapshots() => {
                        let streamed = run
                            .watched_pull_page()
                            .is_some_and(|(page, _)| github::client().is_stream_listening(&page));
                        !streamed || run.is_settling_pr_wait(now_secs)
                    }
                    _ => false,
                }
            })
            .count();
        let active_background_pollers = worktrees
            .iter()
            .filter(|&&wt| {
                self.registry.watched_dependency(wt).is_none()
                    && !self.registry.awaits_turn_behind_another(wt)
                    && self
                        .registry
                        .get(wt)
                        .is_some_and(|run| !run.expects_pr_snapshots() && run.waits_on_github())
            })
            .count();
        let mut due_polls = Vec::new();
        let mut due_dependencies = Vec::new();
        let mut due_trust_checks = Vec::new();
        let mut due_selector_checks = Vec::new();
        for worktree in worktrees {
            if self.worktrees.holds(worktree)
                && !self.persist_blocked
                && self.persist_failure.is_none()
                && let Some(reason) = self
                    .registry
                    .get(worktree)
                    .and_then(FlowRun::overnight_retry)
            {
                let mut next = self.registry.clone();
                let effects = next
                    .retry_overnight_read(worktree, now_secs)
                    .expect("the same paused flow can retry its GitHub read");
                if let Err(why) = self.commit_overnight(next) {
                    self.say(worktree, &why);
                    self.persist_failure = Some(why);
                    self.dirty = true;
                    continue;
                }
                self.bump_generation(worktree);
                let detail = "Talk retried a GitHub read once";
                let noted = self
                    .noted(worktree, Kind::TalkQueue)
                    .action("resumed")
                    .reason(reason.label())
                    .detail(detail);
                self.say_noted(worktree, detail, noted);
                journal::note(self.noted(worktree, Kind::FlowResumed).detail(detail));
                self.dispatch(effects, worker_tx);
                continue;
            }
            self.read_session_file_for(worktree);
            if !self.trust_check_in_flight.contains_key(&worktree)
                && let Some(run) = self.registry.get(worktree)
                && let Some(view) = run.active_trust_check_view()
            {
                due_trust_checks.push((worktree, view, run.harness()));
            }
            match self.registry.get(worktree).and_then(FlowRun::github_limit) {
                Some(GitHubLimit::Unread) => self.dispatch_limit_read(worktree, worker_tx),
                Some(GitHubLimit::Resets { at_secs }) if at_secs <= now_secs => {
                    self.resume_after_limit(
                        worktree,
                        "GitHub's rate limit reset, so the flow resumes itself",
                        worker_tx,
                    );
                }
                Some(GitHubLimit::Resets { .. }) | None => {}
            }
            match self
                .registry
                .get(worktree)
                .and_then(FlowRun::agent_quota_limit)
            {
                Some(AgentQuotaLimit::Unread) => {
                    self.dispatch_agent_quota_read(worktree, worker_tx);
                }
                Some(AgentQuotaLimit::Resets { at_secs }) if at_secs <= now_secs => {
                    self.wake_after_agent_quota(worktree, now_secs, worker_tx);
                }
                Some(AgentQuotaLimit::Resets { .. }) | None => {}
            }
            if self.github_waits.contains_key(&worktree)
                || self.pr_poll_in_flight.contains_key(&worktree)
            {
                continue;
            }
            if let Some(pr) = self.registry.watched_dependency(worktree) {
                let base = if github::client().is_stream_listening(&pr) {
                    LAND_STREAMED_POLL_INTERVAL
                } else {
                    LAND_POLL_INTERVAL
                };
                let interval = github::client().poll_interval(
                    github::PollTier::Landing,
                    base,
                    active_landing_pollers,
                );
                if self
                    .last_pr_poll
                    .get(&worktree)
                    .is_none_or(|at| at.elapsed() >= interval)
                {
                    let max_age = github::client()
                        .pr_cache_ttl()
                        .min(interval.saturating_sub(Duration::from_secs(1)));
                    due_dependencies.push((worktree, pr, max_age));
                }
                continue;
            }
            if self.registry.awaits_turn_behind_another(worktree) {
                if !self.selector_check_in_flight.contains_key(&worktree)
                    && self.last_selector_check.get(&worktree).is_none_or(|at| {
                        now.saturating_duration_since(*at) >= SELECTOR_CHECK_INTERVAL
                    })
                    && let Ok(dir) = self.worktree_dir(worktree)
                {
                    due_selector_checks.push((worktree, dir));
                }
                continue;
            }
            let interval = match self.registry.get(worktree) {
                Some(run) if run.expects_pr_snapshots() => {
                    let streamed = run
                        .watched_pull_page()
                        .is_some_and(|(page, _)| github::client().is_stream_listening(&page));
                    let base = if streamed && !run.is_settling_pr_wait(now_secs) {
                        LAND_STREAMED_POLL_INTERVAL
                    } else {
                        LAND_POLL_INTERVAL
                    };
                    Some(github::client().poll_interval(
                        github::PollTier::Landing,
                        base,
                        active_landing_pollers,
                    ))
                }
                Some(run) if run.waits_on_github() => Some(github::client().poll_interval(
                    github::PollTier::Background,
                    GITHUB_WATCH_INTERVAL,
                    active_background_pollers,
                )),
                _ => None,
            };
            if let Some(interval) = interval
                && self
                    .last_pr_poll
                    .get(&worktree)
                    .is_none_or(|at| at.elapsed() >= interval)
            {
                let max_age = github::client()
                    .pr_cache_ttl()
                    .min(interval.saturating_sub(Duration::from_secs(1)));
                due_polls.push((worktree, max_age));
            }
        }
        for (worktree, view, harness) in due_trust_checks {
            self.dispatch_trust_check(worktree, view, harness, worker_tx);
        }
        self.dispatch_selector_checks(due_selector_checks, now, worker_tx);
        self.dispatch_due_pr_polls(&due_polls, worker_tx);
        for (worktree, pr, max_age) in due_dependencies {
            self.dispatch_dependency_check(worktree, pr, worker_tx, Some(max_age));
        }
    }

    fn retry_github_wait(
        &mut self,
        worktree: WorktreeId,
        effect: RetryableGitHub,
        worker_tx: &SyncSender<WorkerDone>,
    ) {
        let flow_effect = match effect {
            RetryableGitHub::CheckStagePostConditions { require_open_pr } => {
                FlowEffect::CheckStagePostConditions {
                    worktree,
                    require_open_pr,
                }
            }
            RetryableGitHub::RunRebase => FlowEffect::RunRebase { worktree },
            RetryableGitHub::StackBatch {
                pr_url,
                riders,
                replacing_head,
            } => FlowEffect::StackBatch {
                worktree,
                pr_url,
                riders,
                replacing_head,
            },
            RetryableGitHub::KeepChecks { pr_url } => FlowEffect::KeepChecks { worktree, pr_url },
            RetryableGitHub::CheckFixChecksPostConditions { previous_head } => {
                FlowEffect::CheckFixChecksPostConditions {
                    worktree,
                    previous_head,
                }
            }
            RetryableGitHub::Merge(merge) => merge.into_flow_effect(worktree),
            RetryableGitHub::PollPr => {
                self.dispatch_pr_poll(worktree, worker_tx, Some(github::client().pr_cache_ttl()));
                return;
            }
            RetryableGitHub::CheckDependency { pr } => {
                self.dispatch_dependency_check(
                    worktree,
                    pr,
                    worker_tx,
                    Some(github::client().pr_cache_ttl()),
                );
                return;
            }
            RetryableGitHub::PushIfAhead { mark_ready } => FlowEffect::PushIfAhead {
                worktree,
                mark_ready,
            },
        };
        if self
            .registry
            .get(worktree)
            .is_some_and(FlowRun::is_waiting_for_network)
        {
            self.dispatch_tracked_network_retry(worktree, flow_effect, worker_tx);
        } else {
            let more = self.dispatch_one(flow_effect, &mut None, worker_tx);
            self.dispatch(more, worker_tx);
        }
    }

    fn read_session_file_for(&mut self, worktree: WorktreeId) {
        let Some(view) = self.registry.get(worktree).and_then(FlowRun::active_view) else {
            return;
        };
        let Some(step) = self.step_files.get_mut(&worktree) else {
            return;
        };
        let SessionOut::Awaited { resumed } = &step.session else {
            return;
        };
        #[cfg(test)]
        self.session_file_reads
            .set(self.session_file_reads.get() + 1);
        let read = match store::read_session_out(&step.files.session_out) {
            Ok(None) => return,
            Ok(Some(id)) if resumed.as_ref() == Some(&id) => return,
            Ok(Some(id)) => Ok(id),
            Err(why) => Err(why),
        };
        step.session = SessionOut::Settled;
        let session_id = match read {
            Ok(id) => id,
            Err(why) => {
                self.say(worktree, &format!("unreadable session file: {why}"));
                return;
            }
        };
        if self
            .registry
            .get(worktree)
            .and_then(FlowRun::resume_session)
            == Some(&session_id)
        {
            return;
        }
        let effects = self.registry.change().handle(
            worktree,
            FlowEvent::SessionCaptured {
                view,
                session_id: session_id.as_str().to_owned(),
            },
            unix_now_secs(),
        );
        self.log_alerts(effects);
        self.dirty = true;
    }

    fn read_failure_file_for(&self, worktree: WorktreeId) -> Option<StepFailure> {
        let path = self.failure_files.get(&worktree)?;
        match store::read_step_failure(path) {
            Ok(failure) => failure,
            Err(why) => {
                log::say(&format!(
                    "flow worktree {worktree}: unreadable step failure: {why}"
                ));
                None
            }
        }
    }

    fn worktree_dir(&self, worktree: WorktreeId) -> Result<Dir, String> {
        self.worktrees
            .folder(worktree)
            .cloned()
            .ok_or_else(|| unknown_worktree(worktree))
    }

    fn dispatch(&mut self, initial: Vec<FlowEffect>, worker_tx: &SyncSender<WorkerDone>) {
        self.dispatch_with_take_over_auth(initial, None, worker_tx);
    }

    fn dispatch_with_take_over_auth(
        &mut self,
        initial: Vec<FlowEffect>,
        mut agy_auth: Option<AuthResolution>,
        worker_tx: &SyncSender<WorkerDone>,
    ) {
        let mut queue = VecDeque::from(initial);
        for _ in 0..EFFECTS_DISPATCH_MAX {
            let Some(effect) = queue.pop_front() else {
                break;
            };
            self.say_stage(effect.worktree());
            let more = self.dispatch_one(effect, &mut agy_auth, worker_tx);
            queue.extend(more);
        }
        assert!(
            queue.is_empty(),
            "flow effect dispatch exceeded limit of {EFFECTS_DISPATCH_MAX}"
        );
    }

    fn dispatch_one(
        &mut self,
        effect: FlowEffect,
        agy_auth: &mut Option<AuthResolution>,
        worker_tx: &SyncSender<WorkerDone>,
    ) -> Vec<FlowEffect> {
        match effect {
            FlowEffect::Alert {
                worktree,
                title,
                detail,
                about,
                ..
            } => {
                if matches!(about, Alerted::Done(_)) {
                    self.settle_ended(worktree);
                }
                self.say_alert(AlertSaid {
                    worktree,
                    title,
                    detail,
                    about,
                });
                Vec::new()
            }
            FlowEffect::OpenInteractiveStage {
                worktree,
                view_name,
                harness,
                stage,
                replaces,
            } => {
                self.failure_files.remove(&worktree);
                let noted = self
                    .noted(worktree, Kind::StepStarted)
                    .step(&view_name)
                    .detail(&format!("{} for you", harness.program()));
                self.say_noted(
                    worktree,
                    &format!(
                        "step {view_name} opens {} for you, with no time limit",
                        harness.program()
                    ),
                    noted,
                );
                let pr_url = self
                    .registry
                    .get(worktree)
                    .and_then(|run| run.last_pr_url().cloned());
                let dir = match self.worktree_dir(worktree) {
                    Ok(dir) => dir,
                    Err(why) => {
                        self.close_step_view(replaces);
                        self.dirty = true;
                        return self.registry.change().handle(
                            worktree,
                            FlowEvent::ViewOpenFailed { why },
                            unix_now_secs(),
                        );
                    }
                };
                let generation = self.current_generation(worktree);
                let effort = self.current_effort(worktree);
                let argv = move || {
                    ops::interactive_stage_argv(&dir, harness, &stage, pr_url.as_ref(), effort)
                };
                let reported_name = view_name.clone();
                let report = move |event| WorkerReport::OpenStep {
                    view_name: reported_name,
                    agent: StepAgent::Interactive,
                    event,
                };
                let opening = Opening {
                    view_name,
                    harness,
                    replaces,
                    step_stamp: None,
                    order: None,
                };
                self.spawn_open_terminal(
                    worktree, generation, report, None, opening, argv, worker_tx,
                )
            }
            FlowEffect::OpenUnattendedStage {
                worktree,
                view_name,
                harness,
                stage,
                limits,
                resume,
                handoff,
                replaces,
            } => {
                let work = if let Some(resume) = resume {
                    let (review_dir, wants_text_out, access) = match &stage {
                        UnattendedStage::Review {
                            review,
                            stage: review_stage,
                            ..
                        } => (
                            self.store
                                .review_dir_path(review.pr(), review.head_sha())
                                .ok(),
                            matches!(review_stage, ReviewStage::Audit(_)),
                            ops::StepAccess::ReviewOnly,
                        ),
                        UnattendedStage::Ship(_) | UnattendedStage::ReviewFix(_) => {
                            (None, false, ops::StepAccess::Standard)
                        }
                    };
                    StepWork::Continue {
                        prompt: ops::continue_stage_prompt(
                            &stage,
                            review_dir.as_deref(),
                            &resume.nudge,
                        ),
                        session: resume.session,
                        wants_text_out,
                        access,
                    }
                } else {
                    let dir = match self.worktree_dir(worktree) {
                        Ok(dir) => dir,
                        Err(why) => {
                            self.close_step_view(replaces);
                            self.dirty = true;
                            return self.registry.change().handle(
                                worktree,
                                FlowEvent::ViewOpenFailed { why },
                                unix_now_secs(),
                            );
                        }
                    };
                    match stage {
                        UnattendedStage::Ship(ship_stage) => {
                            let pr_url = self
                                .registry
                                .get(worktree)
                                .and_then(|run| run.last_pr_url().cloned());
                            StepWork::FreshShipStage {
                                dir,
                                stage: ship_stage,
                                pr_url,
                            }
                        }
                        UnattendedStage::Review {
                            review,
                            stage: review_stage,
                            audits,
                        } => match self.store.review_dir_path(review.pr(), review.head_sha()) {
                            Ok(review_dir) => StepWork::FreshReviewStage {
                                dir,
                                review: Box::new((review, review_dir)),
                                stage: review_stage,
                                audits,
                            },
                            Err(why) => {
                                self.close_step_view(replaces);
                                self.dirty = true;
                                return self.registry.change().handle(
                                    worktree,
                                    FlowEvent::ViewOpenFailed { why },
                                    unix_now_secs(),
                                );
                            }
                        },
                        UnattendedStage::ReviewFix(fix) => {
                            match self
                                .store
                                .review_dir_path(fix.pr(), fix.reviewed_head_sha())
                            {
                                Ok(review_dir) => StepWork::FreshReviewFixStage {
                                    dir,
                                    fix: Box::new((fix, review_dir)),
                                },
                                Err(why) => {
                                    self.close_step_view(replaces);
                                    self.dirty = true;
                                    return self.registry.change().handle(
                                        worktree,
                                        FlowEvent::ViewOpenFailed { why },
                                        unix_now_secs(),
                                    );
                                }
                            }
                        }
                    }
                };
                let step = UnattendedStep {
                    opening: Opening {
                        view_name,
                        harness,
                        replaces,
                        step_stamp: None,
                        order: None,
                    },
                    work,
                    limits,
                    handoff,
                };
                self.open_unattended_step(worktree, step, worker_tx)
            }
            FlowEffect::OpenUnattendedHelper {
                worktree,
                view_name,
                harness,
                prompt,
                limits,
                resume_session,
                replaces,
            } => {
                let work = match resume_session {
                    Some(session) => StepWork::Continue {
                        prompt,
                        session,
                        wants_text_out: false,
                        access: ops::StepAccess::Standard,
                    },
                    None => StepWork::FreshHelper(prompt),
                };
                self.open_unattended_step(
                    worktree,
                    UnattendedStep {
                        opening: Opening {
                            view_name,
                            harness,
                            replaces,
                            step_stamp: None,
                            order: None,
                        },
                        work,
                        limits,
                        handoff: None,
                    },
                    worker_tx,
                )
            }
            FlowEffect::CloseStepView { view, .. } => {
                self.close_step_view(Some(view));
                Vec::new()
            }
            FlowEffect::OpenTakeOver { worktree, opens } => {
                if self.control_failure.is_some() {
                    return self.registry.change().handle(
                        worktree,
                        FlowEvent::TakeOverFailed { why: None },
                        unix_now_secs(),
                    );
                }
                match opens {
                    TakeOverOpens::PausedView(view) => {
                        match self.take_over_paused_view(worktree, view) {
                            Ok(()) => self.registry.change().handle(
                                worktree,
                                FlowEvent::TakeOverOpened(TakeOverConfirmed::PausedView(view)),
                                unix_now_secs(),
                            ),
                            Err(why) => {
                                self.control_failure = Some(format!(
                                    "the flow paused, but the takeover did not open: {why}"
                                ));
                                Vec::new()
                            }
                        }
                    }
                    TakeOverOpens::Agent {
                        view_name,
                        harness,
                        session_id,
                        after_stopping,
                        access,
                    } => match ops::takeover_argv(
                        harness,
                        session_id.as_ref(),
                        access,
                        self.current_effort(worktree),
                    ) {
                        Ok(argv) => {
                            let terminal = TakeOverTerminal {
                                view_name,
                                harness,
                                argv,
                            };
                            self.open_take_over(
                                worktree,
                                terminal,
                                after_stopping,
                                agy_auth.take(),
                                worker_tx,
                            )
                        }
                        Err(why) => {
                            self.control_failure =
                                Some(format!("the takeover could not be made: {why}"));
                            self.registry.change().handle(
                                worktree,
                                FlowEvent::TakeOverFailed { why: None },
                                unix_now_secs(),
                            )
                        }
                    },
                }
            }
            FlowEffect::StopStep { worktree, view } => {
                self.stop_step(worktree, view);
                Vec::new()
            }
            FlowEffect::CheckStagePostConditions {
                worktree,
                require_open_pr,
            } => {
                let generation = self.current_generation(worktree);
                let dir = self.worktree_dir(worktree);
                self.spawn_github_worker(
                    worktree,
                    generation,
                    RetryableGitHub::CheckStagePostConditions { require_open_pr },
                    worker_tx,
                    move || {
                        let result = match dir {
                            Ok(dir) => {
                                ops::check_stage_post_conditions_checked(&dir, require_open_pr)?
                            }
                            Err(why) => Err(lune_domain::flows::StageGateFailure::Failed(why)),
                        };
                        Ok(FlowEvent::StagePostConditionsChecked(result))
                    },
                )
            }
            FlowEffect::CheckReviewStage {
                worktree,
                review,
                stage,
            } => {
                let generation = self.current_generation(worktree);
                let dir = self.worktree_dir(worktree);
                let review_dir = self.store.review_dir_path(review.pr(), review.head_sha());
                let text_outs = self
                    .step_files
                    .get(&worktree)
                    .map_or_else(Vec::new, StepRunFiles::all_text_outs);
                self.spawn_worker(
                    worktree,
                    generation,
                    WorkerReport::Operation,
                    worker_tx,
                    move || {
                        let result = match (dir, review_dir) {
                            (Ok(dir), Ok(review_dir)) => match stage {
                                ReviewStage::Audit(artifact) => ops::check_review_audit(
                                    &dir,
                                    review.head_sha(),
                                    &review_dir,
                                    &artifact,
                                    &text_outs,
                                ),
                                ReviewStage::Triage => {
                                    ops::check_review_triage(&dir, &review_dir, &review)
                                }
                            },
                            (Err(why), _) | (_, Err(why)) => {
                                Err(lune_domain::flows::StageGateFailure::Failed(why))
                            }
                        };
                        FlowEvent::StagePostConditionsChecked(
                            result.map(|()| lune_domain::flows::StageGatePass::Clean),
                        )
                    },
                )
            }
            FlowEffect::CheckReviewFix { worktree, fix } => {
                let generation = self.current_generation(worktree);
                let dir = self.worktree_dir(worktree);
                let review_dir = self
                    .store
                    .review_dir_path(fix.pr(), fix.reviewed_head_sha());
                self.spawn_worker(
                    worktree,
                    generation,
                    WorkerReport::Operation,
                    worker_tx,
                    move || {
                        let result = match (dir, review_dir) {
                            (Ok(dir), Ok(review_dir)) => {
                                ops::check_review_fix(&dir, &review_dir, &fix)
                            }
                            (Err(why), _) | (_, Err(why)) => {
                                Err(lune_domain::flows::StageGateFailure::Failed(why))
                            }
                        };
                        FlowEvent::StagePostConditionsChecked(
                            result.map(|()| lune_domain::flows::StageGatePass::Clean),
                        )
                    },
                )
            }
            FlowEffect::OpenFindingsView { worktree } => {
                match layouts::ask(&self.layouts, |answer| {
                    layouts::Command::OpenFindingsBackground { worktree, answer }
                }) {
                    Some(Ok(_)) => {}
                    Some(Err(why)) => {
                        self.say(worktree, &format!("could not open findings view: {why}"));
                    }
                    None => {
                        self.say(worktree, "could not open findings view: layouts actor gone");
                    }
                }
                Vec::new()
            }
            FlowEffect::ClearReviewArtifact {
                worktree,
                review,
                artifact,
            } => {
                if let Ok(review_dir) = self.store.review_dir_path(review.pr(), review.head_sha())
                    && let Err(why) = ops::clear_review_artifact(&review_dir, &artifact)
                {
                    self.say(
                        worktree,
                        &format!("could not clear skipped {}: {why}", artifact.file_name()),
                    );
                }
                Vec::new()
            }
            FlowEffect::PushIfAhead {
                worktree,
                mark_ready,
            } => {
                let generation = self.current_generation(worktree);
                let dir = self.worktree_dir(worktree);
                let guard = self.action_guard(worktree);
                let replacing = self
                    .registry
                    .get(worktree)
                    .and_then(FlowRun::batch_pushed_head)
                    .cloned();
                let check_arrived = self
                    .registry
                    .get(worktree)
                    .is_some_and(FlowRun::is_waiting_for_network);
                self.spawn_github_worker(
                    worktree,
                    generation,
                    RetryableGitHub::PushIfAhead {
                        mark_ready: mark_ready.clone(),
                    },
                    worker_tx,
                    move || {
                        let dir = match dir {
                            Ok(dir) => dir,
                            Err(why) => {
                                return Ok(FlowEvent::PushFinished {
                                    result: Err(why),
                                    now_secs: unix_now_secs(),
                                });
                            }
                        };
                        let mut lost_turn = None;
                        let mut result = ops::retried_while_transient(
                            || {
                                if let Err(wait) = guard.check(Some(&dir)) {
                                    lost_turn = Some(wait);
                                    return Err("shared landing turn lost before push".to_owned());
                                }
                                ops::push_if_ahead_replacing(
                                    &dir,
                                    replacing.as_ref(),
                                    check_arrived,
                                )
                            },
                            thread::sleep,
                        );
                        if let Some(wait) = lost_turn {
                            return Ok(FlowEvent::LandingTurnLost(wait));
                        }
                        if result.is_ok()
                            && let Some(repo) = github::local_repository(&dir)
                        {
                            github::client().invalidate_repo(&repo);
                        }
                        if result.is_ok()
                            && let Some(page) = mark_ready.as_ref()
                        {
                            if let Err(wait) = guard.check(Some(&dir)) {
                                return Ok(FlowEvent::LandingTurnLost(wait));
                            }
                            if let Err(why) = ops::mark_pr_ready_checked(&dir, page)? {
                                result = Err(why);
                            }
                        }
                        Ok(FlowEvent::PushFinished {
                            result,
                            now_secs: unix_now_secs(),
                        })
                    },
                )
            }
            FlowEffect::PushForceWithLease {
                worktree,
                expected_head,
            } => {
                let generation = self.current_generation(worktree);
                let dir = self.worktree_dir(worktree);
                let guard = self.action_guard(worktree);
                let replacing = self
                    .registry
                    .get(worktree)
                    .and_then(FlowRun::batch_pushed_head)
                    .cloned();
                let check_arrived = self
                    .registry
                    .get(worktree)
                    .is_some_and(FlowRun::is_waiting_for_network);
                self.spawn_worker(
                    worktree,
                    generation,
                    WorkerReport::Operation,
                    worker_tx,
                    move || {
                        let mut lost_turn = None;
                        let result = dir.and_then(|dir| {
                            let pushed = ops::retried_while_transient(
                                || {
                                    if let Err(wait) = guard.check(Some(&dir)) {
                                        lost_turn = Some(wait);
                                        return Err(
                                            "shared landing turn lost before lease push".to_owned()
                                        );
                                    }
                                    ops::push_force_with_lease_replacing(
                                        &dir,
                                        &expected_head,
                                        replacing.as_ref(),
                                        check_arrived,
                                    )
                                },
                                thread::sleep,
                            );
                            if pushed.is_ok()
                                && let Some(repo) = github::local_repository(&dir)
                            {
                                github::client().invalidate_repo(&repo);
                            }
                            pushed
                        });
                        if let Some(wait) = lost_turn {
                            return FlowEvent::LandingTurnLost(wait);
                        }
                        FlowEvent::LeasePushFinished {
                            result,
                            now_secs: unix_now_secs(),
                        }
                    },
                )
            }
            FlowEffect::ReconcileRemoteHead {
                worktree,
                expected_head,
                base_name,
            } => {
                let generation = self.current_generation(worktree);
                let dir = self.worktree_dir(worktree);
                self.spawn_worker(
                    worktree,
                    generation,
                    WorkerReport::Operation,
                    worker_tx,
                    move || {
                        let outcome = match dir {
                            Ok(dir) => {
                                let checked = ops::retried_while_transient(
                                    || ops::reconcile_remote_head(&dir, &expected_head, &base_name),
                                    thread::sleep,
                                );
                                match checked {
                                    Ok(outcome) => {
                                        if matches!(
                                            outcome,
                                            lune_domain::flows::RemoteHeadOutcome::Adopted { .. }
                                        ) && let Some(repo) = github::local_repository(&dir)
                                        {
                                            github::client().invalidate_repo(&repo);
                                        }
                                        outcome
                                    }
                                    Err(why) => lune_domain::flows::RemoteHeadOutcome::Failed(why),
                                }
                            }
                            Err(why) => lune_domain::flows::RemoteHeadOutcome::Failed(why),
                        };
                        FlowEvent::RemoteHeadReconciled {
                            outcome,
                            now_secs: unix_now_secs(),
                        }
                    },
                )
            }
            FlowEffect::PollPr { worktree } => {
                let _ = self.wake_github.try_send(());
                self.dispatch_pr_poll(worktree, worker_tx, None);
                Vec::new()
            }
            FlowEffect::CheckDependency { worktree, pr } => {
                let _ = self.wake_github.try_send(());
                self.dispatch_dependency_check(worktree, pr, worker_tx, None);
                Vec::new()
            }
            FlowEffect::CatchUpBranch { worktree } => {
                let generation = self.current_generation(worktree);
                let dir = self.worktree_dir(worktree);
                self.spawn_worker(
                    worktree,
                    generation,
                    WorkerReport::Operation,
                    worker_tx,
                    move || {
                        FlowEvent::BranchCaughtUp(dir.and_then(|dir| {
                            ops::retried_while_transient(|| ops::catch_up(&dir), thread::sleep)
                        }))
                    },
                )
            }
            FlowEffect::RunRebase { worktree } => {
                let generation = self.current_generation(worktree);
                let dir = self.worktree_dir(worktree);
                let replacing = self
                    .registry
                    .get(worktree)
                    .and_then(FlowRun::batch_pushed_head)
                    .cloned();
                self.spawn_github_worker(
                    worktree,
                    generation,
                    RetryableGitHub::RunRebase,
                    worker_tx,
                    move || {
                        let outcome = match dir {
                            Ok(dir) => ops::run_rebase_checked(&dir, replacing.as_ref())?,
                            Err(why) => lune_domain::flows::RebaseOutcome::Failed(why),
                        };
                        Ok(FlowEvent::RebaseFinished(outcome))
                    },
                )
            }
            FlowEffect::StackBatch {
                worktree,
                pr_url,
                riders,
                replacing_head,
            } => {
                let generation = self.current_generation(worktree);
                let generation_cell = self.generation_cell(worktree, generation);
                let dir = self.worktree_dir(worktree);
                let guard = self.action_guard(worktree);
                let rider_dirs: Vec<(WorktreeId, Result<Dir, String>)> = riders
                    .iter()
                    .map(|member| (member.worktree, self.worktree_dir(member.worktree)))
                    .collect();
                let retry = RetryableGitHub::StackBatch {
                    pr_url: pr_url.clone(),
                    riders,
                    replacing_head: replacing_head.clone(),
                };
                self.spawn_github_worker(worktree, generation, retry, worker_tx, move || {
                    if let Err(wait) = guard.check(dir.as_ref().ok()) {
                        return Ok(FlowEvent::LandingTurnLost(wait));
                    }
                    let lost_turn = std::cell::RefCell::new(None);
                    let outcome = match dir {
                        Ok(dir) => ops::stack_batch_checked(
                            &dir,
                            &pr_url,
                            &rider_dirs,
                            replacing_head.as_ref(),
                            || {
                                if generation_cell.load(Ordering::Acquire) != generation.get() {
                                    return false;
                                }
                                if let Err(wait) = guard.check(Some(&dir)) {
                                    *lost_turn.borrow_mut() = Some(wait);
                                    return false;
                                }
                                true
                            },
                        )?,
                        Err(why) => BatchStackOutcome::Failed(why),
                    };
                    if let Some(wait) = lost_turn.into_inner() {
                        return Ok(FlowEvent::LandingTurnLost(wait));
                    }
                    Ok(FlowEvent::BatchStacked {
                        outcome,
                        now_secs: unix_now_secs(),
                    })
                })
            }
            FlowEffect::CheckRebasePostConditions { worktree, onto } => {
                let generation = self.current_generation(worktree);
                let dir = self.worktree_dir(worktree);
                self.spawn_worker(
                    worktree,
                    generation,
                    WorkerReport::Operation,
                    worker_tx,
                    move || {
                        let result =
                            dir.and_then(|dir| ops::check_rebase_post_conditions(&dir, &onto));
                        FlowEvent::RebasePostConditionsChecked(result)
                    },
                )
            }
            FlowEffect::KeepChecks { worktree, pr_url } => {
                let generation = self.current_generation(worktree);
                let retry_url = pr_url.clone();
                self.spawn_github_worker(
                    worktree,
                    generation,
                    RetryableGitHub::KeepChecks { pr_url: retry_url },
                    worker_tx,
                    move || {
                        let result = ops::retried_while_transient_checked(
                            || ops::fetch_checks_checked(&pr_url),
                            thread::sleep,
                        )?;
                        Ok(FlowEvent::ChecksFetched(result))
                    },
                )
            }
            FlowEffect::CheckFixChecksPostConditions {
                worktree,
                previous_head,
            } => {
                let generation = self.current_generation(worktree);
                let dir = self.worktree_dir(worktree);
                let retry_head = previous_head.clone();
                self.spawn_github_worker(
                    worktree,
                    generation,
                    RetryableGitHub::CheckFixChecksPostConditions {
                        previous_head: retry_head,
                    },
                    worker_tx,
                    move || {
                        let result = match dir {
                            Ok(dir) => {
                                ops::check_fix_checks_post_conditions_checked(&dir, &previous_head)?
                            }
                            Err(why) => Err(lune_domain::flows::FixChecksGateFailure::Failed(why)),
                        };
                        Ok(FlowEvent::FixChecksPostConditionsChecked(result))
                    },
                )
            }
            FlowEffect::MergePr {
                worktree,
                pr_url,
                merge_method,
                expected_head,
            } => self.dispatch_merge(
                worktree,
                MergeDispatch::single(pr_url, merge_method, expected_head),
                worker_tx,
            ),
            FlowEffect::MergeBatch {
                worktree,
                pr_url,
                merge_method,
                expected_head,
                riders,
            } => self.dispatch_merge(
                worktree,
                MergeDispatch::batch(pr_url, merge_method, expected_head, riders),
                worker_tx,
            ),
        }
    }

    fn dispatch_merge(
        &mut self,
        worktree: WorktreeId,
        merge: MergeDispatch,
        worker_tx: &SyncSender<WorkerDone>,
    ) -> Vec<FlowEffect> {
        let generation = self.current_generation(worktree);
        let generation_cell = self.generation_cell(worktree, generation);
        let dir = self.worktree_dir(worktree);
        let guard = self.action_guard(worktree);
        let wake_github = self.wake_github.clone();
        let check_arrived = self
            .registry
            .get(worktree)
            .is_some_and(FlowRun::is_waiting_for_network);
        let retry = RetryableGitHub::Merge(merge.clone());
        self.spawn_github_worker(worktree, generation, retry, worker_tx, move || {
            let outcome = match dir {
                Ok(dir) => {
                    let lost_turn = std::cell::Cell::new(None);
                    let still_current = || {
                        if generation_cell.load(Ordering::Acquire) != generation.get() {
                            return false;
                        }
                        if let Err(wait) = guard.check(Some(&dir)) {
                            lost_turn.set(Some(wait));
                            return false;
                        }
                        true
                    };
                    let outcome = ops::merged_unless_lasting_checked(
                        || merge.run(&dir, check_arrived, still_current),
                        thread::sleep,
                    )?;
                    if let Some(wait) = lost_turn.into_inner() {
                        assert!(
                            matches!(outcome, MergeOutcome::Failed(_)),
                            "a lost landing turn stops the merge before GitHub accepts it"
                        );
                        return Ok(FlowEvent::LandingTurnLost(wait));
                    }
                    outcome
                }
                Err(why) => MergeOutcome::Failed(why),
            };
            let _ = wake_github.try_send(());
            Ok(FlowEvent::MergeFinished {
                outcome,
                now_secs: unix_now_secs(),
            })
        })
    }

    fn dispatch_selector_checks(
        &mut self,
        due: Vec<(WorktreeId, Dir)>,
        now: Instant,
        worker_tx: &SyncSender<WorkerDone>,
    ) {
        if due.is_empty() {
            return;
        }
        let Some(slot) = try_acquire_worker(&self.workers_active) else {
            return;
        };
        assert!(due.len() <= FLOWS_MAX);
        let mut tasks = Vec::with_capacity(due.len());
        let mut dispatched = Vec::with_capacity(due.len());
        for (worktree, dir) in due {
            let generation = self.current_generation(worktree);
            let previous = self.selector_check_in_flight.insert(worktree, generation);
            assert!(previous.is_none());
            dispatched.push(worktree);
            tasks.push((worktree, generation, dir));
        }
        let tx = worker_tx.clone();
        let spawned = thread::Builder::new()
            .name("flow-selector-check".to_owned())
            .spawn(move || {
                let _slot = slot;
                for (worktree, generation, dir) in tasks {
                    let result = panics::contained(|| github::check_local_worktree_selector(&dir))
                        .unwrap_or_else(|Panicked| Err("selector check panicked".to_owned()));
                    if tx
                        .send(WorkerDone {
                            worktree,
                            generation,
                            report: WorkerReport::SelectorCheck { dir, result },
                            slot: None,
                        })
                        .is_err()
                    {
                        break;
                    }
                }
            });
        match spawned {
            Ok(_) => {
                #[cfg(test)]
                self.selector_check_dispatches
                    .set(self.selector_check_dispatches.get() + 1);
                for worktree in dispatched {
                    self.last_selector_check.insert(worktree, now);
                }
            }
            Err(error) => {
                log::say(&format!("could not spawn selector check worker: {error}"));
                for worktree in dispatched {
                    self.selector_check_in_flight.remove(&worktree);
                }
            }
        }
    }

    fn dispatch_due_pr_polls(
        &mut self,
        due: &[(WorktreeId, Duration)],
        worker_tx: &SyncSender<WorkerDone>,
    ) {
        assert!(due.len() <= FLOWS_MAX);
        match due {
            [] => return,
            &[(worktree, max_age)] => {
                return self.dispatch_pr_poll(worktree, worker_tx, Some(max_age));
            }
            _ => {}
        }
        let Some(slot) = try_acquire_worker(&self.workers_active) else {
            return;
        };
        let mut tasks = Vec::with_capacity(due.len());
        for &(worktree, max_age) in due {
            if let Ok(dir) = self.worktree_dir(worktree) {
                tasks.push(BatchPollTask {
                    worktree,
                    generation: self.current_generation(worktree),
                    dir,
                    max_age,
                });
            }
        }
        if tasks.len() < 2 {
            drop(slot);
            if let Some(task) = tasks.pop() {
                self.dispatch_pr_poll(task.worktree, worker_tx, Some(task.max_age));
            }
            return;
        }
        let dispatched: Vec<_> = tasks
            .iter()
            .map(|task| (task.worktree, task.generation))
            .collect();
        let tx = worker_tx.clone();
        let spawned = thread::Builder::new()
            .name("flow-pr-batch".to_owned())
            .spawn(move || {
                let jobs = pr_poll_jobs(tasks);
                run_poll_jobs(&slot, jobs.len(), |index| jobs[index].run(&tx));
            });
        if let Err(error) = spawned {
            log::say(&format!("could not spawn PR batch poll worker: {error}"));
            for &(worktree, max_age) in due {
                self.dispatch_pr_poll(worktree, worker_tx, Some(max_age));
            }
            return;
        }
        let now = Instant::now();
        for (worktree, generation) in dispatched {
            let previous = self.pr_poll_in_flight.insert(worktree, generation);
            assert!(previous.is_none());
            self.last_pr_poll.insert(worktree, now);
        }
    }

    fn handle_agent_quota_read(
        &mut self,
        worktree: WorktreeId,
        harness: FlowHarness,
        resets_at_secs: u64,
        snapshot: &HarnessQuotaSnapshot,
        now_secs: u64,
        worker_tx: &SyncSender<WorkerDone>,
    ) {
        self.harness_refusals
            .record(harness, resets_at_secs, now_secs);
        let mut merged_snapshot = snapshot.clone();
        self.harness_refusals
            .apply_to_snapshot(&mut merged_snapshot, now_secs);
        #[cfg(test)]
        let overridden_snapshot = self
            .harness_snapshot_override
            .as_ref()
            .map(|override_snap| {
                let mut overridden = override_snap.clone();
                overridden.mark_refused(harness, resets_at_secs);
                overridden
            });
        #[cfg(test)]
        let snapshot = overridden_snapshot.as_ref().unwrap_or(&merged_snapshot);
        #[cfg(not(test))]
        let snapshot = &merged_snapshot;
        let Some(run) = self.registry.get(worktree) else {
            return;
        };
        if run.agent_quota_limit() != Some(AgentQuotaLimit::Unread) {
            return;
        }
        let policy = run.harness_policy();
        let current = run.harness();
        let step_moves = run.step_harness_moves();
        let overnight = run.is_overnight();
        let decision = choose_for_quota_move(
            policy,
            current,
            step_moves,
            overnight,
            &self.harnesses_config,
            snapshot,
            |candidate| {
                self.registry
                    .get(worktree)
                    .is_some_and(|r| r.efforts_compatible(candidate))
            },
            resets_at_secs,
            now_secs,
        );
        match decision {
            QuotaMoveDecision::Switch {
                to,
                switch_reason,
                harness_reason,
            } => {
                let noted_switch = self.noted(worktree, Kind::FlowSwitched);
                match self.registry.change().switch_harness_for_quota(
                    worktree,
                    to,
                    harness_reason,
                    now_secs,
                ) {
                    Ok(switched) => {
                        self.dirty = true;
                        self.bump_generation(worktree);
                        let said = format!(
                            "switched from {} to {}: {switch_reason}",
                            current.program(),
                            to.program()
                        );
                        self.say_noted(worktree, &said, noted_switch.detail(&said));
                        self.bump_for_cross_worktree_effects(Some(worktree), &switched.effects);
                        self.dispatch(switched.effects, worker_tx);
                        self.settle_ended(worktree);
                        self.flush_dirty();
                        return;
                    }
                    Err(why) => {
                        self.say(
                            worktree,
                            &format!(
                                "could not switch from {} to {}: {why}",
                                current.program(),
                                to.program()
                            ),
                        );
                    }
                }
            }
            QuotaMoveDecision::Wait {
                resets_at_secs: wait_at,
                earliest_harness,
            } => {
                self.say(
                    worktree,
                    &format!(
                        "all harnesses out of quota; waits until {} UTC (earliest reset: {})",
                        utc_day_clock(wait_at),
                        earliest_harness.program()
                    ),
                );
                let effects = self.registry.change().handle(
                    worktree,
                    FlowEvent::AgentQuotaLimitRead {
                        resets_at_secs: wait_at,
                    },
                    now_secs,
                );
                self.dirty = true;
                self.dispatch(effects, worker_tx);
                self.flush_dirty();
                return;
            }
            QuotaMoveDecision::StayAndWait {
                resets_at_secs: wait_at,
            } => {
                self.say(
                    worktree,
                    &format!("waits for agent quota until {} UTC", utc_day_clock(wait_at)),
                );
                let effects = self.registry.change().handle(
                    worktree,
                    FlowEvent::AgentQuotaLimitRead {
                        resets_at_secs: wait_at,
                    },
                    now_secs,
                );
                self.dirty = true;
                self.dispatch(effects, worker_tx);
                self.flush_dirty();
                return;
            }
        }
        let effects = self.registry.change().handle(
            worktree,
            FlowEvent::AgentQuotaLimitRead { resets_at_secs },
            now_secs,
        );
        self.dirty = true;
        self.dispatch(effects, worker_tx);
        self.flush_dirty();
    }

    fn wake_after_agent_quota(
        &mut self,
        worktree: WorktreeId,
        now_secs: u64,
        worker_tx: &SyncSender<WorkerDone>,
    ) {
        let tried_lately = self
            .limit_resumes_tried
            .get(&worktree)
            .is_some_and(|at| at.elapsed() < GITHUB_WATCH_INTERVAL);
        if tried_lately {
            return;
        }
        let Some(run) = self.registry.get(worktree) else {
            return;
        };
        if !run.harness_policy().allows_move() || !self.harnesses_config.is_ordered() {
            self.resume_after_limit(
                worktree,
                "the wait for agent quota ended, so the flow resumes itself",
                worker_tx,
            );
            return;
        }
        let policy = run.harness_policy();
        let current = run.harness();
        let step_moves = run.step_harness_moves();
        let overnight = run.is_overnight();
        let snapshot = self.harness_snapshot(now_secs);
        let decision = choose_after_quota_wait(
            policy,
            current,
            step_moves,
            overnight,
            &self.harnesses_config,
            &snapshot,
            |candidate| {
                self.registry
                    .get(worktree)
                    .is_some_and(|r| r.efforts_compatible(candidate))
            },
            now_secs,
        );
        match decision {
            QuotaWakeDecision::SwitchAndResume {
                to,
                switch_reason,
                harness_reason,
            } => {
                self.limit_resumes_tried.insert(worktree, Instant::now());
                assert!(self.limit_resumes_tried.len() <= FLOWS_MAX);
                let noted_switch = self.noted(worktree, Kind::FlowSwitched);
                match self.registry.change().switch_harness_for_quota(
                    worktree,
                    to,
                    harness_reason,
                    now_secs,
                ) {
                    Ok(switched) => {
                        self.dirty = true;
                        self.bump_generation(worktree);
                        let said = format!(
                            "switched from {} to {}: {switch_reason}",
                            current.program(),
                            to.program()
                        );
                        self.say_noted(worktree, &said, noted_switch.detail(&said));
                        self.bump_for_cross_worktree_effects(Some(worktree), &switched.effects);
                        self.dispatch(switched.effects, worker_tx);
                        self.settle_ended(worktree);
                        self.flush_dirty();
                    }
                    Err(why) => {
                        self.say(
                            worktree,
                            &format!(
                                "could not switch from {} to {} after quota wait: {why}",
                                current.program(),
                                to.program()
                            ),
                        );
                    }
                }
            }
            QuotaWakeDecision::ResumeCurrent { harness_reason } => {
                if self
                    .registry
                    .change()
                    .set_flow_harness_reason(worktree, harness_reason)
                {
                    self.dirty = true;
                }
                self.resume_after_limit(
                    worktree,
                    "the wait for agent quota ended, so the flow resumes itself",
                    worker_tx,
                );
            }
            QuotaWakeDecision::KeepWaiting { resets_at_secs } => {
                self.limit_resumes_tried.insert(worktree, Instant::now());
                assert!(self.limit_resumes_tried.len() <= FLOWS_MAX);
                self.registry
                    .change()
                    .update_agent_quota_wait(worktree, resets_at_secs);
                self.dirty = true;
                self.say(
                    worktree,
                    &format!(
                        "all harnesses still out of quota; waits until {} UTC",
                        utc_day_clock(resets_at_secs)
                    ),
                );
                self.flush_dirty();
            }
        }
    }

    fn resume_after_limit(
        &mut self,
        worktree: WorktreeId,
        said: &str,
        worker_tx: &SyncSender<WorkerDone>,
    ) {
        let tried_lately = self
            .limit_resumes_tried
            .get(&worktree)
            .is_some_and(|at| at.elapsed() < GITHUB_WATCH_INTERVAL);
        if tried_lately {
            return;
        }
        self.limit_resumes_tried.insert(worktree, Instant::now());
        assert!(self.limit_resumes_tried.len() <= FLOWS_MAX);
        self.say(worktree, said);
        let outcome = self.control_request(worktree, ControlRequest::Resume, worker_tx);
        assert!(
            !matches!(outcome, ControlOutcome::NeedsAgyAuth),
            "Resume never asks for Antigravity auth"
        );
    }

    fn short_worktree_name(&self, worktree: WorktreeId) -> String {
        match self.worktrees.folder(worktree) {
            Some(dir) => Path::new(dir.as_str())
                .file_name()
                .and_then(|name| name.to_str())
                .filter(|name| !name.is_empty())
                .unwrap_or(dir.as_str())
                .to_owned(),
            None => format!("worktree {worktree}"),
        }
    }

    fn begin_restart_recovery(
        &mut self,
        to_resume: Vec<WorktreeId>,
        limit_reached: Vec<WorktreeId>,
    ) {
        if to_resume.is_empty() && limit_reached.is_empty() {
            return;
        }
        if let Some(recovery) = &mut self.restart_recovery {
            recovery.merge(to_resume, limit_reached);
        } else {
            if self.core.send(core::Command::RestartFlowsPending).is_err() {
                log::say("flows could not tell core that restart recovery started");
            }
            self.restart_recovery = Some(RestartRecovery::new(to_resume, limit_reached));
        }
    }

    fn handle_mux_replaced(&mut self, lost_views: &BTreeSet<ViewId>) {
        if let Some(recovery) = &mut self.restart_recovery {
            recovery.mux = MuxProbe::waiting();
        }
        let outcome = self.registry.change().on_mux_replaced(lost_views);
        if !outcome.effects.is_empty() {
            if self.worktrees.is_known() {
                self.log_alerts(outcome.effects);
            } else {
                self.held_alerts.extend(alerts_said(outcome.effects));
            }
        }
        if outcome.changed {
            self.dirty = true;
            for &worktree in &outcome.interrupted {
                self.bump_generation(worktree);
                self.step_openings.change().remove(&worktree);
                self.cleanup_step_files(worktree);
            }
        }
        for &view in lost_views {
            self.ship_log_exited(view, TerminalExit::Unknown);
        }
        self.begin_restart_recovery(outcome.to_resume, outcome.limit_reached);
    }

    fn restart_recovery_wait(&self, now: Instant) -> Option<Duration> {
        let recovery = self.restart_recovery.as_ref()?;
        if !self.worktrees.is_known() {
            return None;
        }
        if !recovery.mux.is_ready() || !recovery.closing_orphans.is_empty() {
            return Some(RESTART_RECOVERY_POLL);
        }
        if recovery.queue.is_empty() {
            return Some(Duration::ZERO);
        }
        if self.step_openings.len() >= RESTART_RESUME_BATCH_MAX {
            return Some(RESTART_RECOVERY_POLL);
        }
        match recovery.last_batch_at {
            Some(at) => Some(
                self.restart_resume_pace
                    .saturating_sub(now.saturating_duration_since(at))
                    .max(RESTART_RECOVERY_POLL),
            ),
            None => Some(Duration::ZERO),
        }
    }

    fn mux_looked(&self) -> bool {
        #[cfg(test)]
        if self.mux_probe_override.is_some() {
            return true;
        }
        layouts::ask(&self.layouts, |answer| layouts::Command::MuxLooked {
            answer,
        })
        .unwrap_or(false)
    }

    fn poll_mux_probe(&mut self, now: Instant) -> bool {
        let (already_ready, no_work, has_limit_orphans) = match &self.restart_recovery {
            None => return false,
            Some(recovery) => (
                recovery.mux.is_ready(),
                recovery.queue.is_empty() && recovery.closing_orphans.is_empty(),
                !recovery.limit_orphans.is_empty(),
            ),
        };
        if already_ready {
            return true;
        }
        if no_work {
            if !has_limit_orphans {
                self.restart_recovery.as_mut().expect("checked above").mux = MuxProbe::Ready;
                return true;
            }
            if !self.mux_looked() {
                return self
                    .restart_recovery
                    .as_mut()
                    .expect("checked above")
                    .fail_mux_looked();
            }
            self.restart_recovery.as_mut().expect("checked above").mux = MuxProbe::Ready;
            return true;
        }
        #[cfg(test)]
        if let Some(result) = self.mux_probe_override.clone() {
            let recovery = self.restart_recovery.as_mut().expect("checked above");
            return match result {
                Ok(()) => {
                    recovery.mux = MuxProbe::Ready;
                    true
                }
                Err(why) => recovery.fail_mux_probe(now, &why),
            };
        }
        let poll_outcome = match &mut self.restart_recovery.as_mut().expect("checked above").mux {
            MuxProbe::Ready => return true,
            MuxProbe::Waiting {
                in_flight: Some(rx),
                ..
            } => Some(rx.try_recv()),
            MuxProbe::Waiting {
                in_flight: None,
                next_at,
                ..
            } => {
                if next_at.is_some_and(|at| now < at) {
                    return false;
                }
                None
            }
        };
        if let Some(outcome) = poll_outcome {
            let recovery = self.restart_recovery.as_mut().expect("checked above");
            return match outcome {
                Ok(Ok(())) => {
                    recovery.mux = MuxProbe::Ready;
                    true
                }
                Ok(Err(why)) => recovery.fail_mux_probe(now, &why),
                Err(oneshot::error::TryRecvError::Empty) => false,
                Err(oneshot::error::TryRecvError::Closed) => {
                    recovery.fail_mux_probe(now, "mux probe ended unexpectedly")
                }
            };
        }
        if !self.mux_looked() {
            return self
                .restart_recovery
                .as_mut()
                .expect("checked above")
                .fail_mux_looked();
        }
        let (tx, rx) = oneshot::channel();
        let spawned = thread::Builder::new()
            .name("flow-mux-probe".to_owned())
            .spawn(move || {
                let result = crate::mux::own::server::Terminals
                    .ensure_answering()
                    .map_err(|failure| failure.to_string());
                let _ = tx.send(result);
            });
        let recovery = self.restart_recovery.as_mut().expect("checked above");
        match spawned {
            Ok(_) => {
                if let MuxProbe::Waiting { in_flight, .. } = &mut recovery.mux {
                    *in_flight = Some(rx);
                }
                false
            }
            Err(error) => {
                recovery.fail_mux_probe(now, &format!("could not spawn flow mux probe: {error}"))
            }
        }
    }

    fn close_restart_orphan(&mut self, worktree: WorktreeId, view: ViewId, now: Instant) {
        let leaves_itself = self
            .registry
            .get(worktree)
            .is_some_and(|run| run.log_view().is_some());
        if !leaves_itself {
            close_flow_view(&self.layouts, view);
        }
        let orphan = Orphan {
            view,
            since: now,
            closed: !leaves_itself,
        };
        let already_closing = self
            .restart_recovery
            .as_mut()
            .expect("only a restart recovery closes the steps left from before it")
            .closing_orphans
            .insert(worktree, orphan);
        assert!(
            already_closing.is_none(),
            "a flow leaves the queue before its old view closes"
        );
    }

    fn advance_restart_recovery(&mut self, now: Instant, worker_tx: &SyncSender<WorkerDone>) {
        if self.restart_recovery.is_none() || !self.worktrees.is_known() {
            return;
        }
        if !self.poll_mux_probe(now) {
            return;
        }
        let limit_orphans = self
            .restart_recovery
            .as_mut()
            .map(|r| std::mem::take(&mut r.limit_orphans))
            .unwrap_or_default();
        for worktree in limit_orphans {
            if let Some(view) = self.registry.get(worktree).and_then(FlowRun::active_view)
                && self.step_running(view)
            {
                close_flow_view(&self.layouts, view);
            }
        }
        let closing_snapshot: Vec<(WorktreeId, Orphan)> = self
            .restart_recovery
            .as_ref()
            .expect("checked above")
            .closing_orphans
            .iter()
            .map(|(&worktree, &orphan)| (worktree, orphan))
            .collect();
        for (worktree, orphan) in closing_snapshot {
            let Orphan {
                view,
                since,
                closed,
            } = orphan;
            let still_waiting = self
                .registry
                .get(worktree)
                .is_some_and(FlowRun::paused_for_daemon_restart);
            if !still_waiting {
                self.restart_recovery
                    .as_mut()
                    .expect("checked above")
                    .closing_orphans
                    .remove(&worktree);
            } else if !self.step_running(view) {
                let recovery = self.restart_recovery.as_mut().expect("checked above");
                recovery.closing_orphans.remove(&worktree);
                if !recovery.queue.contains(&worktree) {
                    recovery.queue.push_front(worktree);
                }
            } else if now.saturating_duration_since(since) >= RESTART_ORPHAN_CLOSE_TIMEOUT {
                let recovery = self.restart_recovery.as_mut().expect("checked above");
                recovery.closing_orphans.remove(&worktree);
                recovery.record_failure(
                    worktree,
                    format!("previous step in view {view} did not stop in time"),
                );
            } else if !closed && now.saturating_duration_since(since) >= ORPHAN_LEAVES_ITSELF {
                close_flow_view(&self.layouts, view);
                let recovery = self.restart_recovery.as_mut().expect("checked above");
                let closing = Orphan {
                    closed: true,
                    ..orphan
                };
                recovery.closing_orphans.insert(worktree, closing);
            }
        }
        let paced = self
            .restart_recovery
            .as_ref()
            .expect("checked above")
            .last_batch_at
            .is_some_and(|at| now.saturating_duration_since(at) < self.restart_resume_pace);
        if !paced {
            let mut started_in_batch = 0usize;
            while started_in_batch < RESTART_RESUME_BATCH_MAX
                && self.step_openings.len() < RESTART_RESUME_BATCH_MAX
            {
                let next = self
                    .restart_recovery
                    .as_mut()
                    .expect("checked above")
                    .queue
                    .pop_front();
                let Some(worktree) = next else {
                    break;
                };
                let Some(run) = self.registry.get(worktree) else {
                    continue;
                };
                if !run.paused_for_daemon_restart() {
                    continue;
                }
                if let Some(view) = run.active_view()
                    && self.step_running(view)
                {
                    self.close_restart_orphan(worktree, view, now);
                    continue;
                }
                self.say(worktree, "luned restarted, so the flow resumes itself");
                let outcome = self.control_request(worktree, ControlRequest::Resume, worker_tx);
                let result = match outcome {
                    ControlOutcome::Done(result) => *result,
                    ControlOutcome::NeedsAgyAuth => {
                        unreachable!("Resume never asks for Antigravity auth")
                    }
                };
                let recovery = self.restart_recovery.as_mut().expect("checked above");
                match result {
                    Ok(_) => recovery.resumed += 1,
                    Err(ControlRefused::StepRunning(view)) => {
                        self.close_restart_orphan(worktree, view, now);
                        continue;
                    }
                    Err(ControlRefused::Said(why)) => recovery.record_failure(worktree, why),
                }
                started_in_batch += 1;
            }
            if started_in_batch > 0
                && let Some(recovery) = &mut self.restart_recovery
            {
                recovery.last_batch_at = Some(now);
            }
        }
        let finished = self
            .restart_recovery
            .as_ref()
            .is_some_and(|r| r.queue.is_empty() && r.closing_orphans.is_empty());
        if finished {
            let recovery = self.restart_recovery.take().expect("checked above");
            let failed = recovery
                .failed
                .into_iter()
                .map(|(worktree, reason)| {
                    RestartFailure::new(self.short_worktree_name(worktree), reason)
                })
                .collect();
            if self
                .core
                .send(core::Command::RestartFlowsDone(SideOutcome {
                    resumed: recovery.resumed,
                    failed,
                }))
                .is_err()
            {
                log::say("flows could not tell core that restart recovery finished");
            }
        }
    }

    fn dispatch_poll_worker<F, G>(
        &mut self,
        worktree: WorktreeId,
        worker_tx: &SyncSender<WorkerDone>,
        thread_name: &str,
        worker_label: &str,
        work: F,
        on_stopped: G,
    ) -> bool
    where
        F: FnOnce() -> WorkerReport + Send + 'static,
        G: FnOnce() + Send + 'static,
    {
        if self.pr_poll_in_flight.contains_key(&worktree) {
            return false;
        }
        let Some(slot) = try_acquire_worker(&self.workers_active) else {
            return false;
        };
        let generation = self.current_generation(worktree);
        self.pr_poll_in_flight.insert(worktree, generation);
        let tx = worker_tx.clone();
        let spawned = thread::Builder::new()
            .name(thread_name.to_owned())
            .spawn(move || {
                let report = work();
                if tx
                    .send(WorkerDone {
                        worktree,
                        generation,
                        report,
                        slot: Some(slot),
                    })
                    .is_err()
                {
                    on_stopped();
                }
            });
        if let Err(error) = spawned {
            self.pr_poll_in_flight.remove(&worktree);
            self.say(
                worktree,
                &format!("could not spawn {worker_label} worker: {error}"),
            );
            false
        } else {
            true
        }
    }

    fn dispatch_limit_read(&mut self, worktree: WorktreeId, worker_tx: &SyncSender<WorkerDone>) {
        if self.pr_poll_in_flight.contains_key(&worktree) {
            return;
        }
        let Some(FlowPhase::Paused(paused)) = self.registry.get(worktree).map(FlowRun::phase)
        else {
            return;
        };
        let refused = paused.detail().unwrap_or_default().to_owned();
        let Ok(dir) = self.worktree_dir(worktree) else {
            return;
        };
        let stopped_dir = dir.clone();
        self.dispatch_poll_worker(
            worktree,
            worker_tx,
            "flow-limit",
            "rate limit",
            move || {
                let quotas = panics::contained(quota::read)
                    .unwrap_or(Err("gh api rate_limit panicked".to_owned()));
                match &quotas {
                    Ok(quotas) => github::client().observe_quotas(*quotas),
                    Err(why) => {
                        flow_said(dir.as_str(), &format!("GitHub's rate limit unread: {why}"));
                    }
                }
                let resets_at_secs = quota::resets_at(&refused, quotas.ok(), unix_now_secs());
                flow_said(
                    dir.as_str(),
                    &format!(
                        "waits for GitHub's rate limit until {} UTC",
                        lune_domain::flows::utc_clock(resets_at_secs)
                    ),
                );
                let event = FlowEvent::GitHubLimitRead { resets_at_secs };
                WorkerReport::PrPoll(Some(event))
            },
            move || {
                flow_said(
                    stopped_dir.as_str(),
                    "flows actor stopped before the rate limit was read",
                );
            },
        );
    }

    fn dispatch_agent_quota_read(
        &mut self,
        worktree: WorktreeId,
        worker_tx: &SyncSender<WorkerDone>,
    ) {
        if self.pr_poll_in_flight.contains_key(&worktree) {
            return;
        }
        let Some(run) = self.registry.get(worktree) else {
            return;
        };
        if run.agent_quota_limit() != Some(AgentQuotaLimit::Unread) {
            return;
        }
        let harness = run.harness();
        let Ok(dir) = self.worktree_dir(worktree) else {
            return;
        };
        let core = self.core.clone();
        let harnesses_config = self.harnesses_config.clone();
        let mut refusals = self.harness_refusals.detached();
        let folders = self.folders.clone();
        let stopped_dir = dir.clone();
        self.dispatch_poll_worker(
            worktree,
            worker_tx,
            "flow-quota",
            "agent quota",
            move || {
                let now_secs = unix_now_secs();
                let agents = core::ask(&core, core::Command::List)
                    .map(|listed| listed.agents)
                    .unwrap_or_default();
                let cached_claude = crate::talk::queue::ClaudeUsageCache::read();
                let ship_models = harnesses::ShipModels::read(&folders);
                let resets_at_secs = harnesses::agent_quota_resets_at_for_model(
                    harness,
                    ship_models.get(harness),
                    &agents,
                    cached_claude.as_ref(),
                    now_secs,
                );
                refusals.record(harness, resets_at_secs, now_secs);
                let snapshot = harnesses::build_snapshot(
                    &harnesses_config,
                    &agents,
                    cached_claude.as_ref(),
                    &refusals,
                    &ship_models,
                    harnesses::is_installed,
                    now_secs,
                );
                WorkerReport::AgentQuotaRead {
                    harness,
                    resets_at_secs,
                    snapshot,
                }
            },
            move || {
                flow_said(
                    stopped_dir.as_str(),
                    "flows actor stopped before the agent quota reset was read",
                );
            },
        );
    }

    fn dispatch_pr_poll(
        &mut self,
        worktree: WorktreeId,
        worker_tx: &SyncSender<WorkerDone>,
        cache_max_age: Option<Duration>,
    ) {
        if self.pr_poll_in_flight.contains_key(&worktree) {
            return;
        }
        let Ok(dir) = self.worktree_dir(worktree) else {
            return;
        };
        let stopped_dir = dir.clone();
        if self.dispatch_poll_worker(
            worktree,
            worker_tx,
            "flow-pr",
            "PR poll",
            move || {
                let polled = panics::contained(|| {
                    ops::poll_pr_checked(&dir, "flows::poll_pr", cache_max_age)
                })
                .unwrap_or_else(|Panicked| {
                    Err(github::GitHubError::Failed("PR poll panicked".to_owned()))
                });
                pr_poll_report(&dir, polled)
            },
            move || {
                flow_said(
                    stopped_dir.as_str(),
                    "flows actor stopped before PR poll finished",
                );
            },
        ) {
            self.last_pr_poll.insert(worktree, Instant::now());
        }
    }

    fn dispatch_dependency_check(
        &mut self,
        worktree: WorktreeId,
        pr: PullPage,
        worker_tx: &SyncSender<WorkerDone>,
        cache_max_age: Option<Duration>,
    ) {
        if self.dispatch_poll_worker(
            worktree,
            worker_tx,
            "flow-dependency",
            "dependency check",
            move || {
                let checked = panics::contained(|| {
                    github::pull_state_checked(&pr, "flows::dependency", cache_max_age)
                })
                .unwrap_or_else(|Panicked| {
                    Err(github::GitHubError::Failed(
                        "dependency check panicked".to_owned(),
                    ))
                });
                match checked {
                    Ok(Some(state)) => {
                        WorkerReport::PrPoll(Some(FlowEvent::DependencyChecked { pr, state }))
                    }
                    Ok(None) => WorkerReport::PrPoll(Some(FlowEvent::DependencyMissing { pr })),
                    Err(github::GitHubError::RateLimited(hit)) => WorkerReport::GitHubRateLimited {
                        effect: RetryableGitHub::CheckDependency { pr },
                        hit,
                    },
                    Err(github::GitHubError::Failed(why)) => {
                        log::say(&format!("dependency check for {} failed: {why}", pr.url()));
                        WorkerReport::PrPoll(None)
                    }
                }
            },
            || {
                log::say("flows actor stopped before dependency check finished");
            },
        ) {
            self.last_pr_poll.insert(worktree, Instant::now());
        }
    }

    fn dispatch_trust_check(
        &mut self,
        worktree: WorktreeId,
        view: ViewId,
        harness: FlowHarness,
        worker_tx: &SyncSender<WorkerDone>,
    ) {
        if self.trust_check_in_flight.contains_key(&worktree) {
            return;
        }
        let Some(slot) = try_acquire_worker(&self.workers_active) else {
            return;
        };
        let generation = self.current_generation(worktree);
        self.trust_check_in_flight.insert(worktree, generation);
        let core = self.core.clone();
        let tx = worker_tx.clone();
        let spawned = thread::Builder::new()
            .name("flow-trust".to_owned())
            .spawn(move || {
                let detected = panics::contained(|| {
                    let key =
                        core::ask(&core, |answer| core::Command::TerminalKey { view, answer })??;
                    let looked = crate::mux::own::server::Terminals.looked(key).ok()?;
                    let prompt = crate::choices::detect_trust_prompt(&looked.text)?;
                    let why = StepSaid::folded(&prompt.describe(harness.program()));
                    Some(FlowEvent::TrustPromptDetected { view, why })
                })
                .ok()
                .flatten();
                if tx
                    .send(WorkerDone {
                        worktree,
                        generation,
                        report: WorkerReport::TrustCheck(detected),
                        slot: Some(slot),
                    })
                    .is_err()
                {
                    log::say("flows actor stopped before trust check finished");
                }
            });
        if let Err(error) = spawned {
            self.trust_check_in_flight.remove(&worktree);
            self.say(
                worktree,
                &format!("could not spawn trust-prompt check worker: {error}"),
            );
        }
    }

    fn current_effort(&self, worktree: WorktreeId) -> Option<Effort> {
        self.registry
            .get(worktree)
            .and_then(|run| run.current_stage().effort)
    }

    fn open_unattended_step(
        &mut self,
        worktree: WorktreeId,
        plan: UnattendedStep,
        worker_tx: &SyncSender<WorkerDone>,
    ) -> Vec<FlowEffect> {
        let UnattendedStep {
            opening,
            work,
            limits,
            handoff,
        } = plan;
        let harness = opening.harness;
        let access = match &work {
            StepWork::FreshReviewStage { .. } => ops::StepAccess::ReviewOnly,
            StepWork::Continue { access, .. } => *access,
            StepWork::FreshShipStage { .. }
            | StepWork::FreshReviewFixStage { .. }
            | StepWork::FreshHelper(_) => ops::StepAccess::Standard,
        };
        let wants_text_out = matches!(
            &work,
            StepWork::FreshReviewStage {
                stage: ReviewStage::Audit(_),
                ..
            } | StepWork::Continue {
                wants_text_out: true,
                ..
            }
        );
        let prior_text_outs = if matches!(
            &work,
            StepWork::Continue {
                wants_text_out: true,
                ..
            }
        ) {
            self.cleanup_step_files_keeping_text(worktree)
        } else {
            self.cleanup_step_files(worktree);
            Vec::new()
        };
        self.steps_opened_count = self.steps_opened_count.wrapping_add(1);
        let stamp = store::step_stamp(std::process::id(), worktree, self.steps_opened_count);
        let (prompt, runner) = match work {
            StepWork::FreshShipStage { dir, stage, pr_url } => (
                StepPrompt::ShipStage { dir, stage, pr_url },
                OwnedStepRunner::fresh(harness, &self.store, &stamp),
            ),
            StepWork::FreshReviewStage {
                dir,
                review,
                stage,
                audits,
            } => (
                StepPrompt::ReviewStage {
                    dir,
                    review,
                    stage,
                    audits,
                },
                OwnedStepRunner::fresh(harness, &self.store, &stamp),
            ),
            StepWork::FreshReviewFixStage { dir, fix } => (
                StepPrompt::ReviewFixStage { dir, fix },
                OwnedStepRunner::fresh(harness, &self.store, &stamp),
            ),
            StepWork::FreshHelper(prompt) => (
                StepPrompt::Helper(prompt),
                OwnedStepRunner::fresh(harness, &self.store, &stamp),
            ),
            StepWork::Continue {
                prompt, session, ..
            } => (
                StepPrompt::Continue(prompt),
                Ok(OwnedStepRunner::resume(harness, session)),
            ),
        };
        let (run_dir, runner) = match self.store.run_dir().and_then(|dir| Ok((dir, runner?))) {
            Ok(found) => found,
            Err(why) => {
                self.close_step_view(opening.replaces);
                self.dirty = true;
                return self.registry.change().handle(
                    worktree,
                    FlowEvent::ViewOpenFailed { why },
                    unix_now_secs(),
                );
            }
        };
        let files = ops::StepFiles::in_run_dir(&run_dir, &stamp, wants_text_out);
        let opening_line = match runner.resumed_session() {
            Some(session_id) => format!(
                "step {} resumes session {}: lune _step runs {} until it prints nothing for {}s, \
                 for at most {}s; {} keeps what it prints",
                opening.view_name,
                session_id.as_str(),
                harness.program(),
                limits.idle.secs(),
                limits.timeout.secs(),
                files.output.display()
            ),
            None => format!(
                "step {} opens: lune _step runs {} until it prints nothing for {}s, for at \
                 most {}s; {} keeps what it prints{}",
                opening.view_name,
                harness.program(),
                limits.idle.secs(),
                limits.timeout.secs(),
                files.output.display(),
                handoff.as_ref().map_or_else(String::new, |handoff| format!(
                    "; it picks up where a step on {} stopped",
                    handoff.from().program()
                ))
            ),
        };
        let noted = self
            .noted(worktree, Kind::StepStarted)
            .step(&opening.view_name)
            .detail(&format!("{} unattended", harness.program()));
        self.say_noted(worktree, &opening_line, noted);
        let run_files = StepRunFiles {
            stamp: stamp.clone(),
            files: files.clone(),
            session: SessionOut::Awaited {
                resumed: runner.resumed_session().cloned(),
            },
            prior_text_outs,
            output_view: None,
        };
        let ships = self.registry.get(worktree).is_some_and(FlowRun::is_ship);
        let order = ships.then(ship_steps::Order::default);
        let opening = Opening {
            step_stamp: Some(stamp.clone()),
            order: order.clone().map(|order| (order, run_dir.clone())),
            ..opening
        };
        assert!(
            files.transient().contains(&files.failure_out),
            "the step's failure file goes when its step files go"
        );
        assert!(
            files.transient().contains(&files.report_file),
            "the step's report file goes when its step files go"
        );
        assert!(self.step_files.insert(worktree, run_files).is_none());
        self.failure_files
            .insert(worktree, files.failure_out.clone());
        self.stop_files.insert(worktree, files.stop.clone());
        let lune_bin = ops::lune_binary();
        let generation = self.current_generation(worktree);
        let stage_label = opening.view_name.clone();
        let effort = self.current_effort(worktree);
        let stop = files.stop.clone();
        let folders = self.folders.clone();
        let state_dir = self.store.state_dir();
        let handoff_cwd = self.worktrees.folder(worktree).cloned();
        let handoff_pr = match &prompt {
            StepPrompt::ShipStage { pr_url, .. } => pr_url
                .as_ref()
                .and_then(|page| GitHubPullPage::parse(page.url()).ok()),
            StepPrompt::ReviewStage { review, .. } => Some(review.0.pr().clone()),
            StepPrompt::ReviewFixStage { fix, .. } => Some(fix.0.pr().clone()),
            StepPrompt::Helper(_) | StepPrompt::Continue(_) => None,
        };
        let argv = move || -> Result<Argv, String> {
            let handoff_markdown = handoff.as_ref().and_then(|handoff| {
                let cwd = handoff_cwd.as_ref()?;
                let findings = handoff_pr
                    .as_ref()
                    .and_then(|pr| {
                        state_dir
                            .as_deref()
                            .map(|dir| crate::review_findings::open_handoff_findings(dir, pr))
                    })
                    .unwrap_or_default();
                let runs_in = crate::transcripts::RunsIn::default();
                let session_id = handoff
                    .session_id()
                    .and_then(|id| crate::transcripts::SessionId::parse(id.as_str()));
                let bundle = crate::transcripts::build_session_handoff(
                    &folders,
                    &runs_in,
                    Some(handoff.from().harness()),
                    session_id.as_ref(),
                    cwd,
                    &findings,
                    crate::transcripts::HandoffBudget::DEFAULT,
                );
                Some(bundle.markdown)
            });
            let prompt = prompt.text_with_handoff(
                harness,
                limits,
                handoff.as_ref(),
                handoff_markdown.as_deref(),
                SystemTime::now,
            )?;
            ops::write_step_prompt(&files.prompt, &prompt)?;
            ops::unattended_step_argv(
                &lune_bin,
                runner.as_runner(),
                &stage_label,
                &run_dir,
                &stamp,
                wants_text_out,
                limits,
                access,
                effort,
            )
        };
        let view_name = opening.view_name.clone();
        let opens_step = Some(stop.clone());
        let report = move |event| WorkerReport::OpenStep {
            view_name,
            agent: StepAgent::Unattended { stop, order },
            event,
        };
        self.spawn_open_terminal(
            worktree, generation, report, opens_step, opening, argv, worker_tx,
        )
    }

    fn close_step_view(&mut self, view: Option<ViewId>) {
        let Some(view) = view else {
            return;
        };
        if self.closes_ship_log(view) {
            return;
        }
        let held = self
            .registry
            .iter()
            .any(|(_, run)| run.active_view() == Some(view));
        assert!(!held, "a flow never closes the view it shows: {view}");
        close_flow_view(&self.layouts, view);
    }

    fn stop_step(&mut self, worktree: WorktreeId, view: ViewId) {
        self.stopping_ship_step(worktree);
        let Some(stop) = self.stop_files.get(&worktree) else {
            let why = format!(
                "the step in view {view} has no stop file luned knows; it runs until it ends"
            );
            self.say(worktree, &why);
            self.control_failure = Some(why);
            return;
        };
        if let Err(error) = write_stop(stop) {
            let why = format!("the step in view {view} could not be told to stop ({error})");
            self.say(worktree, &why);
            self.control_failure = Some(why);
        }
    }

    fn open_take_over(
        &mut self,
        worktree: WorktreeId,
        terminal: TakeOverTerminal,
        after_stopping: Option<ViewId>,
        agy_auth: Option<AuthResolution>,
        worker_tx: &SyncSender<WorkerDone>,
    ) -> Vec<FlowEffect> {
        let Some(view) = after_stopping else {
            let auth = match terminal.harness {
                FlowHarness::Antigravity => {
                    agy_auth.expect("paused Antigravity takeover pre-resolved auth")
                }
                FlowHarness::ClaudeCode | FlowHarness::Pi | FlowHarness::Codex => {
                    AuthResolution::Ready(AuthEnv::default())
                }
            };
            let prepared = PreparedTakeOver {
                view_name: terminal.view_name,
                argv: terminal.argv,
                auth,
            };
            return match self.take_over_terminal(worktree, prepared) {
                Ok(()) => self.registry.change().handle(
                    worktree,
                    FlowEvent::TakeOverOpened(TakeOverConfirmed::Agent),
                    unix_now_secs(),
                ),
                Err(why) => {
                    self.control_failure = Some(format!(
                        "the flow paused, but the takeover did not open: {why}"
                    ));
                    self.registry.change().handle(
                        worktree,
                        FlowEvent::TakeOverFailed { why: None },
                        unix_now_secs(),
                    )
                }
            };
        };
        let Some(slot) = try_acquire_worker(&self.workers_active) else {
            self.control_failure = Some(format!(
                "the flow paused, but the takeover did not open: worker limit {WORKERS_MAX} reached"
            ));
            return self.registry.change().handle(
                worktree,
                FlowEvent::TakeOverFailed { why: None },
                unix_now_secs(),
            );
        };
        let layouts = self.layouts.clone();
        let generation = self.current_generation(worktree);
        let tx = worker_tx.clone();
        let named = self.named(worktree);
        let exit = self.ship_exit_file(worktree, view);
        let spawned = thread::Builder::new()
            .name("flow-takeover".to_owned())
            .spawn(move || {
                let waited =
                    panics::contained(|| wait_for_step_end(&layouts, view, exit.as_deref()))
                        .unwrap_or(Err("the wait for the step to end panicked".to_owned()));
                let report = match waited {
                    Ok(()) => {
                        let auth = match terminal.harness {
                            FlowHarness::Antigravity => crate::agy_auth::resolve_for_take_over(),
                            FlowHarness::ClaudeCode | FlowHarness::Pi | FlowHarness::Codex => {
                                AuthResolution::Ready(AuthEnv::default())
                            }
                        };
                        WorkerReport::StepEnded(PreparedTakeOver {
                            view_name: terminal.view_name,
                            argv: terminal.argv,
                            auth,
                        })
                    }
                    Err(why) => WorkerReport::TakeOverFailed { why },
                };
                let done = WorkerDone {
                    worktree,
                    generation,
                    report,
                    slot: Some(slot),
                };
                if tx.send(done).is_err() {
                    flow_said(&named, "flows actor stopped before the takeover opened");
                }
            });
        if let Err(error) = spawned {
            self.control_failure = Some(format!(
                "the flow paused, but the takeover did not open: {error}"
            ));
            return self.registry.change().handle(
                worktree,
                FlowEvent::TakeOverFailed { why: None },
                unix_now_secs(),
            );
        }
        Vec::new()
    }

    fn still_accepts_take_over(&self, worktree: WorktreeId) -> Result<(), String> {
        let accepts = self.registry.get(worktree).is_some_and(|run| {
            matches!(
                run.phase(),
                FlowPhase::Paused(_) | FlowPhase::StoppingForTakeOver { .. }
            )
        });
        if accepts {
            Ok(())
        } else {
            Err("the flow is no longer paused".to_owned())
        }
    }

    fn take_over_paused_view(&self, worktree: WorktreeId, view: ViewId) -> Result<(), String> {
        let paused = self
            .registry
            .get(worktree)
            .is_some_and(|run| matches!(run.phase(), FlowPhase::Paused(_)));
        if !paused {
            return Err("the flow is no longer paused".to_owned());
        }
        layouts::ask(&self.layouts, |answer| layouts::Command::FocusView {
            view,
            answer,
        })
        .ok_or_else(|| "layouts stopped".to_owned())?
    }

    fn take_over_terminal(
        &self,
        worktree: WorktreeId,
        prepared: PreparedTakeOver,
    ) -> Result<(), String> {
        self.still_accepts_take_over(worktree)?;
        let PreparedTakeOver {
            view_name,
            argv,
            auth,
        } = prepared;
        let (env, warning) = auth.into_take_over();
        if let Some(why) = &warning {
            self.say(worktree, &format!("takeover auth: {why}"));
        }
        layouts::ask(&self.layouts, |answer| {
            layouts::Command::OpenNamedTerminal {
                worktree,
                name: view_name,
                argv,
                env,
                open: FlowOpen::TakeOver,
                answer,
            }
        })
        .ok_or_else(|| "layouts stopped".to_owned())?
        .map(|_| ())
    }

    fn spawn_open_terminal(
        &mut self,
        worktree: WorktreeId,
        generation: NonZeroU64,
        report: impl FnOnce(FlowEvent) -> WorkerReport + Send + 'static,
        opens_step: Option<PathBuf>,
        opening: Opening,
        argv: impl FnOnce() -> Result<Argv, String> + Send + 'static,
        worker_tx: &SyncSender<WorkerDone>,
    ) -> Vec<FlowEffect> {
        let Some(run) = self.registry.get(worktree) else {
            self.close_step_view(opening.replaces);
            return Vec::new();
        };
        let Opening {
            view_name,
            harness,
            replaces,
            step_stamp,
            order,
        } = opening;
        let pr = run
            .last_pr_url()
            .map(PullPage::number)
            .or_else(|| run.review().map(|r| r.pr().number()))
            .or_else(|| run.review_fix().map(|r| r.pr().number()));
        let dir = self.worktrees.folder(worktree).cloned();
        let layouts = self.layouts.clone();
        self.spawn_tracked_worker(
            worktree,
            generation,
            report,
            opens_step,
            worker_tx,
            move || {
                let mut env = match harness {
                    FlowHarness::Antigravity => match crate::agy_auth::resolve_for_step() {
                        Ok(env) => env,
                        Err(why) => {
                            if let Some(view) = replaces {
                                close_flow_view(&layouts, view);
                            }
                            return FlowEvent::StepAuthFailed {
                                why: StepSaid::folded(&why),
                            };
                        }
                    },
                    FlowHarness::ClaudeCode | FlowHarness::Pi | FlowHarness::Codex => MuxEnv::new(),
                };
                let mut told = Vec::new();
                if let Some(step_stamp) = &step_stamp {
                    let subject = pr.map(|p| format!("PR #{}", p.get())).or_else(|| {
                        let dir = dir.as_ref()?;
                        let branch = crate::git::branch(dir).ok()??;
                        Some(github::stored_issue(dir, &branch).ok()??.label())
                    });
                    if let Some(subject) = subject {
                        told.push((STEP_SUBJECT_ENV.to_owned(), subject.clone()));
                        let var = MuxEnvVar::parse(STEP_SUBJECT_ENV, subject)
                            .expect("a validated issue label or PR number fits in an env var");
                        env.try_push(var)
                            .expect("a step subject fits beside the harness auth");
                    }
                    let var = MuxEnvVar::parse(STEP_STAMP_ENV, step_stamp.as_str())
                        .expect("step stamp env var is valid");
                    if let Err(error) = env.try_push(var) {
                        if let Some(view) = replaces {
                            close_flow_view(&layouts, view);
                        }
                        return FlowEvent::ViewOpenFailed {
                            why: format!("could not pass {STEP_STAMP_ENV}: {error}"),
                        };
                    }
                }
                let argv = match argv() {
                    Ok(argv) => argv,
                    Err(why) => {
                        if let Some(view) = replaces {
                            close_flow_view(&layouts, view);
                        }
                        return FlowEvent::ViewOpenFailed { why };
                    }
                };
                let opened = match (order, step_stamp) {
                    (Some((order, run_dir)), Some(step_stamp)) => {
                        let stamp = step_stamp.as_str().to_owned();
                        told.push((STEP_STAMP_ENV.to_owned(), stamp));
                        let words = std::iter::once(argv.program())
                            .chain(argv.args().iter().map(String::as_str));
                        let words = words.map(str::to_owned).collect();
                        let made = StepOrder::new(&step_stamp, run_dir, words, told);
                        match made {
                            Ok(step) => order.set(step).expect("a step is made out once"),
                            Err(why) => return FlowEvent::ViewOpenFailed { why },
                        }
                        layouts::ask(&layouts, |answer| layouts::Command::OpenShipStep {
                            worktree,
                            replaces,
                            argv,
                            answer,
                        })
                    }
                    (None, _) | (_, None) => {
                        layouts::ask(&layouts, |answer| layouts::Command::OpenNamedTerminal {
                            worktree,
                            name: view_name,
                            argv,
                            env,
                            open: FlowOpen::Step(replaces),
                            answer,
                        })
                    }
                };
                match opened {
                    Some(Ok(view)) => FlowEvent::ViewOpened { view },
                    Some(Err(why)) => FlowEvent::ViewOpenFailed { why },
                    None => FlowEvent::ViewOpenFailed {
                        why: "layouts actor stopped".to_owned(),
                    },
                }
            },
        )
    }

    fn spawn_worker(
        &mut self,
        worktree: WorktreeId,
        generation: NonZeroU64,
        report: impl FnOnce(FlowEvent) -> WorkerReport + Send + 'static,
        tx: &SyncSender<WorkerDone>,
        work: impl FnOnce() -> FlowEvent + Send + 'static,
    ) -> Vec<FlowEffect> {
        self.spawn_tracked_worker(worktree, generation, report, None, tx, work)
    }

    fn spawn_flow_worker<T>(
        &mut self,
        thread_name: &'static str,
        worktree: WorktreeId,
        generation: NonZeroU64,
        opens_step: Option<PathBuf>,
        tx: &SyncSender<WorkerDone>,
        work: impl FnOnce() -> T + Send + 'static,
        to_report: impl FnOnce(Result<T, FlowEvent>) -> WorkerReport + Send + 'static,
    ) -> Vec<FlowEffect> {
        let Some(slot) = try_acquire_worker(&self.workers_active) else {
            self.dirty = true;
            return self.registry.change().handle(
                worktree,
                FlowEvent::WorkerFailed {
                    why: format!("flow worker limit of {WORKERS_MAX} reached"),
                },
                unix_now_secs(),
            );
        };
        let worker_tx = tx.clone();
        let named = self.named(worktree);
        let spawned = thread::Builder::new()
            .name(thread_name.to_owned())
            .spawn(move || {
                let outcome = panics::contained(work).map_err(|Panicked| FlowEvent::WorkerFailed {
                    why: "flow worker panicked".to_owned(),
                });
                if worker_tx
                    .send(WorkerDone {
                        worktree,
                        generation,
                        report: to_report(outcome),
                        slot: Some(slot),
                    })
                    .is_err()
                {
                    flow_said(&named, "flows actor stopped before worker finished");
                }
            });
        if let Err(error) = spawned {
            self.dirty = true;
            return self.registry.change().handle(
                worktree,
                FlowEvent::WorkerFailed {
                    why: format!("could not spawn flow worker: {error}"),
                },
                unix_now_secs(),
            );
        }
        if let Some(stop) = opens_step {
            let opening = StepOpening {
                stop,
                told_to_stop: false,
            };
            let earlier = self.step_openings.change().insert(worktree, opening);
            assert!(earlier.is_none(), "a worktree opens one step at a time");
            assert!(self.step_openings.len() <= WORKERS_MAX);
        }
        Vec::new()
    }

    fn spawn_tracked_worker(
        &mut self,
        worktree: WorktreeId,
        generation: NonZeroU64,
        report: impl FnOnce(FlowEvent) -> WorkerReport + Send + 'static,
        opens_step: Option<PathBuf>,
        tx: &SyncSender<WorkerDone>,
        work: impl FnOnce() -> FlowEvent + Send + 'static,
    ) -> Vec<FlowEffect> {
        self.spawn_flow_worker(
            "flow-op",
            worktree,
            generation,
            opens_step,
            tx,
            work,
            move |outcome| report(outcome.unwrap_or_else(std::convert::identity)),
        )
    }

    fn spawn_github_worker(
        &mut self,
        worktree: WorktreeId,
        generation: NonZeroU64,
        effect: RetryableGitHub,
        tx: &SyncSender<WorkerDone>,
        work: impl FnOnce() -> Result<FlowEvent, github::RateLimitHit> + Send + 'static,
    ) -> Vec<FlowEffect> {
        self.spawn_flow_worker(
            "flow-gh",
            worktree,
            generation,
            None,
            tx,
            work,
            move |outcome| match outcome {
                Ok(Ok(event)) => WorkerReport::Operation(event),
                Ok(Err(hit)) => WorkerReport::GitHubRateLimited { effect, hit },
                Err(failed) => WorkerReport::Operation(failed),
            },
        )
    }
}

struct BatchPollTask {
    worktree: WorktreeId,
    generation: NonZeroU64,
    dir: Dir,
    max_age: Duration,
}

enum PollJob {
    Individual(BatchPollTask),
    Batch(github::RepositoryName, Vec<BatchPollTask>),
}

fn pr_poll_jobs(tasks: Vec<BatchPollTask>) -> Vec<PollJob> {
    let count = tasks.len();
    assert!((2..=FLOWS_MAX).contains(&count));
    let ttl = github::client().pr_cache_ttl();
    let mut by_repo = BTreeMap::new();
    let mut jobs = Vec::with_capacity(count);
    for task in tasks {
        match panics::contained(|| github::local_repository(&task.dir)) {
            Ok(Some(repo)) => {
                let key = github::client::repo_name_key(&repo);
                by_repo
                    .entry(key)
                    .or_insert_with(|| (repo, Vec::new()))
                    .1
                    .push(task);
            }
            Ok(None) | Err(Panicked) => jobs.push(PollJob::Individual(task)),
        }
    }
    for (repo, items) in by_repo.into_values() {
        if items.len() < 2 || github::client().batch_is_fresh(&repo, ttl) {
            jobs.extend(items.into_iter().map(PollJob::Individual));
        } else {
            jobs.push(PollJob::Batch(repo, items));
        }
    }
    assert!((1..=count).contains(&jobs.len()));
    jobs
}

fn run_poll_jobs(slot: &WorkerSlot, count: usize, run: impl Fn(usize) -> bool + Sync) {
    assert!((1..=FLOWS_MAX).contains(&count));
    let next = AtomicUsize::new(0);
    let drain = || {
        for _ in 0..count {
            let index = next.fetch_add(1, Ordering::Relaxed);
            if index >= count || !run(index) {
                break;
            }
        }
    };
    thread::scope(|scope| {
        for _ in 1..count.min(github::client::CONCURRENT_MAX) {
            let Some(extra) = try_acquire_worker(&slot.active) else {
                break;
            };
            let spawned = thread::Builder::new()
                .name("flow-pr".to_owned())
                .spawn_scoped(scope, move || {
                    let _slot = extra;
                    drain();
                });
            if let Err(error) = spawned {
                log::say(&format!("could not spawn parallel PR poll worker: {error}"));
                break;
            }
        }
        drain();
    });
}

impl PollJob {
    fn run(&self, tx: &SyncSender<WorkerDone>) -> bool {
        let (repo, tasks) = match self {
            Self::Individual(task) => {
                return task.send(tx, task.poll("flows::poll_pr", Some(task.max_age)));
            }
            Self::Batch(repo, tasks) => (repo, tasks),
        };
        assert!((2..=FLOWS_MAX).contains(&tasks.len()));
        let batch = panics::contained(|| {
            github::client().batch_open_pulls(repo, "flows::batch_poll", github::LIMIT)
        })
        .unwrap_or_else(|Panicked| {
            Err(github::GitHubError::Failed(
                "PR batch poll panicked".to_owned(),
            ))
        });
        for task in tasks {
            let report = match &batch {
                Ok(outcome) => {
                    let max_age = match outcome {
                        github::BatchOutcome::Fetched { .. } => {
                            Some(github::client().pr_cache_ttl())
                        }
                        github::BatchOutcome::Unsupported => None,
                    };
                    task.poll("flows::batch_poll", max_age)
                }
                Err(github::GitHubError::RateLimited(hit)) => WorkerReport::GitHubRateLimited {
                    effect: RetryableGitHub::PollPr,
                    hit: hit.clone(),
                },
                Err(github::GitHubError::Failed(why)) => {
                    flow_said(task.dir.as_str(), &format!("PR batch poll failed: {why}"));
                    WorkerReport::PrPoll(None)
                }
            };
            if !task.send(tx, report) {
                return false;
            }
        }
        true
    }
}

impl BatchPollTask {
    fn poll(&self, caller: &str, max_age: Option<Duration>) -> WorkerReport {
        let polled = panics::contained(|| ops::poll_pr_checked(&self.dir, caller, max_age))
            .unwrap_or_else(|Panicked| {
                Err(github::GitHubError::Failed("PR poll panicked".to_owned()))
            });
        pr_poll_report(&self.dir, polled)
    }

    fn send(&self, tx: &SyncSender<WorkerDone>, report: WorkerReport) -> bool {
        tx.send(WorkerDone {
            worktree: self.worktree,
            generation: self.generation,
            report,
            slot: None,
        })
        .is_ok()
    }
}

fn pr_poll_report(dir: &Dir, polled: Result<ops::PrPoll, github::GitHubError>) -> WorkerReport {
    match polled {
        Ok(ops::PrPoll::Found(snapshot)) => WorkerReport::PrPoll(Some(FlowEvent::PrSnapshot {
            snapshot: *snapshot,
            now_secs: unix_now_secs(),
        })),
        Ok(ops::PrPoll::NoPullRequest) => WorkerReport::PrPoll(Some(FlowEvent::PrMissing)),
        Ok(ops::PrPoll::Detached) => {
            let why = "the worktree is on no branch".to_owned();
            flow_said(dir.as_str(), &format!("PR poll stopped: {why}"));
            WorkerReport::PrPoll(Some(FlowEvent::WorkerFailed { why }))
        }
        Ok(ops::PrPoll::Moved) => {
            flow_said(
                dir.as_str(),
                "PR poll skipped: worktree moved branches during poll",
            );
            WorkerReport::PrPoll(None)
        }
        Ok(ops::PrPoll::UnreadableSelector { branch }) => {
            let why = format!(
                "gh pr view cannot read rebasing branch {:?} as a branch",
                branch.as_str()
            );
            flow_said(dir.as_str(), &format!("PR poll stopped: {why}"));
            WorkerReport::PrPoll(Some(FlowEvent::WorkerFailed { why }))
        }
        Err(github::GitHubError::RateLimited(hit)) => WorkerReport::GitHubRateLimited {
            effect: RetryableGitHub::PollPr,
            hit,
        },
        Err(github::GitHubError::Failed(why)) => {
            flow_said(dir.as_str(), &format!("PR poll failed: {why}"));
            WorkerReport::PrPoll(None)
        }
    }
}

fn wait_for_step_end(
    layouts: &SyncSender<layouts::Command>,
    view: ViewId,
    exit: Option<&Path>,
) -> Result<(), String> {
    for _ in 0..TAKEOVER_WAIT_POLLS_MAX {
        if let Some(exit) = exit {
            if exit.exists() {
                return Ok(());
            }
            thread::sleep(TAKEOVER_WAIT_POLL);
            continue;
        }
        let running = layouts::ask(layouts, |answer| layouts::Command::StepRunning {
            view,
            answer,
        })
        .ok_or_else(|| "layouts stopped".to_owned())?;
        if !running {
            return Ok(());
        }
        thread::sleep(TAKEOVER_WAIT_POLL);
    }
    Err(format!(
        "the step in view {view} did not stop; take over again once it ends"
    ))
}

#[cfg(test)]
fn agent_quota_resets_at(
    harness: FlowHarness,
    agents: &[api::Agent],
    cached_claude: Option<&AgentUsage>,
    now_secs: u64,
) -> u64 {
    harnesses::agent_quota_resets_at_for_model(harness, None, agents, cached_claude, now_secs)
}

fn unix_now_secs() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .expect("the clock reads after 1970")
        .as_secs()
}

#[must_use]
pub fn summary_to_api(summary: &FlowSummary) -> api::FlowSummary {
    api::FlowSummary {
        worktree: summary.worktree.get(),
        flow_name: summary.flow_name.as_str().to_owned(),
        mode: summary.mode.to_api().into(),
        harness: summary.harness.harness().to_api().into(),
        harness_next: summary
            .harness_next
            .map(|next| next.harness().to_api().into()),
        effort: summary.effort.map(|level| level.as_str().to_owned()),
        step_number: summary.step.number(),
        step_total: summary.step.total(),
        stage_label: summary.stage_label.as_str().to_owned(),
        badge: summary.badge.clone(),
        detail: summary.detail.clone(),
        active_view: summary.active_view.map(ViewId::get),
        resume_session: summary
            .resume_session
            .as_ref()
            .map(|id| id.as_str().to_owned()),
        controls: summary
            .controls
            .iter()
            .map(|&control| control.to_api().into())
            .collect(),
        past_steps: summary
            .past_steps
            .iter()
            .map(|step| api::FlowPastStep {
                name: step.name.as_str().to_owned(),
                session_id: step.session_id.as_str().to_owned(),
                harness: Some(step.ran_on(summary.harness).harness().to_api().into()),
            })
            .collect(),
        stage_skills: summary
            .stage_skills
            .as_ref()
            .map_or_else(Vec::new, lune_domain::flows::ReviewSkills::to_api),
        status: Some(summary.status.to_api_status_with_waits(
            summary.limit_resets_at_secs,
            summary.awaiting_idle.as_deref(),
        )),
        step_limits: Some(summary.step_limits.to_api()),
        landing: summary.landing,
        overnight: summary.overnight,
        pending_land_hold: summary.pending_land_hold.clone(),
        land_hold_editable: summary.land_hold_editable,
        since_secs: None,
        title: summary.title.as_ref().map(ToString::to_string),
        up_next: summary.up_next.map(NonZeroU32::get),
        start_after: summary.start_after.as_ref().map(DependencySummary::to_api),
        land_after: summary.land_after.as_ref().map(DependencySummary::to_api),
        stage_kind: Some(summary.stage_kind.to_api().into()),
        place: summary.place.as_ref().map(FlowPlace::to_api),
        label: summary.label.as_ref().map(ToString::to_string),
        harness_reason: summary.harness_reason.clone(),
    }
}

#[cfg(test)]
mod tests {
    use std::sync::atomic::AtomicBool;
    use std::sync::mpsc::Receiver;

    use lune_domain::flows::{
        Dependency, FlowSlots, FlowSpec, GitOid, LandState, PausedView, ReviewSkills, SkillName,
        StageGatePass, StageKind, StageSpec,
    };

    use super::*;

    fn wait_said(said: &api::FlowSummary) -> Option<&str> {
        let Some(api::flow_summary::Status::Paused(paused)) = &said.status else {
            panic!("the flow is paused: {said:?}");
        };
        paused.awaiting_idle.as_deref()
    }

    fn log_of(worktree: WorktreeId) -> ViewId {
        view(400 + worktree.get())
    }

    fn ship_log() -> ViewId {
        log_of(wt(1))
    }

    struct Harnessed {
        actor: Actor,
        worker_tx: SyncSender<WorkerDone>,
        worker_rx: Receiver<WorkerDone>,
        step_running: Arc<AtomicBool>,
        refuse_opens: Arc<AtomicBool>,
        closed: Receiver<ViewId>,
        opened: Receiver<String>,
        opened_argv: Receiver<Argv>,
        folder: tempfile::TempDir,
    }

    fn location(branch: &str) -> lune_domain::flows::CheckoutLocation {
        lune_domain::flows::CheckoutLocation {
            folder: Dir::parse(&format!("/repo/{branch}")).unwrap(),
            common_dir: crate::git::OsDir::parse("/repo/.git").unwrap(),
            branch: crate::git::ShortBranch::parse(branch).unwrap(),
        }
    }

    fn pushed(head: GitOid) -> lune_domain::flows::LandingCheckout {
        lune_domain::flows::LandingCheckout {
            location: location("feat"),
            head,
        }
    }

    fn wt(id: u64) -> WorktreeId {
        WorktreeId::of(id).unwrap()
    }

    fn view(id: u64) -> ViewId {
        ViewId::of(id).unwrap()
    }

    fn project(id: u64) -> ProjectId {
        ProjectId::of(id).unwrap()
    }

    fn fake_layouts(
        step_running: Arc<AtomicBool>,
        refuse_opens: Arc<AtomicBool>,
        closed: mpsc::Sender<ViewId>,
        opened: mpsc::Sender<String>,
        opened_argv: mpsc::Sender<Argv>,
    ) -> SyncSender<layouts::Command> {
        let (send, commands) = mpsc::sync_channel::<layouts::Command>(16);
        thread::spawn(move || {
            let mut next_view = 500;
            for command in commands {
                match command {
                    layouts::Command::StepRunning { answer, .. } => {
                        let _ = answer.send(step_running.load(Ordering::SeqCst));
                    }
                    layouts::Command::OpenNamedTerminal {
                        name,
                        argv,
                        answer,
                        open,
                        ..
                    } => {
                        if refuse_opens.load(Ordering::SeqCst) {
                            let _ = answer.send(Err("no room for the view".to_owned()));
                            continue;
                        }
                        let _ = opened.send(name);
                        let _ = opened_argv.send(argv);
                        next_view += 1;
                        let _ = answer.send(Ok(view(next_view)));
                        if let Some(replaced) = open.replaces() {
                            let _ = closed.send(replaced);
                        }
                    }
                    layouts::Command::OpenShipStep {
                        worktree,
                        argv,
                        answer,
                        replaces,
                    } => {
                        if refuse_opens.load(Ordering::SeqCst) {
                            let _ = answer.send(Err("no room for the view".to_owned()));
                            continue;
                        }
                        let _ = opened_argv.send(argv);
                        let _ = answer.send(Ok(log_of(worktree)));
                        if let Some(replaced) = replaces.filter(|view| *view != log_of(worktree)) {
                            let _ = closed.send(replaced);
                        }
                    }
                    layouts::Command::CloseFlowView(view) => {
                        let _ = closed.send(view);
                    }
                    layouts::Command::MuxLooked { answer } => {
                        let _ = answer.send(true);
                    }
                    layouts::Command::FocusView { answer, .. } => {
                        let _ = answer.send(Ok(()));
                    }
                    _ => {}
                }
            }
        });
        send
    }

    fn harnessed(spec: FlowSpec) -> Harnessed {
        let folder = tempfile::tempdir().unwrap();
        let store = FlowStore::at(folder.path());
        let mut config = LoadedFlows::default();
        config.specs.insert(spec.name.clone(), Ok(spec));
        let (core, core_rx) = mpsc::sync_channel(1024);
        thread::spawn(move || for _ in core_rx {});
        let (wake_github, _) = mpsc::sync_channel(1);
        let step_running = Arc::new(AtomicBool::new(false));
        let refuse_opens = Arc::new(AtomicBool::new(false));
        let (tell_closed, closed) = mpsc::channel();
        let (tell_opened, opened) = mpsc::channel();
        let (tell_argv, opened_argv) = mpsc::channel();
        let layouts = fake_layouts(
            Arc::clone(&step_running),
            Arc::clone(&refuse_opens),
            tell_closed,
            tell_opened,
            tell_argv,
        );
        let mut actor = Actor::new(
            FlowRegistry::default(),
            store,
            StampedConfig {
                loaded: config,
                stamp: None,
            },
            core,
            layouts,
            wake_github,
        );
        actor.config_path = Some(folder.path().join("config.toml"));
        let (worker_tx, worker_rx) = mpsc::sync_channel(WORKER_QUEUE_MAX);
        Harnessed {
            actor,
            worker_tx,
            worker_rx,
            step_running,
            refuse_opens,
            closed,
            opened,
            opened_argv,
            folder,
        }
    }

    const ISSUE: &str = "https://github.com/o/r/issues/7";

    fn title_said(h: &Harnessed) -> Option<String> {
        let summary = h.actor.summary_for(wt(1), 0).unwrap();
        summary_to_api(&summary).title
    }

    fn pull_named(h: &Harnessed, title: &str, open: bool) -> BTreeMap<Dir, PullNamed> {
        let page = PullPage::parse("https://github.com/o/r/pull/42").unwrap();
        let title = lune_domain::flows::FlowTitle::folded(title).unwrap();
        let title = lune_domain::flows::PullTitle::new(page, title);
        BTreeMap::from([(Dir::parse(&h.dir()).unwrap(), PullNamed { title, open })])
    }

    fn name_flows_until<T>(
        h: &mut Harnessed,
        what: &str,
        said: impl Fn(&Harnessed) -> Option<T>,
    ) -> T {
        lune_waits::eventually(what, || {
            h.actor.name_flows();
            said(h)
        })
    }

    #[test]
    fn a_slow_issue_read_holds_up_no_start_and_titles_the_flow_once_it_answers() {
        let mut h = harnessed(FlowSpec::default_spec());
        let (asked, was_asked) = mpsc::channel();
        let (answer, answers) = mpsc::channel::<String>();
        let answers = Mutex::new(answers);
        h.actor.titles = Titles::reading(PullsHeard::default(), move |dir, issue| {
            asked.send((dir.clone(), issue.url().to_owned())).unwrap();
            let said = answers.lock().unwrap().recv().unwrap();
            lune_domain::flows::FlowTitle::folded(&said).ok_or_else(|| "nothing".to_owned())
        });

        let started = h.start_prompted(&format!("Tackle {ISSUE}\n\nKeep it small."));
        assert_eq!(started.title, None);
        h.actor.name_flows();
        assert_eq!(
            was_asked.recv().unwrap(),
            (Dir::parse(&h.dir()).unwrap(), ISSUE.to_owned())
        );
        let before = h.actor.state_changes();
        h.actor.name_flows();
        assert_eq!(h.actor.state_changes(), before);
        assert_eq!(title_said(&h), None);

        h.actor.flush_dirty();
        answer
            .send("Show what each ship is doing".to_owned())
            .unwrap();
        name_flows_until(&mut h, "the issue titles the flow", |h| {
            (title_said(h).as_deref() == Some("Show what each ship is doing")).then_some(())
        });
        assert_ne!(h.actor.state_changes(), before);
        assert!(h.actor.dirty);
        h.actor.flush_dirty();
        h.actor.name_flows();
        assert!(!h.actor.dirty);
        assert!(was_asked.try_recv().is_err());

        let kept = h.actor.store.load().unwrap();
        assert_eq!(
            kept.summary(wt(1)).unwrap().title.map(String::from),
            Some("Show what each ship is doing".to_owned())
        );
    }

    #[test]
    fn a_failed_issue_read_leaves_the_flow_untitled_and_is_tried_again_after_a_restart() {
        let mut h = harnessed(FlowSpec::default_spec());
        let (asked, was_asked) = mpsc::channel();
        let failing = |asked: mpsc::Sender<()>| {
            Titles::reading(PullsHeard::default(), move |_, _| {
                asked.send(()).unwrap();
                Err("HTTP 502".to_owned())
            })
        };
        h.actor.titles = failing(asked.clone());
        h.start_prompted(&format!("Tackle {ISSUE}"));
        let read = |h: &Harnessed| {
            let idle = h.actor.titles.reads_active() == 0;
            (idle && was_asked.try_recv().is_ok()).then_some(())
        };
        name_flows_until(&mut h, "the read fails", read);
        for _ in 0..3 {
            h.actor.name_flows();
        }
        assert_eq!(h.actor.titles.reads_active(), 0);
        assert!(was_asked.try_recv().is_err(), "one read is tried a run");
        assert_eq!(title_said(&h), None);

        h.actor.registry = Tracked::of(h.actor.store.load().unwrap());
        h.actor.titles = failing(asked);
        name_flows_until(&mut h, "a restart reads it again", read);
        assert_eq!(title_said(&h), None);
    }

    #[test]
    fn a_flow_takes_its_pull_request_s_title_and_each_rename() {
        let mut h = harnessed(FlowSpec::default_spec());
        let pulls = PullsHeard::default();
        h.actor.titles = Titles::reading(pulls.clone(), |_, _| Err("not asked".to_owned()));
        pulls.tell(pull_named(&h, "An older change", false));
        h.start_prompted("Cache proofs between runs");
        h.actor.name_flows();
        assert_eq!(title_said(&h).as_deref(), Some("Cache proofs between runs"));

        for title in ["Cache each proof", "Cache each proof between runs"] {
            pulls.tell(pull_named(&h, title, true));
            h.actor.flush_dirty();
            h.actor.name_flows();
            assert_eq!(title_said(&h).as_deref(), Some(title));
            assert!(h.actor.dirty);
        }
        h.actor.flush_dirty();
        pulls.tell(BTreeMap::new());
        h.actor.name_flows();
        assert!(!h.actor.dirty);
        let kept = h.actor.store.load().unwrap();
        assert_eq!(
            kept.summary(wt(1))
                .unwrap()
                .title
                .map(String::from)
                .as_deref(),
            Some("Cache each proof between runs")
        );
    }

    fn land_spec() -> FlowSpec {
        let mut spec = FlowSpec::default_spec();
        spec.stages = vec![StageSpec {
            effort: None,
            label: "land".to_owned(),
            kind: StageKind::Land,
        }];
        spec
    }

    fn worker_done(h: &Harnessed, event: FlowEvent) -> WorkerDone {
        WorkerDone {
            worktree: wt(1),
            generation: h.actor.generation(wt(1)).unwrap(),
            report: WorkerReport::Operation(event),
            slot: Some(
                try_acquire_worker(&h.actor.workers_active)
                    .expect("test helper acquires a worker slot"),
            ),
        }
    }

    fn revision(changes: u64) -> Revision {
        (0..changes).fold(Revision::default(), |revision, _| revision.next())
    }

    impl Harnessed {
        fn dir(&self) -> String {
            self.folder.path().to_string_lossy().into_owned()
        }

        fn folder_at(&self, revision: Revision) -> Rooted {
            Rooted {
                dir: Dir::parse(&self.dir()).unwrap(),
                project: project(1),
                revision,
            }
        }

        fn start_at(
            &mut self,
            spec: &FlowSpec,
            mode: FlowMode,
            revision: Revision,
        ) -> Result<api::FlowSummary, String> {
            let folder = self.folder_at(revision);
            self.actor.start_flow(
                wt(1),
                folder,
                Some(&spec.name),
                mode,
                FlowHarness::ClaudeCode,
                FlowEntry::PullRequest,
                &ShipReviewSkills::Default,
                None,
                &self.worker_tx,
            )
        }

        fn start_prompted(&mut self, prompt: &str) -> api::FlowSummary {
            let folder = self.folder_at(Revision::default());
            self.actor
                .start_flow(
                    wt(1),
                    folder,
                    None,
                    FlowMode::Unattended,
                    FlowHarness::ClaudeCode,
                    FlowEntry::Implement {
                        prompt: prompt.to_owned(),
                        pr: lune_domain::flows::PrOpening::Ready,
                    },
                    &ShipReviewSkills::default(),
                    None,
                    &self.worker_tx,
                )
                .unwrap()
        }

        fn start(&mut self, spec: &FlowSpec, mode: FlowMode) {
            self.start_at(spec, mode, Revision::default()).unwrap();
        }

        fn start_review(&mut self) {
            let pr = GitHubPullPage::parse("https://github.com/acme/widget/pull/42").unwrap();
            let head = GitOid::parse("1111111111111111111111111111111111111111").unwrap();
            let folder = self.folder_at(Revision::default());
            self.actor
                .start_review_flow(
                    wt(1),
                    folder,
                    FlowHarness::ClaudeCode,
                    ReviewContext::new(pr, head),
                    None,
                    &self.worker_tx,
                )
                .unwrap();
        }

        fn known(&mut self, dirs: BTreeMap<WorktreeId, String>, revision: Revision) {
            let dirs = dirs
                .into_iter()
                .map(|(worktree, dir)| {
                    let home = Home {
                        dir: Dir::parse(&dir).unwrap(),
                        project: project(1),
                        project_name: "lune".to_owned(),
                    };
                    (worktree, home)
                })
                .collect();
            self.actor
                .handle_command(Command::WorktreesKnown { dirs, revision }, &self.worker_tx);
        }

        fn control_at(
            &mut self,
            control: FlowControl,
            revision: Revision,
        ) -> Result<Option<api::FlowSummary>, String> {
            let folder = Some(self.folder_at(revision));
            let (answer, mut answered) = oneshot::channel();
            self.actor.handle_command(
                Command::Control {
                    worktree: wt(1),
                    folder,
                    request: ControlRequest::from_control(control),
                    answer,
                },
                &self.worker_tx,
            );
            match answered.try_recv().expect("a control is answered at once") {
                ControlOutcome::Done(result) => result.map_err(|refused| refused.to_string()),
                ControlOutcome::NeedsAgyAuth => {
                    panic!("control_at does not pre-resolve Antigravity auth")
                }
            }
        }

        fn phase(&self) -> FlowPhase {
            self.actor.registry.get(wt(1)).unwrap().phase().clone()
        }

        fn next_worker_done(&self) -> WorkerDone {
            lune_waits::heard("a worker reports back", &self.worker_rx)
        }

        fn next_worker_event(&self) -> FlowEvent {
            let done = self.next_worker_done();
            match done.report {
                WorkerReport::Operation(event) | WorkerReport::OpenStep { event, .. } => event,
                WorkerReport::PrPoll(_)
                | WorkerReport::AgentQuotaRead { .. }
                | WorkerReport::TrustCheck(_)
                | WorkerReport::SelectorCheck { .. }
                | WorkerReport::GitHubRateLimited { .. }
                | WorkerReport::StepEnded(_)
                | WorkerReport::TakeOverFailed { .. }
                | WorkerReport::SharedTurn(_) => {
                    panic!("an operation worker reports back")
                }
            }
        }

        fn step_ended(&mut self, view: ViewId, exit: TerminalExit) {
            let ordered = self.actor.ship_step_running(view) == Some(true);
            if !ordered {
                let ended = Command::TerminalExited { view, exit };
                self.actor.handle_command(ended, &self.worker_tx);
                return;
            }
            let file = self.actor.ship_exit_file(wt(1), view).unwrap();
            fs::write(file, serde_json::to_string(&exit).unwrap()).unwrap();
            assert!(self.actor.heard_ship_steps(Instant::now(), &self.worker_tx));
        }

        fn session_out(&self) -> PathBuf {
            let step = self.actor.step_files.get(&wt(1)).unwrap();
            step.files.session_out.clone()
        }

        fn session_settled(&self) -> bool {
            self.actor.step_files.get(&wt(1)).unwrap().session == SessionOut::Settled
        }

        fn held_session(&self) -> Option<&str> {
            let run = self.actor.registry.get(wt(1)).unwrap();
            run.resume_session().map(SessionId::as_str)
        }

        fn capture_a_session(&mut self, step_view: ViewId) {
            let captured = worker_done(
                self,
                FlowEvent::SessionCaptured {
                    view: step_view,
                    session_id: "s1".to_owned(),
                },
            );
            self.actor.handle_worker_done(captured, &self.worker_tx);
        }

        fn leave_exit(&self, exit: TerminalExit) {
            let files = &self.actor.step_files.get(&wt(1)).unwrap().files;
            fs::write(&files.exit, serde_json::to_string(&exit).unwrap()).unwrap();
        }

        fn take_over_and_wait(&mut self) -> WorkerDone {
            self.actor
                .control_flow(wt(1), FlowControl::TakeOver, &self.worker_tx)
                .unwrap();
            self.leave_exit(TerminalExit::Code(1));
            let waited = lune_waits::heard("the takeover sees its step end", &self.worker_rx);
            assert!(matches!(waited.report, WorkerReport::StepEnded(_)));
            waited
        }

        fn take_over_the_running_step(&mut self) -> (ViewId, WorkerDone) {
            let step_view = self.open_the_step();
            (step_view, self.take_over_and_wait())
        }

        fn pause_with_a_session(&mut self) {
            let step_view = self.open_the_step();
            self.capture_a_session(step_view);
            self.step_ended(step_view, TerminalExit::Code(1));
            assert!(matches!(self.phase(), FlowPhase::Paused(_)));
        }

        fn takeovers_opened(&self) -> usize {
            self.opened
                .try_iter()
                .filter(|name| name.ends_with("(takeover)"))
                .count()
        }

        fn next_view_opened(&self) -> (ViewId, WorkerDone) {
            let done = self.next_worker_done();
            let view = match &done.report {
                WorkerReport::Operation(FlowEvent::ViewOpened { view })
                | WorkerReport::OpenStep {
                    event: FlowEvent::ViewOpened { view },
                    ..
                } => *view,
                WorkerReport::Operation(_)
                | WorkerReport::OpenStep { .. }
                | WorkerReport::PrPoll(_)
                | WorkerReport::AgentQuotaRead { .. }
                | WorkerReport::TrustCheck(_)
                | WorkerReport::SelectorCheck { .. }
                | WorkerReport::GitHubRateLimited { .. }
                | WorkerReport::StepEnded(_)
                | WorkerReport::TakeOverFailed { .. }
                | WorkerReport::SharedTurn(_) => panic!("the step's view opens"),
            };
            (view, done)
        }

        fn open_the_step(&mut self) -> ViewId {
            let (view, done) = self.next_view_opened();
            self.actor.handle_worker_done(done, &self.worker_tx);
            view
        }
    }

    #[test]
    fn saved_ship_steps_track_the_view_only_while_the_flow_holds_it() {
        let spec = FlowSpec::default_spec();
        let mut h = harnessed(spec.clone());
        let folder = h.folder.path().to_owned();
        let saved = || loaded(FlowStore::at(&folder)).ship_steps();
        h.start(&spec, FlowMode::Unattended);
        assert!(saved().is_empty());
        let step = h.open_the_step();
        h.actor.flush_dirty();
        assert_eq!(saved(), BTreeMap::from([(wt(1), step)]));
        h.actor
            .control_flow(wt(1), FlowControl::Abort, &h.worker_tx)
            .unwrap();
        h.actor.flush_dirty();
        assert!(saved().is_empty());
    }

    #[test]
    fn a_step_s_output_belongs_to_the_view_it_opened_in() {
        let spec = FlowSpec::default_spec();
        let mut h = harnessed(spec.clone());
        h.start(&spec, FlowMode::Unattended);
        let opening = h.actor.step_files.get(&wt(1)).cloned().unwrap();
        assert_eq!(opening.output_view, None);
        let step_view = h.open_the_step();
        let opened = h.actor.step_files.get(&wt(1)).cloned().unwrap();
        assert_eq!(opened.output_view, Some(step_view));
        assert_eq!(opened.files, opening.files);
        assert_eq!(
            h.actor.kept_output(wt(1), step_view),
            None,
            "a step that kept nothing names no file"
        );
        fs::write(&opened.files.output, "what the step printed").unwrap();
        assert_eq!(
            h.actor.kept_output(wt(1), step_view),
            Some(opened.files.output.as_path())
        );
        let other_view = ViewId::of(step_view.get() + 1).unwrap();
        assert_eq!(h.actor.kept_output(wt(1), other_view), None);
    }

    #[test]
    fn a_step_held_by_its_pause_keeps_its_output_s_view() {
        let spec = FlowSpec::default_spec();
        let mut h = harnessed(spec);
        h.start_review();
        let files = h.actor.step_files.get(&wt(1)).cloned().unwrap().files;
        h.actor
            .control_flow(wt(1), FlowControl::Pause, &h.worker_tx)
            .unwrap();
        fs::remove_file(&files.stop).unwrap();
        let (view, opened) = h.next_view_opened();
        h.actor.handle_worker_done(opened, &h.worker_tx);
        assert!(matches!(h.phase(), FlowPhase::Paused(_)));
        let held = h.actor.step_files.get(&wt(1)).cloned().unwrap();
        assert_eq!(held.files, files);
        assert_eq!(held.output_view, Some(view));
    }

    #[test]
    fn restart_alerts_wait_for_the_worktrees_folders() {
        let spec = FlowSpec::default_spec();
        let mut h = harnessed(spec.clone());
        h.start(&spec, FlowMode::Unattended);
        h.open_the_step();
        let mut restart_effects = Vec::new();
        for _ in 0..=lune_domain::flows::DAEMON_RESTART_RESUMES_MAX {
            h.actor.ship_steps.clear();
            restart_effects = h.actor.registry.change().on_daemon_restarted();
            if restart_effects.is_empty() {
                h.actor
                    .control_flow(wt(1), FlowControl::Resume, &h.worker_tx)
                    .unwrap();
                h.open_the_step();
            }
        }
        assert_ne!(restart_effects, Vec::new());
        h.actor.hold_alerts(restart_effects);
        assert_ne!(h.actor.held_alerts, Vec::new());
        h.known(BTreeMap::from([(wt(1), h.dir())]), revision(1));
        assert_eq!(h.actor.held_alerts, Vec::new());
    }

    #[test]
    fn restart_recovery_waits_for_mux_batches_a_few_at_a_time_and_prevents_double_resume() {
        let spec = FlowSpec::default_spec();
        let mut h = harnessed(spec.clone());
        let mut dirs = BTreeMap::new();
        for raw in 1..=6u64 {
            let dir = h.folder.path().join(format!("wt-{raw}"));
            fs::create_dir_all(&dir).unwrap();
            dirs.insert(wt(raw), dir.to_str().unwrap().to_owned());
        }
        h.known(dirs, revision(1));
        for raw in 1..=6u64 {
            let folder = h.actor.worktrees.folder(wt(raw)).unwrap().clone();
            h.actor
                .start_flow(
                    wt(raw),
                    Rooted {
                        dir: folder,
                        project: project(1),
                        revision: revision(1),
                    },
                    None,
                    FlowMode::Unattended,
                    FlowHarness::ClaudeCode,
                    FlowEntry::Implement {
                        prompt: "build it".to_owned(),
                        pr: lune_domain::flows::PrOpening::Ready,
                    },
                    &ShipReviewSkills::default(),
                    None,
                    &h.worker_tx,
                )
                .unwrap();
            let done = h.worker_rx.recv().unwrap();
            h.actor.handle_worker_done(done, &h.worker_tx);
        }
        h.actor
            .control_flow(wt(6), FlowControl::Pause, &h.worker_tx)
            .unwrap();

        h.actor.ship_steps.clear();
        let restart = h.actor.registry.change().on_daemon_restarted_detailed();
        assert_eq!(restart.to_resume, vec![wt(1), wt(2), wt(3), wt(4), wt(5)]);
        assert_eq!(restart.limit_reached, Vec::new());
        assert_eq!(
            h.actor
                .registry
                .summary(wt(6))
                .unwrap()
                .status
                .pause_reason(),
            Some(PauseReason::UserPaused)
        );
        h.actor
            .begin_restart_recovery(restart.to_resume, restart.limit_reached);

        let t0 = Instant::now();
        h.actor.mux_probe_override = Some(Err("mux starting".to_owned()));
        h.actor.advance_restart_recovery(t0, &h.worker_tx);
        assert!(
            h.actor
                .registry
                .get(wt(1))
                .unwrap()
                .paused_for_daemon_restart()
        );

        h.actor.mux_probe_override = Some(Ok(()));
        h.actor.advance_restart_recovery(t0, &h.worker_tx);
        assert!(matches!(
            h.actor.registry.get(wt(1)).unwrap().phase(),
            FlowPhase::RunningStage(_)
        ));
        assert!(matches!(
            h.actor.registry.get(wt(2)).unwrap().phase(),
            FlowPhase::RunningStage(_)
        ));
        assert!(
            h.actor
                .registry
                .get(wt(3))
                .unwrap()
                .paused_for_daemon_restart()
        );
        assert!(
            h.actor
                .registry
                .get(wt(4))
                .unwrap()
                .paused_for_daemon_restart()
        );
        assert!(
            h.actor
                .registry
                .get(wt(5))
                .unwrap()
                .paused_for_daemon_restart()
        );

        assert!(
            h.actor
                .control_flow(wt(1), FlowControl::Resume, &h.worker_tx)
                .is_err(),
            "manual Resume while auto-resume already opened the step is refused"
        );
        h.actor
            .control_flow(wt(3), FlowControl::Resume, &h.worker_tx)
            .unwrap();
        assert!(matches!(
            h.actor.registry.get(wt(3)).unwrap().phase(),
            FlowPhase::RunningStage(_)
        ));

        for _ in 0..3 {
            let done = h.worker_rx.recv().unwrap();
            h.actor.handle_worker_done(done, &h.worker_tx);
        }

        let t1 = t0 + RESTART_RESUME_PACE;
        h.actor.advance_restart_recovery(t1, &h.worker_tx);
        assert!(matches!(
            h.actor.registry.get(wt(4)).unwrap().phase(),
            FlowPhase::RunningStage(_)
        ));
        assert!(matches!(
            h.actor.registry.get(wt(5)).unwrap().phase(),
            FlowPhase::RunningStage(_)
        ));
        for _ in 0..2 {
            let done = h.worker_rx.recv().unwrap();
            h.actor.handle_worker_done(done, &h.worker_tx);
        }
        assert!(h.worker_rx.try_recv().is_err(), "no step was opened twice");
        assert!(h.actor.restart_recovery.is_none());
        assert_eq!(
            h.actor
                .registry
                .summary(wt(6))
                .unwrap()
                .status
                .pause_reason(),
            Some(PauseReason::UserPaused)
        );
    }

    #[test]
    fn restart_recovery_avoids_busy_spin_bounds_closed_probes_and_drops_aborted_orphans() {
        let spec = FlowSpec::default_spec();
        let mut h = harnessed(spec.clone());
        let mut dirs = BTreeMap::new();
        for raw in 1..=3u64 {
            let dir = h.folder.path().join(format!("wt-{raw}"));
            fs::create_dir_all(&dir).unwrap();
            dirs.insert(wt(raw), dir.to_str().unwrap().to_owned());
        }
        h.known(dirs, revision(1));
        for raw in 1..=3u64 {
            let folder = h.actor.worktrees.folder(wt(raw)).unwrap().clone();
            h.actor
                .start_flow(
                    wt(raw),
                    Rooted {
                        dir: folder,
                        project: project(1),
                        revision: revision(1),
                    },
                    None,
                    FlowMode::Unattended,
                    FlowHarness::ClaudeCode,
                    FlowEntry::Implement {
                        prompt: "build it".to_owned(),
                        pr: lune_domain::flows::PrOpening::Ready,
                    },
                    &ShipReviewSkills::default(),
                    None,
                    &h.worker_tx,
                )
                .unwrap();
        }
        assert!(h.actor.step_openings.len() >= RESTART_RESUME_BATCH_MAX);
        h.actor.begin_restart_recovery(vec![wt(3)], Vec::new());
        h.actor.restart_recovery.as_mut().unwrap().mux = MuxProbe::Ready;
        let t0 = Instant::now();
        assert_eq!(
            h.actor.restart_recovery_wait(t0),
            Some(RESTART_RECOVERY_POLL),
            "saturated step_openings must not busy-spin with Duration::ZERO"
        );

        let mut probe_only = RestartRecovery::new(vec![wt(1)], Vec::new());
        let mut now = t0;
        for attempt in 1..=MUX_PROBE_ATTEMPTS_MAX {
            let done = probe_only.fail_mux_probe(now, "mux probe ended unexpectedly");
            if attempt < MUX_PROBE_ATTEMPTS_MAX {
                assert!(!done);
                now += FLOW_SWEEP;
            } else {
                assert!(done);
            }
        }
        assert!(probe_only.queue.is_empty());
        assert_eq!(probe_only.failed.len(), 1);
        assert!(probe_only.mux.is_ready());

        h.actor.restart_recovery = None;
        for _ in 0..3 {
            let done = h.worker_rx.recv().unwrap();
            h.actor.handle_worker_done(done, &h.worker_tx);
        }
        let restart = h.actor.registry.change().on_daemon_restarted_detailed();
        h.actor
            .begin_restart_recovery(restart.to_resume, restart.limit_reached);
        h.actor.mux_probe_override = Some(Ok(()));
        h.step_running.store(true, Ordering::Release);
        h.actor.advance_restart_recovery(t0, &h.worker_tx);
        let orphan_wt = *h
            .actor
            .restart_recovery
            .as_ref()
            .unwrap()
            .closing_orphans
            .keys()
            .next()
            .unwrap();
        h.actor
            .control_flow(orphan_wt, FlowControl::Abort, &h.worker_tx)
            .unwrap();
        h.actor
            .advance_restart_recovery(t0 + RESTART_ORPHAN_CLOSE_TIMEOUT, &h.worker_tx);
        if let Some(recovery) = &h.actor.restart_recovery {
            assert!(
                !recovery.failed.iter().any(|(id, _)| *id == orphan_wt),
                "an aborted flow must not be reported as a timed-out orphan"
            );
        }
    }

    #[test]
    fn a_step_s_view_that_comes_back_as_its_flow_resumes_is_closed_and_the_flow_resumes() {
        let spec = FlowSpec::default_spec();
        let mut h = harnessed(spec.clone());
        let dir = h.folder.path().to_str().unwrap().to_owned();
        h.known(BTreeMap::from([(wt(1), dir)]), revision(1));
        h.start(&spec, FlowMode::Unattended);
        let done = h.worker_rx.recv().unwrap();
        h.actor.handle_worker_done(done, &h.worker_tx);
        let old_view = h.actor.registry.get(wt(1)).unwrap().active_view().unwrap();
        let restart = h.actor.registry.change().on_daemon_restarted_detailed();
        assert_eq!(restart.to_resume, [wt(1)]);
        h.actor
            .begin_restart_recovery(restart.to_resume, restart.limit_reached);
        h.actor.mux_probe_override = Some(Ok(()));
        h.actor.ship_steps.clear();

        let behind = h.actor.layouts.clone();
        let (send, commands) = mpsc::sync_channel::<layouts::Command>(16);
        thread::spawn(move || {
            let mut asked = 0_u32;
            for command in commands {
                match command {
                    layouts::Command::StepRunning { answer, .. } => {
                        asked += 1;
                        let _ = answer.send(matches!(asked, 2 | 3));
                    }
                    other => {
                        let _ = behind.send(other);
                    }
                }
            }
        });
        h.actor.layouts = send;

        let t0 = Instant::now();
        h.actor.advance_restart_recovery(t0, &h.worker_tx);
        let recovery = h.actor.restart_recovery.as_ref().unwrap();
        assert_eq!(recovery.failed, []);
        let orphan = recovery.closing_orphans.get(&wt(1)).unwrap();
        assert_eq!((orphan.view, orphan.since), (old_view, t0));
        assert!(!orphan.closed, "a ship's step may still end by itself");
        assert_eq!(recovery.resumed, 0);
        assert!(h.closed.try_recv().is_err());

        let patience_over = t0 + ORPHAN_LEAVES_ITSELF;
        h.actor
            .advance_restart_recovery(patience_over, &h.worker_tx);
        assert_eq!(
            lune_waits::heard("the late view closes", &h.closed),
            old_view
        );

        h.actor
            .advance_restart_recovery(patience_over + h.actor.restart_resume_pace, &h.worker_tx);
        assert!(h.actor.restart_recovery.is_none());
        let run = h.actor.registry.get(wt(1)).unwrap();
        assert!(!matches!(run.phase(), FlowPhase::Paused(_)));
    }

    #[test]
    fn a_failed_step_s_output_stays_until_the_next_step_opens() {
        let spec = FlowSpec::default_spec();
        let mut h = harnessed(spec.clone());
        h.start(&spec, FlowMode::Unattended);
        let output = h
            .actor
            .step_files
            .get(&wt(1))
            .cloned()
            .unwrap()
            .files
            .output;
        fs::write(&output, "what the step printed").unwrap();
        h.pause_with_a_session();
        assert!(output.is_file(), "a paused flow keeps its step's output");
        h.actor
            .control_flow(wt(1), FlowControl::RetryStep, &h.worker_tx)
            .unwrap();
        assert!(!output.exists(), "the next step's files replace the last's");
    }

    #[test]
    fn a_refused_control_keeps_the_in_flight_result() {
        let spec = land_spec();
        let mut h = harnessed(spec.clone());
        h.start(&spec, FlowMode::Unattended);
        assert!(matches!(
            h.phase(),
            FlowPhase::Landing(LandState::Pushing { .. })
        ));
        let pushed = worker_done(
            &h,
            FlowEvent::PushFinished {
                result: Ok(pushed(GitOid::parse(&"1".repeat(40)).unwrap())),
                now_secs: 10,
            },
        );
        let generation = h.actor.generation(wt(1));
        let refused = h
            .actor
            .control_flow(wt(1), FlowControl::Resume, &h.worker_tx);
        assert!(refused.is_err());
        assert_eq!(h.actor.generation(wt(1)), generation);
        h.actor.handle_worker_done(pushed, &h.worker_tx);
        assert!(matches!(
            h.phase(),
            FlowPhase::Landing(LandState::WaitingPr { .. })
        ));
    }

    #[test]
    fn flows_past_the_limit_queue_and_open_their_steps_oldest_first_as_slots_free() {
        let spec = FlowSpec::default_spec();
        let mut h = harnessed(spec.clone());
        h.actor.config.slots = config::LoadedSlots::Resolved(FlowSlots::of(1, 1).unwrap());
        h.actor
            .registry
            .change()
            .set_slots(h.actor.config.slots.effective());
        let dirs: BTreeMap<WorktreeId, String> = (1..=3)
            .map(|id| {
                let dir = h.folder.path().join(format!("worktree-{id}"));
                fs::create_dir(&dir).unwrap();
                (wt(id), dir.to_string_lossy().into_owned())
            })
            .collect();
        h.known(dirs.clone(), revision(1));
        let start = |h: &mut Harnessed, id: u64| {
            let rooted = Rooted {
                dir: Dir::parse(&dirs[&wt(id)]).unwrap(),
                project: project(1),
                revision: revision(1),
            };
            let summary = h
                .actor
                .start_flow(
                    wt(id),
                    rooted,
                    Some(&spec.name),
                    FlowMode::Unattended,
                    FlowHarness::ClaudeCode,
                    FlowEntry::PullRequest,
                    &ShipReviewSkills::Default,
                    None,
                    &h.worker_tx,
                )
                .unwrap();
            FlowStatus::of_api_summary(&summary).unwrap()
        };
        let opens = |h: &mut Harnessed, id: u64| {
            let (view, done) = h.next_view_opened();
            assert_eq!(done.worktree, wt(id), "the oldest queued flow opens first");
            h.actor.handle_worker_done(done, &h.worker_tx);
            view
        };

        assert_eq!(start(&mut h, 1), FlowStatus::Running);
        let first_view = opens(&mut h, 1);
        assert_eq!(start(&mut h, 2), FlowStatus::Queued);
        assert_eq!(start(&mut h, 3), FlowStatus::Queued);
        h.actor.admit_queued(&h.worker_tx);
        assert!(
            h.worker_rx.try_recv().is_err(),
            "no queued flow opens a step"
        );
        let listed = h.actor.registry.summary(wt(3)).unwrap();
        assert_eq!(
            listed.detail.as_deref(),
            Some("waits for a machine slot, 1 of 1 running")
        );

        h.step_ended(first_view, TerminalExit::Code(1));
        h.actor.admit_queued(&h.worker_tx);
        assert!(
            h.worker_rx.try_recv().is_err(),
            "a paused flow keeps its slot"
        );

        h.actor
            .control_flow(wt(1), FlowControl::Abort, &h.worker_tx)
            .unwrap();
        h.actor.admit_queued(&h.worker_tx);
        opens(&mut h, 2);
        assert_eq!(h.actor.registry.queued(), [wt(3)]);

        h.actor
            .control_flow(wt(2), FlowControl::Abort, &h.worker_tx)
            .unwrap();
        h.actor.admit_queued(&h.worker_tx);
        opens(&mut h, 3);
        assert_eq!(h.actor.registry.queued(), []);
    }

    #[test]
    fn starting_over_an_active_flow_leaves_it_alone() {
        let spec = land_spec();
        let mut h = harnessed(spec.clone());
        h.start(&spec, FlowMode::Unattended);
        let generation = h.actor.generation(wt(1));
        let again = h.start_at(&spec, FlowMode::Unattended, Revision::default());
        assert!(again.is_err());
        assert_eq!(h.actor.generation(wt(1)), generation);
        assert!(matches!(
            h.phase(),
            FlowPhase::Landing(LandState::Pushing { .. })
        ));
    }

    #[test]
    fn an_exit_that_beats_its_view_opening_is_applied_once_the_view_opens() {
        let spec = FlowSpec::default_spec();
        let mut h = harnessed(spec);
        h.start_review();
        let (step_view, done) = h.next_view_opened();
        h.step_ended(step_view, TerminalExit::Code(1));
        assert!(matches!(h.phase(), FlowPhase::RunningStage(_)));
        h.actor.handle_worker_done(done, &h.worker_tx);
        let FlowPhase::Paused(paused) = h.phase() else {
            panic!("the failed step pauses the flow: {:?}", h.phase());
        };
        assert_eq!(
            paused.paused_view().and_then(PausedView::id),
            Some(step_view)
        );
    }

    #[test]
    fn a_paused_flow_is_told_resumable_once_its_step_ends_without_a_word() {
        let spec = FlowSpec::default_spec();
        let mut h = harnessed(spec.clone());
        h.start(&spec, FlowMode::Unattended);
        h.open_the_step();
        h.actor
            .control_flow(wt(1), FlowControl::Pause, &h.worker_tx)
            .unwrap();
        let resumable = |actor: &Actor| {
            actor.told_summaries.as_ref().unwrap()[&wt(1)]
                .controls
                .contains(&api::FlowControl::Resume.into())
        };
        h.actor.sync_changes();
        assert!(!resumable(&h.actor));

        let changes = h.actor.state_changes();
        h.leave_exit(TerminalExit::Code(1));
        h.actor.sync_changes();
        assert_eq!(h.actor.state_changes(), changes);
        assert!(resumable(&h.actor));
    }

    #[test]
    fn a_ship_s_line_that_was_not_written_is_written_once_it_can_be() {
        let spec = FlowSpec::default_spec();
        let mut h = harnessed(spec.clone());
        let ships = h.actor.store.state_dir().unwrap().join(ship_log::SHIPS_DIR);
        fs::create_dir_all(ships.parent().unwrap()).unwrap();
        fs::write(&ships, "in the way").unwrap();
        h.start(&spec, FlowMode::Unattended);
        h.actor.sync_changes();
        assert!(h.actor.owes_ship_notes());

        let changes = h.actor.state_changes();
        fs::remove_file(&ships).unwrap();
        h.actor.sync_changes();
        assert_eq!(h.actor.state_changes(), changes);
        assert!(!h.actor.owes_ship_notes());
        assert_eq!(h.actor.ship_logs.orders(wt(1)).notes_past(0).count(), 1);
    }

    #[test]
    fn resume_waits_for_a_step_that_still_runs_and_pause_asks_it_to_stop() {
        let spec = FlowSpec::default_spec();
        let mut h = harnessed(spec.clone());
        h.start(&spec, FlowMode::Unattended);
        h.open_the_step();
        let stop = h.actor.stop_files.get(&wt(1)).cloned().unwrap();
        assert!(!stop.exists());

        let paused_summary = h
            .actor
            .control_flow(wt(1), FlowControl::Pause, &h.worker_tx)
            .unwrap()
            .unwrap();
        assert!(stop.exists(), "pause tells the running step to stop");
        assert!(
            !paused_summary
                .controls
                .contains(&api::FlowControl::Resume.into()),
            "pause withholds resume while the step still runs: {paused_summary:?}"
        );
        assert_eq!(
            wait_said(&paused_summary),
            Some("current step is still ending")
        );
        let listed_while_running = &h.actor.summaries()[&wt(1)];
        assert!(!listed_while_running.controls.contains(&FlowControl::Resume));
        assert!(listed_while_running.controls.contains(&FlowControl::Abort));
        assert_eq!(
            listed_while_running.awaiting_idle.as_deref(),
            Some("current step is still ending")
        );

        let refused = h
            .actor
            .control_flow(wt(1), FlowControl::Resume, &h.worker_tx);
        assert!(refused.unwrap_err().contains("still running"));
        assert!(matches!(h.phase(), FlowPhase::Paused(_)));

        h.leave_exit(TerminalExit::Code(1));
        let listed_after_exit = &h.actor.summaries()[&wt(1)];
        assert!(listed_after_exit.controls.contains(&FlowControl::Resume));
        assert_eq!(listed_after_exit.awaiting_idle, None);
        h.actor
            .control_flow(wt(1), FlowControl::Resume, &h.worker_tx)
            .unwrap();
        assert!(matches!(h.phase(), FlowPhase::RunningStage(_)));
    }

    #[test]
    fn a_flow_s_since_moves_only_when_its_badge_changes() {
        let spec = FlowSpec::default_spec();
        let mut h = harnessed(spec.clone());
        h.start(&spec, FlowMode::Unattended);
        h.open_the_step();
        let told = |h: &mut Harnessed| {
            let summaries = h.actor.registry.summaries();
            h.actor.tell_core(&summaries);
            h.actor.told_summaries.as_ref().unwrap()[&wt(1)].clone()
        };
        let first = told(&mut h);
        assert!(first.since_secs.is_some(), "a told flow says since when");
        h.actor.badges_since.get_mut(&wt(1)).unwrap().secs = 1;
        assert_eq!(
            told(&mut h).since_secs,
            Some(1),
            "the same badge keeps its since"
        );

        h.actor
            .control_flow(wt(1), FlowControl::Pause, &h.worker_tx)
            .unwrap();
        let paused = told(&mut h);
        assert_ne!(paused.badge, first.badge);
        assert!(
            paused.since_secs.unwrap() > 1,
            "a new badge starts its since again"
        );

        h.actor
            .control_flow(wt(1), FlowControl::Abort, &h.worker_tx)
            .unwrap();
        let summaries = h.actor.registry.summaries();
        h.actor.tell_core(&summaries);
        assert!(
            h.actor.badges_since.is_empty(),
            "a gone flow keeps no since"
        );
    }

    #[test]
    fn a_takeover_opens_once_its_stopped_step_ends() {
        let spec = FlowSpec::default_spec();
        let mut h = harnessed(spec.clone());
        h.start(&spec, FlowMode::Unattended);
        let (_, waited) = h.take_over_the_running_step();
        h.actor.handle_worker_done(waited, &h.worker_tx);
        assert_eq!(h.takeovers_opened(), 1);
    }

    #[test]
    fn a_takeover_of_a_paused_step_opens_at_once() {
        let spec = FlowSpec::default_spec();
        let mut h = harnessed(spec.clone());
        h.start(&spec, FlowMode::Unattended);
        h.pause_with_a_session();
        h.actor
            .control_flow(wt(1), FlowControl::TakeOver, &h.worker_tx)
            .unwrap();
        assert_eq!(h.takeovers_opened(), 1);
        assert!(h.worker_rx.try_recv().is_err());
    }

    #[test]
    fn a_takeover_that_does_not_open_fails_the_take_over() {
        let spec = FlowSpec::default_spec();
        let mut h = harnessed(spec.clone());
        h.start(&spec, FlowMode::Unattended);
        h.pause_with_a_session();
        h.refuse_opens.store(true, Ordering::SeqCst);
        let refused = h
            .actor
            .control_flow(wt(1), FlowControl::TakeOver, &h.worker_tx);
        assert!(
            refused
                .unwrap_err()
                .contains("the takeover did not open: no room for the view")
        );
        let FlowPhase::Paused(paused) = h.phase() else {
            panic!("the flow stays paused: {:?}", h.phase());
        };
        assert!(
            !paused.is_taken_over(),
            "a failed take-over does not leave the flow marked taken over"
        );
        assert!(
            !h.actor
                .registry
                .summary(wt(1))
                .unwrap()
                .status
                .is_taken_over()
        );
    }

    #[test]
    fn an_async_takeover_that_fails_to_open_reverts_taken_over() {
        let spec = FlowSpec::default_spec();
        let mut h = harnessed(spec.clone());
        h.start(&spec, FlowMode::Unattended);
        let (_, waited) = h.take_over_the_running_step();
        assert!(matches!(h.phase(), FlowPhase::StoppingForTakeOver { .. }));
        assert!(
            !h.actor
                .registry
                .summary(wt(1))
                .unwrap()
                .status
                .is_taken_over()
        );
        h.refuse_opens.store(true, Ordering::SeqCst);
        h.actor.handle_worker_done(waited, &h.worker_tx);
        let FlowPhase::Paused(paused) = h.phase() else {
            panic!("the flow stays paused: {:?}", h.phase());
        };
        assert!(!paused.is_taken_over());
        let summary = h.actor.registry.summary(wt(1)).unwrap();
        assert!(!summary.status.is_taken_over());
        assert_eq!(
            summary.detail.as_deref(),
            Some("the takeover did not open at review: no room for the view; resume when ready")
        );
    }

    #[test]
    fn a_takeover_whose_step_cannot_be_stopped_reverts_taken_over() {
        let spec = FlowSpec::default_spec();
        let mut h = harnessed(spec.clone());
        h.start(&spec, FlowMode::Unattended);
        h.open_the_step();
        h.actor.stop_files.remove(&wt(1));
        let refused = h
            .actor
            .control_flow(wt(1), FlowControl::TakeOver, &h.worker_tx);
        assert!(refused.unwrap_err().contains("has no stop file"));
        let FlowPhase::Paused(paused) = h.phase() else {
            panic!("the flow stays paused: {:?}", h.phase());
        };
        assert!(!paused.is_taken_over());
        let summary = h.actor.registry.summary(wt(1)).unwrap();
        assert!(!summary.status.is_taken_over());
        assert_eq!(
            summary.detail.as_deref(),
            Some("you paused it at review; resume when ready")
        );
        assert_eq!(h.actor.workers_active.load(Ordering::SeqCst), 0);
        assert!(h.worker_rx.try_recv().is_err());
    }

    #[test]
    fn a_second_take_over_while_the_first_waits_opens_one_takeover() {
        let spec = FlowSpec::default_spec();
        let mut h = harnessed(spec.clone());
        h.start(&spec, FlowMode::Unattended);
        let step_view = h.open_the_step();
        h.capture_a_session(step_view);
        let waited = h.take_over_and_wait();
        assert!(
            h.actor
                .control_flow(wt(1), FlowControl::TakeOver, &h.worker_tx)
                .is_err()
        );
        assert_eq!(h.takeovers_opened(), 0);
        h.actor.handle_worker_done(waited, &h.worker_tx);
        assert_eq!(h.takeovers_opened(), 1);
    }

    #[test]
    fn a_takeover_never_opens_in_a_flow_started_after_its_worktree_came_back() {
        let spec = FlowSpec::default_spec();
        let mut h = harnessed(spec.clone());
        h.start(&spec, FlowMode::Unattended);
        let (_, waited) = h.take_over_the_running_step();
        h.known(BTreeMap::new(), revision(1));
        assert!(h.actor.registry.get(wt(1)).is_none());
        h.known(BTreeMap::from([(wt(1), h.dir())]), revision(2));
        h.start_at(&spec, FlowMode::Unattended, revision(2))
            .unwrap();
        h.open_the_step();
        h.actor
            .control_flow(wt(1), FlowControl::Pause, &h.worker_tx)
            .unwrap();
        assert!(matches!(h.phase(), FlowPhase::Paused(_)));
        h.actor.handle_worker_done(waited, &h.worker_tx);
        assert_eq!(h.takeovers_opened(), 0);
    }

    #[test]
    fn a_takeover_whose_flow_is_aborted_while_it_waits_never_opens() {
        let spec = FlowSpec::default_spec();
        let mut h = harnessed(spec.clone());
        h.start(&spec, FlowMode::Unattended);
        let (_, waited) = h.take_over_the_running_step();
        h.actor
            .control_flow(wt(1), FlowControl::Abort, &h.worker_tx)
            .unwrap();
        h.actor.handle_worker_done(waited, &h.worker_tx);
        assert_eq!(h.takeovers_opened(), 0);
    }

    #[test]
    fn a_takeover_whose_flow_is_resumed_while_it_waits_refuses_resume_until_takeover_opens() {
        let spec = FlowSpec::default_spec();
        let mut h = harnessed(spec.clone());
        h.start(&spec, FlowMode::Unattended);
        let (step_view, waited) = h.take_over_the_running_step();
        h.step_ended(step_view, TerminalExit::Code(1));
        assert!(
            h.actor
                .control_flow(wt(1), FlowControl::Resume, &h.worker_tx)
                .is_err(),
            "Resume cannot skip the stage before the takeover terminal opens"
        );
        h.actor.handle_worker_done(waited, &h.worker_tx);
        assert_eq!(h.takeovers_opened(), 1);
        assert!(
            h.actor
                .registry
                .summary(wt(1))
                .unwrap()
                .status
                .is_taken_over()
        );
        h.actor
            .control_flow(wt(1), FlowControl::Resume, &h.worker_tx)
            .unwrap();
        assert!(matches!(h.phase(), FlowPhase::CheckingStage(_)));
        let checked = h.next_worker_event();
        assert!(matches!(checked, FlowEvent::StagePostConditionsChecked(_)));
    }

    #[test]
    fn an_older_worktree_snapshot_keeps_a_flow_started_after_it() {
        let spec = FlowSpec::default_spec();
        let mut h = harnessed(spec.clone());
        let other = (wt(2), h.dir());
        h.known(BTreeMap::from([other.clone()]), revision(1));
        h.start_at(&spec, FlowMode::Unattended, revision(3))
            .unwrap();
        let generation = h.actor.generation(wt(1));
        let _opened = h.next_worker_event();
        let files = h.actor.step_files.get(&wt(1)).cloned().unwrap();
        let transient = files.files.transient();
        let written: Vec<&PathBuf> = transient.iter().filter(|file| file.exists()).collect();
        assert!(!written.is_empty(), "the step's prompt is written");

        h.known(BTreeMap::from([other.clone()]), revision(2));
        assert!(matches!(h.phase(), FlowPhase::RunningStage(_)));
        assert_eq!(h.actor.generation(wt(1)), generation);
        assert_eq!(h.actor.step_files.get(&wt(1)), Some(&files));
        assert!(written.iter().all(|file| file.exists()));
        assert_eq!(
            h.actor.worktree_dir(wt(1)),
            Ok(Dir::parse(&h.dir()).unwrap())
        );

        h.known(BTreeMap::from([other]), revision(4));
        assert!(h.actor.registry.get(wt(1)).is_none());
        assert!(written.iter().all(|file| !file.exists()));
        assert!(h.actor.worktree_dir(wt(1)).is_err());
    }

    #[test]
    fn a_worktree_snapshot_at_or_past_the_start_still_ends_a_closed_worktree_s_flow() {
        let spec = land_spec();
        let mut h = harnessed(spec.clone());
        h.start_at(&spec, FlowMode::Unattended, revision(3))
            .unwrap();
        h.known(BTreeMap::new(), revision(3));
        assert!(h.actor.registry.is_empty());
    }

    #[test]
    fn a_start_older_than_the_snapshot_that_dropped_its_worktree_is_refused() {
        let spec = land_spec();
        let mut h = harnessed(spec.clone());
        h.known(BTreeMap::new(), revision(4));
        let refused = h.start_at(&spec, FlowMode::Unattended, revision(3));
        assert_eq!(refused.unwrap_err(), unknown_worktree(wt(1)));
        assert!(h.actor.registry.is_empty());
        assert!(h.actor.worktree_dir(wt(1)).is_err());

        h.start_at(&spec, FlowMode::Unattended, revision(5))
            .unwrap();
        assert!(matches!(
            h.phase(),
            FlowPhase::Landing(LandState::Pushing { .. })
        ));
    }

    #[test]
    fn a_start_older_than_the_snapshot_keeps_the_snapshot_s_folder() {
        let spec = land_spec();
        let mut h = harnessed(spec.clone());
        let snapshot = tempfile::tempdir().unwrap();
        let moved = snapshot.path().to_string_lossy().into_owned();
        h.known(BTreeMap::from([(wt(1), moved.clone())]), revision(4));
        h.start_at(&spec, FlowMode::Unattended, revision(3))
            .unwrap();
        assert_eq!(h.actor.worktree_dir(wt(1)), Ok(Dir::parse(&moved).unwrap()));
    }

    #[test]
    fn a_control_keeps_or_refuses_its_worktree_by_the_revision_it_read() {
        let spec = land_spec();
        let mut h = harnessed(spec);
        h.known(BTreeMap::new(), revision(4));
        let refused = h.control_at(FlowControl::Abort, revision(4));
        assert_eq!(refused, Err(unknown_worktree(wt(1))));
        assert!(h.actor.worktree_dir(wt(1)).is_err());

        let unflowed = h.control_at(FlowControl::Abort, revision(5));
        assert_eq!(unflowed, Err("worktree has no active flow".to_owned()));
        h.known(BTreeMap::new(), revision(4));
        assert_eq!(
            h.actor.worktree_dir(wt(1)),
            Ok(Dir::parse(&h.dir()).unwrap())
        );
        h.known(BTreeMap::new(), revision(5));
        assert!(h.actor.worktree_dir(wt(1)).is_err());
    }

    #[test]
    fn an_overnight_start_is_not_published_when_the_store_refuses_it() {
        let spec = land_spec();
        let mut h = harnessed(spec.clone());
        let issue = GitHubIssuePage::parse("https://github.com/owner/repo/issues/42").unwrap();
        let mut next = h.actor.registry.clone();
        let effects = next
            .start_overnight(wt(1), spec, FlowHarness::ClaudeCode, &issue, 100)
            .unwrap()
            .unwrap();
        assert_eq!(effects.len(), 1);
        let blocker = h.folder.path().join(store::FILE);
        fs::create_dir(&blocker).unwrap();
        assert!(h.actor.commit_overnight(next.clone()).is_err());
        assert!(h.actor.registry.is_empty());
        fs::remove_dir(&blocker).unwrap();
        h.actor.commit_overnight(next).unwrap();
        let saved = h.actor.store.load().unwrap();
        assert_eq!(saved.get(wt(1)), h.actor.registry.get(wt(1)));
        assert_eq!(
            saved.get(wt(1)).unwrap().overnight_issue(),
            Some(issue.url())
        );
    }

    #[test]
    fn a_failed_save_stays_dirty_and_is_reported() {
        let spec = land_spec();
        let mut h = harnessed(spec.clone());
        let blocker = h.folder.path().join(store::FILE);
        fs::create_dir_all(blocker.join("in-the-way")).unwrap();
        h.start(&spec, FlowMode::Unattended);
        assert!(h.actor.dirty, "an unsaved change stays dirty for the retry");
        assert!(h.actor.warnings().iter().any(|w| w.contains("not saved")));
        fs::remove_dir_all(&blocker).unwrap();
        h.actor.flush_dirty();
        assert!(!h.actor.dirty);
        assert!(h.actor.warnings().iter().all(|w| !w.contains("not saved")));
    }

    #[test]
    fn the_loop_saves_what_a_worker_reported_before_it_answers_a_request() {
        let spec = land_spec();
        let mut h = harnessed(spec.clone());
        h.start(&spec, FlowMode::Unattended);
        assert!(!h.actor.dirty);
        let done = worker_done(
            &h,
            FlowEvent::WorkerFailed {
                why: "disk full".to_owned(),
            },
        );
        h.actor.handle_worker_done(done, &h.worker_tx);
        assert!(h.actor.dirty);
        let file = h.folder.path().join(store::FILE);
        fs::remove_file(&file).unwrap();
        fs::create_dir_all(file.join("in-the-way")).unwrap();
        assert!(h.actor.warnings().iter().all(|w| !w.contains("not saved")));

        let (send, commands) = mpsc::sync_channel(1);
        let (answer, mut answered) = oneshot::channel();
        send.send(Command::List { answer }).unwrap();
        drop(send);
        run(h.actor, &commands, &AtomicBool::new(false));

        let listed = answered.try_recv().expect("the loop answers the list");
        assert_eq!(listed.flows.len(), 1);
        assert!(
            listed
                .config_warnings
                .iter()
                .any(|w| w.contains("not saved")),
            "the save is tried before the answer, so the answer tells that it failed: {:?}",
            listed.config_warnings
        );
    }

    #[test]
    fn an_unreadable_state_file_is_set_aside_not_overwritten() {
        let folder = tempfile::tempdir().unwrap();
        let file = folder.path().join(store::FILE);
        fs::write(&file, b"{ not json").unwrap();
        let store = FlowStore::at(folder.path());
        let Loaded {
            registry,
            warning,
            persist_blocked,
            ..
        } = loaded(store);
        assert!(registry.is_empty());
        assert!(!persist_blocked);
        assert!(warning.unwrap().contains("unreadable"));
        let aside = folder
            .path()
            .join(format!("{}.{}", store::FILE, store::UNREADABLE_SUFFIX));
        assert_eq!(fs::read(aside).unwrap(), b"{ not json");
        assert!(!file.exists());
    }

    #[test]
    fn aborting_removes_the_flow_and_its_files() {
        let spec = land_spec();
        let mut h = harnessed(spec.clone());
        h.start(&spec, FlowMode::Unattended);
        let summary = h
            .actor
            .control_flow(wt(1), FlowControl::Abort, &h.worker_tx)
            .unwrap();
        assert_eq!(summary, None);
        assert!(h.actor.registry.get(wt(1)).is_none());
        assert!(h.actor.registry.is_empty());
    }

    #[test]
    fn aborting_tells_the_running_step_to_stop() {
        let spec = FlowSpec::default_spec();
        let mut h = harnessed(spec.clone());
        h.start(&spec, FlowMode::Unattended);
        h.open_the_step();
        let stop = h.actor.stop_files.get(&wt(1)).cloned().unwrap();
        h.actor
            .control_flow(wt(1), FlowControl::Abort, &h.worker_tx)
            .unwrap();
        assert!(h.actor.registry.get(wt(1)).is_none());
        assert!(stop.exists(), "abort leaves the step its stop file");
    }

    #[test]
    fn a_ship_s_steps_run_one_after_another_in_its_one_log() {
        let skill = |raw: &str| ReviewSkills::single(SkillName::parse(raw).unwrap());
        let mut spec = FlowSpec::default_spec();
        spec.stages = vec![
            StageSpec {
                effort: None,
                label: "tigerstyle".to_owned(),
                kind: StageKind::ReviewSkill(skill("tigerstyle")),
            },
            StageSpec {
                effort: None,
                label: "illegal-states".to_owned(),
                kind: StageKind::ReviewSkill(skill("make-illegal-states-unrepresentable")),
            },
            StageSpec {
                effort: None,
                label: "land".to_owned(),
                kind: StageKind::Land,
            },
        ];
        let mut h = harnessed(spec.clone());
        h.start(&spec, FlowMode::Unattended);
        assert_eq!(h.open_the_step(), ship_log());
        h.step_ended(ship_log(), TerminalExit::Code(0));
        let _checked_in_a_folder_with_no_git = h.next_worker_event();
        let passed = worker_done(
            &h,
            FlowEvent::StagePostConditionsChecked(Ok(StageGatePass::Clean)),
        );
        h.actor.handle_worker_done(passed, &h.worker_tx);
        assert_eq!(h.open_the_step(), ship_log());
        let stamp = h.actor.step_files.get(&wt(1)).unwrap().stamp.clone();
        let orders = h.actor.ship_logs.orders(wt(1));
        assert!(orders.wants(stamp.as_str()));
        let said = orders.notes_past(0).last().unwrap();
        assert_eq!(said.said, "2/3 illegal-states · running on claude");
        assert!(
            said.seq < orders.step_past(0).unwrap().seq,
            "the log says a step runs before the step prints"
        );
        h.actor
            .control_flow(wt(1), FlowControl::Abort, &h.worker_tx)
            .unwrap();
        assert!(!h.actor.ship_logs.orders(wt(1)).wants(stamp.as_str()));
        assert!(h.closed.try_recv().is_err(), "the log stays through it all");
    }

    #[test]
    fn a_step_that_opens_after_its_pause_is_stopped_and_held() {
        let spec = FlowSpec::default_spec();
        let mut h = harnessed(spec);
        h.start_review();
        let stop = h.actor.stop_files.get(&wt(1)).cloned().unwrap();
        h.actor
            .control_flow(wt(1), FlowControl::Pause, &h.worker_tx)
            .unwrap();
        assert!(stop.exists(), "pause stops the step while it opens");
        for control in [
            FlowControl::Resume,
            FlowControl::RetryStep,
            FlowControl::SkipStep,
        ] {
            let refused = h.actor.control_flow(wt(1), control, &h.worker_tx);
            assert_eq!(refused.unwrap_err(), STEP_OPENING_REFUSAL, "{control:?}");
        }
        assert!(matches!(h.phase(), FlowPhase::Paused(_)));
        fs::remove_file(&stop).unwrap();
        let opened = lune_waits::heard("the step's view opens", &h.worker_rx);
        h.actor.handle_worker_done(opened, &h.worker_tx);
        assert!(
            !stop.exists(),
            "a step that took its stop is not told twice"
        );
        let FlowPhase::Paused(paused) = h.phase() else {
            panic!("the flow stays paused: {:?}", h.phase());
        };
        assert!(
            paused.paused_view().and_then(PausedView::id).is_some(),
            "the pause holds the late step's view"
        );

        h.step_running.store(true, Ordering::SeqCst);
        let refused = h
            .actor
            .control_flow(wt(1), FlowControl::Resume, &h.worker_tx);
        assert!(refused.unwrap_err().contains("still running"));
        h.step_running.store(false, Ordering::SeqCst);
        h.actor
            .control_flow(wt(1), FlowControl::Resume, &h.worker_tx)
            .unwrap();
        assert!(matches!(h.phase(), FlowPhase::RunningStage(_)));
    }

    #[test]
    fn a_ship_s_step_that_opens_after_the_ship_moved_on_is_never_ordered() {
        let spec = FlowSpec::default_spec();
        for control in [FlowControl::Pause, FlowControl::Abort] {
            let mut h = harnessed(spec.clone());
            h.start(&spec, FlowMode::Unattended);
            let stamp = h.actor.step_files.get(&wt(1)).unwrap().stamp.clone();
            h.actor.control_flow(wt(1), control, &h.worker_tx).unwrap();
            assert_eq!(h.open_the_step(), ship_log());
            assert!(!h.actor.ship_logs.orders(wt(1)).wants(stamp.as_str()));
            assert!(h.closed.try_recv().is_err(), "{control:?} keeps the log");
        }
    }

    #[test]
    fn a_ship_s_step_that_never_starts_or_dies_unsaid_pauses_the_ship() {
        let spec = FlowSpec::default_spec();
        for started in [false, true] {
            let mut h = harnessed(spec.clone());
            h.start(&spec, FlowMode::Unattended);
            let view = h.open_the_step();
            let files = h.actor.step_files.get(&wt(1)).unwrap().files.clone();
            if started {
                fs::write(&files.output, "it printed").unwrap();
            }
            let died = Command::TerminalExited {
                view,
                exit: TerminalExit::Signal(9),
            };
            h.actor.handle_command(died, &h.worker_tx);
            let now = Instant::now();
            assert!(!h.actor.heard_ship_steps(now, &h.worker_tx));
            assert!(matches!(h.phase(), FlowPhase::RunningStage(_)));
            let late = now + Duration::from_mins(2);
            assert!(h.actor.heard_ship_steps(late, &h.worker_tx));
            let FlowPhase::Paused(paused) = h.phase() else {
                panic!("the ship pauses: {:?}", h.phase());
            };
            let why = paused.detail().unwrap();
            let says = if started { "signal 9" } else { "did not start" };
            assert!(why.contains(says), "{why}");
            assert!(
                files.exit.exists(),
                "whoever waits for the step hears it end"
            );
        }
    }

    #[test]
    fn a_paused_ship_resumes_though_lune_mux_went_while_its_step_was_stopping() {
        let spec = FlowSpec::default_spec();
        let mut h = harnessed(spec.clone());
        h.start(&spec, FlowMode::Unattended);
        let view = h.open_the_step();
        let files = h.actor.step_files.get(&wt(1)).unwrap().files.clone();
        fs::write(&files.output, "it printed").unwrap();
        h.actor
            .control_flow(wt(1), FlowControl::Pause, &h.worker_tx)
            .unwrap();
        let replaced = Command::MuxReplaced {
            lost_views: BTreeSet::from([view]),
        };
        h.actor.handle_command(replaced, &h.worker_tx);
        let late = Instant::now() + Duration::from_mins(2);
        assert!(h.actor.heard_ship_steps(late, &h.worker_tx));
        h.actor
            .control_flow(wt(1), FlowControl::Resume, &h.worker_tx)
            .unwrap();
    }

    #[test]
    fn a_ship_s_log_says_each_change_once_and_that_the_ship_was_stopped() {
        let spec = FlowSpec::default_spec();
        let mut h = harnessed(spec.clone());
        h.known(BTreeMap::from([(wt(1), h.dir())]), revision(1));
        h.start_at(&spec, FlowMode::Unattended, revision(1))
            .unwrap();
        let view = h.open_the_step();
        h.actor.note_ships();
        h.actor.note_ships();
        h.step_ended(view, TerminalExit::Code(1));
        h.actor.note_ships();
        h.actor
            .control_flow(wt(1), FlowControl::Abort, &h.worker_tx)
            .unwrap();
        h.actor.note_ships();
        h.actor.note_ships();
        h.actor.note_unstarted(wt(1), "no branch to ship");
        let orders = h.actor.ship_logs.orders(wt(1));
        let said: Vec<&str> = orders
            .notes_past(0)
            .map(|note| note.said.as_str())
            .collect();
        let starts = [
            "1/2 review · running on claude",
            "Paused, step failed · ",
            "The ship was stopped here",
            "The ship could not start · no branch to ship",
        ];
        assert_eq!(said.len(), starts.len(), "{said:?}");
        for (said, start) in said.iter().zip(starts) {
            assert!(said.starts_with(start), "{said:?} starts {start:?}");
        }

        h.known(BTreeMap::new(), revision(2));
        assert_eq!(h.actor.ship_logs.orders(wt(1)).notes_past(0).count(), 0);
    }

    #[test]
    fn a_take_over_waits_for_a_step_still_opening() {
        let spec = FlowSpec::default_spec();
        let mut h = harnessed(spec);
        h.start_review();
        h.actor
            .control_flow(wt(1), FlowControl::Pause, &h.worker_tx)
            .unwrap();
        let opening_summary = &h.actor.summaries()[&wt(1)];
        assert!(!opening_summary.controls.contains(&FlowControl::TakeOver));
        assert!(!opening_summary.controls.contains(&FlowControl::Resume));
        assert_eq!(
            opening_summary.awaiting_idle.as_deref(),
            Some("a step is still opening")
        );
        let refused = h
            .actor
            .control_flow(wt(1), FlowControl::TakeOver, &h.worker_tx);
        assert_eq!(refused.unwrap_err(), STEP_OPENING_REFUSAL);
        let FlowPhase::Paused(paused) = h.phase() else {
            panic!("the flow stays paused: {:?}", h.phase());
        };
        assert!(!paused.is_taken_over());

        let (step_view, done) = h.next_view_opened();
        h.actor.handle_worker_done(done, &h.worker_tx);
        h.actor
            .control_flow(wt(1), FlowControl::TakeOver, &h.worker_tx)
            .unwrap();
        let FlowPhase::Paused(paused) = h.phase() else {
            panic!("the take-over keeps the pause: {:?}", h.phase());
        };
        assert!(
            paused.holds_paused_view(),
            "the take-over shows the stopped step"
        );
        assert_eq!(paused.paused_view(), Some(PausedView::TakenOver(step_view)));
        h.step_running.store(true, Ordering::SeqCst);
        assert_eq!(
            h.actor.summaries()[&wt(1)].awaiting_idle.as_deref(),
            Some("current step runs until you end it")
        );
        let (layouts, commands) = mpsc::sync_channel(4);
        h.actor.layouts = layouts;
        h.actor
            .control_flow(wt(1), FlowControl::Abort, &h.worker_tx)
            .unwrap();
        assert!(commands.try_recv().is_err());
    }

    #[test]
    fn a_paused_interactive_step_waits_for_the_user_to_end_it() {
        let spec = FlowSpec::default_spec();
        let mut h = harnessed(spec.clone());
        h.start(&spec, FlowMode::Interactive);
        h.open_the_step();
        h.step_running.store(true, Ordering::SeqCst);
        let paused = h
            .actor
            .control_flow(wt(1), FlowControl::Pause, &h.worker_tx)
            .unwrap()
            .unwrap();
        assert_eq!(
            wait_said(&paused),
            Some("current step runs until you end it")
        );
    }

    #[test]
    fn aborting_a_step_still_opening_stops_it_before_a_new_flow_starts() {
        let spec = FlowSpec::default_spec();
        let mut h = harnessed(spec.clone());
        h.start_review();
        let stop = h.actor.stop_files.get(&wt(1)).cloned().unwrap();
        h.actor
            .control_flow(wt(1), FlowControl::Abort, &h.worker_tx)
            .unwrap();
        assert!(stop.exists(), "abort stops the step while it opens");
        let again = h.start_at(&spec, FlowMode::Unattended, Revision::default());
        assert_eq!(again.unwrap_err(), EARLIER_STEP_OPENING_REFUSAL);
        assert!(h.actor.registry.get(wt(1)).is_none());

        let (step_view, done) = h.next_view_opened();
        h.actor.handle_worker_done(done, &h.worker_tx);
        assert_eq!(
            lune_waits::heard("the abandoned step's view closes", &h.closed),
            step_view
        );
        h.start(&spec, FlowMode::Unattended);
        assert!(matches!(h.phase(), FlowPhase::RunningStage(_)));
    }

    #[test]
    fn a_flow_started_after_its_worktree_was_forgotten_ignores_the_earlier_flows_workers() {
        let spec = FlowSpec::default_spec();
        let mut h = harnessed(spec.clone());
        h.start(&spec, FlowMode::Interactive);
        let (_, earlier) = h.next_view_opened();
        h.known(BTreeMap::new(), revision(1));
        assert!(h.actor.registry.get(wt(1)).is_none());
        h.known(BTreeMap::from([(wt(1), h.dir())]), revision(2));
        h.start_at(&spec, FlowMode::Interactive, revision(2))
            .unwrap();

        h.actor.handle_worker_done(earlier, &h.worker_tx);
        assert!(
            matches!(h.phase(), FlowPhase::OpeningInteractive { .. }),
            "the earlier flow's view is not the new flow's: {:?}",
            h.phase()
        );
        let shown = h.open_the_step();
        let FlowPhase::WaitingInteractive { view, .. } = h.phase() else {
            panic!("the new flow waits on its own view: {:?}", h.phase());
        };
        assert_eq!(view, shown);
    }

    #[test]
    fn a_pause_that_cannot_stop_a_step_still_opening_says_so_and_stops_it_once_it_opens() {
        let spec = FlowSpec::default_spec();
        let mut h = harnessed(spec);
        h.start_review();
        let stop = h.actor.stop_files.get(&wt(1)).cloned().unwrap();
        fs::create_dir(&stop).unwrap();
        let refused = h
            .actor
            .control_flow(wt(1), FlowControl::Pause, &h.worker_tx)
            .unwrap_err();
        assert!(
            refused.starts_with("the step still opening could not be told to stop"),
            "{refused}"
        );
        assert!(matches!(h.phase(), FlowPhase::Paused(_)));
        assert!(stop.is_dir());

        fs::remove_dir(&stop).unwrap();
        let (step_view, done) = h.next_view_opened();
        h.actor.handle_worker_done(done, &h.worker_tx);
        assert!(stop.is_file(), "the step is told to stop once it opens");
        let FlowPhase::Paused(paused) = h.phase() else {
            panic!("the flow stays paused: {:?}", h.phase());
        };
        assert_eq!(
            paused.paused_view().and_then(PausedView::id),
            Some(step_view)
        );
    }

    #[test]
    fn an_interactive_view_that_opens_after_abort_is_closed() {
        let spec = FlowSpec::default_spec();
        let mut h = harnessed(spec.clone());
        h.start(&spec, FlowMode::Interactive);
        h.actor
            .control_flow(wt(1), FlowControl::Abort, &h.worker_tx)
            .unwrap();
        let (opened, done) = h.next_view_opened();
        assert_eq!(opened, view(501));
        h.actor.handle_worker_done(done, &h.worker_tx);
        assert_eq!(
            lune_waits::heard("the late view closes", &h.closed),
            view(501)
        );
    }

    #[test]
    fn an_interactive_view_that_opens_after_pause_is_held_and_resume_replaces_it() {
        let mut h = paused_with_a_late_interactive_view();
        h.actor
            .control_flow(wt(1), FlowControl::Resume, &h.worker_tx)
            .unwrap();
        assert_eq!(
            h.next_worker_event(),
            FlowEvent::ViewOpened { view: view(502) }
        );
        assert_eq!(
            lune_waits::heard("the held view gives way", &h.closed),
            view(501)
        );
        assert!(matches!(h.phase(), FlowPhase::OpeningInteractive { .. }));
    }

    #[test]
    fn an_interactive_view_held_by_a_pause_closes_on_abort() {
        let mut h = paused_with_a_late_interactive_view();
        h.actor
            .control_flow(wt(1), FlowControl::Abort, &h.worker_tx)
            .unwrap();
        assert!(h.actor.registry.get(wt(1)).is_none());
        assert_eq!(
            lune_waits::heard("the held view closes", &h.closed),
            view(501)
        );
    }

    fn paused_with_a_late_interactive_view() -> Harnessed {
        let spec = FlowSpec::default_spec();
        let mut h = harnessed(spec.clone());
        h.start(&spec, FlowMode::Interactive);
        h.actor
            .control_flow(wt(1), FlowControl::Pause, &h.worker_tx)
            .unwrap();
        let (opened, done) = h.next_view_opened();
        assert_eq!(opened, view(501));
        h.actor.handle_worker_done(done, &h.worker_tx);
        let FlowPhase::Paused(paused) = h.phase() else {
            panic!("the flow stays paused: {:?}", h.phase());
        };
        assert_eq!(
            paused.paused_view().and_then(PausedView::id),
            Some(view(501))
        );
        h
    }

    #[test]
    fn a_failed_step_pauses_with_the_failure_it_left_beside_its_other_files() {
        let spec = FlowSpec::default_spec();
        let mut h = harnessed(spec.clone());
        h.start(&spec, FlowMode::Unattended);
        let step_view = h.open_the_step();
        let failure = h.actor.failure_files.get(&wt(1)).cloned().unwrap();
        assert!(
            h.actor.step_files[&wt(1)]
                .files
                .transient()
                .contains(&failure)
        );
        fs::create_dir_all(failure.parent().unwrap()).unwrap();
        fs::write(
            &failure,
            StepFailure::TimedOut {
                limit_secs: NonZeroU64::new(1800).unwrap(),
            }
            .encoded(),
        )
        .unwrap();
        h.step_ended(step_view, TerminalExit::Code(1));
        let FlowPhase::Paused(paused) = h.phase() else {
            panic!("the failed step pauses the flow: {:?}", h.phase());
        };
        assert_eq!(paused.detail(), Some("review ran past its 30m limit"));
    }

    #[test]
    fn a_pi_step_keeps_its_session_out_of_the_run_folder() {
        let spec = FlowSpec::default_spec();
        let mut h = harnessed(spec.clone());
        let folder = h.folder_at(Revision::default());
        h.actor
            .start_flow(
                wt(1),
                folder,
                Some(&spec.name),
                FlowMode::Unattended,
                FlowHarness::Pi,
                FlowEntry::PullRequest,
                &ShipReviewSkills::Default,
                None,
                &h.worker_tx,
            )
            .unwrap();
        let run_dir = h.folder.path().join(store::RUN_DIR);
        let files = h
            .actor
            .step_files
            .get(&wt(1))
            .cloned()
            .unwrap()
            .files
            .transient();
        assert!(files.iter().all(|file| file.starts_with(&run_dir)));
        assert!(
            files
                .iter()
                .all(|file| !file.to_string_lossy().contains("pi-")),
            "the pi session is not a step's transient file: {files:?}"
        );
    }

    #[test]
    fn a_worker_slot_is_held_until_handled_and_freed_before_its_follow_up() {
        let skill = |raw: &str| ReviewSkills::single(SkillName::parse(raw).unwrap());
        let mut spec = FlowSpec::default_spec();
        spec.stages = vec![
            StageSpec {
                effort: None,
                label: "tigerstyle".to_owned(),
                kind: StageKind::ReviewSkill(skill("tigerstyle")),
            },
            StageSpec {
                effort: None,
                label: "illegal-states".to_owned(),
                kind: StageKind::ReviewSkill(skill("make-illegal-states-unrepresentable")),
            },
            StageSpec {
                effort: None,
                label: "land".to_owned(),
                kind: StageKind::Land,
            },
        ];
        let mut h = harnessed(spec.clone());
        let held: Vec<WorkerSlot> = (0..WORKERS_MAX - 1)
            .map(|_| try_acquire_worker(&h.actor.workers_active).unwrap())
            .collect();
        h.start(&spec, FlowMode::Unattended);
        let (step_view, opened) = h.next_view_opened();
        assert_eq!(h.actor.workers_active.load(Ordering::SeqCst), WORKERS_MAX);
        h.actor.handle_worker_done(opened, &h.worker_tx);
        assert_eq!(
            h.actor.workers_active.load(Ordering::SeqCst),
            WORKERS_MAX - 1
        );
        h.step_ended(step_view, TerminalExit::Code(0));
        let checked = h.next_worker_done();
        assert_eq!(h.actor.workers_active.load(Ordering::SeqCst), WORKERS_MAX);
        let passed = WorkerDone {
            report: WorkerReport::Operation(FlowEvent::StagePostConditionsChecked(Ok(
                StageGatePass::Clean,
            ))),
            ..checked
        };
        h.actor.handle_worker_done(passed, &h.worker_tx);
        assert_eq!(h.open_the_step(), ship_log());
        assert_eq!(
            h.actor.workers_active.load(Ordering::SeqCst),
            WORKERS_MAX - 1
        );
        drop(held);
        assert_eq!(h.actor.workers_active.load(Ordering::SeqCst), 0);
    }

    #[test]
    fn worker_limit_exhaustion_fails_without_spawning_or_tracking_step_opening() {
        let spec = FlowSpec::default_spec();
        let mut h = harnessed(spec.clone());
        h.start(&spec, FlowMode::Unattended);
        let _ = h.open_the_step();
        let generation = h.actor.current_generation(wt(1));
        h.actor.dirty = false;
        let held: Vec<WorkerSlot> = (0..WORKERS_MAX)
            .map(|_| try_acquire_worker(&h.actor.workers_active).unwrap())
            .collect();
        let _ = h.actor.spawn_tracked_worker(
            wt(1),
            generation,
            WorkerReport::Operation,
            Some(h.folder.path().join("stop-at-limit")),
            &h.worker_tx,
            || panic!("tracked worker must not run at worker limit"),
        );
        assert!(h.actor.dirty);
        assert!(!h.actor.step_openings.contains_key(&wt(1)));
        assert!(matches!(h.worker_rx.try_recv(), Err(TryRecvError::Empty)));
        let FlowPhase::Paused(paused) = h.phase() else {
            panic!("worker limit failure pauses the flow: {:?}", h.phase());
        };
        assert_eq!(
            paused.detail(),
            Some(format!("flow worker limit of {WORKERS_MAX} reached").as_str())
        );
        drop(held);
        assert_eq!(h.actor.workers_active.load(Ordering::SeqCst), 0);

        let mut gh = harnessed(spec.clone());
        gh.start(&spec, FlowMode::Unattended);
        let _ = gh.open_the_step();
        let gh_generation = gh.actor.current_generation(wt(1));
        gh.actor.dirty = false;
        let gh_held: Vec<WorkerSlot> = (0..WORKERS_MAX)
            .map(|_| try_acquire_worker(&gh.actor.workers_active).unwrap())
            .collect();
        let _ = gh.actor.spawn_github_worker(
            wt(1),
            gh_generation,
            RetryableGitHub::RunRebase,
            &gh.worker_tx,
            || panic!("github worker must not run at worker limit"),
        );
        assert!(gh.actor.dirty);
        assert!(matches!(gh.worker_rx.try_recv(), Err(TryRecvError::Empty)));
        let FlowPhase::Paused(gh_paused) = gh.phase() else {
            panic!(
                "github worker limit failure pauses the flow: {:?}",
                gh.phase()
            );
        };
        assert_eq!(
            gh_paused.detail(),
            Some(format!("flow worker limit of {WORKERS_MAX} reached").as_str())
        );
        drop(gh_held);
        assert_eq!(gh.actor.workers_active.load(Ordering::SeqCst), 0);
    }

    #[test]
    fn panicking_tracked_worker_preserves_open_step_report_and_cleans_up_step_opening() {
        let spec = FlowSpec::default_spec();
        let mut h = harnessed(spec.clone());
        h.start(&spec, FlowMode::Unattended);
        let _ = h.open_the_step();
        let generation = h.actor.current_generation(wt(1));
        let stop = h.folder.path().join("stop-panicked-step");
        let stop_for_report = stop.clone();
        let (ran_on, thread_names) = mpsc::channel();
        let _ = h.actor.spawn_tracked_worker(
            wt(1),
            generation,
            move |event| WorkerReport::OpenStep {
                view_name: "step".to_owned(),
                agent: StepAgent::Unattended {
                    stop: stop_for_report,
                    order: None,
                },
                event,
            },
            Some(stop),
            &h.worker_tx,
            move || {
                ran_on
                    .send(thread::current().name().map(str::to_owned))
                    .unwrap();
                panic!("tracked worker boom");
            },
        );
        assert!(h.actor.step_openings.contains_key(&wt(1)));
        assert_eq!(
            lune_waits::heard("the tracked worker names its thread", &thread_names).as_deref(),
            Some("flow-op")
        );
        let done = lune_waits::heard("the panicked tracked worker reports", &h.worker_rx);
        assert!(matches!(
            &done.report,
            WorkerReport::OpenStep {
                agent: StepAgent::Unattended { .. },
                event: FlowEvent::WorkerFailed { why },
                ..
            } if why == "flow worker panicked"
        ));
        h.actor.handle_worker_done(done, &h.worker_tx);
        assert!(!h.actor.step_openings.contains_key(&wt(1)));
        assert_eq!(h.actor.workers_active.load(Ordering::SeqCst), 0);
    }

    #[test]
    fn panicking_github_worker_reports_worker_failed_and_releases_slot() {
        let spec = FlowSpec::default_spec();
        let mut h = harnessed(spec.clone());
        h.start(&spec, FlowMode::Unattended);
        let _ = h.open_the_step();
        let generation = h.actor.current_generation(wt(1));
        let _ = h.actor.spawn_github_worker(
            wt(1),
            generation,
            RetryableGitHub::RunRebase,
            &h.worker_tx,
            || panic!("github worker boom"),
        );
        let done = lune_waits::heard("the panicked github worker reports", &h.worker_rx);
        assert!(matches!(
            &done.report,
            WorkerReport::Operation(FlowEvent::WorkerFailed { why }) if why == "flow worker panicked"
        ));
        h.actor.handle_worker_done(done, &h.worker_tx);
        assert_eq!(h.actor.workers_active.load(Ordering::SeqCst), 0);
    }

    #[test]
    fn github_worker_reports_rate_limit_hits_with_effect_and_hit() {
        let spec = FlowSpec::default_spec();
        let mut h = harnessed(spec.clone());
        h.start(&spec, FlowMode::Unattended);
        let _ = h.open_the_step();
        let generation = h.actor.current_generation(wt(1));
        let hit = github::RateLimitHit {
            resource: github::Resource::GraphQl,
            retry_after: Duration::from_secs(30),
            reset_secs: Some(unix_now_secs() + 600),
            caller: "flows::test".to_owned(),
            why: "rate limited".to_owned(),
        };
        let _ = h.actor.spawn_github_worker(
            wt(1),
            generation,
            RetryableGitHub::CheckStagePostConditions {
                require_open_pr: true,
            },
            &h.worker_tx,
            move || {
                assert_eq!(thread::current().name(), Some("flow-gh"));
                Err(hit)
            },
        );
        let done = lune_waits::heard("the rate-limited github worker reports", &h.worker_rx);
        let WorkerReport::GitHubRateLimited {
            effect: RetryableGitHub::CheckStagePostConditions { require_open_pr },
            hit,
        } = &done.report
        else {
            panic!("expected GitHubRateLimited report");
        };
        assert!(*require_open_pr);
        assert_eq!(hit.resource, github::Resource::GraphQl);
        assert_eq!(hit.retry_after, Duration::from_secs(30));
        assert_eq!(hit.caller, "flows::test");
        assert_eq!(hit.why, "rate limited");
        drop(done);
        assert_eq!(h.actor.workers_active.load(Ordering::SeqCst), 0);
    }

    #[test]
    fn dismissing_a_paused_notice_works_while_a_step_is_stopping_and_keeps_generation() {
        let spec = FlowSpec::default_spec();
        let mut h = harnessed(spec.clone());
        h.start(&spec, FlowMode::Unattended);
        let opened = lune_waits::heard("the step's view opens", &h.worker_rx);
        h.actor.handle_worker_done(opened, &h.worker_tx);
        let step_view = h.actor.registry.get(wt(1)).unwrap().active_view().unwrap();
        h.step_running.store(true, Ordering::SeqCst);
        h.actor
            .control_flow(wt(1), FlowControl::Pause, &h.worker_tx)
            .unwrap();
        let generation = h.actor.generation(wt(1));
        assert!(
            h.actor
                .control_flow(wt(1), FlowControl::Resume, &h.worker_tx)
                .is_err(),
            "Resume still waits for the stopped step to exit"
        );
        let dismissed = h
            .actor
            .control_flow(wt(1), FlowControl::DismissNotice, &h.worker_tx)
            .unwrap()
            .expect("the paused flow stays present");
        let dismissed_status = FlowStatus::of_api_summary(&dismissed).unwrap();
        assert!(dismissed_status.is_notice_dismissed());
        assert_eq!(dismissed_status.kind(), FlowBadgeKind::Paused);
        assert_eq!(
            h.actor.generation(wt(1)),
            generation,
            "dismissing does not discard in-flight work"
        );
        assert_eq!(
            h.actor.registry.get(wt(1)).unwrap().active_view(),
            Some(step_view)
        );
    }

    #[test]
    fn dismissing_a_paused_notice_reverts_and_errors_when_store_save_is_blocked() {
        let spec = FlowSpec::default_spec();
        let mut h = harnessed(spec.clone());
        h.start(&spec, FlowMode::Unattended);
        h.open_the_step();
        h.actor
            .control_flow(wt(1), FlowControl::Pause, &h.worker_tx)
            .unwrap();
        h.actor.persist_blocked = true;
        let refused = h
            .actor
            .control_flow(wt(1), FlowControl::DismissNotice, &h.worker_tx);
        assert!(refused.is_err());
        let summary = h.actor.registry.summary(wt(1)).unwrap();
        assert!(!summary.status.is_notice_dismissed());
        assert!(summary.controls.contains(&FlowControl::DismissNotice));
    }

    #[test]
    fn dismissing_a_paused_notice_leaves_no_stale_warning_when_store_save_fails() {
        let spec = FlowSpec::default_spec();
        let mut h = harnessed(spec.clone());
        h.start(&spec, FlowMode::Unattended);
        h.open_the_step();
        h.actor
            .control_flow(wt(1), FlowControl::Pause, &h.worker_tx)
            .unwrap();
        assert!(!h.actor.dirty);
        assert!(h.actor.warnings().iter().all(|w| !w.contains("not saved")));

        let blocker = h.folder.path().join(store::FILE);
        fs::remove_file(&blocker).unwrap();
        fs::create_dir_all(blocker.join("in-the-way")).unwrap();

        let refused = h
            .actor
            .control_flow(wt(1), FlowControl::DismissNotice, &h.worker_tx);
        assert!(refused.unwrap_err().contains("not saved"));
        assert!(!h.actor.dirty, "reverted dismiss leaves no unsaved state");
        assert!(
            h.actor.warnings().iter().all(|w| !w.contains("not saved")),
            "reverted dismiss does not stick a stale save warning: {:?}",
            h.actor.warnings()
        );
        let summary = h.actor.registry.summary(wt(1)).unwrap();
        assert!(!summary.status.is_notice_dismissed());
        assert!(summary.controls.contains(&FlowControl::DismissNotice));
    }

    #[test]
    fn an_async_takeover_failure_pauses_with_an_undismissed_notice() {
        let spec = FlowSpec::default_spec();
        let mut h = harnessed(spec.clone());
        h.start(&spec, FlowMode::Unattended);
        let (_, waited) = h.take_over_the_running_step();
        assert!(
            h.actor
                .control_flow(wt(1), FlowControl::DismissNotice, &h.worker_tx)
                .is_err(),
            "StoppingForTakeOver is not paused, so DismissNotice is refused"
        );

        h.refuse_opens.store(true, Ordering::SeqCst);
        h.actor.handle_worker_done(waited, &h.worker_tx);
        let summary = h.actor.registry.summary(wt(1)).unwrap();
        assert!(!summary.status.is_taken_over());
        assert!(
            !summary.status.is_notice_dismissed(),
            "async takeover failure pauses with its notice shown"
        );
        assert!(summary.status.needs_you());
        assert!(summary.controls.contains(&FlowControl::DismissNotice));
        assert!(
            summary
                .detail
                .as_deref()
                .is_some_and(|detail| detail.contains("the takeover did not open")),
            "{:?}",
            summary.detail
        );
    }

    #[test]
    fn raising_a_paused_flow_s_limits_persists_and_resumes_the_timed_out_session() {
        let spec = FlowSpec::default_spec();
        let mut h = harnessed(spec.clone());
        h.start(&spec, FlowMode::Unattended);
        let step_view = h.open_the_step();
        let first_argv = lune_waits::heard("the first step opens", &h.opened_argv);
        let first_words = first_argv.words();
        assert!(!first_words.contains(&"--resume".to_owned()));
        assert!(!first_words.contains(&"--followup-file".to_owned()));
        let prompt_path_of = |words: &[String]| {
            let run_dir = words
                .windows(2)
                .find_map(|pair| (pair[0] == "--run-dir").then_some(pair[1].as_str()))
                .expect("step argv has --run-dir");
            let stamp = words
                .windows(2)
                .find_map(|pair| (pair[0] == "--stamp").then_some(pair[1].as_str()))
                .expect("step argv has --stamp");
            let stamp = StepStamp::parse(stamp).expect("step argv stamp is valid");
            ops::StepFiles::in_run_dir(Path::new(run_dir), &stamp, false).prompt
        };
        let first_prompt_path = prompt_path_of(first_words);
        let first_prompt = fs::read_to_string(first_prompt_path).unwrap();
        assert!(
            first_prompt.contains("Fix the findings you agree with cleanly"),
            "{first_prompt}"
        );
        assert!(
            !first_prompt.contains("stop without changing code yet"),
            "{first_prompt}"
        );

        let update = StepLimitsUpdate::of(Some(7200), Some(1800)).unwrap();
        assert!(h.actor.set_flow_limits(wt(1), update).is_err());

        h.capture_a_session(step_view);
        let failure = h.actor.failure_files.get(&wt(1)).cloned().unwrap();
        fs::create_dir_all(failure.parent().unwrap()).unwrap();
        fs::write(
            &failure,
            StepFailure::TimedOut {
                limit_secs: NonZeroU64::new(1800).unwrap(),
            }
            .encoded(),
        )
        .unwrap();
        h.step_ended(step_view, TerminalExit::Code(1));
        assert!(matches!(h.phase(), FlowPhase::Paused(_)));

        let updated = h.actor.set_flow_limits(wt(1), update).unwrap();
        assert_eq!(
            updated.step_limits,
            Some(api::FlowStepLimits {
                timeout_secs: 7200,
                idle_secs: 1800,
            })
        );
        let reloaded = FlowStore::at(h.folder.path()).load().unwrap();
        let summary = reloaded.summary(wt(1)).unwrap();
        assert_eq!(
            summary.step_limits,
            StepLimits::of(
                lune_domain::flows::StepTimeout::of(7200).unwrap(),
                lune_domain::flows::StepIdle::of(1800).unwrap(),
            )
        );

        h.actor
            .control_flow(wt(1), FlowControl::Resume, &h.worker_tx)
            .unwrap();
        let _resumed_view = h.open_the_step();
        let resumed_argv = lune_waits::heard("the resumed step opens", &h.opened_argv);
        let words = resumed_argv.words();
        assert!(
            words.windows(2).any(|pair| pair == ["--resume", "s1"]),
            "{words:?}"
        );
        assert!(
            words
                .windows(2)
                .any(|pair| pair == ["--timeout-secs", "7200"]),
            "{words:?}"
        );
        assert!(
            words.windows(2).any(|pair| pair == ["--idle-secs", "1800"]),
            "{words:?}"
        );
        assert!(!words.contains(&"--followup-file".to_owned()), "{words:?}");
        let resumed_prompt_path = prompt_path_of(words);
        let resumed_prompt = fs::read_to_string(resumed_prompt_path).unwrap();
        assert!(
            resumed_prompt.contains("fix the findings you agree with cleanly"),
            "{resumed_prompt}"
        );
        assert!(
            resumed_prompt
                .contains("Report what you fixed and what findings you left unaddressed and why."),
            "{resumed_prompt}"
        );
    }

    #[test]
    fn paused_agy_takeover_asks_for_auth_without_mutating_and_running_skips_pre_resolve() {
        let spec = FlowSpec::default_spec();
        let mut h = harnessed(spec.clone());
        let folder = h.folder_at(Revision::default());
        h.actor
            .start_flow(
                wt(1),
                folder,
                Some(spec.name.as_str()),
                FlowMode::Unattended,
                FlowHarness::Antigravity,
                FlowEntry::PullRequest,
                &ShipReviewSkills::Default,
                None,
                &h.worker_tx,
            )
            .unwrap();
        let opened = h.open_the_step();
        h.capture_a_session(opened);

        let running_outcome = h.actor.control_request(
            wt(1),
            ControlRequest::TakeOver { agy_auth: None },
            &h.worker_tx,
        );
        assert!(matches!(
            running_outcome,
            ControlOutcome::Done(ref result) if matches!(result.as_ref(), Ok(Some(_)))
        ));
        assert!(matches!(h.phase(), FlowPhase::StoppingForTakeOver { .. }));
        h.leave_exit(TerminalExit::Code(1));
        let _waited = h.next_worker_done();

        let mut paused_h = harnessed(spec.clone());
        let folder2 = paused_h.folder_at(Revision::default());
        paused_h
            .actor
            .start_flow(
                wt(1),
                folder2,
                Some(spec.name.as_str()),
                FlowMode::Unattended,
                FlowHarness::Antigravity,
                FlowEntry::PullRequest,
                &ShipReviewSkills::Default,
                None,
                &paused_h.worker_tx,
            )
            .unwrap();
        let step_view = paused_h.open_the_step();
        paused_h.capture_a_session(step_view);
        paused_h
            .actor
            .control_flow(wt(1), FlowControl::Pause, &paused_h.worker_tx)
            .unwrap();
        assert!(matches!(paused_h.phase(), FlowPhase::Paused(_)));
        paused_h.leave_exit(TerminalExit::Code(1));

        let first = paused_h.actor.control_request(
            wt(1),
            ControlRequest::TakeOver { agy_auth: None },
            &paused_h.worker_tx,
        );
        assert!(matches!(first, ControlOutcome::NeedsAgyAuth));
        assert_eq!(paused_h.takeovers_opened(), 0);
        assert!(
            !paused_h
                .actor
                .registry
                .summary(wt(1))
                .unwrap()
                .status
                .is_taken_over()
        );

        let second = paused_h.actor.control_request(
            wt(1),
            ControlRequest::TakeOver {
                agy_auth: Some(AuthResolution::Ready(AuthEnv::default())),
            },
            &paused_h.worker_tx,
        );
        assert!(matches!(
            second,
            ControlOutcome::Done(ref result) if matches!(result.as_ref(), Ok(Some(_)))
        ));
        assert_eq!(paused_h.takeovers_opened(), 1);
        assert!(
            paused_h
                .actor
                .registry
                .summary(wt(1))
                .unwrap()
                .status
                .is_taken_over()
        );
    }

    #[test]
    fn a_flow_waiting_on_ci_goes_ahead_when_the_only_failure_has_been_superseded() {
        let spec = land_spec();
        let mut h = harnessed(spec.clone());
        h.start(&spec, FlowMode::Unattended);
        let head = "1".repeat(40);
        let pushed = worker_done(
            &h,
            FlowEvent::PushFinished {
                result: Ok(pushed(GitOid::parse(&head).unwrap())),
                now_secs: 10,
            },
        );
        h.actor.handle_worker_done(pushed, &h.worker_tx);
        assert!(matches!(
            h.phase(),
            FlowPhase::Landing(LandState::WaitingPr { .. })
        ));
        let viewed = serde_json::json!({
            "state": "OPEN",
            "isDraft": false,
            "url": "https://github.com/lorenzolfm/lune/pull/994",
            "baseRefName": "main",
            "headRefName": "issue-994",
            "headRefOid": head,
            "mergeable": "MERGEABLE",
            "mergeStateStatus": "CLEAN",
            "statusCheckRollup": [
                {
                    "__typename": "CheckRun",
                    "completedAt": "2026-12-07T11:25:13Z",
                    "conclusion": "FAILURE",
                    "detailsUrl": "https://github.com/lorenzolfm/lune/actions/runs/47809883753/job/146597238153",
                    "name": "title",
                    "startedAt": "2026-12-07T11:25:09Z",
                    "status": "COMPLETED",
                    "workflowName": "pr-title"
                },
                {
                    "__typename": "CheckRun",
                    "completedAt": "2026-12-07T11:25:19Z",
                    "conclusion": "SUCCESS",
                    "detailsUrl": "https://github.com/lorenzolfm/lune/actions/runs/47809908162/job/146597316544",
                    "name": "title",
                    "startedAt": "2026-12-07T11:25:17Z",
                    "status": "COMPLETED",
                    "workflowName": "pr-title"
                },
                {
                    "__typename": "CheckRun",
                    "completedAt": "2026-12-07T11:30:00Z",
                    "conclusion": "SUCCESS",
                    "detailsUrl": "https://github.com/lorenzolfm/lune/actions/runs/47809883760/job/146597239000",
                    "name": "clippy",
                    "startedAt": "2026-12-07T11:25:10Z",
                    "status": "COMPLETED",
                    "workflowName": "ci"
                }
            ]
        });
        let pulled = crate::github::parse(viewed.to_string().as_bytes()).unwrap();
        let snapshot = ops::snapshot_of_pulled(location("feat"), pulled);
        assert_eq!(
            snapshot.checks,
            Some(lune_protocol::github::Checks {
                pending: 0,
                failed: 0,
                passed: 2,
            })
        );
        let seen = worker_done(
            &h,
            FlowEvent::PrSnapshot {
                snapshot,
                now_secs: 20,
            },
        );
        h.actor.handle_worker_done(seen, &h.worker_tx);
        assert!(
            matches!(h.phase(), FlowPhase::Landing(LandState::Merging { .. })),
            "flow goes ahead to merge instead of stopping on the superseded failure: {:?}",
            h.phase()
        );
    }

    #[test]
    fn a_landing_is_journaled_under_the_title_of_the_poll_that_first_sees_the_pull_request() {
        let spec = land_spec();
        let mut h = harnessed(spec.clone());
        h.start(&spec, FlowMode::Unattended);
        let head = "1".repeat(40);
        let pushed = worker_done(
            &h,
            FlowEvent::PushFinished {
                result: Ok(pushed(GitOid::parse(&head).unwrap())),
                now_secs: 10,
            },
        );
        h.actor.handle_worker_done(pushed, &h.worker_tx);
        assert_eq!(title_said(&h), None);
        let viewed = serde_json::json!({
            "state": "MERGED",
            "isDraft": false,
            "url": "https://github.com/lorenzolfm/lune/pull/994",
            "title": "Put the first thing first",
            "baseRefName": "main",
            "headRefName": "feat",
            "headRefOid": head,
        });
        let pulled = crate::github::parse(viewed.to_string().as_bytes()).unwrap();
        let effects = h.actor.registry.change().handle(
            wt(1),
            FlowEvent::PrSnapshot {
                snapshot: ops::snapshot_of_pulled(location("feat"), pulled),
                now_secs: 20,
            },
            20,
        );
        assert_eq!(
            alerts_said(effects)[0].about,
            Alerted::Done(lune_domain::flows::FlowDone::Merged)
        );
        let landed = h.actor.noted_landing(wt(1));
        assert_eq!(landed.title.as_deref(), Some("Put the first thing first"));
    }

    #[test]
    fn a_flow_waits_while_github_has_a_suite_it_has_not_run_yet() {
        let spec = land_spec();
        let mut h = harnessed(spec.clone());
        h.start(&spec, FlowMode::Unattended);
        let head = "1".repeat(40);
        let pushed = worker_done(
            &h,
            FlowEvent::PushFinished {
                result: Ok(pushed(GitOid::parse(&head).unwrap())),
                now_secs: 10,
            },
        );
        h.actor.handle_worker_done(pushed, &h.worker_tx);
        let viewed = serde_json::json!({
            "state": "OPEN",
            "isDraft": false,
            "url": "https://github.com/lorenzolfm/lune/pull/1136",
            "baseRefName": "main",
            "headRefName": "issue-1133",
            "headRefOid": head,
            "mergeable": "MERGEABLE",
            "mergeStateStatus": "CLEAN",
            "statusCheckRollup": [
                {
                    "__typename": "CheckRun",
                    "completedAt": "2026-12-12T12:44:46Z",
                    "conclusion": "SUCCESS",
                    "name": "title",
                    "startedAt": "2026-12-12T12:44:43Z",
                    "status": "COMPLETED",
                    "workflowName": "title"
                }
            ]
        });
        let suites = serde_json::json!({
            "total_count": 2,
            "check_suites": [
                { "status": "completed", "latest_check_runs_count": 1,
                  "app": { "id": 15368, "slug": "github-actions" } },
                { "status": "queued", "latest_check_runs_count": 0,
                  "app": { "id": 15368, "slug": "github-actions" } }
            ]
        });
        let pulled = crate::github::parse(viewed.to_string().as_bytes()).unwrap();
        let unfinished = crate::checks::unfinished_suites(suites.to_string().as_bytes()).unwrap();
        let pulled = crate::github::with_unfinished_suites(pulled, unfinished);
        let snapshot = ops::snapshot_of_pulled(location("feat"), pulled);
        assert_eq!(
            snapshot.checks,
            Some(lune_protocol::github::Checks {
                pending: 1,
                failed: 0,
                passed: 1,
            })
        );
        let seen = worker_done(
            &h,
            FlowEvent::PrSnapshot {
                snapshot,
                now_secs: 40,
            },
        );
        h.actor.handle_worker_done(seen, &h.worker_tx);
        assert!(
            matches!(h.phase(), FlowPhase::Landing(LandState::WaitingPr { .. })),
            "a flow past its settle window waits on the queued suite instead of merging: {:?}",
            h.phase()
        );
    }

    #[test]
    fn an_unreadable_check_rollup_pauses_instead_of_merging_unattended() {
        let spec = land_spec();
        let mut h = harnessed(spec.clone());
        h.start(&spec, FlowMode::Unattended);
        let head = "1".repeat(40);
        let pushed = worker_done(
            &h,
            FlowEvent::PushFinished {
                result: Ok(pushed(GitOid::parse(&head).unwrap())),
                now_secs: 10,
            },
        );
        h.actor.handle_worker_done(pushed, &h.worker_tx);
        let viewed = serde_json::json!({
            "state": "OPEN",
            "isDraft": false,
            "url": "https://github.com/lorenzolfm/lune/pull/994",
            "baseRefName": "main",
            "headRefName": "issue-994",
            "headRefOid": head,
            "mergeable": "MERGEABLE",
            "mergeStateStatus": "CLEAN",
            "statusCheckRollup": [
                {
                    "__typename": "CheckRun",
                    "completedAt": "not-a-timestamp",
                    "conclusion": "FAILURE",
                    "name": "test",
                    "startedAt": "not-a-timestamp",
                    "status": "COMPLETED",
                    "workflowName": "ci"
                }
            ]
        });
        let pulled = crate::github::parse(viewed.to_string().as_bytes()).unwrap();
        let snapshot = ops::snapshot_of_pulled(location("feat"), pulled);
        assert_eq!(snapshot.checks, None);
        let seen = worker_done(
            &h,
            FlowEvent::PrSnapshot {
                snapshot,
                now_secs: 100,
            },
        );
        h.actor.handle_worker_done(seen, &h.worker_tx);
        assert!(
            matches!(
                h.phase(),
                FlowPhase::Paused(paused)
                    if paused.reason() == lune_domain::flows::PauseReason::ChecksFetchFailed
            ),
            "unreadable rollup pauses instead of merging: {:?}",
            h.phase()
        );
    }

    #[test]
    fn switching_a_failed_flow_s_harness_reopens_its_step_fresh_there_with_a_brief() {
        let spec = FlowSpec::default_spec();
        let mut h = harnessed(spec.clone());
        h.start(&spec, FlowMode::Unattended);
        let step_view = h.open_the_step();
        let _first = lune_waits::heard("the first step opens", &h.opened_argv);
        h.capture_a_session(step_view);
        let failure = h.actor.failure_files.get(&wt(1)).cloned().unwrap();
        fs::create_dir_all(failure.parent().unwrap()).unwrap();
        fs::write(
            &failure,
            StepFailure::Said(StepSaid::folded("Individual quota reached")).encoded(),
        )
        .unwrap();
        h.step_ended(step_view, TerminalExit::Code(1));
        assert!(matches!(h.phase(), FlowPhase::Paused(_)));

        let summary = h
            .actor
            .applied_switch(wt(1), FlowHarness::Codex, FlowControl::Resume, &h.worker_tx)
            .unwrap()
            .unwrap();
        assert_eq!(summary.harness, i32::from(api::Harness::Codex));
        assert_eq!(summary.harness_next, None);
        assert_eq!(
            summary.past_steps,
            [api::FlowPastStep {
                name: "review".to_owned(),
                session_id: "s1".to_owned(),
                harness: Some(api::Harness::ClaudeCode.into()),
            }]
        );
        let _switched_view = h.open_the_step();
        let argv = lune_waits::heard("the switched step opens", &h.opened_argv);
        let words = argv.words();
        assert!(words.contains(&"codex".to_owned()), "{words:?}");
        assert!(!words.contains(&"s1".to_owned()), "{words:?}");
        let run_dir = words
            .windows(2)
            .find_map(|pair| (pair[0] == "--run-dir").then_some(pair[1].as_str()))
            .expect("step argv has --run-dir");
        let stamp = words
            .windows(2)
            .find_map(|pair| (pair[0] == "--stamp").then_some(pair[1].as_str()))
            .expect("step argv has --stamp");
        let stamp = StepStamp::parse(stamp).unwrap();
        let prompt_path = ops::StepFiles::in_run_dir(Path::new(run_dir), &stamp, false).prompt;
        let prompt = fs::read_to_string(prompt_path).unwrap();
        assert!(
            prompt.starts_with("You pick up a step that already ran on another agent"),
            "{prompt}"
        );
        assert!(prompt.contains("Individual quota reached"), "{prompt}");
        assert!(
            prompt.contains("Fix the findings you agree with cleanly"),
            "the stage's own prompt follows the brief: {prompt}"
        );

        let reloaded = FlowStore::at(h.folder.path()).load().unwrap();
        assert_eq!(reloaded.get(wt(1)).unwrap().harness(), FlowHarness::Codex);

        let refused =
            h.actor
                .applied_switch(wt(9), FlowHarness::Codex, FlowControl::Resume, &h.worker_tx);
        assert_eq!(refused, Err("worktree has no active flow".to_owned()));
    }

    #[test]
    fn resuming_a_flow_after_a_hand_rebase_pushes_with_lease_and_stops_on_stale_lease() {
        use crate::git;

        let scratch_dir = tempfile::tempdir().unwrap();
        let root = fs::canonicalize(scratch_dir.path()).unwrap();
        let bare = root.join("origin.git");
        let work = root.join("work");
        let other = root.join("other");
        fs::create_dir(&bare).unwrap();
        git::scratch(&bare, &["init", "--bare", "-q", "-b", "main"]).unwrap();
        let bare_str = bare.to_str().unwrap();
        let work_str = work.to_str().unwrap();
        git::scratch(&root, &["clone", "-q", bare_str, work_str]).unwrap();
        for (key, value) in [
            ("user.name", "t"),
            ("user.email", "t@t"),
            ("commit.gpgsign", "false"),
            ("core.hooksPath", "/dev/null"),
            ("core.fsmonitor", "false"),
        ] {
            git::scratch(&work, &["config", key, value]).unwrap();
        }
        let work_dir = Dir::parse(work_str).unwrap();

        fs::write(work.join("README"), "v1\n").unwrap();
        git::scratch(&work, &["add", "README"]).unwrap();
        git::scratch(&work, &["commit", "-q", "-m", "initial"]).unwrap();
        git::scratch(&work, &["push", "-q", "-u", "origin", "main"]).unwrap();
        git::scratch(&root, &["clone", "-q", bare_str, other.to_str().unwrap()]).unwrap();

        git::scratch(&work, &["switch", "-q", "-c", "feat"]).unwrap();
        fs::write(work.join("feat.txt"), "one\n").unwrap();
        git::scratch(&work, &["add", "feat.txt"]).unwrap();
        git::scratch(&work, &["commit", "-q", "-m", "feat one"]).unwrap();
        let initial_feat = git::head_oid(&work_dir).unwrap();

        let remote_feat = || {
            let out = git::scratch(
                &root,
                &["--git-dir", bare_str, "rev-parse", "refs/heads/feat"],
            )
            .unwrap();
            String::from_utf8(out).unwrap().trim().to_owned()
        };

        let spec = land_spec();
        let mut h = harnessed(spec.clone());
        let drive_push = |h: &mut Harnessed| {
            for _ in 0..8 {
                let done = h.next_worker_done();
                if matches!(
                    done.report,
                    WorkerReport::Operation(FlowEvent::PushFinished { .. })
                ) {
                    h.actor.handle_worker_done(done, &h.worker_tx);
                    return;
                }
            }
            panic!("no PushFinished event arrived from worker");
        };

        let rooted = Rooted {
            dir: work_dir.clone(),
            project: project(1),
            revision: Revision::default(),
        };
        h.actor
            .start_flow(
                wt(1),
                rooted,
                Some(&spec.name),
                FlowMode::Unattended,
                FlowHarness::ClaudeCode,
                FlowEntry::PullRequest,
                &ShipReviewSkills::Default,
                None,
                &h.worker_tx,
            )
            .unwrap();
        drive_push(&mut h);
        assert!(matches!(
            h.phase(),
            FlowPhase::Landing(LandState::WaitingPr { expected_head, .. }) if expected_head == initial_feat
        ));
        assert_eq!(remote_feat(), initial_feat.as_str());

        h.actor
            .control_flow(wt(1), FlowControl::Pause, &h.worker_tx)
            .unwrap();
        assert!(matches!(h.phase(), FlowPhase::Paused(_)));

        fs::write(other.join("README"), "v2\n").unwrap();
        git::scratch(&other, &["add", "README"]).unwrap();
        git::scratch(&other, &["commit", "-q", "-m", "main v2"]).unwrap();
        git::scratch(&other, &["push", "-q", "origin", "main"]).unwrap();

        git::scratch(&work, &["fetch", "-q", "origin", "main"]).unwrap();
        git::scratch(&work, &["rebase", "-q", "origin/main"]).unwrap();
        let rebased = git::head_oid(&work_dir).unwrap();
        assert_ne!(rebased, initial_feat);

        h.actor
            .control_flow(wt(1), FlowControl::Resume, &h.worker_tx)
            .unwrap();
        drive_push(&mut h);
        assert!(matches!(
            h.phase(),
            FlowPhase::Landing(LandState::WaitingPr { expected_head, .. }) if expected_head == rebased
        ));
        assert_eq!(remote_feat(), rebased.as_str());

        h.actor
            .control_flow(wt(1), FlowControl::Pause, &h.worker_tx)
            .unwrap();
        git::scratch(&other, &["fetch", "-q", "origin", "feat"]).unwrap();
        git::scratch(&other, &["switch", "-q", "-c", "feat", "FETCH_HEAD"]).unwrap();
        fs::write(other.join("other.txt"), "peer\n").unwrap();
        git::scratch(&other, &["add", "other.txt"]).unwrap();
        git::scratch(&other, &["commit", "-q", "-m", "peer commit"]).unwrap();
        git::scratch(&other, &["push", "-q", "origin", "feat"]).unwrap();
        let peer_head = remote_feat();
        assert_ne!(peer_head, rebased.as_str());

        fs::write(work.join("feat.txt"), "rewritten\n").unwrap();
        git::scratch(&work, &["add", "feat.txt"]).unwrap();
        git::scratch(&work, &["commit", "-q", "--amend", "-m", "rewritten"]).unwrap();
        let rewritten_head = git::head_oid(&work_dir).unwrap();

        h.actor
            .control_flow(wt(1), FlowControl::Resume, &h.worker_tx)
            .unwrap();
        drive_push(&mut h);
        let FlowPhase::Paused(paused) = h.phase() else {
            panic!("a stale lease must pause the flow, got {:?}", h.phase());
        };
        assert_eq!(paused.reason(), lune_domain::flows::PauseReason::PushFailed);
        let detail = paused.detail().unwrap();
        assert!(detail.contains("--force-with-lease"), "{detail}");
        assert!(detail.contains("stale info"), "{detail}");
        assert!(detail.contains(rewritten_head.as_str()), "{detail}");
        assert!(detail.contains(&peer_head), "{detail}");
        assert_eq!(remote_feat(), peer_head);
    }

    #[test]
    fn landing_reconciles_remote_head_for_descendant_same_tree_merge_and_divergence() {
        use crate::git;
        use lune_domain::flows::{MergeStateStatus, Mergeable, PrSnapshot, PrState, RebaseOutcome};
        use lune_protocol::github::{Checks, PullPage};

        let scratch_dir = tempfile::tempdir().unwrap();
        let root = fs::canonicalize(scratch_dir.path()).unwrap();
        let bare = root.join("origin.git");
        let work = root.join("work");
        let bot = root.join("bot");
        fs::create_dir(&bare).unwrap();
        git::scratch(&bare, &["init", "--bare", "-q", "-b", "main"]).unwrap();
        let bare_str = bare.to_str().unwrap();
        let work_str = work.to_str().unwrap();
        git::scratch(&root, &["clone", "-q", bare_str, work_str]).unwrap();
        for (key, value) in [
            ("user.name", "t"),
            ("user.email", "t@t"),
            ("commit.gpgsign", "false"),
            ("core.hooksPath", "/dev/null"),
            ("core.fsmonitor", "false"),
        ] {
            git::scratch(&work, &["config", key, value]).unwrap();
        }
        let work_dir = Dir::parse(work_str).unwrap();

        fs::write(work.join("README"), "v1\n").unwrap();
        git::scratch(&work, &["add", "README"]).unwrap();
        git::scratch(&work, &["commit", "-q", "-m", "initial"]).unwrap();
        git::scratch(&work, &["push", "-q", "-u", "origin", "main"]).unwrap();
        git::scratch(&root, &["clone", "-q", bare_str, bot.to_str().unwrap()]).unwrap();

        git::scratch(&work, &["switch", "-q", "-c", "feat"]).unwrap();
        fs::write(work.join("feat.txt"), "one\n").unwrap();
        git::scratch(&work, &["add", "feat.txt"]).unwrap();
        git::scratch(&work, &["commit", "-q", "-m", "feat one"]).unwrap();
        let initial_feat = git::head_oid(&work_dir).unwrap();

        let remote_feat = || {
            let out = git::scratch(
                &root,
                &["--git-dir", bare_str, "rev-parse", "refs/heads/feat"],
            )
            .unwrap();
            GitOid::parse(String::from_utf8(out).unwrap().trim()).unwrap()
        };
        let snapshot_at = |head_oid: GitOid, merge_state: MergeStateStatus| PrSnapshot {
            location: location("feat"),
            url: PullPage::parse("https://github.com/lorenzolfm/lune/pull/90").unwrap(),
            title: None,
            state: PrState::Open,
            head_oid,
            base_name: "main".to_owned(),
            mergeable: Mergeable::Mergeable,
            merge_state,
            checks: Some(Checks {
                pending: 0,
                failed: 0,
                passed: 1,
            }),
        };
        let next_operation = |h: &mut Harnessed, matches_event: fn(&FlowEvent) -> bool| {
            for _ in 0..8 {
                let done = h.next_worker_done();
                if let WorkerReport::Operation(ref event) = done.report
                    && matches_event(event)
                {
                    return done;
                }
            }
            panic!("expected worker event did not arrive");
        };
        let drive_event = |h: &mut Harnessed, matches_event: fn(&FlowEvent) -> bool| {
            let done = next_operation(h, matches_event);
            h.actor.handle_worker_done(done, &h.worker_tx);
        };

        let spec = land_spec();
        let mut h = harnessed(spec.clone());
        let rooted = Rooted {
            dir: work_dir.clone(),
            project: project(1),
            revision: Revision::default(),
        };
        h.actor
            .start_flow(
                wt(1),
                rooted,
                Some(&spec.name),
                FlowMode::Unattended,
                FlowHarness::ClaudeCode,
                FlowEntry::PullRequest,
                &ShipReviewSkills::Default,
                None,
                &h.worker_tx,
            )
            .unwrap();
        drive_event(&mut h, |e| matches!(e, FlowEvent::PushFinished { .. }));
        assert!(matches!(
            h.phase(),
            FlowPhase::Landing(LandState::WaitingPr { expected_head, .. }) if expected_head == initial_feat
        ));

        fs::write(bot.join("README"), "v2\n").unwrap();
        git::scratch(&bot, &["add", "README"]).unwrap();
        git::scratch(&bot, &["commit", "-q", "-m", "main v2"]).unwrap();
        git::scratch(&bot, &["push", "-q", "origin", "main"]).unwrap();

        git::scratch(&bot, &["fetch", "-q", "origin", "feat"]).unwrap();
        git::scratch(&bot, &["switch", "-q", "-c", "feat", "FETCH_HEAD"]).unwrap();
        git::scratch(&bot, &["merge", "-q", "--no-edit", "main"]).unwrap();
        git::scratch(&bot, &["push", "-q", "origin", "feat"]).unwrap();
        let bot_descendant = remote_feat();
        assert_ne!(bot_descendant, initial_feat);

        let seen = worker_done(
            &h,
            FlowEvent::PrSnapshot {
                snapshot: snapshot_at(bot_descendant.clone(), MergeStateStatus::Clean),
                now_secs: 100,
            },
        );
        h.actor.handle_worker_done(seen, &h.worker_tx);
        drive_event(&mut h, |e| {
            matches!(e, FlowEvent::RemoteHeadReconciled { .. })
        });
        assert!(matches!(
            h.phase(),
            FlowPhase::Landing(LandState::WaitingPr { expected_head, .. }) if expected_head == bot_descendant
        ));
        assert_eq!(git::head_oid(&work_dir).unwrap(), bot_descendant);

        git::scratch(&bot, &["switch", "-q", "main"]).unwrap();
        fs::write(bot.join("README"), "v3\n").unwrap();
        git::scratch(&bot, &["add", "README"]).unwrap();
        git::scratch(&bot, &["commit", "-q", "-m", "main v3"]).unwrap();
        git::scratch(&bot, &["push", "-q", "origin", "main"]).unwrap();

        let behind = worker_done(
            &h,
            FlowEvent::PrSnapshot {
                snapshot: snapshot_at(bot_descendant.clone(), MergeStateStatus::Behind),
                now_secs: 200,
            },
        );
        h.actor.handle_worker_done(behind, &h.worker_tx);
        assert!(matches!(
            h.phase(),
            FlowPhase::Landing(LandState::Rebasing { .. })
        ));

        let rebase_done = next_operation(&mut h, |e| matches!(e, FlowEvent::RebaseFinished(..)));
        let WorkerReport::Operation(FlowEvent::RebaseFinished(ref outcome)) = rebase_done.report
        else {
            unreachable!("next_operation matched RebaseFinished");
        };
        git::scratch(&bot, &["switch", "-q", "feat"]).unwrap();
        git::scratch(&bot, &["merge", "-q", "--no-edit", "main"]).unwrap();
        git::scratch(&bot, &["push", "-q", "origin", "feat"]).unwrap();
        let bot_same_tree = remote_feat();

        assert!(
            matches!(outcome, RebaseOutcome::Clean { new_head } if *new_head != bot_same_tree),
            "expected clean rebase distinct from bot merge commit, got {outcome:?}"
        );
        h.actor.handle_worker_done(rebase_done, &h.worker_tx);
        drive_event(&mut h, |e| matches!(e, FlowEvent::LeasePushFinished { .. }));
        assert!(
            matches!(
                h.phase(),
                FlowPhase::Landing(LandState::WaitingPr { expected_head, .. }) if expected_head == bot_same_tree
            ),
            "stale rebase push with identical tree adopts remote head, got {:?}",
            h.phase()
        );
        assert_eq!(git::head_oid(&work_dir).unwrap(), bot_same_tree);
        assert_eq!(remote_feat(), bot_same_tree);

        fs::write(bot.join("extra.txt"), "diverged\n").unwrap();
        git::scratch(&bot, &["add", "extra.txt"]).unwrap();
        git::scratch(&bot, &["commit", "-q", "--amend", "-m", "diverged tree"]).unwrap();
        git::scratch(&bot, &["push", "-q", "--force", "origin", "feat"]).unwrap();
        let bot_diverged = remote_feat();
        assert_ne!(bot_diverged, bot_same_tree);

        let diverged = worker_done(
            &h,
            FlowEvent::PrSnapshot {
                snapshot: snapshot_at(bot_diverged.clone(), MergeStateStatus::Clean),
                now_secs: 300,
            },
        );
        h.actor.handle_worker_done(diverged, &h.worker_tx);
        drive_event(&mut h, |e| {
            matches!(e, FlowEvent::RemoteHeadReconciled { .. })
        });
        let FlowPhase::Paused(paused) = h.phase() else {
            panic!("diverged remote head must pause, got {:?}", h.phase());
        };
        assert_eq!(
            paused.reason(),
            lune_domain::flows::PauseReason::PullRequestHeadMismatch
        );
        let detail = paused.detail().unwrap();
        assert!(detail.contains(bot_same_tree.as_str()), "{detail}");
        assert!(detail.contains(bot_diverged.as_str()), "{detail}");
        assert_eq!(git::head_oid(&work_dir).unwrap(), bot_same_tree);
    }

    #[test]
    fn a_remote_that_moves_during_the_rebase_still_stops_the_push() {
        use crate::git;
        use lune_domain::flows::{MergeStateStatus, Mergeable, PrSnapshot, PrState};
        use lune_protocol::github::{Checks, PullPage};

        let peers = git::ScratchPeers::with_feat_behind_main();
        let mut h = harnessed(land_spec());
        let rooted = Rooted {
            dir: peers.work_dir(),
            project: project(1),
            revision: Revision::default(),
        };
        h.actor
            .start_flow(
                wt(1),
                rooted,
                Some(&land_spec().name),
                FlowMode::Unattended,
                FlowHarness::ClaudeCode,
                FlowEntry::PullRequest,
                &ShipReviewSkills::Default,
                None,
                &h.worker_tx,
            )
            .unwrap();
        let next_operation = |h: &mut Harnessed, matches_event: fn(&FlowEvent) -> bool| {
            for _ in 0..8 {
                let done = h.next_worker_done();
                if let WorkerReport::Operation(ref event) = done.report
                    && matches_event(event)
                {
                    return done;
                }
            }
            panic!("expected worker event did not arrive");
        };
        let pushed = next_operation(&mut h, |e| matches!(e, FlowEvent::PushFinished { .. }));
        h.actor.handle_worker_done(pushed, &h.worker_tx);

        let behind = worker_done(
            &h,
            FlowEvent::PrSnapshot {
                snapshot: PrSnapshot {
                    location: location("feat"),
                    url: PullPage::parse("https://github.com/lorenzolfm/lune/pull/90").unwrap(),
                    title: None,
                    state: PrState::Open,
                    head_oid: peers.remote_feat(),
                    base_name: "main".to_owned(),
                    mergeable: Mergeable::Mergeable,
                    merge_state: MergeStateStatus::Behind,
                    checks: Some(Checks {
                        pending: 0,
                        failed: 0,
                        passed: 1,
                    }),
                },
                now_secs: 100,
            },
        );
        let waiting_bot_head = peers.bot_commits("waiting.txt", "pushed in line\n");
        h.actor.handle_worker_done(behind, &h.worker_tx);
        let rebased = next_operation(&mut h, |e| matches!(e, FlowEvent::RebaseFinished(..)));

        let late_bot_head = peers.bot_commits("late.txt", "pushed during the rebase\n");
        assert_ne!(late_bot_head, waiting_bot_head);
        h.actor.handle_worker_done(rebased, &h.worker_tx);
        let refused = next_operation(&mut h, |e| matches!(e, FlowEvent::LeasePushFinished { .. }));
        h.actor.handle_worker_done(refused, &h.worker_tx);

        let FlowPhase::Paused(paused) = h.phase() else {
            panic!("an unseen remote commit must pause, got {:?}", h.phase());
        };
        assert_eq!(paused.reason(), lune_domain::flows::PauseReason::PushFailed);
        let detail = paused.detail().unwrap();
        assert!(detail.contains(late_bot_head.as_str()), "{detail}");
        assert_eq!(peers.remote_feat(), late_bot_head);
    }

    #[test]
    fn step_prompt_text_returns_err_instead_of_panicking_on_invalid_prompts() {
        let limits = StepLimits::of(
            lune_domain::flows::StepTimeout::of(45 * 60).unwrap(),
            lune_domain::flows::StepIdle::of(7 * 60).unwrap(),
        );
        let started = UNIX_EPOCH + Duration::from_secs(1_793_282_592);

        let empty = StepPrompt::Helper("   \n\t ".to_owned())
            .text(FlowHarness::ClaudeCode, limits, None, || started)
            .unwrap_err();
        assert!(empty.contains("empty"), "{empty}");

        let huge = StepPrompt::Helper("x".repeat(lune_domain::flows::STEP_PROMPT_BYTES_MAX + 1))
            .text(FlowHarness::ClaudeCode, limits, None, || started)
            .unwrap_err();
        assert!(huge.contains("exceeds"), "{huge}");

        let nul = StepPrompt::Helper("hi\0there".to_owned())
            .text(FlowHarness::ClaudeCode, limits, None, || started)
            .unwrap_err();
        assert!(nul.contains("NUL"), "{nul}");
    }

    #[test]
    fn unattended_step_prompts_carry_the_flow_s_non_default_limits_and_deadline() {
        fn flag_value(argv: &Argv, flag: &str) -> Option<String> {
            argv.words()
                .windows(2)
                .find(|pair| pair[0] == flag)
                .map(|pair| pair[1].clone())
        }

        fn prompt_of(argv: &Argv) -> String {
            let run_dir = flag_value(argv, "--run-dir").expect("step argv has --run-dir");
            let stamp = flag_value(argv, "--stamp").expect("step argv has --stamp");
            let stamp = StepStamp::parse(&stamp).expect("step argv stamp is valid");
            let path = ops::StepFiles::in_run_dir(Path::new(&run_dir), &stamp, false).prompt;
            fs::read_to_string(path).unwrap()
        }

        fn limits_notice(prompt: &str) -> &str {
            let (_, notice) = prompt
                .rsplit_once("\n\nTime limits ")
                .unwrap_or_else(|| panic!("missing step limits notice: {prompt}"));
            notice
        }

        let mut spec = FlowSpec::default_spec();
        spec.policy.step_timeout = lune_domain::flows::StepTimeout::of(45 * 60).unwrap();
        spec.policy.step_idle = lune_domain::flows::StepIdle::of(7 * 60).unwrap();
        let mut h = harnessed(spec.clone());

        let folder = h.folder_at(Revision::default());
        h.actor
            .start_flow(
                wt(1),
                folder,
                Some(&spec.name),
                FlowMode::Unattended,
                FlowHarness::ClaudeCode,
                FlowEntry::Implement {
                    prompt: "Implement the widget".to_owned(),
                    pr: lune_domain::flows::PrOpening::Draft,
                },
                &ShipReviewSkills::Default,
                None,
                &h.worker_tx,
            )
            .unwrap();
        let implement_view = h.open_the_step();
        let implement_argv = lune_waits::heard("implement step opens", &h.opened_argv);
        let implement_prompt = prompt_of(&implement_argv);
        assert!(
            implement_prompt.contains("Implement the widget"),
            "{implement_prompt}"
        );
        let implement_notice = limits_notice(&implement_prompt);
        assert!(
            implement_notice.contains("wall cap of 45m"),
            "{implement_notice}"
        );
        assert!(
            implement_notice.contains("no output for 7m"),
            "{implement_notice}"
        );
        assert!(implement_notice.contains("deadline "), "{implement_notice}");
        assert!(implement_notice.contains(" UTC)"), "{implement_notice}");
        assert!(!implement_notice.contains("3h"), "{implement_notice}");
        assert!(!implement_notice.contains("20m"), "{implement_notice}");

        h.step_ended(implement_view, TerminalExit::Code(0));
        let _ = h.next_worker_done();
        let checked = worker_done(
            &h,
            FlowEvent::StagePostConditionsChecked(Ok(StageGatePass::Clean)),
        );
        h.actor.handle_worker_done(checked, &h.worker_tx);
        let review_view = h.open_the_step();
        let review_argv = lune_waits::heard("review skill step opens", &h.opened_argv);
        let review_prompt = prompt_of(&review_argv);
        assert!(flag_value(&review_argv, "--followup-file").is_none());
        let review_notice = limits_notice(&review_prompt);
        assert!(review_notice.contains("45m"), "{review_notice}");
        assert!(
            review_notice.contains("no output for 7m"),
            "{review_notice}"
        );
        assert!(review_notice.contains("deadline "), "{review_notice}");
        assert!(review_notice.contains(" UTC)"), "{review_notice}");
        assert!(!review_notice.contains("3h"), "{review_notice}");
        assert!(!review_notice.contains("20m"), "{review_notice}");

        h.capture_a_session(review_view);
        let failure = h.actor.failure_files.get(&wt(1)).cloned().unwrap();
        fs::create_dir_all(failure.parent().unwrap()).unwrap();
        fs::write(
            &failure,
            StepFailure::TimedOut {
                limit_secs: NonZeroU64::new(45 * 60).unwrap(),
            }
            .encoded(),
        )
        .unwrap();
        h.step_ended(review_view, TerminalExit::Code(1));
        let raised = StepLimitsUpdate::of(Some(2 * 3600), Some(13 * 60)).unwrap();
        h.actor.set_flow_limits(wt(1), raised).unwrap();
        h.actor
            .control_flow(wt(1), FlowControl::Resume, &h.worker_tx)
            .unwrap();
        let _continued_view = h.open_the_step();
        let continued_argv = lune_waits::heard("continued step opens", &h.opened_argv);
        let continued_prompt = prompt_of(&continued_argv);
        let continued_notice = limits_notice(&continued_prompt);
        assert!(
            continued_notice.contains("2h left on the wall cap"),
            "{continued_notice}"
        );
        assert!(
            continued_notice.contains("no output for 13m"),
            "{continued_notice}"
        );
        assert!(continued_notice.contains("deadline "), "{continued_notice}");
        assert!(!continued_notice.contains("45m"), "{continued_notice}");
        assert!(!continued_notice.contains("7m"), "{continued_notice}");
        assert!(!continued_notice.contains("3h"), "{continued_notice}");
        assert!(!continued_notice.contains("20m"), "{continued_notice}");

        let non_default = StepLimits::of(
            lune_domain::flows::StepTimeout::of(75 * 60).unwrap(),
            lune_domain::flows::StepIdle::of(9 * 60).unwrap(),
        );
        let started = UNIX_EPOCH + Duration::from_secs(1_793_282_592);
        let pr =
            lune_protocol::github::GitHubPullPage::parse("https://github.com/acme/widget/pull/42")
                .unwrap();
        let head =
            lune_domain::flows::GitOid::parse("1111111111111111111111111111111111111111").unwrap();
        let review_context = lune_domain::flows::ReviewContext::new(pr, head);
        let review_dir = h.folder.path().join("review-run");
        let dir = Dir::parse(&h.dir()).unwrap();

        let illegal =
            ReviewArtifact::new(SkillName::parse("make-illegal-states-unrepresentable").unwrap());
        let audits = vec![(illegal.clone(), AuditOutcome::Pending)];
        let audit_prompt = StepPrompt::ReviewStage {
            dir: dir.clone(),
            review: Box::new((review_context.clone(), review_dir.clone())),
            stage: ReviewStage::Audit(illegal),
            audits: audits.clone(),
        }
        .text(FlowHarness::ClaudeCode, non_default, None, || started)
        .unwrap();
        let triage_prompt = StepPrompt::ReviewStage {
            dir,
            review: Box::new((review_context, review_dir)),
            stage: ReviewStage::Triage,
            audits,
        }
        .text(FlowHarness::ClaudeCode, non_default, None, || started)
        .unwrap();
        let rebase_prompt = StepPrompt::Helper("Resolve rebase conflicts.".to_owned())
            .text(FlowHarness::ClaudeCode, non_default, None, || started)
            .unwrap();
        let fix_checks_prompt = StepPrompt::Helper("Fix failing CI checks.".to_owned())
            .text(FlowHarness::ClaudeCode, non_default, None, || started)
            .unwrap();
        let continue_helper_prompt = StepPrompt::Continue("Continue fixing CI.".to_owned())
            .text(FlowHarness::ClaudeCode, non_default, None, || started)
            .unwrap();

        for prompt in [
            audit_prompt.as_str(),
            triage_prompt.as_str(),
            rebase_prompt.as_str(),
            fix_checks_prompt.as_str(),
            continue_helper_prompt.as_str(),
        ] {
            assert!(prompt.contains(ops::REPORT_BLOCKER_CLAUSE), "{prompt}");
            let notice = limits_notice(prompt);
            assert!(notice.contains("1h15m"), "{notice}");
            assert!(notice.contains("no output for 9m"), "{notice}");
            assert!(notice.contains("2026-10-29 15:18:12 UTC"), "{notice}");
            assert!(!notice.contains("3h"), "{notice}");
            assert!(!notice.contains("20m"), "{notice}");
        }
        assert!(
            limits_notice(continue_helper_prompt.as_str()).contains("1h15m left on the wall cap"),
            "{}",
            continue_helper_prompt.as_str()
        );

        let oversized = StepPrompt::Helper("x".repeat(lune_domain::flows::STEP_PROMPT_BYTES_MAX))
            .text(FlowHarness::ClaudeCode, non_default, None, || started);
        let err = oversized.unwrap_err();
        assert!(err.contains("exceeds"), "{err}");
    }

    #[test]
    fn unattended_step_prompts_distinguish_blockers_from_platform_checks() {
        let scratch = tempfile::tempdir().unwrap();
        let dir = Dir::parse(scratch.path().to_str().unwrap()).unwrap();
        let limits = StepLimits::of(
            lune_domain::flows::StepTimeout::of(45 * 60).unwrap(),
            lune_domain::flows::StepIdle::of(7 * 60).unwrap(),
        );
        let started = UNIX_EPOCH + Duration::from_secs(1_793_282_592);

        let implement = AgentStage::Implement {
            prompt: lune_domain::flows::ImplementPrompt::parse("add feature".to_owned()).unwrap(),
            pr: lune_domain::flows::PrOpening::Draft,
        };
        for harness in FlowHarness::ALL {
            let steps = [
                StepPrompt::ShipStage {
                    dir: dir.clone(),
                    stage: implement.clone(),
                    pr_url: None,
                },
                StepPrompt::ShipStage {
                    dir: dir.clone(),
                    stage: AgentStage::ReviewSkill(ReviewSkills::single(
                        SkillName::parse("tigerstyle").unwrap(),
                    )),
                    pr_url: None,
                },
                StepPrompt::Helper("resolve rebase conflicts".to_owned()),
                StepPrompt::Helper("fix failing checks".to_owned()),
                StepPrompt::Continue("continue work".to_owned()),
            ];
            for step in steps {
                let prompt = step.text(harness, limits, None, || started).unwrap();
                for instruction in [
                    "lune flow report",
                    "prevents you from completing this step's work",
                    "runs in CI",
                    "mention it in your final message",
                ] {
                    assert!(prompt.as_str().contains(instruction), "{}", prompt.as_str());
                }
            }
        }

        let interactive =
            ops::interactive_stage_argv(&dir, FlowHarness::ClaudeCode, &implement, None, None)
                .unwrap();
        assert!(
            !interactive
                .words()
                .iter()
                .any(|word| word.contains("lune flow report")),
            "interactive stages do not include the unattended report instruction: {:?}",
            interactive.words()
        );
    }

    #[test]
    fn report_flow_step_records_report_file_pauses_on_exit_and_cleans_up_on_retry() {
        let spec = FlowSpec::default_spec();
        let mut h = harnessed(spec.clone());
        h.start(&spec, FlowMode::Unattended);
        let step_view = h.open_the_step();
        let (report_path, stamp) = h
            .actor
            .step_files
            .get(&wt(1))
            .map(|run| (run.files.report_file.clone(), run.stamp.clone()))
            .unwrap();
        assert!(!report_path.exists());

        let stale_stamp = store::step_stamp(std::process::id(), wt(1), 999);
        assert!(
            h.actor
                .report_flow_step(
                    wt(1),
                    &StepSaid::parse("stale step report").unwrap(),
                    &stale_stamp,
                )
                .is_err(),
            "a report from a stale step stamp must be refused"
        );
        assert!(!report_path.exists());

        h.actor.persist_blocked = true;
        assert!(
            h.actor
                .report_flow_step(
                    wt(1),
                    &StepSaid::parse("blocked while unreadable").unwrap(),
                    &stamp,
                )
                .is_err(),
            "reporting while persistence is blocked must fail and revert"
        );
        assert!(!report_path.exists());
        assert!(
            h.actor.registry.summary(wt(1)).unwrap().detail.is_none(),
            "failed persistence must revert the in-memory report"
        );
        h.actor.persist_blocked = false;

        let reason = StepSaid::parse("gh login expired").unwrap();
        let response = h.actor.report_flow_step(wt(1), &reason, &stamp).unwrap();
        assert_eq!(response.step_name, "review");
        assert_eq!(response.reason, "gh login expired");
        assert_eq!(
            response.flow.as_ref().and_then(|f| f.detail.as_deref()),
            Some("review reported: gh login expired")
        );
        assert_eq!(
            store::read_step_report(&report_path).unwrap(),
            Some(lune_domain::flows::StepReport::new(reason.clone()))
        );
        assert!(
            h.actor.report_flow_step(wt(1), &reason, &stamp).is_ok(),
            "repeating the exact same report is idempotent"
        );
        assert!(
            h.actor
                .report_flow_step(
                    wt(1),
                    &StepSaid::parse("conflicting second report").unwrap(),
                    &stamp,
                )
                .is_err(),
            "a conflicting second report on the same step must be refused"
        );

        h.step_ended(step_view, TerminalExit::Code(0));
        let FlowPhase::Paused(paused) = h.phase() else {
            panic!("expected paused flow, got {:?}", h.phase());
        };
        assert_eq!(paused.reason(), lune_domain::flows::PauseReason::StepFailed);
        assert_eq!(paused.detail(), Some("review reported: gh login expired"));

        h.actor
            .control_flow(wt(1), FlowControl::RetryStep, &h.worker_tx)
            .unwrap();
        assert!(
            !report_path.exists(),
            "retrying the step removes the prior step's report file"
        );
    }

    #[test]
    fn report_flow_step_reverts_when_report_file_cannot_be_written() {
        let spec = FlowSpec::default_spec();
        let mut h = harnessed(spec.clone());
        h.start(&spec, FlowMode::Unattended);
        let _step_view = h.open_the_step();
        let (report_path, stamp) = h
            .actor
            .step_files
            .get(&wt(1))
            .map(|run| (run.files.report_file.clone(), run.stamp.clone()))
            .unwrap();
        fs::create_dir_all(&report_path).unwrap();

        let err = h
            .actor
            .report_flow_step(wt(1), &StepSaid::parse("gh login expired").unwrap(), &stamp)
            .unwrap_err();
        assert!(err.contains("step report file not written"), "{err}");
        assert!(
            h.actor.registry.summary(wt(1)).unwrap().detail.is_none(),
            "failed report file write must revert in-memory report"
        );
        let persisted = h.actor.store.load().unwrap();
        assert!(
            persisted.summary(wt(1)).unwrap().detail.is_none(),
            "failed report file write must revert flows.json too"
        );
        fs::remove_dir(&report_path).unwrap();
    }

    #[test]
    fn report_flow_step_reverts_without_stale_warning_when_store_save_fails_clean() {
        let spec = FlowSpec::default_spec();
        let mut h = harnessed(spec.clone());
        h.start(&spec, FlowMode::Unattended);
        let _step_view = h.open_the_step();
        h.actor.flush_dirty();
        let (report_path, stamp) = h
            .actor
            .step_files
            .get(&wt(1))
            .map(|run| (run.files.report_file.clone(), run.stamp.clone()))
            .unwrap();
        assert!(!h.actor.dirty);
        assert!(h.actor.persist_failure.is_none());
        assert!(h.actor.warnings().iter().all(|w| !w.contains("not saved")));

        let blocker = h.folder.path().join(store::FILE);
        fs::remove_file(&blocker).unwrap();
        fs::create_dir_all(blocker.join("in-the-way")).unwrap();

        let err = h
            .actor
            .report_flow_step(wt(1), &StepSaid::parse("gh login expired").unwrap(), &stamp)
            .unwrap_err();
        assert!(err.contains("flows state not saved"), "{err}");
        assert!(!h.actor.dirty, "reverted report leaves no unsaved state");
        assert!(h.actor.persist_failure.is_none());
        assert!(
            h.actor.warnings().iter().all(|w| !w.contains("not saved")),
            "reverted report does not stick a stale save warning: {:?}",
            h.actor.warnings()
        );
        assert!(!report_path.exists());
        assert!(
            h.actor.registry.summary(wt(1)).unwrap().detail.is_none(),
            "failed store save must revert in-memory report"
        );
    }

    #[test]
    fn report_flow_step_reverts_and_preserves_dirty_state_when_store_save_fails_dirty() {
        let spec = FlowSpec::default_spec();
        let mut h = harnessed(spec.clone());
        h.start(&spec, FlowMode::Unattended);
        let _step_view = h.open_the_step();
        let (report_path, stamp) = h
            .actor
            .step_files
            .get(&wt(1))
            .map(|run| (run.files.report_file.clone(), run.stamp.clone()))
            .unwrap();
        h.actor.dirty = true;

        let blocker = h.folder.path().join(store::FILE);
        fs::remove_file(&blocker).unwrap();
        fs::create_dir_all(blocker.join("in-the-way")).unwrap();

        let err = h
            .actor
            .report_flow_step(wt(1), &StepSaid::parse("gh login expired").unwrap(), &stamp)
            .unwrap_err();
        assert!(err.contains("flows state not saved"), "{err}");
        assert!(
            h.actor.dirty,
            "failed report save must preserve prior dirty state"
        );
        let first_failure = h
            .actor
            .persist_failure
            .clone()
            .expect("dirty save failure must record persist_failure");
        assert!(
            h.actor
                .warnings()
                .iter()
                .any(|w| w.contains("flows state not saved:")),
            "dirty save failure must surface a persistence warning: {:?}",
            h.actor.warnings()
        );
        assert!(!report_path.exists());
        assert!(
            h.actor.registry.summary(wt(1)).unwrap().detail.is_none(),
            "failed store save must revert in-memory report"
        );

        let repeat_err = h
            .actor
            .report_flow_step(wt(1), &StepSaid::parse("gh login expired").unwrap(), &stamp)
            .unwrap_err();
        assert!(repeat_err.contains("flows state not saved"), "{repeat_err}");
        assert!(h.actor.dirty);
        assert_eq!(h.actor.persist_failure.as_ref(), Some(&first_failure));
    }

    #[test]
    fn github_rate_limit_keeps_flow_in_current_step_and_shows_waiting_for_github() {
        let spec = FlowSpec::default_spec();
        let mut h = harnessed(spec.clone());
        h.start(&spec, FlowMode::Unattended);
        let step_view = h.open_the_step();
        h.step_ended(step_view, TerminalExit::Code(0));
        assert!(matches!(h.phase(), FlowPhase::CheckingStage(_)));
        let generation = h.actor.current_generation(wt(1));
        let slot = try_acquire_worker(&h.actor.workers_active).unwrap();
        let hit = github::RateLimitHit {
            resource: github::Resource::GraphQl,
            retry_after: Duration::from_secs(45),
            reset_secs: Some(unix_now_secs() + 1800),
            caller: "flows::check_stage_post_conditions".to_owned(),
            why: "GraphQL: API rate limit already exceeded for user ID 38786333.".to_owned(),
        };
        h.actor.handle_worker_done(
            WorkerDone {
                worktree: wt(1),
                generation,
                report: WorkerReport::GitHubRateLimited {
                    effect: RetryableGitHub::CheckStagePostConditions {
                        require_open_pr: true,
                    },
                    hit,
                },
                slot: Some(slot),
            },
            &h.worker_tx,
        );

        assert!(
            matches!(h.phase(), FlowPhase::CheckingStage(_)),
            "rate limit must never move flow to Paused/StepFailed, got {:?}",
            h.phase()
        );
        let wait_secs_shown = h.actor.github_waits[&wt(1)]
            .retry_at_secs
            .saturating_sub(unix_now_secs());
        assert!(
            wait_secs_shown <= 46,
            "retry_at_secs must track actual retry_after (~45s), not distant primary reset_secs: {wait_secs_shown}"
        );
        h.actor.handle_worker_done(
            WorkerDone {
                worktree: wt(1),
                generation,
                report: WorkerReport::PrPoll(None),
                slot: None,
            },
            &h.worker_tx,
        );
        assert!(
            h.actor.github_waits.contains_key(&wt(1)),
            "PrPoll(None) must not drop a pending non-poll GitHub retry"
        );
        let summaries = h.actor.summaries();
        let summary = &summaries[&wt(1)];
        assert_eq!(summary.status, FlowStatus::Running);
        assert!(
            summary.badge.ends_with("waiting for GitHub"),
            "unexpected badge: {}",
            summary.badge
        );
        assert!(
            summary
                .detail
                .as_deref()
                .is_some_and(|text| text.contains("waiting for GitHub")),
            "unexpected detail: {:?}",
            summary.detail
        );

        let (tx, rx) = oneshot::channel();
        h.actor
            .handle_command(Command::List { answer: tx }, &h.worker_tx);
        let listed = rx.blocking_recv().unwrap();
        assert!(
            listed.github_budget.is_some(),
            "ListFlowsResponse must expose GitHub budget visibility"
        );
        assert!(
            listed.flows[0].badge.ends_with("waiting for GitHub"),
            "listed flow must show waiting for GitHub"
        );
        let switched = h
            .actor
            .applied_switch(wt(1), FlowHarness::Codex, FlowControl::Resume, &h.worker_tx)
            .unwrap()
            .unwrap();
        assert!(
            switched.badge.ends_with("waiting for GitHub"),
            "switched flow summary must stay decorated: {}",
            switched.badge
        );

        h.actor
            .github_waits
            .change()
            .get_mut(&wt(1))
            .unwrap()
            .retry_at = Instant::now().checked_sub(Duration::from_secs(1)).unwrap();
        h.actor.sweep(&h.worker_tx);
        assert!(
            !h.actor.github_waits.contains_key(&wt(1)),
            "expired GitHub wait must be cleared and retried on sweep"
        );
        assert!(matches!(h.phase(), FlowPhase::CheckingStage(_)));
    }

    #[test]
    fn rider_abort_bumps_leader_generation_and_admitting_into_waiting_push_marks_dirty() {
        use lune_domain::flows::{
            BatchStackOutcome, FlowSlots, LandState, MergeStateStatus, Mergeable, PrSnapshot,
            PrState,
        };
        use lune_protocol::github::Checks;

        let spec = land_spec();
        let mut h = harnessed(spec.clone());
        let dir_str = h.dir();
        h.known(
            BTreeMap::from([
                (wt(1), dir_str.clone()),
                (wt(2), dir_str.clone()),
                (wt(3), dir_str),
            ]),
            revision(1),
        );

        h.actor
            .registry
            .change()
            .set_slots(FlowSlots::of(1, 1).unwrap());
        let _ = h
            .actor
            .registry
            .change()
            .start_at(
                wt(1),
                spec.clone(),
                FlowMode::Unattended,
                FlowHarness::ClaudeCode,
                FlowEntry::PullRequest,
                1000,
            )
            .unwrap();
        let _ = h
            .actor
            .registry
            .change()
            .start_at(
                wt(2),
                spec,
                FlowMode::Unattended,
                FlowHarness::ClaudeCode,
                FlowEntry::PullRequest,
                1001,
            )
            .unwrap();
        assert!(h.actor.registry.get(wt(2)).unwrap().is_queued());
        h.actor
            .registry
            .change()
            .set_slots(FlowSlots::of(4, 4).unwrap());
        h.actor.dirty = false;
        h.actor.admit_queued(&h.worker_tx);
        assert!(h.actor.registry.get(wt(2)).unwrap().phase().awaits_push());
        assert!(
            h.actor.dirty,
            "admitting a queued flow into WaitingPush must mark state dirty for persistence"
        );

        let pr_url = |id: u64| {
            PullPage::parse(&format!("https://github.com/acme/widget/pull/{id}")).unwrap()
        };
        let oid = |ch: char| GitOid::parse(&ch.to_string().repeat(40)).unwrap();
        let snap = |id: u64, head: GitOid| PrSnapshot {
            location: location("feat"),
            url: pr_url(id),
            title: None,
            state: PrState::Open,
            head_oid: head,
            base_name: "main".to_owned(),
            mergeable: Mergeable::Mergeable,
            merge_state: MergeStateStatus::Behind,
            checks: Some(Checks {
                pending: 0,
                failed: 0,
                passed: 2,
            }),
        };
        let _ = h.actor.registry.change().handle(
            wt(1),
            FlowEvent::PushFinished {
                result: Ok(pushed(oid('a'))),
                now_secs: 1010,
            },
            1010,
        );
        let stack_effects = h.actor.registry.change().handle(
            wt(1),
            FlowEvent::PrSnapshot {
                snapshot: snap(1, oid('a')),
                now_secs: 1020,
            },
            1020,
        );
        assert!(matches!(
            stack_effects.as_slice(),
            [FlowEffect::StackBatch { worktree, .. }] if *worktree == wt(1)
        ));
        let checkout = |id| lune_domain::flows::LandingCheckout {
            location: location(&format!("feat-{id}")),
            head: oid('a'),
        };
        let stale_gen = h.actor.current_generation(wt(1));
        assert!(matches!(
            h.actor.registry.get(wt(1)).unwrap().phase(),
            FlowPhase::Landing(LandState::StackingBatch { .. })
        ));
        assert!(h.actor.registry.get(wt(2)).unwrap().phase().is_in_batch());

        let outcome = h
            .actor
            .applied_control(wt(2), FlowControl::Abort, None, &h.worker_tx);
        assert!(matches!(outcome, ControlOutcome::Done(result) if result.is_ok()));
        let bumped_gen = h.actor.generation(wt(1)).unwrap();
        assert!(
            bumped_gen > stale_gen,
            "aborting rider must bump leader generation ({bumped_gen} > {stale_gen})"
        );
        assert!(matches!(
            h.actor.registry.get(wt(1)).unwrap().phase(),
            FlowPhase::Landing(LandState::Rebasing { .. })
        ));

        h.actor.handle_worker_done(
            WorkerDone {
                worktree: wt(1),
                generation: stale_gen,
                report: WorkerReport::Operation(FlowEvent::BatchStacked {
                    outcome: BatchStackOutcome::Stacked {
                        leader_checkout: checkout(1),
                        stack_head: oid('e'),
                        included: vec![(
                            StackedMember {
                                worktree: wt(2),
                                pr: pr_url(2),
                            },
                            checkout(2),
                        )],
                        excluded: Vec::new(),
                    },
                    now_secs: 1030,
                }),
                slot: None,
            },
            &h.worker_tx,
        );
        assert!(
            matches!(
                h.actor.registry.get(wt(1)).unwrap().phase(),
                FlowPhase::Landing(LandState::Rebasing { .. })
            ),
            "stale BatchStacked must not move leader out of solo Rebasing"
        );
        assert_eq!(
            h.actor.registry.get(wt(1)).unwrap().batch_pushed_head(),
            Some(&oid('e')),
            "abandoned BatchStacked that already pushed must record stack_head so solo push can replace it"
        );

        h.actor.handle_worker_done(
            WorkerDone {
                worktree: wt(1),
                generation: bumped_gen,
                report: WorkerReport::Operation(FlowEvent::RebaseFinished(
                    lune_domain::flows::RebaseOutcome::Diverged {
                        local_head: oid('a'),
                        remote_head: oid('e'),
                    },
                )),
                slot: None,
            },
            &h.worker_tx,
        );
        assert!(
            matches!(
                h.actor.registry.get(wt(1)).unwrap().phase(),
                FlowPhase::Landing(LandState::Rebasing { .. })
            ),
            "a rebase that met the abandoned stack must run again, not pause"
        );

        h.actor.handle_worker_done(
            WorkerDone {
                worktree: wt(1),
                generation: bumped_gen,
                report: WorkerReport::Operation(FlowEvent::RebaseFinished(
                    lune_domain::flows::RebaseOutcome::Clean { new_head: oid('f') },
                )),
                slot: None,
            },
            &h.worker_tx,
        );
        h.actor.handle_worker_done(
            WorkerDone {
                worktree: wt(1),
                generation: bumped_gen,
                report: WorkerReport::Operation(FlowEvent::LeasePushFinished {
                    result: Ok(pushed(oid('f'))),
                    now_secs: 1040,
                }),
                slot: None,
            },
            &h.worker_tx,
        );
        assert_eq!(
            h.actor.registry.get(wt(1)).unwrap().batch_pushed_head(),
            None
        );
        h.actor.handle_worker_done(
            WorkerDone {
                worktree: wt(1),
                generation: stale_gen,
                report: WorkerReport::Operation(FlowEvent::BatchStacked {
                    outcome: BatchStackOutcome::Stacked {
                        leader_checkout: checkout(1),
                        stack_head: oid('d'),
                        included: vec![(
                            StackedMember {
                                worktree: wt(2),
                                pr: pr_url(2),
                            },
                            checkout(2),
                        )],
                        excluded: Vec::new(),
                    },
                    now_secs: 1050,
                }),
                slot: None,
            },
            &h.worker_tx,
        );
        assert_eq!(
            h.actor.registry.get(wt(1)).unwrap().batch_pushed_head(),
            None,
            "stale BatchStacked older than a completed solo push must not overwrite batch_pushed_head"
        );
    }

    #[test]
    fn network_wait_keeps_step_active_retries_without_rerunning_agent_and_survives_restart() {
        let spec = FlowSpec::default_spec();
        let mut h = harnessed(spec.clone());
        let folder = h.folder_at(Revision::default());
        h.actor
            .start_flow(
                wt(1),
                folder,
                Some(&spec.name),
                FlowMode::Unattended,
                FlowHarness::ClaudeCode,
                FlowEntry::Implement {
                    prompt: "fix it".to_owned(),
                    pr: lune_domain::flows::PrOpening::Draft,
                },
                &ShipReviewSkills::Default,
                None,
                &h.worker_tx,
            )
            .unwrap();
        let step_view = h.open_the_step();
        assert_eq!(h.actor.steps_opened_count, 1);

        h.step_ended(step_view, TerminalExit::Code(0));
        assert!(matches!(h.phase(), FlowPhase::CheckingStage(_)));
        let generation = h.actor.current_generation(wt(1));

        let t0 = unix_now_secs() + 1000;
        let slot = try_acquire_worker(&h.actor.workers_active).unwrap();
        h.actor.handle_worker_done_at(
            WorkerDone {
                worktree: wt(1),
                generation,
                report: WorkerReport::Operation(FlowEvent::StagePostConditionsChecked(Err(
                    lune_domain::flows::StageGateFailure::Failed(
                        "gh pr view in /repo/feat: it did not answer in time".to_owned(),
                    ),
                ))),
                slot: Some(slot),
            },
            t0,
            &h.worker_tx,
        );

        assert!(matches!(h.phase(), FlowPhase::CheckingStage(_)));
        assert_eq!(h.actor.steps_opened_count, 1);
        let summary = &h.actor.summaries_at(t0 + 2)[&wt(1)];
        assert_eq!(summary.status, FlowStatus::Running);
        assert_eq!(summary.badge, "1/3 waiting for network");
        assert!(
            summary
                .detail
                .as_deref()
                .is_some_and(|text| text.contains("waiting for network (retry in 3s)")),
            "{:?}",
            summary.detail
        );

        h.actor.flush_dirty();
        let mut reloaded = h.actor.store.load().unwrap();
        let restart_effects = reloaded.on_daemon_restarted();
        assert_eq!(restart_effects, []);
        let restarted_run = reloaded.get(wt(1)).unwrap();
        assert!(matches!(restarted_run.phase(), FlowPhase::CheckingStage(_)));
        assert_eq!(
            restarted_run.network_wait().unwrap().retry_at_secs(),
            t0 + 5
        );

        let dir_str = h.dir();
        let (core_tx, _core_rx) = mpsc::sync_channel(16);
        let (layouts_tx, _layouts_rx) = mpsc::sync_channel(16);
        let (wake_tx, _wake_rx) = mpsc::sync_channel(16);
        let (worker_tx, _worker_rx) = mpsc::sync_channel(16);
        let mut restarted_config = LoadedFlows::default();
        restarted_config.specs.insert(spec.name.clone(), Ok(spec));
        let mut restarted_actor = Actor::new(
            reloaded,
            FlowStore::at(h.folder.path()),
            StampedConfig {
                loaded: restarted_config,
                stamp: None,
            },
            core_tx,
            layouts_tx,
            wake_tx,
        );
        restarted_actor.config_path = Some(h.folder.path().join("config.toml"));
        let now = Instant::now();
        restarted_actor.sweep_at(now, t0 + 5, &worker_tx);
        assert!(
            !restarted_actor.network_retry_in_flight.contains_key(&wt(1)),
            "restarted actor must wait until worktrees are known before dispatching"
        );
        restarted_actor.handle_command(
            Command::WorktreesKnown {
                dirs: BTreeMap::from([(
                    wt(1),
                    layouts::Home {
                        project: project(1),
                        dir: Dir::parse(&dir_str).unwrap(),
                        project_name: "lune".to_owned(),
                    },
                )]),
                revision: revision(2),
            },
            &worker_tx,
        );
        assert!(
            !restarted_actor.network_retry_in_flight.contains_key(&wt(1)),
            "restarted actor keeps waiting while retry_at_secs is still ahead"
        );
        let restarted_summary = &restarted_actor.summaries_at(t0 + 2)[&wt(1)];
        assert_eq!(restarted_summary.status, FlowStatus::Running);
        assert_eq!(restarted_summary.badge, "1/3 waiting for network");

        restarted_actor.sweep_at(now, t0 + 4, &worker_tx);
        assert!(!restarted_actor.network_retry_in_flight.contains_key(&wt(1)));

        restarted_actor.sweep_at(now, t0 + 5, &worker_tx);
        assert!(restarted_actor.network_retry_in_flight.contains_key(&wt(1)));
        assert_eq!(restarted_actor.steps_opened_count, 0);

        let retry_gen = restarted_actor.current_generation(wt(1));
        restarted_actor.handle_worker_done_at(
            WorkerDone {
                worktree: wt(1),
                generation: retry_gen,
                report: WorkerReport::Operation(FlowEvent::StagePostConditionsChecked(Ok(
                    StageGatePass::Clean,
                ))),
                slot: None,
            },
            t0 + 6,
            &worker_tx,
        );
        assert!(!restarted_actor.network_retry_in_flight.contains_key(&wt(1)));
        assert_eq!(
            restarted_actor.registry.get(wt(1)).unwrap().network_wait(),
            None
        );
        assert_eq!(
            restarted_actor
                .registry
                .get(wt(1))
                .unwrap()
                .current_stage()
                .label
                .as_str(),
            "review"
        );
    }

    #[test]
    fn github_rate_limit_during_network_wait_retries_once_without_spawning_duplicate_worker() {
        let spec = FlowSpec::default_spec();
        let mut h = harnessed(spec.clone());
        let folder = h.folder_at(Revision::default());
        h.actor
            .start_flow(
                wt(1),
                folder,
                Some(&spec.name),
                FlowMode::Unattended,
                FlowHarness::ClaudeCode,
                FlowEntry::Implement {
                    prompt: "fix it".to_owned(),
                    pr: lune_domain::flows::PrOpening::Draft,
                },
                &ShipReviewSkills::Default,
                None,
                &h.worker_tx,
            )
            .unwrap();
        let step_view = h.open_the_step();
        h.step_ended(step_view, TerminalExit::Code(0));
        let initial = lune_waits::heard("initial check worker finishes", &h.worker_rx);
        drop(initial);
        let generation = h.actor.current_generation(wt(1));
        let t0 = unix_now_secs() + 1000;
        let slot = try_acquire_worker(&h.actor.workers_active).unwrap();
        h.actor.handle_worker_done_at(
            WorkerDone {
                worktree: wt(1),
                generation,
                report: WorkerReport::Operation(FlowEvent::StagePostConditionsChecked(Err(
                    lune_domain::flows::StageGateFailure::Failed(
                        "gh pr view in /repo/feat: it did not answer in time".to_owned(),
                    ),
                ))),
                slot: Some(slot),
            },
            t0,
            &h.worker_tx,
        );
        assert!(
            h.actor
                .registry
                .get(wt(1))
                .unwrap()
                .is_waiting_for_network()
        );

        let hit = github::RateLimitHit {
            resource: github::Resource::GraphQl,
            retry_after: Duration::from_secs(30),
            reset_secs: Some(t0 + 1800),
            caller: "flows::check_stage_post_conditions".to_owned(),
            why: "GraphQL: API rate limit already exceeded for user ID 1.".to_owned(),
        };
        let slot = try_acquire_worker(&h.actor.workers_active).unwrap();
        h.actor.handle_worker_done_at(
            WorkerDone {
                worktree: wt(1),
                generation,
                report: WorkerReport::GitHubRateLimited {
                    effect: RetryableGitHub::CheckStagePostConditions {
                        require_open_pr: true,
                    },
                    hit,
                },
                slot: Some(slot),
            },
            t0 + 5,
            &h.worker_tx,
        );
        assert!(h.actor.github_waits.contains_key(&wt(1)));
        assert!(!h.actor.network_retry_in_flight.contains_key(&wt(1)));

        let mut held_slots = Vec::new();
        while h.actor.workers_active.load(Ordering::Acquire) + 1 < WORKERS_MAX {
            held_slots.push(try_acquire_worker(&h.actor.workers_active).unwrap());
        }
        assert_eq!(
            h.actor.workers_active.load(Ordering::Acquire),
            WORKERS_MAX - 1
        );

        let (sweep_tx, sweep_rx) = mpsc::sync_channel(4);
        let now = Instant::now();
        h.actor
            .github_waits
            .change()
            .get_mut(&wt(1))
            .unwrap()
            .retry_at = now;
        h.actor.sweep_at(now, t0 + 35, &sweep_tx);

        assert!(
            !h.actor.github_waits.contains_key(&wt(1)),
            "due github wait must be dispatched"
        );
        assert!(
            h.actor.network_retry_in_flight.contains_key(&wt(1)),
            "github retry while in network wait must mark network_retry_in_flight"
        );
        assert!(
            matches!(h.phase(), FlowPhase::CheckingStage(_)),
            "must not spawn a second duplicate worker that hits worker limit and pauses: {:?}",
            h.phase()
        );
        let retried = lune_waits::heard("single retried worker finishes", &sweep_rx);
        drop(retried);
        assert!(
            sweep_rx.try_recv().is_err(),
            "sweep must spawn only one retry worker"
        );
        drop(held_slots);
    }

    #[test]
    fn sweep_offloads_selector_checks_and_drops_stale_or_non_waiting_replies() {
        let spec = land_spec();
        let mut h = harnessed(spec.clone());
        let dir_str = h.dir();
        let count = 13u64;
        let dirs: BTreeMap<WorktreeId, String> =
            (1..=count).map(|id| (wt(id), dir_str.clone())).collect();
        h.known(dirs, revision(1));
        h.actor
            .registry
            .change()
            .set_slots(FlowSlots::of(32, 32).unwrap());

        let oid = |ch: char| GitOid::parse(&ch.to_string().repeat(40)).unwrap();
        let t0 = unix_now_secs();
        for id in 1..=count {
            let _ = h
                .actor
                .registry
                .change()
                .start_at(
                    wt(id),
                    spec.clone(),
                    FlowMode::Unattended,
                    FlowHarness::ClaudeCode,
                    FlowEntry::PullRequest,
                    t0 + id,
                )
                .unwrap();
            let _ = h.actor.registry.change().handle(
                wt(id),
                FlowEvent::PushFinished {
                    result: Ok(pushed(oid('a'))),
                    now_secs: t0 + id,
                },
                t0 + id,
            );
        }
        assert!(!h.actor.registry.awaits_turn_behind_another(wt(1)));
        for id in 2..=count {
            assert!(
                h.actor.registry.awaits_turn_behind_another(wt(id)),
                "wt({id}) should await its turn behind wt(1)"
            );
        }

        let now = Instant::now();
        h.actor.last_pr_poll.insert(wt(1), now);
        let held_slots: Vec<_> = (0..WORKERS_MAX)
            .map(|_| try_acquire_worker(&h.actor.workers_active).unwrap())
            .collect();
        h.actor.sweep_at(now, t0 + 100, &h.worker_tx);
        assert!(
            h.actor.selector_check_in_flight.is_empty(),
            "exhausted WORKERS_MAX must leave selector_check_in_flight empty for next sweep"
        );
        drop(held_slots);
        h.actor.sweep_at(now, t0 + 100, &h.worker_tx);

        assert!(!h.actor.selector_check_in_flight.contains_key(&wt(1)));
        for id in 2..=count {
            assert!(
                h.actor.selector_check_in_flight.contains_key(&wt(id)),
                "wt({id}) selector check should be tracked in flight immediately after sweep"
            );
        }

        h.actor.sweep_at(now, t0 + 101, &h.worker_tx);

        let mut received = Vec::new();
        let patience = lune_waits::Patience::begun();
        for _ in 2..=count {
            let done = patience.heard("selector check worker replies", &h.worker_rx);
            assert!(matches!(done.report, WorkerReport::SelectorCheck { .. }));
            received.push(done);
        }
        assert!(
            h.worker_rx.try_recv().is_err(),
            "second sweep must not spawn duplicate selector checks while in flight"
        );
        for done in received {
            h.actor.handle_worker_done_at(done, t0 + 102, &h.worker_tx);
        }
        assert!(h.actor.selector_check_in_flight.is_empty());

        let wt2_gen = h.actor.current_generation(wt(2));
        let hit = github::RateLimitHit {
            resource: github::Resource::GraphQl,
            retry_after: Duration::from_secs(60),
            reset_secs: Some(t0 + 2000),
            caller: "flows::poll_pr".to_owned(),
            why: "rate limited".to_owned(),
        };
        h.actor.github_waits.change().insert(
            wt(2),
            PendingGitHubRetry {
                generation: wt2_gen,
                retry_at: now + Duration::from_secs(60),
                retry_at_secs: t0 + 160,
                why: hit.why.clone(),
                effect: RetryableGitHub::PollPr,
            },
        );
        h.actor.selector_check_in_flight.insert(wt(2), wt2_gen);
        h.actor.handle_worker_done_at(
            WorkerDone {
                worktree: wt(2),
                generation: wt2_gen,
                report: WorkerReport::SelectorCheck {
                    dir: Dir::parse(&dir_str).unwrap(),
                    result: Ok(None),
                },
                slot: None,
            },
            t0 + 103,
            &h.worker_tx,
        );
        assert!(
            !h.actor.selector_check_in_flight.contains_key(&wt(2)),
            "matching generation SelectorCheck(None) clears in-flight tracking"
        );
        assert!(
            h.actor.github_waits.contains_key(&wt(2)),
            "SelectorCheck(None) must not clear github_waits"
        );
        h.actor.github_waits.change().remove(&wt(2));

        let stale_gen = h.actor.current_generation(wt(2));
        h.actor.selector_check_in_flight.insert(wt(2), stale_gen);
        let fresh_gen = h.actor.bump_generation(wt(2));
        assert!(!h.actor.selector_check_in_flight.contains_key(&wt(2)));
        h.actor.handle_worker_done_at(
            WorkerDone {
                worktree: wt(2),
                generation: stale_gen,
                report: WorkerReport::SelectorCheck {
                    dir: Dir::parse(&dir_str).unwrap(),
                    result: Ok(Some(github::LocalWorktreeIssue::Detached)),
                },
                slot: None,
            },
            t0 + 104,
            &h.worker_tx,
        );
        assert!(
            !matches!(
                h.actor.registry.get(wt(2)).unwrap().phase(),
                FlowPhase::Paused(_)
            ),
            "stale generation selector failure must be dropped"
        );

        let wt1_gen = h.actor.current_generation(wt(1));
        h.actor.selector_check_in_flight.insert(wt(1), wt1_gen);
        h.actor.handle_worker_done_at(
            WorkerDone {
                worktree: wt(1),
                generation: wt1_gen,
                report: WorkerReport::SelectorCheck {
                    dir: Dir::parse(&dir_str).unwrap(),
                    result: Ok(Some(github::LocalWorktreeIssue::Detached)),
                },
                slot: None,
            },
            t0 + 105,
            &h.worker_tx,
        );
        assert!(
            !matches!(
                h.actor.registry.get(wt(1)).unwrap().phase(),
                FlowPhase::Paused(_)
            ),
            "selector failure for a flow no longer waiting in line must be ignored"
        );

        h.actor.selector_check_in_flight.insert(wt(2), fresh_gen);
        h.actor.handle_worker_done_at(
            WorkerDone {
                worktree: wt(2),
                generation: fresh_gen,
                report: WorkerReport::SelectorCheck {
                    dir: Dir::parse("/previous/checkout").unwrap(),
                    result: Ok(Some(github::LocalWorktreeIssue::Detached)),
                },
                slot: None,
            },
            t0 + 105,
            &h.worker_tx,
        );
        assert!(h.actor.registry.awaits_turn_behind_another(wt(2)));
        assert!(!h.actor.selector_check_in_flight.contains_key(&wt(2)));

        h.actor.selector_check_in_flight.insert(wt(2), fresh_gen);
        h.actor.handle_worker_done_at(
            WorkerDone {
                worktree: wt(2),
                generation: fresh_gen,
                report: WorkerReport::SelectorCheck {
                    dir: Dir::parse(&dir_str).unwrap(),
                    result: Ok(Some(github::LocalWorktreeIssue::Detached)),
                },
                slot: None,
            },
            t0 + 106,
            &h.worker_tx,
        );
        assert!(!h.actor.selector_check_in_flight.contains_key(&wt(2)));
        assert!(matches!(
            h.actor.registry.get(wt(2)).unwrap().phase(),
            FlowPhase::Paused(_)
        ));
    }

    #[test]
    fn poll_jobs_batch_only_worktrees_with_a_shared_repository() {
        let shared = tempfile::tempdir().unwrap();
        let other = tempfile::tempdir().unwrap();
        for (folder, origin) in [
            (&shared, "https://github.com/example/sweep-shared.git"),
            (&other, "https://github.com/example/sweep-other.git"),
        ] {
            crate::git::scratch(folder.path(), &["init", "-q", "-b", "main"]).unwrap();
            crate::git::scratch(folder.path(), &["remote", "add", "origin", origin]).unwrap();
        }
        let task = |id, folder: &tempfile::TempDir| BatchPollTask {
            worktree: wt(id),
            generation: NonZeroU64::new(id).unwrap(),
            dir: Dir::parse(folder.path().to_str().unwrap()).unwrap(),
            max_age: Duration::from_secs(id),
        };
        let jobs = pr_poll_jobs(vec![task(1, &shared), task(2, &other), task(3, &shared)]);
        assert_eq!(jobs.len(), 2);
        for job in jobs {
            match job {
                PollJob::Individual(task) => {
                    assert_eq!(task.worktree, wt(2));
                    assert_eq!(task.max_age, Duration::from_secs(2));
                }
                PollJob::Batch(_, tasks) => {
                    assert_eq!(tasks.len(), 2);
                    assert_eq!(tasks[0].worktree, wt(1));
                    assert_eq!(tasks[1].worktree, wt(3));
                }
            }
        }
    }

    #[test]
    fn poll_jobs_batch_linked_worktrees_sharing_one_repository() {
        let root = tempfile::tempdir().unwrap();
        let main_path = root.path().join("main");
        std::fs::create_dir(&main_path).unwrap();
        crate::git::scratch(&main_path, &["init", "-q", "-b", "main"]).unwrap();
        crate::git::scratch(&main_path, &["config", "user.email", "test@example.com"]).unwrap();
        crate::git::scratch(&main_path, &["config", "user.name", "Test User"]).unwrap();
        crate::git::scratch(
            &main_path,
            &[
                "remote",
                "add",
                "origin",
                "https://github.com/example/linked-worktrees.git",
            ],
        )
        .unwrap();
        crate::git::scratch(&main_path, &["commit", "-q", "--allow-empty", "-m", "init"]).unwrap();
        let wt_path = root.path().join("wt-1");
        crate::git::scratch(
            &main_path,
            &[
                "worktree",
                "add",
                "-q",
                "-b",
                "feature-1",
                wt_path.to_str().unwrap(),
            ],
        )
        .unwrap();
        let task = |id, path: &std::path::Path| BatchPollTask {
            worktree: wt(id),
            generation: NonZeroU64::new(id).unwrap(),
            dir: Dir::parse(path.to_str().unwrap()).unwrap(),
            max_age: Duration::from_secs(id),
        };
        let jobs = pr_poll_jobs(vec![task(1, &main_path), task(2, &wt_path)]);
        assert_eq!(jobs.len(), 1);
        match &jobs[0] {
            PollJob::Batch(repo, tasks) => {
                assert_eq!(repo.owner(), "example");
                assert_eq!(repo.name(), "linked-worktrees");
                assert_eq!(tasks.len(), 2);
            }
            PollJob::Individual(_) => panic!("linked worktrees must batch together"),
        }
    }

    #[test]
    fn independent_polls_make_progress_within_the_worker_budget() {
        let active = Arc::new(AtomicUsize::new(WORKERS_MAX - 2));
        let slot = try_acquire_worker(&active).unwrap();
        let (release, blocked) = mpsc::sync_channel(1);
        let blocked = Mutex::new(blocked);
        let seen = std::array::from_fn::<_, 5, _>(|_| AtomicBool::new(false));
        let patience = lune_waits::Patience::begun();
        run_poll_jobs(&slot, seen.len(), |index| {
            assert!(!seen[index].swap(true, Ordering::Relaxed));
            match index {
                0 => patience.heard("another poll finished", &blocked.lock().unwrap()),
                1 => release.send(()).unwrap(),
                _ => {}
            }
            true
        });
        assert!(seen.iter().all(|done| done.load(Ordering::Relaxed)));
        assert_eq!(active.load(Ordering::Acquire), WORKERS_MAX - 1);
    }

    #[test]
    fn sweep_offloads_batch_pr_polls_and_serves_concurrent_list_rpc() {
        let spec = land_spec();
        let mut h = harnessed(spec.clone());
        let dir_str = h.dir();
        let count = 12u64;
        let dirs: BTreeMap<WorktreeId, layouts::Home> = (1..=count)
            .map(|id| {
                (
                    wt(id),
                    layouts::Home {
                        project: project(id),
                        dir: Dir::parse(&dir_str).unwrap(),
                        project_name: "lune".to_owned(),
                    },
                )
            })
            .collect();
        h.actor.handle_command(
            Command::WorktreesKnown {
                dirs,
                revision: revision(1),
            },
            &h.worker_tx,
        );
        h.actor
            .registry
            .change()
            .set_slots(FlowSlots::of(32, 32).unwrap());

        let oid = |ch: char| GitOid::parse(&ch.to_string().repeat(40)).unwrap();
        let t0 = unix_now_secs();
        for id in 1..=count {
            let _ = h
                .actor
                .registry
                .change()
                .start_at(
                    wt(id),
                    spec.clone(),
                    FlowMode::Unattended,
                    FlowHarness::ClaudeCode,
                    FlowEntry::PullRequest,
                    t0 + id,
                )
                .unwrap();
            let _ = h.actor.registry.change().handle(
                wt(id),
                FlowEvent::PushFinished {
                    result: Ok(pushed(oid('a'))),
                    now_secs: t0 + id,
                },
                t0 + id,
            );
            assert!(
                h.actor.registry.get(wt(id)).unwrap().expects_pr_snapshots(),
                "wt({id}) should expect PR snapshots"
            );
        }

        let now = Instant::now();
        let held_slots: Vec<_> = (0..WORKERS_MAX)
            .map(|_| try_acquire_worker(&h.actor.workers_active).unwrap())
            .collect();
        h.actor.sweep_at(now, t0 + 100, &h.worker_tx);
        assert!(
            h.actor.pr_poll_in_flight.is_empty(),
            "exhausted WORKERS_MAX must leave pr_poll_in_flight empty for next sweep"
        );
        drop(held_slots);
        h.actor.sweep_at(now, t0 + 100, &h.worker_tx);

        for id in 1..=count {
            assert!(
                h.actor.pr_poll_in_flight.contains_key(&wt(id)),
                "wt({id}) should be marked pr_poll_in_flight immediately after batch sweep"
            );
            assert!(h.actor.last_pr_poll.contains_key(&wt(id)));
        }

        let (list_tx, list_rx) = oneshot::channel();
        h.actor
            .handle_command(Command::List { answer: list_tx }, &h.worker_tx);
        let listed = list_rx.blocking_recv().unwrap();
        assert_eq!(listed.flows.len(), count as usize);

        let patience = lune_waits::Patience::begun();
        for _ in 1..=count {
            let done = patience.heard("batch PR poll worker replies", &h.worker_rx);
            assert!(matches!(done.report, WorkerReport::PrPoll(_)));
            h.actor.handle_worker_done_at(done, t0 + 101, &h.worker_tx);
        }
        assert!(
            h.actor.pr_poll_in_flight.is_empty(),
            "every worktree in batch PR poll must report WorkerDone and clear pr_poll_in_flight"
        );
    }

    #[test]
    fn sweep_reloads_raised_limits_and_admits_queued_flows() {
        let spec = FlowSpec::default_spec();
        let mut h = harnessed(spec.clone());
        let config_file = h.folder.path().join("config.toml");
        fs::write(
            &config_file,
            "[running_flows]\nmachine_max = 1\nproject_max = 1\n",
        )
        .unwrap();
        h.actor.config_path = Some(config_file.clone());
        h.actor.load_config();
        let dirs: BTreeMap<WorktreeId, String> = (1..=2)
            .map(|id| {
                let dir = h.folder.path().join(format!("worktree-{id}"));
                fs::create_dir(&dir).unwrap();
                (wt(id), dir.to_string_lossy().into_owned())
            })
            .collect();
        h.known(dirs.clone(), revision(1));
        let start = |h: &mut Harnessed, id: u64| {
            let rooted = Rooted {
                dir: Dir::parse(&dirs[&wt(id)]).unwrap(),
                project: project(1),
                revision: revision(1),
            };
            let summary = h
                .actor
                .start_flow(
                    wt(id),
                    rooted,
                    Some(&spec.name),
                    FlowMode::Unattended,
                    FlowHarness::ClaudeCode,
                    FlowEntry::PullRequest,
                    &ShipReviewSkills::Default,
                    None,
                    &h.worker_tx,
                )
                .unwrap();
            FlowStatus::of_api_summary(&summary).unwrap()
        };

        assert_eq!(start(&mut h, 1), FlowStatus::Running);
        let (_, done) = h.next_view_opened();
        h.actor.handle_worker_done(done, &h.worker_tx);
        assert_eq!(start(&mut h, 2), FlowStatus::Queued);

        h.actor.sweep(&h.worker_tx);
        h.actor.admit_queued(&h.worker_tx);
        assert_eq!(h.actor.registry.queued(), vec![wt(2)]);

        fs::write(
            &config_file,
            "[running_flows]\nmachine_max = 10\nproject_max = 10\n",
        )
        .unwrap();
        h.actor.sweep(&h.worker_tx);
        h.actor.admit_queued(&h.worker_tx);
        assert_eq!(h.actor.registry.queued(), Vec::new());
        let mut admitted_done = None;
        for _ in 0..WORKER_DRAIN_MAX {
            let done = h.next_worker_done();
            if matches!(done.report, WorkerReport::TrustCheck(_)) {
                h.actor.handle_worker_done(done, &h.worker_tx);
                continue;
            }
            admitted_done = Some(done);
            break;
        }
        let admitted_done = admitted_done.expect("admitted flow opens its step");
        assert_eq!(admitted_done.worktree, wt(2));
        assert!(matches!(
            admitted_done.report,
            WorkerReport::Operation(FlowEvent::ViewOpened { .. })
                | WorkerReport::OpenStep {
                    event: FlowEvent::ViewOpened { .. },
                    ..
                }
        ));
        h.actor.handle_worker_done(admitted_done, &h.worker_tx);
    }

    #[test]
    fn sweep_skips_config_reload_when_no_flows_are_queued() {
        let spec = FlowSpec::default_spec();
        let mut h = harnessed(spec);
        let config_file = h.folder.path().join("config.toml");
        fs::write(
            &config_file,
            "[running_flows]\nmachine_max = 1\nproject_max = 1\n",
        )
        .unwrap();
        h.actor.config_path = Some(config_file.clone());
        h.actor.load_config();
        assert_eq!(h.actor.registry.slots(), FlowSlots::of(1, 1).unwrap());

        fs::write(
            &config_file,
            "[running_flows]\nmachine_max = 10\nproject_max = 10\n",
        )
        .unwrap();
        h.actor.sweep(&h.worker_tx);
        assert_eq!(h.actor.registry.slots(), FlowSlots::of(1, 1).unwrap());
    }

    #[test]
    fn sweep_keeps_previous_limits_on_invalid_config_and_admits_on_atomic_same_length_raise() {
        let spec = FlowSpec::default_spec();
        let mut h = harnessed(spec.clone());
        let config_file = h.folder.path().join("config.toml");
        fs::write(
            &config_file,
            "[running_flows]\nmachine_max = 1\nproject_max = 1\n",
        )
        .unwrap();
        h.actor.config_path = Some(config_file.clone());
        h.actor.load_config();
        let dirs: BTreeMap<WorktreeId, String> = (1..=2)
            .map(|id| {
                let dir = h.folder.path().join(format!("worktree-{id}"));
                fs::create_dir(&dir).unwrap();
                (wt(id), dir.to_string_lossy().into_owned())
            })
            .collect();
        h.known(dirs.clone(), revision(1));
        let start = |h: &mut Harnessed, id: u64| {
            let rooted = Rooted {
                dir: Dir::parse(&dirs[&wt(id)]).unwrap(),
                project: project(1),
                revision: revision(1),
            };
            let summary = h
                .actor
                .start_flow(
                    wt(id),
                    rooted,
                    Some(&spec.name),
                    FlowMode::Unattended,
                    FlowHarness::ClaudeCode,
                    FlowEntry::PullRequest,
                    &ShipReviewSkills::Default,
                    None,
                    &h.worker_tx,
                )
                .unwrap();
            FlowStatus::of_api_summary(&summary).unwrap()
        };

        assert_eq!(start(&mut h, 1), FlowStatus::Running);
        let (_, done) = h.next_view_opened();
        h.actor.handle_worker_done(done, &h.worker_tx);
        assert_eq!(start(&mut h, 2), FlowStatus::Queued);

        let broken = h.folder.path().join("config.toml.broken");
        fs::write(&broken, "[running_flows\nmachine_max = 1\n").unwrap();
        fs::rename(&broken, &config_file).unwrap();
        h.actor.sweep(&h.worker_tx);
        h.actor.admit_queued(&h.worker_tx);
        assert_eq!(h.actor.registry.slots(), FlowSlots::of(1, 1).unwrap());
        assert_eq!(h.actor.registry.queued(), vec![wt(2)]);
        assert_eq!(
            h.actor.config.warnings.len(),
            1,
            "{:?}",
            h.actor.config.warnings
        );

        let invalid_slots = h.folder.path().join("config.toml.zero");
        fs::write(&invalid_slots, "[running_flows]\nmachine_max = 0\n").unwrap();
        fs::rename(&invalid_slots, &config_file).unwrap();
        h.actor.sweep(&h.worker_tx);
        h.actor.admit_queued(&h.worker_tx);
        assert_eq!(h.actor.registry.slots(), FlowSlots::of(1, 1).unwrap());
        assert_eq!(h.actor.registry.queued(), vec![wt(2)]);

        let raised = h.folder.path().join("config.toml.raised");
        fs::write(
            &raised,
            "[running_flows]\nmachine_max = 4\nproject_max = 4\n",
        )
        .unwrap();
        fs::rename(&raised, &config_file).unwrap();
        h.actor.sweep(&h.worker_tx);
        h.actor.admit_queued(&h.worker_tx);
        assert_eq!(h.actor.registry.slots(), FlowSlots::of(4, 4).unwrap());
        assert_eq!(h.actor.registry.queued(), Vec::new());
    }

    #[test]
    fn manual_retry_step_during_network_wait_dispatches_once_and_refuses_concurrent_retry() {
        let spec = FlowSpec::default_spec();
        let mut h = harnessed(spec.clone());
        let folder = h.folder_at(Revision::default());
        h.actor
            .start_flow(
                wt(1),
                folder,
                Some(&spec.name),
                FlowMode::Unattended,
                FlowHarness::ClaudeCode,
                FlowEntry::Implement {
                    prompt: "fix it".to_owned(),
                    pr: lune_domain::flows::PrOpening::Draft,
                },
                &ShipReviewSkills::Default,
                None,
                &h.worker_tx,
            )
            .unwrap();
        let step_view = h.open_the_step();
        h.step_ended(step_view, TerminalExit::Code(0));
        let initial = lune_waits::heard("initial check worker finishes", &h.worker_rx);
        drop(initial);
        let generation = h.actor.current_generation(wt(1));
        let now_secs = unix_now_secs();
        h.actor.handle_worker_done_at(
            WorkerDone {
                worktree: wt(1),
                generation,
                report: WorkerReport::Operation(FlowEvent::StagePostConditionsChecked(Err(
                    lune_domain::flows::StageGateFailure::Failed(
                        "Post \"https://api.github.com/graphql\": dial tcp: lookup api.github.com: no such host"
                            .to_owned(),
                    ),
                ))),
                slot: None,
            },
            now_secs,
            &h.worker_tx,
        );
        assert!(
            h.actor
                .registry
                .get(wt(1))
                .unwrap()
                .is_waiting_for_network()
        );
        assert!(!h.actor.network_retry_in_flight.contains_key(&wt(1)));

        let summary = h
            .control_at(FlowControl::RetryStep, Revision::default())
            .unwrap()
            .unwrap();
        assert_eq!(
            summary.controls,
            vec![
                api::FlowControl::RetryStep as i32,
                api::FlowControl::Pause as i32,
                api::FlowControl::Abort as i32,
            ]
        );
        assert!(h.actor.network_retry_in_flight.contains_key(&wt(1)));

        let duplicate = h.control_at(FlowControl::RetryStep, Revision::default());
        let why = duplicate.unwrap_err();
        assert!(why.contains("already in flight"), "{why}");

        let retried = lune_waits::heard("manual retry worker finishes", &h.worker_rx);
        assert!(
            h.worker_rx.try_recv().is_err(),
            "refused concurrent retry must not spawn a second worker"
        );
        h.actor.handle_worker_done_at(
            WorkerDone {
                worktree: wt(1),
                generation: retried.generation,
                report: WorkerReport::Operation(FlowEvent::StagePostConditionsChecked(Ok(
                    lune_domain::flows::StageGatePass::Clean,
                ))),
                slot: retried.slot,
            },
            now_secs + 1,
            &h.worker_tx,
        );
        assert!(!h.actor.network_retry_in_flight.contains_key(&wt(1)));
        assert!(
            !h.actor
                .registry
                .get(wt(1))
                .unwrap()
                .is_waiting_for_network()
        );
        assert_eq!(
            h.actor
                .registry
                .get(wt(1))
                .unwrap()
                .current_stage()
                .label
                .as_str(),
            "review"
        );
    }

    #[test]
    fn pause_during_network_retry_ignores_its_worker_and_resumes_only_once_it_ends() {
        let spec = FlowSpec::default_spec();
        let mut h = harnessed(spec.clone());
        let folder = h.folder_at(Revision::default());
        h.actor
            .start_flow(
                wt(1),
                folder,
                Some(&spec.name),
                FlowMode::Unattended,
                FlowHarness::ClaudeCode,
                FlowEntry::Implement {
                    prompt: "fix it".to_owned(),
                    pr: lune_domain::flows::PrOpening::Draft,
                },
                &ShipReviewSkills::Default,
                None,
                &h.worker_tx,
            )
            .unwrap();
        let step_view = h.open_the_step();
        h.step_ended(step_view, TerminalExit::Code(0));
        let initial = lune_waits::heard("initial check worker finishes", &h.worker_rx);
        drop(initial);
        let gen_before_pause = h.actor.current_generation(wt(1));
        let now_secs = unix_now_secs();
        h.actor.handle_worker_done_at(
            WorkerDone {
                worktree: wt(1),
                generation: gen_before_pause,
                report: WorkerReport::Operation(FlowEvent::StagePostConditionsChecked(Err(
                    lune_domain::flows::StageGateFailure::Failed(
                        "Post \"https://api.github.com/graphql\": dial tcp: lookup api.github.com: no such host"
                            .to_owned(),
                    ),
                ))),
                slot: None,
            },
            now_secs,
            &h.worker_tx,
        );
        h.control_at(FlowControl::RetryStep, Revision::default())
            .unwrap();
        assert!(h.actor.network_retry_in_flight.contains_key(&wt(1)));
        let stale = lune_waits::heard("in-flight retry worker completes", &h.worker_rx);

        let paused_summary = h
            .control_at(FlowControl::Pause, Revision::default())
            .unwrap()
            .unwrap();
        assert!(h.actor.network_retry_in_flight.contains_key(&wt(1)));
        assert!(
            !paused_summary
                .controls
                .contains(&api::FlowControl::Resume.into()),
            "pause withholds resume while a network retry is in flight: {paused_summary:?}"
        );
        assert_eq!(
            wait_said(&paused_summary),
            Some("a network retry is still in flight")
        );
        let listed_while_retrying = &h.actor.summaries()[&wt(1)];
        assert!(
            !listed_while_retrying
                .controls
                .contains(&FlowControl::Resume)
        );
        assert!(listed_while_retrying.controls.contains(&FlowControl::Abort));
        assert_eq!(
            listed_while_retrying.awaiting_idle.as_deref(),
            Some("a network retry is still in flight")
        );
        assert!(
            !h.actor
                .registry
                .get(wt(1))
                .unwrap()
                .is_waiting_for_network()
        );
        assert!(matches!(
            h.phase(),
            FlowPhase::Paused(paused) if paused.reason() == PauseReason::UserPaused
        ));
        assert!(h.actor.current_generation(wt(1)) > gen_before_pause);
        for control in [
            FlowControl::Resume,
            FlowControl::RetryStep,
            FlowControl::TakeOver,
        ] {
            let why = h.control_at(control, Revision::default()).unwrap_err();
            assert!(why.contains("already in flight"), "{control:?}: {why}");
        }
        let why = h
            .actor
            .applied_switch(wt(1), FlowHarness::Codex, FlowControl::Resume, &h.worker_tx)
            .unwrap_err();
        assert!(why.contains("already in flight"), "{why}");

        h.actor.handle_worker_done_at(
            WorkerDone {
                worktree: wt(1),
                generation: stale.generation,
                report: WorkerReport::Operation(FlowEvent::StagePostConditionsChecked(Ok(
                    lune_domain::flows::StageGatePass::Clean,
                ))),
                slot: stale.slot,
            },
            now_secs + 2,
            &h.worker_tx,
        );
        assert!(!h.actor.network_retry_in_flight.contains_key(&wt(1)));
        assert!(matches!(
            h.phase(),
            FlowPhase::Paused(paused) if paused.reason() == PauseReason::UserPaused
        ));
        let listed_after_retry = &h.actor.summaries()[&wt(1)];
        assert!(listed_after_retry.controls.contains(&FlowControl::Resume));
        assert_eq!(listed_after_retry.awaiting_idle, None);

        h.control_at(FlowControl::Resume, Revision::default())
            .unwrap();
        assert!(matches!(h.phase(), FlowPhase::CheckingStage(_)));
        let resumed = lune_waits::heard("resumed check worker finishes", &h.worker_rx);
        drop(resumed);
    }

    #[test]
    fn agent_quota_waits_for_the_spent_window_and_never_days_on_a_guess() {
        let now = 1_700_000_000u64;
        let window = |label: &str, used_permille: u32, resets_at: i64| api::UsageWindow {
            label: label.to_owned(),
            used_permille,
            resets_at: Some(prost_types::Timestamp {
                seconds: resets_at,
                nanos: 0,
            }),
        };
        let agent_with = |harness: api::Harness, windows: Vec<api::UsageWindow>| api::Agent {
            harness: Some(harness.into()),
            telemetry: Some(api::AgentTelemetry {
                usage: Some(api::AgentUsage {
                    windows,
                    session_cost_micro_usd: None,
                }),
                ..api::AgentTelemetry::default()
            }),
            ..api::Agent::default()
        };

        let claude_5h = agent_with(
            api::Harness::ClaudeCode,
            vec![
                window("5h", 1000, (now + 1_800) as i64),
                window("7d", 400, (now + 3 * 86_400) as i64),
            ],
        );
        assert_eq!(
            agent_quota_resets_at(FlowHarness::ClaudeCode, &[claude_5h], None, now),
            now + 1_800 + AGENT_QUOTA_RESET_SPARE_SECS
        );

        let weekly_nearly_spent = agent_with(
            api::Harness::ClaudeCode,
            vec![
                window("5h", 1000, (now + 1_800) as i64),
                window("7d", 980, (now + 2 * 86_400) as i64),
            ],
        );
        assert_eq!(
            agent_quota_resets_at(FlowHarness::ClaudeCode, &[weekly_nearly_spent], None, now),
            now + 1_800 + AGENT_QUOTA_RESET_SPARE_SECS,
            "a weekly window with quota left does not hold back a spent 5h one"
        );

        let both_spent = agent_with(
            api::Harness::ClaudeCode,
            vec![
                window("5h", 1000, (now + 1_800) as i64),
                window("7d", 1000, (now + 2 * 86_400) as i64),
            ],
        );
        assert_eq!(
            agent_quota_resets_at(FlowHarness::ClaudeCode, &[both_spent], None, now),
            now + 2 * 86_400 + AGENT_QUOTA_RESET_SPARE_SECS
        );

        let stale = agent_with(
            api::Harness::ClaudeCode,
            vec![
                window("5h", 500, (now + 1_800) as i64),
                window("7d", 600, (now + 4 * 86_400) as i64),
            ],
        );
        assert_eq!(
            agent_quota_resets_at(FlowHarness::ClaudeCode, &[stale], None, now),
            now + 1_800 + AGENT_QUOTA_RESET_SPARE_SECS
        );

        let only_weekly = agent_with(
            api::Harness::ClaudeCode,
            vec![
                window("5h", 1000, (now - 60) as i64),
                window("7d", 600, (now + 4 * 86_400) as i64),
            ],
        );
        assert_eq!(
            agent_quota_resets_at(FlowHarness::ClaudeCode, &[only_weekly], None, now),
            now + AGENT_QUOTA_FALLBACK_WAIT_SECS,
            "a weekly window with quota left never holds a flow for days"
        );

        let cached = AgentUsage::new(
            vec![lune_protocol::telemetry::UsageWindow {
                label: lune_protocol::telemetry::TelemetryText::parse("5h").unwrap(),
                used_permille: lune_protocol::telemetry::UsedPermille::try_new(1000).unwrap(),
                resets_at: Some(UNIX_EPOCH + Duration::from_secs(now + 2_400)),
            }],
            None,
        )
        .unwrap();
        assert_eq!(
            agent_quota_resets_at(FlowHarness::ClaudeCode, &[], Some(&cached), now),
            now + 2_400 + AGENT_QUOTA_RESET_SPARE_SECS
        );

        let codex = agent_with(
            api::Harness::Codex,
            vec![window("5h", 960, (now + 3_600) as i64)],
        );
        assert_eq!(
            agent_quota_resets_at(FlowHarness::Codex, &[codex], Some(&cached), now),
            now + 3_600 + AGENT_QUOTA_RESET_SPARE_SECS
        );

        let agy = agent_with(
            api::Harness::Antigravity,
            vec![window("5h", 1000, (now + 7_200) as i64)],
        );
        assert_eq!(
            agent_quota_resets_at(FlowHarness::Antigravity, &[agy], None, now),
            now + 7_200 + AGENT_QUOTA_RESET_SPARE_SECS
        );

        assert_eq!(
            agent_quota_resets_at(FlowHarness::Codex, &[], None, now),
            now + AGENT_QUOTA_FALLBACK_WAIT_SECS
        );

        let absurd = agent_with(
            api::Harness::ClaudeCode,
            vec![window("7d", 1000, (now + 30 * 86_400) as i64)],
        );
        assert_eq!(
            agent_quota_resets_at(FlowHarness::ClaudeCode, &[absurd], None, now),
            now + AGENT_QUOTA_WAIT_SECS_MAX
        );
    }

    #[test]
    fn agent_quota_pause_auto_resumes_on_tick_after_reset_and_survives_restart() {
        let spec = FlowSpec::default_spec();
        let mut h = harnessed(spec.clone());
        h.start(&spec, FlowMode::Unattended);
        let step_view = h.open_the_step();
        let failure = h.actor.failure_files.get(&wt(1)).cloned().unwrap();
        fs::create_dir_all(failure.parent().unwrap()).unwrap();
        fs::write(
            &failure,
            StepFailure::said("5-hour limit reached ∙ resets 3pm").encoded(),
        )
        .unwrap();
        h.step_ended(step_view, TerminalExit::Code(1));
        assert_eq!(
            h.actor
                .registry
                .get(wt(1))
                .and_then(FlowRun::agent_quota_limit),
            Some(AgentQuotaLimit::Unread)
        );

        let now = Instant::now();
        let now_secs = unix_now_secs();
        let reset_at = now_secs + 600;
        let gen_id = h.actor.current_generation(wt(1));
        h.actor.handle_worker_done_at(
            WorkerDone {
                worktree: wt(1),
                generation: gen_id,
                report: WorkerReport::PrPoll(Some(FlowEvent::AgentQuotaLimitRead {
                    resets_at_secs: reset_at,
                })),
                slot: None,
            },
            now_secs,
            &h.worker_tx,
        );
        h.actor.flush_dirty();
        assert_eq!(
            h.actor
                .registry
                .get(wt(1))
                .and_then(FlowRun::agent_quota_limit),
            Some(AgentQuotaLimit::Resets { at_secs: reset_at })
        );

        let reloaded = h.actor.store.load().unwrap();
        assert_eq!(
            reloaded.get(wt(1)).and_then(FlowRun::agent_quota_limit),
            Some(AgentQuotaLimit::Resets { at_secs: reset_at })
        );

        h.actor.sweep_at(now, reset_at - 1, &h.worker_tx);
        assert_eq!(
            h.actor
                .registry
                .get(wt(1))
                .and_then(FlowRun::agent_quota_limit),
            Some(AgentQuotaLimit::Resets { at_secs: reset_at })
        );

        h.actor.sweep_at(now, reset_at, &h.worker_tx);
        assert_eq!(
            h.actor
                .registry
                .get(wt(1))
                .and_then(FlowRun::agent_quota_limit),
            None
        );
        assert!(matches!(h.phase(), FlowPhase::RunningStage(_)));
    }

    #[test]
    fn idle_sweeps_skip_summary_rebuilds_and_show_ship_logs_when_unchanged() {
        let folder = tempfile::tempdir().unwrap();
        let store = FlowStore::at(folder.path());
        let ship_spec = FlowSpec::default_spec();
        let mut config = LoadedFlows::default();
        config
            .specs
            .insert(ship_spec.name.clone(), Ok(ship_spec.clone()));
        let (core, core_rx) = mpsc::sync_channel(64);
        let (layouts, layouts_rx) = mpsc::sync_channel(64);
        let (wake_github, _) = mpsc::sync_channel(1);
        let mut actor = Actor::new(
            FlowRegistry::default(),
            store,
            StampedConfig {
                loaded: config,
                stamp: None,
            },
            core,
            layouts,
            wake_github,
        );
        let (worker_tx, _worker_rx) = mpsc::sync_channel(WORKER_QUEUE_MAX);
        let dir = folder.path().to_string_lossy().into_owned();
        actor.handle_command(
            Command::WorktreesKnown {
                dirs: BTreeMap::from([(
                    wt(1),
                    Home {
                        dir: Dir::parse(&dir).unwrap(),
                        project: project(1),
                        project_name: "lune".to_owned(),
                    },
                )]),
                revision: Revision::default(),
            },
            &worker_tx,
        );
        actor
            .registry
            .change()
            .start_at(
                wt(1),
                ship_spec,
                FlowMode::Unattended,
                FlowHarness::ClaudeCode,
                FlowEntry::PullRequest,
                1_000,
            )
            .unwrap();
        actor.sync_changes();

        while core_rx.try_recv().is_ok() {}
        while layouts_rx.try_recv().is_ok() {}
        actor.summaries_built_count.set(0);

        for _ in 0..10 {
            actor.sync_changes();
        }

        assert_eq!(actor.summaries_built_count.get(), 0);
        assert!(core_rx.try_recv().is_err());
        assert!(layouts_rx.try_recv().is_err());

        actor.keep_ship_logs();
        assert!(matches!(
            layouts_rx.try_recv(),
            Ok(layouts::Command::ShowShipLogs(ships)) if ships == BTreeSet::from([wt(1)])
        ));
    }

    #[test]
    fn active_github_and_network_waits_still_refresh_countdowns_until_cleared() {
        let folder = tempfile::tempdir().unwrap();
        let store = FlowStore::at(folder.path());
        let ship_spec = FlowSpec::default_spec();
        let mut config = LoadedFlows::default();
        config
            .specs
            .insert(ship_spec.name.clone(), Ok(ship_spec.clone()));
        let (core, core_rx) = mpsc::sync_channel(64);
        let (layouts, _layouts_rx) = mpsc::sync_channel(64);
        let (wake_github, _) = mpsc::sync_channel(1);
        let mut actor = Actor::new(
            FlowRegistry::default(),
            store,
            StampedConfig {
                loaded: config,
                stamp: None,
            },
            core,
            layouts,
            wake_github,
        );
        let (worker_tx, _worker_rx) = mpsc::sync_channel(WORKER_QUEUE_MAX);
        let dir = folder.path().to_string_lossy().into_owned();
        actor.handle_command(
            Command::WorktreesKnown {
                dirs: BTreeMap::from([(
                    wt(1),
                    Home {
                        dir: Dir::parse(&dir).unwrap(),
                        project: project(1),
                        project_name: "lune".to_owned(),
                    },
                )]),
                revision: Revision::default(),
            },
            &worker_tx,
        );
        actor
            .registry
            .change()
            .start_at(
                wt(1),
                ship_spec,
                FlowMode::Unattended,
                FlowHarness::ClaudeCode,
                FlowEntry::PullRequest,
                1_000,
            )
            .unwrap();
        let generation = actor.bump_generation(wt(1));
        actor.github_waits.change().insert(
            wt(1),
            PendingGitHubRetry {
                generation,
                retry_at: Instant::now() + Duration::from_secs(30),
                retry_at_secs: unix_now_secs() + 30,
                why: "rate limited".to_owned(),
                effect: RetryableGitHub::PollPr,
            },
        );
        actor.sync_changes();
        let first_snapshot = core_rx.try_recv().unwrap();
        assert!(
            matches!(first_snapshot, core::Command::Flows(ref map) if map.contains_key(&wt(1)))
        );

        actor.summaries_built_count.set(0);
        actor.sync_changes();
        assert_eq!(actor.summaries_built_count.get(), 1);

        actor.github_waits.change().remove(&wt(1));
        actor.sync_changes();
        actor.summaries_built_count.set(0);
        actor.sync_changes();
        assert_eq!(actor.summaries_built_count.get(), 0);

        let mut h = harnessed(FlowSpec::default_spec());
        let folder = h.folder_at(Revision::default());
        h.actor
            .start_flow(
                wt(1),
                folder,
                Some(FLOW_NAME_DEFAULT),
                FlowMode::Unattended,
                FlowHarness::ClaudeCode,
                FlowEntry::Implement {
                    prompt: "fix it".to_owned(),
                    pr: lune_domain::flows::PrOpening::Draft,
                },
                &ShipReviewSkills::Default,
                None,
                &h.worker_tx,
            )
            .unwrap();
        let step_view = h.open_the_step();
        h.step_ended(step_view, TerminalExit::Code(0));
        let initial = lune_waits::heard("initial check worker finishes", &h.worker_rx);
        drop(initial);
        let generation = h.actor.current_generation(wt(1));
        let now_secs = unix_now_secs();
        h.actor.handle_worker_done_at(
            WorkerDone {
                worktree: wt(1),
                generation,
                report: WorkerReport::Operation(FlowEvent::StagePostConditionsChecked(Err(
                    lune_domain::flows::StageGateFailure::Failed(
                        "Post \"https://api.github.com/graphql\": dial tcp: lookup api.github.com: no such host"
                            .to_owned(),
                    ),
                ))),
                slot: None,
            },
            now_secs,
            &h.worker_tx,
        );
        assert!(
            h.actor
                .registry
                .get(wt(1))
                .and_then(FlowRun::network_wait)
                .is_some()
        );
        h.actor.sync_changes();
        h.actor.summaries_built_count.set(0);
        h.actor.sync_changes();
        assert_eq!(h.actor.summaries_built_count.get(), 1);
    }

    #[test]
    fn benchmark_idle_sweeps_200_flows_50_ships() {
        let folder = tempfile::tempdir().unwrap();
        let store = FlowStore::at(folder.path());
        let ship_spec = FlowSpec::default_spec();
        let mut custom_spec = FlowSpec::default_spec();
        custom_spec.name = "custom".to_owned();
        let mut config = LoadedFlows::default();
        config
            .specs
            .insert(ship_spec.name.clone(), Ok(ship_spec.clone()));
        config
            .specs
            .insert(custom_spec.name.clone(), Ok(custom_spec.clone()));
        let (core, core_rx) = mpsc::sync_channel(1024);
        let (layouts, layouts_rx) = mpsc::sync_channel(1024);
        let (wake_github, _) = mpsc::sync_channel(1);
        let mut registry = FlowRegistry::default();
        registry.set_slots(FlowSlots::UNLIMITED);
        let mut actor = Actor::new(
            registry,
            store,
            StampedConfig {
                loaded: config,
                stamp: None,
            },
            core,
            layouts,
            wake_github,
        );
        let (worker_tx, _worker_rx) = mpsc::sync_channel(WORKER_QUEUE_MAX);
        let dir = folder.path().to_string_lossy().into_owned();
        let mut dirs = BTreeMap::new();
        for id in 1..=200u64 {
            dirs.insert(
                wt(id),
                Home {
                    dir: Dir::parse(&dir).unwrap(),
                    project: project(1),
                    project_name: "lune".to_owned(),
                },
            );
        }
        actor.handle_command(
            Command::WorktreesKnown {
                dirs,
                revision: Revision::default(),
            },
            &worker_tx,
        );
        for id in 1..=200u64 {
            let spec = if id <= 50 { &ship_spec } else { &custom_spec };
            let _ = actor
                .registry
                .change()
                .start_at(
                    wt(id),
                    spec.clone(),
                    FlowMode::Unattended,
                    FlowHarness::ClaudeCode,
                    FlowEntry::PullRequest,
                    1_000,
                )
                .unwrap();
        }
        for id in 1..=50u64 {
            let history = (0..ship_log::NOTES_MAX).map(|note_idx| {
                lune_domain::flows::LogLine::of(
                    lune_domain::flows::LogTone::Waiting,
                    &format!("ship {id} history note {note_idx:02} with steady payload"),
                )
            });
            actor.ship_logs.note_all_at_once(wt(id), history).unwrap();
            let kept = actor.ship_logs.orders(wt(id)).notes_past(0).count();
            assert_eq!(kept, ship_log::NOTES_MAX);
        }
        actor.sync_changes();
        actor.show_ship_logs();
        while core_rx.try_recv().is_ok() {}
        while layouts_rx.try_recv().is_ok() {}
        actor.summaries_built_count.set(0);

        let started = lune_waits::Began::now();
        for _ in 0..100 {
            actor.admit_queued(&worker_tx);
            actor.wake_next_in_line(&worker_tx);
            actor.flush_dirty();
            actor.sync_review_watch();
            actor.sync_watched_pulls();
            actor.sync_changes();
        }
        let lasted = started.lasted();
        let mut show_ship_logs_count = 0usize;
        while let Ok(command) = layouts_rx.try_recv() {
            if matches!(command, layouts::Command::ShowShipLogs(_)) {
                show_ship_logs_count += 1;
            }
        }
        let summary_rebuilds = actor.summaries_built_count.get();
        assert_eq!(show_ship_logs_count, 0);
        assert_eq!(summary_rebuilds, 0);
        eprintln!(
            "AFTER_BENCH lasted={lasted:?} show_ship_logs={show_ship_logs_count} summary_rebuilds={summary_rebuilds}",
        );
    }

    #[test]
    fn dismiss_notice_on_land_after_held_flow_succeeds_in_actor() {
        let spec = FlowSpec {
            effort_override: None,
            name: "land".to_owned(),
            stages: vec![StageSpec {
                effort: None,
                label: "land".to_owned(),
                kind: StageKind::Land,
            }],
            policy: FlowPolicy::default_policy(),
        };
        let mut h = harnessed(spec);
        let folder = h.folder_at(Revision::default());
        let dep_pr = PullPage::parse("https://github.com/acme/repo/pull/55").unwrap();
        let summary = h
            .actor
            .start_flow_on_terms(
                wt(1),
                folder,
                Some("land"),
                FlowMode::Unattended,
                FlowHarness::ClaudeCode,
                HarnessPolicy::Pinned,
                FlowEntry::PullRequest,
                &ShipReviewSkills::Default,
                None,
                StartTerms {
                    land_hold: Some(LandHold::After(Dependency::PullRequest { pr: dep_pr })),
                    ..StartTerms::default()
                },
                &h.worker_tx,
            )
            .unwrap();
        assert_eq!(summary.badge, "held");
        let dismissed = h
            .actor
            .control_flow(wt(1), FlowControl::DismissNotice, &h.worker_tx)
            .unwrap()
            .unwrap();
        assert_eq!(dismissed.badge, "held");
        assert!(
            FlowStatus::of_api_summary(&dismissed)
                .unwrap()
                .is_notice_dismissed()
        );
    }

    #[test]
    fn set_flow_hold_exposes_pending_hold_and_releases_held_flow_in_actor() {
        let two_stage = FlowSpec {
            effort_override: None,
            name: "ship".to_owned(),
            stages: vec![
                StageSpec {
                    effort: None,
                    label: "review".to_owned(),
                    kind: StageKind::ReviewSkill(lune_domain::flows::ReviewSkills::single(
                        lune_domain::flows::SkillName::parse("tigerstyle").unwrap(),
                    )),
                },
                StageSpec {
                    effort: None,
                    label: "land".to_owned(),
                    kind: StageKind::Land,
                },
            ],
            policy: FlowPolicy::default_policy(),
        };
        let mut h = harnessed(two_stage);
        let folder = h.folder_at(Revision::default());
        let started = h
            .actor
            .start_flow_on_terms(
                wt(1),
                folder,
                Some("ship"),
                FlowMode::Unattended,
                FlowHarness::ClaudeCode,
                HarnessPolicy::Pinned,
                FlowEntry::PullRequest,
                &ShipReviewSkills::Default,
                None,
                StartTerms::default(),
                &h.worker_tx,
            )
            .unwrap();
        assert_eq!(started.pending_land_hold, None);

        let armed = h
            .actor
            .set_flow_hold(
                wt(1),
                Some(LandHold::Manual {
                    reason: Some(lune_domain::flows::HoldReason::parse("wait for QA").unwrap()),
                }),
                &h.worker_tx,
            )
            .unwrap();
        assert_eq!(armed.pending_land_hold.as_deref(), Some("wait for QA"));

        let cleared = h.actor.set_flow_hold(wt(1), None, &h.worker_tx).unwrap();
        assert_eq!(cleared.pending_land_hold, None);
    }

    #[test]
    fn clearing_an_active_hold_waits_for_room_and_then_drops_the_old_dependency_check() {
        let spec = land_spec();
        let mut h = harnessed(spec.clone());
        h.known(
            BTreeMap::from([(wt(1), h.dir()), (wt(2), h.dir())]),
            revision(1),
        );
        h.actor
            .registry
            .change()
            .set_slots(FlowSlots::of(1, 1).unwrap());
        for (worktree, hold) in [
            (wt(1), Some(LandHold::Manual { reason: None })),
            (wt(2), None),
        ] {
            let _ = h
                .actor
                .registry
                .change()
                .start_on_terms(
                    worktree,
                    spec.clone(),
                    FlowMode::Unattended,
                    FlowHarness::ClaudeCode,
                    FlowEntry::PullRequest,
                    1000,
                    StartTerms {
                        land_hold: hold,
                        ..StartTerms::default()
                    },
                )
                .unwrap();
        }
        assert!(h.actor.registry.get(wt(2)).unwrap().holds_slot());

        let refused = h
            .actor
            .set_flow_hold(wt(1), None, &h.worker_tx)
            .unwrap_err();
        assert!(refused.contains("limit of 1"), "{refused}");
        assert!(h.actor.registry.get(wt(1)).unwrap().is_held());

        h.actor
            .registry
            .change()
            .set_slots(FlowSlots::of(2, 2).unwrap());
        let checking = h.actor.current_generation(wt(1));
        h.actor.pr_poll_in_flight.insert(wt(1), checking);
        let released = h.actor.set_flow_hold(wt(1), None, &h.worker_tx).unwrap();
        assert!(released.landing);
        assert!(!released.land_hold_editable);
        assert_ne!(h.actor.generation(wt(1)), Some(checking));
    }

    #[test]
    fn dispatch_poll_worker_rejects_duplicate_in_flight() {
        let spec = FlowSpec::default_spec();
        let mut h = harnessed(spec);
        let existing_generation = NonZeroU64::new(7).unwrap();
        h.actor.pr_poll_in_flight.insert(wt(1), existing_generation);
        let ran = Arc::new(AtomicBool::new(false));
        let ran_in_worker = Arc::clone(&ran);

        let spawned = h.actor.dispatch_poll_worker(
            wt(1),
            &h.worker_tx,
            "flow-test-dup",
            "duplicate",
            move || {
                ran_in_worker.store(true, Ordering::SeqCst);
                WorkerReport::PrPoll(None)
            },
            || {},
        );

        assert!(!spawned);
        assert_eq!(
            h.actor.pr_poll_in_flight.get(&wt(1)),
            Some(&existing_generation)
        );
        assert_eq!(h.actor.workers_active.load(Ordering::Acquire), 0);
        assert!(!ran.load(Ordering::SeqCst));
        assert!(h.worker_rx.try_recv().is_err());
    }

    #[test]
    fn dispatch_poll_worker_skips_when_worker_slots_are_exhausted() {
        let spec = FlowSpec::default_spec();
        let mut h = harnessed(spec);
        let held_slots: Vec<_> = (0..WORKERS_MAX)
            .map(|_| try_acquire_worker(&h.actor.workers_active).unwrap())
            .collect();
        let ran = Arc::new(AtomicBool::new(false));
        let ran_in_worker = Arc::clone(&ran);

        let blocked = h.actor.dispatch_poll_worker(
            wt(1),
            &h.worker_tx,
            "flow-test-full",
            "exhausted",
            move || {
                ran_in_worker.store(true, Ordering::SeqCst);
                WorkerReport::PrPoll(None)
            },
            || {},
        );

        assert!(!blocked);
        assert!(h.actor.pr_poll_in_flight.is_empty());
        assert!(!ran.load(Ordering::SeqCst));

        drop(held_slots);

        let spawned = h.actor.dispatch_poll_worker(
            wt(1),
            &h.worker_tx,
            "flow-test-full",
            "exhausted",
            || WorkerReport::PrPoll(None),
            || {},
        );
        assert!(spawned);
        let done = lune_waits::Patience::begun().heard("poll worker reply", &h.worker_rx);
        drop(done);
        assert_eq!(h.actor.workers_active.load(Ordering::Acquire), 0);
    }

    #[test]
    fn dispatch_poll_worker_delivers_worker_done_and_releases_slot() {
        let spec = FlowSpec::default_spec();
        let mut h = harnessed(spec.clone());
        let _ = h
            .actor
            .registry
            .change()
            .start_at(
                wt(1),
                spec,
                FlowMode::Unattended,
                FlowHarness::ClaudeCode,
                FlowEntry::PullRequest,
                1000,
            )
            .unwrap();
        let expected_generation = h.actor.current_generation(wt(1));
        assert_eq!(h.actor.workers_active.load(Ordering::Acquire), 0);

        let spawned = h.actor.dispatch_poll_worker(
            wt(1),
            &h.worker_tx,
            "flow-test-ok",
            "test poll",
            || {
                WorkerReport::PrPoll(Some(FlowEvent::GitHubLimitRead {
                    resets_at_secs: 4242,
                }))
            },
            || {},
        );

        assert!(spawned);
        assert_eq!(
            h.actor.pr_poll_in_flight.get(&wt(1)),
            Some(&expected_generation)
        );
        let done = lune_waits::Patience::begun().heard("poll worker reply", &h.worker_rx);
        assert_eq!(done.worktree, wt(1));
        assert_eq!(done.generation, expected_generation);
        assert!(done.slot.is_some());
        assert!(matches!(
            done.report,
            WorkerReport::PrPoll(Some(FlowEvent::GitHubLimitRead {
                resets_at_secs: 4242
            }))
        ));
        assert_eq!(h.actor.workers_active.load(Ordering::Acquire), 1);

        h.actor
            .handle_worker_done_at(done, unix_now_secs(), &h.worker_tx);
        assert!(h.actor.pr_poll_in_flight.is_empty());
        assert_eq!(h.actor.workers_active.load(Ordering::Acquire), 0);
    }

    #[test]
    fn dispatch_poll_worker_invokes_stopped_callback_and_releases_slot_when_receiver_dropped() {
        let spec = FlowSpec::default_spec();
        let mut h = harnessed(spec);
        let (closed_tx, closed_rx) = mpsc::sync_channel(1);
        drop(closed_rx);
        let (stopped_tx, stopped_rx) = mpsc::channel();

        let spawned = h.actor.dispatch_poll_worker(
            wt(1),
            &closed_tx,
            "flow-test-stopped",
            "stopped",
            || WorkerReport::PrPoll(None),
            move || {
                let _ = stopped_tx.send(true);
            },
        );

        assert!(spawned);
        assert!(lune_waits::Patience::begun().heard("stopped callback", &stopped_rx));
        assert_eq!(h.actor.workers_active.load(Ordering::Acquire), 0);
    }

    #[test]
    fn only_pull_request_checks_put_off_the_next_pr_poll() {
        use std::os::unix::fs::PermissionsExt as _;

        const INNER: &str = "LUNE_TEST_POLL_DISPATCHERS";
        if std::env::var_os(INNER).is_none() {
            let folder = tempfile::tempdir().unwrap();
            let bin = folder.path().join("bin");
            fs::create_dir(&bin).unwrap();
            let gh = bin.join("gh");
            fs::write(
                &gh,
                "#!/bin/sh\n\
                 case \"$*\" in\n\
                     'api rate_limit') printf '%s\\n' '{\"resources\":{\"core\":{\"limit\":5000,\"remaining\":0,\"reset\":99999999999},\"graphql\":{\"limit\":5000,\"remaining\":5000,\"reset\":1}}}' ;;\n\
                     'pr view --json state,isDraft,url -- 55') printf '%s\\n' '{\"state\":\"MERGED\",\"isDraft\":false,\"url\":\"https://github.com/acme/repo/pull/55\"}' ;;\n\
                     *) printf 'unexpected gh args: %s\\n' \"$*\" >&2; exit 2 ;;\n\
                 esac\n",
            )
            .unwrap();
            fs::set_permissions(&gh, fs::Permissions::from_mode(0o755)).unwrap();
            let current_path = std::env::var_os("PATH").unwrap_or_default();
            let path = std::env::join_paths(
                std::iter::once(bin).chain(std::env::split_paths(&current_path)),
            )
            .unwrap();
            let ran = std::process::Command::new(std::env::current_exe().unwrap())
                .args([
                    "--exact",
                    "flows::tests::only_pull_request_checks_put_off_the_next_pr_poll",
                ])
                .env("PATH", path)
                .env("HOME", folder.path())
                .env("XDG_STATE_HOME", folder.path().join("state"))
                .env("XDG_DATA_HOME", folder.path().join("data"))
                .env("XDG_CONFIG_HOME", folder.path().join("config"))
                .env(INNER, "1")
                .output()
                .unwrap();
            let stdout = String::from_utf8_lossy(&ran.stdout);
            let stderr = String::from_utf8_lossy(&ran.stderr);
            assert!(ran.status.success(), "stdout:\n{stdout}\nstderr:\n{stderr}");
            assert!(
                stdout.contains("1 passed"),
                "stdout:\n{stdout}\nstderr:\n{stderr}"
            );
            return;
        }

        let spec = FlowSpec::default_spec();
        let mut h = harnessed(spec.clone());
        h.start(&spec, FlowMode::Unattended);
        let step_view = h.open_the_step();
        let failure = h.actor.failure_files.get(&wt(1)).cloned().unwrap();
        fs::create_dir_all(failure.parent().unwrap()).unwrap();
        fs::write(
            &failure,
            StepFailure::said("5-hour limit reached ∙ resets 3pm").encoded(),
        )
        .unwrap();
        h.step_ended(step_view, TerminalExit::Code(1));
        assert_eq!(
            h.actor
                .registry
                .get(wt(1))
                .and_then(FlowRun::agent_quota_limit),
            Some(AgentQuotaLimit::Unread)
        );

        let patience = lune_waits::Patience::begun();

        h.actor.dispatch_agent_quota_read(wt(1), &h.worker_tx);
        assert!(h.actor.pr_poll_in_flight.contains_key(&wt(1)));
        assert!(!h.actor.last_pr_poll.contains_key(&wt(1)));
        let done = patience.heard("agent quota read reply", &h.worker_rx);
        assert!(matches!(done.report, WorkerReport::AgentQuotaRead { .. }));
        drop(done);
        h.actor.pr_poll_in_flight.remove(&wt(1));

        let limit_asked_at_secs = unix_now_secs();
        h.actor.dispatch_limit_read(wt(1), &h.worker_tx);
        assert!(h.actor.pr_poll_in_flight.contains_key(&wt(1)));
        assert!(!h.actor.last_pr_poll.contains_key(&wt(1)));
        let done = patience.heard("limit read reply", &h.worker_rx);
        let WorkerReport::PrPoll(Some(FlowEvent::GitHubLimitRead { resets_at_secs })) = done.report
        else {
            panic!("a limit read reports when the limit resets");
        };
        assert!(resets_at_secs >= limit_asked_at_secs + quota::WAIT_SECS_MAX);
        drop(done.slot);
        h.actor.pr_poll_in_flight.remove(&wt(1));

        let held_slots: Vec<_> = (0..WORKERS_MAX)
            .map(|_| try_acquire_worker(&h.actor.workers_active).unwrap())
            .collect();
        h.actor.dispatch_pr_poll(wt(1), &h.worker_tx, None);
        assert!(!h.actor.last_pr_poll.contains_key(&wt(1)));
        let dep_pr = PullPage::parse("https://github.com/acme/repo/pull/55").unwrap();
        h.actor
            .dispatch_dependency_check(wt(1), dep_pr.clone(), &h.worker_tx, None);
        assert!(!h.actor.last_pr_poll.contains_key(&wt(1)));
        drop(held_slots);

        h.actor.dispatch_pr_poll(wt(1), &h.worker_tx, None);
        assert!(h.actor.pr_poll_in_flight.contains_key(&wt(1)));
        assert!(h.actor.last_pr_poll.contains_key(&wt(1)));
        let done = patience.heard("PR poll reply", &h.worker_rx);
        drop(done);
        h.actor.pr_poll_in_flight.remove(&wt(1));
        h.actor.last_pr_poll.remove(&wt(1));

        h.actor
            .dispatch_dependency_check(wt(1), dep_pr, &h.worker_tx, None);
        assert!(h.actor.pr_poll_in_flight.contains_key(&wt(1)));
        assert!(h.actor.last_pr_poll.contains_key(&wt(1)));
        let done = patience.heard("dependency check reply", &h.worker_rx);
        assert!(matches!(
            done.report,
            WorkerReport::PrPoll(Some(FlowEvent::DependencyChecked {
                state: lune_domain::flows::PrState::Merged,
                ..
            }))
        ));
        drop(done);
        h.actor.pr_poll_in_flight.remove(&wt(1));
        assert_eq!(h.actor.workers_active.load(Ordering::Acquire), 0);
    }

    #[test]
    fn sweep_steady_state_benchmark_prunes_sessions_and_throttles_selectors() {
        let active_count = 64u64;
        let queued_count = 32u64;
        let sweeps = 30u64;
        let leader = active_count + 1;
        let total = leader + queued_count;

        let spec = land_spec();
        let mut h = harnessed(spec.clone());
        let dir_str = h.dir();
        let dirs: BTreeMap<WorktreeId, String> =
            (1..=total).map(|id| (wt(id), dir_str.clone())).collect();
        h.known(dirs, revision(1));
        h.actor
            .registry
            .change()
            .set_slots(FlowSlots::of(128, 128).unwrap());

        let t0 = unix_now_secs();
        let session_dir = tempfile::tempdir().unwrap();
        for id in 1..=active_count {
            let _ = h
                .actor
                .registry
                .change()
                .start_at(
                    wt(id),
                    spec.clone(),
                    FlowMode::Unattended,
                    FlowHarness::ClaudeCode,
                    FlowEntry::Implement {
                        prompt: "build it".to_owned(),
                        pr: lune_domain::flows::PrOpening::Ready,
                    },
                    t0 + id,
                )
                .unwrap();
            let view = ViewId::new(lune_domain::projects::Id::of(id).unwrap());
            let _ =
                h.actor
                    .registry
                    .change()
                    .handle(wt(id), FlowEvent::ViewOpened { view }, t0 + id);
            let stamp = store::step_stamp(std::process::id(), wt(id), id);
            let files = ops::StepFiles::in_run_dir(session_dir.path(), &stamp, false);
            fs::write(&files.session_out, format!("sess-{id}\n")).unwrap();
            let step = StepRunFiles {
                stamp,
                files,
                session: SessionOut::Awaited { resumed: None },
                prior_text_outs: Vec::new(),
                output_view: None,
            };
            assert!(h.actor.step_files.insert(wt(id), step).is_none());
            h.actor.read_session_file_for(wt(id));
            assert_eq!(
                h.actor
                    .registry
                    .get(wt(id))
                    .and_then(FlowRun::resume_session)
                    .map(SessionId::as_str),
                Some(format!("sess-{id}").as_str())
            );
        }

        let oid = |ch: char| GitOid::parse(&ch.to_string().repeat(40)).unwrap();
        for id in leader..=total {
            let _ = h
                .actor
                .registry
                .change()
                .start_at(
                    wt(id),
                    spec.clone(),
                    FlowMode::Unattended,
                    FlowHarness::ClaudeCode,
                    FlowEntry::PullRequest,
                    t0 + id,
                )
                .unwrap();
            let _ = h.actor.registry.change().handle(
                wt(id),
                FlowEvent::PushFinished {
                    result: Ok(pushed(oid('a'))),
                    now_secs: t0 + id,
                },
                t0 + id,
            );
        }
        assert!(!h.actor.registry.awaits_turn_behind_another(wt(leader)));
        for id in (leader + 1)..=total {
            assert!(h.actor.registry.awaits_turn_behind_another(wt(id)));
        }

        h.actor.session_file_reads.set(0);
        h.actor.selector_check_dispatches.set(0);

        let base = Instant::now();
        let patience = lune_waits::Patience::begun();
        for step in 0..sweeps {
            let now = base + FLOW_SWEEP * u32::try_from(step).unwrap();
            let now_secs = t0 + 200 + step * FLOW_SWEEP.as_secs();
            h.actor.last_pr_poll.insert(wt(leader), Instant::now());
            let before_dispatches = h.actor.selector_check_dispatches.get();
            h.actor.sweep_at(now, now_secs, &h.worker_tx);
            if h.actor.selector_check_dispatches.get() > before_dispatches {
                for _ in 0..queued_count {
                    let done = patience.heard("benchmark selector check reply", &h.worker_rx);
                    assert!(matches!(done.report, WorkerReport::SelectorCheck { .. }));
                    h.actor.handle_worker_done_at(done, now_secs, &h.worker_tx);
                }
            }
        }

        let reads = h.actor.session_file_reads.get();
        let dispatches = h.actor.selector_check_dispatches.get();
        eprintln!(
            "steady_state_benchmark: active={active_count} queued={queued_count} sweeps={sweeps} read_session_out_calls={reads} selector_check_dispatches={dispatches}"
        );
        assert_eq!(reads, 0);
        assert_eq!(dispatches, 6);
    }

    #[test]
    fn sweep_prunes_captured_session_file_and_recaptures_on_new_step() {
        let spec = FlowSpec::default_spec();
        let mut h = harnessed(spec.clone());
        h.start(&spec, FlowMode::Unattended);
        let step_view = h.open_the_step();
        let session_path = h.session_out();

        h.actor.session_file_reads.set(0);
        let now = Instant::now();
        let t0 = unix_now_secs();
        h.actor.sweep_at(now, t0, &h.worker_tx);
        assert_eq!(h.actor.session_file_reads.get(), 1);
        assert!(!h.session_settled());
        assert_eq!(h.held_session(), None);
        if h.actor.trust_check_in_flight.contains_key(&wt(1)) {
            let done = h.next_worker_done();
            assert!(matches!(done.report, WorkerReport::TrustCheck(_)));
            h.actor.handle_worker_done(done, &h.worker_tx);
        }

        fs::write(&session_path, "sess-step-1\n").unwrap();
        h.actor.sweep_at(now + FLOW_SWEEP, t0 + 2, &h.worker_tx);
        assert_eq!(h.actor.session_file_reads.get(), 2);
        assert!(h.session_settled());
        assert_eq!(h.held_session(), Some("sess-step-1"));

        for tick in 2..=6u32 {
            h.actor.sweep_at(
                now + FLOW_SWEEP * tick,
                t0 + u64::from(tick) * 2,
                &h.worker_tx,
            );
        }
        assert_eq!(h.actor.session_file_reads.get(), 2);

        h.step_ended(step_view, TerminalExit::Code(1));
        assert!(h.session_settled());
        while let Ok(done) = h.worker_rx.try_recv() {
            h.actor.handle_worker_done(done, &h.worker_tx);
        }

        h.actor
            .control_flow(wt(1), FlowControl::RetryStep, &h.worker_tx)
            .unwrap();
        let retry_view = h.open_the_step();
        assert!(!session_path.exists());
        let retry_session_path = h.session_out();
        assert_ne!(retry_session_path, session_path);
        fs::write(&retry_session_path, "sess-step-2\n").unwrap();
        h.step_ended(retry_view, TerminalExit::Code(1));
        assert_eq!(h.actor.session_file_reads.get(), 3);
        assert!(h.session_settled());
        assert_eq!(h.held_session(), Some("sess-step-2"));
        while let Ok(done) = h.worker_rx.try_recv() {
            h.actor.handle_worker_done(done, &h.worker_tx);
        }

        h.actor
            .control_flow(wt(1), FlowControl::RetryStep, &h.worker_tx)
            .unwrap();
        let _third_view = h.open_the_step();
        assert!(!retry_session_path.exists());
        let third_session_path = h.session_out();
        fs::write(&third_session_path, "sess-step-3\n").unwrap();
        h.actor
            .sweep_at(now + FLOW_SWEEP * 7, t0 + 14, &h.worker_tx);
        assert_eq!(h.actor.session_file_reads.get(), 4);
        assert!(h.session_settled());
        assert_eq!(h.held_session(), Some("sess-step-3"));
    }

    #[test]
    fn a_resumed_step_keeps_the_session_its_stream_moves_to() {
        let spec = FlowSpec::default_spec();
        let mut h = harnessed(spec.clone());
        h.start(&spec, FlowMode::Unattended);
        let first_view = h.open_the_step();
        fs::write(h.session_out(), "sess-first\n").unwrap();
        h.step_ended(first_view, TerminalExit::Code(1));
        assert_eq!(h.held_session(), Some("sess-first"));

        h.actor
            .control_flow(wt(1), FlowControl::Resume, &h.worker_tx)
            .unwrap();
        let view = h.open_the_step();
        assert_eq!(h.held_session(), Some("sess-first"));
        let now = Instant::now();
        let t0 = unix_now_secs();
        h.actor.sweep_at(now, t0, &h.worker_tx);
        fs::write(h.session_out(), "sess-first\n").unwrap();
        h.actor.sweep_at(now + FLOW_SWEEP, t0 + 2, &h.worker_tx);
        assert_eq!(h.held_session(), Some("sess-first"));

        let said = Command::AgentSessions(BTreeMap::from([(view, "sess-said".to_owned())]));
        h.actor.handle_command(said, &h.worker_tx);
        h.actor.sweep_at(now + FLOW_SWEEP * 2, t0 + 4, &h.worker_tx);
        assert_eq!(h.held_session(), Some("sess-said"));
        assert!(!h.session_settled());

        fs::write(h.session_out(), "sess-moved\n").unwrap();
        h.actor.sweep_at(now + FLOW_SWEEP * 3, t0 + 6, &h.worker_tx);
        assert_eq!(h.held_session(), Some("sess-moved"));
        assert!(h.session_settled());
    }

    #[test]
    fn sweep_throttles_queued_selector_checks_and_resets_on_bump_generation() {
        let spec = land_spec();
        let mut h = harnessed(spec.clone());
        let dir_str = h.dir();
        let dirs: BTreeMap<WorktreeId, String> =
            (1..=3u64).map(|id| (wt(id), dir_str.clone())).collect();
        h.known(dirs, revision(1));
        h.actor
            .registry
            .change()
            .set_slots(FlowSlots::of(16, 16).unwrap());

        let oid = |ch: char| GitOid::parse(&ch.to_string().repeat(40)).unwrap();
        let t0 = unix_now_secs();
        for id in 1..=3u64 {
            let _ = h
                .actor
                .registry
                .change()
                .start_at(
                    wt(id),
                    spec.clone(),
                    FlowMode::Unattended,
                    FlowHarness::ClaudeCode,
                    FlowEntry::PullRequest,
                    t0 + id,
                )
                .unwrap();
            let _ = h.actor.registry.change().handle(
                wt(id),
                FlowEvent::PushFinished {
                    result: Ok(pushed(oid('a'))),
                    now_secs: t0 + id,
                },
                t0 + id,
            );
        }
        assert!(!h.actor.registry.awaits_turn_behind_another(wt(1)));
        assert!(h.actor.registry.awaits_turn_behind_another(wt(2)));
        assert!(h.actor.registry.awaits_turn_behind_another(wt(3)));

        let base = Instant::now();
        let patience = lune_waits::Patience::begun();
        h.actor.last_pr_poll.insert(wt(1), Instant::now());
        h.actor.selector_check_dispatches.set(0);

        h.actor.sweep_at(base, t0 + 100, &h.worker_tx);
        assert_eq!(h.actor.selector_check_dispatches.get(), 1);
        assert_eq!(h.actor.last_selector_check.get(&wt(2)), Some(&base));
        assert_eq!(h.actor.last_selector_check.get(&wt(3)), Some(&base));
        for _ in 0..2 {
            let done = patience.heard("initial selector check reply", &h.worker_rx);
            h.actor.handle_worker_done_at(done, t0 + 101, &h.worker_tx);
        }
        assert!(h.actor.selector_check_in_flight.is_empty());

        for secs in [2u64, 4, 6, 9] {
            h.actor.last_pr_poll.insert(wt(1), Instant::now());
            h.actor.sweep_at(
                base + Duration::from_secs(secs),
                t0 + 100 + secs,
                &h.worker_tx,
            );
        }
        assert_eq!(h.actor.selector_check_dispatches.get(), 1);
        assert!(h.worker_rx.try_recv().is_err());

        let due_at = base + SELECTOR_CHECK_INTERVAL;
        h.actor.last_pr_poll.insert(wt(1), Instant::now());
        h.actor.sweep_at(
            due_at,
            t0 + 100 + SELECTOR_CHECK_INTERVAL.as_secs(),
            &h.worker_tx,
        );
        assert_eq!(h.actor.selector_check_dispatches.get(), 2);
        assert_eq!(h.actor.last_selector_check.get(&wt(2)), Some(&due_at));
        assert_eq!(h.actor.last_selector_check.get(&wt(3)), Some(&due_at));
        for _ in 0..2 {
            let done = patience.heard("interval selector check reply", &h.worker_rx);
            h.actor.handle_worker_done_at(
                done,
                t0 + 101 + SELECTOR_CHECK_INTERVAL.as_secs(),
                &h.worker_tx,
            );
        }

        h.actor.bump_generation(wt(2));
        assert!(!h.actor.last_selector_check.contains_key(&wt(2)));
        assert_eq!(h.actor.last_selector_check.get(&wt(3)), Some(&due_at));
        h.actor.last_pr_poll.insert(wt(1), Instant::now());
        h.actor.sweep_at(
            due_at + Duration::from_secs(1),
            t0 + 102 + SELECTOR_CHECK_INTERVAL.as_secs(),
            &h.worker_tx,
        );
        assert_eq!(h.actor.selector_check_dispatches.get(), 3);
        let done = patience.heard("bumped generation selector check reply", &h.worker_rx);
        assert_eq!(done.worktree, wt(2));
        h.actor.handle_worker_done_at(
            done,
            t0 + 103 + SELECTOR_CHECK_INTERVAL.as_secs(),
            &h.worker_tx,
        );
        assert!(h.worker_rx.try_recv().is_err());

        h.actor.registry.change().handle(
            wt(2),
            FlowEvent::WorkerFailed {
                why: "detached".to_owned(),
            },
            t0 + 104 + SELECTOR_CHECK_INTERVAL.as_secs(),
        );
        h.actor
            .control_flow(wt(2), FlowControl::Abort, &h.worker_tx)
            .unwrap();
        assert!(!h.actor.last_selector_check.contains_key(&wt(2)));

        h.known(BTreeMap::from([(wt(1), dir_str)]), revision(2));
        assert!(!h.actor.last_selector_check.contains_key(&wt(3)));
    }

    #[test]
    fn actor_reloads_shared_turns_config_and_guards_push_and_merge_on_lost_turn() {
        use std::os::unix::fs::PermissionsExt as _;

        use lune_domain::flows::{
            CheckoutLocation, MergeStateStatus, Mergeable, PrSnapshot, PrState, RebaseOutcome,
        };
        use lune_protocol::github::Checks;
        use lune_protocol::machine::MachineId;

        let run_git = |dir: &Path, args: &[&str]| -> String {
            let out = crate::git::scratch(dir, args).unwrap();
            String::from_utf8_lossy(&out).trim().to_owned()
        };

        let mut h = harnessed(land_spec());
        let config_file = h.folder.path().join("config.toml");
        fs::write(
            &config_file,
            "[landing]\nshared_turns = [\"acme/widget\"]\n",
        )
        .unwrap();
        fs::set_permissions(&config_file, fs::Permissions::from_mode(0o600)).unwrap();
        h.actor.config_path = Some(config_file.clone());
        h.actor.load_config();
        assert_eq!(
            h.actor.registry.repositories_sharing_turns(),
            &BTreeSet::from([SharedRepository::parse("github.com/acme/widget").unwrap()])
        );

        let repo_root = h.folder.path().join("bare-test");
        let bare = repo_root.join("remote.git");
        fs::create_dir_all(&bare).unwrap();
        run_git(&bare, &["init", "--bare", "-b", "main"]);

        let clone = repo_root.join("work");
        run_git(
            &repo_root,
            &["clone", bare.to_str().unwrap(), clone.to_str().unwrap()],
        );
        let bare_url = format!("file://{}", bare.display());
        run_git(
            &clone,
            &[
                "remote",
                "set-url",
                "origin",
                "https://github.com/acme/widget",
            ],
        );
        run_git(
            &clone,
            &[
                "config",
                &format!("url.{bare_url}.insteadOf"),
                "https://github.com/acme/widget",
            ],
        );
        fs::write(clone.join("f.txt"), "base\n").unwrap();
        run_git(&clone, &["add", "f.txt"]);
        run_git(&clone, &["commit", "-m", "base"]);
        run_git(&clone, &["push", "-u", "origin", "main"]);
        run_git(&clone, &["checkout", "-b", "feat"]);
        fs::write(clone.join("f.txt"), "feat-1\n").unwrap();
        run_git(&clone, &["add", "f.txt"]);
        run_git(&clone, &["commit", "-m", "feat-1"]);
        run_git(&clone, &["push", "-u", "origin", "feat"]);
        let remote_feat_before =
            run_git(&bare, &["--git-dir", ".", "rev-parse", "refs/heads/feat"]);
        fs::write(clone.join("f.txt"), "feat-2-unpushed\n").unwrap();
        run_git(&clone, &["add", "f.txt"]);
        run_git(&clone, &["commit", "-m", "feat-2"]);
        let local_feat_head = GitOid::parse(&run_git(&clone, &["rev-parse", "HEAD"])).unwrap();

        let clone_dir = Dir::parse(clone.to_str().unwrap()).unwrap();
        let common_dir = crate::git::common_dir(&clone_dir).unwrap();
        h.known(
            BTreeMap::from([(wt(1), clone.to_str().unwrap().to_owned())]),
            revision(1),
        );
        h.actor.shared_turns = shared_turn::SharedTurns::new(
            shared_turn::TurnIdentity::of("alpha", MachineId::of(1).unwrap()),
            shared_turn::Timing::DEFAULT,
        );

        let mut spec = FlowSpec::default_spec();
        spec.stages.retain(|stage| stage.kind == StageKind::Land);
        let _ = h
            .actor
            .registry
            .change()
            .start_at(
                wt(1),
                spec,
                FlowMode::Unattended,
                FlowHarness::ClaudeCode,
                FlowEntry::PullRequest,
                1000,
            )
            .unwrap();
        let _ = h.actor.registry.change().handle(
            wt(1),
            FlowEvent::LandingTurnLost(TurnWait::Asked),
            1000,
        );
        let pr_url = PullPage::parse("https://github.com/acme/widget/pull/7").unwrap();
        let snap = PrSnapshot {
            url: pr_url.clone(),
            title: None,
            state: PrState::Open,
            head_oid: local_feat_head.clone(),
            base_name: "main".to_owned(),
            mergeable: Mergeable::Mergeable,
            merge_state: MergeStateStatus::Clean,
            checks: Some(Checks {
                pending: 0,
                failed: 0,
                passed: 2,
            }),
            location: CheckoutLocation {
                folder: clone_dir.clone(),
                common_dir: common_dir.clone(),
                branch: crate::git::ShortBranch::parse("feat").unwrap(),
            },
        };
        let _ = h.actor.registry.change().handle(
            wt(1),
            FlowEvent::PrSnapshot {
                snapshot: snap.clone(),
                now_secs: 1001,
            },
            1001,
        );

        h.actor.drive_shared_turns(&h.worker_tx);
        let done = lune_waits::heard("alpha acquires shared turn", &h.worker_rx);
        h.actor.handle_worker_done_at(done, 1002, &h.worker_tx);
        assert_eq!(h.actor.registry.next_in_line_due(), [wt(1)]);

        let effects = h.actor.registry.change().handle(
            wt(1),
            FlowEvent::PrSnapshot {
                snapshot: snap,
                now_secs: 1003,
            },
            1003,
        );
        assert_eq!(effects, [FlowEffect::RunRebase { worktree: wt(1) }]);

        let other_note = shared_turn::ClaimNote::format(
            &shared_turn::TurnIdentity::of("beta", MachineId::of(2).unwrap()),
            lune_protocol::github::PullNumber::of(99).unwrap(),
            1004,
            0,
        );
        let other_oid = crate::git::make_claim(&common_dir, &other_note).unwrap();
        let claim_ref =
            crate::git::ClaimRef::landing_on(&crate::git::ShortBranch::parse("main").unwrap())
                .unwrap();
        let remote = crate::git::RemoteName::parse("origin").unwrap();
        let current_oid = crate::git::claim_at(&common_dir, &remote, &claim_ref)
            .unwrap()
            .unwrap();
        crate::git::swap_claim(
            &common_dir,
            &remote,
            &claim_ref,
            crate::git::Lease::At(&current_oid),
            Some(&other_oid),
        )
        .unwrap();

        let push_effects = h.actor.registry.change().handle(
            wt(1),
            FlowEvent::RebaseFinished(RebaseOutcome::Already),
            1005,
        );
        assert!(matches!(
            push_effects.as_slice(),
            [FlowEffect::PushIfAhead { .. }]
        ));
        h.actor.dispatch(push_effects, &h.worker_tx);
        let patience = lune_waits::Patience::begun();
        let push_done = loop {
            let done = patience.heard("stale push refused", &h.worker_rx);
            if matches!(done.report, WorkerReport::Operation(_)) {
                break done;
            }
        };
        assert!(matches!(
            &push_done.report,
            WorkerReport::Operation(FlowEvent::LandingTurnLost(TurnWait::TakenBy(holder)))
                if holder.machine == "beta"
        ));
        h.actor.handle_worker_done_at(push_done, 1006, &h.worker_tx);

        let remote_feat_after = run_git(&bare, &["--git-dir", ".", "rev-parse", "refs/heads/feat"]);
        assert_eq!(
            remote_feat_after, remote_feat_before,
            "a stale holder must never push to the remote branch"
        );
        let summary = h.actor.registry.summary(wt(1)).unwrap();
        assert!(summary.badge.ends_with(" in line"), "{}", summary.badge);
        assert_eq!(
            summary.detail.as_deref(),
            Some("waiting its turn to land: !99 on beta lands first")
        );

        let (wake_tx, wake_rx) = mpsc::sync_channel(4);
        h.actor.wake_github = wake_tx;

        let merge_effect = FlowEffect::MergePr {
            worktree: wt(1),
            pr_url: pr_url.clone(),
            merge_method: MergeMethod::Squash,
            expected_head: local_feat_head.clone(),
        };
        h.actor.dispatch(vec![merge_effect], &h.worker_tx);
        let patience = lune_waits::Patience::begun();
        let merge_done = loop {
            let done = patience.heard("stale merge refused", &h.worker_rx);
            if matches!(done.report, WorkerReport::Operation(_)) {
                break done;
            }
        };
        assert!(matches!(
            &merge_done.report,
            WorkerReport::Operation(FlowEvent::LandingTurnLost(TurnWait::TakenBy(holder)))
                if holder.machine == "beta"
        ));
        assert_eq!(wake_rx.try_recv(), Err(TryRecvError::Empty));

        let batch_merge_effect = FlowEffect::MergeBatch {
            worktree: wt(1),
            pr_url: pr_url.clone(),
            merge_method: MergeMethod::Squash,
            expected_head: local_feat_head.clone(),
            riders: vec![StackedMember {
                worktree: wt(2),
                pr: PullPage::parse("https://github.com/acme/widget/pull/8").unwrap(),
            }],
        };
        h.actor.dispatch(vec![batch_merge_effect], &h.worker_tx);
        let patience = lune_waits::Patience::begun();
        let batch_done = loop {
            let done = patience.heard("stale batch merge refused", &h.worker_rx);
            if matches!(done.report, WorkerReport::Operation(_)) {
                break done;
            }
        };
        assert!(matches!(
            &batch_done.report,
            WorkerReport::Operation(FlowEvent::LandingTurnLost(TurnWait::TakenBy(holder)))
                if holder.machine == "beta"
        ));
        assert_eq!(wake_rx.try_recv(), Err(TryRecvError::Empty));

        let broken_repo = h.folder.path().join("broken-git");
        fs::create_dir_all(&broken_repo).unwrap();
        run_git(&broken_repo, &["init", "-q", "-b", "main"]);
        fs::write(broken_repo.join(".git/config"), "[remote \"origin\"\n").unwrap();
        let broken_dir = Dir::parse(broken_repo.to_str().unwrap()).unwrap();
        let check_local = ActionGuard::CheckLocalRepo(BTreeSet::from([SharedRepository::parse(
            "github.com/acme/widget",
        )
        .unwrap()]));
        assert!(matches!(
            check_local.check(Some(&broken_dir)),
            Err(TurnWait::Unreached(_))
        ));

        let broken = h.folder.path().join("config.toml.broken");
        fs::write(&broken, "[landing]\nshared_turns = 123\n").unwrap();
        fs::set_permissions(&broken, fs::Permissions::from_mode(0o600)).unwrap();
        fs::rename(&broken, &config_file).unwrap();
        h.actor.reload_config_if_changed();
        assert_eq!(
            h.actor.registry.repositories_sharing_turns(),
            &BTreeSet::from([SharedRepository::parse("github.com/acme/widget").unwrap()])
        );
    }

    #[test]
    fn step_prompt_text_with_handoff_includes_lead_and_budgeted_bundle() {
        let handoff: lune_domain::flows::Handoff = serde_json::from_str(
            r#"{"from":"claude","stage_index":0,"detail":null,"session_id":"11111111-2222-3333-4444-555555555555"}"#,
        )
        .unwrap();
        let prompt = StepPrompt::Helper("Fix merge conflicts".to_owned());
        let text = prompt
            .text_with_handoff(
                FlowHarness::Codex,
                FlowPolicy::default_policy().step_limits(),
                Some(&handoff),
                Some("# Session Handoff\n\n## Original Request\nKeep auth working"),
                || std::time::SystemTime::UNIX_EPOCH,
            )
            .unwrap();
        assert!(text.as_str().contains(handoff.lead().as_str()));
        assert!(text.as_str().contains("# Session Handoff"));
        assert!(text.as_str().contains("Keep auth working"));
    }

    #[test]
    fn step_prompt_text_with_handoff_sanitizes_nul_and_fits_near_byte_limit() {
        let handoff: lune_domain::flows::Handoff = serde_json::from_str(
            r#"{"from":"claude","stage_index":0,"detail":null,"session_id":"11111111-2222-3333-4444-555555555555"}"#,
        )
        .unwrap();
        let base_prompt = "a".repeat(
            lune_domain::flows::STEP_PROMPT_BYTES_MAX - ops::STEP_PROMPT_SUFFIX_BYTES_MAX - 2048,
        );
        let huge_handoff = format!("# Session Handoff\0\n\n{}", "b".repeat(16_384));
        let text = StepPrompt::Helper(base_prompt)
            .text_with_handoff(
                FlowHarness::Codex,
                FlowPolicy::default_policy().step_limits(),
                Some(&handoff),
                Some(&huge_handoff),
                || std::time::SystemTime::UNIX_EPOCH,
            )
            .unwrap();
        assert!(text.as_str().len() <= lune_domain::flows::STEP_PROMPT_BYTES_MAX);
        assert!(!text.as_str().as_bytes().contains(&0));
        assert!(text.as_str().contains(handoff.lead().as_str()));
    }

    #[test]
    fn merge_batch_with_missing_worktree_emits_merge_finished_and_wakes_github() {
        let mut h = harnessed(land_spec());
        let (wake_tx, wake_rx) = mpsc::sync_channel(4);
        h.actor.wake_github = wake_tx;

        let effect = FlowEffect::MergeBatch {
            worktree: wt(1),
            pr_url: PullPage::parse("https://github.com/acme/widget/pull/1").unwrap(),
            merge_method: MergeMethod::Squash,
            expected_head: GitOid::parse(&"a".repeat(40)).unwrap(),
            riders: vec![StackedMember {
                worktree: wt(2),
                pr: PullPage::parse("https://github.com/acme/widget/pull/2").unwrap(),
            }],
        };
        h.actor.dispatch(vec![effect], &h.worker_tx);
        let done = lune_waits::heard("batch merge missing worktree finished", &h.worker_rx);
        assert!(matches!(
            &done.report,
            WorkerReport::Operation(FlowEvent::MergeFinished {
                outcome: MergeOutcome::Failed(_),
                ..
            })
        ));
        assert_eq!(wake_rx.try_recv(), Ok(()));
        assert_eq!(wake_rx.try_recv(), Err(TryRecvError::Empty));
    }

    #[test]
    fn flow_moves_mid_review_keeping_stage_pr_and_work_and_returns_on_next_step() {
        let spec = FlowSpec {
            effort_override: None,
            name: "ship".to_owned(),
            stages: vec![
                StageSpec {
                    effort: None,
                    label: "implement".to_owned(),
                    kind: StageKind::Implement,
                },
                StageSpec {
                    effort: None,
                    label: "review".to_owned(),
                    kind: StageKind::ReviewSkill(ReviewSkills::single(
                        SkillName::parse("tigerstyle").unwrap(),
                    )),
                },
                StageSpec {
                    effort: None,
                    label: "second-review".to_owned(),
                    kind: StageKind::ReviewSkill(ReviewSkills::single(
                        SkillName::parse("make-illegal-states-unrepresentable").unwrap(),
                    )),
                },
                StageSpec {
                    effort: None,
                    label: "land".to_owned(),
                    kind: StageKind::Land,
                },
            ],
            policy: FlowPolicy::default_policy(),
        };
        let mut h = harnessed(spec);
        let order_cfg = HarnessConfig::new(
            vec![
                FlowHarness::Antigravity,
                FlowHarness::Codex,
                FlowHarness::ClaudeCode,
            ],
            [lune_domain::harnesses::LeaveAtPercent::DEFAULT; FlowHarness::ALL.len()],
        )
        .unwrap();
        h.actor.harnesses_config = order_cfg.clone();
        let all_avail = HarnessQuotaSnapshot::uniform(
            lune_domain::harnesses::HarnessAvailability::Available,
            &order_cfg,
        );
        h.actor.harness_snapshot_override = Some(all_avail.clone());

        let folder = h.folder_at(Revision::default());
        let started = h
            .actor
            .start_flow_on_terms(
                wt(1),
                folder,
                Some("ship"),
                FlowMode::Unattended,
                FlowHarness::ClaudeCode,
                HarnessPolicy::Auto,
                FlowEntry::Implement {
                    prompt: "build feature".to_owned(),
                    pr: lune_domain::flows::PrOpening::Draft,
                },
                &ShipReviewSkills::Default,
                None,
                StartTerms::default(),
                &h.worker_tx,
            )
            .unwrap();
        assert_eq!(started.harness, api::Harness::Antigravity as i32);
        assert_eq!(started.harness_reason, None);

        let impl_view = h.open_the_step();
        h.step_ended(impl_view, TerminalExit::Code(0));
        let _ = h.next_worker_done();
        let pr = PullPage::parse("https://github.com/acme/widget/pull/42").unwrap();
        let gate_pass = worker_done(
            &h,
            FlowEvent::StagePostConditionsChecked(Ok(StageGatePass::DraftPullRequest(pr.clone()))),
        );
        h.actor.handle_worker_done(gate_pass, &h.worker_tx);
        assert_eq!(
            h.actor
                .registry
                .summary(wt(1))
                .unwrap()
                .stage_label
                .as_str(),
            "review"
        );
        assert_eq!(
            h.actor.registry.get(wt(1)).unwrap().opened_draft(),
            Some(&pr)
        );

        let review_view = h.open_the_step();
        let captured = worker_done(
            &h,
            FlowEvent::SessionCaptured {
                view: review_view,
                session_id: "agy-review-1".to_owned(),
            },
        );
        h.actor.handle_worker_done(captured, &h.worker_tx);
        let failure = h.actor.failure_files.get(&wt(1)).cloned().unwrap();
        fs::create_dir_all(failure.parent().unwrap()).unwrap();
        fs::write(
            &failure,
            StepFailure::said("Individual quota reached").encoded(),
        )
        .unwrap();
        h.step_ended(review_view, TerminalExit::Code(1));
        assert_eq!(
            h.actor
                .registry
                .get(wt(1))
                .and_then(FlowRun::agent_quota_limit),
            Some(AgentQuotaLimit::Unread)
        );

        let now_secs = unix_now_secs();
        let gen_id = h.actor.current_generation(wt(1));
        let mut snap = all_avail.clone();
        snap.set(
            FlowHarness::Antigravity,
            lune_domain::harnesses::HarnessAvailability::Out {
                resets_at_secs: Some(now_secs + 3600),
            },
        );
        h.actor.harness_snapshot_override = Some(snap.clone());
        h.actor.handle_worker_done_at(
            WorkerDone {
                worktree: wt(1),
                generation: gen_id,
                report: WorkerReport::AgentQuotaRead {
                    harness: FlowHarness::Antigravity,
                    resets_at_secs: now_secs + 3600,
                    snapshot: snap,
                },
                slot: None,
            },
            now_secs,
            &h.worker_tx,
        );

        let run = h.actor.registry.get(wt(1)).unwrap();
        let summary = h.actor.registry.summary(wt(1)).unwrap();
        assert_eq!(run.harness(), FlowHarness::Codex);
        assert_eq!(
            summary.stage_label.as_str(),
            "review",
            "stays on review stage"
        );
        assert_eq!(run.opened_draft(), Some(&pr), "keeps pull request");
        assert_eq!(run.step_harness_moves(), 1);
        assert!(
            run.harness_reason()
                .is_some_and(|why| why.contains("agy out until")),
            "{:?}",
            run.harness_reason()
        );
        assert!(
            summary
                .past_steps
                .iter()
                .any(|step| step.session_id.as_str() == "agy-review-1"),
            "previous review session is kept in past_steps"
        );
        let codex_review_view = h.open_the_step();
        let argv = h.opened_argv.try_iter().last().unwrap();
        assert!(argv.words().contains(&"codex".to_owned()), "{argv:?}");

        h.actor.harness_snapshot_override = Some(all_avail);
        h.actor
            .sweep_at(Instant::now(), now_secs + 10, &h.worker_tx);
        assert_eq!(
            h.actor.registry.get(wt(1)).unwrap().harness(),
            FlowHarness::Codex,
            "never moves back in the middle of a running step"
        );

        h.step_ended(codex_review_view, TerminalExit::Code(0));
        let _ = h.next_worker_done();
        let review_gate = worker_done(
            &h,
            FlowEvent::StagePostConditionsChecked(Ok(StageGatePass::Clean)),
        );
        h.actor.handle_worker_done(review_gate, &h.worker_tx);
        let next_run = h.actor.registry.get(wt(1)).unwrap();
        let next_summary = h.actor.registry.summary(wt(1)).unwrap();
        assert_eq!(next_summary.stage_label.as_str(), "second-review");
        assert_eq!(
            next_run.harness(),
            FlowHarness::Antigravity,
            "later step moves back to earlier harness once it has quota"
        );
        assert_eq!(next_run.harness_reason(), None);
        assert_eq!(next_run.step_harness_moves(), 0);
    }

    #[test]
    fn all_harnesses_out_waits_for_earliest_reset_survives_restart_and_moves() {
        let spec = FlowSpec::default_spec();
        let mut h = harnessed(spec);
        let order_cfg = HarnessConfig::new(
            vec![
                FlowHarness::Antigravity,
                FlowHarness::Codex,
                FlowHarness::ClaudeCode,
            ],
            [lune_domain::harnesses::LeaveAtPercent::DEFAULT; FlowHarness::ALL.len()],
        )
        .unwrap();
        h.actor.harnesses_config = order_cfg.clone();
        let now_secs = unix_now_secs();
        let mut snap = HarnessQuotaSnapshot::uniform(
            lune_domain::harnesses::HarnessAvailability::Available,
            &order_cfg,
        );
        h.actor.harness_snapshot_override = Some(snap.clone());

        let folder = h.folder_at(Revision::default());
        h.actor
            .start_flow_on_terms(
                wt(1),
                folder,
                Some("default"),
                FlowMode::Unattended,
                FlowHarness::Antigravity,
                HarnessPolicy::Auto,
                FlowEntry::PullRequest,
                &ShipReviewSkills::Default,
                None,
                StartTerms::default(),
                &h.worker_tx,
            )
            .unwrap();
        let step_view = h.open_the_step();
        let failure = h.actor.failure_files.get(&wt(1)).cloned().unwrap();
        fs::create_dir_all(failure.parent().unwrap()).unwrap();
        fs::write(
            &failure,
            StepFailure::said("Individual quota reached").encoded(),
        )
        .unwrap();
        h.step_ended(step_view, TerminalExit::Code(1));

        let earliest_codex = now_secs + 600;
        snap.set(
            FlowHarness::Antigravity,
            lune_domain::harnesses::HarnessAvailability::Out {
                resets_at_secs: Some(now_secs + 7200),
            },
        );
        snap.set(
            FlowHarness::Codex,
            lune_domain::harnesses::HarnessAvailability::Out {
                resets_at_secs: Some(earliest_codex),
            },
        );
        snap.set(
            FlowHarness::ClaudeCode,
            lune_domain::harnesses::HarnessAvailability::Out {
                resets_at_secs: Some(now_secs + 3600),
            },
        );
        h.actor.harness_snapshot_override = Some(snap.clone());
        let gen_id = h.actor.current_generation(wt(1));
        h.actor.handle_worker_done_at(
            WorkerDone {
                worktree: wt(1),
                generation: gen_id,
                report: WorkerReport::AgentQuotaRead {
                    harness: FlowHarness::Antigravity,
                    resets_at_secs: now_secs + 7200,
                    snapshot: snap.clone(),
                },
                slot: None,
            },
            now_secs,
            &h.worker_tx,
        );

        let expected_wait = earliest_codex + AGENT_QUOTA_RESET_SPARE_SECS;
        assert_eq!(
            h.actor
                .registry
                .get(wt(1))
                .and_then(FlowRun::agent_quota_limit),
            Some(AgentQuotaLimit::Resets {
                at_secs: expected_wait,
            })
        );

        let reloaded_registry = h.actor.store.load().unwrap();
        let reloaded_run = reloaded_registry.get(wt(1)).unwrap();
        assert_eq!(
            reloaded_run.agent_quota_limit(),
            Some(AgentQuotaLimit::Resets {
                at_secs: expected_wait,
            })
        );
        assert_eq!(reloaded_run.harness_policy(), HarnessPolicy::Auto);

        *h.actor.registry.change() = reloaded_registry;
        h.actor
            .sweep_at(Instant::now(), expected_wait - 1, &h.worker_tx);
        assert_eq!(
            h.actor
                .registry
                .get(wt(1))
                .and_then(FlowRun::agent_quota_limit),
            Some(AgentQuotaLimit::Resets {
                at_secs: expected_wait,
            })
        );

        snap.set(
            FlowHarness::Codex,
            lune_domain::harnesses::HarnessAvailability::Available,
        );
        h.actor.harness_snapshot_override = Some(snap);
        h.actor
            .sweep_at(Instant::now(), expected_wait, &h.worker_tx);
        let resumed = h.actor.registry.get(wt(1)).unwrap();
        assert_eq!(resumed.harness(), FlowHarness::Codex);
        assert_eq!(resumed.agent_quota_limit(), None);
        assert!(matches!(resumed.phase(), FlowPhase::RunningStage(_)));
    }

    #[test]
    fn login_failure_and_content_filter_move_nothing_in_actor() {
        for message in [
            "401 Unauthorized: login failed for quota project",
            "Output blocked by content filtering policy (limit reached)",
        ] {
            let spec = FlowSpec::default_spec();
            let mut h = harnessed(spec);
            let order_cfg = HarnessConfig::new(
                vec![FlowHarness::Antigravity, FlowHarness::Codex],
                [lune_domain::harnesses::LeaveAtPercent::DEFAULT; FlowHarness::ALL.len()],
            )
            .unwrap();
            h.actor.harnesses_config = order_cfg.clone();
            h.actor.harness_snapshot_override = Some(HarnessQuotaSnapshot::uniform(
                lune_domain::harnesses::HarnessAvailability::Available,
                &order_cfg,
            ));
            let folder = h.folder_at(Revision::default());
            h.actor
                .start_flow_on_terms(
                    wt(1),
                    folder,
                    Some("default"),
                    FlowMode::Unattended,
                    FlowHarness::Antigravity,
                    HarnessPolicy::Auto,
                    FlowEntry::PullRequest,
                    &ShipReviewSkills::Default,
                    None,
                    StartTerms::default(),
                    &h.worker_tx,
                )
                .unwrap();
            let step_view = h.open_the_step();
            let failure = h.actor.failure_files.get(&wt(1)).cloned().unwrap();
            fs::create_dir_all(failure.parent().unwrap()).unwrap();
            fs::write(&failure, StepFailure::said(message).encoded()).unwrap();
            h.step_ended(step_view, TerminalExit::Code(1));

            let run = h.actor.registry.get(wt(1)).unwrap();
            assert_eq!(run.harness(), FlowHarness::Antigravity, "{message}");
            assert_eq!(run.agent_quota_limit(), None, "{message}");
            assert_eq!(run.step_harness_moves(), 0, "{message}");
            assert!(
                matches!(
                    run.phase(),
                    FlowPhase::Paused(paused) if paused.reason() == PauseReason::StepFailed
                ),
                "{message}"
            );
        }
    }

    #[test]
    fn start_picks_first_with_quota_and_list_reports_harness_states() {
        use std::os::unix::fs::PermissionsExt as _;

        let spec = FlowSpec::default_spec();
        let mut h = harnessed(spec);
        let cfg_path = h.actor.config_path.clone().unwrap();
        fs::write(
            &cfg_path,
            "[harnesses]\norder = [\"agy\", \"codex\", \"claude\"]\n",
        )
        .unwrap();
        fs::set_permissions(&cfg_path, fs::Permissions::from_mode(0o600)).unwrap();
        h.actor.load_config();
        let order_cfg = h.actor.harnesses_config.clone();
        let now_secs = unix_now_secs();
        let mut snap = HarnessQuotaSnapshot::uniform(
            lune_domain::harnesses::HarnessAvailability::Unknown,
            &order_cfg,
        );
        snap.set(
            FlowHarness::Antigravity,
            lune_domain::harnesses::HarnessAvailability::Out {
                resets_at_secs: Some(now_secs + 3600),
            },
        );
        snap.set(
            FlowHarness::Codex,
            lune_domain::harnesses::HarnessAvailability::Available,
        );
        h.actor.harness_snapshot_override = Some(snap);

        let folder = h.folder_at(Revision::default());
        let summary = h
            .actor
            .start_flow_on_terms(
                wt(1),
                folder,
                Some("default"),
                FlowMode::Unattended,
                FlowHarness::ClaudeCode,
                HarnessPolicy::Auto,
                FlowEntry::PullRequest,
                &ShipReviewSkills::Default,
                None,
                StartTerms::default(),
                &h.worker_tx,
            )
            .unwrap();
        assert_eq!(summary.harness, api::Harness::Codex as i32);
        assert!(
            summary
                .harness_reason
                .as_deref()
                .is_some_and(|why| why.contains("agy out until")),
            "{:?}",
            summary.harness_reason
        );

        let (list_tx, list_rx) = oneshot::channel();
        h.actor
            .handle_command(Command::List { answer: list_tx }, &h.worker_tx);
        let listed = list_rx.blocking_recv().unwrap();
        assert_eq!(listed.harnesses.len(), 3);
        assert_eq!(
            listed.harnesses[0].harness,
            api::Harness::Antigravity as i32
        );
        assert_eq!(
            listed.harnesses[0].availability,
            api::HarnessAvailability::Out as i32
        );
        assert_eq!(listed.harnesses[1].harness, api::Harness::Codex as i32);
        assert_eq!(
            listed.harnesses[1].availability,
            api::HarnessAvailability::Available as i32
        );
        assert_eq!(listed.harnesses[2].harness, api::Harness::ClaudeCode as i32);
        assert_eq!(
            listed.harnesses[2].availability,
            api::HarnessAvailability::Unknown as i32
        );
    }

    #[test]
    fn finishing_final_stage_does_not_switch_harness_when_earlier_resets() {
        let spec = FlowSpec {
            effort_override: None,
            name: "review_only".to_owned(),
            stages: vec![StageSpec {
                effort: None,
                label: "review".to_owned(),
                kind: StageKind::ReviewSkill(ReviewSkills::single(
                    SkillName::parse("tigerstyle").unwrap(),
                )),
            }],
            policy: FlowPolicy::default_policy(),
        };
        let mut h = harnessed(spec);
        let order_cfg = HarnessConfig::new(
            vec![FlowHarness::Antigravity, FlowHarness::Codex],
            [lune_domain::harnesses::LeaveAtPercent::DEFAULT; FlowHarness::ALL.len()],
        )
        .unwrap();
        h.actor.harnesses_config = order_cfg.clone();
        let now_secs = unix_now_secs();
        let mut snap = HarnessQuotaSnapshot::uniform(
            lune_domain::harnesses::HarnessAvailability::Available,
            &order_cfg,
        );
        snap.set(
            FlowHarness::Antigravity,
            lune_domain::harnesses::HarnessAvailability::Out {
                resets_at_secs: Some(now_secs + 3600),
            },
        );
        h.actor.harness_snapshot_override = Some(snap);

        let folder = h.folder_at(Revision::default());
        h.actor
            .start_flow_on_terms(
                wt(1),
                folder,
                Some("review_only"),
                FlowMode::Unattended,
                FlowHarness::ClaudeCode,
                HarnessPolicy::Auto,
                FlowEntry::PullRequest,
                &ShipReviewSkills::Default,
                None,
                StartTerms::default(),
                &h.worker_tx,
            )
            .unwrap();
        assert_eq!(
            h.actor.registry.get(wt(1)).unwrap().harness(),
            FlowHarness::Codex
        );

        let review_view = h.open_the_step();
        h.step_ended(review_view, TerminalExit::Code(0));
        let _ = h.next_worker_done();

        h.actor.harness_snapshot_override = Some(HarnessQuotaSnapshot::uniform(
            lune_domain::harnesses::HarnessAvailability::Available,
            &order_cfg,
        ));
        let gate_pass = worker_done(
            &h,
            FlowEvent::StagePostConditionsChecked(Ok(StageGatePass::Clean)),
        );
        h.actor.handle_worker_done(gate_pass, &h.worker_tx);

        let finished = h.actor.registry.get(wt(1)).unwrap();
        assert_eq!(finished.harness(), FlowHarness::Codex);
        assert!(finished.harness_reason().is_some());
    }
}

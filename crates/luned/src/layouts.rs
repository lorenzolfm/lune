use std::collections::{BTreeMap, BTreeSet, HashMap, VecDeque};
use std::fmt;
use std::io;
use std::num::{NonZeroU32, NonZeroU64};
use std::path::Path;
use std::process;
use std::slice;
use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::mpsc::{self, Receiver, RecvTimeoutError, SyncSender, TrySendError};
use std::thread;
use std::time::{Duration, Instant, SystemTime};

use lune_domain::agent::{Harness, LaunchOptions};
use lune_domain::mux::TerminalKey;
use lune_domain::projects::layout::{self, Direction, Order, Sides, Towards};
use lune_domain::projects::{
    ASK_BY_BYTES_MAX, ASK_WHY_BYTES_MAX, Ask, AskOutcome, AskState, AskView, Change, CloneTarget,
    CloseTarget, Closing, Cwd, Dir, Id, Line, NAME_CHARS_MAX, Name, Placed, ReviveWorktree, Role,
    Spot, Subfolder,
};
use lune_domain::projects::{Argv, Arranged, BARE, GIT, Listed, Opens, WORKTREES_MAX, quoted};
use lune_domain::projects::{Holds, ProjectName, Tab, WorktreeRef};
use lune_domain::projects::{LAYOUT_VIEWS_MAX, LINE_BYTES_MAX, VIEWS_MAX, WorktreeId};
use lune_domain::projects::{
    Laid, LayoutRef, Made, MovePlacement, MoveTo, Project, ProjectId, Projects, Ran, Relaid, Runs,
    SplitAt,
};
use lune_domain::projects::{Side, Size, Terminal, TerminalViewId, Used, View, ViewId};
use lune_protocol::LIST_RESUME_RECORDS_BYTES_MAX;
use lune_protocol::diff::RelativePath;
use lune_protocol::env::MuxEnv;
use lune_protocol::forwards::SafeLabel;
use lune_protocol::machine::MachineId;
use lune_protocol::program_resume::{
    ReportedAt, ResumeArgv, ResumeCwdSource, ResumePersistence, ResumeRecord, ShellKind,
    TerminalResumes, escape_for_display,
};
use lune_protocol::program_status::bound_fair;
use lune_protocol::said::Said;
use lune_protocol::shell::Doing;
use prost::Message as _;
use tokio::sync::{mpsc as answers, oneshot};

use crate::api::{self, show_request, show_response};
use crate::core::{self, Command as Core, Located, Shown, SleepFacts};
use crate::mux::own::server::{
    self, Is, ListedTags, ListingScope, MuxInstance, PlacedWatermark, TerminalsListed,
};
use crate::program::{self, Ran as Looked};
use crate::projects::{self, Changed, Failed, Outcome, Store};
use crate::restart::{RestartFailure, SideOutcome};
use crate::resume::config::{self as resume_config, ConfigState};
use crate::resume::store::{
    BatchChange, OwnedResumeRecord, RecordSource, ResumeAttempt, ResumeStore, StoredResume,
};
use crate::resume::synthesize::{
    LiveProbeState, LiveTerminal, ProbeCache, SweepIndex, SynthesizedProbe, SynthesizedResume,
    Synthesizer, agent_owns_foreground, is_agent_in_foreground, primary_agent_among,
    probe_synthesized, terminal_agents,
};
use crate::resume::{self, trust};
use crate::shells::Shell;
use crate::shows::{AskNumber, direction_said};
use crate::sleep::{self, Asleep, IdleProbeSnapshot, IdleTracker, SleepConfig, SleepStore};
#[cfg(test)]
use crate::sleep::{NEGATIVE_SESSION_COOLDOWN, SleepAfter, SleepBlocker};
use crate::statuses::ActiveStatus;
use crate::transcripts::{self, SessionId};
use crate::watch::Troubles;
use crate::{claude, log, shells};

use calls::{
    Answer, Calls, CloseCall, Closed, MadeTerminal, MakeCall, ReapCall, RunsOwned, Shut, ShutCall,
    SleepCall, Slept, TagsCall, Unclosed,
};
use errands::{Errands, Unrun};
use homes::{Homes, LookTimeout};

mod calls;
mod errands;
mod homes;

pub const CLIENTS_MAX: usize = 64;

pub const ASK_CLOSE_GRACE: Duration = Duration::from_secs(5);

const ASK_PROMPT_INPUT_WINDOW: Duration = Duration::from_secs(2);

const _: () = assert!(!ASK_CLOSE_GRACE.is_zero());
const _: () = assert!(!ASK_PROMPT_INPUT_WINDOW.is_zero());

pub const ANSWERS_MAX: usize = 64;

pub const SIZE_HOLDS_MAX: usize = CLIENTS_MAX;

pub const HOLD_ANSWERS_MAX: usize = 8;

const COMMANDS_MAX: usize = 64;

const CLOSED_VIEWS_MAX: usize = 64;

const REVIVE_FOLDER_CACHE_MAX: usize = 4 * CLOSED_VIEWS_MAX;

const TAG: &str = "lune terminal ";

const ORCHESTRATOR_TERMINAL_NAME: &str = "orchestrator";

pub const RESTORE_PAUSE: Duration = Duration::from_secs(10);

const RESTORE_ATTEMPTS_MAX: u32 = 3;

const RESTORES_PER_PASS: usize = 8;

const RESTORE_SETTLE: Duration = Duration::from_secs(30);

const TYPING_WAIT: Duration = Duration::from_secs(3);

const TYPING_WAIT_MAX: Duration = Duration::from_secs(30);

const CONTINUE_POLL: Duration = Duration::from_millis(200);

const CONTINUE_WAIT_MAX: Duration = Duration::from_secs(30);

const CONTINUE_SHELL_GRACE: Duration = Duration::from_secs(15);

const CONTINUE_WORKERS_MAX: usize = 8;

const FOLDER_LOOK: Duration = Duration::from_secs(4);

const SLEEP_ASKS_MAX: u32 = 20;

const _: () = assert!(SLEEP_ASKS_MAX >= 1);

const HOME_LOOK: LookTimeout = LookTimeout::of(projects::SPOT_ASKED);

const UNSHOWN_SIZE: Size = Size {
    columns: Side::new(80).expect("80 is a side"),
    rows: Side::new(24).expect("24 is a side"),
};

const SHELLS: [&str; 9] = [
    "sh", "bash", "zsh", "fish", "dash", "ksh", "mksh", "tcsh", "csh",
];

const _: () = assert!(ANSWERS_MAX > 1);
const _: () = assert!(SIZE_HOLDS_MAX > 0);
const _: () = assert!(SIZE_HOLDS_MAX <= VIEWS_MAX);
const _: () = assert!(HOLD_ANSWERS_MAX >= 2);
const _: () = assert!(CLOSED_VIEWS_MAX > 0);
const _: () = assert!(RESTORE_ATTEMPTS_MAX > 0);
const _: () = assert!(RESTORES_PER_PASS > 0);
const _: () = assert!(RESTORES_PER_PASS <= VIEWS_MAX);
const _: () = assert!(RESTORE_SETTLE.as_nanos() > RESTORE_PAUSE.as_nanos());
const _: () = assert!(TYPING_WAIT.as_nanos() < TYPING_WAIT_MAX.as_nanos());
const _: () = assert!(CONTINUE_POLL.as_millis() > 0);
const _: () = assert!(CONTINUE_SHELL_GRACE.as_secs() < CONTINUE_WAIT_MAX.as_secs());
const _: () = assert!(CONTINUE_WORKERS_MAX > 0);
const _: () = assert!(FOLDER_LOOK.as_nanos() < crate::client::ANSWER.waits().as_nanos());

pub type Out = answers::Sender<Result<api::ShowResponse, ShowEnded>>;

pub type HoldOut = answers::Sender<Result<api::HoldSizeResponse, HoldEnded>>;

#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub struct ClientId(u64);

#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub struct HoldId(NonZeroU64);

pub enum Command {
    Change {
        change: Ask,
        answer: oneshot::Sender<Result<Changed, Failed>>,
    },
    Came {
        worktree: WorktreeId,
        size: Size,
        runs_in: Option<TerminalKey>,
        machine: Option<MachineId>,
        again: bool,
        asked_number: Option<AskNumber>,
        out: Out,
        answer: oneshot::Sender<Result<ClientId, ShowRefused>>,
    },
    Asked {
        client: ClientId,
        asked_number: Option<AskNumber>,
        asked: Result<Asked, String>,
    },
    Left(ClientId),
    HoldSize {
        terminal: TerminalKey,
        size: Size,
        out: HoldOut,
        answer: oneshot::Sender<Result<HoldId, HoldRefused>>,
    },
    ResizeHold {
        holder: HoldId,
        size: Size,
    },
    ReleaseHold {
        holder: HoldId,
        error: Option<HoldEnded>,
    },
    Answered,
    Listed(TerminalsListed),
    Emptied {
        since: Instant,
    },
    Crashed {
        since: Instant,
    },
    Unreached {
        since: Instant,
    },
    Worktrees {
        root: Dir,
        listed: Listed,
        seen: BTreeSet<WorktreeId>,
    },
    Rooted {
        root: Dir,
        listed: Listed,
    },
    Root {
        project: ProjectId,
        answer: oneshot::Sender<Result<Root, Unrooted<ProjectId>>>,
    },
    CloneTarget {
        root: Dir,
        answer: oneshot::Sender<Result<CloneTarget, String>>,
    },
    ListResume {
        terminal_id: Option<NonZeroU32>,
        answer: oneshot::Sender<api::ListResumeResponse>,
    },
    ReloadResume {
        answer: oneshot::Sender<api::ReloadResumeResponse>,
    },
    WorktreeFolder {
        worktree: WorktreeId,
        answer: oneshot::Sender<Result<Rooted, Unrooted<WorktreeId>>>,
    },
    AttachFlows(SyncSender<crate::flows::Command>),
    OpenNamedTerminal {
        worktree: WorktreeId,
        name: String,
        argv: Argv,
        env: MuxEnv,
        open: FlowOpen,
        answer: oneshot::Sender<Result<ViewId, String>>,
    },
    CloseFlowView(ViewId),
    OpenShipStep {
        worktree: WorktreeId,
        replaces: Option<ViewId>,
        argv: Argv,
        answer: oneshot::Sender<Result<ViewId, String>>,
    },
    ShowShipLogs(BTreeSet<WorktreeId>),
    CanRemoveMergedWorktree {
        worktree: WorktreeId,
        folder: Dir,
        answer: oneshot::Sender<Result<MergedRow, String>>,
    },
    CloseMergedWorktree {
        worktree: WorktreeId,
        folder: Dir,
        answer: Answering,
    },
    FocusTerminal {
        key: TerminalKey,
        answer: oneshot::Sender<Result<(), String>>,
    },
    FocusView {
        view: ViewId,
        answer: oneshot::Sender<Result<(), String>>,
    },
    OpenFindingsBackground {
        worktree: WorktreeId,
        answer: oneshot::Sender<Result<ViewId, String>>,
    },
    StepRunning {
        view: ViewId,
        answer: oneshot::Sender<bool>,
    },
    RunningTerminals {
        answer: oneshot::Sender<Vec<RunningTerminal>>,
    },
    OpenOrchestrator {
        target: crate::orchestrators::Target,
        harness: Harness,
        launch_options: LaunchOptions,
        ended: Option<ViewId>,
        answer: oneshot::Sender<Result<crate::orchestrators::OpenedOrchestrator, String>>,
    },
    RestartOrchestrator {
        ended: ViewId,
        harness: Harness,
        launch_options: LaunchOptions,
        answer: oneshot::Sender<Result<RestartOrchestratorReply, String>>,
    },
    WakeSleeping {
        view: ViewId,
    },
    OpenTerminal {
        worktree: WorktreeId,
        placement: TerminalPlacement,
        opens: Opens,
        name: Option<Name>,
        ask: Option<AskOpen>,
        answer: oneshot::Sender<Result<OpenedTerminal, String>>,
    },
    UpdateAskView {
        key: TerminalKey,
        action: AskAction,
        answer: oneshot::Sender<Result<AskUpdated, String>>,
    },
    NoteUserInput {
        key: TerminalKey,
    },
    MuxLooked {
        answer: oneshot::Sender<bool>,
    },
    SnapshotBeforeMuxRestart {
        answer: oneshot::Sender<()>,
    },
    ContinueFinished {
        terminal: TerminalViewId,
        key: TerminalKey,
        outcome: Result<(), crate::answers::ContinueSkip>,
    },
    SweepFinished(SweepWorkerOutcome),
}

pub enum SweepWorkerOutcome {
    MissingFacts,
    WorkerFailed,
    Ready(Box<SweepProbeSnapshot>),
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct TerminalProbeFingerprint {
    key: TerminalKey,
    root_pid: u32,
    front_pid: Option<u32>,
    has_osc_7577: bool,
    shell_doing: bool,
    blocked_in_osc: bool,
}

pub struct SweepProbeSnapshot {
    resume_config_gen: u64,
    sync_runs_gen: u64,
    facts: SleepFacts,
    synthesized: SynthesizedProbe,
    terminals: BTreeMap<TerminalViewId, ProbedTerminal>,
    missed_lookups: Vec<(TerminalViewId, TerminalKey, sleep::SessionLookup)>,
}

struct ProbedSleep {
    agent_pid: crate::process::AgentPid,
    harness: Harness,
    status: Option<ActiveStatus>,
    probe_blocker: Option<sleep::SleepBlocker>,
    has_saved_session: bool,
}

enum SleepProbeResult {
    NotProbed,
    NoAgent,
    Agent(ProbedSleep),
}

struct ProbedTerminal {
    fingerprint: TerminalProbeFingerprint,
    was_working: bool,
    sleep: SleepProbeResult,
}

struct SweepTerminalInput {
    live: LiveTerminal,
    fingerprint: TerminalProbeFingerprint,
    sleep_candidate: bool,
}

struct SweepProbeInput {
    resume_config_gen: u64,
    sync_runs_gen: u64,
    terminals: Vec<SweepTerminalInput>,
    resume_config: ConfigState,
    probe_cache: ProbeCache,
    idle_snapshot: IdleProbeSnapshot,
    projects_dir: Option<std::path::PathBuf>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct AskOpen {
    pub caller: Option<TerminalKey>,
    pub why: String,
    pub keep: bool,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum AskAction {
    StartTurn { keep: bool, why: Option<String> },
    PromptSent,
    FinishTurn(AskOutcome),
    Close,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum AskUpdated {
    NotAnAsk,
    Closed,
    Closing { ask: AskView, close_in_secs: u32 },
    Updated(AskView),
}

#[derive(Clone, Copy, Debug)]
enum AskInputBaseline {
    AwaitingPrompt {
        seen_input_at: Option<SystemTime>,
    },
    Watching {
        ignore_input_until: Option<SystemTime>,
        seen_input_at: Option<SystemTime>,
    },
}

impl AskInputBaseline {
    fn awaiting(seen_input_at: Option<SystemTime>) -> Self {
        Self::AwaitingPrompt { seen_input_at }
    }

    fn watching(ignore_input_until: Option<SystemTime>, seen_input_at: Option<SystemTime>) -> Self {
        Self::Watching {
            ignore_input_until,
            seen_input_at,
        }
    }

    fn note_input(&mut self, input_at: SystemTime) -> bool {
        match self {
            Self::AwaitingPrompt { seen_input_at } => {
                *seen_input_at = Some(match *seen_input_at {
                    Some(seen) => seen.max(input_at),
                    None => input_at,
                });
                false
            }
            Self::Watching {
                ignore_input_until,
                seen_input_at,
            } => {
                if ignore_input_until.is_some_and(|until| input_at <= until) {
                    *seen_input_at = Some(match *seen_input_at {
                        Some(seen) => seen.max(input_at),
                        None => input_at,
                    });
                    return false;
                }
                seen_input_at.is_none_or(|seen| input_at > seen)
            }
        }
    }

    fn is_user_input(self, input_at: SystemTime) -> bool {
        match self {
            Self::AwaitingPrompt { .. } => false,
            Self::Watching {
                ignore_input_until,
                seen_input_at,
            } => {
                if ignore_input_until.is_some_and(|until| input_at <= until) {
                    return false;
                }
                seen_input_at.is_none_or(|seen| input_at > seen)
            }
        }
    }
}

#[derive(Clone, Copy, PartialEq, Eq)]
pub enum MergedRow {
    Ready,
    Gone,
    Keep,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum FlowOpen {
    Step(Option<ViewId>),
    TakeOver,
}

impl FlowOpen {
    pub(crate) fn replaces(self) -> Option<ViewId> {
        match self {
            Self::Step(view) => view,
            Self::TakeOver => None,
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum TerminalPlacement {
    Tab,
    Split {
        beside: Option<TerminalKey>,
        towards: Towards,
    },
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct OpenedTerminal {
    pub view: ViewId,
    pub key: TerminalKey,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct RunningTerminal {
    pub key: TerminalKey,
    pub root_pid: crate::process::AgentPid,
    pub project_name: Option<SafeLabel>,
    pub worktree_name: Option<SafeLabel>,
    pub terminal_name: Option<SafeLabel>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Root {
    Clone(Dir),
    Git(Dir),
    Folder { dir: Dir, name: ProjectName },
}

impl Root {
    #[must_use]
    pub fn dir(&self) -> &Dir {
        match self {
            Root::Clone(dir) | Root::Git(dir) | Root::Folder { dir, .. } => dir,
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Rooted {
    pub dir: Dir,
    pub project: ProjectId,
    pub revision: projects::Revision,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Home {
    pub dir: Dir,
    pub project: ProjectId,
    pub project_name: String,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Stopped;

impl fmt::Display for Stopped {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("the layouts have stopped")
    }
}

impl std::error::Error for Stopped {}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Unrooted<Id> {
    Unkept(String),
    Unknown(Id),
}

impl fmt::Display for Unrooted<ProjectId> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Unrooted::Unkept(why) => f.write_str(why),
            Unrooted::Unknown(project) => write!(f, "no project has the id {project}"),
        }
    }
}

impl std::error::Error for Unrooted<ProjectId> {}

impl fmt::Display for Unrooted<WorktreeId> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Unrooted::Unkept(why) => f.write_str(why),
            Unrooted::Unknown(worktree) => write!(f, "no worktree has the id {worktree}"),
        }
    }
}

impl std::error::Error for Unrooted<WorktreeId> {}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum ShowRefused {
    TooManyClients,
    Unkept(String),
    UnknownWorktree(WorktreeId),
}

impl fmt::Display for ShowRefused {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            ShowRefused::TooManyClients => {
                write!(f, "{CLIENTS_MAX} clients show layouts, as many as may")
            }
            ShowRefused::Unkept(why) => f.write_str(why),
            ShowRefused::UnknownWorktree(worktree) => {
                write!(f, "no worktree has the id {worktree}")
            }
        }
    }
}

impl std::error::Error for ShowRefused {}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum ShowEnded {
    Unkept(String),
    TooSlow,
}

impl fmt::Display for ShowEnded {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            ShowEnded::Unkept(why) => f.write_str(why),
            ShowEnded::TooSlow => {
                write!(
                    f,
                    "the client read too slowly, with {ANSWERS_MAX} answers unread"
                )
            }
        }
    }
}

impl std::error::Error for ShowEnded {}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum HoldRefused {
    HolderLeft,
    Unkept(String),
    RunsInTerminal,
    UnknownTerminal(NonZeroU32),
    TooManyHolds,
}

impl fmt::Display for HoldRefused {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            HoldRefused::HolderLeft => f.write_str("the size holder left"),
            HoldRefused::Unkept(why) => f.write_str(why),
            HoldRefused::RunsInTerminal => {
                f.write_str("lune runs in this terminal, so the phone cannot hold its size")
            }
            HoldRefused::UnknownTerminal(id) => write!(f, "no layout holds terminal {id}"),
            HoldRefused::TooManyHolds => {
                write!(
                    f,
                    "{SIZE_HOLDS_MAX} terminals are held at once, as many as may"
                )
            }
        }
    }
}

impl std::error::Error for HoldRefused {}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum HoldEnded {
    Unkept(String),
    InvalidRequest(String),
}

impl fmt::Display for HoldEnded {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            HoldEnded::Unkept(why) | HoldEnded::InvalidRequest(why) => f.write_str(why),
        }
    }
}

impl std::error::Error for HoldEnded {}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Asked {
    Size(Size),
    Go(WorktreeId),
    Open {
        beside: Beside,
        opens: Opens,
    },
    OpenIn {
        folder: Dir,
        opens: Opens,
    },
    Welcome,
    Review,
    Findings,
    Dashboard,
    File(RelativePath),
    Board,
    Close(ViewId),
    Focus(Focus),
    Resize {
        sides: Sides,
        growth: layout::Growth,
    },
    Move(Step),
    Fullscreen,
    Arrange(Arranged),
    TakeBack(ViewId),
    TakeSize,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Beside {
    Alone,
    Largest,
    Focused,
    Towards(Towards),
    Tab,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum BesideLaid {
    Largest,
    Focused,
    Towards(Towards),
    Tab,
}

impl Beside {
    fn laid(self) -> Option<BesideLaid> {
        match self {
            Beside::Alone => None,
            Beside::Largest => Some(BesideLaid::Largest),
            Beside::Focused => Some(BesideLaid::Focused),
            Beside::Towards(towards) => Some(BesideLaid::Towards(towards)),
            Beside::Tab => Some(BesideLaid::Tab),
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Done {
    Quiet,
    Edged {
        direction: Direction,
        step: NonZeroU64,
    },
}

#[derive(Clone, Debug, PartialEq, Eq)]
enum OpensAt {
    Focused,
    Folder(Dir),
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Focus {
    Toward {
        direction: Direction,
        step: NonZeroU64,
    },
    Order(Order),
    View(ViewId),
    Tab(Order),
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Step {
    Direction(Direction),
    Order(Order),
}

impl Asked {
    pub fn of_api(event: show_request::Event) -> Result<Asked, String> {
        use show_request::Event;
        Ok(match event {
            Event::Hello(_) => return Err("a hello comes only first".to_owned()),
            Event::Size(size) => Asked::Size(size_of(Some(size))?),
            Event::Go(worktree) => Asked::Go(id("go", worktree).map(WorktreeId::new)?),
            Event::Open(show_request::Open { beside, opens }) => {
                use show_request::open::Beside as Said;
                let beside = match beside.ok_or("open: it says no side to open beside")? {
                    Said::Largest(()) => Beside::Largest,
                    Said::Focused(()) => Beside::Focused,
                    Said::Alone(()) => Beside::Alone,
                    Said::Tab(()) => Beside::Tab,
                    Said::Towards(towards) => Beside::Towards(towards_of(towards)?),
                };
                let opens = Opens::of_api(opens).map_err(|why| format!("open: {why}"))?;
                Asked::Open { beside, opens }
            }
            Event::OpenIn(show_request::OpenIn { folder, opens }) => Asked::OpenIn {
                folder: Dir::parse(&folder).map_err(|why| format!("open in: {why}"))?,
                opens: Opens::of_api(opens).map_err(|why| format!("open in: {why}"))?,
            },
            Event::Welcome(()) => Asked::Welcome,
            Event::Review(()) => Asked::Review,
            Event::Findings(()) => Asked::Findings,
            Event::Dashboard(()) => Asked::Dashboard,
            Event::File(show_request::File { path }) => {
                Asked::File(RelativePath::parse(path).map_err(|why| format!("file: {why}"))?)
            }
            Event::Board(()) => Asked::Board,
            Event::Close(view) => Asked::Close(id("close", view).map(ViewId::new)?),
            Event::Focus(show_request::Focus { to, step }) => {
                use show_request::focus::To;
                Asked::Focus(match to.ok_or("focus: it says no terminal to go to")? {
                    To::Direction(direction) => {
                        let direction = direction_of(direction)?;
                        let step = NonZeroU64::new(step).ok_or("focus: a step numbered 0")?;
                        Focus::Toward { direction, step }
                    }
                    To::Order(order) => Focus::Order(order_of(order)?),
                    To::View(view) => Focus::View(id("focus", view).map(ViewId::new)?),
                    To::Tab(order) => Focus::Tab(order_of(order)?),
                })
            }
            Event::Resize(show_request::Resize { sides, growth }) => {
                use show_request::resize;
                let growth = growth_of(growth)?;
                let sides = match sides.ok_or("resize: it says no side to move")? {
                    resize::Sides::Direction(direction) => Sides::One(direction_of(direction)?),
                    resize::Sides::Every(()) => Sides::Every,
                };
                Asked::Resize { sides, growth }
            }
            Event::Move(show_request::Move { to }) => {
                use show_request::r#move::To;
                Asked::Move(match to.ok_or("move: it says nowhere to move to")? {
                    To::Direction(direction) => Step::Direction(direction_of(direction)?),
                    To::Order(order) => Step::Order(order_of(order)?),
                })
            }
            Event::Fullscreen(()) => Asked::Fullscreen,
            Event::Arrange(said) => {
                Asked::Arrange(Arranged::said(said).map_err(|it| format!("arrange: {it}"))?)
            }
            Event::TakeBack(view) => Asked::TakeBack(id("take_back", view).map(ViewId::new)?),
            Event::TakeSize(()) => Asked::TakeSize,
        })
    }
}

pub fn size_of(size: Option<show_request::Size>) -> Result<Size, String> {
    let size = size.ok_or("it says no size")?;
    Size::of(size.columns, size.rows).map_err(|why| format!("size: {why}"))
}

pub fn id(field: &str, id: u64) -> Result<Id, String> {
    Id::of(id).ok_or_else(|| format!("{field}: no id is 0"))
}

fn towards_of(said: i32) -> Result<Towards, String> {
    use show_request::Towards as Said;
    match Said::try_from(said) {
        Ok(Said::Right) => Ok(Towards::Right),
        Ok(Said::Down) => Ok(Towards::Down),
        Ok(Said::Unspecified) | Err(_) => Err("open: no side it knows to open towards".to_owned()),
    }
}

pub(crate) fn direction_of(said: i32) -> Result<Direction, String> {
    use show_request::Direction as Said;
    match Said::try_from(said) {
        Ok(Said::Left) => Ok(Direction::Left),
        Ok(Said::Right) => Ok(Direction::Right),
        Ok(Said::Up) => Ok(Direction::Up),
        Ok(Said::Down) => Ok(Direction::Down),
        Ok(Said::Unspecified) | Err(_) => Err("no direction it knows".to_owned()),
    }
}

fn growth_of(said: i32) -> Result<layout::Growth, String> {
    use show_request::Growth as Said;
    match Said::try_from(said) {
        Ok(Said::Grow) => Ok(layout::Growth::Grow),
        Ok(Said::Shrink) => Ok(layout::Growth::Shrink),
        Ok(Said::Unspecified) | Err(_) => Err("resize: it says neither grow nor shrink".to_owned()),
    }
}

fn order_of(said: i32) -> Result<Order, String> {
    use show_request::Order as Said;
    match Said::try_from(said) {
        Ok(Said::Next) => Ok(Order::Next),
        Ok(Said::Previous) => Ok(Order::Previous),
        Ok(Said::Unspecified) | Err(_) => Err("no order it knows".to_owned()),
    }
}

pub fn ask<T>(
    layouts: &SyncSender<Command>,
    question: impl FnOnce(oneshot::Sender<T>) -> Command,
) -> Option<T> {
    let (answer, answered) = oneshot::channel();
    layouts.send(question(answer)).ok()?;
    answered.blocking_recv().ok()
}

fn log_ships(store: &mut Store, steps: &BTreeMap<WorktreeId, ViewId>) {
    for (&worktree, &view) in steps {
        let runs_a_step = store.projects().is_some_and(|projects| {
            projects.holding_terminal(view).is_some_and(|(held_in, _)| {
                held_in.id() == worktree && held_in.layout().as_layout().ship_log().is_none()
            })
        });
        if !runs_a_step {
            continue;
        }
        if let Err(failed) = store.change(Change::LogShip { view }) {
            let why = failed.said();
            log::say(&format!(
                "worktree {worktree} does not show its ship's log: {why}"
            ));
        }
    }
}

pub fn start(
    core: SyncSender<Core>,
    mut store: Store,
    saved_steps: &BTreeMap<WorktreeId, ViewId>,
    follower: SyncSender<()>,
    sweep: Duration,
) -> io::Result<SyncSender<Command>> {
    let (send, commands) = mpsc::sync_channel(COMMANDS_MAX);
    let errands = Errands::start();
    let calls = Calls::start(send.clone())?;
    let resume_config = resume_config::load();
    match &resume_config {
        ConfigState::Loaded(config) => {
            for warning in &config.warnings {
                log::say(&format!("resume config: {warning}"));
            }
        }
        ConfigState::Incomplete {
            error, warnings, ..
        } => {
            log::say(&format!(
                "resume config failed to load (program resume disabled): {error}"
            ));
            for warning in warnings {
                log::say(&format!("resume config: {warning}"));
            }
        }
    }
    let (mut resume_store, resume_store_warning) = ResumeStore::open(store.projects().is_some());
    if let Some(why) = resume_store_warning {
        log::say(&format!("resume records: {why}"));
    }
    let sleep_config = sleep::config::load();
    if let Some(warning) = sleep_config.warning() {
        log::say(&format!("sleep config: {warning}"));
    }
    let (mut sleep_store, sleep_store_warning) = SleepStore::open(store.projects().is_some());
    if let Some(why) = sleep_store_warning {
        log::say(&format!("sleep records: {why}"));
    }
    let mut homes = Homes::start(HOME_LOOK)?;
    log_ships(&mut store, saved_steps);
    let trust = if store.projects().is_some() {
        crate::trust::TrustStore::system()
    } else {
        crate::trust::TrustStore::disabled()
    };
    if let Some(projects) = store.projects() {
        let known_worktrees: Vec<Dir> = projects.worktree_folders().collect();
        if let Err(error) = trust.backfill_once(&known_worktrees) {
            log::say(&format!("trust backfill: {error}"));
        }
        let live: BTreeSet<ViewId> = projects
            .terminals()
            .map(|(_, terminal)| terminal.id().view())
            .collect();
        if resume_store.unkept().is_none() {
            match resume_store.retain_views(&live) {
                Ok(0) => {}
                Ok(removed) => {
                    log::say(&format!(
                        "resume records: pruned {removed} orphaned resume record(s)"
                    ));
                }
                Err(why) => log::say(&format!("resume records: {why}")),
            }
        }
        if sleep_store.unkept().is_none() {
            let keep: BTreeSet<ViewId> = if resume_store.unkept().is_none() {
                live.iter()
                    .copied()
                    .filter(|&view| resume_store.get(view).is_some())
                    .collect()
            } else {
                log::say(
                    "sleep records: resume records are unkept, keeping sleep records for live views",
                );
                live
            };
            match sleep_store.retain_views(&keep) {
                Ok(0) => {}
                Ok(removed) => {
                    log::say(&format!(
                        "sleep records: pruned {removed} orphaned sleep record(s)"
                    ));
                }
                Err(why) => log::say(&format!("sleep records: {why}")),
            }
        }
        homes.seed(projects);
    }
    let agent_restart_wave = if resume_store.has_working_pending() {
        if core.send(Core::RestartAgentsPending).is_err() {
            log::say("layouts could not tell core that agent restart recovery started");
        }
        Some(AgentRestartWave::default())
    } else {
        None
    };
    let layouts = Layouts {
        store,
        core,
        self_tx: send.clone(),
        follower,
        calls,
        awaiting: Awaiting::default(),
        errands,
        homes,
        clients: BTreeMap::new(),
        worktree_sizing: BTreeMap::new(),
        arrivals: 0,
        hold_arrivals: 0,
        known: BTreeMap::new(),
        listed: BTreeMap::new(),
        listed_watermark: None,
        looked: false,
        restore_round: BTreeSet::new(),
        restore_last_at: None,
        restore_attempts: Attempts::default(),
        told: None,
        troubles: Troubles::default(),
        shell: shells::your_shell(),
        resume_config,
        resume_store,
        resume_synth: Synthesizer::default(),
        sleep_config,
        sleep_store,
        slept: BTreeSet::new(),
        idle_tracker: IdleTracker::default(),
        flows: None,
        pending_mux_lost: BTreeSet::new(),
        pending_flow_exits: BTreeMap::new(),
        pending_continues: BTreeMap::new(),
        agent_restart_wave,
        continue_workers: Arc::new(AtomicUsize::new(0)),
        sweep_in_flight: false,
        resume_config_gen: 0,
        sync_runs_gen: 0,
        closed_views: VecDeque::with_capacity(CLOSED_VIEWS_MAX),
        ship_logs_wanted: BTreeSet::new(),
        closing_asks: BTreeMap::new(),
        ask_input_baselines: BTreeMap::new(),
        trust,
        mcp_runtime: McpRuntime::System,
        mcp_artifacts: BTreeMap::new(),
    };
    let thread = thread::Builder::new().name("layouts".to_owned());
    thread.spawn(move || run(layouts, &commands, sweep))?;
    Ok(send)
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum McpRuntime {
    System,
    Disabled,
}

struct Layouts {
    store: Store,
    core: SyncSender<Core>,
    self_tx: SyncSender<Command>,
    follower: SyncSender<()>,
    calls: Calls,
    awaiting: Awaiting,
    errands: Errands,
    homes: Homes,
    clients: BTreeMap<ClientId, Client>,
    worktree_sizing: BTreeMap<WorktreeId, WorktreeSizing>,
    arrivals: u64,
    hold_arrivals: u64,
    known: BTreeMap<TerminalViewId, Known>,
    listed: BTreeMap<TerminalKey, server::Terminal>,
    listed_watermark: Option<PlacedWatermark>,
    looked: bool,
    restore_round: BTreeSet<TerminalViewId>,
    restore_last_at: Option<Instant>,
    restore_attempts: Attempts,
    told: Option<BTreeMap<ViewId, Located>>,
    troubles: Troubles,
    shell: Shell,
    resume_config: ConfigState,
    resume_store: ResumeStore,
    resume_synth: Synthesizer,
    sleep_config: SleepConfig,
    sleep_store: SleepStore,
    slept: BTreeSet<TerminalKey>,
    idle_tracker: IdleTracker,
    flows: Option<SyncSender<crate::flows::Command>>,
    pending_mux_lost: BTreeSet<ViewId>,
    pending_flow_exits: BTreeMap<ViewId, lune_domain::flows::TerminalExit>,
    pending_continues: BTreeMap<TerminalViewId, PendingContinue>,
    agent_restart_wave: Option<AgentRestartWave>,
    continue_workers: Arc<AtomicUsize>,
    sweep_in_flight: bool,
    resume_config_gen: u64,
    sync_runs_gen: u64,
    closed_views: VecDeque<ClosedView>,
    ship_logs_wanted: BTreeSet<WorktreeId>,
    closing_asks: BTreeMap<ViewId, Instant>,
    ask_input_baselines: BTreeMap<ViewId, AskInputBaseline>,
    trust: crate::trust::TrustStore,
    mcp_runtime: McpRuntime,
    mcp_artifacts: BTreeMap<TerminalViewId, crate::mcp::EphemeralFile>,
}

#[derive(Default)]
struct AgentRestartWave {
    resumed: usize,
    failed: Vec<RestartFailure>,
}

struct ContinueSpec {
    label: String,
    program: String,
    harness: Option<Harness>,
}

enum ContinuePlan {
    Deliver(ContinueSpec),
    Skipped { label: String, reason: String },
}

struct PendingContinue {
    key: TerminalKey,
    label: String,
    program: String,
    harness: Option<Harness>,
    started_at: Instant,
    deadline: Instant,
    saw_agent: bool,
    sending: bool,
}

struct ContinueWorkerGuard {
    workers: Arc<AtomicUsize>,
    tx: SyncSender<Command>,
    terminal: TerminalViewId,
    key: TerminalKey,
    finished: bool,
}

impl ContinueWorkerGuard {
    fn finish(mut self, outcome: Result<(), crate::answers::ContinueSkip>) {
        self.finished = true;
        let prev = self.workers.fetch_sub(1, Ordering::AcqRel);
        assert!(prev > 0, "continue worker counter never underflows");
        let _ = self.tx.send(Command::ContinueFinished {
            terminal: self.terminal,
            key: self.key,
            outcome,
        });
    }
}

impl Drop for ContinueWorkerGuard {
    fn drop(&mut self) {
        if self.finished {
            return;
        }
        let prev = self.workers.fetch_sub(1, Ordering::AcqRel);
        assert!(prev > 0, "continue worker counter never underflows");
        let _ = self.tx.send(Command::ContinueFinished {
            terminal: self.terminal,
            key: self.key,
            outcome: Err(crate::answers::ContinueSkip::Failed(
                "continue worker ended unexpectedly".to_owned(),
            )),
        });
    }
}

struct SweepWorkerGuard {
    tx: Option<SyncSender<Command>>,
}

impl SweepWorkerGuard {
    fn finish(mut self, outcome: SweepWorkerOutcome) {
        let tx = self.tx.take().expect("sweep worker finishes once");
        let _ = tx.send(Command::SweepFinished(outcome));
    }
}

impl Drop for SweepWorkerGuard {
    fn drop(&mut self) {
        let Some(tx) = self.tx.take() else {
            return;
        };
        let _ = tx.send(Command::SweepFinished(SweepWorkerOutcome::WorkerFailed));
    }
}

#[derive(Clone, Debug)]
struct ClosedView {
    place: ClosedPlace,
    kind: ClosedKind,
}

#[derive(Clone, Debug)]
enum ClosedPlace {
    Folder {
        project: ProjectId,
        worktree: WorktreeId,
    },
    Clone {
        project: ProjectId,
        worktree: WorktreeId,
        subfolder: Subfolder,
        worktree_name: Option<Name>,
    },
    Git {
        project: ProjectId,
        worktree: WorktreeId,
        folder: Dir,
        worktree_name: Option<Name>,
    },
}

impl ClosedPlace {
    fn project(&self) -> ProjectId {
        match self {
            ClosedPlace::Folder { project, .. }
            | ClosedPlace::Clone { project, .. }
            | ClosedPlace::Git { project, .. } => *project,
        }
    }

    fn worktree(&self) -> WorktreeId {
        match self {
            ClosedPlace::Folder { worktree, .. }
            | ClosedPlace::Clone { worktree, .. }
            | ClosedPlace::Git { worktree, .. } => *worktree,
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
struct PendingResume {
    source: RecordSource,
    record: OwnedResumeRecord,
}

#[derive(Clone, Debug)]
struct ClosedTerminal {
    folder: Dir,
    runs: Runs,
    name: Option<Name>,
    resume: Option<PendingResume>,
}

#[derive(Clone, Copy, Debug)]
enum TabView {
    Findings,
    Dashboard,
    Board,
}

impl TabView {
    fn is(self, view: &View) -> bool {
        match self {
            TabView::Findings => matches!(view, View::Findings(_)),
            TabView::Dashboard => matches!(view, View::Dashboard(_)),
            TabView::Board => matches!(view, View::Board(_)),
        }
    }

    fn view(self, id: ViewId) -> View {
        match self {
            TabView::Findings => View::Findings(id),
            TabView::Dashboard => View::Dashboard(id),
            TabView::Board => View::Board(id),
        }
    }
}

fn non_terminal_label(view: &View) -> &'static str {
    match view {
        View::Terminal(_) => unreachable!("a terminal view opens through open"),
        View::Welcome(_) => "welcome",
        View::Review(_) => "review",
        View::Findings(_) => "findings",
        View::Dashboard(_) => "dashboard",
        View::File { .. } => "file",
        View::Board(_) => "board",
    }
}

#[derive(Clone, Debug)]
enum ClosedKind {
    Terminal(Box<ClosedTerminal>),
    Review,
    Findings,
    Dashboard,
    File(RelativePath),
    Board,
    Welcome,
}

enum PreparedTarget {
    ExistingEmpty {
        worktree: WorktreeId,
        size: Size,
    },
    ExistingLaid {
        worktree: WorktreeId,
        size: Size,
        focus: Option<ViewId>,
    },
    ReopenClone {
        project: ProjectId,
        listed: Listed,
        subfolder: Subfolder,
        name: Option<Name>,
    },
    ReopenGit {
        project: ProjectId,
        listed: Listed,
        folder: Dir,
        name: Option<Name>,
    },
}

struct PreparedTerminal {
    spawn_folder: Dir,
    changed_folder: bool,
    runs: Runs,
    name: Option<Name>,
    resume: Option<PendingResume>,
}

enum PreparedKind {
    Terminal(Box<PreparedTerminal>),
    Review,
    Findings,
    Dashboard,
    File(RelativePath),
    Board,
    Welcome,
}

struct PreparedRevive {
    target: PreparedTarget,
    kind: PreparedKind,
}

enum TargetResolution {
    Ready(PreparedRevive),
    Gone,
}

enum RevivedWorktree {
    Reopened(WorktreeId),
    Existing(WorktreeId),
}

impl RevivedWorktree {
    fn id(&self) -> WorktreeId {
        match self {
            RevivedWorktree::Reopened(worktree) | RevivedWorktree::Existing(worktree) => *worktree,
        }
    }

    fn outcome(&self, view: ViewId) -> Outcome {
        match self {
            RevivedWorktree::Reopened(worktree) => Outcome::Worktree {
                worktree: *worktree,
                opened: Some(view),
            },
            RevivedWorktree::Existing(worktree) => Outcome::Found {
                worktree: *worktree,
                opened: Some(projects::Opened::View(view)),
            },
        }
    }
}

struct RevivedView {
    worktree: RevivedWorktree,
    view: ViewId,
}

enum Revived {
    Now(RevivedView),
    Later {
        restoring: Pending<MakeCall, Restoring>,
        worktree: RevivedWorktree,
        staged: bool,
    },
}

enum ReviveFailure {
    Requeue(Failed),
    KeptInLayout(String),
}

struct TerminalSnapshot {
    folder: Dir,
    runs: Runs,
    keeps_restored: bool,
}

type Answering = oneshot::Sender<Result<Changed, Failed>>;

#[must_use]
struct Pending<C, T> {
    call: C,
    then: T,
}

enum OnMade {
    Open(Opening, Opener),
    Restore(Restoring, Remaker),
}

impl OnMade {
    fn terminal(&self) -> TerminalViewId {
        match self {
            OnMade::Open(opening, _) => opening.terminal,
            OnMade::Restore(restoring, _) => restoring.terminal,
        }
    }

    fn in_round(&self) -> bool {
        match self {
            OnMade::Open(..) | OnMade::Restore(_, Remaker::Revive(..)) => false,
            OnMade::Restore(_, Remaker::Round) => true,
        }
    }
}

struct Making {
    call: MakeCall,
    then: OnMade,
}

enum Shutting {
    Worktree(WorktreeClosing, Answering),
    Project(ProjectClosing, Answering),
}

impl Shutting {
    fn terminals(&self) -> &[TerminalViewId] {
        match self {
            Shutting::Worktree(closing, _) => &closing.terminals,
            Shutting::Project(closing, _) => &closing.terminals,
        }
    }

    fn shuts_worktree(&self, worktree: WorktreeId) -> bool {
        match self {
            Shutting::Worktree(closing, _) => closing.worktree == worktree,
            Shutting::Project(closing, _) => closing.worktrees.contains(&worktree),
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum AfterSleep {
    StayAsleep,
    WakeNow,
}

struct PuttingToSleep {
    terminal: TerminalViewId,
    key: TerminalKey,
    asleep: Asleep,
    then: AfterSleep,
    asks_left: u32,
}

#[derive(Default)]
struct Awaiting {
    making: BTreeMap<TerminalViewId, Making>,
    closing: BTreeMap<CloseCall, (ViewClosing, Asker)>,
    shutting: BTreeMap<ShutCall, Shutting>,
    reaping: BTreeMap<ReapCall, TerminalKey>,
    sleeping: BTreeMap<SleepCall, PuttingToSleep>,
    looking: Option<(TagsCall, BTreeMap<ViewId, TerminalViewId>)>,
}

impl Awaiting {
    fn len(&self) -> usize {
        let looking = usize::from(self.looking.is_some());
        self.making.len()
            + self.closing.len()
            + self.shutting.len()
            + self.reaping.len()
            + self.sleeping.len()
            + looking
    }

    fn makes(&self, terminal: TerminalViewId) -> bool {
        self.making.contains_key(&terminal)
    }

    fn sleeps(&self, terminal: TerminalViewId) -> bool {
        self.going_to_sleep(terminal).is_some()
    }

    fn going_to_sleep(&self, terminal: TerminalViewId) -> Option<&Asleep> {
        let mut putting = self.sleeping.values();
        let putting = putting.find(|it| it.terminal == terminal);
        putting.map(|it| &it.asleep)
    }

    fn sleeping_mut(&mut self, terminal: TerminalViewId) -> Option<&mut PuttingToSleep> {
        self.sleeping
            .values_mut()
            .find(|it| it.terminal == terminal)
    }

    fn restoring(&self) -> usize {
        let restoring = self.making.values();
        let restoring = restoring.filter(|making| making.then.in_round());
        let restoring = restoring.count();
        assert!(
            restoring <= RESTORES_PER_PASS,
            "a round has at most {RESTORES_PER_PASS} terminals made at once"
        );
        restoring
    }

    fn closes(&self, terminal: TerminalViewId) -> bool {
        let closes_view = self.closing.values();
        let closes_view = closes_view.map(|(closing, _)| slice::from_ref(&closing.terminal));
        let shuts = self.shutting.values().map(Shutting::terminals);
        closes_view
            .chain(shuts)
            .any(|terminals| terminals.contains(&terminal))
    }

    fn shuts_worktree(&self, worktree: WorktreeId) -> bool {
        self.shutting
            .values()
            .any(|shutting| shutting.shuts_worktree(worktree))
    }

    fn unshown(&self) -> impl Iterator<Item = TerminalViewId> + '_ {
        let made = self.making.iter();
        let made = made.filter(|(_, making)| !making.then.in_round());
        let made = made.map(|(terminal, _)| *terminal);
        let closed = self.closing.values().map(|(closing, _)| closing.terminal);
        let shut = self
            .shutting
            .values()
            .flat_map(Shutting::terminals)
            .copied();
        made.chain(closed).chain(shut)
    }
}

#[derive(Clone, Copy)]
struct Opening {
    terminal: TerminalViewId,
    inner: Size,
}

enum OrchestratorOutcome {
    Ready(crate::orchestrators::OpenedOrchestrator),
    Opening {
        pending: Pending<MakeCall, Opening>,
        opened: crate::orchestrators::OpenedOrchestrator,
    },
}

enum ExistingOrchestrator {
    Reused(crate::orchestrators::OpenedOrchestrator),
    Replaced(ViewId),
}

enum MainWorktree {
    Open(WorktreeId),
    Unopened(Dir),
}

fn default_branch_subfolder(project_dir: &Dir) -> Option<String> {
    let head_path = Path::new(project_dir.as_str()).join(BARE).join("HEAD");
    let text = std::fs::read_to_string(head_path).ok()?;
    let trimmed = text.trim();
    let branch = trimmed.strip_prefix("ref: refs/heads/")?;
    (!branch.is_empty()).then(|| branch.to_owned())
}

#[derive(Clone, Debug)]
pub enum RestartOrchestratorReply {
    Started(crate::orchestrators::OpenedOrchestrator),
    StillLive,
    Closed,
}

enum RestartStart {
    Done(RestartOrchestratorReply),
    Opening {
        pending: Pending<MakeCall, Opening>,
        replaces: ViewId,
        opened: crate::orchestrators::OpenedOrchestrator,
    },
}

enum Opener {
    Client(ClientId),
    Flow {
        replaces: Option<ViewId>,
        answer: oneshot::Sender<Result<ViewId, String>>,
    },
    Orchestrator {
        opened: crate::orchestrators::OpenedOrchestrator,
        answer: oneshot::Sender<Result<crate::orchestrators::OpenedOrchestrator, String>>,
    },
    RestartOrchestrator {
        replaces: ViewId,
        opened: crate::orchestrators::OpenedOrchestrator,
        answer: oneshot::Sender<Result<RestartOrchestratorReply, String>>,
    },
    Terminal {
        answer: oneshot::Sender<Result<OpenedTerminal, String>>,
    },
    Change(ChangeOpens, Answering),
}

enum ChangeOpens {
    First(FirstOpens),
    Found(WorktreeId),
}

#[derive(Clone, Copy)]
struct FirstOpens {
    worktree: WorktreeId,
    project: ProjectId,
    made_with_it: bool,
}

struct Restoring {
    terminal: TerminalViewId,
    inner: Size,
    restore: Option<Restore>,
    care: Aftercare,
    continue_plan: Option<ContinuePlan>,
}

enum Restore {
    Typing(Line),
    Resuming,
}

impl Restore {
    fn restored_at(self, at: Instant) -> Restored {
        match self {
            Restore::Typing(line) => Restored::Typing {
                line,
                due: at + TYPING_WAIT,
                by: at + TYPING_WAIT_MAX,
            },
            Restore::Resuming => Restored::Resuming {
                deadline: at + RESTORE_SETTLE,
            },
        }
    }
}

struct Aftercare {
    forget_home: bool,
    clear_resume: bool,
    ran: Option<AftercareRan>,
}

enum AftercareRan {
    Shell { folder: Dir },
    Unrun { folder: Dir, line: Line },
}

enum Remaker {
    Round,
    Revive(Box<Revival>, Answering),
}

struct Revival {
    entry: ClosedView,
    worktree: RevivedWorktree,
    staged: bool,
}

struct ViewClosing {
    view: ViewId,
    terminal: TerminalViewId,
    recalled: Recalled,
}

enum Asker {
    Client(ClientId),
    Change(Answering),
    Flow,
    AskAutoClose,
    AskClose(oneshot::Sender<Result<AskUpdated, String>>),
    Replaced {
        opened: Result<ViewId, String>,
        answer: oneshot::Sender<Result<ViewId, String>>,
    },
}

struct WorktreeClosing {
    worktree: WorktreeId,
    terminals: Vec<TerminalViewId>,
    snapshots: Vec<ClosedView>,
}

struct ProjectClosing {
    project: ProjectId,
    worktrees: Vec<WorktreeId>,
    terminals: Vec<TerminalViewId>,
}

enum Closes {
    Now,
    Later(Pending<CloseCall, ViewClosing>),
}

enum Changing {
    Done(Outcome),
    Opening(Pending<MakeCall, Opening>, ChangeOpens),
    Reviving(Pending<MakeCall, Restoring>, Box<Revival>),
    ClosingView(Pending<CloseCall, ViewClosing>),
    ClosingWorktree(Pending<ShutCall, WorktreeClosing>),
    ClosingProject(Pending<ShutCall, ProjectClosing>),
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum ClientAsks {
    Unnumbered,
    Numbered(AskNumber),
}

impl ClientAsks {
    fn start(asked_number: Option<AskNumber>) -> ClientAsks {
        asked_number.map_or(ClientAsks::Unnumbered, ClientAsks::Numbered)
    }

    fn last(self) -> Option<AskNumber> {
        match self {
            ClientAsks::Unnumbered => None,
            ClientAsks::Numbered(last) => Some(last),
        }
    }

    fn hear(&mut self, asked_number: Option<AskNumber>) -> Result<(), String> {
        match (*self, asked_number) {
            (ClientAsks::Unnumbered | ClientAsks::Numbered(_), None) => Ok(()),
            (ClientAsks::Unnumbered, Some(number)) => {
                Err(format!("asked {} after unnumbered hello", number.get()))
            }
            (ClientAsks::Numbered(last), Some(number)) if number > last => {
                *self = ClientAsks::Numbered(number);
                Ok(())
            }
            (ClientAsks::Numbered(last), Some(number)) => Err(format!(
                "asked {} did not advance past {}",
                number.get(),
                last.get()
            )),
        }
    }
}

enum ClientPlace {
    Showing {
        worktree: WorktreeId,
        focus: Option<ViewId>,
        laid_said: Option<show_response::Laid>,
    },
    Stranded {
        left: WorktreeId,
    },
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct WorktreeSizing {
    size: Size,
    owner: Option<ClientId>,
    last_machine: Option<MachineId>,
}

struct Arrival {
    worktree: WorktreeId,
    size: Size,
    runs_in: Option<TerminalKey>,
    machine: Option<MachineId>,
    again: bool,
    asked_number: Option<AskNumber>,
    out: Out,
}

#[derive(Clone, Copy)]
struct LaidFor {
    size: Size,
    focus: Option<ViewId>,
    owns_size: bool,
}

struct Client {
    size: Size,
    runs_in: Option<TerminalKey>,
    machine: Option<MachineId>,
    out: Out,
    heard: ClientAsks,
    echoed: Option<AskNumber>,
    place: ClientPlace,
}

impl Client {
    fn showing(&self) -> Option<(WorktreeId, Option<ViewId>)> {
        match self.place {
            ClientPlace::Showing {
                worktree, focus, ..
            } => Some((worktree, focus)),
            ClientPlace::Stranded { .. } => None,
        }
    }

    fn showing_worktree(&self, worktree: WorktreeId) -> bool {
        matches!(self.place, ClientPlace::Showing { worktree: shown, .. } if shown == worktree)
    }
}

struct Known {
    key: TerminalKey,
    heard: Heard,
    settled: Option<Size>,
    remade: Option<Remade>,
    sizing: TerminalSizing,
}

#[derive(Default)]
enum TerminalSizing {
    #[default]
    Desktop,
    Phone(SizeHold),
    Restoring(Size),
}

struct SizeHold {
    id: HoldId,
    size: Size,
    previous: Option<Size>,
    out: HoldOut,
}

impl SizeHold {
    fn taken_back(self) -> Option<Size> {
        end_hold(
            &self.out,
            Ok(api::HoldSizeResponse {
                event: Some(api::hold_size_response::Event::TakenBack(())),
            }),
        );
        self.previous
    }

    fn closed(self) {
        end_hold(
            &self.out,
            Ok(api::HoldSizeResponse {
                event: Some(api::hold_size_response::Event::Closed(())),
            }),
        );
    }

    fn failed(self, error: HoldEnded) {
        end_hold(&self.out, Err(error));
    }

    fn released(self, error: Option<HoldEnded>) -> Option<Size> {
        if let Some(error) = error {
            end_hold(&self.out, Err(error));
        }
        self.previous
    }
}

impl Known {
    fn close_hold(self) {
        if let TerminalSizing::Phone(hold) = self.sizing {
            hold.closed();
        }
    }

    fn phone_hold(&self) -> Option<&SizeHold> {
        match &self.sizing {
            TerminalSizing::Phone(hold) => Some(hold),
            TerminalSizing::Desktop | TerminalSizing::Restoring(_) => None,
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum HeardMade {
    Kept,
    Ended,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Heard {
    Made {
        at: Instant,
        mux: Option<MuxInstance>,
    },
    Seen,
}

impl Known {
    fn made_since(&self, since: Instant) -> bool {
        match self.heard {
            Heard::Made { at, .. } => at >= since,
            Heard::Seen => false,
        }
    }

    fn covered_by(&self, watermark: Option<PlacedWatermark>) -> bool {
        match (self.heard, watermark) {
            (Heard::Made { mux, .. }, Some(watermark)) => watermark.covers(mux, self.key),
            _ => false,
        }
    }
}

fn ended_before_answer(terminal: TerminalViewId) -> String {
    format!("terminal {terminal} ended before lune-mux answered")
}

#[derive(Clone, Debug, PartialEq, Eq)]
struct Remade {
    at: Instant,
    restored: Option<Restored>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
enum Restored {
    Typing {
        line: Line,
        due: Instant,
        by: Instant,
    },
    Resuming {
        deadline: Instant,
    },
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Paste {
    Now,
    Later,
    Never,
}

#[derive(Default)]
struct Attempts {
    failures: BTreeMap<ViewId, u32>,
}

impl Attempts {
    fn wanted(&self, terminal: ViewId) -> bool {
        self.failures
            .get(&terminal)
            .is_none_or(|count| *count < RESTORE_ATTEMPTS_MAX)
    }

    fn failed(&mut self, terminal: ViewId, why: &str) -> String {
        let count = self.charged(terminal);
        if count < RESTORE_ATTEMPTS_MAX {
            let attempt = format!("attempt {count} of {RESTORE_ATTEMPTS_MAX}");
            format!("terminal {terminal} is not restored, on {attempt}: {why}")
        } else {
            let given_up = format!("given up after {RESTORE_ATTEMPTS_MAX} attempts");
            format!("terminal {terminal} is not restored, and is {given_up}: {why}")
        }
    }

    fn crashed(&mut self, terminal: ViewId, after: Duration) -> String {
        let count = self.charged(terminal);
        let secs = after.as_secs();
        let ended = format!("lune-mux ended {secs}s after terminal {terminal} was restored");
        if count < RESTORE_ATTEMPTS_MAX {
            format!("{ended}, which counts as attempt {count} of {RESTORE_ATTEMPTS_MAX}")
        } else {
            format!("{ended}, and it is given up after {RESTORE_ATTEMPTS_MAX} attempts")
        }
    }

    fn settled(&mut self, terminal: ViewId) {
        self.failures.remove(&terminal);
    }

    fn charged(&mut self, terminal: ViewId) -> u32 {
        assert!(
            self.wanted(terminal),
            "terminal {terminal}, given up, is not restored again"
        );
        let count = self.failures.entry(terminal).or_insert(0);
        *count += 1;
        assert!(
            *count <= RESTORE_ATTEMPTS_MAX,
            "no terminal is tried past the attempts"
        );
        *count
    }

    fn retain(&mut self, unsettled: impl Fn(ViewId) -> bool) {
        self.failures.retain(|terminal, _| unsettled(*terminal));
        assert!(
            self.failures.len() <= VIEWS_MAX,
            "no more failures than terminals"
        );
    }
}

fn run(mut layouts: Layouts, commands: &Receiver<Command>, sweep: Duration) {
    let mut swept = Instant::now();
    loop {
        assert_eq!(
            layouts.awaiting.len(),
            layouts.calls.out(),
            "each call out to lune-mux is awaited once"
        );
        let restoring = !layouts.restore_round.is_empty() && layouts.restore_room();
        let now = Instant::now();
        let mut wait = if restoring {
            Duration::ZERO
        } else if !layouts.pending_continues.is_empty() {
            sweep.saturating_sub(swept.elapsed()).min(CONTINUE_POLL)
        } else {
            sweep.saturating_sub(swept.elapsed())
        };
        if let Some(ask_due) = layouts.closing_asks.values().min().copied() {
            wait = wait.min(ask_due.saturating_duration_since(now));
        }
        match commands.recv_timeout(wait) {
            Ok(command) => layouts.heard(command),
            Err(RecvTimeoutError::Timeout) => {}
            Err(RecvTimeoutError::Disconnected) => {
                layouts.rehome_spotted();
                layouts.flushed();
                return;
            }
        }
        layouts.answered();
        layouts.rehome_spotted();
        let now = Instant::now();
        layouts.reconcile_closing_asks(now);
        layouts.close_due_asks(now);
        if swept.elapsed() >= sweep {
            layouts.sweep_runs_and_sleep();
            layouts.reconcile_ship_logs();
            layouts.rehome_due();
            layouts.flushed();
            swept = Instant::now();
        }
        layouts.unrun();
        layouts.restore();
        layouts.type_due();
        layouts.continue_due();
        layouts.settle();
        layouts.flush_flow_exits();
        layouts.tell_core();
        layouts.troubles.done();
    }
}

impl Layouts {
    fn heard(&mut self, command: Command) {
        match command {
            Command::Change { change, answer } => {
                let changing = match change {
                    Ask::Change(change) => self.changed_opening(change),
                    Ask::CloseWorktree { worktree, seen } => self.close_worktree(worktree, &seen),
                    Ask::CloseProject {
                        project,
                        worktrees,
                        seen,
                    } => self.close_project(project, &worktrees, &seen),
                    Ask::Bring { worktree, from } => self.bring(worktree, from).map(|taken| {
                        Changing::Done(match taken {
                            Some(worktree) => Outcome::Taken {
                                worktree,
                                opened: None,
                            },
                            None => Outcome::Untaken { opened: None },
                        })
                    }),
                    Ask::RenameByKey { terminal, to } => {
                        self.terminal_by_key(terminal).and_then(|id| {
                            self.changed_opening(Change::RenameTerminal {
                                terminal: id.view(),
                                to,
                            })
                        })
                    }
                    Ask::CloseView(key) => self.close_view(key),
                    Ask::ReviveView => self.revive_view(),
                    Ask::SleepView(view) => self.sleep_view(view),
                    Ask::WakeView(view) => self.wake_view(view),
                    Ask::MoveView { view, worktree } => self.move_view(view, worktree),
                };
                self.changing(changing, answer);
            }
            Command::Came {
                worktree,
                size,
                runs_in,
                machine,
                again,
                asked_number,
                out,
                answer,
            } => {
                let _ = answer.send(self.came(Arrival {
                    worktree,
                    size,
                    runs_in,
                    machine,
                    again,
                    asked_number,
                    out,
                }));
            }
            Command::Asked {
                client,
                asked_number,
                asked,
            } => {
                let Some(held) = self.clients.get_mut(&client) else {
                    return;
                };
                let stranded = matches!(held.place, ClientPlace::Stranded { .. });
                let heard_ok = held.heard.hear(asked_number);
                if stranded {
                    self.asked_stranded(client, asked_number, heard_ok.and(asked));
                    return;
                }
                let event = match heard_ok
                    .and(asked)
                    .and_then(|asked| self.asked(client, asked))
                {
                    Ok(Done::Quiet) => return,
                    Ok(Done::Edged { direction, step }) => {
                        let (worktree, _) = self.clients[&client]
                            .showing()
                            .expect("a showing client edged");
                        let direction = direction_said(direction).into();
                        let step = step.get();
                        let edged = show_response::Edged {
                            worktree: worktree.get(),
                            direction,
                            step,
                        };
                        show_response::Event::Edged(edged)
                    }
                    Err(why) => show_response::Event::Refused(why),
                };
                assert!(self.clients.contains_key(&client), "a client asked is held");
                self.tell(client, event);
            }
            Command::Left(client) => {
                self.remove_client(client);
            }
            Command::HoldSize {
                terminal,
                size,
                out,
                answer,
            } => {
                let held = self.hold_size(terminal, size, out);
                if let Err(Ok(holder)) = answer.send(held) {
                    self.release_hold(holder, None);
                }
            }
            Command::ResizeHold { holder, size } => {
                self.resize_hold(holder, size);
            }
            Command::ReleaseHold { holder, error } => {
                self.release_hold(holder, error);
            }
            Command::Answered => {}
            Command::Listed(listed) => self.heard_listed(listed),
            Command::Emptied { since } => {
                assert!(
                    since <= Instant::now(),
                    "lune-mux emptied after a watch already begun"
                );
                let none = TerminalsListed {
                    terminals: BTreeMap::new(),
                    scope: ListingScope::Whole { watermark: None },
                    since,
                };
                self.heard_listed(none);
                assert!(
                    self.known
                        .values()
                        .all(|known| known.heard == Heard::Seen || known.made_since(since)),
                    "a whole listing hears a terminal made before it as seen"
                );
                self.retain_known(|_, known| known.made_since(since));
                self.listed.clear();
                self.listed_watermark = None;
            }
            Command::Worktrees { root, listed, seen } => {
                let listed = Change::Listed {
                    root: root.clone(),
                    listed,
                    seen,
                };
                if let Err(why) = self.followed(listed) {
                    let root = root.as_str();
                    self.troubles
                        .say(format!("{root}: its worktrees are not kept: {why}"));
                }
            }
            Command::Root { project, answer } => {
                let _ = answer.send(self.root(project));
            }
            Command::CloneTarget { root, answer } => {
                let _ = answer.send(self.clone_target(&root));
            }
            Command::ListResume {
                terminal_id,
                answer,
            } => {
                let _ = answer.send(self.list_resume(terminal_id));
            }
            Command::ReloadResume { answer } => {
                let _ = answer.send(self.reload_resume());
            }
            Command::WorktreeFolder { worktree, answer } => {
                let _ = answer.send(self.worktree_folder(worktree));
            }
            Command::AttachFlows(flows) => {
                self.flows = Some(flows);
                self.flush_flow_exits();
            }
            Command::OpenNamedTerminal {
                worktree,
                name,
                argv,
                env,
                open,
                answer,
            } => match self.open_named_terminal(worktree, &name, &argv, env, open) {
                Ok(opening) => {
                    let opener = Opener::Flow {
                        replaces: open.replaces(),
                        answer,
                    };
                    self.awaits_made(opening.call, OnMade::Open(opening.then, opener));
                }
                Err(why) => self.replace(open.replaces(), Err(why), answer),
            },
            Command::CloseFlowView(view) => self.close_flow_view(view, Asker::Flow),
            Command::OpenShipStep {
                worktree,
                replaces,
                argv,
                answer,
            } => {
                let opened = self.open_ship_step(worktree, &argv);
                let replaces = replaces.filter(|view| opened != Ok(*view));
                self.replace(replaces, opened, answer);
            }
            Command::ShowShipLogs(worktrees) => {
                assert!(worktrees.len() <= lune_domain::flows::FLOWS_MAX);
                self.ship_logs_wanted = worktrees;
                self.reconcile_ship_logs();
            }
            Command::CanRemoveMergedWorktree {
                worktree,
                folder,
                answer,
            } => {
                let _ = answer.send(self.can_remove_merged_worktree(worktree, &folder));
            }
            Command::CloseMergedWorktree {
                worktree,
                folder,
                answer,
            } => {
                let changing = self.close_merged_worktree(worktree, &folder);
                self.changing(changing, answer);
            }
            Command::FocusTerminal { key, answer } => {
                let result = self
                    .terminal_by_key(key)
                    .map_err(Failed::said)
                    .and_then(|id| self.focus_view(id.view()));
                let _ = answer.send(result);
            }
            Command::FocusView { view, answer } => {
                let _ = answer.send(self.focus_view(view));
            }
            Command::OpenFindingsBackground { worktree, answer } => {
                let _ = answer.send(self.open_findings_background(worktree));
            }
            Command::StepRunning { view, answer } => {
                let _ = answer.send(self.step_running(view));
            }
            Command::RunningTerminals { answer } => {
                let _ = answer.send(self.running_terminals());
            }
            Command::OpenOrchestrator {
                target,
                harness,
                launch_options,
                ended,
                answer,
            } => match self.open_orchestrator(target, harness, &launch_options, ended) {
                Ok(OrchestratorOutcome::Ready(opened)) => {
                    let _ = answer.send(Ok(opened));
                }
                Ok(OrchestratorOutcome::Opening { pending, opened }) => {
                    let opener = Opener::Orchestrator { opened, answer };
                    self.awaits_made(pending.call, OnMade::Open(pending.then, opener));
                }
                Err(why) => {
                    let _ = answer.send(Err(why));
                }
            },
            Command::RestartOrchestrator {
                ended,
                harness,
                launch_options,
                answer,
            } => match self.restart_orchestrator(ended, harness, &launch_options) {
                Ok(RestartStart::Done(reply)) => {
                    let _ = answer.send(Ok(reply));
                }
                Ok(RestartStart::Opening {
                    pending,
                    replaces,
                    opened,
                }) => {
                    let opener = Opener::RestartOrchestrator {
                        replaces,
                        opened,
                        answer,
                    };
                    self.awaits_made(pending.call, OnMade::Open(pending.then, opener));
                }
                Err(why) => {
                    let _ = answer.send(Err(why));
                }
            },
            Command::WakeSleeping { view } => self.wake_sleeping(view),
            Command::OpenTerminal {
                worktree,
                placement,
                opens,
                name,
                ask,
                answer,
            } => match self.open_terminal(worktree, placement, &opens, name, ask.as_ref()) {
                Ok(opening) => {
                    let opener = Opener::Terminal { answer };
                    self.awaits_made(opening.call, OnMade::Open(opening.then, opener));
                }
                Err(why) => {
                    let _ = answer.send(Err(why));
                }
            },
            Command::UpdateAskView {
                key,
                action,
                answer,
            } => self.update_ask_view(key, action, answer, Instant::now(), SystemTime::now()),
            Command::NoteUserInput { key } => {
                if let Ok(terminal) = self.terminal_by_key(key) {
                    self.note_ask_takeover(terminal.view());
                }
            }
            Command::Rooted { root, listed } => {
                let rooted = Change::Rooted {
                    root: root.clone(),
                    listed,
                };
                if let Err(why) = self.followed(rooted) {
                    let root = root.as_str();
                    self.troubles
                        .say(format!("{root}: it is not kept as a clone: {why}"));
                    return;
                }
                let Some(projects) = self.store.projects() else {
                    return;
                };
                let held = projects.all().iter().find(|it| *it.dir() == root);
                let layouts = held.into_iter().flat_map(Project::worktrees);
                let layouts = layouts.map(WorktreeRef::layout);
                let terminals = layouts.flat_map(LayoutRef::terminals).map(Terminal::id);
                for terminal in terminals {
                    self.homes.mark(terminal);
                }
            }
            Command::Crashed { since } | Command::Unreached { since } => {
                assert!(
                    since <= Instant::now(),
                    "lune-mux went after a round already begun"
                );
                let gone = |known: &Known| !known.made_since(since);
                let lost_views: BTreeSet<ViewId> = self
                    .known
                    .iter()
                    .filter(|(_, known)| gone(known))
                    .map(|(terminal, _)| terminal.view())
                    .collect();
                self.crashed(gone);
                self.looked = true;
                self.retain_known(|_, known| !gone(known));
                self.listed.clear();
                self.listed_watermark = None;
                self.on_mux_lost_terminals(&lost_views);
            }
            Command::MuxLooked { answer } => {
                let _ = answer.send(self.looked);
            }
            Command::SnapshotBeforeMuxRestart { answer } => {
                match core::ask(&self.core, Core::AllAgents) {
                    Some(agents) => self.read_runs_with_agents(&agents),
                    None => log::say(
                        "core did not answer agents before mux restart; keeping saved resume state",
                    ),
                }
                let _ = answer.send(());
            }
            Command::ContinueFinished {
                terminal,
                key,
                outcome,
            } => {
                self.finish_continue(terminal, key, outcome);
            }
            Command::SweepFinished(outcome) => {
                self.finish_sweep(outcome);
            }
        }
    }

    fn awaited(&self) {
        assert!(
            self.awaiting.len() <= self.calls.out(),
            "no more calls are awaited than are out"
        );
    }

    fn awaits_made(&mut self, call: MakeCall, then: OnMade) {
        let terminal = then.terminal();
        let making = Making { call, then };
        assert!(
            self.awaiting.making.insert(terminal, making).is_none(),
            "terminal {terminal} is made once at a time"
        );
        self.awaited();
    }

    fn awaits_closed(&mut self, call: CloseCall, closing: ViewClosing, asker: Asker) {
        assert!(
            self.awaiting
                .closing
                .insert(call, (closing, asker))
                .is_none(),
            "each close of a view is awaited once"
        );
        self.awaited();
    }

    fn awaits_shut(&mut self, call: ShutCall, shutting: Shutting) {
        assert!(
            self.awaiting.shutting.insert(call, shutting).is_none(),
            "each close of a worktree or project is awaited once"
        );
        self.awaited();
    }

    fn answered(&mut self) {
        for _ in 0..calls::CALLS_MAX {
            let Some(answer) = self.calls.answered() else {
                return;
            };
            self.heard_answer(answer);
        }
    }

    fn heard_answer(&mut self, answer: Answer) {
        match answer {
            Answer::Made {
                call,
                terminal,
                made,
                at,
                mcp_warnings,
            } => {
                for warning in mcp_warnings.launch {
                    self.warn_of_launch(terminal, warning);
                }
                for trouble in mcp_warnings.troubles {
                    self.troubles.say(trouble);
                }
                let making = self.awaiting.making.remove(&terminal);
                let making = making.expect("lune-mux makes a terminal that is being made");
                assert_eq!(
                    making.call, call,
                    "terminal {terminal} is made by the call that asked for it"
                );
                let (key, artifact) = match made {
                    Ok(MadeTerminal {
                        key,
                        mux,
                        mcp_artifact,
                    }) => (Ok((key, mux)), mcp_artifact.map(|file| (key, file))),
                    Err(why) => (Err(why), None),
                };
                match making.then {
                    OnMade::Open(opening, opener) => self.opened(opening, opener, key, at),
                    OnMade::Restore(restoring, remaker) => {
                        self.restored(restoring, remaker, key, at);
                    }
                }
                if let Some((key, file)) = artifact
                    && self
                        .known
                        .get(&terminal)
                        .is_some_and(|known| known.key == key)
                {
                    self.mcp_artifacts.insert(terminal, file);
                }
            }
            Answer::Closed(call, closed) => {
                let closing = self.awaiting.closing.remove(&call);
                let (closing, asker) = closing.expect("lune-mux closes a view being closed");
                let view = closing.view;
                let result = self.closed_view(closing, closed);
                self.told_closed(asker, view, result);
            }
            Answer::Shut(call, closed) => {
                let shutting = self.awaiting.shutting.remove(&call);
                match shutting.expect("lune-mux closes a worktree or project being closed") {
                    Shutting::Worktree(closing, answer) => {
                        let closed = self.closed_worktree(closing, closed);
                        self.answer_change(answer, closed.map(|()| Outcome::Done));
                    }
                    Shutting::Project(closing, answer) => {
                        let closed = self.closed_project(closing, closed);
                        self.answer_change(answer, closed.map(|()| Outcome::Done));
                    }
                }
            }
            Answer::Reaped(call, reaped) => {
                let key = self.awaiting.reaping.remove(&call);
                let key = key.expect("lune-mux reaps a terminal being reaped");
                if let Err(why) = reaped {
                    let id = key.id;
                    let stays = format!("terminal {id}, which no layout holds, stays in lune-mux");
                    self.troubles.say(format!("{stays}: {why}"));
                }
            }
            Answer::Slept(call, slept) => {
                let putting = self.awaiting.sleeping.remove(&call);
                let putting = putting.expect("lune-mux sleeps a terminal being put to sleep");
                self.heard_slept(putting, slept);
            }
            Answer::Tags(call, tags) => {
                let looking = self.awaiting.looking.take();
                let (looked, lost) = looking.expect("lune-mux lists the tags a round looks for");
                assert_eq!(looked, call, "a round hears the tags it asked for");
                self.adopt(lost, tags);
            }
        }
    }

    fn changing(&mut self, changing: Result<Changing, Failed>, answer: Answering) {
        match changing {
            Err(failed) => self.answer_change(answer, Err(failed)),
            Ok(Changing::Done(outcome)) => self.answer_change(answer, Ok(outcome)),
            Ok(Changing::Opening(opening, opens)) => {
                let then = OnMade::Open(opening.then, Opener::Change(opens, answer));
                self.awaits_made(opening.call, then);
            }
            Ok(Changing::Reviving(restoring, revival)) => {
                let then = OnMade::Restore(restoring.then, Remaker::Revive(revival, answer));
                self.awaits_made(restoring.call, then);
            }
            Ok(Changing::ClosingView(closing)) => {
                self.awaits_closed(closing.call, closing.then, Asker::Change(answer));
            }
            Ok(Changing::ClosingWorktree(closing)) => {
                let shutting = Shutting::Worktree(closing.then, answer);
                self.awaits_shut(closing.call, shutting);
            }
            Ok(Changing::ClosingProject(closing)) => {
                let shutting = Shutting::Project(closing.then, answer);
                self.awaits_shut(closing.call, shutting);
            }
        }
    }

    fn answer_change(&self, answer: Answering, changed: Result<Outcome, Failed>) {
        let kept = self.store.revision();
        let _ = answer.send(changed.map(|outcome| Changed { outcome, kept }));
    }

    fn tell(&mut self, client: ClientId, event: show_response::Event) {
        let Some(held) = self.clients.get_mut(&client) else {
            return;
        };
        let heard = held.heard.last();
        let word = api::ShowResponse {
            event: Some(event),
            heard: AskNumber::wire(heard),
        };
        if told(&held.out, word) {
            held.echoed = heard;
        } else {
            self.remove_client(client);
        }
    }

    fn heard_made(
        &mut self,
        terminal: TerminalViewId,
        inner: Size,
        key: Result<(TerminalKey, Option<MuxInstance>), String>,
        at: Instant,
        remade: Option<Remade>,
    ) -> Result<HeardMade, String> {
        assert!(
            !self.awaiting.makes(terminal),
            "terminal {terminal} is made by the one call just answered"
        );
        let (key, mux) = key?;
        match self.holding(terminal) {
            Holding::Held => {}
            Holding::Unheld => {
                self.reap(key);
                return Err(format!(
                    "terminal {terminal} closed before lune-mux made it"
                ));
            }
            Holding::Unkept(why) => {
                self.reap(key);
                return Err(format!(
                    "terminal {terminal} is not kept, as lune-mux made it: {why}"
                ));
            }
        }
        match self.known.get_mut(&terminal) {
            None => {
                if !self.listed.contains_key(&key)
                    && self
                        .listed_watermark
                        .is_some_and(|watermark| watermark.covers(mux, key))
                {
                    self.end_covered_missing(terminal, remade.map(|it| it.at));
                    return Ok(HeardMade::Ended);
                }
                self.made_on(terminal, key, mux, at, Some(inner), remade);
                self.mark_seen_if_listed(terminal, key);
            }
            Some(known) if known.key == key => known.remade = remade,
            Some(known) => {
                let first = known.key.id;
                let why =
                    format!("two terminals are tagged {terminal}; the first, {first}, is kept");
                self.troubles.say(why);
                self.reap(key);
            }
        }
        assert!(
            self.known.contains_key(&terminal),
            "terminal {terminal} is known once lune-mux has made it"
        );
        Ok(HeardMade::Kept)
    }

    fn mark_seen_if_listed(&mut self, terminal: TerminalViewId, key: TerminalKey) {
        let Some(listed) = self.listed.get(&key) else {
            return;
        };
        let ended_exit = match listed.is {
            Is::Ended { exit, .. } => Some(exit),
            Is::Running { .. } => None,
        };
        let known = self
            .known
            .get_mut(&terminal)
            .expect("a made terminal is known");
        assert_eq!(
            known.key, key,
            "terminal {terminal} is known with the key just made"
        );
        known.heard = Heard::Seen;
        if let Some(exit) = ended_exit {
            if self.flows.is_some() && !self.awaiting.closes(terminal) {
                self.queue_flow_exit(terminal.view(), exit);
                self.flush_flow_exits();
            }
            if self.is_ship_log(terminal.view()) && !self.awaiting.closes(terminal) {
                self.logs_ended(&[]);
            }
        }
    }

    fn end_covered_missing(&mut self, terminal: TerminalViewId, remade_at: Option<Instant>) {
        assert!(
            !self.known.contains_key(&terminal),
            "a covered missing terminal is ended before becoming known"
        );
        self.wake_follower();
        if self.flows.is_some() {
            self.queue_flow_exit(terminal.view(), lune_domain::flows::TerminalExit::Unknown);
            self.flush_flow_exits();
        }
        if self.is_ship_log(terminal.view()) {
            self.log_ended_at(terminal, remade_at);
        } else if let Err(failed) = self.closed_with(terminal.view(), CloseSource::Ended(None)) {
            let stays = format!("terminal {terminal} ended, and stays in its layout");
            self.troubles.say(format!("{stays}: {}", failed.said()));
        }
    }

    fn holding(&self, terminal: TerminalViewId) -> Holding {
        match self.kept() {
            Ok(projects) if projects.holding_terminal(terminal.view()).is_some() => Holding::Held,
            Ok(_) => Holding::Unheld,
            Err(why) => Holding::Unkept(why),
        }
    }

    fn reap(&mut self, key: TerminalKey) {
        assert!(self.calls.room(), "an answer frees the room its reap takes");
        let call = self.calls.reap(key).expect("a reap has room for its call");
        assert!(
            self.awaiting.reaping.insert(call, key).is_none(),
            "each reap is awaited once"
        );
        self.awaited();
    }

    fn opened(
        &mut self,
        opening: Opening,
        opener: Opener,
        key: Result<(TerminalKey, Option<MuxInstance>), String>,
        at: Instant,
    ) {
        let Opening { terminal, inner } = opening;
        let view = terminal.view();
        let made = self.heard_made(terminal, inner, key, at, None);
        if made.is_err() {
            self.unopened(terminal);
        }
        match opener {
            Opener::Client(client) => {
                if let Err(why) = made {
                    self.tell(client, show_response::Event::Refused(why));
                }
            }
            Opener::Flow { replaces, answer } => {
                let result = match made {
                    Ok(HeardMade::Kept) => Ok(view),
                    Ok(HeardMade::Ended) => Err(ended_before_answer(terminal)),
                    Err(why) => Err(why),
                };
                self.replace(replaces, result, answer);
            }
            Opener::Orchestrator { opened, answer } => {
                let result = match made {
                    Ok(HeardMade::Kept) => Ok(opened),
                    Ok(HeardMade::Ended) => Err(ended_before_answer(terminal)),
                    Err(why) => Err(why),
                };
                let _ = answer.send(result);
            }
            Opener::RestartOrchestrator {
                replaces,
                opened,
                answer,
            } => {
                let result = self.finish_orchestrator_restart(terminal, replaces, opened, made);
                let _ = answer.send(result);
            }
            Opener::Terminal { answer } => {
                let result = match made {
                    Ok(HeardMade::Kept) => {
                        let known = self.known.get(&terminal).expect("a made terminal is known");
                        Ok(OpenedTerminal {
                            view,
                            key: known.key,
                        })
                    }
                    Ok(HeardMade::Ended) => Err(ended_before_answer(terminal)),
                    Err(why) => Err(why),
                };
                let _ = answer.send(result);
            }
            Opener::Change(ChangeOpens::Found(worktree), answer) => {
                let said = match made {
                    Ok(HeardMade::Kept) => projects::Opened::View(view),
                    Ok(HeardMade::Ended) => projects::Opened::Unopened(unopened_in(
                        worktree,
                        &ended_before_answer(terminal),
                    )),
                    Err(why) => projects::Opened::Unopened(unopened_in(worktree, &why)),
                };
                self.answer_change(
                    answer,
                    Ok(Outcome::Found {
                        worktree,
                        opened: Some(said),
                    }),
                );
            }
            Opener::Change(ChangeOpens::First(first), answer) => {
                let changed = match made {
                    Ok(HeardMade::Kept) => Ok(Outcome::Worktree {
                        worktree: first.worktree,
                        opened: None,
                    }),
                    Ok(HeardMade::Ended) => Err(Failed::Unopened(self.first_unopened(
                        &first,
                        terminal,
                        &ended_before_answer(terminal),
                    ))),
                    Err(why) => Err(Failed::Unopened(
                        self.first_unopened(&first, terminal, &why),
                    )),
                };
                self.answer_change(answer, changed);
            }
        }
    }

    fn focus_on(&mut self, only: Option<ClientId>, view: ViewId) {
        let Some(projects) = self.store.projects() else {
            return;
        };
        let Some((held_in, _)) = projects.holding_view(view) else {
            return;
        };
        let worktree = held_in.id();
        for (client, held) in &mut self.clients {
            if only.is_some_and(|only| only != *client) {
                continue;
            }
            if let ClientPlace::Showing {
                worktree: shown,
                focus,
                ..
            } = &mut held.place
                && *shown == worktree
            {
                *focus = Some(view);
            }
        }
    }

    fn restored(
        &mut self,
        restoring: Restoring,
        remaker: Remaker,
        key: Result<(TerminalKey, Option<MuxInstance>), String>,
        at: Instant,
    ) {
        let Restoring {
            terminal,
            inner,
            restore,
            care,
            continue_plan,
        } = restoring;
        let restored_key = key.as_ref().ok().map(|(key, _)| *key);
        let remade = Remade {
            at,
            restored: restore.map(|it| it.restored_at(at)),
        };
        let made = self.heard_made(terminal, inner, key, at, Some(remade));
        if matches!(made, Ok(HeardMade::Kept)) {
            self.cared(terminal, care);
        }
        match (remaker, made) {
            (Remaker::Round, Ok(HeardMade::Kept)) => match continue_plan {
                Some(ContinuePlan::Deliver(spec)) => {
                    if let Some(key) = restored_key {
                        self.ensure_agent_restart_wave();
                        self.pending_continues.insert(
                            terminal,
                            PendingContinue {
                                key,
                                label: spec.label,
                                program: spec.program,
                                harness: spec.harness,
                                started_at: at,
                                deadline: at + CONTINUE_WAIT_MAX,
                                saw_agent: false,
                                sending: false,
                            },
                        );
                        assert!(self.pending_continues.len() <= VIEWS_MAX);
                    }
                }
                Some(ContinuePlan::Skipped { label, reason }) => {
                    self.record_agent_restart_failure(label, reason);
                }
                None => {}
            },
            (Remaker::Round, Ok(HeardMade::Ended)) => {
                match continue_plan {
                    Some(ContinuePlan::Deliver(spec)) => {
                        self.record_agent_restart_failure(
                            spec.label,
                            crate::answers::ContinueSkip::TerminalGone.to_string(),
                        );
                    }
                    Some(ContinuePlan::Skipped { label, reason }) => {
                        self.record_agent_restart_failure(label, reason);
                    }
                    None => {}
                }
                self.maybe_finish_agent_restart_wave();
            }
            (Remaker::Round, Err(why)) => {
                match continue_plan {
                    Some(ContinuePlan::Deliver(spec)) => {
                        self.record_agent_restart_failure(spec.label, why.clone());
                    }
                    Some(ContinuePlan::Skipped { label, reason }) => {
                        self.record_agent_restart_failure(label, reason);
                    }
                    None => {}
                }
                let said = self.restore_attempts.failed(terminal.view(), &why);
                self.troubles.say(said);
                self.maybe_finish_agent_restart_wave();
            }
            (Remaker::Revive(revival, answer), Ok(HeardMade::Kept)) => {
                let changed = self.revived(&revival.worktree, terminal.view());
                self.answer_change(answer, Ok(changed));
            }
            (Remaker::Revive(revival, answer), Ok(HeardMade::Ended)) => {
                let why = ended_before_answer(terminal);
                let failed = Failed::Refused(unopened_in(revival.worktree.id(), &why));
                self.answer_change(answer, Err(failed));
            }
            (Remaker::Revive(revival, answer), Err(why)) => {
                let Revival {
                    entry,
                    worktree,
                    staged,
                } = *revival;
                let failure = self.unopened_revived(terminal, worktree.id(), staged, &why);
                let failed = self.unrevived(entry, failure);
                self.answer_change(answer, Err(failed));
            }
        }
    }

    fn cared(&mut self, terminal: TerminalViewId, care: Aftercare) {
        let Aftercare {
            forget_home,
            clear_resume,
            ran,
        } = care;
        if forget_home {
            self.homes.forget(terminal);
        }
        if clear_resume && let Err(why) = self.resume_store.remove(terminal.view()) {
            self.troubles
                .say(format!("terminal {terminal}'s resume record: {why}"));
        }
        if let Some(ran) = ran {
            let (folder, runs, unkept) = match ran {
                AftercareRan::Unrun { folder, line } => {
                    (folder, Runs::Unrun(line), "line is not kept as unrun")
                }
                AftercareRan::Shell { folder } => (folder, Runs::Shell, "shell state is not kept"),
            };
            let ran = Ran {
                terminal,
                folder,
                runs,
            };
            if let Err(why) = self.changed(Change::Ran(vec![ran])) {
                self.troubles
                    .say(format!("terminal {terminal}'s {unkept}: {why}"));
            }
        }
    }

    fn told_closed(&mut self, asker: Asker, view: ViewId, closed: Result<(), Failed>) {
        let unclosed =
            |failed: Failed| format!("flow view {view} did not close: {}", failed.said());
        match asker {
            Asker::Client(client) => {
                if let Err(failed) = closed {
                    self.tell(client, show_response::Event::Refused(failed.said()));
                }
            }
            Asker::Change(answer) => self.answer_change(answer, closed.map(|()| Outcome::Done)),
            Asker::Flow => {
                if let Err(failed) = closed {
                    self.troubles.say(unclosed(failed));
                }
            }
            Asker::AskAutoClose => {
                if let Err(failed) = closed {
                    self.troubles
                        .say(format!("ask view {view} did not close: {}", failed.said()));
                }
            }
            Asker::AskClose(answer) => {
                let reply = match closed {
                    Ok(()) => Ok(AskUpdated::Closed),
                    Err(failed) => Err(failed.said()),
                };
                let _ = answer.send(reply);
            }
            Asker::Replaced { opened, answer } => {
                if let Err(failed) = closed {
                    self.troubles.say(unclosed(failed));
                }
                let _ = answer.send(opened);
            }
        }
    }

    fn focus_view(&mut self, pane: ViewId) -> Result<(), String> {
        let projects = self.kept()?;
        let Some((worktree_ref, _)) = projects.holding_view(pane) else {
            return Err(format!("no layout holds view {pane}"));
        };
        let worktree = worktree_ref.id();
        let layout = self.layout(worktree)?;
        let shown_anew = self
            .clients
            .values()
            .filter_map(Client::showing)
            .filter(|(shown, _)| *shown == worktree)
            .any(|(_, from)| shows_anew(layout, from, pane));
        self.relaid(Relaid::Focus { view: pane })?;
        for client in self.clients.values_mut() {
            if let ClientPlace::Showing {
                worktree: shown,
                focus,
                ..
            } = &mut client.place
                && *shown == worktree
            {
                *focus = Some(pane);
            }
        }
        assert_eq!(
            self.layout(worktree).map(LayoutRef::last_focus),
            Ok(Some(pane)),
            "focused pane becomes the worktree's last focus"
        );
        if shown_anew {
            self.wake_visible_in(worktree, Some(pane));
        } else {
            self.wake_sleeping(pane);
        }
        self.note_ask_takeover(pane);
        Ok(())
    }

    fn came(&mut self, arrival_in: Arrival) -> Result<ClientId, ShowRefused> {
        let Arrival {
            worktree,
            size,
            runs_in,
            machine,
            again,
            asked_number,
            out,
        } = arrival_in;
        if self.clients.len() >= CLIENTS_MAX {
            return Err(ShowRefused::TooManyClients);
        }
        let projects = self.kept().map_err(ShowRefused::Unkept)?;
        let Some((_, shown)) = projects.find(worktree) else {
            return Err(ShowRefused::UnknownWorktree(worktree));
        };
        let focus = arrival(shown);
        self.arrivals += 1;
        let id = ClientId(self.arrivals);
        let place = ClientPlace::Showing {
            worktree,
            focus,
            laid_said: None,
        };
        let client = Client {
            size,
            runs_in,
            machine,
            out,
            heard: ClientAsks::start(asked_number),
            echoed: None,
            place,
        };
        assert!(
            self.clients.insert(id, client).is_none(),
            "a client comes once"
        );
        self.client_entered_worktree(id, worktree);
        if !again {
            self.went(worktree);
        }
        self.wake_visible_in(worktree, focus);
        if let Some(view) = focus {
            self.note_ask_takeover(view);
        }
        Ok(id)
    }

    fn worktree_size(&self, worktree: WorktreeId) -> Size {
        self.worktree_sizing
            .get(&worktree)
            .map_or(UNSHOWN_SIZE, |sizing| sizing.size)
    }

    fn client_entered_worktree(&mut self, id: ClientId, worktree: WorktreeId) {
        let Some(client) = self.clients.get(&id) else {
            return;
        };
        let Some((_, found)) = self.store.projects().and_then(|it| it.find(worktree)) else {
            return;
        };
        if inside(client, found.layout(), &self.known) {
            return;
        }
        let size = client.size;
        let machine = client.machine;
        match self.worktree_sizing.get_mut(&worktree) {
            None => {
                self.worktree_sizing.insert(
                    worktree,
                    WorktreeSizing {
                        size,
                        owner: Some(id),
                        last_machine: machine,
                    },
                );
            }
            Some(sizing) => {
                let owner_active = sizing.owner.is_some_and(|owner| {
                    self.clients.get(&owner).is_some_and(|other| {
                        other.showing_worktree(worktree)
                            && !inside(other, found.layout(), &self.known)
                    })
                });
                if !owner_active {
                    sizing.owner = None;
                    if machine.is_some() && machine == sizing.last_machine {
                        sizing.size = size;
                        sizing.owner = Some(id);
                    }
                }
            }
        }
    }

    fn client_left_worktree(&mut self, id: ClientId, worktree: WorktreeId) {
        if let Some(sizing) = self.worktree_sizing.get_mut(&worktree)
            && sizing.owner == Some(id)
        {
            sizing.owner = None;
        }
    }

    fn remove_client(&mut self, id: ClientId) {
        if let Some(removed) = self.clients.remove(&id)
            && let Some((worktree, _)) = removed.showing()
        {
            self.client_left_worktree(id, worktree);
        }
    }

    fn take_size(&mut self, id: ClientId) {
        let Some(client) = self.clients.get(&id) else {
            return;
        };
        let Some((worktree, _)) = client.showing() else {
            return;
        };
        let Some((_, found)) = self.store.projects().and_then(|it| it.find(worktree)) else {
            return;
        };
        if inside(client, found.layout(), &self.known) {
            return;
        }
        self.worktree_sizing.insert(
            worktree,
            WorktreeSizing {
                size: client.size,
                owner: Some(id),
                last_machine: client.machine,
            },
        );
    }

    fn active_size_holds(&self) -> usize {
        self.known
            .values()
            .filter(|known| known.phone_hold().is_some())
            .count()
    }

    fn remove_known(&mut self, terminal: TerminalViewId) {
        if let Some(removed) = self.known.remove(&terminal) {
            removed.close_hold();
        }
        let still_held = self
            .store
            .projects()
            .is_some_and(|projects| projects.holding_terminal(terminal.view()).is_some());
        if !still_held {
            self.mcp_artifacts.remove(&terminal);
        }
    }

    fn retain_known(&mut self, mut keep: impl FnMut(&TerminalViewId, &Known) -> bool) {
        let removed: Vec<TerminalViewId> = self
            .known
            .iter()
            .filter(|(terminal, known)| !keep(terminal, known))
            .map(|(terminal, _)| *terminal)
            .collect();
        for terminal in removed {
            self.remove_known(terminal);
        }
    }

    fn hold_size(
        &mut self,
        terminal: TerminalKey,
        size: Size,
        out: HoldOut,
    ) -> Result<HoldId, HoldRefused> {
        let active_holds = self.active_size_holds();
        assert!(
            active_holds <= SIZE_HOLDS_MAX,
            "no more than {SIZE_HOLDS_MAX} terminals are held at once"
        );
        if out.is_closed() {
            return Err(HoldRefused::HolderLeft);
        }
        let projects = self.kept().map_err(HoldRefused::Unkept)?;
        if self
            .clients
            .values()
            .any(|client| client.runs_in == Some(terminal))
        {
            return Err(HoldRefused::RunsInTerminal);
        }
        let Some((&view, existing)) = self.known.iter().find(|&(id, known)| {
            known.key == terminal && projects.holding_terminal(id.view()).is_some()
        }) else {
            return Err(HoldRefused::UnknownTerminal(terminal.id));
        };
        if existing.phone_hold().is_none() && active_holds >= SIZE_HOLDS_MAX {
            return Err(HoldRefused::TooManyHolds);
        }
        if !tell_hold(
            &out,
            Ok(api::HoldSizeResponse {
                event: Some(api::hold_size_response::Event::Held(())),
            }),
        ) {
            return Err(HoldRefused::HolderLeft);
        }
        let listed_size = self.listed.get(&terminal).and_then(|listed| listed.size);
        let known = self
            .known
            .get_mut(&view)
            .expect("the found terminal is held in known");
        let previous = match std::mem::replace(&mut known.sizing, TerminalSizing::Desktop) {
            TerminalSizing::Phone(replaced) => replaced.taken_back(),
            TerminalSizing::Restoring(previous) => Some(previous),
            TerminalSizing::Desktop => known.settled.or(listed_size),
        };
        self.hold_arrivals = self
            .hold_arrivals
            .checked_add(1)
            .expect("hold ids fit in u64");
        let id = HoldId(NonZeroU64::new(self.hold_arrivals).expect("hold ids are positive"));
        known.sizing = TerminalSizing::Phone(SizeHold {
            id,
            size,
            previous,
            out,
        });
        assert!(
            self.active_size_holds() <= SIZE_HOLDS_MAX,
            "no more than {SIZE_HOLDS_MAX} terminals are held at once"
        );
        self.note_ask_takeover(view.view());
        Ok(id)
    }

    fn resize_hold(&mut self, holder: HoldId, size: Size) {
        assert!(
            self.active_size_holds() <= SIZE_HOLDS_MAX,
            "no more than {SIZE_HOLDS_MAX} terminals are held at once"
        );
        for known in self.known.values_mut() {
            if let TerminalSizing::Phone(hold) = &mut known.sizing
                && hold.id == holder
            {
                hold.size = size;
                return;
            }
        }
    }

    fn release_hold(&mut self, holder: HoldId, error: Option<HoldEnded>) {
        for known in self.known.values_mut() {
            let matches = known.phone_hold().is_some_and(|hold| hold.id == holder);
            if !matches {
                continue;
            }
            let TerminalSizing::Phone(hold) =
                std::mem::replace(&mut known.sizing, TerminalSizing::Desktop)
            else {
                unreachable!("matched known terminal holds a phone size");
            };
            if let Some(previous) = hold.released(error) {
                known.sizing = TerminalSizing::Restoring(previous);
            }
            return;
        }
    }

    fn asked_stranded(
        &mut self,
        client: ClientId,
        asked_number: Option<AskNumber>,
        asked: Result<Asked, String>,
    ) {
        let ClientPlace::Stranded { left } = self.clients[&client].place else {
            unreachable!("a stranded client asked");
        };
        let refused = match asked {
            Ok(Asked::Size(size)) if asked_number.is_none() => {
                self.client(client).size = size;
                return;
            }
            Ok(Asked::Size(_)) => "size cannot be awaited while stranded".to_owned(),
            Ok(Asked::TakeSize) if asked_number.is_none() => return,
            Ok(Asked::TakeSize) => "take_size cannot be awaited while stranded".to_owned(),
            Ok(Asked::Go(to)) => {
                let shown = self.store.projects().and_then(|it| it.find(to));
                let Some((_, shown)) = shown else {
                    return self.refuse_stranded(client, format!("no worktree {to}"));
                };
                let focus = arrival(shown);
                self.client(client).place = ClientPlace::Showing {
                    worktree: to,
                    focus,
                    laid_said: None,
                };
                self.client_entered_worktree(client, to);
                self.went(to);
                self.wake_visible_in(to, focus);
                if let Some(view) = focus {
                    self.note_ask_takeover(view);
                }
                return;
            }
            Ok(_) => format!("worktree {left} is gone: go to another"),
            Err(why) => why,
        };
        self.refuse_stranded(client, refused);
    }

    fn refuse_stranded(&mut self, client: ClientId, refused: String) {
        let held = self.client(client);
        let heard = held.heard.last();
        let word = api::ShowResponse {
            event: Some(show_response::Event::Refused(refused)),
            heard: AskNumber::wire(heard),
        };
        if told(&held.out, word) {
            held.echoed = heard;
        } else {
            self.remove_client(client);
        }
    }

    fn changed_opening(&mut self, change: Change) -> Result<Changing, Failed> {
        let forgot = match &change {
            Change::ForgetProject { project } => Some(*project),
            _ => None,
        };
        let reordered = match &change {
            Change::ReorderTerminals { worktree, .. } => Some(*worktree),
            _ => None,
        };
        let prepares_ship = matches!(change, Change::PrepareShip { .. });
        let Some(opens) = change.opens() else {
            let before = self.worktree_folders();
            let before_clones = self.clone_roots();
            let made = self.store.change(change)?;
            if let Some(Made::Worktree(worktree)) = &made
                && prepares_ship
            {
                self.show_made_log(*worktree);
            }
            if let Some(project) = forgot {
                self.forget_closed_project(project);
            }
            if let Some(worktree) = reordered {
                self.wake_shown_in(worktree);
            }
            self.untrust_dropped(&before, &before_clones);
            return Ok(Changing::Done(Outcome::of_made(made)));
        };
        let found_agent = match &change {
            Change::Pull { agent, .. } => agent.clone(),
            _ => None,
        };
        let held: BTreeSet<ProjectId> = self
            .store
            .projects()
            .map_or_default(|projects| projects.all().iter().map(Project::id).collect());
        let made = self.store.change(change)?;
        match (made, found_agent) {
            (Some(Made::Worktree(worktree)), _) => {
                let (opening, first) = self
                    .first_made(worktree, &opens, &held)
                    .map_err(Failed::Unopened)?;
                Ok(Changing::Opening(opening, first))
            }
            (Some(Made::Found(worktree)), Some(agent)) => {
                match self.found_opened(worktree, agent) {
                    Ok(opening) => Ok(Changing::Opening(opening, ChangeOpens::Found(worktree))),
                    Err(why) => Ok(Changing::Done(Outcome::Found {
                        worktree,
                        opened: Some(projects::Opened::Unopened(why)),
                    })),
                }
            }
            (Some(Made::Found(_)), None)
            | (Some(Made::Project(_) | Made::Taken(_) | Made::Untaken) | None, _) => {
                Ok(Changing::Done(Outcome::of_made(made)))
            }
        }
    }

    fn found_opened(
        &mut self,
        worktree: WorktreeId,
        agent: Argv,
    ) -> Result<Pending<MakeCall, Opening>, String> {
        let opens = Opens::Command(agent);
        let terminal = self.store.fresh_terminal().map_err(Failed::said)?;
        let projects = self.kept()?;
        let (project, found) = projects
            .find(worktree)
            .expect("a worktree just found is held");
        let size = self.worktree_size(worktree);
        let view = terminal.view();
        let (placed, inner) = placement(found.layout(), None, BesideLaid::Tab, view, size)?;
        let folder = project
            .folder(worktree)
            .expect("a worktree held has its folder");
        let cwd = folder.clone();
        let made = Terminal::new(terminal, folder, opens.runs());
        self.changed(Change::Open {
            worktree,
            view: View::Terminal(made),
            placed,
            size,
        })?;
        let last_focus = self.layout(worktree).map(LayoutRef::last_focus);
        assert_eq!(
            last_focus,
            Ok(Some(view)),
            "terminal {terminal} opens focused in its worktree"
        );
        self.spawned(terminal, &cwd, &opens, inner)
            .map_err(|why| unopened_in(worktree, &why))
    }

    fn first_made(
        &mut self,
        worktree: WorktreeId,
        opens: &Opens,
        held: &BTreeSet<ProjectId>,
    ) -> Result<(Pending<MakeCall, Opening>, ChangeOpens), String> {
        let (project, terminal, folder, inner) = {
            let projects = self.kept()?;
            let (project, made) = projects
                .find(worktree)
                .expect("a worktree just made is held");
            let mut terminals = made.layout().terminals();
            let first = terminals
                .next()
                .expect("a worktree is made with its first terminal");
            assert!(
                terminals.next().is_none(),
                "a worktree is made with one terminal"
            );
            let inner = placed(made.layout(), first.id().view(), UNSHOWN_SIZE);
            let inner = inner.expect("a layout lays out the terminal it holds");
            (project.id(), first.id(), first.folder().clone(), inner)
        };
        let first = FirstOpens {
            worktree,
            project,
            made_with_it: !held.contains(&project),
        };
        match self.spawned(terminal, &folder, opens, inner) {
            Ok(opening) => Ok((opening, ChangeOpens::First(first))),
            Err(failure) => Err(self.first_unopened(&first, terminal, &failure)),
        }
    }

    fn first_unopened(
        &mut self,
        first: &FirstOpens,
        terminal: TerminalViewId,
        failure: &str,
    ) -> String {
        let &FirstOpens {
            worktree,
            project,
            made_with_it,
        } = first;
        let unopened = unopened_in(worktree, failure);
        let projects = match self.kept() {
            Ok(projects) => projects,
            Err(unkept) => return format!("{unopened}, and {unkept}"),
        };
        if projects.holding_view(terminal.view()).is_some() {
            return unopened;
        }
        if !made_with_it || projects.project_of(project).is_none() {
            return unopened;
        }
        if let Err(why) = self.followed(Change::ForgetProject { project }) {
            let stays = format!("project {project}, made with worktree {worktree}, stays");
            self.troubles.say(format!("{stays}: {why}"));
            return unopened;
        }
        self.forget_closed_project(project);
        let projects = self
            .store
            .projects()
            .expect("projects just changed are kept");
        assert!(
            projects.find(worktree).is_none(),
            "worktree {worktree} goes unopened"
        );
        assert!(
            projects.project_of(project).is_none(),
            "project {project}, made with worktree {worktree}, goes with it"
        );
        unopened
    }

    fn spawned(
        &mut self,
        terminal: TerminalViewId,
        cwd: &Dir,
        opens: &Opens,
        inner: Size,
    ) -> Result<Pending<MakeCall, Opening>, String> {
        let runs = match opens.argv() {
            None => RunsOwned::Shell(self.shell.clone()),
            Some(argv) => RunsOwned::Command {
                program: argv.program().to_owned(),
                args: argv.args().to_vec(),
                env: MuxEnv::new(),
            },
        };
        self.spawned_runs(terminal, cwd, runs, inner)
    }

    fn spawned_runs(
        &mut self,
        terminal: TerminalViewId,
        cwd: &Dir,
        runs: RunsOwned,
        inner: Size,
    ) -> Result<Pending<MakeCall, Opening>, String> {
        let mcp = self.mcp_context_for(terminal, &runs, calls::McpMode::Launch);
        let Some(call) = self.make(terminal, cwd.clone(), runs, inner, mcp) else {
            self.unopened(terminal);
            return Err(calls::UNCALLED.to_owned());
        };
        Ok(Pending {
            call,
            then: Opening { terminal, inner },
        })
    }

    fn mcp_context_for(
        &self,
        terminal: TerminalViewId,
        runs: &RunsOwned,
        mode: calls::McpMode,
    ) -> calls::McpContext {
        if self.mcp_runtime == McpRuntime::Disabled {
            return calls::McpContext::Disabled;
        }
        match (mode, runs) {
            (calls::McpMode::Launch, RunsOwned::Command { .. })
            | (
                calls::McpMode::Resume,
                RunsOwned::Command { .. } | RunsOwned::ResumeInShell { .. },
            ) => calls::McpContext::Enabled {
                project: self.project_name_for(terminal),
                mode,
            },
            _ => calls::McpContext::Disabled,
        }
    }

    fn warn_of_launch(&mut self, terminal: TerminalViewId, warning: String) {
        self.troubles.say(format!("terminal {terminal}: {warning}"));
        if self.core.send(Core::LaunchWarning(warning)).is_err() {
            log::say("layouts could not tell core of a launch warning");
        }
    }

    fn project_name_for(&self, terminal: TerminalViewId) -> Option<String> {
        let projects = self.store.projects()?;
        let (worktree, _) = projects.holding_terminal(terminal.view())?;
        let (project, _) = projects.find(worktree.id())?;
        Some(project.name().as_str().to_owned())
    }

    fn trust_runs(&mut self, terminal: TerminalViewId, cwd: &Dir, runs: &RunsOwned) -> Option<Dir> {
        let (program, args) = match runs {
            RunsOwned::Shell(_) => return None,
            RunsOwned::Command { program, args, .. } => (program.as_str(), args.as_slice()),
            RunsOwned::ResumeInShell { argv, .. } => (argv.program(), argv.args()),
        };
        if Path::new(program).ends_with("codex") {
            return self
                .trust_target_for(terminal, cwd)?
                .worktree_root()
                .cloned();
        }
        let harness = crate::trust::TrustHarness::from_argv(program, args)?;
        let target = self.trust_target_for(terminal, cwd)?;
        if let Err(error) = self.trust.trust_folder(harness, &target) {
            self.troubles
                .say(format!("trust for {program} in {}: {error}", cwd.as_str()));
        }
        None
    }

    fn trust_target_for(
        &self,
        terminal: TerminalViewId,
        cwd: &Dir,
    ) -> Option<crate::trust::TrustTarget> {
        let projects = self.store.projects()?;
        let (worktree, _) = projects.holding_terminal(terminal.view())?;
        let (project, _) = projects.find(worktree.id())?;
        let root = project.folder(worktree.id())?;
        crate::trust::TrustTarget::in_worktree(cwd.clone(), root)
    }

    fn worktree_folders(&self) -> BTreeSet<Dir> {
        self.store
            .projects()
            .map_or_default(|projects| projects.worktree_folders().collect())
    }

    fn clone_roots(&self) -> BTreeSet<Dir> {
        self.store
            .projects()
            .map_or_default(|projects| projects.clones().map(|(root, _)| root).collect())
    }

    fn untrust_dropped(&mut self, before_worktrees: &BTreeSet<Dir>, before_clones: &BTreeSet<Dir>) {
        if before_worktrees.is_empty() && before_clones.is_empty() {
            return;
        }
        let after_clones = self.clone_roots();
        let dropped_clones: Vec<Dir> = before_clones.difference(&after_clones).cloned().collect();
        let after_worktrees = self.worktree_folders();
        let mut dropped: Vec<Dir> = dropped_clones.clone();
        for worktree in before_worktrees.difference(&after_worktrees) {
            if !dropped_clones
                .iter()
                .any(|clone| clone.below(worktree).is_some())
            {
                dropped.push(worktree.clone());
            }
        }
        if !dropped.is_empty()
            && let Err(error) = self.trust.untrust_worktrees(&dropped)
        {
            self.troubles
                .say(format!("removing trust for dropped worktrees: {error}"));
        }
    }

    fn make(
        &mut self,
        terminal: TerminalViewId,
        cwd: Dir,
        runs: RunsOwned,
        size: Size,
        mcp: calls::McpContext,
    ) -> Option<MakeCall> {
        assert!(
            !self.known.contains_key(&terminal),
            "terminal {terminal} is made once it is known no more"
        );
        assert!(
            !self.awaiting.makes(terminal),
            "terminal {terminal} is made once at a time"
        );
        if !self.calls.room() {
            return None;
        }
        let codex_worktree = self.trust_runs(terminal, &cwd, &runs);
        self.calls
            .make(terminal, cwd, runs, codex_worktree, size, mcp)
    }

    fn unopened(&mut self, terminal: TerminalViewId) {
        self.mcp_artifacts.remove(&terminal);
        match self.holding(terminal) {
            Holding::Held => {}
            Holding::Unheld => {
                self.homes.forget(terminal);
                return;
            }
            Holding::Unkept(why) => {
                self.troubles
                    .say(format!("terminal {terminal} stays lost: {why}"));
                return;
            }
        }
        let view = terminal.view();
        let before = self
            .store
            .projects()
            .and_then(|projects| projects.holding_view(view))
            .map(|(held_in, _)| {
                (
                    held_in.id(),
                    held_in.layout().heir(view),
                    shows_anew_closing(held_in.layout(), view),
                )
            });
        let heir = before.and_then(|(_, heir, _)| heir);
        if let Err(why) = self.followed(Change::Unopen { terminal }) {
            self.troubles
                .say(format!("terminal {terminal} stays lost: {why}"));
            return;
        }
        self.closing_asks.remove(&view);
        self.ask_input_baselines.remove(&view);
        self.homes.forget(terminal);
        let mut focus_moved = false;
        for client in self.clients.values_mut() {
            if let ClientPlace::Showing { focus, .. } = &mut client.place
                && *focus == Some(view)
            {
                *focus = heir;
                focus_moved = true;
            }
        }
        if let Some((worktree, heir, shown_anew)) = before
            && focus_moved
        {
            if shown_anew {
                self.wake_visible_in(worktree, heir);
            } else if let Some(heir) = heir {
                self.wake_sleeping(heir);
            }
        }
    }

    fn went(&mut self, worktree: WorktreeId) {
        let went = Change::Went {
            worktree,
            at: Used::at(SystemTime::now()),
        };
        if let Err(why) = self.changed(went) {
            self.troubles
                .say(format!("worktree {worktree}'s use is not kept: {why}"));
        }
    }

    fn close_project(
        &mut self,
        project: ProjectId,
        seen_worktrees: &BTreeSet<WorktreeId>,
        seen: &BTreeSet<ViewId>,
    ) -> Result<Changing, Failed> {
        let closing = self.seen_project(project, seen_worktrees, seen)?;
        if closing.terminals.is_empty() {
            let before = self.worktree_folders();
            let before_clones = self.clone_roots();
            if let Some(why) = self.store.closed(Closing::Project(project))? {
                self.unwritten(&why);
            }
            self.left_project(closing);
            self.untrust_dropped(&before, &before_clones);
            return Ok(Changing::Done(Outcome::Done));
        }
        let shuts = self.prepare_shut(&closing.terminals)?;
        let call = self.shut(shuts)?;
        Ok(Changing::ClosingProject(Pending {
            call,
            then: closing,
        }))
    }

    fn seen_project(
        &self,
        project: ProjectId,
        seen_worktrees: &BTreeSet<WorktreeId>,
        seen: &BTreeSet<ViewId>,
    ) -> Result<ProjectClosing, Failed> {
        let projects = self.kept().map_err(Failed::NotKept)?;
        let unknown = || Failed::Refused(format!("no project has the id {project}"));
        let held = projects.project_of(project).ok_or_else(unknown)?;
        let worktrees: Vec<WorktreeId> = held.worktrees().map(WorktreeRef::id).collect();
        let terminals: Vec<TerminalViewId> = held
            .worktrees()
            .flat_map(|worktree| worktree.layout().terminals().map(Terminal::id))
            .collect();
        assert!(
            worktrees.len() <= WORKTREES_MAX,
            "a project holds at most {WORKTREES_MAX}"
        );
        assert!(
            terminals.len() <= VIEWS_MAX,
            "a project holds at most {VIEWS_MAX} views"
        );
        let held_worktrees: BTreeSet<WorktreeId> = worktrees.iter().copied().collect();
        let held_terminals: BTreeSet<ViewId> = terminals.iter().map(|it| it.view()).collect();
        if held_worktrees != *seen_worktrees || held_terminals != *seen {
            let changed = format!("project {project}'s worktrees or terminals are not those seen");
            return Err(Failed::Stale(format!("{changed}: they changed since")));
        }
        Ok(ProjectClosing {
            project,
            worktrees,
            terminals,
        })
    }

    fn closed_project(&mut self, closing: ProjectClosing, closed: Closed) -> Result<(), Failed> {
        let ProjectClosing {
            project,
            worktrees,
            terminals,
        } = &closing;
        let project = *project;
        let what = format!("project {project}'s terminals");
        let mux_closed = self.closed_terminals(terminals, CloseRollback::Ended, closed)?;
        let seen_worktrees = worktrees.iter().copied().collect();
        let seen = terminals.iter().map(|it| it.view()).collect();
        let seen = self.seen_project(project, &seen_worktrees, &seen);
        if let Err(failed) = seen {
            self.unclose(&closing.terminals, CloseRollback::Ended);
            return Err(if mux_closed {
                half_closed(what)(failed)
            } else {
                failed
            });
        }
        let before = self.worktree_folders();
        let before_clones = self.clone_roots();
        let kept = self.store.closed(Closing::Project(project));
        let kept = if mux_closed {
            kept.map_err(half_closed(what))
        } else {
            kept
        };
        if let Some(why) = kept? {
            self.unwritten(&why);
        }
        self.left_project(closing);
        self.untrust_dropped(&before, &before_clones);
        Ok(())
    }

    fn left_project(&mut self, closing: ProjectClosing) {
        let ProjectClosing {
            project,
            worktrees,
            terminals,
            ..
        } = closing;
        let projects = self
            .store
            .projects()
            .expect("projects just changed are kept");
        assert!(
            projects.project_of(project).is_none(),
            "project {project} is closed"
        );
        for worktree in &worktrees {
            assert!(
                projects.find(*worktree).is_none(),
                "worktree {worktree} goes with it"
            );
        }
        self.forget_closed_project(project);
        self.forget_closed(&terminals);
    }

    fn can_remove_merged_worktree(
        &self,
        worktree: WorktreeId,
        folder: &Dir,
    ) -> Result<MergedRow, String> {
        let Some((project, shown)) = self.kept()?.find(worktree) else {
            return Ok(MergedRow::Gone);
        };
        if project.folder(worktree).as_ref() != Some(folder) {
            return Ok(MergedRow::Keep);
        }
        for terminal in shown.layout().terminals() {
            if !self.looked {
                return Err("waiting for the terminal listing".to_owned());
            }
            let listed = self
                .known
                .get(&terminal.id())
                .and_then(|known| self.listed.get(&known.key));
            if !idle_for_cleanup(listed, terminal.runs(), &self.shell) {
                return Ok(MergedRow::Keep);
            }
        }
        Ok(MergedRow::Ready)
    }

    fn close_merged_worktree(
        &mut self,
        worktree: WorktreeId,
        folder: &Dir,
    ) -> Result<Changing, Failed> {
        if self
            .can_remove_merged_worktree(worktree, folder)
            .map_err(Failed::NotKept)?
            != MergedRow::Ready
        {
            return Ok(Changing::Done(Outcome::Done));
        }
        match std::fs::symlink_metadata(folder) {
            Ok(_) => return Ok(Changing::Done(Outcome::Done)),
            Err(error) if error.kind() == io::ErrorKind::NotFound => {}
            Err(error) => return Err(Failed::Refused(format!("cannot inspect {folder}: {error}"))),
        }
        let (project, shown) = self
            .kept()
            .map_err(Failed::NotKept)?
            .find(worktree)
            .expect("the matched row is still held");
        let seen = shown
            .layout()
            .terminals()
            .map(|terminal| terminal.id().view())
            .collect();
        match project.holds() {
            Holds::Clone(_) | Holds::Git(_) => self.close_worktree(worktree, &seen),
            Holds::Folder(_) | Holds::Scratch(_) | Holds::Visit(_) => {
                self.close_project(project.id(), &BTreeSet::from([worktree]), &seen)
            }
        }
    }

    fn close_worktree(
        &mut self,
        worktree: WorktreeId,
        seen: &BTreeSet<ViewId>,
    ) -> Result<Changing, Failed> {
        let terminals = self.seen_worktree(worktree, seen)?;
        let shuts = self.prepare_shut(&terminals)?;
        if !shuts.is_empty() {
            self.read_runs_for(&terminals);
        }
        let snapshots = {
            let projects = self.kept().map_err(Failed::NotKept)?;
            let (project, shown) = projects
                .find(worktree)
                .expect("a worktree just seen is held");
            self.snapshot_worktree_views(project, shown)
        };
        let closing = WorktreeClosing {
            worktree,
            terminals,
            snapshots,
        };
        if shuts.is_empty() {
            let before = self.worktree_folders();
            let before_clones = self.clone_roots();
            if let Some(why) = self.store.closed(Closing::Worktree(worktree))? {
                self.unwritten(&why);
            }
            self.left_worktree(closing);
            self.untrust_dropped(&before, &before_clones);
            return Ok(Changing::Done(Outcome::Done));
        }
        let call = self.shut(shuts)?;
        Ok(Changing::ClosingWorktree(Pending {
            call,
            then: closing,
        }))
    }

    fn seen_worktree(
        &self,
        worktree: WorktreeId,
        seen: &BTreeSet<ViewId>,
    ) -> Result<Vec<TerminalViewId>, Failed> {
        let projects = self.kept().map_err(Failed::NotKept)?;
        let unknown = || Failed::Refused(format!("no worktree has the id {worktree}"));
        let (_, shown) = projects.find(worktree).ok_or_else(unknown)?;
        let terminals: Vec<TerminalViewId> = shown.layout().terminals().map(Terminal::id).collect();
        if terminals
            .iter()
            .map(|it| it.view())
            .collect::<BTreeSet<_>>()
            != *seen
        {
            let changed = format!("worktree {worktree}'s terminals are not the ones seen");
            return Err(Failed::Stale(format!("{changed}: they changed since")));
        }
        let most = LAYOUT_VIEWS_MAX;
        assert!(
            terminals.len() <= most,
            "a layout holds at most {most} views"
        );
        Ok(terminals)
    }

    fn closed_worktree(&mut self, closing: WorktreeClosing, closed: Closed) -> Result<(), Failed> {
        let worktree = closing.worktree;
        let what = format!("worktree {worktree}'s terminals");
        let terminals = &closing.terminals;
        let mux_closed = self.closed_terminals(terminals, CloseRollback::LiveIfKnown, closed)?;
        let seen = terminals.iter().map(|it| it.view()).collect();
        if let Err(failed) = self.seen_worktree(worktree, &seen) {
            self.unclose(&closing.terminals, CloseRollback::LiveIfKnown);
            return Err(if mux_closed {
                half_closed(what)(failed)
            } else {
                failed
            });
        }
        let before = self.worktree_folders();
        let before_clones = self.clone_roots();
        let kept = self.store.closed(Closing::Worktree(worktree));
        let kept = if mux_closed {
            kept.map_err(half_closed(what))
        } else {
            kept
        };
        if let Some(why) = kept? {
            self.unwritten(&why);
        }
        self.left_worktree(closing);
        self.untrust_dropped(&before, &before_clones);
        Ok(())
    }

    fn left_worktree(&mut self, closing: WorktreeClosing) {
        let WorktreeClosing {
            terminals,
            snapshots,
            ..
        } = closing;
        for snapshot in snapshots {
            self.push_closed(snapshot);
        }
        self.forget_closed(&terminals);
    }

    fn terminal_by_key(&self, key: TerminalKey) -> Result<TerminalViewId, Failed> {
        self.known
            .iter()
            .find_map(|(&id, known)| (known.key == key).then_some(id))
            .ok_or_else(|| Failed::Gone(format!("no view holds terminal {} made then", key.id)))
    }

    fn close_view(&mut self, target: CloseTarget) -> Result<Changing, Failed> {
        match target {
            CloseTarget::Terminal(key) => {
                let terminal = self.terminal_by_key(key)?;
                let closing = self.close_terminal(terminal, Recall::Kept)?;
                Ok(Changing::ClosingView(closing))
            }
            CloseTarget::ViewById(view) => {
                let projects = self.kept().map_err(Failed::NotKept)?;
                let Some((_, held)) = projects.holding_view(view) else {
                    return Err(Failed::Gone(format!("no layout holds the view {view}")));
                };
                if let Some(terminal) = held.terminal().map(Terminal::id) {
                    if !self.is_asleep(terminal) {
                        return Err(Failed::Refused(format!(
                            "view {view} is a terminal; close it by its terminal key"
                        )));
                    }
                    if self.awaiting.closes(terminal) {
                        return Err(Failed::Stale(format!(
                            "terminal {terminal} is already closing"
                        )));
                    }
                }
                self.close_now(view, Recall::Kept)?;
                Ok(Changing::Done(Outcome::Done))
            }
        }
    }

    fn shut_of(&self, terminal: TerminalViewId) -> Shut {
        match self.known.get(&terminal) {
            Some(known) => Shut::Key(known.key),
            None => Shut::Tagged(terminal.view()),
        }
    }

    fn prepare_shut(&self, terminals: &[TerminalViewId]) -> Result<Vec<Shut>, Failed> {
        assert!(
            terminals.len() <= VIEWS_MAX,
            "at most {VIEWS_MAX} views are kept"
        );
        if let Some(terminal) = terminals.iter().find(|&&id| self.awaiting.closes(id)) {
            return Err(Failed::Stale(format!(
                "terminal {terminal} is already closing"
            )));
        }
        Ok(terminals.iter().map(|it| self.shut_of(*it)).collect())
    }

    fn shut(&mut self, shuts: Vec<Shut>) -> Result<ShutCall, Failed> {
        let call = self.calls.shut(shuts);
        call.ok_or_else(|| Failed::Unclosed(calls::UNCALLED.to_owned()))
    }

    fn closed_terminals(
        &mut self,
        terminals: &[TerminalViewId],
        rollback: CloseRollback,
        closed: Closed,
    ) -> Result<bool, Failed> {
        match closed {
            Closed::All(found) => {
                assert_eq!(
                    found.len(),
                    terminals.len(),
                    "each terminal is closed in the mux, in order"
                );
                Ok(found.contains(&true))
            }
            Closed::Unlooked(why) => Err(Failed::Unclosed(why)),
            Closed::Unshut { found, why } => {
                assert!(
                    found.len() < terminals.len(),
                    "a close fails on a terminal that was asked"
                );
                self.unclose(&terminals[..found.len()], rollback);
                Err(Failed::Unclosed(why))
            }
        }
    }

    fn unclose(&mut self, closed: &[TerminalViewId], rollback: CloseRollback) {
        for terminal in closed {
            match self.holding(*terminal) {
                Holding::Held => {}
                Holding::Unheld | Holding::Unkept(_) => continue,
            }
            let source = match rollback {
                CloseRollback::LiveIfKnown if self.known.contains_key(terminal) => {
                    CloseSource::Live
                }
                CloseRollback::LiveIfKnown | CloseRollback::Ended => CloseSource::Ended(None),
            };
            if let Err(failed) = self.closed_with(terminal.view(), source) {
                let why = failed.said();
                let stays = format!("terminal {terminal} closed, and stays: {why}");
                self.troubles.say(stays);
            }
        }
    }

    fn forget_closed(&mut self, terminals: &[TerminalViewId]) {
        let views: Vec<ViewId> = terminals.iter().map(|it| it.view()).collect();
        for &terminal in terminals {
            let view = terminal.view();
            self.closing_asks.remove(&view);
            self.ask_input_baselines.remove(&view);
            self.remove_known(terminal);
            self.resume_synth.remove(terminal);
            self.idle_tracker.remove(terminal);
            self.homes.forget(terminal);
        }
        if let Err(why) = self.resume_store.remove_many(&views) {
            self.troubles
                .say(format!("saved resume records were not removed: {why}"));
        }
        match self.sleep_store.remove_many(&views) {
            Ok(sleep::store::Removed::Persisted) => {}
            Ok(sleep::store::Removed::InMemoryOnly(why)) | Err(why) => {
                self.troubles
                    .say(format!("saved sleep records were not removed: {why}"));
            }
        }
        let projects = self
            .store
            .projects()
            .expect("projects just changed are kept");
        for terminal in terminals {
            let held = projects.holding_view(terminal.view());
            assert!(held.is_none(), "terminal {terminal} left its layout");
            assert!(
                !self.known.contains_key(terminal),
                "terminal {terminal} is known no more"
            );
        }
    }

    fn bring(
        &mut self,
        worktree: WorktreeId,
        from: TerminalKey,
    ) -> Result<Option<WorktreeId>, Failed> {
        let projects = self.kept().map_err(Failed::NotKept)?;
        if projects.find(worktree).is_none() {
            return Err(Failed::Refused(format!(
                "no worktree has the id {worktree}"
            )));
        }
        let held = self.known.iter().find(|(_, known)| known.key == from);
        let Some((&held, _)) = held else {
            return Ok(None);
        };
        let on = self.clients.iter().filter(|(_, it)| {
            matches!(it.place, ClientPlace::Showing { focus, .. } if focus == Some(held.view()))
        });
        let on = on.map(|(id, _)| *id);
        let on: Vec<ClientId> = on.collect();
        let mut taken = false;
        for client in on {
            let it = &self.clients[&client];
            let (shown, _) = it.showing().expect("a client focusing a view is showing");
            let sent = api::ShowResponse {
                event: Some(show_response::Event::Sent(worktree.get())),
                heard: AskNumber::wire(it.heard.last()),
            };
            if shown == worktree || told(&it.out, sent) {
                taken = true;
            } else {
                self.remove_client(client);
            }
        }
        Ok(taken.then_some(worktree))
    }

    fn root(&self, project: ProjectId) -> Result<Root, Unrooted<ProjectId>> {
        let projects = self.kept().map_err(Unrooted::Unkept)?;
        let held = projects
            .project_of(project)
            .ok_or(Unrooted::Unknown(project))?;
        let dir = held.dir().clone();
        Ok(match held.holds() {
            Holds::Clone(_) => Root::Clone(dir),
            Holds::Git(_) => Root::Git(dir),
            Holds::Folder(_) | Holds::Scratch(_) | Holds::Visit(_) => Root::Folder {
                dir,
                name: held.name().clone(),
            },
        })
    }

    fn clone_target(&self, root: &Dir) -> Result<CloneTarget, String> {
        let owned = crate::repositories::owned_folder();
        self.kept()?.clone_target(root, owned.as_ref())
    }

    fn worktree_folder(&self, worktree: WorktreeId) -> Result<Rooted, Unrooted<WorktreeId>> {
        let projects = self.kept().map_err(Unrooted::Unkept)?;
        let (project, found) = projects.find(worktree).ok_or(Unrooted::Unknown(worktree))?;
        let dir = project
            .folder(found.id())
            .ok_or(Unrooted::Unknown(worktree))?;
        Ok(Rooted {
            dir,
            project: project.id(),
            revision: self.store.revision(),
        })
    }

    fn close_flow_view(&mut self, view: ViewId, asker: Asker) {
        if self.is_ship_log(view) && !self.step_running(view) {
            self.told_closed(asker, view, Ok(()));
            return;
        }
        let closes = match self.kept() {
            Err(why) => Err(Failed::NotKept(why)),
            Ok(projects) if projects.holding_view(view).is_none() => Ok(Closes::Now),
            Ok(_) => self.close_as(view, Recall::Forgotten),
        };
        match closes {
            Ok(Closes::Later(closing)) => {
                self.awaits_closed(closing.call, closing.then, asker);
            }
            Ok(Closes::Now) => {
                let held = |projects: &Projects| projects.holding_view(view).is_some();
                assert!(
                    !self.store.projects().is_some_and(held),
                    "flow view {view} left its layout"
                );
                self.told_closed(asker, view, Ok(()));
            }
            Err(failed) => self.told_closed(asker, view, Err(failed)),
        }
    }

    fn replace(
        &mut self,
        replaces: Option<ViewId>,
        opened: Result<ViewId, String>,
        answer: oneshot::Sender<Result<ViewId, String>>,
    ) {
        match replaces {
            Some(view) => self.close_flow_view(view, Asker::Replaced { opened, answer }),
            None => {
                let _ = answer.send(opened);
            }
        }
    }

    fn open_named_terminal(
        &mut self,
        worktree: WorktreeId,
        name: &str,
        argv: &Argv,
        env: MuxEnv,
        open: FlowOpen,
    ) -> Result<Pending<MakeCall, Opening>, String> {
        if !self.calls.room() {
            return Err(calls::UNCALLED.to_owned());
        }
        let terminal = self.store.fresh_terminal().map_err(Failed::said)?;
        let projects = self.kept()?;
        let (project, found) = projects
            .find(worktree)
            .ok_or_else(|| format!("no worktree has the id {worktree}"))?;
        let size = self.worktree_size(worktree);
        let outgoing = open
            .replaces()
            .filter(|view| found.layout().holds(*view) && !self.is_ship_log(*view));
        let view = terminal.view();
        let folder = project
            .folder(worktree)
            .ok_or_else(|| format!("worktree {worktree} has no folder"))?;
        let cwd = folder.clone();
        let made = Terminal::new(terminal, folder, Opens::Command(argv.clone()).runs())
            .named(stage_view_name(name));
        let tab = || placement(found.layout(), None, BesideLaid::Tab, view, size);
        let (placed, inner) = match outgoing {
            Some(old) => placement(found.layout(), Some(old), BesideLaid::Focused, view, size)
                .or_else(|_| tab())?,
            None => tab()?,
        };
        self.changed(Change::Open {
            worktree,
            view: View::Terminal(made),
            placed,
            size,
        })?;
        if outgoing.is_some() {
            self.focus_on(None, view);
        }
        let runs = RunsOwned::Command {
            program: argv.program().to_owned(),
            args: argv.args().to_vec(),
            env,
        };
        self.spawned_runs(terminal, &cwd, runs, inner)
    }

    fn is_ship_log(&self, view: ViewId) -> bool {
        self.store
            .projects()
            .and_then(|projects| projects.holding_terminal(view))
            .is_some_and(|(_, terminal)| terminal.is_ship_log())
    }

    fn open_ship_step(&mut self, worktree: WorktreeId, argv: &Argv) -> Result<ViewId, String> {
        let log = self.ship_log(worktree)?;
        let folder = self
            .kept()?
            .holding_terminal(log.view())
            .map(|(_, terminal)| terminal.folder().clone())
            .expect("a ship's log just shown is held");
        let runs = RunsOwned::Command {
            program: argv.program().to_owned(),
            args: argv.args().to_vec(),
            env: MuxEnv::new(),
        };
        let codex_worktree = self.trust_runs(log, &folder, &runs);
        assert!(codex_worktree.is_none(), "a step runs codex through lune");
        self.restore_attempts.settled(log.view());
        self.make_log(log);
        Ok(log.view())
    }

    fn reconcile_ship_logs(&mut self) {
        for worktree in self.ship_logs_wanted.clone() {
            if let Err(why) = self.ship_log(worktree) {
                self.troubles.say(format!(
                    "worktree {worktree} does not show its ship's log: {why}"
                ));
            }
        }
    }

    fn ship_log(&mut self, worktree: WorktreeId) -> Result<TerminalViewId, String> {
        let (log, welcome, previous_focus) = {
            let (_, found) = self
                .kept()?
                .find(worktree)
                .ok_or_else(|| format!("no worktree has the id {worktree}"))?;
            let layout = found.layout();
            let welcome = layout.views().find_map(|view| match view {
                View::Welcome(id) => Some(*id),
                View::Terminal(_)
                | View::Review(_)
                | View::Findings(_)
                | View::Dashboard(_)
                | View::File { .. }
                | View::Board(_) => None,
            });
            (
                layout.ship_log().map(Terminal::id),
                welcome,
                layout.last_focus(),
            )
        };
        if let Some(log) = log {
            self.make_log(log);
            return Ok(log);
        }
        let log = match welcome {
            Some(view) => {
                self.changed(Change::LogShip { view })?;
                let (_, found) = self
                    .kept()?
                    .find(worktree)
                    .expect("a worktree just changed");
                let log = found.layout().ship_log().expect("the view turned");
                log.id()
            }
            None => self.ship_log_beside(worktree, previous_focus)?,
        };
        assert!(self.is_ship_log(log.view()));
        self.make_log(log);
        Ok(log)
    }

    fn ship_log_beside(
        &mut self,
        worktree: WorktreeId,
        previous_focus: Option<ViewId>,
    ) -> Result<TerminalViewId, String> {
        let log = self.store.fresh_terminal().map_err(Failed::said)?;
        let (project, found) = self
            .kept()?
            .find(worktree)
            .expect("the worktree was just found");
        let folder = project
            .folder(worktree)
            .ok_or_else(|| format!("worktree {worktree} has no folder"))?;
        let size = self.worktree_size(worktree);
        let (placed, _) = placement(found.layout(), None, BesideLaid::Tab, log.view(), size)?;
        self.changed(Change::Open {
            worktree,
            view: View::Terminal(Terminal::ship_log(log, folder)),
            placed,
            size,
        })?;
        if let Some(previous) = previous_focus {
            self.relaid(Relaid::Focus { view: previous })?;
        }
        Ok(log)
    }

    fn show_made_log(&mut self, worktree: WorktreeId) {
        match self.ship_log(worktree) {
            Ok(log) => self.make_log(log),
            Err(why) => self
                .troubles
                .say(format!("worktree {worktree} shows no ship's log: {why}")),
        }
    }

    fn make_log(&mut self, log: TerminalViewId) {
        let held_up = !self.looked
            || self.awaiting.looking.is_some()
            || self.known.contains_key(&log)
            || self.restore_round.contains(&log)
            || self.awaiting.makes(log)
            || self.awaiting.closes(log)
            || !self.restore_attempts.wanted(log.view())
            || !self.restore_room();
        if held_up {
            return;
        }
        match self.remade(log) {
            Ok(making) => {
                let then = OnMade::Restore(making.then, Remaker::Round);
                self.awaits_made(making.call, then);
            }
            Err(why) => {
                let said = self.restore_attempts.failed(log.view(), &why);
                self.troubles.say(said);
            }
        }
    }

    fn log_ended(&mut self, log: TerminalViewId) {
        let remade_at = self
            .known
            .get(&log)
            .and_then(|known| known.remade.as_ref())
            .map(|remade| remade.at);
        self.log_ended_at(log, remade_at);
    }

    fn log_ended_at(&mut self, log: TerminalViewId, remade_at: Option<Instant>) {
        assert!(self.is_ship_log(log.view()));
        let after = remade_at.map(|at| at.elapsed());
        self.remove_known(log);
        match after {
            Some(after) if after < RESTORE_SETTLE => {
                if self.restore_attempts.wanted(log.view()) {
                    let said = self.restore_attempts.crashed(log.view(), after);
                    self.troubles.say(said);
                }
            }
            Some(_) | None => self.restore_attempts.settled(log.view()),
        }
        self.make_log(log);
    }

    fn open_terminal(
        &mut self,
        worktree: WorktreeId,
        target_placement: TerminalPlacement,
        opens: &Opens,
        name: Option<Name>,
        ask: Option<&AskOpen>,
    ) -> Result<Pending<MakeCall, Opening>, String> {
        let terminal = self.store.fresh_terminal().map_err(Failed::said)?;
        let ask_view = ask
            .map(|ask_open| {
                let opened_by = self.resolve_ask_opener(ask_open.caller);
                let why = AskView::sanitize_field(&ask_open.why, ASK_WHY_BYTES_MAX, "ask");
                AskView::parse(
                    &opened_by,
                    &why,
                    AskState::Running {
                        keep: ask_open.keep,
                    },
                )
            })
            .transpose()?;
        let projects = self.kept()?;
        let (project, found) = projects
            .find(worktree)
            .ok_or_else(|| format!("no worktree has the id {worktree}"))?;
        let previous_focus = found.layout().last_focus();
        let size = self.worktree_size(worktree);
        let (focus, beside) = match target_placement {
            TerminalPlacement::Tab => (arrival(found), BesideLaid::Tab),
            TerminalPlacement::Split { beside, towards } => {
                let view = match beside {
                    Some(key) => self.terminal_by_key(key).map_err(Failed::said)?.view(),
                    None => arrival(found).ok_or("the worktree has no view to split")?,
                };
                if !found.layout().holds(view) {
                    return Err(format!("worktree {worktree} holds no view {view}"));
                }
                (Some(view), BesideLaid::Towards(towards))
            }
        };
        let view = terminal.view();
        let (placed, inner) = placement(found.layout(), focus, beside, view, size)?;
        let home = project
            .folder(worktree)
            .ok_or_else(|| format!("worktree {worktree} has no folder"))?;
        let listed_cwd = focus
            .and_then(|focus| projects.holding_terminal(focus))
            .and_then(|(_, focused)| self.known.get(&focused.id()))
            .and_then(|known| self.listed.get(&known.key))
            .and_then(|listed| listed.cwd.as_ref().and_then(Cwd::folder).cloned())
            .filter(|cwd| home.below(cwd).is_some());
        let folder = listed_cwd.unwrap_or(home);
        let cwd = folder.clone();
        let is_ask = ask_view.is_some();
        let made = Terminal::new(terminal, folder, opens.runs())
            .named(name)
            .asked(ask_view);
        self.changed(Change::Open {
            worktree,
            view: View::Terminal(made),
            placed,
            size,
        })?;
        if is_ask {
            if let Some(previous) = previous_focus {
                self.relaid(Relaid::Focus { view: previous })?;
                assert_eq!(
                    self.layout(worktree).map(LayoutRef::last_focus),
                    Ok(Some(previous)),
                    "ask view {view} opens in the background without stealing focus"
                );
            }
            self.ask_input_baselines
                .insert(view, AskInputBaseline::awaiting(None));
        } else {
            assert_eq!(
                self.layout(worktree).map(LayoutRef::last_focus),
                Ok(Some(view))
            );
            self.focus_on(None, view);
        }
        self.spawned(terminal, &cwd, opens, inner)
    }

    fn resolve_ask_opener(&self, caller: Option<TerminalKey>) -> String {
        let Some(key) = caller else {
            return "agent".to_owned();
        };
        let fallback = format!("terminal {}", key.id);
        let Some(projects) = self.store.projects() else {
            return AskView::sanitize_field(&fallback, ASK_BY_BYTES_MAX, "agent");
        };
        let Some(terminal_id) = self
            .known
            .iter()
            .find_map(|(&id, known)| (known.key == key).then_some(id))
        else {
            return AskView::sanitize_field(&fallback, ASK_BY_BYTES_MAX, "agent");
        };
        let Some((worktree, terminal)) = projects.holding_terminal(terminal_id.view()) else {
            return AskView::sanitize_field(&fallback, ASK_BY_BYTES_MAX, "agent");
        };
        if let Some(role) = terminal.role() {
            let label = match role {
                Role::MainOrchestrator => "Main orchestrator".to_owned(),
                Role::ProjectOrchestrator => projects.find(worktree.id()).map_or_else(
                    || "orchestrator".to_owned(),
                    |(project, _)| format!("{} orchestrator", project.name()),
                ),
            };
            return AskView::sanitize_field(&label, ASK_BY_BYTES_MAX, "orchestrator");
        }
        if let Some(name) = terminal.name() {
            return AskView::sanitize_field(name.as_str(), ASK_BY_BYTES_MAX, &fallback);
        }
        AskView::sanitize_field(&fallback, ASK_BY_BYTES_MAX, "agent")
    }

    fn ask_view_of(&self, view: ViewId) -> Option<AskView> {
        self.store
            .projects()?
            .holding_terminal(view)
            .and_then(|(_, terminal)| terminal.ask().cloned())
    }

    fn set_ask_view(&mut self, view: ViewId, ask: AskView) -> Result<(), String> {
        self.changed(Change::SetAsk {
            terminal: view,
            ask: Some(ask),
        })
    }

    fn note_ask_takeover(&mut self, view: ViewId) {
        let Some(ask) = self.ask_view_of(view) else {
            return;
        };
        if ask.state().is_taken_over() {
            return;
        }
        self.closing_asks.remove(&view);
        self.ask_input_baselines.remove(&view);
        let updated = ask.with_state(ask.state().on_user_takeover());
        if let Err(why) = self.set_ask_view(view, updated) {
            self.troubles
                .say(format!("ask view {view} takeover was not saved: {why}"));
        }
        assert!(!self.closing_asks.contains_key(&view));
    }

    fn ask_actively_used(&self, terminal: TerminalViewId) -> bool {
        let view = terminal.view();
        if let Some(projects) = self.store.projects()
            && self.views_in_view(projects).contains(&view)
        {
            return true;
        }
        let Some(known) = self.known.get(&terminal) else {
            return false;
        };
        if known.phone_hold().is_some() {
            return true;
        }
        let Some(listed) = self.listed.get(&known.key) else {
            return false;
        };
        let Is::Running {
            viewers,
            last_input_at,
            ..
        } = &listed.is
        else {
            return false;
        };
        if *viewers > 0 {
            return true;
        }
        if let Some(input_at) = *last_input_at
            && let Some(&baseline) = self.ask_input_baselines.get(&view)
            && baseline.is_user_input(input_at)
        {
            return true;
        }
        false
    }

    fn observe_ask_activity(&mut self) {
        let Some(projects) = self.store.projects() else {
            return;
        };
        let ask_terminals: Vec<TerminalViewId> = projects
            .terminals()
            .filter_map(|(_, terminal)| {
                let ask = terminal.ask()?;
                (!ask.state().is_taken_over()).then_some(terminal.id())
            })
            .collect();
        let mut taken_over = Vec::new();
        for terminal in ask_terminals {
            let view = terminal.view();
            let last_input_at = self
                .known
                .get(&terminal)
                .and_then(|known| self.listed.get(&known.key))
                .and_then(|listed| match &listed.is {
                    Is::Running { last_input_at, .. } => *last_input_at,
                    Is::Ended { .. } => None,
                });
            let user_typed = if let Some(baseline) = self.ask_input_baselines.get_mut(&view) {
                last_input_at.is_some_and(|at| baseline.note_input(at))
            } else {
                self.ask_input_baselines
                    .insert(view, AskInputBaseline::watching(None, last_input_at));
                false
            };
            if user_typed || self.ask_actively_used(terminal) {
                taken_over.push(view);
            }
        }
        for view in taken_over {
            self.note_ask_takeover(view);
        }
        assert!(self.ask_input_baselines.len() <= VIEWS_MAX);
    }

    fn reconcile_closing_asks(&mut self, now: Instant) {
        let Some(projects) = self.store.projects() else {
            return;
        };
        let mut closing_views = BTreeSet::new();
        let mut active_ask_views = BTreeSet::new();
        for (_, terminal) in projects.terminals() {
            let Some(ask) = terminal.ask() else {
                continue;
            };
            let view = terminal.id().view();
            if !ask.state().is_taken_over() {
                active_ask_views.insert(view);
            }
            if ask.state().is_closing() && !self.awaiting.closes(terminal.id()) {
                closing_views.insert(view);
                self.closing_asks
                    .entry(view)
                    .or_insert_with(|| now + ASK_CLOSE_GRACE);
            }
        }
        self.closing_asks
            .retain(|view, _| closing_views.contains(view));
        self.ask_input_baselines
            .retain(|view, _| active_ask_views.contains(view));
        assert!(self.closing_asks.len() <= VIEWS_MAX);
        assert!(self.ask_input_baselines.len() <= VIEWS_MAX);
    }

    fn close_due_asks(&mut self, now: Instant) {
        let due: Vec<ViewId> = self
            .closing_asks
            .iter()
            .filter_map(|(&view, &deadline)| (now >= deadline).then_some(view))
            .collect();
        for view in due {
            let Some(ask) = self.ask_view_of(view) else {
                self.closing_asks.remove(&view);
                continue;
            };
            if !ask.state().is_closing() {
                self.closing_asks.remove(&view);
                continue;
            }
            let terminal = self
                .store
                .projects()
                .and_then(|projects| projects.holding_terminal(view))
                .map(|(_, terminal)| terminal.id());
            let Some(terminal) = terminal else {
                self.closing_asks.remove(&view);
                continue;
            };
            if self.awaiting.closes(terminal) {
                self.closing_asks.remove(&view);
                continue;
            }
            if self.ask_actively_used(terminal) {
                self.note_ask_takeover(view);
                continue;
            }
            self.closing_asks.remove(&view);
            match self.close_as(view, Recall::Forgotten) {
                Ok(Closes::Later(closing)) => {
                    self.awaits_closed(closing.call, closing.then, Asker::AskAutoClose);
                }
                Ok(Closes::Now) => {}
                Err(failed) => {
                    self.troubles
                        .say(format!("ask view {view} did not close: {}", failed.said()));
                }
            }
        }
    }

    fn update_ask_view(
        &mut self,
        key: TerminalKey,
        action: AskAction,
        answer: oneshot::Sender<Result<AskUpdated, String>>,
        now: Instant,
        wall: SystemTime,
    ) {
        let terminal = match self.terminal_by_key(key) {
            Ok(terminal) => terminal,
            Err(failed) => {
                let _ = answer.send(Err(failed.said()));
                return;
            }
        };
        let view = terminal.view();
        if self.ask_actively_used(terminal) {
            self.note_ask_takeover(view);
        }
        let Some(ask) = self.ask_view_of(view) else {
            let reply = match action {
                AskAction::Close => Err(format!("terminal {} was not opened by lune ask", key.id)),
                AskAction::StartTurn { .. } | AskAction::PromptSent | AskAction::FinishTurn(_) => {
                    Ok(AskUpdated::NotAnAsk)
                }
            };
            let _ = answer.send(reply);
            return;
        };
        let last_input_at = self.listed.get(&key).and_then(|listed| match &listed.is {
            Is::Running { last_input_at, .. } => *last_input_at,
            Is::Ended { .. } => None,
        });
        match action {
            AskAction::StartTurn { keep, why } => {
                let next_state = ask.state().on_turn_started(keep);
                let typing_prompt = why.is_some();
                let next_ask = match why {
                    Some(why) => ask.with_sanitized_why_and_state(&why, next_state),
                    None => ask.with_state(next_state),
                };
                let reply = self.set_ask_view(view, next_ask.clone()).map(|()| {
                    self.closing_asks.remove(&view);
                    if next_state.is_taken_over() {
                        self.ask_input_baselines.remove(&view);
                    } else if typing_prompt {
                        self.ask_input_baselines
                            .insert(view, AskInputBaseline::awaiting(last_input_at));
                    } else {
                        self.ask_input_baselines
                            .insert(view, AskInputBaseline::watching(None, last_input_at));
                    }
                    assert!(!self.closing_asks.contains_key(&view));
                    AskUpdated::Updated(next_ask)
                });
                let _ = answer.send(reply);
            }
            AskAction::PromptSent => {
                if !ask.state().is_taken_over() {
                    let ignore_until = wall.checked_add(ASK_PROMPT_INPUT_WINDOW).unwrap_or(wall);
                    self.ask_input_baselines.insert(
                        view,
                        AskInputBaseline::watching(Some(ignore_until), last_input_at),
                    );
                }
                let _ = answer.send(Ok(AskUpdated::Updated(ask)));
            }
            AskAction::FinishTurn(outcome) => {
                let next_state = ask.state().on_turn_finished(outcome);
                let next_ask = ask.with_state(next_state);
                let reply = self.set_ask_view(view, next_ask.clone()).map(|()| {
                    if next_state.is_taken_over() {
                        self.closing_asks.remove(&view);
                        self.ask_input_baselines.remove(&view);
                        return AskUpdated::Updated(next_ask);
                    }
                    match self.ask_input_baselines.get(&view).copied() {
                        Some(AskInputBaseline::Watching { .. }) => {}
                        Some(AskInputBaseline::AwaitingPrompt { seen_input_at }) => {
                            let seen = last_input_at.or(seen_input_at);
                            self.ask_input_baselines
                                .insert(view, AskInputBaseline::watching(None, seen));
                        }
                        None => {
                            self.ask_input_baselines
                                .insert(view, AskInputBaseline::watching(None, last_input_at));
                        }
                    }
                    if next_state.is_closing() {
                        self.closing_asks.insert(view, now + ASK_CLOSE_GRACE);
                        let close_in_secs = u32::try_from(ASK_CLOSE_GRACE.as_secs())
                            .expect("ask close grace fits in u32");
                        assert!(self.closing_asks.contains_key(&view));
                        assert!(close_in_secs > 0);
                        AskUpdated::Closing {
                            ask: next_ask,
                            close_in_secs,
                        }
                    } else {
                        self.closing_asks.remove(&view);
                        assert!(!self.closing_asks.contains_key(&view));
                        AskUpdated::Updated(next_ask)
                    }
                });
                let _ = answer.send(reply);
            }
            AskAction::Close => {
                if ask.state().is_taken_over() {
                    let _ = answer.send(Ok(AskUpdated::Updated(ask)));
                    return;
                }
                self.closing_asks.remove(&view);
                match self.close_as(view, Recall::Forgotten) {
                    Ok(Closes::Later(closing)) => {
                        self.awaits_closed(closing.call, closing.then, Asker::AskClose(answer));
                    }
                    Ok(Closes::Now) => {
                        let _ = answer.send(Ok(AskUpdated::Closed));
                    }
                    Err(failed) => {
                        let _ = answer.send(Err(failed.said()));
                    }
                }
            }
        }
    }

    fn is_orchestrator_live(&self, terminal: TerminalViewId, ended: Option<ViewId>) -> bool {
        let view = terminal.view();
        if !self.looked
            || self.sleep_store.contains(view)
            || self.awaiting.makes(terminal)
            || self.awaiting.sleeps(terminal)
            || self.restore_round.contains(&terminal)
        {
            return true;
        }
        if ended == Some(view) {
            return false;
        }
        match self.known.get(&terminal) {
            Some(known) => match self.listed.get(&known.key) {
                Some(listed) => matches!(listed.is, Is::Running { .. }),
                None => matches!(known.heard, Heard::Made { .. }),
            },
            None => false,
        }
    }

    fn open_orchestrator(
        &mut self,
        target: crate::orchestrators::Target,
        harness: Harness,
        launch_options: &LaunchOptions,
        ended: Option<ViewId>,
    ) -> Result<OrchestratorOutcome, String> {
        let argv = Argv::launch(harness, launch_options, None)?;
        match target {
            crate::orchestrators::Target::Main => self.open_main_orchestrator(&argv, ended),
            crate::orchestrators::Target::Project(name) => {
                self.open_project_orchestrator(&name, &argv, ended)
            }
        }
    }

    fn restart_orchestrator(
        &mut self,
        ended: ViewId,
        harness: Harness,
        launch_options: &LaunchOptions,
    ) -> Result<RestartStart, String> {
        let found = self
            .kept()?
            .orchestrators()
            .find(|(_, _, terminal, _)| terminal.id().view() == ended)
            .map(|(project, worktree, terminal, role)| {
                (
                    project.id(),
                    project.name().as_str().to_owned(),
                    worktree,
                    terminal.id(),
                    role,
                )
            });
        let Some((project, project_name, worktree, old_terminal, role)) = found else {
            return Ok(RestartStart::Done(RestartOrchestratorReply::Closed));
        };
        if self.is_orchestrator_live(old_terminal, Some(ended)) {
            return Ok(RestartStart::Done(RestartOrchestratorReply::StillLive));
        }
        if !self.calls.room() {
            return Err(calls::UNCALLED.to_owned());
        }
        let argv = Argv::launch(harness, launch_options, None)?;
        let terminal = self.store.fresh_terminal().map_err(Failed::said)?;
        let projects = self.kept()?;
        let (held_project, found_wt) = projects
            .find(worktree)
            .ok_or_else(|| format!("no worktree has the id {worktree}"))?;
        let size = self.worktree_size(worktree);
        let view = terminal.view();
        let (placed, inner) = if found_wt.layout().is_empty() {
            (Placed::Alone, size)
        } else {
            placement(found_wt.layout(), None, BesideLaid::Tab, view, size)?
        };
        let folder = held_project
            .folder(worktree)
            .ok_or_else(|| format!("worktree {worktree} has no folder"))?;
        let cwd = folder.clone();
        let label = Name::parse(ORCHESTRATOR_TERMINAL_NAME)?;
        let made =
            Terminal::new(terminal, folder, Opens::Command(argv.clone()).runs()).named(Some(label));
        self.changed(Change::Open {
            worktree,
            view: View::Terminal(made),
            placed,
            size,
        })?;
        let runs = RunsOwned::Command {
            program: argv.program().to_owned(),
            args: argv.args().to_vec(),
            env: MuxEnv::default(),
        };
        let pending = self.spawned_runs(terminal, &cwd, runs, inner)?;
        Ok(RestartStart::Opening {
            pending,
            replaces: ended,
            opened: crate::orchestrators::OpenedOrchestrator {
                project,
                project_name,
                worktree,
                view,
                role,
                created: true,
                replaced: Some(ended),
            },
        })
    }

    fn finish_orchestrator_restart(
        &mut self,
        terminal: TerminalViewId,
        replaces: ViewId,
        opened: crate::orchestrators::OpenedOrchestrator,
        made: Result<HeardMade, String>,
    ) -> Result<RestartOrchestratorReply, String> {
        match made {
            Ok(HeardMade::Kept) => {}
            Ok(HeardMade::Ended) => return Err(ended_before_answer(terminal)),
            Err(why) => return Err(why),
        }
        let still = self
            .kept()?
            .orchestrators()
            .find(|(_, _, existing, _)| existing.id().view() == replaces)
            .map(|(_, _, existing, role)| (existing.id(), role));
        let Some((old_terminal, old_role)) = still else {
            self.close_flow_view(opened.view, Asker::Flow);
            return Ok(RestartOrchestratorReply::Closed);
        };
        if old_role != opened.role || self.is_orchestrator_live(old_terminal, Some(replaces)) {
            self.close_flow_view(opened.view, Asker::Flow);
            return Ok(RestartOrchestratorReply::StillLive);
        }
        let focused_clients: Vec<ClientId> = self
            .clients
            .iter()
            .filter_map(|(&client, held)| match &held.place {
                ClientPlace::Showing {
                    focus: Some(view), ..
                } if *view == replaces => Some(client),
                _ => None,
            })
            .collect();
        if let Err(why) = self.changed(Change::SetRole {
            terminal: replaces,
            role: None,
        }) {
            self.close_flow_view(opened.view, Asker::Flow);
            return Err(why);
        }
        if let Err(why) = self.changed(Change::SetRole {
            terminal: opened.view,
            role: Some(opened.role),
        }) {
            let _ = self.changed(Change::SetRole {
                terminal: replaces,
                role: Some(opened.role),
            });
            self.close_flow_view(opened.view, Asker::Flow);
            return Err(why);
        }
        self.close_flow_view(replaces, Asker::Flow);
        for client in focused_clients {
            self.focus_on(Some(client), opened.view);
        }
        Ok(RestartOrchestratorReply::Started(opened))
    }

    fn reuse_or_replace_orchestrator(
        &mut self,
        project: ProjectId,
        project_name: &str,
        worktree: WorktreeId,
        terminal: TerminalViewId,
        role: Role,
        ended: Option<ViewId>,
    ) -> Result<ExistingOrchestrator, String> {
        let view = terminal.view();
        if self.is_orchestrator_live(terminal, ended) {
            if let Err(why) = self.focus_view(view) {
                let message = match role {
                    Role::MainOrchestrator => {
                        format!("main orchestrator view {view} not focused: {why}")
                    }
                    Role::ProjectOrchestrator => {
                        format!("orchestrator view {view} for {project_name} not focused: {why}")
                    }
                };
                self.troubles.say(message);
            }
            self.wake_sleeping(view);
            return Ok(ExistingOrchestrator::Reused(
                crate::orchestrators::OpenedOrchestrator {
                    project,
                    project_name: project_name.to_owned(),
                    worktree,
                    view,
                    role,
                    created: false,
                    replaced: None,
                },
            ));
        }
        self.changed(Change::SetRole {
            terminal: view,
            role: None,
        })?;
        self.close_flow_view(view, Asker::Flow);
        Ok(ExistingOrchestrator::Replaced(view))
    }

    fn open_main_orchestrator(
        &mut self,
        argv: &Argv,
        ended: Option<ViewId>,
    ) -> Result<OrchestratorOutcome, String> {
        let role = Role::MainOrchestrator;
        let existing = self.kept()?.main_orchestrator().map(|(project, wt, term)| {
            (
                project.id(),
                project.name().as_str().to_owned(),
                wt,
                term.id(),
            )
        });
        let mut replaced = None;
        if let Some((project, project_name, worktree, terminal)) = existing {
            match self.reuse_or_replace_orchestrator(
                project,
                &project_name,
                worktree,
                terminal,
                role,
                ended,
            )? {
                ExistingOrchestrator::Reused(opened) => {
                    return Ok(OrchestratorOutcome::Ready(opened));
                }
                ExistingOrchestrator::Replaced(view) => {
                    replaced = Some(view);
                }
            }
        }
        let dir = crate::orchestrators::config::main_folder()?;
        let (project, project_name, worktree) = if let Some(held) = self.kept()?.project_at(&dir) {
            let worktree = held
                .worktrees()
                .next()
                .ok_or_else(|| format!("project {} has no worktree", held.name()))?
                .id();
            (held.id(), held.name().as_str().to_owned(), worktree)
        } else {
            let spot = Spot::in_folder(dir.clone(), None);
            let made = self
                .store
                .change(Change::AddProject { spot, name: None })
                .map_err(Failed::said)?;
            let Some(Made::Project(project)) = made else {
                return Err("adding the main orchestrator folder returned no project".to_owned());
            };
            let projects = self.kept()?;
            let held = projects
                .project_of(project)
                .ok_or_else(|| format!("no project has the id {project}"))?;
            let worktree = held
                .worktrees()
                .next()
                .ok_or_else(|| format!("project {} has no worktree", held.name()))?
                .id();
            (project, held.name().as_str().to_owned(), worktree)
        };
        self.open_orchestrator_in_worktree(project, project_name, worktree, role, argv, replaced)
    }

    fn open_project_orchestrator(
        &mut self,
        name: &str,
        argv: &Argv,
        ended: Option<ViewId>,
    ) -> Result<OrchestratorOutcome, String> {
        let role = Role::ProjectOrchestrator;
        let (project_id, project_name) = {
            let projects = self.kept()?;
            let held = projects
                .project_named(name)
                .or_else(|| {
                    let dir = crate::projects::found(name).ok()?;
                    projects.project_at(&dir)
                })
                .ok_or_else(|| format!("no project named {name:?} in lune"))?;
            (held.id(), held.name().as_str().to_owned())
        };
        let existing = self
            .kept()?
            .orchestrator_in(project_id)
            .map(|(wt, term)| (wt, term.id(), term.role()));
        let mut replaced = None;
        if let Some((worktree, terminal, existing_role)) = existing {
            if existing_role == Some(Role::MainOrchestrator) {
                return Err(format!(
                    "project {project_name} holds the main orchestrator; use `lune orchestrate --main`"
                ));
            }
            match self.reuse_or_replace_orchestrator(
                project_id,
                &project_name,
                worktree,
                terminal,
                role,
                ended,
            )? {
                ExistingOrchestrator::Reused(opened) => {
                    return Ok(OrchestratorOutcome::Ready(opened));
                }
                ExistingOrchestrator::Replaced(view) => {
                    replaced = Some(view);
                }
            }
        }
        match self.resolve_main_worktree(project_id)? {
            MainWorktree::Open(worktree) => self.open_orchestrator_in_worktree(
                project_id,
                project_name,
                worktree,
                role,
                argv,
                replaced,
            ),
            MainWorktree::Unopened(folder) => self.open_orchestrator_in_new_worktree(
                project_id,
                project_name,
                &folder,
                role,
                argv,
                replaced,
            ),
        }
    }

    fn resolve_main_worktree(&self, project_id: ProjectId) -> Result<MainWorktree, String> {
        let projects = self.kept()?;
        let project = projects
            .project_of(project_id)
            .ok_or_else(|| format!("no project has the id {project_id}"))?;
        match project.holds() {
            Holds::Folder(own) => Ok(MainWorktree::Open(own.id())),
            Holds::Scratch(own) | Holds::Visit(own) => Ok(MainWorktree::Open(own.id())),
            Holds::Clone(rows) => {
                let mut candidates = vec!["main".to_owned()];
                if let Some(branch) = default_branch_subfolder(project.dir())
                    && branch != "main"
                {
                    candidates.push(branch);
                }
                for candidate in &candidates {
                    if let Some((_, wt)) = rows.iter().find(|(sub, _)| sub.as_str() == candidate) {
                        return Ok(MainWorktree::Open(wt.id()));
                    }
                }
                for candidate in &candidates {
                    if let Ok(sub) = Subfolder::parse(candidate)
                        && let Ok(folder) = project.dir().try_at(&sub)
                        && Path::new(folder.as_str()).is_dir()
                    {
                        return Ok(MainWorktree::Unopened(folder));
                    }
                }
                Err(format!("project {} has no main worktree", project.name()))
            }
            Holds::Git(rows) => {
                if let Some((_, wt)) = rows.iter().find(|(dir, _)| dir == project.dir()) {
                    return Ok(MainWorktree::Open(wt.id()));
                }
                if Path::new(project.dir().as_str()).is_dir() {
                    return Ok(MainWorktree::Unopened(project.dir().clone()));
                }
                Err(format!("project {} has no main worktree", project.name()))
            }
        }
    }

    fn spawn_orchestrator_terminal(
        &mut self,
        project: ProjectId,
        project_name: String,
        worktree: WorktreeId,
        terminal: TerminalViewId,
        cwd: &Dir,
        inner: Size,
        role: Role,
        argv: &Argv,
        replaced: Option<ViewId>,
    ) -> Result<OrchestratorOutcome, String> {
        let view = terminal.view();
        self.focus_on(None, view);
        let runs = RunsOwned::Command {
            program: argv.program().to_owned(),
            args: argv.args().to_vec(),
            env: MuxEnv::default(),
        };
        let pending = self.spawned_runs(terminal, cwd, runs, inner)?;
        Ok(OrchestratorOutcome::Opening {
            pending,
            opened: crate::orchestrators::OpenedOrchestrator {
                project,
                project_name,
                worktree,
                view,
                role,
                created: true,
                replaced,
            },
        })
    }

    fn open_orchestrator_in_worktree(
        &mut self,
        project: ProjectId,
        project_name: String,
        worktree: WorktreeId,
        role: Role,
        argv: &Argv,
        replaced: Option<ViewId>,
    ) -> Result<OrchestratorOutcome, String> {
        let terminal = self.store.fresh_terminal().map_err(Failed::said)?;
        let projects = self.kept()?;
        let (held_project, found) = projects
            .find(worktree)
            .ok_or_else(|| format!("no worktree has the id {worktree}"))?;
        let size = self.worktree_size(worktree);
        let view = terminal.view();
        let (placed, inner) = if found.layout().is_empty() {
            (Placed::Alone, size)
        } else {
            placement(found.layout(), None, BesideLaid::Tab, view, size)?
        };
        let folder = held_project
            .folder(worktree)
            .ok_or_else(|| format!("worktree {worktree} has no folder"))?;
        let cwd = folder.clone();
        let label = Name::parse(ORCHESTRATOR_TERMINAL_NAME)?;
        let made = Terminal::new(terminal, folder, Opens::Command(argv.clone()).runs())
            .named(Some(label))
            .roled(Some(role));
        self.changed(Change::Open {
            worktree,
            view: View::Terminal(made),
            placed,
            size,
        })?;
        self.spawn_orchestrator_terminal(
            project,
            project_name,
            worktree,
            terminal,
            &cwd,
            inner,
            role,
            argv,
            replaced,
        )
    }

    fn open_orchestrator_in_new_worktree(
        &mut self,
        project: ProjectId,
        project_name: String,
        folder: &Dir,
        role: Role,
        argv: &Argv,
        replaced: Option<ViewId>,
    ) -> Result<OrchestratorOutcome, String> {
        let spot = projects::spot_within(folder.as_str(), FOLDER_LOOK)?;
        let made = self
            .store
            .change(Change::AddWorktree {
                project,
                spot,
                name: None,
                opens: Opens::Command(argv.clone()),
            })
            .map_err(Failed::said)?;
        let Some(Made::Worktree(worktree)) = made else {
            return Err(format!("could not open main worktree {folder}"));
        };
        let (terminal, cwd, inner) = {
            let projects = self.kept()?;
            let (held_project, found) = projects
                .find(worktree)
                .ok_or_else(|| format!("no worktree has the id {worktree}"))?;
            let first = found
                .layout()
                .terminals()
                .next()
                .ok_or_else(|| format!("main worktree {folder} opened no terminal"))?;
            let cwd = held_project
                .folder(worktree)
                .ok_or_else(|| format!("worktree {worktree} has no folder"))?;
            (first.id(), cwd, UNSHOWN_SIZE)
        };
        let view = terminal.view();
        self.changed(Change::SetRole {
            terminal: view,
            role: Some(role),
        })?;
        let label = Name::parse(ORCHESTRATOR_TERMINAL_NAME)?;
        self.changed(Change::RenameTerminal {
            terminal: view,
            to: Some(label),
        })?;
        self.spawn_orchestrator_terminal(
            project,
            project_name,
            worktree,
            terminal,
            &cwd,
            inner,
            role,
            argv,
            replaced,
        )
    }

    fn running_terminals(&self) -> Vec<RunningTerminal> {
        #[derive(Default)]
        struct Labels {
            project: Option<SafeLabel>,
            worktree: Option<SafeLabel>,
            terminal: Option<SafeLabel>,
        }
        let mut selected: Vec<(TerminalKey, crate::process::AgentPid)> =
            Vec::with_capacity(self.listed.len().min(crate::ports::TERMINALS_SCAN_MAX));
        for (&key, listed) in self.listed.iter().take(VIEWS_MAX) {
            if selected.len() >= crate::ports::TERMINALS_SCAN_MAX {
                break;
            }
            let Is::Running { root, .. } = &listed.is else {
                continue;
            };
            selected.push((key, *root));
        }
        assert!(selected.len() <= crate::ports::TERMINALS_SCAN_MAX);
        if selected.is_empty() {
            return Vec::new();
        }
        let mut by_key: BTreeMap<TerminalKey, Labels> = BTreeMap::new();
        if let Some(projects) = self.store.projects() {
            for (terminal_view, known) in self.known.iter().take(VIEWS_MAX) {
                if !selected.iter().any(|(key, _)| *key == known.key) {
                    continue;
                }
                let Some((worktree, held)) = projects.holding_terminal(terminal_view.view()) else {
                    continue;
                };
                let (project_name, worktree_name) = match projects.find(worktree.id()) {
                    Some((project, found)) => {
                        let worktree_label = found
                            .renamed()
                            .and_then(|name| SafeLabel::clean(name.as_str()))
                            .or_else(|| {
                                project
                                    .folder(found.id())
                                    .and_then(|dir| SafeLabel::clean(dir.last()))
                            });
                        (SafeLabel::clean(project.name().as_str()), worktree_label)
                    }
                    None => (
                        None,
                        worktree
                            .renamed()
                            .and_then(|name| SafeLabel::clean(name.as_str())),
                    ),
                };
                let terminal_name = held.name().and_then(|name| SafeLabel::clean(name.as_str()));
                by_key.insert(
                    known.key,
                    Labels {
                        project: project_name,
                        worktree: worktree_name,
                        terminal: terminal_name,
                    },
                );
            }
        }
        assert!(by_key.len() <= selected.len());
        let mut out = Vec::with_capacity(selected.len());
        for (key, root_pid) in selected {
            let labels = by_key.remove(&key).unwrap_or_default();
            out.push(RunningTerminal {
                key,
                root_pid,
                project_name: labels.project,
                worktree_name: labels.worktree,
                terminal_name: labels.terminal,
            });
        }
        assert!(out.len() <= crate::ports::TERMINALS_SCAN_MAX);
        out
    }

    fn step_running(&self, view: ViewId) -> bool {
        if !self.looked {
            return self
                .store
                .projects()
                .and_then(|projects| projects.holding_terminal(view))
                .is_some();
        }
        let Some(known) = self
            .known
            .iter()
            .find(|(terminal, _)| terminal.view() == view)
            .map(|(_, known)| known)
        else {
            return false;
        };
        let log = self.is_ship_log(view);
        let Some(listed) = self.listed.get(&known.key) else {
            return !log && matches!(known.heard, Heard::Made { .. });
        };
        match &listed.is {
            Is::Ended { .. } => false,
            Is::Running { front: None, .. } => !log,
            is @ Is::Running { front: Some(_), .. } => runs_a_step(is),
        }
    }

    fn queue_flow_exit(&mut self, view: ViewId, exit: lune_domain::flows::TerminalExit) {
        if !self.pending_flow_exits.contains_key(&view)
            && self.pending_flow_exits.len() >= VIEWS_MAX
        {
            self.troubles.say(format!(
                "flow exit queue reached limit of {VIEWS_MAX}; dropping oldest pending exit"
            ));
            let _ = self.pending_flow_exits.pop_first();
        }
        self.pending_flow_exits.insert(view, exit);
        assert!(self.pending_flow_exits.len() <= VIEWS_MAX);
    }

    fn flush_flow_exits(&mut self) {
        if self.pending_mux_lost.is_empty() && self.pending_flow_exits.is_empty() {
            return;
        }
        let Some(flows) = self.flows.clone() else {
            return;
        };
        if !self.pending_mux_lost.is_empty() {
            let lost_views = self.pending_mux_lost.clone();
            match flows.try_send(crate::flows::Command::MuxReplaced { lost_views }) {
                Ok(()) => {
                    self.pending_mux_lost.clear();
                }
                Err(TrySendError::Full(_)) => return,
                Err(TrySendError::Disconnected(_)) => {
                    self.troubles
                        .say("flows actor stopped while delivering mux replacement".to_owned());
                    self.flows = None;
                    self.pending_mux_lost.clear();
                    self.pending_flow_exits.clear();
                    return;
                }
            }
        }
        let pending: Vec<(ViewId, lune_domain::flows::TerminalExit)> = self
            .pending_flow_exits
            .iter()
            .map(|(&view, &exit)| (view, exit))
            .collect();
        assert!(pending.len() <= VIEWS_MAX);
        for (view, exit) in pending {
            match flows.try_send(crate::flows::Command::TerminalExited { view, exit }) {
                Ok(()) => {
                    self.pending_flow_exits.remove(&view);
                }
                Err(TrySendError::Full(_)) => break,
                Err(TrySendError::Disconnected(_)) => {
                    self.troubles
                        .say("flows actor stopped while delivering terminal exit".to_owned());
                    self.flows = None;
                    self.pending_flow_exits.clear();
                    break;
                }
            }
        }
    }

    fn kept(&self) -> Result<&Projects, String> {
        match self.store.projects() {
            Some(projects) => Ok(projects),
            None => Err(self
                .store
                .unkept()
                .unwrap_or("no projects are kept")
                .to_owned()),
        }
    }

    fn changed(&mut self, change: Change) -> Result<(), String> {
        self.store.change(change).map(drop).map_err(Failed::said)
    }

    fn relaid(&mut self, relaid: Relaid) -> Result<(), String> {
        self.store.relaid(relaid).map_err(Failed::said)
    }

    fn followed(&mut self, change: Change) -> Result<(), Failed> {
        let before = self.worktree_folders();
        let before_clones = self.clone_roots();
        if let Some(why) = self.store.followed(change)? {
            self.unwritten(&why);
        }
        self.untrust_dropped(&before, &before_clones);
        Ok(())
    }

    fn unwritten(&mut self, why: &str) {
        self.troubles.say(format!(
            "the layouts are kept, and written on the next sweep: {why}"
        ));
    }

    fn flushed(&mut self) {
        if let Err(failed) = self.store.flush() {
            self.troubles
                .say(format!("the layouts are not written: {}", failed.said()));
        }
    }

    fn asked(&mut self, client: ClientId, asked: Asked) -> Result<Done, String> {
        let (worktree, focus) = self.clients[&client]
            .showing()
            .expect("a showing client asked");
        let size = self.size_of(client);
        let focused = || focus.ok_or_else(|| "the layout holds no view".to_owned());
        match asked {
            Asked::Size(size) => {
                self.client(client).size = size;
                if let Some(sizing) = self.worktree_sizing.get_mut(&worktree)
                    && sizing.owner == Some(client)
                {
                    sizing.size = size;
                }
            }
            Asked::TakeSize => self.take_size(client),
            Asked::Go(to) => {
                let projects = self.kept()?;
                let (_, shown) = projects
                    .find(to)
                    .ok_or_else(|| format!("no worktree {to}"))?;
                let focus = arrival(shown);
                let changed = to != worktree;
                if changed {
                    self.client_left_worktree(client, worktree);
                }
                let ClientPlace::Showing {
                    worktree: current,
                    focus: focused,
                    ..
                } = &mut self.client(client).place
                else {
                    unreachable!("a showing client goes to another worktree");
                };
                *current = to;
                *focused = focus;
                if changed {
                    self.client_entered_worktree(client, to);
                }
                self.went(to);
                self.wake_visible_in(to, focus);
                if let Some(view) = focus {
                    self.note_ask_takeover(view);
                }
            }
            Asked::Open { beside, opens } => {
                self.open(client, beside, OpensAt::Focused, &opens)?;
            }
            Asked::OpenIn { folder, opens } => {
                self.open(client, Beside::Tab, OpensAt::Folder(folder), &opens)?;
            }
            Asked::Welcome => self.welcome(client)?,
            Asked::Review => self.review(client)?,
            Asked::Findings => self.open_in_a_tab(client, TabView::Findings)?,
            Asked::Dashboard => self.open_in_a_tab(client, TabView::Dashboard)?,
            Asked::Board => self.open_in_a_tab(client, TabView::Board)?,
            Asked::File(path) => self.file(client, path)?,
            Asked::Close(view) => {
                if !self.layout(worktree)?.holds(view) {
                    return Ok(Done::Quiet);
                }
                if let Closes::Later(closing) = self.close(view).map_err(Failed::said)? {
                    self.awaits_closed(closing.call, closing.then, Asker::Client(client));
                }
            }
            Asked::Focus(Focus::View(view)) => {
                if !self.layout(worktree)?.holds(view) {
                    return Err(format!("the layout holds no view {view}"));
                }
                self.focus(client, view)?;
            }
            Asked::Focus(Focus::Toward { direction, step }) => {
                let layout = self.layout(worktree)?;
                let beside = focus.and_then(|from| layout.beside(from, direction, size));
                let Some(to) = beside else {
                    return Ok(Done::Edged { direction, step });
                };
                self.focus(client, to)?;
            }
            Asked::Focus(Focus::Order(order)) => {
                let from = focused()?;
                let to = self.stepped(worktree, from, Step::Order(order), size)?;
                self.focus(client, to)?;
            }
            Asked::Focus(Focus::Tab(order)) => {
                let from = focused()?;
                let laid = self
                    .layout(worktree)?
                    .laid()
                    .ok_or("the layout holds no view")?;
                let Some(to) = laid.tab_in_order(from, order) else {
                    return Ok(Done::Quiet);
                };
                self.focus(client, to)?;
            }
            Asked::Resize { sides, growth } => {
                let Some(view) = focus else {
                    return Ok(Done::Quiet);
                };
                if self.layout(worktree)?.resizes(view, sides, growth, size) {
                    self.relaid(Relaid::Resize {
                        view,
                        sides,
                        growth,
                        size,
                    })?;
                }
            }
            Asked::Move(step) => {
                let one = focused()?;
                let other = self.stepped(worktree, one, step, size)?;
                self.changed(Change::Swap { one, other })?;
            }
            Asked::Fullscreen => {
                let from = focused()?;
                let layout = self.layout(worktree)?;
                let tab = layout.laid().and_then(|laid| laid.tab_of(from));
                let full = match tab.and_then(Tab::full) {
                    Some(_) => None,
                    None => Some(from),
                };
                if full.is_none() {
                    self.relaid(Relaid::Focus { view: from })?;
                }
                self.relaid(Relaid::Fill { worktree, full })?;
                if full.is_none() {
                    self.wake_visible_in(worktree, focus);
                }
            }
            Asked::Arrange(arranged) => {
                let layout = self.layout(worktree)?;
                if layout.grouped().is_none_or(|grouped| grouped.is(arranged)) {
                    return Ok(Done::Quiet);
                }
                self.changed(Change::Arrange { worktree, arranged })?;
                self.wake_visible_in(worktree, focus);
            }
            Asked::TakeBack(view) => {
                if !self.layout(worktree)?.holds(view) {
                    return Ok(Done::Quiet);
                }
                if let Some((_, terminal)) = self.kept()?.holding_terminal(view) {
                    let terminal = terminal.id();
                    if let Some(known) = self.known.get_mut(&terminal) {
                        let sizing = std::mem::replace(&mut known.sizing, TerminalSizing::Desktop);
                        if let TerminalSizing::Phone(hold) = sizing {
                            let _ = hold.taken_back();
                        }
                    }
                }
            }
        }
        Ok(Done::Quiet)
    }

    fn client(&mut self, client: ClientId) -> &mut Client {
        self.clients
            .get_mut(&client)
            .expect("a client asked is held")
    }

    fn layout(&self, worktree: WorktreeId) -> Result<LayoutRef<'_>, String> {
        let projects = self.kept()?;
        let found = projects
            .find(worktree)
            .ok_or_else(|| format!("no worktree {worktree}"));
        let (_, found) = found?;
        Ok(found.layout())
    }

    fn stepped(
        &self,
        worktree: WorktreeId,
        from: ViewId,
        step: Step,
        size: Size,
    ) -> Result<ViewId, String> {
        let layout = self.layout(worktree)?;
        let laid = layout.laid().ok_or("the layout holds no view")?;
        let to = match step {
            Step::Direction(direction) => laid.beside(from, direction, size),
            Step::Order(order) => laid.in_order(from, order),
        };
        to.ok_or_else(|| "no other terminal is there".to_owned())
    }

    fn focus(&mut self, client: ClientId, view: ViewId) -> Result<(), String> {
        let (worktree, from) = self.clients[&client]
            .showing()
            .expect("a showing client focuses");
        let shown_anew = shows_anew(self.layout(worktree)?, from, view);
        self.relaid(Relaid::Focus { view })?;
        let ClientPlace::Showing { focus, .. } = &mut self.client(client).place else {
            unreachable!("a showing client focuses");
        };
        *focus = Some(view);
        let layout = self.layout(worktree)?;
        assert_eq!(
            layout.last_focus(),
            Some(view),
            "view {view} is its worktree's last focus"
        );
        let full = layout.full();
        assert!(
            full.is_none_or(|full| full == view),
            "a focus on view {view} tiles the rest"
        );
        if shown_anew {
            self.wake_visible_in(worktree, Some(view));
        } else {
            self.wake_sleeping(view);
        }
        self.note_ask_takeover(view);
        Ok(())
    }

    fn size_of(&self, client: ClientId) -> Size {
        let client = &self.clients[&client];
        let (worktree, _) = client.showing().expect("a showing client has a size");
        self.worktree_sizing
            .get(&worktree)
            .map_or(UNSHOWN_SIZE, |sizing| sizing.size)
    }

    fn open(
        &mut self,
        client: ClientId,
        beside: Beside,
        at: OpensAt,
        opens: &Opens,
    ) -> Result<(), String> {
        let (worktree, focus) = self.clients[&client]
            .showing()
            .expect("a showing client opens");
        let size = self.size_of(client);
        let terminal = self.store.fresh_terminal().map_err(Failed::said)?;
        let projects = self.kept()?;
        let (project, shown) = projects.find(worktree).ok_or("the worktree is gone")?;
        let (placed, inner) = match (shown.layout().laid(), beside.laid()) {
            (Some(_), None) => return Ok(()),
            (None, _) => (Placed::Alone, layout::lone(size)),
            (Some(laid), Some(beside)) => {
                placement_laid(laid, focus, beside, terminal.view(), size)?
            }
        };
        let home = project
            .folder(shown.id())
            .ok_or("its project holds it not")?;
        let folder = match at {
            OpensAt::Folder(folder) if home.below(&folder).is_some() => folder,
            OpensAt::Folder(folder) => return Err(format!("{folder} is not in {home}")),
            OpensAt::Focused => focus
                .and_then(|focus| projects.holding_terminal(focus))
                .and_then(|(_, focused)| self.known.get(&focused.id()))
                .and_then(|known| self.listed.get(&known.key))
                .and_then(|listed| listed.cwd.as_ref().and_then(Cwd::folder).cloned())
                .filter(|cwd| home.below(cwd).is_some())
                .unwrap_or(home),
        };
        let cwd = folder.clone();
        let made = Terminal::new(terminal, folder, opens.runs());
        self.changed(Change::Open {
            worktree,
            view: View::Terminal(made),
            placed,
            size,
        })?;
        let last_focus = self.layout(worktree).map(LayoutRef::last_focus);
        assert_eq!(
            last_focus,
            Ok(Some(terminal.view())),
            "terminal {terminal} opens focused"
        );
        self.focus_on(Some(client), terminal.view());
        let opening = self.spawned(terminal, &cwd, opens, inner)?;
        self.awaits_made(
            opening.call,
            OnMade::Open(opening.then, Opener::Client(client)),
        );
        Ok(())
    }

    fn open_non_terminal(
        &mut self,
        client: ClientId,
        view: View,
        placed: Placed,
    ) -> Result<(), String> {
        let label = non_terminal_label(&view);
        let (worktree, _) = self.clients[&client]
            .showing()
            .expect("a showing client opens a view");
        let size = self.size_of(client);
        let id = layout::Leaf::id(&view);
        self.changed(Change::Open {
            worktree,
            view,
            placed,
            size,
        })?;
        let projects = self.kept()?;
        let held_in = projects.holding_view(id).map(|(it, _)| it.id());
        assert_eq!(
            held_in,
            Some(worktree),
            "{label} view {id} opened in its worktree"
        );
        assert!(
            projects.holding_terminal(id).is_none(),
            "{label} view {id} runs no terminal"
        );
        let ClientPlace::Showing { focus, .. } = &mut self.client(client).place else {
            unreachable!("a showing client opens a {label} view {id}");
        };
        *focus = Some(id);
        let last_focus = self.layout(worktree).map(LayoutRef::last_focus);
        assert_eq!(last_focus, Ok(Some(id)), "{label} view {id} opens focused");
        Ok(())
    }

    fn welcome(&mut self, client: ClientId) -> Result<(), String> {
        let (worktree, focus) = self.clients[&client]
            .showing()
            .expect("a showing client welcomes");
        let size = self.size_of(client);
        let view = self.store.fresh().map_err(Failed::said)?;
        let projects = self.kept()?;
        let (_, shown) = projects.find(worktree).ok_or("the worktree is gone")?;
        let beside = if focus.is_some() {
            BesideLaid::Focused
        } else {
            BesideLaid::Largest
        };
        let (placed, _) = placement(shown.layout(), focus, beside, view, size)?;
        self.open_non_terminal(client, View::Welcome(view), placed)
    }

    fn review(&mut self, client: ClientId) -> Result<(), String> {
        let (worktree, _) = self.clients[&client]
            .showing()
            .expect("a showing client reviews");
        let size = self.size_of(client);
        let view = self.store.fresh().map_err(Failed::said)?;
        let projects = self.kept()?;
        let (_, shown) = projects.find(worktree).ok_or("the worktree is gone")?;
        let (placed, _) = placement(shown.layout(), None, BesideLaid::Tab, view, size)?;
        self.open_non_terminal(client, View::Review(view), placed)
    }

    fn open_in_a_tab(&mut self, client: ClientId, asked: TabView) -> Result<(), String> {
        let (worktree, _) = self.clients[&client]
            .showing()
            .expect("a showing client opens a view in a tab");
        let (existing, placed) = {
            let projects = self.kept()?;
            let (_, shown) = projects.find(worktree).ok_or("the worktree is gone")?;
            let existing = shown.layout().views().find(|view| asked.is(view));
            let existing = existing.map(layout::Leaf::id);
            let placed = if shown.layout().laid().is_some() {
                Placed::Tab
            } else {
                Placed::Alone
            };
            (existing, placed)
        };
        if let Some(view) = existing {
            return self.focus(client, view);
        }
        let view = self.store.fresh().map_err(Failed::said)?;
        self.open_non_terminal(client, asked.view(view), placed)
    }

    fn file(&mut self, client: ClientId, path: RelativePath) -> Result<(), String> {
        let (worktree, _) = self.clients[&client]
            .showing()
            .expect("a showing client opens a file view");
        let existing = {
            let projects = self.kept()?;
            let (_, shown) = projects.find(worktree).ok_or("the worktree is gone")?;
            shown.layout().views().find_map(|view| match view {
                View::File { id, path: held } if *held == path => Some(*id),
                _ => None,
            })
        };
        if let Some(view) = existing {
            return self.focus(client, view);
        }
        let size = self.size_of(client);
        let view = self.store.fresh().map_err(Failed::said)?;
        let projects = self.kept()?;
        let (_, shown) = projects.find(worktree).ok_or("the worktree is gone")?;
        let (placed, _) = placement(shown.layout(), None, BesideLaid::Tab, view, size)?;
        self.open_non_terminal(client, View::File { id: view, path }, placed)
    }

    fn open_findings_background(&mut self, worktree: WorktreeId) -> Result<ViewId, String> {
        let (existing, previous_focus, placed, size) = {
            let projects = self.kept()?;
            let (_, shown) = projects.find(worktree).ok_or("the worktree is gone")?;
            let existing = shown
                .layout()
                .views()
                .find(|view| TabView::Findings.is(view));
            let existing = existing.map(layout::Leaf::id);
            let previous_focus = shown.layout().last_focus();
            let placed = if shown.layout().laid().is_some() {
                Placed::Tab
            } else {
                Placed::Alone
            };
            let size = self.worktree_size(worktree);
            (existing, previous_focus, placed, size)
        };
        if let Some(view) = existing {
            return Ok(view);
        }
        let view = self.store.fresh().map_err(Failed::said)?;
        self.changed(Change::Open {
            worktree,
            view: View::Findings(view),
            placed,
            size,
        })?;
        if let Some(previous) = previous_focus {
            self.relaid(Relaid::Focus { view: previous })?;
        }
        let projects = self.kept()?;
        let held_in = projects.holding_view(view).map(|(it, _)| it.id());
        assert_eq!(
            held_in,
            Some(worktree),
            "background findings view {view} opened in its worktree"
        );
        assert!(
            projects.holding_terminal(view).is_none(),
            "background findings view {view} runs no terminal"
        );
        if let Some(previous) = previous_focus {
            let last_focus = self.layout(worktree).map(LayoutRef::last_focus);
            assert_eq!(
                last_focus,
                Ok(Some(previous)),
                "background findings view {view} does not steal focus"
            );
        }
        Ok(view)
    }
    fn made(
        &mut self,
        terminal: TerminalViewId,
        key: TerminalKey,
        at: Instant,
        sized: Option<Size>,
        remade: Option<Remade>,
    ) {
        self.made_on(terminal, key, None, at, sized, remade);
    }

    fn made_on(
        &mut self,
        terminal: TerminalViewId,
        key: TerminalKey,
        mux: Option<MuxInstance>,
        at: Instant,
        sized: Option<Size>,
        remade: Option<Remade>,
    ) {
        assert!(
            at <= Instant::now(),
            "a terminal is made before it is heard"
        );
        let heard = Heard::Made { at, mux };
        let known = Known {
            key,
            heard,
            settled: sized,
            remade,
            sizing: TerminalSizing::Desktop,
        };
        assert!(
            !self.sleep_store.contains(terminal.view()),
            "terminal {terminal} is not sleeping when made"
        );
        assert!(
            self.known.insert(terminal, known).is_none(),
            "terminal {terminal} is made once"
        );
        self.wake_follower();
    }

    fn wake_follower(&mut self) {
        match self.follower.try_send(()) {
            Ok(()) | Err(TrySendError::Full(())) => {}
            Err(TrySendError::Disconnected(())) => {
                self.troubles
                    .say("the mux's terminals are followed no more".to_owned());
            }
        }
    }

    fn crashed(&mut self, gone: impl Fn(&Known) -> bool) {
        let now = Instant::now();
        let Layouts {
            known,
            restore_attempts,
            troubles,
            ..
        } = self;
        for (terminal, known) in known.iter().filter(|(_, known)| gone(known)) {
            let after = known
                .remade
                .as_ref()
                .map(|it| now.saturating_duration_since(it.at));
            match after {
                Some(after) if after < RESTORE_SETTLE => {
                    troubles.say(restore_attempts.crashed(terminal.view(), after));
                }
                Some(_) | None => restore_attempts.settled(terminal.view()),
            }
        }
    }

    fn restore(&mut self) {
        if !self.looked {
            return;
        }
        if self.awaiting.looking.is_some() {
            return;
        }
        if self.restore_round.is_empty() {
            self.restore_begin();
        }
        self.restore_some();
    }

    fn restore_begin(&mut self) {
        assert!(
            self.restore_round.is_empty(),
            "a round begins once the last one is done"
        );
        if self
            .restore_last_at
            .is_some_and(|at| at.elapsed() < RESTORE_PAUSE)
        {
            return;
        }
        let Some(projects) = self.store.projects() else {
            return;
        };
        let known = &self.known;
        let held = |terminal| projects.holding_terminal(terminal).is_some();
        let settled = |terminal: ViewId| {
            let terminal = projects.holding_terminal(terminal).map(|(_, it)| it.id());
            terminal
                .and_then(|terminal| known.get(&terminal))
                .is_some_and(|known| {
                    known
                        .remade
                        .as_ref()
                        .is_none_or(|it| it.at.elapsed() >= RESTORE_SETTLE)
                })
        };
        self.restore_attempts
            .retain(|terminal| held(terminal) && !settled(terminal));
        let attempts = &self.restore_attempts;
        let awaiting = &self.awaiting;
        let sleep_store = &self.sleep_store;
        let wanted = |terminal: &TerminalViewId| {
            !known.contains_key(terminal)
                && !sleep_store.contains(terminal.view())
                && attempts.wanted(terminal.view())
                && !awaiting.makes(*terminal)
                && !awaiting.closes(*terminal)
                && !awaiting.sleeps(*terminal)
        };
        let ids = || projects.terminals().map(|(_, terminal)| terminal.id());
        if !ids().any(|terminal| wanted(&terminal)) {
            return;
        }
        let lost: BTreeMap<ViewId, TerminalViewId> = ids()
            .filter(wanted)
            .map(|terminal| (terminal.view(), terminal))
            .collect();
        assert!(!lost.is_empty(), "a round begins with a terminal lost");
        let Some(call) = self.calls.tags() else {
            return;
        };
        self.restore_last_at = Some(Instant::now());
        assert!(
            self.awaiting.looking.replace((call, lost)).is_none(),
            "a round looks for its terminals once"
        );
        self.awaited();
    }

    fn adopt(&mut self, lost: BTreeMap<ViewId, TerminalViewId>, tags: Result<ListedTags, String>) {
        assert!(
            self.restore_round.is_empty(),
            "a round begins once its terminals are looked for"
        );
        let ListedTags { tags, mux } = match tags {
            Ok(tags) => tags,
            Err(failure) => {
                for terminal in lost.keys() {
                    let said = self.restore_attempts.failed(*terminal, &failure);
                    self.troubles.say(said);
                }
                return;
            }
        };
        let mut adopted = BTreeSet::new();
        for (tag, key) in tags {
            let Some(&terminal) = tagged(&tag).and_then(|view| lost.get(&view)) else {
                continue;
            };
            if self.known.contains_key(&terminal)
                || self.sleep_store.contains(terminal.view())
                || self.known.values().any(|known| known.key == key)
                || self.awaiting.closes(terminal)
                || self.awaiting.sleeps(terminal)
                || !adopted.insert(terminal)
            {
                continue;
            }
            if !self.listed.contains_key(&key)
                && self
                    .listed_watermark
                    .is_some_and(|watermark| watermark.covers(mux, key))
            {
                self.end_covered_missing(terminal, None);
                continue;
            }
            self.made_on(terminal, key, mux, Instant::now(), None, None);
            self.mark_seen_if_listed(terminal, key);
        }
        let lost: BTreeSet<TerminalViewId> = lost.into_values().collect();
        assert!(adopted.is_subset(&lost), "only a lost terminal is adopted");
        let keys: BTreeSet<TerminalKey> = self.known.values().map(|known| known.key).collect();
        assert_eq!(
            keys.len(),
            self.known.len(),
            "no terminal adopted shares a key"
        );
        self.restore_round = lost.difference(&adopted).copied().collect();
    }

    fn restore_room(&self) -> bool {
        self.calls.room() && self.awaiting.restoring() < RESTORES_PER_PASS
    }

    fn restore_some(&mut self) {
        let until = Instant::now() + FOLDER_LOOK;
        let mut remade = 0;
        while remade < RESTORES_PER_PASS && Instant::now() < until {
            let Some(terminal) = self.restore_round.pop_first() else {
                break;
            };
            if self.known.contains_key(&terminal) || self.sleep_store.contains(terminal.view()) {
                continue;
            }
            if self.awaiting.makes(terminal)
                || self.awaiting.closes(terminal)
                || self.awaiting.sleeps(terminal)
            {
                continue;
            }
            let held = |it: &Projects| it.holding_terminal(terminal.view()).is_some();
            let held = self.store.projects().is_some_and(held);
            if !held {
                continue;
            }
            if !self.restore_room() {
                self.restore_round.insert(terminal);
                break;
            }
            remade += 1;
            match self.remade(terminal) {
                Ok(restoring) => {
                    let then = OnMade::Restore(restoring.then, Remaker::Round);
                    self.awaits_made(restoring.call, then);
                }
                Err(why) => {
                    let said = self.restore_attempts.failed(terminal.view(), &why);
                    self.troubles.say(said);
                }
            }
        }
        assert!(
            remade <= RESTORES_PER_PASS,
            "a pass restores no more than its share"
        );
    }

    fn remade(&mut self, terminal: TerminalViewId) -> Result<Pending<MakeCall, Restoring>, String> {
        let projects = self.kept()?;
        let held = projects.holding_terminal(terminal.view());
        let (held_in, held) = held.ok_or("no layout holds it")?;
        let (project, worktree) = projects.find(held_in.id()).expect("a layout's worktree is");
        let worktree_folder = project
            .folder(worktree.id())
            .ok_or("its project holds it not")?;
        let kept_folder = held.folder().clone();
        let runs = held.runs().clone();
        let layout = worktree.layout();
        let size = self.worktree_size(held_in.id());
        let inner = placed(layout, terminal.view(), size);
        let inner = inner.expect("a layout lays out the terminals it holds");
        let (folder, changed_folder) = if is_folder(&kept_folder)? {
            (kept_folder, false)
        } else if is_folder(&worktree_folder)? {
            (worktree_folder, true)
        } else {
            let (kept, theirs) = (kept_folder.as_str(), worktree_folder.as_str());
            return Err(format!(
                "neither {kept} nor its worktree's {theirs} is a folder"
            ));
        };
        if runs == Runs::ShipLog {
            let (program, args) = crate::flows::ship_log::log_command(held_in.id())?;
            let runs = RunsOwned::Command {
                program,
                args,
                env: MuxEnv::new(),
            };
            return self.spawn_log(terminal, folder, runs, inner);
        }
        let stored = self.resume_store.get(terminal.view()).cloned();
        self.spawn_restored(
            terminal,
            &folder,
            changed_folder,
            &runs,
            inner,
            stored.as_ref(),
        )
    }

    fn spawn_log(
        &mut self,
        terminal: TerminalViewId,
        folder: Dir,
        runs: RunsOwned,
        inner: Size,
    ) -> Result<Pending<MakeCall, Restoring>, String> {
        let call = self
            .make(terminal, folder, runs, inner, calls::McpContext::Disabled)
            .ok_or_else(|| calls::UNCALLED.to_owned())?;
        Ok(Pending {
            call,
            then: Restoring {
                terminal,
                inner,
                restore: None,
                care: Aftercare {
                    forget_home: false,
                    clear_resume: false,
                    ran: None,
                },
                continue_plan: None,
            },
        })
    }

    fn spawn_restored(
        &mut self,
        terminal: TerminalViewId,
        folder: &Dir,
        changed_folder: bool,
        runs: &Runs,
        inner: Size,
        stored: Option<&StoredResume>,
    ) -> Result<Pending<MakeCall, Restoring>, String> {
        assert!(
            !self.known.contains_key(&terminal),
            "restored terminal {terminal} is not already known"
        );
        if !self.calls.room() {
            return Err(calls::UNCALLED.to_owned());
        }
        if let Some(stored) = stored {
            return self.remade_saved(terminal, folder, changed_folder, runs, inner, stored);
        }

        let cwd = folder.clone();
        let opened = RunsOwned::Shell(self.shell.clone());
        let restore = match runs {
            Runs::Shell | Runs::ShipLog => None,
            Runs::Command(line) | Runs::Unrun(line) => {
                if line.as_str().contains('\n') {
                    let lines = format!("terminal {terminal}'s last command spans lines");
                    self.troubles
                        .say(format!("{lines}, and is kept, not typed"));
                    None
                } else {
                    Some(Restore::Typing(line.clone()))
                }
            }
        };
        let ran = match runs {
            Runs::Command(line) => Some(AftercareRan::Unrun {
                folder: folder.clone(),
                line: line.clone(),
            }),
            Runs::Shell | Runs::Unrun(_) | Runs::ShipLog => None,
        };
        let care = Aftercare {
            forget_home: changed_folder,
            clear_resume: false,
            ran,
        };
        let call = self
            .make(terminal, cwd, opened, inner, calls::McpContext::Disabled)
            .expect("calls.room() was checked before issuing restore call");
        Ok(Pending {
            call,
            then: Restoring {
                terminal,
                inner,
                restore,
                care,
                continue_plan: None,
            },
        })
    }

    fn remade_saved(
        &mut self,
        terminal: TerminalViewId,
        folder: &Dir,
        changed_folder: bool,
        runs: &Runs,
        inner: Size,
        stored: &StoredResume,
    ) -> Result<Pending<MakeCall, Restoring>, String> {
        if !self.calls.room() {
            return Err(calls::UNCALLED.to_owned());
        }
        let was_working = stored.was_working;
        let decision = decide_saved_resume(stored, &self.resume_config, &self.shell, folder);
        let (spawn_folder, opened, restore, clear_store, continue_plan) = match decision {
            SavedChoice::Resume {
                argv,
                cwd,
                mode,
                rule,
            } => {
                if let Err(why) = self.resume_store.mark_tried(terminal.view()) {
                    let program = escape_for_display(argv.program());
                    log::say(&format!(
                        "terminal {terminal}: not resuming saved program {program}, starting a shell (reason=store_unwritten: {why})"
                    ));
                    let plan = was_working.then(|| ContinuePlan::Skipped {
                        label: self.agent_continue_label(terminal.view(), &program),
                        reason: format!("resume store unwritten: {why}"),
                    });
                    (folder.clone(), SavedOpen::Shell, None, false, plan)
                } else {
                    let program = escape_for_display(argv.program());
                    log::say(&format!(
                        "terminal {terminal}: resuming saved program {program} (rule {rule})"
                    ));
                    let plan = was_working.then(|| {
                        ContinuePlan::Deliver(ContinueSpec {
                            label: self.agent_continue_label(terminal.view(), &program),
                            program: program.clone(),
                            harness: harness_of_rule(&rule, argv.program()),
                        })
                    });
                    let open = match mode {
                        SavedResumeMode::Root => SavedOpen::Root(argv),
                        SavedResumeMode::InShell(kind) => SavedOpen::InShell { kind, argv },
                    };
                    (cwd, open, Some(Restore::Resuming), false, plan)
                }
            }
            SavedChoice::Skip { reason, program } => {
                let program = escape_for_display(&program);
                let reason = reason.as_str();
                log::say(&format!(
                    "terminal {terminal}: not resuming saved program {program}, starting a shell (reason={reason})"
                ));
                let plan = was_working.then(|| ContinuePlan::Skipped {
                    label: self.agent_continue_label(terminal.view(), &program),
                    reason: reason.to_owned(),
                });
                (folder.clone(), SavedOpen::Shell, None, true, plan)
            }
        };
        let cwd = spawn_folder.clone();
        let opened = match opened {
            SavedOpen::Shell => RunsOwned::Shell(self.shell.clone()),
            SavedOpen::Root(argv) => RunsOwned::Command {
                program: argv.program().to_owned(),
                args: argv.args().to_vec(),
                env: MuxEnv::new(),
            },
            SavedOpen::InShell { kind, argv } => RunsOwned::ResumeInShell {
                shell: self.shell.clone(),
                kind,
                argv,
            },
        };
        let mcp = self.mcp_context_for(terminal, &opened, calls::McpMode::Resume);
        let forget_home = changed_folder || spawn_folder != *folder;
        let ran = (*runs != Runs::Shell).then_some(AftercareRan::Shell {
            folder: spawn_folder,
        });
        let care = Aftercare {
            forget_home,
            clear_resume: clear_store,
            ran,
        };
        let call = self
            .make(terminal, cwd, opened, inner, mcp)
            .expect("calls.room() was checked before issuing restore call");
        Ok(Pending {
            call,
            then: Restoring {
                terminal,
                inner,
                restore,
                care,
                continue_plan,
            },
        })
    }

    fn unrun(&mut self) {
        let Layouts {
            known,
            errands,
            troubles,
            ..
        } = self;
        let mut owners: Option<BTreeMap<TerminalKey, TerminalViewId>> = None;
        for _ in 0..errands::ERRANDS_MAX {
            let Some(unrun) = errands.unrun() else {
                return;
            };
            match unrun {
                Unrun::Sized { key, size, why } => {
                    let owners = owners.get_or_insert_with(|| {
                        known
                            .iter()
                            .map(|(terminal, known)| (known.key, *terminal))
                            .collect()
                    });
                    let Some(known) = owners.get(&key).and_then(|it| known.get_mut(it)) else {
                        continue;
                    };
                    if known.settled == Some(size) {
                        known.settled = None;
                    }
                    troubles.say(format!("terminal {} is not sized: {why}", key.id));
                }
                Unrun::Pasted { terminals, why } => troubles.say(untyped(&terminals, &why)),
            }
        }
    }

    fn type_due(&mut self) {
        let Layouts {
            known,
            listed,
            errands,
            troubles,
            ..
        } = self;
        let now = Instant::now();
        let mut pastes_due: Vec<(TerminalViewId, TerminalKey, Line)> = Vec::new();
        let mut given_up_by: Vec<(TerminalViewId, Instant)> = Vec::new();
        for (terminal, known) in known.iter_mut() {
            let Some(remade) = &mut known.remade else {
                continue;
            };
            let Some(Restored::Typing { line, due, by }) = &remade.restored else {
                continue;
            };
            let is = listed.get(&known.key).map(|listed| &listed.is);
            match pasted(is, *due, *by, now) {
                Paste::Later => continue,
                Paste::Now => {
                    pastes_due.push((*terminal, known.key, line.clone()));
                    given_up_by.push((*terminal, *by));
                    continue;
                }
                Paste::Never => {
                    let untyped = format!("terminal {terminal}'s last command is not typed");
                    troubles.say(format!(
                        "{untyped}, as it ran or runs another program first"
                    ));
                }
            }
            remade.restored = None;
        }
        assert!(
            pastes_due.len() <= known.len(),
            "a paste is due only where one is restored"
        );
        if pastes_due.is_empty() {
            return;
        }
        assert_eq!(
            given_up_by.len(),
            pastes_due.len(),
            "each paste due has its last moment"
        );
        let terminals: Vec<TerminalViewId> = pastes_due.iter().map(|(it, ..)| *it).collect();
        let taken = errands.paste(pastes_due);
        for (terminal, by) in given_up_by {
            if taken || now >= by {
                let remade = known
                    .get_mut(&terminal)
                    .and_then(|known| known.remade.as_mut());
                remade
                    .expect("a paste due is of a terminal remade")
                    .restored = None;
            }
        }
        if !taken {
            troubles.say(untyped(&terminals, errands::UNTAKEN));
        }
    }

    fn on_mux_lost_terminals(&mut self, lost_views: &BTreeSet<ViewId>) {
        for &view in lost_views {
            if !self.pending_mux_lost.contains(&view) && self.pending_mux_lost.len() >= VIEWS_MAX {
                let _ = self.pending_mux_lost.pop_first();
            }
            self.pending_mux_lost.insert(view);
        }
        assert!(self.pending_mux_lost.len() <= VIEWS_MAX);
        self.flush_flow_exits();
        if self.resume_store.has_working_pending() {
            self.ensure_agent_restart_wave();
        }
    }

    fn ensure_agent_restart_wave(&mut self) {
        if self.agent_restart_wave.is_none() {
            if self.core.send(Core::RestartAgentsPending).is_err() {
                log::say("layouts could not tell core that agent restart recovery started");
            }
            self.agent_restart_wave = Some(AgentRestartWave::default());
        }
    }

    fn record_agent_restart_failure(&mut self, label: String, reason: String) {
        self.ensure_agent_restart_wave();
        if let Some(wave) = &mut self.agent_restart_wave {
            wave.failed.push(RestartFailure::new(label, reason));
        }
    }

    fn agent_continue_label(&self, view: ViewId, program: &str) -> String {
        let Some(projects) = self.store.projects() else {
            return format!("{program} (view {view})");
        };
        let Some((_, held)) = projects.holding_terminal(view) else {
            return format!("{program} (view {view})");
        };
        let folder = held.folder().as_str();
        let place = Path::new(folder)
            .file_name()
            .and_then(|name| name.to_str())
            .filter(|name| !name.is_empty())
            .unwrap_or(folder);
        if let Some(name) = held.name() {
            format!("{} in {place}", name.as_str())
        } else {
            format!("{program} in {place}")
        }
    }

    fn continue_due(&mut self) {
        if !self.pending_continues.is_empty() {
            let now = Instant::now();
            let Some(agents) = core::ask(&self.core, Core::AllAgents) else {
                return;
            };
            let mut parent_cache: HashMap<u32, Option<u32>> = HashMap::new();
            let mut ready: Vec<(
                TerminalViewId,
                TerminalKey,
                crate::process::AgentId,
                Option<Harness>,
            )> = Vec::new();
            let mut immediate_failures: Vec<(
                TerminalViewId,
                TerminalKey,
                crate::answers::ContinueSkip,
            )> = Vec::new();
            let shell_name = self.shell.name().to_owned();
            for (&terminal, pending) in &mut self.pending_continues {
                if pending.sending {
                    continue;
                }
                let Some(known) = self.known.get(&terminal) else {
                    immediate_failures.push((
                        terminal,
                        pending.key,
                        crate::answers::ContinueSkip::TerminalGone,
                    ));
                    continue;
                };
                if known.key != pending.key {
                    immediate_failures.push((
                        terminal,
                        pending.key,
                        crate::answers::ContinueSkip::TerminalGone,
                    ));
                    continue;
                }
                let Some(listed) = self.listed.get(&pending.key) else {
                    if now >= pending.deadline {
                        immediate_failures.push((
                            terminal,
                            pending.key,
                            crate::answers::ContinueSkip::Failed(
                                "terminal did not report in time".to_owned(),
                            ),
                        ));
                    }
                    continue;
                };
                let Is::Running {
                    root,
                    front,
                    doing,
                    last_input_at,
                    statuses,
                    ..
                } = &listed.is
                else {
                    immediate_failures.push((
                        terminal,
                        pending.key,
                        crate::answers::ContinueSkip::TerminalGone,
                    ));
                    continue;
                };
                if last_input_at.is_some() {
                    immediate_failures.push((
                        terminal,
                        pending.key,
                        crate::answers::ContinueSkip::UserTyped,
                    ));
                    continue;
                }
                let front_pid = front.as_ref().map(|f| f.pid.get());
                let matched = terminal_agents(pending.key, root.get(), &agents, &mut parent_cache);
                let blocked_in_osc = statuses.children().iter().any(|child| {
                    matches!(
                        child.status.phase,
                        lune_protocol::program_status::ProgramPhase::Blocked { .. }
                    )
                }) || matches!(
                    statuses.root.as_ref().map(|root| &root.phase),
                    Some(lune_protocol::program_status::ProgramPhase::Blocked { .. })
                );
                if blocked_in_osc
                    || matched.iter().any(|agent| {
                        matches!(agent.status.status(), Some(ActiveStatus::Blocked { .. }))
                    })
                {
                    immediate_failures.push((
                        terminal,
                        pending.key,
                        crate::answers::ContinueSkip::WaitingForUser(
                            "agent waiting for input".to_owned(),
                        ),
                    ));
                    continue;
                }
                let foreground_agent = matched.iter().find(|agent| {
                    agent_owns_foreground(agent.pid.get(), root.get(), front_pid, &mut parent_cache)
                });
                let working_in_osc = matches!(
                    statuses.root.as_ref().map(|root| &root.phase),
                    Some(lune_protocol::program_status::ProgramPhase::Working { .. })
                );
                if working_in_osc || matched.iter().any(|agent| agent.is_working()) {
                    if foreground_agent.is_some() {
                        pending.saw_agent = true;
                    }
                    if now >= pending.deadline {
                        immediate_failures.push((
                            terminal,
                            pending.key,
                            crate::answers::ContinueSkip::AlreadyWorking,
                        ));
                    }
                    continue;
                }
                let shell_doing = crate::answers::is_shell_doing(doing.as_ref());
                let shell_front = crate::answers::is_shell_foreground(front.as_ref(), &shell_name);
                if let Some(agent) = foreground_agent {
                    pending.saw_agent = true;
                    let idle_like = matches!(
                        agent.status.status(),
                        Some(
                            ActiveStatus::Idle | ActiveStatus::Done { .. } | ActiveStatus::Stopped
                        )
                    );
                    let shell_hosted_in_front_group = front_pid == Some(root.get())
                        && crate::process::pgid(agent.pid.get()) == Some(root.get());
                    if idle_like
                        && !shell_doing
                        && (!shell_front || shell_hosted_in_front_group)
                        && let Some(start) = crate::process::start(agent.pid.get())
                    {
                        ready.push((
                            terminal,
                            pending.key,
                            crate::process::AgentId::new(agent.pid, start),
                            pending.harness.or(Some(agent.harness)),
                        ));
                    } else if now >= pending.deadline {
                        immediate_failures.push((
                            terminal,
                            pending.key,
                            crate::answers::ContinueSkip::Failed(
                                "agent did not become ready in time".to_owned(),
                            ),
                        ));
                    }
                } else if is_plain_shell_without_agent(
                    pending.saw_agent,
                    shell_doing,
                    is_shell_alone(*root, front.as_ref(), &shell_name),
                    now,
                    pending.started_at,
                ) {
                    immediate_failures.push((
                        terminal,
                        pending.key,
                        crate::answers::ContinueSkip::PlainShell,
                    ));
                } else if now >= pending.deadline {
                    immediate_failures.push((
                        terminal,
                        pending.key,
                        crate::answers::ContinueSkip::Failed(
                            "agent did not become ready in time".to_owned(),
                        ),
                    ));
                }
            }
            for (terminal, key, skip) in immediate_failures {
                self.finish_continue(terminal, key, Err(skip));
            }
            for (terminal, key, agent_id, harness) in ready {
                let acquired = self
                    .continue_workers
                    .try_update(Ordering::AcqRel, Ordering::Acquire, |current| {
                        (current < CONTINUE_WORKERS_MAX).then_some(current + 1)
                    })
                    .is_ok();
                if !acquired {
                    break;
                }
                if let Some(pending) = self.pending_continues.get_mut(&terminal) {
                    pending.sending = true;
                }
                let tx = self.self_tx.clone();
                let workers = Arc::clone(&self.continue_workers);
                let shell_name = self.shell.name().to_owned();
                let spawned = thread::Builder::new()
                    .name("agent-continue".to_owned())
                    .spawn(move || {
                        let guard = ContinueWorkerGuard {
                            workers,
                            tx,
                            terminal,
                            key,
                            finished: false,
                        };
                        let outcome =
                            crate::answers::deliver_continue(key, &agent_id, harness, &shell_name);
                        guard.finish(outcome);
                    });
                if let Err(error) = spawned {
                    let prev = self.continue_workers.fetch_sub(1, Ordering::AcqRel);
                    assert!(prev > 0, "continue worker counter never underflows");
                    self.finish_continue(
                        terminal,
                        key,
                        Err(crate::answers::ContinueSkip::Failed(format!(
                            "could not spawn continue worker: {error}"
                        ))),
                    );
                }
            }
        }
        self.maybe_finish_agent_restart_wave();
    }

    fn finish_continue(
        &mut self,
        terminal: TerminalViewId,
        key: TerminalKey,
        outcome: Result<(), crate::answers::ContinueSkip>,
    ) {
        let Some(pending) = self.pending_continues.get(&terminal) else {
            return;
        };
        if pending.key != key {
            return;
        }
        let pending = self
            .pending_continues
            .remove(&terminal)
            .expect("checked entry exists");
        match outcome {
            Ok(()) => {
                log::say(&format!(
                    "terminal {terminal}: sent continue message to resumed {}",
                    pending.program
                ));
                self.ensure_agent_restart_wave();
                if let Some(wave) = &mut self.agent_restart_wave {
                    wave.resumed += 1;
                }
            }
            Err(skip) => {
                log::say(&format!(
                    "terminal {terminal}: did not send continue message to {}: {skip}",
                    pending.program
                ));
                self.record_agent_restart_failure(pending.label, skip.to_string());
            }
        }
        self.maybe_finish_agent_restart_wave();
    }

    fn maybe_finish_agent_restart_wave(&mut self) {
        if self.agent_restart_wave.is_none() {
            return;
        }
        if !self.looked
            || !self.restore_round.is_empty()
            || self.awaiting.restoring() > 0
            || self.awaiting.looking.is_some()
            || !self.pending_continues.is_empty()
        {
            return;
        }
        let pending_views = self.resume_store.working_pending_views();
        if !pending_views.is_empty()
            && let Some(projects) = self.store.projects()
        {
            let still_unrestored = pending_views.iter().any(|&view| {
                let Some((_, held)) = projects.holding_terminal(view) else {
                    return false;
                };
                let tid = held.id();
                !self.known.contains_key(&tid)
                    && !self.sleep_store.contains(view)
                    && self.restore_attempts.wanted(view)
            });
            if still_unrestored {
                return;
            }
        }
        let wave = self.agent_restart_wave.take().expect("checked wave exists");
        if self
            .core
            .send(Core::RestartAgentsDone(SideOutcome {
                resumed: wave.resumed,
                failed: wave.failed,
            }))
            .is_err()
        {
            log::say("layouts could not tell core that agent restart recovery finished");
        }
    }

    fn close(&mut self, view: ViewId) -> Result<Closes, Failed> {
        self.close_as(view, Recall::Kept)
    }

    fn is_asleep(&self, terminal: TerminalViewId) -> bool {
        self.sleep_store.contains(terminal.view())
            && !self.known.contains_key(&terminal)
            && !self.awaiting.sleeps(terminal)
    }

    fn close_as(&mut self, view: ViewId, recall: Recall) -> Result<Closes, Failed> {
        let projects = self.kept().map_err(Failed::NotKept)?;
        let unheld = || Failed::Refused(format!("no layout holds the view {view}"));
        let (_, held) = projects.holding_view(view).ok_or_else(unheld)?;
        match held.terminal().map(Terminal::id) {
            Some(terminal) if self.is_asleep(terminal) => {
                self.close_now(view, recall).map(|()| Closes::Now)
            }
            Some(terminal) => self.close_terminal(terminal, recall).map(Closes::Later),
            None => self.close_now(view, recall).map(|()| Closes::Now),
        }
    }

    fn close_now(&mut self, view: ViewId, recall: Recall) -> Result<(), Failed> {
        let recalled = self.recalled(view, recall)?;
        self.closed_as(view, recalled)
    }

    fn close_terminal(
        &mut self,
        terminal: TerminalViewId,
        recall: Recall,
    ) -> Result<Pending<CloseCall, ViewClosing>, Failed> {
        let view = terminal.view();
        match self.holding(terminal) {
            Holding::Held => {}
            Holding::Unheld => {
                return Err(Failed::Refused(format!("no layout holds the view {view}")));
            }
            Holding::Unkept(why) => return Err(Failed::NotKept(why)),
        }
        if self.known.contains_key(&terminal) {
            self.read_runs_for(&[terminal]);
        }
        let recalled = self.recalled(view, recall)?;
        let call = self.calls.close(self.shut_of(terminal));
        let call = call.ok_or_else(|| Failed::Unclosed(calls::UNCALLED.to_owned()))?;
        let closing = ViewClosing {
            view,
            terminal,
            recalled,
        };
        Ok(Pending {
            call,
            then: closing,
        })
    }

    fn closed_view(
        &mut self,
        closing: ViewClosing,
        closed: Result<bool, Unclosed>,
    ) -> Result<(), Failed> {
        let ViewClosing {
            view,
            terminal,
            recalled,
        } = closing;
        let found = match closed {
            Ok(found) => found,
            Err(Unclosed::Unlooked(why)) => {
                let unlooked = format!("terminal {view} is not looked for");
                return Err(Failed::Unclosed(format!("{unlooked}: {why}")));
            }
            Err(Unclosed::Unshut(why)) => return Err(Failed::Unclosed(why)),
        };
        let closed = match self.holding(terminal) {
            Holding::Held => self.closed_as(view, recalled),
            Holding::Unheld => return Ok(()),
            Holding::Unkept(why) => Err(Failed::NotKept(why)),
        };
        if closed.is_ok() {
            assert!(
                !self.known.contains_key(&terminal),
                "terminal {terminal} is known no more"
            );
        }
        if found {
            closed.map_err(half_closed(format!("terminal {view}")))
        } else {
            closed
        }
    }

    fn closed_with(&mut self, view: ViewId, source: CloseSource<'_>) -> Result<(), Failed> {
        let snapshot = self.snapshot_view(view, source)?;
        self.closed_as(view, Recalled::Kept(Box::new(snapshot)))
    }

    fn recalled(&self, view: ViewId, recall: Recall) -> Result<Recalled, Failed> {
        match recall {
            Recall::Kept => {
                let source = match self.kept().map_err(Failed::NotKept)?.holding_terminal(view) {
                    Some((_, terminal)) if !self.known.contains_key(&terminal.id()) => {
                        CloseSource::Ended(None)
                    }
                    Some(_) | None => CloseSource::Live,
                };
                let snapshot = self.snapshot_view(view, source)?;
                Ok(Recalled::Kept(Box::new(snapshot)))
            }
            Recall::Forgotten => Ok(Recalled::Forgotten),
        }
    }

    fn snapshot_view(&self, view: ViewId, source: CloseSource<'_>) -> Result<ClosedView, Failed> {
        let projects = self.kept().map_err(Failed::NotKept)?;
        let unheld = || Failed::Refused(format!("no layout holds the view {view}"));
        let (held_in, held_view) = projects.holding_view(view).ok_or_else(unheld)?;
        let (project, _) = projects
            .find(held_in.id())
            .expect("a worktree holding a view belongs to a project");
        Ok(self.snapshot_closed(project, held_in, held_view, source))
    }

    fn closed_as(&mut self, view: ViewId, recalled: Recalled) -> Result<(), Failed> {
        let projects = self.kept().map_err(Failed::NotKept)?;
        let unheld = || Failed::Refused(format!("no layout holds the view {view}"));
        let (held_in, held_view) = projects.holding_view(view).ok_or_else(unheld)?;
        let log = held_view
            .terminal()
            .filter(|terminal| terminal.is_ship_log())
            .map(Terminal::id);
        if let Some(log) = log
            && matches!(recalled, Recalled::Forgotten)
        {
            self.log_ended(log);
            return Ok(());
        }
        let worktree = held_in.id();
        let shown_anew = shows_anew_closing(held_in.layout(), view);
        let heir = held_in.layout().heir(view);
        let terminal = held_view.terminal().map(Terminal::id);
        let history_count = self.closed_views.len();
        let forgotten = matches!(recalled, Recalled::Forgotten);
        let change = Change::Close { view };
        if heir.is_none() {
            self.followed(change)?;
        } else if let Some(why) = self.store.followed(change)? {
            self.unwritten(&why);
        }
        if let Recalled::Kept(snapshot) = recalled
            && (log.is_none() || heir.is_none())
        {
            self.push_closed(*snapshot);
        }
        if log.is_some() && self.flows.is_some() {
            self.queue_flow_exit(view, lune_domain::flows::TerminalExit::Unknown);
            self.flush_flow_exits();
        }
        if let Some(terminal) = terminal {
            self.closing_asks.remove(&view);
            self.ask_input_baselines.remove(&view);
            self.remove_known(terminal);
            self.resume_synth.remove(terminal);
            self.idle_tracker.remove(terminal);
            self.homes.forget(terminal);
            if let Err(why) = self.resume_store.remove(view) {
                self.troubles
                    .say(format!("terminal {terminal}'s resume record: {why}"));
            }
            match self.sleep_store.remove(view) {
                Ok(sleep::store::Removed::Persisted) => {}
                Ok(sleep::store::Removed::InMemoryOnly(why)) | Err(why) => {
                    self.troubles
                        .say(format!("terminal {terminal}'s sleep record: {why}"));
                }
            }
        }
        let mut focus_moved = false;
        for client in self.clients.values_mut() {
            if let ClientPlace::Showing { focus, .. } = &mut client.place
                && *focus == Some(view)
            {
                *focus = heir;
                focus_moved = true;
            }
        }
        let projects = self.kept().map_err(Failed::NotKept)?;
        assert!(
            projects.holding_view(view).is_none(),
            "view {view} left its layout"
        );
        if let Some(heir) = heir {
            assert!(
                projects.holding_view(heir).is_some(),
                "view {heir} took the room it left"
            );
        }
        let focused = self.clients.values().any(|client| {
            matches!(client.place, ClientPlace::Showing { focus, .. } if focus == Some(view))
        });
        assert!(!focused, "no client focuses view {view}, which closed");
        if forgotten {
            assert_eq!(
                self.closed_views.len(),
                history_count,
                "a forgotten close leaves the undo-close history alone"
            );
        }
        if focus_moved {
            if shown_anew {
                self.wake_visible_in(worktree, heir);
            } else if let Some(heir) = heir {
                self.wake_sleeping(heir);
            }
        }
        Ok(())
    }

    fn push_closed(&mut self, closed: ClosedView) {
        assert!(
            self.closed_views.len() <= CLOSED_VIEWS_MAX,
            "closed view history stays within CLOSED_VIEWS_MAX before push"
        );
        if self.closed_views.len() == CLOSED_VIEWS_MAX {
            self.closed_views.pop_front();
        }
        self.closed_views.push_back(closed);
        assert!(
            !self.closed_views.is_empty(),
            "pushing a closed view leaves history non-empty"
        );
        assert!(
            self.closed_views.len() <= CLOSED_VIEWS_MAX,
            "closed view history stays within CLOSED_VIEWS_MAX"
        );
    }

    fn forget_closed_project(&mut self, project: ProjectId) {
        assert!(
            self.closed_views.len() <= CLOSED_VIEWS_MAX,
            "closed view history stays within CLOSED_VIEWS_MAX before forget"
        );
        self.closed_views
            .retain(|entry| entry.place.project() != project);
        assert!(
            self.closed_views
                .iter()
                .all(|entry| entry.place.project() != project),
            "forgotten project {project} keeps no closed views"
        );
    }

    fn snapshot_worktree_views(
        &self,
        project: &Project,
        shown: WorktreeRef<'_>,
    ) -> Vec<ClosedView> {
        assert!(
            project.worktrees().any(|it| it.id() == shown.id()),
            "worktree {} belongs to project {}",
            shown.id(),
            project.id()
        );
        let Some(shown) = shown.laid() else {
            return Vec::new();
        };
        let focus = Some(shown.layout().last_focus());
        let mut views: Vec<&View> = shown.layout().views().collect();
        assert!(
            views.len() <= LAYOUT_VIEWS_MAX,
            "a worktree holds at most {LAYOUT_VIEWS_MAX} views"
        );
        if let Some(focused) = focus {
            let focused_index = views
                .iter()
                .position(|it| layout::Leaf::id(*it) == focused)
                .expect("last_focus is a view in the layout");
            let focused_view = views.remove(focused_index);
            views.push(focused_view);
        }
        let snapshots: Vec<ClosedView> = views
            .iter()
            .map(|view| {
                let source = match view {
                    View::Terminal(terminal) if !self.known.contains_key(&terminal.id()) => {
                        CloseSource::Ended(None)
                    }
                    _ => CloseSource::Live,
                };
                self.snapshot_closed(project, shown, view, source)
            })
            .collect();
        assert_eq!(
            snapshots.len(),
            views.len(),
            "every view in the worktree is snapshotted"
        );
        snapshots
    }

    fn snapshot_closed(
        &self,
        project: &Project,
        worktree: WorktreeRef<'_, &Laid>,
        held: &View,
        source: CloseSource<'_>,
    ) -> ClosedView {
        let view_id = layout::Leaf::id(held);
        assert!(
            worktree.layout().holds(view_id),
            "snapshotted view {view_id} belongs to worktree {}",
            worktree.id()
        );
        let place = match project.holds() {
            Holds::Folder(_) | Holds::Scratch(_) | Holds::Visit(_) => ClosedPlace::Folder {
                project: project.id(),
                worktree: worktree.id(),
            },
            Holds::Clone(_) => {
                let subfolder = project
                    .subfolder(worktree.id())
                    .expect("a clone worktree has a subfolder")
                    .clone();
                ClosedPlace::Clone {
                    project: project.id(),
                    worktree: worktree.id(),
                    subfolder,
                    worktree_name: worktree.renamed().cloned(),
                }
            }
            Holds::Git(_) => {
                let folder = project
                    .folder(worktree.id())
                    .expect("a git worktree has a folder");
                ClosedPlace::Git {
                    project: project.id(),
                    worktree: worktree.id(),
                    folder,
                    worktree_name: worktree.renamed().cloned(),
                }
            }
        };
        let last_listed = match source {
            CloseSource::Live => None,
            CloseSource::Ended(last_listed) => last_listed,
        };
        let kind = match held {
            View::Terminal(terminal) => {
                let known = self.known.get(&terminal.id());
                let listed = last_listed.or_else(|| known.and_then(|it| self.listed.get(&it.key)));
                let restored = known
                    .and_then(|it| it.remade.as_ref())
                    .and_then(|it| it.restored.as_ref());
                let TerminalSnapshot { folder, runs, .. } = if terminal.is_ship_log() {
                    TerminalSnapshot {
                        folder: terminal.folder().clone(),
                        runs: Runs::Shell,
                        keeps_restored: false,
                    }
                } else {
                    terminal_runs_snapshot(terminal, restored, listed, &self.shell)
                };
                let still_resuming = matches!(restored, Some(Restored::Resuming { .. }));
                let listing = listed_close_state(listed, still_resuming, &self.shell);
                let synthesized = match source {
                    CloseSource::Live => self.resume_synth.state(terminal.id()),
                    CloseSource::Ended(_) => self
                        .resume_synth
                        .get(terminal.id())
                        .map(SynthesizedResume::Grace),
                };
                let resume = choose_closed_resume(
                    listing,
                    synthesized,
                    self.resume_store.get(terminal.id().view()),
                );
                ClosedKind::Terminal(Box::new(ClosedTerminal {
                    folder,
                    runs,
                    name: terminal.name().filter(|_| !terminal.is_ship_log()).cloned(),
                    resume,
                }))
            }
            View::Review(_) => ClosedKind::Review,
            View::Findings(_) => ClosedKind::Findings,
            View::Dashboard(_) => ClosedKind::Dashboard,
            View::File { path, .. } => ClosedKind::File(path.clone()),
            View::Board(_) => ClosedKind::Board,
            View::Welcome(_) => ClosedKind::Welcome,
        };
        ClosedView { place, kind }
    }

    fn revive_view(&mut self) -> Result<Changing, Failed> {
        let _ = self.kept().map_err(Failed::NotKept)?;
        assert!(
            self.closed_views.len() <= CLOSED_VIEWS_MAX,
            "closed view history stays within CLOSED_VIEWS_MAX before revive"
        );
        let mut folder_cache = BTreeMap::new();
        let mut clone_cache = BTreeMap::new();
        for _ in 0..CLOSED_VIEWS_MAX {
            let Some(entry) = self.closed_views.pop_back() else {
                return Err(Failed::Refused("nothing closed to revive".to_owned()));
            };
            let prepared =
                match self.resolve_revive_target(&entry, &mut folder_cache, &mut clone_cache) {
                    Ok(TargetResolution::Ready(prepared)) => prepared,
                    Ok(TargetResolution::Gone) => continue,
                    Err(failed) => {
                        self.push_closed(entry);
                        return Err(failed);
                    }
                };
            return match self.revive_entry(prepared) {
                Ok(Revived::Now(RevivedView { worktree, view })) => {
                    let outcome = self.revived(&worktree, view);
                    Ok(Changing::Done(outcome))
                }
                Ok(Revived::Later {
                    restoring,
                    worktree,
                    staged,
                }) => {
                    let revival = Revival {
                        entry,
                        worktree,
                        staged,
                    };
                    Ok(Changing::Reviving(restoring, Box::new(revival)))
                }
                Err(failure) => Err(self.unrevived(entry, failure)),
            };
        }
        assert!(
            self.closed_views.is_empty(),
            "reviving checked every closed view"
        );
        Err(Failed::Refused("nothing closed to revive".to_owned()))
    }

    fn revived(&mut self, worktree: &RevivedWorktree, view: ViewId) -> Outcome {
        let worktree_id = worktree.id();
        for client in self.clients.values_mut() {
            if let ClientPlace::Showing {
                worktree: shown,
                focus,
                ..
            } = &mut client.place
                && *shown == worktree_id
            {
                *focus = Some(view);
            }
        }
        self.went(worktree_id);
        worktree.outcome(view)
    }

    fn unrevived(&mut self, entry: ClosedView, failure: ReviveFailure) -> Failed {
        match failure {
            ReviveFailure::Requeue(failed) => {
                self.push_closed(entry);
                failed
            }
            ReviveFailure::KeptInLayout(why) => Failed::Unopened(why),
        }
    }

    fn unopened_revived(
        &mut self,
        terminal: TerminalViewId,
        worktree: WorktreeId,
        staged: bool,
        why: &str,
    ) -> ReviveFailure {
        let unopened = match self.holding(terminal) {
            Holding::Held => self
                .followed(Change::Unopen { terminal })
                .map_err(Failed::said),
            Holding::Unheld => Ok(()),
            Holding::Unkept(why) => Err(why),
        };
        let failure_message = unopened_in(worktree, why);
        if staged && let Err(remove_why) = self.resume_store.remove(terminal.view()) {
            self.troubles
                .say(format!("terminal {terminal}'s resume record: {remove_why}"));
        }
        match unopened {
            Ok(()) => {
                self.homes.forget(terminal);
                let projects = self
                    .store
                    .projects()
                    .expect("projects just unopened are kept");
                assert!(
                    projects.holding_view(terminal.view()).is_none(),
                    "unopened terminal {terminal} left its layout"
                );
                ReviveFailure::Requeue(Failed::Refused(failure_message))
            }
            Err(rollback_why) => {
                self.troubles
                    .say(format!("terminal {terminal} stays lost: {rollback_why}"));
                ReviveFailure::KeptInLayout(failure_message)
            }
        }
    }

    fn resolve_revive_target(
        &self,
        entry: &ClosedView,
        folder_cache: &mut BTreeMap<Dir, bool>,
        clone_cache: &mut BTreeMap<ProjectId, Option<Listed>>,
    ) -> Result<TargetResolution, Failed> {
        let projects = self.kept().map_err(Failed::NotKept)?;
        let place = &entry.place;
        let (worktree_folder, target) =
            if let Some((project, shown)) = projects.find(place.worktree()) {
                let folder = project
                    .folder(place.worktree())
                    .expect("a held worktree has a folder");
                (folder, self.prepared_existing(place.worktree(), shown))
            } else {
                let Some(project) = projects.project_of(place.project()) else {
                    return Ok(TargetResolution::Gone);
                };
                match (project.holds(), place) {
                    (Holds::Folder(own), ClosedPlace::Folder { .. }) => (
                        project.dir().clone(),
                        self.prepared_existing(own.id(), own.as_ref()),
                    ),
                    (
                        Holds::Clone(rows),
                        ClosedPlace::Clone {
                            subfolder,
                            worktree_name,
                            ..
                        },
                    ) => {
                        if let Some((_, existing)) = rows.iter().find(|(it, _)| it == subfolder) {
                            let folder = project
                                .dir()
                                .try_at(subfolder)
                                .expect("a held clone worktree's folder fits PATH_BYTES_MAX");
                            (
                                folder,
                                self.prepared_existing_laid(existing.id(), existing.layout()),
                            )
                        } else {
                            let Ok(folder) = project.dir().try_at(subfolder) else {
                                return Ok(TargetResolution::Gone);
                            };
                            if !is_folder_cached(&folder, folder_cache).map_err(Failed::Refused)? {
                                return Ok(TargetResolution::Gone);
                            }
                            let Some(listed) = clone_listed_cached(
                                project.id(),
                                project.dir(),
                                folder_cache,
                                clone_cache,
                            )
                            .map_err(Failed::Refused)?
                            else {
                                return Ok(TargetResolution::Gone);
                            };
                            if !listed
                                .subfolders()
                                .is_some_and(|all| all.contains(subfolder))
                            {
                                return Ok(TargetResolution::Gone);
                            }
                            (
                                folder,
                                PreparedTarget::ReopenClone {
                                    project: project.id(),
                                    listed,
                                    subfolder: subfolder.clone(),
                                    name: worktree_name.clone(),
                                },
                            )
                        }
                    }
                    (
                        Holds::Git(rows),
                        ClosedPlace::Git {
                            folder,
                            worktree_name,
                            ..
                        },
                    ) => {
                        if let Some((_, existing)) = rows.iter().find(|(it, _)| it == folder) {
                            (
                                folder.clone(),
                                self.prepared_existing_laid(existing.id(), existing.layout()),
                            )
                        } else {
                            if !is_folder_cached(folder, folder_cache).map_err(Failed::Refused)? {
                                return Ok(TargetResolution::Gone);
                            }
                            let Some(listed) = clone_listed_cached(
                                project.id(),
                                project.dir(),
                                folder_cache,
                                clone_cache,
                            )
                            .map_err(Failed::Refused)?
                            else {
                                return Ok(TargetResolution::Gone);
                            };
                            if !listed.dirs().is_some_and(|dirs| dirs.contains(folder)) {
                                return Ok(TargetResolution::Gone);
                            }
                            (
                                folder.clone(),
                                PreparedTarget::ReopenGit {
                                    project: project.id(),
                                    listed,
                                    folder: folder.clone(),
                                    name: worktree_name.clone(),
                                },
                            )
                        }
                    }
                    (Holds::Folder(_), ClosedPlace::Clone { .. } | ClosedPlace::Git { .. })
                    | (Holds::Clone(_), ClosedPlace::Folder { .. } | ClosedPlace::Git { .. })
                    | (Holds::Git(_), ClosedPlace::Folder { .. } | ClosedPlace::Clone { .. })
                    | (Holds::Scratch(_) | Holds::Visit(_), _) => {
                        return Ok(TargetResolution::Gone);
                    }
                }
            };

        let kind = match &entry.kind {
            ClosedKind::Terminal(closed_terminal) => {
                let ClosedTerminal {
                    folder,
                    runs,
                    name,
                    resume,
                } = closed_terminal.as_ref();
                let (spawn_folder, changed_folder) = if is_folder_cached(folder, folder_cache)
                    .map_err(Failed::Refused)?
                {
                    (folder.clone(), false)
                } else if folder != &worktree_folder
                    && is_folder_cached(&worktree_folder, folder_cache).map_err(Failed::Refused)?
                {
                    (worktree_folder, true)
                } else {
                    return Ok(TargetResolution::Gone);
                };
                PreparedKind::Terminal(Box::new(PreparedTerminal {
                    spawn_folder,
                    changed_folder,
                    runs: runs.clone(),
                    name: name.clone(),
                    resume: resume.clone(),
                }))
            }
            ClosedKind::Review => PreparedKind::Review,
            ClosedKind::Findings => PreparedKind::Findings,
            ClosedKind::Dashboard => PreparedKind::Dashboard,
            ClosedKind::File(path) => PreparedKind::File(path.clone()),
            ClosedKind::Board => PreparedKind::Board,
            ClosedKind::Welcome => PreparedKind::Welcome,
        };

        Ok(TargetResolution::Ready(PreparedRevive { target, kind }))
    }

    fn prepared_existing(&self, worktree: WorktreeId, shown: WorktreeRef<'_>) -> PreparedTarget {
        assert_eq!(
            shown.id(),
            worktree,
            "prepared existing target matches its worktree"
        );
        match shown.layout().laid() {
            None => {
                let size = self.worktree_size(worktree);
                PreparedTarget::ExistingEmpty { worktree, size }
            }
            Some(laid) => self.prepared_existing_laid(worktree, laid),
        }
    }

    fn prepared_existing_laid(&self, worktree: WorktreeId, laid: &Laid) -> PreparedTarget {
        let size = self.worktree_size(worktree);
        PreparedTarget::ExistingLaid {
            worktree,
            size,
            focus: Some(laid.last_focus()),
        }
    }

    fn revive_entry(&mut self, prepared: PreparedRevive) -> Result<Revived, ReviveFailure> {
        if matches!(prepared.kind, PreparedKind::Terminal(_)) && !self.calls.room() {
            return Err(ReviveFailure::Requeue(Failed::Refused(
                calls::UNCALLED.to_owned(),
            )));
        }
        let mut terminal_spawn: Option<(TerminalViewId, Dir, bool, Runs, Option<PendingResume>)> =
            None;
        let view = match prepared.kind {
            PreparedKind::Terminal(prepared_terminal) => {
                let PreparedTerminal {
                    spawn_folder,
                    changed_folder,
                    runs,
                    name,
                    resume,
                } = *prepared_terminal;
                let terminal = self
                    .store
                    .fresh_terminal()
                    .map_err(ReviveFailure::Requeue)?;
                let made = Terminal::new(terminal, spawn_folder.clone(), runs.clone()).named(name);
                terminal_spawn = Some((terminal, spawn_folder, changed_folder, runs, resume));
                View::Terminal(made)
            }
            PreparedKind::Review => {
                View::Review(self.store.fresh().map_err(ReviveFailure::Requeue)?)
            }
            PreparedKind::Findings => {
                View::Findings(self.store.fresh().map_err(ReviveFailure::Requeue)?)
            }
            PreparedKind::Dashboard => {
                View::Dashboard(self.store.fresh().map_err(ReviveFailure::Requeue)?)
            }
            PreparedKind::File(path) => View::File {
                id: self.store.fresh().map_err(ReviveFailure::Requeue)?,
                path,
            },
            PreparedKind::Board => View::Board(self.store.fresh().map_err(ReviveFailure::Requeue)?),
            PreparedKind::Welcome => {
                View::Welcome(self.store.fresh().map_err(ReviveFailure::Requeue)?)
            }
        };
        let view_id = layout::Leaf::id(&view);

        let (revived_worktree, worktree, inner) = match prepared.target {
            PreparedTarget::ExistingEmpty { worktree, size } => {
                self.store
                    .change(Change::Open {
                        worktree,
                        view,
                        placed: Placed::Alone,
                        size,
                    })
                    .map_err(ReviveFailure::Requeue)?;
                (
                    RevivedWorktree::Existing(worktree),
                    worktree,
                    layout::lone(size),
                )
            }
            PreparedTarget::ExistingLaid {
                worktree,
                size,
                focus,
            } => {
                let projects = self
                    .kept()
                    .map_err(Failed::NotKept)
                    .map_err(ReviveFailure::Requeue)?;
                let (_, shown) = projects.find(worktree).ok_or_else(|| {
                    ReviveFailure::Requeue(Failed::Refused(format!(
                        "no worktree has the id {worktree}"
                    )))
                })?;
                let (placed, inner) =
                    placement(shown.layout(), focus, BesideLaid::Focused, view_id, size)
                        .or_else(|_| {
                            placement(shown.layout(), focus, BesideLaid::Largest, view_id, size)
                        })
                        .unwrap_or((Placed::Tab, layout::lone(size)));
                self.store
                    .change(Change::Open {
                        worktree,
                        view,
                        placed,
                        size,
                    })
                    .map_err(ReviveFailure::Requeue)?;
                (RevivedWorktree::Existing(worktree), worktree, inner)
            }
            PreparedTarget::ReopenClone {
                project,
                listed,
                subfolder,
                name,
            } => {
                let worktree = self
                    .store
                    .revive_worktree(ReviveWorktree {
                        project,
                        listed,
                        subfolder,
                        name,
                        view,
                    })
                    .map_err(ReviveFailure::Requeue)?;
                (
                    RevivedWorktree::Reopened(worktree),
                    worktree,
                    layout::lone(UNSHOWN_SIZE),
                )
            }
            PreparedTarget::ReopenGit {
                project,
                listed,
                folder,
                name,
            } => {
                let worktree = self
                    .store
                    .revive_git_worktree(lune_domain::projects::ReviveGitWorktree {
                        project,
                        listed,
                        folder,
                        name,
                        view,
                    })
                    .map_err(ReviveFailure::Requeue)?;
                (
                    RevivedWorktree::Reopened(worktree),
                    worktree,
                    layout::lone(UNSHOWN_SIZE),
                )
            }
        };
        let projects = self
            .store
            .projects()
            .expect("projects just changed are kept");
        let held_in = projects.holding_view(view_id).map(|(it, _)| it.id());
        assert_eq!(
            held_in,
            Some(worktree),
            "revived view {view_id} opened in its worktree"
        );
        let last_focus = self.layout(worktree).map(LayoutRef::last_focus);
        assert_eq!(
            last_focus,
            Ok(Some(view_id)),
            "revived view {view_id} opens focused"
        );

        if let Some((terminal, spawn_folder, changed_folder, runs, resume)) = terminal_spawn {
            enum StagedResume {
                None,
                Staged(StoredResume),
                StoreFailed,
            }
            let staged_resume = match resume {
                Some(saved) => match self.resume_store.upsert(
                    terminal.view(),
                    saved.source,
                    saved.record.clone(),
                ) {
                    Ok(()) => StagedResume::Staged(StoredResume {
                        source: saved.source,
                        record: saved.record,
                        attempt: ResumeAttempt::Pending,
                        was_working: false,
                    }),
                    Err(why) => {
                        self.troubles
                            .say(format!("terminal {terminal}'s resume record: {why}"));
                        StagedResume::StoreFailed
                    }
                },
                None => StagedResume::None,
            };
            let (spawn_runs, stored_resume) = match &staged_resume {
                StagedResume::None => (&runs, None),
                StagedResume::Staged(stored) => (&runs, Some(stored)),
                StagedResume::StoreFailed => (&Runs::Shell, None),
            };
            let staged = matches!(staged_resume, StagedResume::Staged(_));
            let restored = self.spawn_restored(
                terminal,
                &spawn_folder,
                changed_folder,
                spawn_runs,
                inner,
                stored_resume,
            );
            let mut restoring = match restored {
                Ok(restoring) => restoring,
                Err(why) => return Err(self.unopened_revived(terminal, worktree, staged, &why)),
            };
            if matches!(staged_resume, StagedResume::StoreFailed) && runs != Runs::Shell {
                assert!(
                    restoring.then.care.ran.is_none(),
                    "a terminal restored as a shell changes what it runs no more"
                );
                restoring.then.care.ran = Some(AftercareRan::Shell {
                    folder: spawn_folder,
                });
            }
            return Ok(Revived::Later {
                restoring,
                worktree: revived_worktree,
                staged,
            });
        }
        Ok(Revived::Now(RevivedView {
            worktree: revived_worktree,
            view: view_id,
        }))
    }

    fn heard_listed(&mut self, listed: TerminalsListed) {
        let TerminalsListed {
            mut terminals,
            scope,
            since,
        } = listed;
        let (whole, watermark) = match scope {
            ListingScope::Whole { watermark } => (true, watermark),
            ListingScope::Partial => (false, None),
        };
        self.looked |= whole;
        if whole {
            self.slept.retain(|key| terminals.contains_key(key));
        }
        terminals.retain(|key, _| !self.slept.contains(key));
        for known in self.known.values_mut() {
            if !known.made_since(since) {
                known.heard = Heard::Seen;
            }
        }
        let Some(projects) = self.store.projects() else {
            self.listed = terminals;
            self.listed_watermark = watermark;
            return;
        };
        let mut found: BTreeMap<TerminalViewId, (TerminalKey, Option<Size>)> = BTreeMap::new();
        for (&key, listed) in &terminals {
            let Some(view) = tagged(&listed.tag) else {
                continue;
            };
            let Some((_, held)) = projects.holding_terminal(view) else {
                let id = key.id;
                let unheld = format!("terminal {id} is tagged {view}, no terminal of a layout");
                self.troubles.say(unheld);
                continue;
            };
            let terminal = held.id();
            if self.awaiting.makes(terminal) || self.awaiting.sleeps(terminal) {
                continue;
            }
            if self.sleep_store.contains(view) {
                match self.sleep_store.remove(view) {
                    Ok(sleep::store::Removed::Persisted) => {
                        self.troubles.say(format!(
                            "terminal {terminal} is live in lune-mux; cleared stale sleep record"
                        ));
                    }
                    Ok(sleep::store::Removed::InMemoryOnly(why)) => {
                        self.troubles.say(format!(
                            "terminal {terminal} is live in lune-mux; cleared stale sleep record in memory only: {why}"
                        ));
                    }
                    Err(why) => {
                        self.troubles.say(format!(
                            "terminal {terminal} is live in lune-mux while sleeping, and sleep record could not be cleared: {why}"
                        ));
                        continue;
                    }
                }
            }
            if found.contains_key(&terminal) {
                let why = format!("two terminals are tagged {terminal}; the first is kept");
                self.troubles.say(why);
                continue;
            }
            found.insert(terminal, (key, listed.size));
        }
        let awaiting = &self.awaiting;
        let closing = |terminal: TerminalViewId| awaiting.closes(terminal);
        let ended: Vec<TerminalViewId> = if whole {
            let gone = |(terminal, known): &(&TerminalViewId, &Known)| {
                !found.contains_key(*terminal)
                    && (known.heard == Heard::Seen || known.covered_by(watermark))
                    && !closing(**terminal)
            };
            self.known
                .iter()
                .filter(gone)
                .map(|(terminal, _)| *terminal)
                .collect()
        } else {
            let unread = "a listing is not read whole, and so no terminal is ended";
            self.troubles.say(unread.to_owned());
            Vec::new()
        };
        let before_keys: BTreeMap<TerminalViewId, TerminalKey> = self
            .known
            .iter()
            .map(|(terminal, known)| (*terminal, known.key))
            .collect();
        let owners: BTreeMap<TerminalKey, TerminalViewId> = found
            .iter()
            .map(|(terminal, (key, _))| (*key, *terminal))
            .collect();
        self.retain_known(|terminal, known| {
            owners.get(&known.key).is_none_or(|owner| owner == terminal)
        });
        for (terminal, (key, size)) in found {
            match self.known.get_mut(&terminal) {
                Some(known) if known.key == key => {
                    known.heard = Heard::Seen;
                    if size.is_some() {
                        known.settled = size;
                        if matches!(
                            known.sizing,
                            TerminalSizing::Restoring(wanted) if size == Some(wanted)
                        ) {
                            known.sizing = TerminalSizing::Desktop;
                        }
                    }
                }
                Some(_) | None => {
                    let heard = Heard::Seen;
                    let (settled, remade) = (size, None);
                    let known = Known {
                        key,
                        heard,
                        settled,
                        remade,
                        sizing: TerminalSizing::Desktop,
                    };
                    if let Some(old) = self.known.insert(terminal, known) {
                        old.close_hold();
                    }
                }
            }
        }
        let keys: BTreeSet<TerminalKey> = self.known.values().map(|known| known.key).collect();
        assert_eq!(
            keys.len(),
            self.known.len(),
            "no two terminals share a key of lune-mux"
        );
        let before = std::mem::replace(&mut self.listed, terminals);
        self.listed_watermark = watermark;
        if self.flows.is_some() {
            let newly_ended: Vec<(ViewId, lune_domain::flows::TerminalExit)> = self
                .known
                .iter()
                .filter_map(|(&terminal, known)| {
                    let Is::Ended { exit, .. } = self.listed.get(&known.key)?.is else {
                        return None;
                    };
                    if self.awaiting.closes(terminal) {
                        return None;
                    }
                    let already_ended = before_keys.get(&terminal).copied() == Some(known.key)
                        && before
                            .get(&known.key)
                            .is_some_and(|was| matches!(was.is, Is::Ended { .. }));
                    (!already_ended).then_some((terminal.view(), exit))
                })
                .collect();
            assert!(newly_ended.len() <= self.known.len());
            for (view, exit) in newly_ended {
                self.queue_flow_exit(view, exit);
            }
            for &terminal in &ended {
                let already_ended = before_keys
                    .get(&terminal)
                    .and_then(|key| before.get(key))
                    .is_some_and(|was| matches!(was.is, Is::Ended { .. }));
                if !already_ended {
                    self.queue_flow_exit(
                        terminal.view(),
                        lune_domain::flows::TerminalExit::Unknown,
                    );
                }
            }
            self.flush_flow_exits();
        }
        self.logs_ended(&ended);
        for terminal in ended {
            if self.is_ship_log(terminal.view()) {
                continue;
            }
            let last = before_keys.get(&terminal).and_then(|key| before.get(key));
            if let Err(failed) = self.closed_with(terminal.view(), CloseSource::Ended(last)) {
                let stays = format!("terminal {terminal} ended, and stays in its layout");
                self.troubles.say(format!("{stays}: {}", failed.said()));
            }
        }
        if runs_changed(&self.known, &before_keys, &before, &self.listed) {
            self.read_runs();
        }
        self.observe_ask_activity();
    }

    fn logs_ended(&mut self, gone: &[TerminalViewId]) {
        let Some(projects) = self.store.projects() else {
            return;
        };
        let logs: Vec<TerminalViewId> = projects
            .terminals()
            .map(|(_, terminal)| terminal)
            .filter(|terminal| terminal.is_ship_log())
            .map(Terminal::id)
            .collect();
        for log in logs {
            if gone.contains(&log) {
                self.log_ended(log);
                continue;
            }
            let held_open = self
                .known
                .get(&log)
                .and_then(|known| self.listed.get(&known.key))
                .is_some_and(|listed| matches!(listed.is, Is::Ended { .. }));
            if !held_open || self.awaiting.closes(log) {
                continue;
            }
            match self.close_terminal(log, Recall::Forgotten) {
                Ok(closing) => self.awaits_closed(closing.call, closing.then, Asker::Flow),
                Err(failed) => self.troubles.say(format!(
                    "a ship's log {log} ended, and stays: {}",
                    failed.said()
                )),
            }
        }
    }

    fn sweep_runs_and_sleep(&mut self) {
        if self.sweep_in_flight {
            return;
        }
        self.sweep_in_flight = true;
        let input = self.build_sweep_probe_input();
        let core = self.core.clone();
        let tx = self.self_tx.clone();
        let spawned = thread::Builder::new()
            .name("sweep-probes".to_owned())
            .spawn(move || {
                let guard = SweepWorkerGuard { tx: Some(tx) };
                let Some(facts) = core::ask(&core, Core::SleepFacts) else {
                    guard.finish(SweepWorkerOutcome::MissingFacts);
                    return;
                };
                let now = Instant::now();
                let snapshot = run_sweep_probes(
                    input,
                    facts,
                    now,
                    crate::process::parent,
                    transcripts::claude_project_dirs,
                );
                guard.finish(SweepWorkerOutcome::Ready(Box::new(snapshot)));
            });
        if let Err(error) = spawned {
            assert!(self.sweep_in_flight, "sweep worker flag set before spawn");
            self.sweep_in_flight = false;
            self.troubles
                .say(format!("could not spawn sweep probe worker: {error}"));
        }
    }

    fn build_sweep_probe_input(&self) -> SweepProbeInput {
        assert!(self.known.len() <= VIEWS_MAX);
        let mut held_set = BTreeSet::new();
        let mut ship_logs = BTreeSet::new();
        for (_, terminal) in self
            .store
            .projects()
            .into_iter()
            .flat_map(Projects::terminals)
        {
            held_set.insert(terminal.id().view());
            if terminal.is_ship_log() {
                ship_logs.insert(terminal.id());
            }
        }
        let terminals: Vec<SweepTerminalInput> = self
            .known
            .iter()
            .filter(|(terminal, _)| !ship_logs.contains(terminal))
            .filter_map(|(&terminal, known)| {
                let listed = self.listed.get(&known.key)?;
                let fingerprint = terminal_probe_fingerprint(known.key, listed)?;
                let sleep_candidate = held_set.contains(&terminal.view())
                    && !self.sleep_store.contains(terminal.view())
                    && !self.awaiting.closes(terminal)
                    && !self.awaiting.makes(terminal)
                    && !self.awaiting.sleeps(terminal);
                Some(SweepTerminalInput {
                    live: LiveTerminal {
                        terminal,
                        key: fingerprint.key,
                        root_pid: fingerprint.root_pid,
                        front_pid: fingerprint.front_pid,
                        has_osc_7577: fingerprint.has_osc_7577,
                    },
                    fingerprint,
                    sleep_candidate,
                })
            })
            .collect();
        assert!(terminals.len() <= VIEWS_MAX);
        let projects_dir = claude::folder().map(|folder| folder.as_path().join("projects"));
        SweepProbeInput {
            resume_config_gen: self.resume_config_gen,
            sync_runs_gen: self.sync_runs_gen,
            terminals,
            resume_config: self.resume_config.clone(),
            probe_cache: self.resume_synth.probe_cache(),
            idle_snapshot: self.idle_tracker.probe_snapshot(),
            projects_dir,
        }
    }

    fn finish_sweep(&mut self, outcome: SweepWorkerOutcome) {
        assert!(self.sweep_in_flight, "sweep finishes only while in flight");
        self.sweep_in_flight = false;
        match outcome {
            SweepWorkerOutcome::MissingFacts => {
                self.troubles
                    .say("core did not answer sleep facts; skipping idle sleep sweep".to_owned());
            }
            SweepWorkerOutcome::WorkerFailed => {
                self.troubles.say(
                    "sweep probe worker ended unexpectedly; skipping idle sleep sweep".to_owned(),
                );
            }
            SweepWorkerOutcome::Ready(snapshot) => {
                self.apply_sweep_snapshot(*snapshot, Instant::now());
            }
        }
    }

    fn apply_sweep_snapshot(&mut self, snapshot: SweepProbeSnapshot, now: Instant) {
        assert!(snapshot.facts.agents.len() <= crate::statuses::AGENTS_MAX);
        assert!(self.known.len() <= VIEWS_MAX);
        assert!(snapshot.terminals.len() <= VIEWS_MAX);
        assert!(snapshot.missed_lookups.len() <= VIEWS_MAX);
        let ship_logs: BTreeSet<TerminalViewId> = self
            .store
            .projects()
            .into_iter()
            .flat_map(Projects::terminals)
            .filter(|(_, terminal)| terminal.is_ship_log())
            .map(|(_, terminal)| terminal.id())
            .collect();
        let live_terminals: BTreeMap<TerminalViewId, LiveProbeState> = self
            .known
            .iter()
            .filter(|(terminal, _)| !ship_logs.contains(terminal))
            .filter_map(|(&terminal, known)| {
                let listed = self.listed.get(&known.key)?;
                let fingerprint = terminal_probe_fingerprint(known.key, listed)?;
                let probe_fresh = snapshot
                    .terminals
                    .get(&terminal)
                    .is_some_and(|probed| probed.fingerprint == fingerprint);
                Some((
                    terminal,
                    LiveProbeState {
                        key: fingerprint.key,
                        has_osc_7577: fingerprint.has_osc_7577,
                        probe_fresh,
                    },
                ))
            })
            .collect();
        assert!(live_terminals.len() <= VIEWS_MAX);
        let runs_fresh = snapshot.resume_config_gen == self.resume_config_gen
            && snapshot.sync_runs_gen == self.sync_runs_gen;
        if runs_fresh && (!self.listed.is_empty() || !self.resume_synth.is_empty()) {
            self.resume_synth
                .apply_probe(&live_terminals, snapshot.synthesized, now);
            self.apply_probed_runs(&snapshot.terminals, now);
        }
        self.apply_probed_sleep(
            &snapshot.facts,
            &snapshot.terminals,
            &snapshot.missed_lookups,
            now,
        );
    }

    fn apply_probed_runs(
        &mut self,
        probed: &BTreeMap<TerminalViewId, ProbedTerminal>,
        now: Instant,
    ) {
        assert!(self.known.len() <= VIEWS_MAX);
        assert!(probed.len() <= VIEWS_MAX);
        if self.listed.is_empty() {
            return;
        }
        let Layouts {
            store,
            known,
            listed,
            shell,
            resume_store,
            resume_synth,
            troubles,
            ..
        } = self;
        let Some(projects) = store.projects() else {
            return;
        };
        let held_terminals = held_terminals(projects);
        let mut batch = BTreeMap::new();
        let mut ran = Vec::new();
        let mut elsewhere = Vec::new();
        for (terminal, known) in known.iter_mut() {
            let Some(listed) = listed.get(&known.key) else {
                continue;
            };
            let Some(&held) = held_terminals.get(&terminal.view()) else {
                continue;
            };
            if held.is_ship_log() {
                continue;
            }
            let was_working = match terminal_probe_fingerprint(known.key, listed) {
                Some(fingerprint) => {
                    let Some(probed_terminal) = probed.get(terminal) else {
                        continue;
                    };
                    if probed_terminal.fingerprint != fingerprint {
                        continue;
                    }
                    probed_terminal.was_working
                }
                None => false,
            };
            collect_terminal_run_update(
                *terminal,
                known,
                listed,
                held,
                shell,
                was_working,
                now,
                resume_store,
                resume_synth,
                troubles,
                &mut batch,
                &mut ran,
                &mut elsewhere,
            );
        }
        assert!(batch.len() <= VIEWS_MAX);
        if !batch.is_empty() {
            let batch_views: Vec<ViewId> = batch.keys().copied().collect();
            if let Err(why) = resume_store.apply_batch(batch) {
                for view in batch_views {
                    troubles.say(format!(
                        "terminal {view}'s resume record is not kept: {why}"
                    ));
                }
            }
        }
        assert!(
            ran.len() <= VIEWS_MAX,
            "a read runs no more terminals than are held"
        );
        if ran.is_empty() {
            return;
        }
        if let Err(why) = self.changed(Change::Ran(ran)) {
            self.troubles
                .say(format!("what the terminals run is not kept: {why}"));
            return;
        }
        for terminal in elsewhere {
            self.homes.mark(terminal);
        }
    }

    fn apply_probed_sleep(
        &mut self,
        facts: &SleepFacts,
        probed: &BTreeMap<TerminalViewId, ProbedTerminal>,
        missed_lookups: &[(TerminalViewId, TerminalKey, sleep::SessionLookup)],
        now: Instant,
    ) {
        assert!(facts.agents.len() <= crate::statuses::AGENTS_MAX);
        assert!(self.known.len() <= VIEWS_MAX);
        assert!(probed.len() <= VIEWS_MAX);
        assert!(missed_lookups.len() <= VIEWS_MAX);
        self.idle_tracker
            .retain(|terminal| self.known.contains_key(&terminal));
        let Some(projects) = self.store.projects() else {
            return;
        };
        let in_view = self.views_in_view(projects);
        let held_terminals = held_terminals(projects);
        let host_keys: BTreeSet<TerminalKey> = self
            .clients
            .values()
            .filter_map(|client| client.runs_in)
            .collect();
        let mut observations = Vec::new();
        let mut unprobed = BTreeMap::new();
        let mut fresh_terminals = BTreeSet::new();
        for (&terminal, known) in &self.known {
            assert!(!self.sleep_store.contains(terminal.view()));
            if self.awaiting.closes(terminal)
                || self.awaiting.makes(terminal)
                || self.awaiting.sleeps(terminal)
            {
                continue;
            }
            let Some(&held) = held_terminals.get(&terminal.view()) else {
                continue;
            };
            if held.is_ship_log() {
                continue;
            }
            let Some(listed) = self.listed.get(&known.key) else {
                continue;
            };
            let Some(fingerprint) = terminal_probe_fingerprint(known.key, listed) else {
                continue;
            };
            let Is::Running {
                viewers,
                last_input_at,
                ..
            } = &listed.is
            else {
                unreachable!("fingerprint exists only for running terminals");
            };
            let Some(probed_terminal) = probed
                .get(&terminal)
                .filter(|probed_terminal| probed_terminal.fingerprint == fingerprint)
            else {
                unprobed.insert(terminal, known.key);
                continue;
            };
            let probed_sleep = match &probed_terminal.sleep {
                SleepProbeResult::NotProbed => {
                    unprobed.insert(terminal, known.key);
                    continue;
                }
                SleepProbeResult::NoAgent => {
                    fresh_terminals.insert(terminal);
                    continue;
                }
                SleepProbeResult::Agent(probed_sleep) => {
                    fresh_terminals.insert(terminal);
                    probed_sleep
                }
            };
            let can_resume = self.resume_store.unkept().is_none()
                && self.sleep_store.unkept().is_none()
                && self
                    .resume_store
                    .get(terminal.view())
                    .is_some_and(|stored| {
                        matches!(
                            decide_saved_resume(
                                stored,
                                &self.resume_config,
                                &self.shell,
                                held.folder()
                            ),
                            SavedChoice::Resume { .. }
                        )
                    });
            let blocker = if host_keys.contains(&known.key) {
                Some(sleep::SleepBlocker::HostTerminal)
            } else if facts.flow_views.contains(&terminal.view()) {
                Some(sleep::SleepBlocker::FlowOwned)
            } else if facts.orchestrator_views.contains(&terminal.view()) {
                Some(sleep::SleepBlocker::Orchestrator)
            } else if !can_resume {
                Some(sleep::SleepBlocker::NotResumable)
            } else {
                probed_sleep.probe_blocker
            };
            let viewed =
                in_view.contains(&terminal.view()) || known.phone_hold().is_some() || *viewers > 0;
            observations.push(sleep::Observation {
                terminal,
                key: known.key,
                harness: probed_sleep.harness,
                agent_pid: probed_sleep.agent_pid,
                status: probed_sleep.status.clone(),
                blocker,
                has_saved_session: probed_sleep.has_saved_session,
                in_view: viewed,
                last_input_at: *last_input_at,
            });
        }
        assert!(observations.len() <= VIEWS_MAX);
        assert!(unprobed.len() <= VIEWS_MAX);
        for (terminal, key, lookup) in missed_lookups {
            if fresh_terminals.contains(terminal)
                && self
                    .known
                    .get(terminal)
                    .is_some_and(|known| known.key == *key)
            {
                self.idle_tracker.missed(*terminal, lookup.clone(), now);
            }
        }
        let due: Vec<(TerminalViewId, Harness, crate::process::AgentPid)> = self
            .idle_tracker
            .check_probed(&self.sleep_config, &observations, &unprobed, now)
            .into_iter()
            .map(|obs| (obs.terminal, obs.harness, obs.agent_pid))
            .collect();
        for (terminal, harness, agent_pid) in due {
            let topic = facts.topics.get(&agent_pid).cloned();
            if let Err(why) = self.put_to_sleep(terminal, harness, topic) {
                self.troubles
                    .say(format!("terminal {terminal} did not sleep: {why}"));
            }
        }
    }

    fn build_sweep_index<'a>(&self, agents: &'a [crate::agent::Agent]) -> SweepIndex<'a> {
        self.build_sweep_index_with_parent(agents, crate::process::parent)
    }

    fn build_sweep_index_with_parent<'a>(
        &self,
        agents: &'a [crate::agent::Agent],
        parent_lookup: impl FnMut(u32) -> Option<u32>,
    ) -> SweepIndex<'a> {
        self.build_sweep_index_scoped(agents, None, parent_lookup)
    }

    fn build_sweep_index_scoped<'a>(
        &self,
        agents: &'a [crate::agent::Agent],
        only: Option<&BTreeSet<TerminalViewId>>,
        parent_lookup: impl FnMut(u32) -> Option<u32>,
    ) -> SweepIndex<'a> {
        let ship_logs: BTreeSet<TerminalViewId> = self
            .store
            .projects()
            .into_iter()
            .flat_map(Projects::terminals)
            .filter(|(_, terminal)| terminal.is_ship_log())
            .map(|(_, terminal)| terminal.id())
            .collect();
        let live_terminals: Vec<LiveTerminal> = self
            .known
            .iter()
            .filter(|(terminal, _)| {
                !ship_logs.contains(terminal) && only.is_none_or(|set| set.contains(terminal))
            })
            .filter_map(|(&terminal, known)| {
                let listed = self.listed.get(&known.key)?;
                let Is::Running {
                    root,
                    front,
                    resumes,
                    ..
                } = &listed.is
                else {
                    return None;
                };
                Some(LiveTerminal {
                    terminal,
                    key: known.key,
                    root_pid: root.get(),
                    front_pid: front.as_ref().map(|f| f.pid.get()),
                    has_osc_7577: resumes.is_some(),
                })
            })
            .collect();
        SweepIndex::build(live_terminals, agents, parent_lookup)
    }

    fn read_runs(&mut self) {
        let agents = core::ask(&self.core, Core::AllAgents).unwrap_or_default();
        self.read_runs_with_agents(&agents);
    }

    fn read_runs_for(&mut self, only: &[TerminalViewId]) {
        assert!(only.len() <= VIEWS_MAX);
        if only.is_empty() {
            return;
        }
        let agents = core::ask(&self.core, Core::AllAgents).unwrap_or_default();
        let only_set: BTreeSet<TerminalViewId> = only.iter().copied().collect();
        let now = Instant::now();
        let mut index =
            self.build_sweep_index_scoped(&agents, Some(&only_set), crate::process::parent);
        self.read_runs_with_index_scoped(&mut index, Some(&only_set), now);
    }

    fn read_runs_with_agents(&mut self, agents: &[crate::agent::Agent]) {
        let now = Instant::now();
        let mut index = self.build_sweep_index(agents);
        self.read_runs_with_index(&mut index, now);
    }

    fn read_runs_with_index(&mut self, index: &mut SweepIndex<'_>, now: Instant) {
        self.read_runs_with_index_scoped(index, None, now);
    }

    fn read_runs_with_index_scoped(
        &mut self,
        index: &mut SweepIndex<'_>,
        only: Option<&BTreeSet<TerminalViewId>>,
        now: Instant,
    ) {
        assert!(self.known.len() <= VIEWS_MAX);
        if let Some(scope) = only {
            assert!(scope.len() <= VIEWS_MAX);
        } else {
            self.sync_runs_gen = self.sync_runs_gen.wrapping_add(1);
        }
        if self.listed.is_empty() && self.resume_synth.is_empty() {
            return;
        }
        if let Some(scope) = only {
            self.resume_synth
                .refresh_scoped(index, scope, &self.resume_config, now);
        } else {
            self.resume_synth.refresh(index, &self.resume_config, now);
        }
        if self.listed.is_empty() {
            return;
        }
        let Layouts {
            store,
            known,
            listed,
            shell,
            resume_store,
            resume_synth,
            troubles,
            ..
        } = self;
        let Some(projects) = store.projects() else {
            return;
        };
        let held_terminals = held_terminals(projects);
        let mut batch = BTreeMap::new();
        let mut ran = Vec::new();
        let mut elsewhere = Vec::new();
        for (terminal, known) in known.iter_mut() {
            if only.is_some_and(|set| !set.contains(terminal)) {
                continue;
            }
            let Some(listed) = listed.get(&known.key) else {
                continue;
            };
            let Some(&held) = held_terminals.get(&terminal.view()) else {
                continue;
            };
            if held.is_ship_log() {
                continue;
            }
            let (terminal_agents, parent_cache) = index.agents_and_parent_cache(*terminal);
            let was_working = terminal_is_working_agent(listed, terminal_agents, parent_cache);
            collect_terminal_run_update(
                *terminal,
                known,
                listed,
                held,
                shell,
                was_working,
                now,
                resume_store,
                resume_synth,
                troubles,
                &mut batch,
                &mut ran,
                &mut elsewhere,
            );
        }
        assert!(batch.len() <= VIEWS_MAX);
        if !batch.is_empty() {
            let batch_views: Vec<ViewId> = batch.keys().copied().collect();
            if let Err(why) = resume_store.apply_batch(batch) {
                for view in batch_views {
                    troubles.say(format!(
                        "terminal {view}'s resume record is not kept: {why}"
                    ));
                }
            }
        }
        assert!(
            ran.len() <= VIEWS_MAX,
            "a read runs no more terminals than are held"
        );
        if ran.is_empty() {
            return;
        }
        if let Err(why) = self.changed(Change::Ran(ran)) {
            self.troubles
                .say(format!("what the terminals run is not kept: {why}"));
            return;
        }
        for terminal in elsewhere {
            self.homes.mark(terminal);
        }
    }

    fn reload_resume(&mut self) -> api::ReloadResumeResponse {
        self.resume_config_gen = self.resume_config_gen.wrapping_add(1);
        let response = resume::reload(&mut self.resume_config);
        if let Some(api::reload_resume_response::Outcome::Failed(failed)) = &response.outcome {
            log::say(&format!("resume config reload failed: {}", failed.error));
        }
        for warning in &response.warnings {
            log::say(&format!("resume config: {warning}"));
        }
        self.sleep_config = sleep::config::load();
        if let Some(warning) = self.sleep_config.warning() {
            log::say(&format!("sleep config: {warning}"));
        }
        response
    }

    fn sleep_observations<Scan: FnMut(&Path) -> Vec<std::path::PathBuf>>(
        &mut self,
        facts: &SleepFacts,
        index: &mut SweepIndex<'_>,
        sessions: &mut ClaudeSessions<'_, Scan>,
        now: Instant,
    ) -> Vec<sleep::Observation> {
        assert!(facts.agents.len() <= crate::statuses::AGENTS_MAX);
        assert!(self.known.len() <= VIEWS_MAX);
        self.idle_tracker
            .retain(|terminal| self.known.contains_key(&terminal));
        let Some(projects) = self.store.projects() else {
            return Vec::new();
        };
        let in_view = self.views_in_view(projects);
        let held_terminals = held_terminals(projects);
        let host_keys: BTreeSet<TerminalKey> = self
            .clients
            .values()
            .filter_map(|client| client.runs_in)
            .collect();
        let mut observations = Vec::new();
        for (&terminal, known) in &self.known {
            assert!(!self.sleep_store.contains(terminal.view()));
            if self.awaiting.closes(terminal)
                || self.awaiting.makes(terminal)
                || self.awaiting.sleeps(terminal)
            {
                continue;
            }
            let Some(&held) = held_terminals.get(&terminal.view()) else {
                continue;
            };
            let Some(listed) = self.listed.get(&known.key) else {
                continue;
            };
            let Is::Running {
                root,
                front,
                viewers,
                last_input_at,
                ..
            } = &listed.is
            else {
                continue;
            };
            let front_pid = front.as_ref().map(|f| f.pid.get());
            let (candidates, parent_cache) = index.agents_and_parent_cache(terminal);
            let Some(agent) = primary_agent_among(root.get(), front_pid, candidates, parent_cache)
            else {
                continue;
            };
            let probe_blocker =
                sleep_probe_blocker(agent, candidates, root.get(), front_pid, parent_cache);
            let can_resume = self.resume_store.unkept().is_none()
                && self.sleep_store.unkept().is_none()
                && self
                    .resume_store
                    .get(terminal.view())
                    .is_some_and(|stored| {
                        matches!(
                            decide_saved_resume(
                                stored,
                                &self.resume_config,
                                &self.shell,
                                held.folder()
                            ),
                            SavedChoice::Resume { .. }
                        )
                    });
            let status = agent.status.status().cloned();
            let cached_saved = self
                .idle_tracker
                .has_saved_session(terminal, known.key, agent.pid);
            let saw_working = self
                .idle_tracker
                .saw_working(terminal, known.key, agent.pid);
            let has_saved_session = if cached_saved {
                true
            } else if matches!(status, Some(ActiveStatus::Idle | ActiveStatus::Stopped))
                && !saw_working
            {
                sessions.saved(terminal, known.key, agent, &mut self.idle_tracker, now)
            } else {
                false
            };
            let blocker = if host_keys.contains(&known.key) {
                Some(sleep::SleepBlocker::HostTerminal)
            } else if facts.flow_views.contains(&terminal.view()) {
                Some(sleep::SleepBlocker::FlowOwned)
            } else if facts.orchestrator_views.contains(&terminal.view()) {
                Some(sleep::SleepBlocker::Orchestrator)
            } else if !can_resume {
                Some(sleep::SleepBlocker::NotResumable)
            } else {
                probe_blocker
            };
            let viewed =
                in_view.contains(&terminal.view()) || known.phone_hold().is_some() || *viewers > 0;
            observations.push(sleep::Observation {
                terminal,
                key: known.key,
                harness: agent.harness,
                agent_pid: agent.pid,
                status,
                blocker,
                has_saved_session,
                in_view: viewed,
                last_input_at: *last_input_at,
            });
        }
        assert!(observations.len() <= VIEWS_MAX);
        observations
    }

    fn views_in_view(&self, projects: &Projects) -> BTreeSet<ViewId> {
        assert!(self.clients.len() <= CLIENTS_MAX);
        let mut shown = BTreeSet::new();
        for client in self.clients.values() {
            let Some((worktree, focus)) = client.showing() else {
                continue;
            };
            let Some((_, found)) = projects.find(worktree) else {
                continue;
            };
            let visible = visible_views(found.layout(), focus);
            assert!(visible.len() <= LAYOUT_VIEWS_MAX);
            for view in visible {
                shown.insert(view);
            }
        }
        assert!(shown.len() <= VIEWS_MAX);
        shown
    }

    fn put_to_sleep(
        &mut self,
        terminal: TerminalViewId,
        harness: Harness,
        topic: Option<Said>,
    ) -> Result<(), String> {
        let Some(known) = self.known.get(&terminal) else {
            return Err("terminal is not running".to_owned());
        };
        assert!(!self.sleep_store.contains(terminal.view()));
        let key = known.key;
        if self.awaiting.closes(terminal)
            || self.awaiting.makes(terminal)
            || self.awaiting.sleeps(terminal)
        {
            return Err("terminal is busy".to_owned());
        }
        let Some(stored) = self.resume_store.get(terminal.view()).cloned() else {
            return Err("terminal has no saved resume record".to_owned());
        };
        let Some(projects) = self.store.projects() else {
            return Err("projects are unkept".to_owned());
        };
        let Some((_, held)) = projects.holding_terminal(terminal.view()) else {
            return Err("no layout holds the terminal".to_owned());
        };
        if !matches!(
            decide_saved_resume(&stored, &self.resume_config, &self.shell, held.folder()),
            SavedChoice::Resume { .. }
        ) {
            return Err("resume record is not trusted".to_owned());
        }
        if let Some(why) = self.sleep_store.unkept() {
            return Err(why.to_owned());
        }
        if !self.calls.room() {
            return Err(calls::UNCALLED.to_owned());
        }
        let since = ReportedAt::from_system_time(SystemTime::now())?;
        let asleep = Asleep {
            harness,
            topic,
            since,
        };
        self.remove_known(terminal);
        self.resume_synth.remove(terminal);
        self.idle_tracker.remove(terminal);
        assert!(!self.known.contains_key(&terminal));
        self.ask_to_sleep(PuttingToSleep {
            terminal,
            key,
            asleep,
            then: AfterSleep::StayAsleep,
            asks_left: SLEEP_ASKS_MAX - 1,
        });
        log::say(&format!(
            "terminal {terminal}: putting {} agent to sleep",
            harness.program()
        ));
        Ok(())
    }

    fn ask_to_sleep(&mut self, putting: PuttingToSleep) {
        let call = self.calls.sleep(putting.key);
        let call = call.expect("a sleep has room for its call");
        let awaited = self.awaiting.sleeping.insert(call, putting);
        assert!(awaited.is_none(), "each sleep call is awaited once");
        self.awaited();
    }

    fn heard_slept(&mut self, putting: PuttingToSleep, slept: Slept) {
        assert!(self.calls.room(), "an answer frees the room its sleep took");
        match slept {
            Slept::Stopped => self.slept_terminal(putting, Ok(())),
            Slept::Refused(why) => self.slept_terminal(putting, Err(why)),
            Slept::InDoubt(why) => match putting.asks_left.checked_sub(1) {
                Some(asks_left) => self.ask_to_sleep(PuttingToSleep {
                    asks_left,
                    ..putting
                }),
                None => self.slept_terminal(putting, Err(why)),
            },
        }
    }

    fn slept_terminal(&mut self, putting: PuttingToSleep, slept: Result<(), String>) {
        let PuttingToSleep {
            terminal,
            key,
            asleep,
            then,
            asks_left: _,
        } = putting;
        if slept.is_ok() {
            self.slept.insert(key);
        }
        let still_active =
            matches!(self.holding(terminal), Holding::Held) && !self.awaiting.closes(terminal);
        if !still_active {
            if let Err(why) = slept {
                self.troubles.say(format!(
                    "terminal {terminal} did not stop when put to sleep: {why}"
                ));
            }
            return;
        }
        if self.awaiting.makes(terminal) {
            return;
        }
        match (slept, then) {
            (Ok(()), AfterSleep::StayAsleep) => {
                assert!(
                    !self.known.contains_key(&terminal),
                    "sleeping terminal {terminal} must not be known"
                );
                if let Err(why) = self.sleep_store.insert(terminal.view(), asleep) {
                    self.troubles.say(format!(
                        "terminal {terminal}'s sleep record was not kept: {why}; restoring"
                    ));
                    if let Err(wake_why) = self.wake_now(terminal) {
                        self.troubles.say(format!(
                            "terminal {terminal} did not restore after sleep failed: {wake_why}"
                        ));
                    }
                }
            }
            (Ok(()), AfterSleep::WakeNow) => {
                if let Err(why) = self.wake_now(terminal) {
                    self.troubles
                        .say(format!("terminal {terminal} did not wake: {why}"));
                }
            }
            (Err(why), then) => {
                self.troubles.say(format!(
                    "terminal {terminal} did not stop when put to sleep: {why}"
                ));
                if !self.known.contains_key(&terminal)
                    && !self.sleep_store.contains(terminal.view())
                {
                    if let Some(size) = self.listed.get(&key).map(|listed| listed.size) {
                        self.made(terminal, key, Instant::now(), size, None);
                        self.mark_seen_if_listed(terminal, key);
                    } else if then == AfterSleep::WakeNow
                        && let Err(wake_why) = self.wake_now(terminal)
                    {
                        self.troubles
                            .say(format!("terminal {terminal} did not wake: {wake_why}"));
                    }
                }
            }
        }
    }

    fn sleep_view(&mut self, view: ViewId) -> Result<Changing, Failed> {
        let projects = self.kept().map_err(Failed::NotKept)?;
        let Some((_, held)) = projects.holding_terminal(view) else {
            return Err(Failed::Refused(format!("no layout holds terminal {view}")));
        };
        let terminal = held.id();
        if self.sleep_store.contains(view) {
            assert!(!self.known.contains_key(&terminal));
            return Ok(Changing::Done(Outcome::Done));
        }
        if let Some(putting) = self.awaiting.sleeping_mut(terminal) {
            putting.then = AfterSleep::StayAsleep;
            return Ok(Changing::Done(Outcome::Done));
        }
        let Some(facts) = core::ask(&self.core, Core::SleepFacts) else {
            return Err(Failed::Refused("daemon state is unavailable".to_owned()));
        };
        assert!(facts.agents.len() <= crate::statuses::AGENTS_MAX);
        let now = Instant::now();
        let mut index = self.build_sweep_index(&facts.agents);
        self.read_runs_with_index(&mut index, now);
        let projects_dir = claude::folder().map(|folder| folder.as_path().join("projects"));
        let mut sessions = ClaudeSessions::new(
            projects_dir.as_deref(),
            Rescans::Always,
            transcripts::claude_project_dirs,
        );
        let observations = self.sleep_observations(&facts, &mut index, &mut sessions, now);
        let Some(observation) = observations
            .into_iter()
            .find(|observation| observation.terminal == terminal)
        else {
            return Err(Failed::Refused(
                "no resumable agent runs in this terminal".to_owned(),
            ));
        };
        let saw_working =
            self.idle_tracker
                .saw_working(terminal, observation.key, observation.agent_pid);
        sleep::can_sleep_manually(&observation, saw_working).map_err(Failed::Refused)?;
        let topic = facts.topics.get(&observation.agent_pid).cloned();
        self.put_to_sleep(terminal, observation.harness, topic)
            .map_err(Failed::Refused)?;
        Ok(Changing::Done(Outcome::Done))
    }

    fn wake_view(&mut self, view: ViewId) -> Result<Changing, Failed> {
        let projects = self.kept().map_err(Failed::NotKept)?;
        let Some((_, held)) = projects.holding_terminal(view) else {
            return Err(Failed::Refused(format!("no layout holds terminal {view}")));
        };
        let terminal = held.id();
        if !self.sleep_store.contains(view) && !self.awaiting.sleeps(terminal) {
            return Ok(Changing::Done(Outcome::Done));
        }
        self.wake_terminal(terminal).map_err(Failed::Refused)?;
        Ok(Changing::Done(Outcome::Done))
    }

    fn wake_sleeping(&mut self, view: ViewId) {
        let terminal = self
            .store
            .projects()
            .and_then(|projects| projects.holding_terminal(view))
            .map(|(_, held)| held.id());
        let Some(terminal) = terminal else {
            return;
        };
        if (self.sleep_store.contains(view) || self.awaiting.sleeps(terminal))
            && let Err(why) = self.wake_terminal(terminal)
        {
            self.troubles
                .say(format!("terminal {terminal} did not wake: {why}"));
        }
    }

    fn wake_shown_in(&mut self, worktree: WorktreeId) {
        let focuses: Vec<Option<ViewId>> = self
            .clients
            .values()
            .filter_map(Client::showing)
            .filter(|(shown, _)| *shown == worktree)
            .map(|(_, focus)| focus)
            .collect();
        assert!(focuses.len() <= CLIENTS_MAX);
        for focus in focuses {
            self.wake_visible_in(worktree, focus);
        }
    }

    fn wake_visible_in(&mut self, worktree: WorktreeId, focus: Option<ViewId>) {
        let sleeping: Vec<TerminalViewId> = {
            let Some(projects) = self.store.projects() else {
                return;
            };
            let Some((_, found)) = projects.find(worktree) else {
                return;
            };
            visible_views(found.layout(), focus)
                .into_iter()
                .filter_map(|view| {
                    let (_, terminal) = projects.holding_terminal(view)?;
                    let id = terminal.id();
                    (self.sleep_store.contains(view) || self.awaiting.sleeps(id)).then_some(id)
                })
                .collect()
        };
        assert!(sleeping.len() <= LAYOUT_VIEWS_MAX);
        for terminal in sleeping {
            if let Err(why) = self.wake_terminal(terminal) {
                self.troubles
                    .say(format!("terminal {terminal} did not wake: {why}"));
            }
        }
    }

    fn wake_terminal(&mut self, terminal: TerminalViewId) -> Result<(), String> {
        if let Some(putting) = self.awaiting.sleeping_mut(terminal) {
            putting.then = AfterSleep::WakeNow;
            return Ok(());
        }
        if !self.sleep_store.contains(terminal.view()) {
            return Ok(());
        }
        assert!(
            !self.known.contains_key(&terminal),
            "sleeping terminal {terminal} must not also be in known"
        );
        if self.awaiting.makes(terminal) || self.awaiting.closes(terminal) {
            return Ok(());
        }
        match self.sleep_store.remove(terminal.view())? {
            sleep::store::Removed::Persisted => {}
            sleep::store::Removed::InMemoryOnly(why) => {
                self.troubles.say(format!(
                    "terminal {terminal} woke, but sleep store is read-only: {why}"
                ));
            }
        }
        assert!(!self.sleep_store.contains(terminal.view()));
        self.wake_now(terminal)
    }

    fn wake_now(&mut self, terminal: TerminalViewId) -> Result<(), String> {
        self.restore_attempts.settled(terminal.view());
        if !self.calls.room() {
            self.restore_round.insert(terminal);
            return Ok(());
        }
        match self.remade(terminal) {
            Ok(restoring) => {
                log::say(&format!("terminal {terminal}: waking sleeping agent"));
                let then = OnMade::Restore(restoring.then, Remaker::Round);
                self.awaits_made(restoring.call, then);
                Ok(())
            }
            Err(why) => {
                let said = self.restore_attempts.failed(terminal.view(), &why);
                self.troubles.say(said);
                Err(why)
            }
        }
    }

    fn list_resume(&self, terminal_id: Option<NonZeroU32>) -> api::ListResumeResponse {
        let (config_path, config_warnings, config) = resume::config_to_api(&self.resume_config);
        let as_root = resume::running_as_root();
        let mut terminals = Vec::new();
        let mut seen_keys = BTreeSet::new();

        if let Some(projects) = self.store.projects() {
            for (_, terminal) in projects.terminals() {
                let known = self.known.get(&terminal.id());
                let mux_key = known.map(|it| it.key);
                if let Some(key) = mux_key {
                    seen_keys.insert(key);
                }
                if let Some(want) = terminal_id
                    && mux_key.is_none_or(|key| key.id != want)
                {
                    continue;
                }
                let listed = mux_key.and_then(|key| self.listed.get(&key));
                let folder = listed
                    .and_then(|l| l.cwd.as_ref().and_then(Cwd::folder))
                    .cloned()
                    .unwrap_or_else(|| terminal.folder().clone());
                let stored = self.resume_store.get(terminal.id().view());
                let osc_resumes = listed.and_then(|listed| match &listed.is {
                    Is::Running { resumes, .. } => resumes.as_deref(),
                    Is::Ended { .. } => None,
                });
                let mut records = Vec::new();
                if let Some(resumes) = osc_resumes {
                    records.push(evaluate_resume_record(
                        RecordSource::Osc7577,
                        resumes.chosen(),
                        true,
                        stored,
                        &self.resume_config,
                        as_root,
                        Some(folder.as_str()),
                    ));
                    for record in resumes.others() {
                        records.push(evaluate_resume_record(
                            RecordSource::Osc7577,
                            record,
                            false,
                            stored,
                            &self.resume_config,
                            as_root,
                            Some(folder.as_str()),
                        ));
                    }
                } else if let Some(synth) = self.resume_synth.get(terminal.id()) {
                    records.push(evaluate_resume_record(
                        RecordSource::Synthesized,
                        synth.as_record(),
                        true,
                        stored,
                        &self.resume_config,
                        as_root,
                        Some(folder.as_str()),
                    ));
                } else if let Some(stored) = stored {
                    records.push(evaluate_resume_record(
                        stored.source,
                        stored.record.as_record(),
                        true,
                        Some(stored),
                        &self.resume_config,
                        as_root,
                        Some(folder.as_str()),
                    ));
                }
                if records.is_empty() && terminal_id.is_none() {
                    continue;
                }
                terminals.push(api::TerminalResumeRecords {
                    owner: Some(api::terminal_resume_records::Owner::Layout(
                        api::terminal_resume_records::LayoutTerminal {
                            view_id: terminal.id().view().get(),
                            terminal: mux_key.map(Into::into),
                        },
                    )),
                    folder: folder.as_str().to_owned(),
                    records,
                });
            }
        }

        for (key, listed) in &self.listed {
            if seen_keys.contains(key) {
                continue;
            }
            if let Some(want) = terminal_id
                && key.id != want
            {
                continue;
            }
            let osc_resumes = match &listed.is {
                Is::Running { resumes, .. } => resumes.as_deref(),
                Is::Ended { .. } => None,
            };
            if osc_resumes.is_none() && terminal_id.is_none() {
                continue;
            }
            let fallback_cwd = listed.cwd.as_ref().map(Cwd::as_str);
            let mut records = Vec::new();
            if let Some(resumes) = osc_resumes {
                records.push(evaluate_resume_record(
                    RecordSource::Osc7577,
                    resumes.chosen(),
                    true,
                    None,
                    &self.resume_config,
                    as_root,
                    fallback_cwd,
                ));
                for record in resumes.others() {
                    records.push(evaluate_resume_record(
                        RecordSource::Osc7577,
                        record,
                        false,
                        None,
                        &self.resume_config,
                        as_root,
                        fallback_cwd,
                    ));
                }
            }
            terminals.push(api::TerminalResumeRecords {
                owner: Some(api::terminal_resume_records::Owner::Untracked(
                    (*key).into(),
                )),
                folder: fallback_cwd.unwrap_or_default().to_owned(),
                records,
            });
        }

        terminals.sort_by_key(|entry| match &entry.owner {
            Some(api::terminal_resume_records::Owner::Layout(layout)) => (
                layout.terminal.as_ref().map_or(u32::MAX, |k| k.id),
                layout.view_id,
            ),
            Some(api::terminal_resume_records::Owner::Untracked(key)) => (key.id, 0),
            None => (u32::MAX, u64::MAX),
        });
        bound_fair(
            &mut terminals,
            |entry| Some(&mut entry.records),
            |record| record.encoded_len().saturating_add(16),
            LIST_RESUME_RECORDS_BYTES_MAX,
        );
        if terminal_id.is_none() {
            terminals.retain(|entry| !entry.records.is_empty());
        }
        api::ListResumeResponse {
            config_path,
            config_warnings,
            config: Some(config),
            terminals,
        }
    }

    fn rehome_due(&mut self) {
        let Some(projects) = self.store.projects() else {
            self.homes.clear();
            return;
        };
        self.homes.dispatch(projects);
    }

    fn rehome_spotted(&mut self) {
        for _ in 0..homes::LOOKS_MAX {
            let Some(spotted) = self.homes.spotted() else {
                return;
            };
            let (terminal, folder, spot) = spotted.into_parts();
            self.rehome(terminal, &folder, spot);
        }
        assert!(
            self.homes.is_idle(),
            "draining every slot empties the homes"
        );
    }

    fn rehome(&mut self, terminal: TerminalViewId, folder: &Dir, spot: Result<Spot, String>) {
        let Some(projects) = self.store.projects() else {
            return;
        };
        let Some((from, held)) = projects.holding_terminal(terminal.view()) else {
            return;
        };
        if held.folder() != folder {
            return;
        }
        let stays = format!("terminal {terminal}, gone to {}, stays", folder.as_str());
        let spot = match spot {
            Ok(spot) => spot,
            Err(why) => {
                return self
                    .troubles
                    .say(format!("{stays}: its worktree is unknown: {why}"));
            }
        };
        let Some(to) = projects.home(terminal, &spot) else {
            return;
        };
        if let MoveTo::Worktree(to) = to {
            assert_ne!(
                to,
                from.id(),
                "terminal {terminal} moves only to another worktree"
            );
        }
        if let Err(why) = self.moved(terminal.view(), to, MovePlacement::FitOrTab) {
            self.troubles.say(format!("{stays}: {}", why.said()));
        }
    }

    fn move_view(&mut self, view: ViewId, worktree: WorktreeId) -> Result<Changing, Failed> {
        self.moved(view, MoveTo::Worktree(worktree), MovePlacement::TabOnly)?;
        Ok(Changing::Done(Outcome::Done))
    }

    fn moved(&mut self, view: ViewId, to: MoveTo, placement: MovePlacement) -> Result<(), Failed> {
        let projects = self.kept().map_err(Failed::NotKept)?;
        let (held_in, held) = projects
            .holding_view(view)
            .ok_or_else(|| Failed::Refused("no layout holds it".to_owned()))?;
        let from = held_in.id();
        let terminal = held.terminal().map(Terminal::id);
        let follows = |client: &Client| {
            matches!(
                client.place,
                ClientPlace::Showing { worktree, focus, .. }
                    if worktree == from && focus == Some(view)
            )
        };
        let (target, bound) = match &to {
            MoveTo::Worktree(to) => {
                let (_, target) = projects
                    .find(*to)
                    .ok_or_else(|| Failed::Refused(format!("no worktree {to}")))?;
                (target.layout(), Some(*to))
            }
            MoveTo::Made { .. } | MoveTo::MadeGit { .. } => (LayoutRef::EMPTY, None),
        };
        if terminal.is_some_and(|t| self.awaiting.closes(t)) {
            return Err(Failed::Refused(format!("view {view} is closing")));
        }
        if self.awaiting.shuts_worktree(from) {
            return Err(Failed::Refused(format!("worktree {from} is closing")));
        }
        if let Some(bound) = bound
            && self.awaiting.shuts_worktree(bound)
        {
            return Err(Failed::Refused(format!("worktree {bound} is closing")));
        }
        let from_owner = self
            .worktree_sizing
            .get(&from)
            .and_then(|sizing| sizing.owner);
        let moved_key = terminal.and_then(|t| self.known.get(&t).map(|known| known.key));
        let mut followers: Vec<ClientId> = self
            .clients
            .iter()
            .filter(|(_, client)| follows(client))
            .map(|(id, _)| *id)
            .collect();
        if let Some(owner) = from_owner
            && let Some(pos) = followers.iter().position(|&id| id == owner)
        {
            followers.swap(0, pos);
        }
        let size = bound
            .and_then(|bound| self.worktree_sizing.get(&bound).map(|sizing| sizing.size))
            .or_else(|| {
                followers
                    .iter()
                    .filter_map(|id| self.clients.get(id))
                    .find(|client| {
                        moved_key.is_none_or(|key| client.runs_in != Some(key))
                            && !inside(client, target, &self.known)
                    })
                    .map(|client| client.size)
            })
            .unwrap_or(UNSHOWN_SIZE);
        let followed = !followers.is_empty();
        let before = self.worktree_folders();
        let before_clones = self.clone_roots();
        let to = self.store.moved(view, to, size, followed, placement)?;
        self.untrust_dropped(&before, &before_clones);
        if let Some(terminal) = terminal {
            self.homes.forget(terminal);
        }
        for &follower in &followers {
            if let Some(client) = self.clients.get_mut(&follower)
                && let ClientPlace::Showing { worktree, .. } = &mut client.place
            {
                *worktree = to;
            }
            self.client_left_worktree(follower, from);
            self.client_entered_worktree(follower, to);
        }
        if followed {
            self.went(to);
        }
        self.wake_shown_in(to);
        let projects = self
            .store
            .projects()
            .expect("projects just changed are kept");
        let (held_in, _) = projects.holding_view(view).expect("a view moved is held");
        assert_eq!(held_in.id(), to, "view {view} moved to worktree {to}");
        if followed {
            let last_focus = held_in.layout().last_focus();
            assert_eq!(last_focus, view, "view {view} is focused where it went");
        }
        assert!(
            !self.clients.values().any(follows),
            "no client of {from} focuses {view}"
        );
        Ok(())
    }

    fn tell_core(&mut self) {
        let Some(projects) = self.store.projects() else {
            return;
        };
        tell_core_terminals(
            &self.core,
            &mut self.told,
            &mut self.troubles,
            projects,
            &self.known,
            &self.listed,
            &self.sleep_store,
            &self.awaiting,
            &self.restore_round,
            &self.restore_attempts,
            self.looked,
        );
    }

    fn settle(&mut self) {
        let Layouts {
            store,
            clients,
            worktree_sizing,
            known,
            looked,
            errands,
            troubles,
            awaiting,
            sleep_store,
            ..
        } = self;
        let making =
            |terminal: TerminalViewId| awaiting.makes(terminal) || awaiting.sleeps(terminal);
        let Some((projects, terminal_worktrees)) = store.kept_terminals() else {
            let why = store.unkept().unwrap_or("no projects are kept").to_owned();
            for client in std::mem::take(clients).into_values() {
                let _ = client.out.try_send(Err(ShowEnded::Unkept(why.clone())));
            }
            worktree_sizing.clear();
            for known in known.values_mut() {
                let sizing = std::mem::replace(&mut known.sizing, TerminalSizing::Desktop);
                if let TerminalSizing::Phone(hold) = sizing {
                    hold.failed(HoldEnded::Unkept(why.clone()));
                }
            }
            return;
        };
        let host_keys: BTreeSet<TerminalKey> = clients
            .values()
            .filter_map(|client| client.runs_in)
            .collect();
        for (&terminal, known) in known.iter_mut() {
            if !terminal_worktrees.contains_key(&terminal) {
                let sizing = std::mem::replace(&mut known.sizing, TerminalSizing::Desktop);
                if let TerminalSizing::Phone(hold) = sizing {
                    hold.closed();
                }
                continue;
            }
            if host_keys.contains(&known.key) && matches!(known.sizing, TerminalSizing::Phone(_)) {
                let TerminalSizing::Phone(hold) =
                    std::mem::replace(&mut known.sizing, TerminalSizing::Desktop)
                else {
                    unreachable!("matched known terminal holds a phone size");
                };
                let _ = hold.taken_back();
                continue;
            }
            if known.phone_hold().is_some_and(|hold| hold.out.is_closed()) {
                let TerminalSizing::Phone(hold) =
                    std::mem::replace(&mut known.sizing, TerminalSizing::Desktop)
                else {
                    unreachable!("matched known terminal holds a phone size");
                };
                if let Some(previous) = hold.previous {
                    known.sizing = TerminalSizing::Restoring(previous);
                }
            }
        }
        let version = store.revision().to_api();
        let mut gone = Vec::new();
        for (id, client) in clients.iter_mut() {
            let ClientPlace::Showing {
                worktree, focus, ..
            } = &mut client.place
            else {
                continue;
            };
            let Some((_, shown)) = projects.find(*worktree) else {
                gone.push((*id, *worktree));
                continue;
            };
            let layout = shown.layout();
            *focus = match focus.filter(|focus| layout.holds(*focus)) {
                Some(held) => Some(layout.full_in_tab_of(held).unwrap_or(held)),
                None => arrival(shown),
            };
        }
        for (id, left) in gone {
            let client = clients
                .get_mut(&id)
                .expect("a client whose worktree went is held");
            let heard = client.heard.last();
            let word = api::ShowResponse {
                event: Some(show_response::Event::Left(left.get())),
                heard: AskNumber::wire(heard),
            };
            if told(&client.out, word) {
                client.echoed = heard;
                client.place = ClientPlace::Stranded { left };
            } else {
                clients.remove(&id);
            }
        }
        worktree_sizing.retain(|&worktree, sizing| {
            let Some((_, found)) = projects.find(worktree) else {
                return false;
            };
            let Some(owner) = sizing.owner else {
                return true;
            };
            match clients.get(&owner) {
                Some(client) if client.showing_worktree(worktree) => {
                    if inside(client, found.layout(), known) {
                        return false;
                    }
                    sizing.size = client.size;
                    true
                }
                _ => {
                    sizing.owner = None;
                    true
                }
            }
        });
        let worktrees: BTreeSet<WorktreeId> = clients
            .values()
            .filter_map(Client::showing)
            .map(|(worktree, _)| worktree)
            .collect();
        let mut sizes_asked: usize = 0;
        let mut sized_terminals: BTreeSet<TerminalViewId> = BTreeSet::new();
        for (&terminal, known) in known.iter_mut() {
            let TerminalSizing::Phone(hold) = &known.sizing else {
                continue;
            };
            let wanted = hold.size;
            sized_terminals.insert(terminal);
            if known.settled == Some(wanted) {
                continue;
            }
            sizes_asked += 1;
            if errands.size(known.key, wanted) {
                known.settled = Some(wanted);
            } else {
                let id = known.key.id;
                troubles.say(format!("terminal {id} is not sized: {}", errands::UNTAKEN));
            }
        }
        for &worktree in &worktrees {
            let (_, found) = projects
                .find(worktree)
                .expect("a client's worktree is held");
            let sized_by_outside = worktree_sizing.get(&worktree);
            let size = sized_by_outside.map_or(UNSHOWN_SIZE, |sizing| sizing.size);
            let (_, sized) = found.layout().sized(size);
            for (view, wanted) in sized {
                let View::Terminal(terminal) = view else {
                    continue;
                };
                let terminal = terminal.id();
                if sized_terminals.contains(&terminal) {
                    continue;
                }
                let Some(known) = known.get_mut(&terminal) else {
                    continue;
                };
                if matches!(known.sizing, TerminalSizing::Restoring(_)) {
                    known.sizing = TerminalSizing::Desktop;
                }
                sized_terminals.insert(terminal);
                let runs_in =
                    |it: &Client| it.showing_worktree(worktree) && it.runs_in == Some(known.key);
                let pinned = sized_by_outside.is_none() && clients.values().any(runs_in);
                if known.settled == Some(wanted) || pinned {
                    continue;
                }
                sizes_asked += 1;
                if errands.size(known.key, wanted) {
                    known.settled = Some(wanted);
                } else {
                    let id = known.key.id;
                    troubles.say(format!("terminal {id} is not sized: {}", errands::UNTAKEN));
                }
            }
        }
        for (&terminal, known) in known.iter_mut() {
            let TerminalSizing::Restoring(previous) = known.sizing else {
                continue;
            };
            if sized_terminals.contains(&terminal) {
                known.sizing = TerminalSizing::Desktop;
                continue;
            }
            sized_terminals.insert(terminal);
            let wanted = projects
                .holding_terminal(terminal.view())
                .and_then(|(held_in, _)| {
                    let sizing = worktree_sizing.get(&held_in.id())?;
                    placed(held_in.layout().as_layout(), terminal.view(), sizing.size)
                })
                .unwrap_or(previous);
            known.sizing = TerminalSizing::Restoring(wanted);
            if known.settled == Some(wanted) {
                continue;
            }
            sizes_asked += 1;
            if errands.size(known.key, wanted) {
                known.settled = Some(wanted);
            } else {
                let id = known.key.id;
                troubles.say(format!("terminal {id} is not sized: {}", errands::UNTAKEN));
            }
        }
        assert!(
            sizes_asked <= VIEWS_MAX,
            "a settle asks at most one size of each view"
        );
        let unshown: BTreeSet<WorktreeId> = awaiting
            .unshown()
            .filter_map(|terminal| terminal_worktrees.get(&terminal).copied())
            .collect();
        let mut slow = Vec::new();
        for (id, client) in clients.iter_mut() {
            let ClientPlace::Showing {
                worktree,
                focus,
                laid_said,
                ..
            } = &mut client.place
            else {
                continue;
            };
            if unshown.contains(worktree) {
                continue;
            }
            let found = projects.find(*worktree);
            let (_, found) = found.expect("a client's worktree is held");
            let sizing = worktree_sizing.get(worktree);
            let size = sizing.map_or(UNSHOWN_SIZE, |sizing| sizing.size);
            let owns_size = sizing.is_some_and(|sizing| sizing.owner == Some(*id));
            let laid_body = laid(
                found,
                LaidFor {
                    size,
                    focus: *focus,
                    owns_size,
                },
                known,
                sleep_store,
                *looked,
                making,
            );
            let heard = client.heard.last();
            if laid_said.as_ref() == Some(&laid_body) && client.echoed >= heard {
                continue;
            }
            let mut wire_laid = laid_body.clone();
            wire_laid.version = Some(version);
            let word = api::ShowResponse {
                event: Some(show_response::Event::Laid(wire_laid)),
                heard: AskNumber::wire(heard),
            };
            if !told(&client.out, word) {
                slow.push((*id, *worktree));
                continue;
            }
            *laid_said = Some(laid_body);
            client.echoed = heard;
        }
        for (id, worktree) in slow {
            clients.remove(&id);
            if let Some(sizing) = worktree_sizing.get_mut(&worktree)
                && sizing.owner == Some(id)
            {
                sizing.owner = None;
            }
        }
        for (&worktree, sizing) in worktree_sizing.iter() {
            let (_, found) = projects
                .find(worktree)
                .expect("every tracked worktree sizing entry refers to a held worktree");
            if let Some(owner) = sizing.owner {
                let client = clients
                    .get(&owner)
                    .expect("an active worktree size owner is a connected client");
                assert!(
                    client.showing_worktree(worktree),
                    "an active worktree size owner shows that worktree"
                );
                assert!(
                    !inside(client, found.layout(), known),
                    "an inner client never owns its worktree's size"
                );
                assert_eq!(
                    sizing.size, client.size,
                    "a worktree's size matches its active owner's size"
                );
                assert_eq!(
                    sizing.last_machine, client.machine,
                    "a worktree's last machine matches its active owner's machine"
                );
            }
        }
        assert!(
            worktree_sizing.len() <= WORKTREES_MAX,
            "no more than {WORKTREES_MAX} worktrees track sizing"
        );
        assert!(
            clients.len() <= CLIENTS_MAX,
            "no more than {CLIENTS_MAX} clients show layouts"
        );
        let active_holds = known
            .values()
            .filter(|known| known.phone_hold().is_some())
            .count();
        assert!(
            active_holds <= SIZE_HOLDS_MAX,
            "no more than {SIZE_HOLDS_MAX} terminals are held at once"
        );
    }
}

fn shows_anew(layout: LayoutRef<'_>, from: Option<ViewId>, to: ViewId) -> bool {
    assert!(layout.holds(to), "view {to} is focused in its own layout");
    let exited_full = layout.full_in_tab_of(to).is_some_and(|full| full != to);
    let switched = from.and_then(|from| layout.tab_at(from)) != layout.tab_at(to);
    exited_full || switched
}

fn shows_anew_closing(laid: &Laid, view: ViewId) -> bool {
    let tab = laid.tab_of(view).expect("a view closed is in a tab");
    let filled = tab.full() == Some(view);
    let tab_goes = tab.len() == 1;
    filled || tab_goes
}

fn visible_views(layout: LayoutRef<'_>, focus: Option<ViewId>) -> Vec<ViewId> {
    let Some(laid) = layout.laid() else {
        return Vec::new();
    };
    let tab = focus
        .and_then(|view| laid.tab_of(view))
        .unwrap_or_else(|| laid.active_tab());
    let views: Vec<ViewId> = match tab.full() {
        Some(full) => vec![full],
        None => tab.tree().views(),
    };
    assert!(views.len() <= LAYOUT_VIEWS_MAX);
    views
}

fn held_terminals(projects: &Projects) -> HashMap<ViewId, &Terminal> {
    let held: HashMap<ViewId, &Terminal> = projects
        .terminals()
        .map(|(_, terminal)| (terminal.id().view(), terminal))
        .collect();
    assert!(held.len() <= VIEWS_MAX);
    held
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Rescans {
    Always,
    AfterCooldown,
}

struct ClaudeProjects {
    modified_at: Option<SystemTime>,
    dirs: Option<Vec<std::path::PathBuf>>,
}

struct ClaudeSessions<'a, Scan> {
    folder: Option<&'a Path>,
    rescans: Rescans,
    scan: Scan,
    read: Option<ClaudeProjects>,
}

impl<'a, Scan: FnMut(&Path) -> Vec<std::path::PathBuf>> ClaudeSessions<'a, Scan> {
    fn new(folder: Option<&'a Path>, rescans: Rescans, scan: Scan) -> Self {
        Self {
            folder,
            rescans,
            scan,
            read: None,
        }
    }

    fn saved(
        &mut self,
        terminal: TerminalViewId,
        key: TerminalKey,
        agent: &crate::agent::Agent,
        idle_tracker: &mut IdleTracker,
        now: Instant,
    ) -> bool {
        let (found, missed) = self.probe_saved_with(key, agent, |lookup| {
            idle_tracker.missed_lately(terminal, lookup, now)
        });
        if let Some(lookup) = missed {
            idle_tracker.missed(terminal, lookup, now);
        }
        found
    }

    fn probe_saved(
        &mut self,
        terminal: TerminalViewId,
        key: TerminalKey,
        agent: &crate::agent::Agent,
        idle_snapshot: &IdleProbeSnapshot,
        now: Instant,
    ) -> (bool, Option<sleep::SessionLookup>) {
        self.probe_saved_with(key, agent, |lookup| {
            idle_snapshot.missed_lately(terminal, lookup, now)
        })
    }

    fn probe_saved_with(
        &mut self,
        key: TerminalKey,
        agent: &crate::agent::Agent,
        missed_lately: impl FnOnce(&sleep::SessionLookup) -> bool,
    ) -> (bool, Option<sleep::SessionLookup>) {
        match agent.harness {
            Harness::ClaudeCode => {
                let Some(folder) = self.folder else {
                    return (false, None);
                };
                let Some(session_id) = agent
                    .session_id
                    .as_ref()
                    .and_then(|session| SessionId::parse(session.as_str()))
                else {
                    return (false, None);
                };
                if transcripts::find_in_expected_dir(folder, &agent.cwd, &session_id).is_some() {
                    return (true, None);
                }
                let read = self.read.get_or_insert_with(|| ClaudeProjects {
                    modified_at: std::fs::metadata(folder)
                        .and_then(|meta| meta.modified())
                        .ok(),
                    dirs: None,
                });
                let lookup = sleep::SessionLookup {
                    key,
                    agent_pid: agent.pid,
                    session_id,
                    projects_modified_at: read.modified_at,
                };
                if self.rescans == Rescans::AfterCooldown && missed_lately(&lookup) {
                    return (false, None);
                }
                let dirs = read.dirs.get_or_insert_with(|| (self.scan)(folder));
                let found = transcripts::find_in(dirs, &lookup.session_id).is_some();
                if found {
                    (true, None)
                } else {
                    (false, Some(lookup))
                }
            }
            Harness::Pi => (
                agent
                    .transcript
                    .as_ref()
                    .is_some_and(|transcript| transcript.path().is_file()),
                None,
            ),
            Harness::Antigravity | Harness::Codex => (agent.session_id.is_some(), None),
        }
    }
}

fn terminal_probe_fingerprint(
    key: TerminalKey,
    listed: &server::Terminal,
) -> Option<TerminalProbeFingerprint> {
    let Is::Running {
        root,
        front,
        doing,
        statuses,
        resumes,
        ..
    } = &listed.is
    else {
        return None;
    };
    let shell_doing = crate::answers::is_shell_doing(doing.as_ref());
    let blocked_in_osc = statuses.children().iter().any(|child| {
        matches!(
            child.status.phase,
            lune_protocol::program_status::ProgramPhase::Blocked { .. }
        )
    }) || matches!(
        statuses.root.as_ref().map(|root| &root.phase),
        Some(lune_protocol::program_status::ProgramPhase::Blocked { .. })
    );
    Some(TerminalProbeFingerprint {
        key,
        root_pid: root.get(),
        front_pid: front.as_ref().map(|f| f.pid.get()),
        has_osc_7577: resumes.is_some(),
        shell_doing,
        blocked_in_osc,
    })
}

fn collect_terminal_run_update(
    terminal: TerminalViewId,
    known: &mut Known,
    listed: &server::Terminal,
    held: &Terminal,
    shell: &Shell,
    was_working: bool,
    now: Instant,
    resume_store: &ResumeStore,
    resume_synth: &Synthesizer,
    troubles: &mut Troubles,
    batch: &mut BTreeMap<ViewId, BatchChange>,
    ran: &mut Vec<Ran>,
    elsewhere: &mut Vec<TerminalViewId>,
) {
    let chosen = match &listed.is {
        Is::Running {
            resumes: Some(resumes),
            ..
        } => Some((RecordSource::Osc7577, resumes.chosen())),
        Is::Running { resumes: None, .. } | Is::Ended { .. } => resume_synth
            .get(terminal)
            .map(|owned| (RecordSource::Synthesized, owned.as_record())),
    };
    if let Some(remade) = &mut known.remade
        && let Some(Restored::Resuming { deadline }) = &remade.restored
        && (chosen.is_some() || now >= *deadline)
    {
        remade.restored = None;
    }
    let still_resuming = matches!(
        known
            .remade
            .as_ref()
            .and_then(|remade| remade.restored.as_ref()),
        Some(Restored::Resuming { .. })
    );
    let view = terminal.view();
    match chosen {
        Some((source, record)) if resume_store.matches_pending(view, source, record, was_working) => {}
        Some((source, record)) => match OwnedResumeRecord::try_for_current_user(record.clone()) {
            Some(owned) => {
                let replaced = batch.insert(
                    view,
                    BatchChange::Upsert {
                        source,
                        record: owned,
                        was_working,
                    },
                );
                assert!(replaced.is_none());
            }
            None => troubles.say(format!(
                "terminal {terminal}'s resume record is not kept: resume record uid does not match current user"
            )),
        },
        None if still_resuming => {}
        None => {
            if resume_store.get(view).is_some() || resume_store.unkept().is_some() {
                let replaced = batch.insert(view, BatchChange::Remove);
                assert!(replaced.is_none());
            }
        }
    }
    let restored = known
        .remade
        .as_ref()
        .and_then(|remade| remade.restored.as_ref());
    let TerminalSnapshot {
        folder,
        runs,
        keeps_restored,
    } = terminal_runs_snapshot(held, restored, Some(listed), shell);
    if !keeps_restored && let Some(remade) = &mut known.remade {
        remade.restored = None;
    }
    if folder != *held.folder() {
        elsewhere.push(terminal);
    }
    if folder != *held.folder() || runs != *held.runs() {
        ran.push(Ran {
            terminal,
            folder,
            runs,
        });
    }
}

fn agents_working_in_foreground(
    shell_doing: bool,
    blocked_in_osc: bool,
    root_pid: u32,
    front_pid: Option<u32>,
    found: &[&crate::agent::Agent],
    parent_cache: &mut HashMap<u32, Option<u32>>,
) -> bool {
    if shell_doing || blocked_in_osc || found.is_empty() {
        return false;
    }
    if found
        .iter()
        .any(|agent| matches!(agent.status.status(), Some(ActiveStatus::Blocked { .. })))
    {
        return false;
    }
    found.iter().any(|agent| {
        agent.is_working()
            && agent_owns_foreground(agent.pid.get(), root_pid, front_pid, parent_cache)
    })
}

fn sleep_probe_blocker(
    agent: &crate::agent::Agent,
    candidates: &[&crate::agent::Agent],
    root_pid: u32,
    front_pid: Option<u32>,
    parent_cache: &mut HashMap<u32, Option<u32>>,
) -> Option<sleep::SleepBlocker> {
    let in_foreground = is_agent_in_foreground(agent.pid.get(), root_pid, front_pid, parent_cache);
    if !in_foreground {
        return Some(sleep::SleepBlocker::NotForeground);
    }
    let sibling_active = candidates.iter().copied().any(|other| {
        other.pid != agent.pid
            && (!matches!(
                other.status.status(),
                Some(ActiveStatus::Done { .. } | ActiveStatus::Idle | ActiveStatus::Stopped)
            ) || other
                .status
                .subagents()
                .iter()
                .any(sleep::is_subagent_active))
    });
    if sibling_active {
        return Some(sleep::SleepBlocker::SiblingAgentActive);
    }
    let subagents_active = agent
        .status
        .subagents()
        .iter()
        .any(sleep::is_subagent_active);
    if subagents_active {
        return Some(sleep::SleepBlocker::SubagentsActive);
    }
    None
}

fn run_sweep_probes(
    input: SweepProbeInput,
    facts: SleepFacts,
    now: Instant,
    parent_lookup: impl FnMut(u32) -> Option<u32>,
    scan: impl FnMut(&Path) -> Vec<std::path::PathBuf>,
) -> SweepProbeSnapshot {
    assert!(input.terminals.len() <= VIEWS_MAX);
    assert!(facts.agents.len() <= crate::statuses::AGENTS_MAX);
    let live_terminals: Vec<LiveTerminal> = input.terminals.iter().map(|item| item.live).collect();
    let mut index = SweepIndex::build(live_terminals, &facts.agents, parent_lookup);
    let synthesized = probe_synthesized(&index, &input.resume_config, input.probe_cache);
    let mut sessions =
        ClaudeSessions::new(input.projects_dir.as_deref(), Rescans::AfterCooldown, scan);
    let mut missed_lookups = Vec::new();
    let mut terminals = BTreeMap::new();
    for item in &input.terminals {
        let (candidates, parent_cache) = index.agents_and_parent_cache(item.live.terminal);
        let was_working = agents_working_in_foreground(
            item.fingerprint.shell_doing,
            item.fingerprint.blocked_in_osc,
            item.live.root_pid,
            item.live.front_pid,
            candidates,
            parent_cache,
        );
        let sleep = if item.sleep_candidate {
            match primary_agent_among(
                item.live.root_pid,
                item.live.front_pid,
                candidates,
                parent_cache,
            ) {
                Some(agent) => {
                    let probe_blocker = sleep_probe_blocker(
                        agent,
                        candidates,
                        item.live.root_pid,
                        item.live.front_pid,
                        parent_cache,
                    );
                    let status = agent.status.status().cloned();
                    let cached_saved = input.idle_snapshot.has_saved_session(
                        item.live.terminal,
                        item.live.key,
                        agent.pid,
                    );
                    let saw_working = input.idle_snapshot.saw_working(
                        item.live.terminal,
                        item.live.key,
                        agent.pid,
                    );
                    let has_saved_session = if cached_saved {
                        true
                    } else if matches!(status, Some(ActiveStatus::Idle | ActiveStatus::Stopped))
                        && !saw_working
                    {
                        let (found, missed) = sessions.probe_saved(
                            item.live.terminal,
                            item.live.key,
                            agent,
                            &input.idle_snapshot,
                            now,
                        );
                        if let Some(lookup) = missed {
                            missed_lookups.push((item.live.terminal, item.live.key, lookup));
                        }
                        found
                    } else {
                        false
                    };
                    SleepProbeResult::Agent(ProbedSleep {
                        agent_pid: agent.pid,
                        harness: agent.harness,
                        status,
                        probe_blocker,
                        has_saved_session,
                    })
                }
                None => SleepProbeResult::NoAgent,
            }
        } else {
            SleepProbeResult::NotProbed
        };
        terminals.insert(
            item.live.terminal,
            ProbedTerminal {
                fingerprint: item.fingerprint,
                was_working,
                sleep,
            },
        );
    }
    assert!(terminals.len() <= VIEWS_MAX);
    assert!(missed_lookups.len() <= VIEWS_MAX);
    SweepProbeSnapshot {
        resume_config_gen: input.resume_config_gen,
        sync_runs_gen: input.sync_runs_gen,
        facts,
        synthesized,
        terminals,
        missed_lookups,
    }
}

fn same_run(before: Option<&server::Terminal>, after: Option<&server::Terminal>) -> bool {
    match (before, after) {
        (None, None) => true,
        (Some(was), Some(now)) => {
            was.cwd == now.cwd
                && match (&was.is, &now.is) {
                    (Is::Ended { exit: a, .. }, Is::Ended { exit: b, .. }) => a == b,
                    (
                        Is::Running {
                            root: a_root,
                            front: a_front,
                            doing: a_doing,
                            resumes: a_resumes,
                            ..
                        },
                        Is::Running {
                            root: b_root,
                            front: b_front,
                            doing: b_doing,
                            resumes: b_resumes,
                            ..
                        },
                    ) => {
                        a_root == b_root
                            && a_front == b_front
                            && a_doing == b_doing
                            && a_resumes == b_resumes
                    }
                    (Is::Ended { .. }, Is::Running { .. })
                    | (Is::Running { .. }, Is::Ended { .. }) => false,
                }
        }
        (Some(_), None) | (None, Some(_)) => false,
    }
}

fn runs_changed(
    known: &BTreeMap<TerminalViewId, Known>,
    before_keys: &BTreeMap<TerminalViewId, TerminalKey>,
    before: &BTreeMap<TerminalKey, server::Terminal>,
    after: &BTreeMap<TerminalKey, server::Terminal>,
) -> bool {
    known.iter().any(|(terminal, known)| {
        if before_keys.get(terminal) != Some(&known.key) {
            return true;
        }
        !same_run(before.get(&known.key), after.get(&known.key))
    })
}

enum TerminalState<'a> {
    Listed(TerminalKey, &'a server::Terminal),
    Unlisted(TerminalKey),
    Sleeping(&'a Asleep),
    Lost { restores: bool },
    Looking,
}

impl<'a> TerminalState<'a> {
    fn of(
        id: TerminalViewId,
        known: &BTreeMap<TerminalViewId, Known>,
        listed: &'a BTreeMap<TerminalKey, server::Terminal>,
        sleep_store: &'a SleepStore,
        awaiting: &'a Awaiting,
        restore_round: &BTreeSet<TerminalViewId>,
        restore_attempts: &Attempts,
        looked: bool,
    ) -> Self {
        let settling = awaiting.makes(id) || awaiting.sleeps(id) || restore_round.contains(&id);
        match known.get(&id) {
            Some(known) => {
                assert!(
                    !sleep_store.contains(id.view()),
                    "terminal {id} must not be both known and sleeping"
                );
                match listed.get_key_value(&known.key) {
                    Some((&key, listed)) => TerminalState::Listed(key, listed),
                    None => TerminalState::Unlisted(known.key),
                }
            }
            None => match sleep_store
                .get(id.view())
                .or_else(|| awaiting.going_to_sleep(id))
            {
                Some(asleep) => TerminalState::Sleeping(asleep),
                None if looked && !settling => TerminalState::Lost {
                    restores: restore_attempts.wanted(id.view()),
                },
                None => TerminalState::Looking,
            },
        }
    }

    fn matches(&self, previous: &Located) -> bool {
        match (self, previous) {
            (TerminalState::Listed(key, listed), Located::Shown(shown)) => {
                shown.matches_listed(*key, listed)
            }
            (TerminalState::Unlisted(key), Located::Shown(shown)) => match shown {
                Shown::Unlisted(prev_key) => prev_key == key,
                Shown::Listed { .. } => false,
            },
            (TerminalState::Sleeping(asleep), Located::Sleeping(was)) => was == *asleep,
            (
                TerminalState::Lost { restores },
                Located::Lost {
                    restores: prev_restores,
                },
            ) => prev_restores == restores,
            (TerminalState::Looking, Located::Looking) => true,
            (
                TerminalState::Listed(_, _) | TerminalState::Unlisted(_),
                Located::Sleeping(_) | Located::Lost { .. } | Located::Looking,
            )
            | (
                TerminalState::Sleeping(_),
                Located::Shown(_) | Located::Lost { .. } | Located::Looking,
            )
            | (
                TerminalState::Lost { .. },
                Located::Shown(_) | Located::Sleeping(_) | Located::Looking,
            )
            | (
                TerminalState::Looking,
                Located::Shown(_) | Located::Sleeping(_) | Located::Lost { .. },
            ) => false,
        }
    }

    fn into_located(self) -> Located {
        match self {
            TerminalState::Listed(key, listed) => Located::Shown(Shown::listed(key, listed)),
            TerminalState::Unlisted(key) => Located::Shown(Shown::unlisted(key)),
            TerminalState::Sleeping(asleep) => Located::Sleeping(asleep.clone()),
            TerminalState::Lost { restores } => Located::Lost { restores },
            TerminalState::Looking => Located::Looking,
        }
    }
}

fn tell_core_terminals(
    core: &SyncSender<Core>,
    told: &mut Option<BTreeMap<ViewId, Located>>,
    troubles: &mut Troubles,
    projects: &Projects,
    known: &BTreeMap<TerminalViewId, Known>,
    listed: &BTreeMap<TerminalKey, server::Terminal>,
    sleep_store: &SleepStore,
    awaiting: &Awaiting,
    restore_round: &BTreeSet<TerminalViewId>,
    restore_attempts: &Attempts,
    looked: bool,
) {
    let state_of = |id: TerminalViewId| {
        TerminalState::of(
            id,
            known,
            listed,
            sleep_store,
            awaiting,
            restore_round,
            restore_attempts,
            looked,
        )
    };
    if let Some(previous) = told.as_ref() {
        assert!(previous.len() <= VIEWS_MAX);
        let mut count = 0usize;
        let mut same = true;
        for (_, terminal) in projects.terminals() {
            count += 1;
            assert!(count <= VIEWS_MAX);
            let id = terminal.id();
            let Some(prev) = previous.get(&id.view()) else {
                same = false;
                break;
            };
            if !state_of(id).matches(prev) {
                same = false;
                break;
            }
        }
        if same && count == previous.len() {
            return;
        }
    }
    let now: BTreeMap<ViewId, Located> = projects
        .terminals()
        .map(|(_, terminal)| {
            let id = terminal.id();
            (id.view(), state_of(id).into_located())
        })
        .collect();
    assert!(now.len() <= VIEWS_MAX);
    assert_ne!(
        told.as_ref(),
        Some(&now),
        "in-place terminal diff must agree with rebuilt snapshot"
    );
    if core.send(Core::Terminals(now.clone())).is_err() {
        troubles.say("the core hears the layouts' terminals no more".to_owned());
        return;
    }
    *told = Some(now);
}

fn untyped(terminals: &[TerminalViewId], why: &str) -> String {
    let terminals: Vec<String> = terminals.iter().map(ToString::to_string).collect();
    let kept = format!(
        "the last commands of terminals {} are kept",
        terminals.join(", ")
    );
    format!("{kept}, maybe not typed: {why}")
}

fn inside(client: &Client, layout: LayoutRef<'_>, known: &BTreeMap<TerminalViewId, Known>) -> bool {
    let holds = |runs_in| {
        known
            .iter()
            .any(|(id, it)| it.key == runs_in && layout.holds(id.view()))
    };
    client.runs_in.is_some_and(holds)
}

fn placed(layout: LayoutRef<'_>, terminal: ViewId, size: Size) -> Option<Size> {
    let (_, sized) = layout.sized(size);
    let mut sized = sized.into_iter();
    sized
        .find(|(view, _)| layout::Leaf::id(*view) == terminal)
        .map(|(_, inner)| inner)
}

enum SavedOpen {
    Shell,
    Root(ResumeArgv),
    InShell { kind: ShellKind, argv: ResumeArgv },
}

enum SavedResumeMode {
    Root,
    InShell(ShellKind),
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum SkipReason {
    SettingsIncomplete,
    ProgramResumeOff,
    AlreadyTried,
    InvalidDir,
    DirGone,
    NotTrusted,
    ShellUnsupported,
}

impl SkipReason {
    const fn as_str(self) -> &'static str {
        match self {
            SkipReason::SettingsIncomplete => "settings_incomplete",
            SkipReason::ProgramResumeOff => "program_resume_off",
            SkipReason::AlreadyTried => "already_tried",
            SkipReason::InvalidDir => "invalid_dir",
            SkipReason::DirGone => "dir_gone",
            SkipReason::NotTrusted => "not_trusted",
            SkipReason::ShellUnsupported => "shell_unsupported",
        }
    }
}

enum SavedChoice {
    Resume {
        argv: ResumeArgv,
        cwd: Dir,
        mode: SavedResumeMode,
        rule: String,
    },
    Skip {
        reason: SkipReason,
        program: String,
    },
}

fn evaluate_resume_record(
    source: RecordSource,
    record: &ResumeRecord,
    chosen: bool,
    stored: Option<&StoredResume>,
    config: &ConfigState,
    as_root: bool,
    fallback_cwd: Option<&str>,
) -> api::ResumeRecordInfo {
    let persistence = match stored {
        Some(saved)
            if saved.source == source
                && saved.record.as_record().pid() == record.pid()
                && saved.record.as_record().proc_start() == record.proc_start()
                && saved.record.as_record().argv() == record.argv() =>
        {
            match saved.attempt {
                ResumeAttempt::Pending => ResumePersistence::Saved,
                ResumeAttempt::Tried => ResumePersistence::Tried,
            }
        }
        _ => ResumePersistence::Unsaved,
    };
    let verdict = trust::evaluate(record, config, as_root, fallback_cwd, false);
    resume::record_to_api(source, record, chosen, persistence, &verdict)
}

fn harness_of_rule(rule: &str, program: &str) -> Option<Harness> {
    let base = Path::new(program)
        .file_name()
        .and_then(|name| name.to_str())
        .unwrap_or(program);
    match (rule, base) {
        ("claude", _) | (_, "claude") => Some(Harness::ClaudeCode),
        ("codex", _) | (_, "codex") => Some(Harness::Codex),
        ("pi", _) | (_, "pi") => Some(Harness::Pi),
        ("agy", _) | (_, "agy") => Some(Harness::Antigravity),
        _ => None,
    }
}

fn is_shell_alone(
    root: crate::process::AgentPid,
    front: Option<&server::Foreground>,
    shell_name: &str,
) -> bool {
    let Some(front) = front else {
        return false;
    };
    if front.pid != root || !crate::answers::is_shell_foreground(Some(front), shell_name) {
        return false;
    }
    crate::process::start(root.get()).is_some() && crate::process::children(root).is_empty()
}

fn is_plain_shell_without_agent(
    saw_agent: bool,
    shell_doing: bool,
    shell_alone: bool,
    now: Instant,
    started_at: Instant,
) -> bool {
    if !shell_doing && !shell_alone {
        return false;
    }
    saw_agent || now.saturating_duration_since(started_at) >= CONTINUE_SHELL_GRACE
}

fn terminal_is_working_agent(
    listed: &server::Terminal,
    found: &[&crate::agent::Agent],
    parent_cache: &mut HashMap<u32, Option<u32>>,
) -> bool {
    let Is::Running {
        root,
        front,
        doing,
        statuses,
        ..
    } = &listed.is
    else {
        return false;
    };
    let shell_doing = crate::answers::is_shell_doing(doing.as_ref());
    let blocked_in_osc = statuses.children().iter().any(|child| {
        matches!(
            child.status.phase,
            lune_protocol::program_status::ProgramPhase::Blocked { .. }
        )
    }) || matches!(
        statuses.root.as_ref().map(|root| &root.phase),
        Some(lune_protocol::program_status::ProgramPhase::Blocked { .. })
    );
    agents_working_in_foreground(
        shell_doing,
        blocked_in_osc,
        root.get(),
        front.as_ref().map(|f| f.pid.get()),
        found,
        parent_cache,
    )
}

fn decide_saved_resume(
    stored: &StoredResume,
    config_state: &ConfigState,
    shell: &Shell,
    folder: &Dir,
) -> SavedChoice {
    let record = stored.record.as_record();
    let program = record.argv().program().to_owned();
    if config_state.is_incomplete() {
        return SavedChoice::Skip {
            reason: SkipReason::SettingsIncomplete,
            program,
        };
    }
    let as_root = resume::running_as_root();
    let allow_root = config_state.loaded().is_some_and(|cfg| cfg.allow_root);
    if as_root && !allow_root {
        return SavedChoice::Skip {
            reason: SkipReason::ProgramResumeOff,
            program,
        };
    }
    if stored.attempt.is_tried() {
        return SavedChoice::Skip {
            reason: SkipReason::AlreadyTried,
            program,
        };
    }
    let (spawn_dir, eval_record) = match record.cwd() {
        Some(ResumeCwdSource::Explicit(dir)) => {
            let Ok(parsed) = Dir::parse_normalized(dir.as_str()) else {
                return SavedChoice::Skip {
                    reason: SkipReason::InvalidDir,
                    program,
                };
            };
            if is_folder(&parsed) != Ok(true) {
                return SavedChoice::Skip {
                    reason: SkipReason::DirGone,
                    program,
                };
            }
            (parsed, record.clone())
        }
        Some(ResumeCwdSource::Inferred(dir)) => {
            if let Some(parsed) = Dir::parse_normalized(dir.as_str())
                .ok()
                .filter(|d| is_folder(d) == Ok(true))
            {
                (parsed, record.clone())
            } else {
                (folder.clone(), record.clone().with_cwd(None))
            }
        }
        None => (folder.clone(), record.clone()),
    };
    let verdict = trust::evaluate(
        &eval_record,
        config_state,
        as_root,
        Some(spawn_dir.as_str()),
        true,
    );
    let rule = match verdict {
        trust::TrustVerdict::Trusted { rule } => rule,
        trust::TrustVerdict::UntrustedGlobal(trust::GlobalUntrustedReason::ConfigIncomplete) => {
            return SavedChoice::Skip {
                reason: SkipReason::SettingsIncomplete,
                program,
            };
        }
        trust::TrustVerdict::UntrustedGlobal(trust::GlobalUntrustedReason::Root) => {
            return SavedChoice::Skip {
                reason: SkipReason::ProgramResumeOff,
                program,
            };
        }
        trust::TrustVerdict::UntrustedGlobal(trust::GlobalUntrustedReason::NoRule)
        | trust::TrustVerdict::UntrustedRule { .. } => {
            return SavedChoice::Skip {
                reason: SkipReason::NotTrusted,
                program,
            };
        }
    };
    let mode = if record.placement().is_root() {
        SavedResumeMode::Root
    } else if let Some(kind) = shell.resume_kind() {
        SavedResumeMode::InShell(kind)
    } else {
        return SavedChoice::Skip {
            reason: SkipReason::ShellUnsupported,
            program,
        };
    };
    assert!(!stored.attempt.is_tried());
    if as_root {
        assert!(allow_root);
    }
    SavedChoice::Resume {
        argv: record.argv().clone(),
        cwd: spawn_dir,
        mode,
        rule,
    }
}

fn keeps(restored: Option<&Restored>, held: &Runs, is: &Is) -> bool {
    match restored {
        Some(Restored::Typing { .. } | Restored::Resuming { .. }) => true,
        None => matches!(held, Runs::Unrun(_)) && !ran_since(is),
    }
}

fn pasted(is: Option<&Is>, due: Instant, by: Instant, now: Instant) -> Paste {
    assert!(due <= by, "a paste is due before it is given up");
    let Some(is) = is else {
        return if now >= due { Paste::Now } else { Paste::Later };
    };
    if ran(is) {
        return Paste::Never;
    }
    if runs_in_front(is) {
        return if now >= by {
            Paste::Never
        } else {
            Paste::Later
        };
    }
    let prompts = matches!(
        is,
        Is::Running {
            doing: Some(Doing::Ready),
            ..
        }
    );
    if prompts || now >= due {
        Paste::Now
    } else {
        Paste::Later
    }
}

fn ran_since(is: &Is) -> bool {
    ran(is) || runs_in_front(is)
}

fn ran(is: &Is) -> bool {
    match is {
        Is::Running { doing, .. } => {
            matches!(doing, Some(Doing::Ended { .. } | Doing::Stopped { .. }))
        }
        Is::Ended { .. } => true,
    }
}

fn runs_in_front(is: &Is) -> bool {
    match is {
        Is::Running {
            root, front, doing, ..
        } => {
            matches!(doing, Some(Doing::Going { .. }))
                || front.as_ref().is_some_and(|it| it.pid != *root)
        }
        Is::Ended { .. } => false,
    }
}

fn stage_view_name(raw: &str) -> Option<Name> {
    let cleaned: String = raw
        .trim()
        .chars()
        .filter(|ch| !ch.is_control())
        .take(NAME_CHARS_MAX)
        .collect();
    Name::parse(cleaned.trim()).ok()
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Recall {
    Kept,
    Forgotten,
}

enum Holding {
    Held,
    Unheld,
    Unkept(String),
}

enum Recalled {
    Kept(Box<ClosedView>),
    Forgotten,
}

#[derive(Clone, Copy)]
enum CloseSource<'a> {
    Live,
    Ended(Option<&'a server::Terminal>),
}

#[derive(Clone, Copy)]
enum CloseRollback {
    LiveIfKnown,
    Ended,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum ClosedListing<'a> {
    Unobserved,
    Active { osc: Option<&'a ResumeRecord> },
    AtShell { osc: Option<&'a ResumeRecord> },
}

fn listed_close_state<'a>(
    listed: Option<&'a server::Terminal>,
    still_resuming: bool,
    shell: &Shell,
) -> ClosedListing<'a> {
    let Some(listed) = listed else {
        return ClosedListing::Unobserved;
    };
    let Is::Running {
        root,
        front,
        doing,
        resumes,
        ..
    } = &listed.is
    else {
        return ClosedListing::Active { osc: None };
    };
    let osc = resumes.as_deref().map(TerminalResumes::chosen);
    if still_resuming {
        return ClosedListing::Active { osc };
    }
    let at_shell = match (doing, front) {
        (Some(Doing::Going { .. }), _) | (None, None) => false,
        (_, Some(front)) if front.pid != *root => false,
        (Some(Doing::Ready | Doing::Ended { .. } | Doing::Stopped { .. }), _) => true,
        (_, Some(front)) => is_shell(&front.argv, shell),
    };
    if at_shell {
        ClosedListing::AtShell { osc }
    } else {
        ClosedListing::Active { osc }
    }
}

fn choose_closed_resume(
    listing: ClosedListing<'_>,
    synthesized: Option<SynthesizedResume<'_>>,
    stored: Option<&StoredResume>,
) -> Option<PendingResume> {
    let (osc, at_shell) = match listing {
        ClosedListing::Unobserved => (None, false),
        ClosedListing::Active { osc } => (osc, false),
        ClosedListing::AtShell { osc } => (osc, true),
    };
    if let Some(record) =
        osc.and_then(|record| OwnedResumeRecord::try_for_current_user(record.clone()))
    {
        return Some(PendingResume {
            source: RecordSource::Osc7577,
            record,
        });
    }
    match synthesized {
        Some(SynthesizedResume::Live(record)) => Some(PendingResume {
            source: RecordSource::Synthesized,
            record: record.clone(),
        }),
        _ if at_shell => None,
        Some(SynthesizedResume::Grace(record)) => Some(PendingResume {
            source: RecordSource::Synthesized,
            record: record.clone(),
        }),
        None => stored.map(|saved| PendingResume {
            source: saved.source,
            record: saved.record.clone(),
        }),
    }
}

fn terminal_runs_snapshot(
    terminal: &Terminal,
    restored: Option<&Restored>,
    listed: Option<&server::Terminal>,
    shell: &Shell,
) -> TerminalSnapshot {
    let folder = listed
        .and_then(|it| it.cwd.as_ref().and_then(Cwd::folder))
        .cloned()
        .unwrap_or_else(|| terminal.folder().clone());
    let Some(listed) = listed else {
        return TerminalSnapshot {
            folder,
            runs: terminal.runs().clone(),
            keeps_restored: restored.is_some(),
        };
    };
    let keeps_restored = keeps(restored, terminal.runs(), &listed.is);
    let runs = if keeps_restored {
        terminal.runs().clone()
    } else {
        runs_of(listed, terminal.runs(), shell)
    };
    TerminalSnapshot {
        folder,
        runs,
        keeps_restored,
    }
}

fn clone_listed_cached(
    project: ProjectId,
    root: &Dir,
    folder_cache: &mut BTreeMap<Dir, bool>,
    clone_cache: &mut BTreeMap<ProjectId, Option<Listed>>,
) -> Result<Option<Listed>, String> {
    assert!(
        clone_cache.len() <= CLOSED_VIEWS_MAX,
        "revive clone cache stays bounded by closed view entries"
    );
    if let Some(cached) = clone_cache.get(&project) {
        return Ok(cached.clone());
    }
    let held = |name: &str, folders: &mut BTreeMap<Dir, bool>| {
        let name = Subfolder::parse(name).expect("git metadata folder is a valid subfolder");
        root.try_at(&name)
            .map_or(Ok(false), |dir| is_folder_cached(&dir, folders))
    };
    if !held(GIT, folder_cache)? && !held(BARE, folder_cache)? {
        clone_cache.insert(project, None);
        return Ok(None);
    }
    let listed = match projects::subfolders_checked(root, FOLDER_LOOK) {
        Ok(listed) => listed,
        Err(projects::Unlisted::Invalid(why)) => {
            log::say(&format!(
                "revive skips clone project {project} at {}: {why}",
                root.as_str()
            ));
            clone_cache.insert(project, None);
            assert!(
                clone_cache.len() <= CLOSED_VIEWS_MAX,
                "revive clone cache stays bounded by closed view entries"
            );
            return Ok(None);
        }
        Err(projects::Unlisted::Transient(why)) => return Err(why),
    };
    clone_cache.insert(project, Some(listed.clone()));
    assert!(
        clone_cache.len() <= CLOSED_VIEWS_MAX,
        "revive clone cache stays bounded by closed view entries"
    );
    Ok(Some(listed))
}

fn is_folder_cached(folder: &Dir, cache: &mut BTreeMap<Dir, bool>) -> Result<bool, String> {
    assert!(
        cache.len() <= REVIVE_FOLDER_CACHE_MAX,
        "revive folder cache stays bounded by closed view entries"
    );
    if let Some(&present) = cache.get(folder) {
        return Ok(present);
    }
    let present = is_folder(folder)?;
    cache.insert(folder.clone(), present);
    assert!(
        cache.len() <= REVIVE_FOLDER_CACHE_MAX,
        "revive folder cache stays bounded by closed view entries"
    );
    Ok(present)
}

fn is_folder(folder: &Dir) -> Result<bool, String> {
    let mut test = process::Command::new("/bin/sh");
    test.args(["-c", r#"test -d "$1""#, "sh", folder.as_str()]);
    let secs = FOLDER_LOOK.as_secs();
    match program::run(&mut test, FOLDER_LOOK) {
        Ok(Looked::Ended { status, .. }) => Ok(status.success()),
        Ok(Looked::Stuck) => Err(format!("{} did not answer in {secs}s", folder.as_str())),
        Err(error) => Err(format!("{} is not looked at: {error}", folder.as_str())),
    }
}

fn told(out: &Out, word: api::ShowResponse) -> bool {
    if out.capacity() <= 1 {
        let _ = out.try_send(Err(ShowEnded::TooSlow));
        return false;
    }
    out.try_send(Ok(word)).is_ok()
}

fn tell_hold(out: &HoldOut, answer: Result<api::HoldSizeResponse, HoldEnded>) -> bool {
    match out.try_send(answer) {
        Ok(()) => true,
        Err(answers::error::TrySendError::Closed(_)) => false,
        Err(answers::error::TrySendError::Full(_)) => {
            unreachable!("a size hold sends at most Held and one terminal event")
        }
    }
}

fn end_hold(out: &HoldOut, answer: Result<api::HoldSizeResponse, HoldEnded>) {
    match out.try_send(answer) {
        Ok(()) | Err(answers::error::TrySendError::Closed(_)) => {}
        Err(answers::error::TrySendError::Full(_)) => {
            unreachable!("a size hold sends at most Held and one terminal event")
        }
    }
}

fn unopened_in(worktree: WorktreeId, why: &str) -> String {
    format!("no terminal opens in worktree {worktree}: {why}")
}

fn half_closed(closed: String) -> impl FnOnce(Failed) -> Failed {
    move |failed| Failed::Unclosed(format!("{closed} closed, and {}", failed.said()))
}

fn placement(
    layout: LayoutRef<'_>,
    focus: Option<ViewId>,
    beside: BesideLaid,
    new: ViewId,
    size: Size,
) -> Result<(Placed, Size), String> {
    let Some(laid) = layout.laid() else {
        return Ok((Placed::Alone, layout::lone(size)));
    };
    placement_laid(laid, focus, beside, new, size)
}

fn placement_laid(
    layout: &Laid,
    focus: Option<ViewId>,
    beside: BesideLaid,
    new: ViewId,
    size: Size,
) -> Result<(Placed, Size), String> {
    assert!(
        !layout.holds(new),
        "view {new} is placed in a layout that holds it"
    );
    let focused = || focus.ok_or("the layout holds no view to open beside");
    let roomless = |at: ViewId| format!("view {at} has no room beside it");
    let tree_of = |at: ViewId| {
        layout
            .tab_of(at)
            .map(Tab::tree)
            .ok_or_else(|| format!("the layout holds no view {at}"))
    };
    match beside {
        BesideLaid::Tab => Ok((Placed::Tab, layout::lone(size))),
        BesideLaid::Towards(towards) => {
            let at = focused()?;
            let inner = tree_of(at)?
                .room(at, towards, new, size)
                .ok_or_else(|| roomless(at))?;
            Ok((SplitAt { at, towards }.placed(), inner))
        }
        BesideLaid::Focused => {
            let at = focused()?;
            let (towards, inner) = tree_of(at)?
                .room_beside(at, new, size)
                .ok_or_else(|| roomless(at))?;
            Ok((SplitAt { at, towards }.placed(), inner))
        }
        BesideLaid::Largest => {
            let tab = focus
                .and_then(|at| layout.tab_of(at))
                .unwrap_or_else(|| layout.active_tab());
            let room = tab.tree().room_beside_largest(new, size);
            let (at, towards, inner) = room.ok_or("no view has room for another")?;
            Ok((SplitAt { at, towards }.placed(), inner))
        }
    }
}

fn arrival(worktree: WorktreeRef<'_>) -> Option<ViewId> {
    let layout = worktree.layout();
    let first = || layout.views().next().map(layout::Leaf::id);
    let arrived = layout.last_focus().or_else(first);
    let held = arrived.is_none_or(|view| layout.holds(view));
    assert!(
        held,
        "a client arrives on a view of worktree {}",
        worktree.id()
    );
    arrived
}

fn tag(terminal: ViewId) -> lune_protocol::tag::Tag {
    lune_protocol::tag::Tag::parse(format!("{TAG}{terminal}").into_bytes())
        .expect("a layout view tag fits within TAG_BYTES_MAX")
}

fn tagged(tag: &[u8]) -> Option<ViewId> {
    std::str::from_utf8(tag)
        .ok()?
        .strip_prefix(TAG)?
        .parse()
        .ok()
}

fn laid(
    worktree: WorktreeRef<'_>,
    client: LaidFor,
    known: &BTreeMap<TerminalViewId, Known>,
    sleep_store: &SleepStore,
    looked: bool,
    making: impl Fn(TerminalViewId) -> bool,
) -> show_response::Laid {
    let LaidFor {
        size,
        focus,
        owns_size,
    } = client;
    let layout = worktree.layout();
    if let Some(focus) = focus {
        assert!(
            layout.holds(focus),
            "a client focuses view {focus} of the layout it shows"
        );
    }
    let (fitted, laid_out) = layout.rects(size);
    let views = laid_out.into_iter().map(|(view, rect)| {
        use show_response::view::Found;
        let id = layout::Leaf::id(view);
        let (found, phone_size) = match view {
            View::Welcome(_) => (Found::Welcome(()), None),
            View::Review(_) => (Found::Review(()), None),
            View::Findings(_) => (Found::Findings(()), None),
            View::Dashboard(_) => (Found::Dashboard(()), None),
            View::File { path, .. } => (
                Found::File(show_response::view::File {
                    path: path.as_str().to_owned(),
                }),
                None,
            ),
            View::Board(_) => (Found::Board(()), None),
            View::Terminal(terminal) => match known.get(&terminal.id()) {
                Some(known) => {
                    assert!(
                        !sleep_store.contains(terminal.id().view()),
                        "terminal {} must not be both known and sleeping",
                        terminal.id()
                    );
                    let phone_size = known.phone_hold().map(|hold| {
                        let (columns, rows) = hold.size.get();
                        show_request::Size {
                            columns: columns.into(),
                            rows: rows.into(),
                        }
                    });
                    (
                        Found::Key(api::TerminalKey {
                            id: known.key.id.get(),
                            made_at: Some(known.key.made.into()),
                        }),
                        phone_size,
                    )
                }
                None => match sleep_store.get(terminal.id().view()) {
                    Some(asleep) => (
                        Found::Sleeping(show_response::view::Sleeping {
                            harness: asleep.harness.to_api().into(),
                        }),
                        None,
                    ),
                    None if looked && !making(terminal.id()) => (Found::Lost(()), None),
                    None => (Found::Looking(()), None),
                },
            },
        };
        show_response::View {
            id: id.get(),
            rect: Some(show_response::Rect {
                column: rect.column.into(),
                row: rect.row.into(),
                columns: rect.columns.into(),
                rows: rect.rows.into(),
            }),
            found: Some(found),
            phone_size,
        }
    });
    let views: Vec<show_response::View> = views.collect();
    assert_eq!(
        views.len(),
        layout.len(),
        "a layout lays out each of its terminals"
    );
    let (columns, rows) = fitted.get();
    show_response::Laid {
        worktree: worktree.id().get(),
        size: Some(show_request::Size {
            columns: columns.into(),
            rows: rows.into(),
        }),
        views,
        shown: match (
            focus
                .and_then(|focus| layout.laid()?.tab_of(focus))
                .and_then(Tab::full),
            focus,
        ) {
            (Some(full), _) => {
                assert_eq!(
                    focus,
                    Some(full),
                    "a client of a full layout focuses its terminal"
                );
                Some(show_response::laid::Shown::Full(full.get()))
            }
            (None, Some(focus)) => Some(show_response::laid::Shown::Tiled(focus.get())),
            (None, None) => None,
        },
        version: None,
        tabs: layout.tabs().iter().map(Tab::to_api).collect(),
        owns_size: Some(owns_size),
    }
}

fn runs_a_step(is: &Is) -> bool {
    match is {
        Is::Running {
            front: Some(front), ..
        } => front.argv.get(1).is_some_and(|word| word == "_step"),
        Is::Running { front: None, .. } | Is::Ended { .. } => false,
    }
}

fn idle_for_cleanup(listed: Option<&server::Terminal>, saved: &Runs, shell: &Shell) -> bool {
    let Some(listed) = listed else {
        return matches!(saved, Runs::Shell | Runs::ShipLog);
    };
    if *saved == Runs::ShipLog {
        return !runs_a_step(&listed.is);
    }
    match &listed.is {
        Is::Ended { .. } => true,
        Is::Running { viewers, .. } => {
            *viewers == 0
                && !runs_in_front(&listed.is)
                && matches!(runs_of(listed, saved, shell), Runs::Shell)
        }
    }
}

fn runs_of(listed: &server::Terminal, before: &Runs, shell: &Shell) -> Runs {
    let Is::Running {
        root, front, doing, ..
    } = &listed.is
    else {
        return before.clone();
    };
    match (doing, front) {
        (
            Some(Doing::Going {
                command: Some(command),
                ..
            }),
            _,
        ) => runs_line(command.as_str()),
        (_, Some(front)) if front.pid != *root => runs_line(&quoted(&front.argv)),
        (Some(Doing::Ready | Doing::Ended { .. } | Doing::Stopped { .. }), _) => Runs::Shell,
        (_, Some(front)) if is_shell(&front.argv, shell) => Runs::Shell,
        (_, Some(front)) => runs_line(&quoted(&front.argv)),
        (Some(Doing::Going { command: None, .. }) | None, None) => before.clone(),
    }
}

fn runs_line(line: &str) -> Runs {
    let printable = |char: char| {
        let control = char.is_control() && !matches!(char, '\n' | '\t');
        if control {
            char::REPLACEMENT_CHARACTER
        } else {
            char
        }
    };
    let mut kept: String = line.chars().map(printable).collect();
    let end = (0..=kept.len().min(LINE_BYTES_MAX))
        .rev()
        .find(|end| kept.is_char_boundary(*end));
    kept.truncate(end.expect("a string's start is a char's boundary"));
    assert!(
        kept.len() <= LINE_BYTES_MAX,
        "a line kept is cut to {LINE_BYTES_MAX} bytes"
    );
    Line::parse(&kept).map_or(Runs::Shell, Runs::Command)
}

fn is_shell(argv: &[String], shell: &Shell) -> bool {
    let Some((first, rest)) = argv.split_first() else {
        return false;
    };
    let name = |path: &Path| {
        path.file_name()
            .map(|name| name.to_string_lossy().into_owned())
    };
    let Some(named) = name(Path::new(first.trim_start_matches('-'))) else {
        return false;
    };
    let yours = shell.name() == named;
    if !yours && !SHELLS.contains(&named.as_str()) {
        return false;
    }
    rest.iter().all(|word| is_shell_option(word))
}

fn is_shell_option(word: &str) -> bool {
    if let Some(long) = word.strip_prefix("--") {
        return !long.is_empty() && long != "command";
    }
    word.strip_prefix('-')
        .is_some_and(|short| !short.is_empty() && !short.contains('c'))
}

#[cfg(test)]
mod tests {
    use std::fs;
    use std::os::unix::fs::PermissionsExt as _;
    use std::time::SystemTime;

    use lune_domain::projects::{Spot, Subfolder};
    use lune_protocol::program_status::{AppName, ProgramPhase, ProgramStatus, ProgramStatuses};
    use lune_protocol::said::Said;
    use lune_protocol::shell::Front;

    use super::*;
    use crate::mux::own::OwnMade;
    use crate::mux::own::server::Foreground;
    use crate::process::AgentPid;

    fn listed(is: Is) -> server::Terminal {
        server::Terminal {
            tag: lune_protocol::tag::Tag::parse(b"t".to_vec()).unwrap(),
            size: None,
            cwd: Some(Cwd::parse("/w").unwrap()),
            title: String::new(),
            is,
        }
    }

    fn running(front: Option<(u32, &[&str])>, doing: Option<Doing>) -> server::Terminal {
        let front = front.map(|(pid, argv)| Foreground {
            pid: AgentPid::new(pid).unwrap(),
            argv: argv.iter().map(|word| (*word).to_owned()).collect(),
        });
        listed(Is::Running {
            root: AgentPid::new(10).unwrap(),
            front,
            doing,
            resumes: None,
            statuses: ProgramStatuses::default(),
            viewers: 0,
            last_input_at: None,
        })
    }

    fn going(command: Option<&str>) -> Doing {
        let command = command.and_then(|command| Said::new(command.to_owned()));
        Doing::Going {
            command,
            since: SystemTime::UNIX_EPOCH,
            front: Front::Working,
        }
    }

    fn command(line: &str) -> Runs {
        Runs::Command(Line::parse(line).unwrap())
    }

    fn ended_ls() -> Doing {
        let command = Said::new("ls".to_owned());
        let at = SystemTime::UNIX_EPOCH;
        Doing::Ended {
            command,
            at,
            ending: None,
            took: Duration::from_millis(5),
        }
    }

    fn own(argv: &[&str]) -> Vec<String> {
        argv.iter().map(|word| (*word).to_owned()).collect()
    }

    #[test]
    fn a_terminal_runs_its_command_or_its_shell() {
        let folder = tempfile::tempdir().unwrap();
        let path = folder.path().join("xonsh");
        fs::write(&path, "").unwrap();
        fs::set_permissions(&path, fs::Permissions::from_mode(0o755)).unwrap();
        let shell = Shell::of(path.into_os_string()).unwrap();
        let idle = |listed: &server::Terminal| idle_for_cleanup(Some(listed), &Runs::Shell, &shell);
        let mut prompt = running(Some((10, &["-xonsh"])), Some(Doing::Ready));
        assert!(idle(&prompt));
        let Is::Running { viewers, .. } = &mut prompt.is else {
            unreachable!()
        };
        *viewers = 1;
        assert!(!idle(&prompt));
        assert!(!idle(&running(Some((10, &["nvim"])), None)));
        assert!(!idle(&running(Some((20, &["bash"])), None)));
        assert!(!idle(&running(None, Some(going(None)))));
        let before = command("htop");
        let of = |listed: &server::Terminal| runs_of(listed, &before, &shell);
        let claude = running(Some((20, &["claude"])), Some(going(Some("claude"))));
        assert_eq!(of(&claude), command("claude"));
        assert_eq!(
            of(&running(Some((10, &["fish"])), Some(Doing::Ready))),
            Runs::Shell
        );
        assert_eq!(
            of(&running(Some((20, &["claude"])), Some(Doing::Ready))),
            command("claude"),
            "a foreground child stays the running program even after a prompt mark"
        );
        assert_eq!(
            of(&running(Some((20, &["nvim", "a.rs"])), Some(ended_ls()))),
            command("nvim a.rs"),
            "a foreground child launched without command-start marks is not masked as shell"
        );
        assert_eq!(
            of(&running(Some((10, &["fish"])), Some(ended_ls()))),
            Runs::Shell
        );
        let vim = running(Some((20, &["vim", "notes"])), None);
        assert_eq!(of(&vim), command("vim notes"));
        assert_eq!(of(&running(Some((10, &["-bash"])), None)), Runs::Shell);
        assert_eq!(
            of(&running(Some((10, &["/nix/store/x/fish"])), None)),
            Runs::Shell
        );
        assert_eq!(of(&running(Some((10, &["-xonsh"])), None)), Runs::Shell);
        let kanban = running(Some((10, &["lune", "kanban"])), None);
        assert_eq!(of(&kanban), command("lune kanban"));
        assert_eq!(of(&running(None, None)), before);
        assert_eq!(of(&running(None, Some(going(None)))), before);
        assert_eq!(
            of(&listed(Is::Ended {
                exit: lune_domain::flows::TerminalExit::Code(0),
                statuses: lune_protocol::program_status::EndedProgramStatuses::default(),
            })),
            before
        );
        let long = "é".repeat(LINE_BYTES_MAX);
        let too_long = running(Some((20, &[long.as_str()])), None);
        let cut = "é".repeat(LINE_BYTES_MAX / 2 - 1);
        assert_eq!(
            of(&too_long),
            command(&format!("'{cut}")),
            "a line is cut on a char"
        );
        let bell = running(Some((20, &["printf", "\u{7}"])), None);
        assert_eq!(of(&bell), command("printf '\u{fffd}'"));
        for argv in [
            &["ssh", "box"][..],
            &["bash", "-c", "make"],
            &["bash", "-lc", "make"],
        ] {
            assert_eq!(
                of(&running(Some((10, argv)), None)),
                command(&quoted(&own(argv)))
            );
        }
        for argv in [&["-zsh"][..], &["fish", "--login"], &["bash", "-i"]] {
            assert_eq!(
                of(&running(Some((10, argv)), None)),
                Runs::Shell,
                "{argv:?}"
            );
        }
    }

    #[test]
    fn a_restored_terminal_keeps_what_it_ran_until_it_runs_something_else() {
        let shell = Runs::Shell;
        let line = Line::parse("make test").unwrap();
        let unrun = Runs::Unrun(line.clone());
        let now = Instant::now();
        let typing = Restored::Typing {
            line,
            due: now,
            by: now,
        };
        let prompts = running(Some((10, &["fish"])), Some(Doing::Ready));
        let started = running(Some((10, &["fish"])), None);
        let going = running(Some((10, &["fish"])), Some(going(Some("ls"))));
        let vim = running(Some((20, &["vim"])), None);
        let ended = listed(Is::Ended {
            exit: lune_domain::flows::TerminalExit::Code(0),
            statuses: lune_protocol::program_status::EndedProgramStatuses::default(),
        });
        let ran_ls = running(Some((10, &["fish"])), Some(ended_ls()));
        for is in [&prompts, &started, &going, &vim, &ended, &ran_ls] {
            assert!(!keeps(None, &shell, &is.is), "{is:?}");
            assert!(!keeps(None, &command("make test"), &is.is), "{is:?}");
            assert!(keeps(Some(&typing), &unrun, &is.is), "{is:?}");
        }
        for is in [&prompts, &started] {
            assert!(keeps(None, &unrun, &is.is), "{is:?}");
        }
        for is in [&going, &vim, &ended, &ran_ls] {
            assert!(!keeps(None, &unrun, &is.is), "{is:?}");
        }
        let resuming = Some(&Restored::Resuming {
            deadline: now + Duration::from_secs(5),
        });
        assert!(keeps(resuming, &shell, &started.is));
    }

    #[test]
    fn a_terminal_that_fails_to_restore_is_given_up_after_its_attempts() {
        let (failing, other) = (ViewId::of(7).unwrap(), ViewId::of(8).unwrap());
        let mut attempts = Attempts::default();
        for attempt in 1..RESTORE_ATTEMPTS_MAX {
            assert!(attempts.wanted(failing));
            let said = attempts.failed(failing, "no folder");
            assert!(said.contains(&format!("attempt {attempt} of")), "{said}");
        }
        let said = attempts.failed(failing, "no folder");
        assert!(said.contains("given up"), "{said}");
        assert!(!attempts.wanted(failing));
        assert!(attempts.wanted(other));
        attempts.retain(|terminal| terminal != failing);
        assert!(
            attempts.wanted(failing),
            "a terminal found again is tried afresh"
        );
    }

    #[test]
    fn a_crash_soon_after_a_restore_counts_as_a_failed_attempt() {
        let (crashing, other) = (ViewId::of(7).unwrap(), ViewId::of(8).unwrap());
        let mut attempts = Attempts::default();
        let said = attempts.failed(crashing, "no folder");
        assert!(said.contains("attempt 1 of"), "{said}");
        let said = attempts.crashed(crashing, Duration::from_secs(4));
        assert!(
            said.contains(&format!("ended 4s after terminal {crashing} was")),
            "{said}"
        );
        assert!(said.contains("attempt 2 of"), "{said}");
        for _ in 2..RESTORE_ATTEMPTS_MAX {
            assert!(attempts.wanted(crashing));
            attempts.crashed(crashing, Duration::from_secs(4));
        }
        assert!(
            !attempts.wanted(crashing),
            "a terminal lune-mux keeps ending after is given up"
        );
        attempts.failed(other, "no folder");
        attempts.settled(other);
        attempts.settled(crashing);
        assert!(
            attempts.wanted(other) && attempts.wanted(crashing),
            "a settled one starts afresh"
        );
        for terminal in [other, crashing] {
            let said = attempts.failed(terminal, "no folder");
            assert!(said.contains("attempt 1 of"), "{said}");
        }
    }

    #[test]
    fn a_restored_line_is_pasted_only_where_its_shell_waits_for_one() {
        let start = Instant::now();
        let (due, by) = (start + TYPING_WAIT, start + TYPING_WAIT_MAX);
        let (early, late, too_late) = (start, due, by);
        let prompts = running(Some((10, &["fish"])), Some(Doing::Ready));
        let quiet = running(Some((10, &["bash"])), None);
        let vim = running(Some((20, &["vim"])), None);
        let going = running(Some((10, &["fish"])), Some(going(Some("vim"))));
        let ran_ls = running(Some((10, &["fish"])), Some(ended_ls()));
        let ended = listed(Is::Ended {
            exit: lune_domain::flows::TerminalExit::Code(0),
            statuses: lune_protocol::program_status::EndedProgramStatuses::default(),
        });
        let at = |is: Option<&server::Terminal>, now| pasted(is.map(|it| &it.is), due, by, now);
        assert_eq!(
            at(Some(&prompts), early),
            Paste::Now,
            "a prompt is waited for"
        );
        assert_eq!(at(Some(&quiet), early), Paste::Later);
        assert_eq!(
            at(Some(&quiet), late),
            Paste::Now,
            "a shell with no marks is pasted in time"
        );
        assert_eq!(at(None, early), Paste::Later);
        assert_eq!(at(None, late), Paste::Now);
        for busy in [&vim, &going] {
            assert_eq!(at(Some(busy), late), Paste::Later, "{busy:?}");
            assert_eq!(at(Some(busy), too_late), Paste::Never, "{busy:?}");
        }
        for done in [&ran_ls, &ended] {
            assert_eq!(at(Some(done), early), Paste::Never, "{done:?}");
        }
    }

    #[test]
    fn a_folder_is_looked_at_apart_from_the_layouts_thread() {
        let folder = tempfile::tempdir().unwrap();
        let dir = Dir::parse(folder.path().to_str().unwrap()).unwrap();
        assert_eq!(is_folder(&dir), Ok(true));
        let file = folder.path().join("file");
        fs::write(&file, "").unwrap();
        assert_eq!(
            is_folder(&Dir::parse(file.to_str().unwrap()).unwrap()),
            Ok(false)
        );
        let gone = folder.path().join("gone");
        assert_eq!(
            is_folder(&Dir::parse(gone.to_str().unwrap()).unwrap()),
            Ok(false)
        );
        let spaced = folder.path().join("a b'c");
        fs::create_dir(&spaced).unwrap();
        assert_eq!(
            is_folder(&Dir::parse(spaced.to_str().unwrap()).unwrap()),
            Ok(true)
        );
    }

    #[test]
    fn a_command_line_is_quoted_back_as_a_shell_would_read_it() {
        let argv = |words: &[&str]| {
            words
                .iter()
                .map(|word| (*word).to_owned())
                .collect::<Vec<_>>()
        };
        assert_eq!(quoted(&argv(&["vim", "notes.md"])), "vim notes.md");
        assert_eq!(quoted(&argv(&["sh", "-c", "echo hi"])), "sh -c 'echo hi'");
        assert_eq!(
            quoted(&argv(&["printf", "it's", ""])),
            r"printf 'it'\''s' ''"
        );
    }

    #[test]
    fn a_tag_names_the_terminal_of_a_layout() {
        let id = ViewId::of(0x1f).unwrap();
        assert_eq!(tagged(format!("{TAG}{id}").as_bytes()), Some(id));
        for refused in [
            &b"lune terminal 1f"[..],
            b"terminal 000000000000001f",
            b"\xff",
            b"",
        ] {
            assert_eq!(tagged(refused), None, "{refused:?}");
        }
    }

    #[test]
    fn a_show_word_reads_into_what_it_asks() {
        use show_request::{Event, focus, open, resize};
        let terminal = Event::Focus(show_request::Focus {
            to: Some(focus::To::View(3)),
            step: 0,
        });
        let three = ViewId::of(3).unwrap();
        assert_eq!(
            Asked::of_api(terminal),
            Ok(Asked::Focus(Focus::View(three)))
        );
        let towards_left = || Some(focus::To::Direction(show_request::Direction::Left.into()));
        let stepped = Event::Focus(show_request::Focus {
            to: towards_left(),
            step: 7,
        });
        let step = NonZeroU64::new(7).unwrap();
        let asked = Asked::Focus(Focus::Toward {
            direction: Direction::Left,
            step,
        });
        assert_eq!(Asked::of_api(stepped), Ok(asked), "a step keeps its number");
        let right = show_request::Towards::Right.into();
        let shell = || Some(Opens::Shell.to_api());
        let towards = Some(open::Beside::Towards(right));
        let open = show_request::Open {
            beside: towards,
            opens: shell(),
        };
        let towards = Beside::Towards(Towards::Right);
        let asked = Asked::Open {
            beside: towards,
            opens: Opens::Shell,
        };
        assert_eq!(Asked::of_api(Event::Open(open)), Ok(asked));
        let largest = || Some(open::Beside::Largest(()));
        let open = show_request::Open {
            beside: largest(),
            opens: shell(),
        };
        let asked = Asked::Open {
            beside: Beside::Largest,
            opens: Opens::Shell,
        };
        assert_eq!(Asked::of_api(Event::Open(open)), Ok(asked));
        let open = show_request::Open {
            beside: Some(open::Beside::Focused(())),
            opens: shell(),
        };
        let asked = Asked::Open {
            beside: Beside::Focused,
            opens: Opens::Shell,
        };
        assert_eq!(Asked::of_api(Event::Open(open)), Ok(asked));
        let open = show_request::Open {
            beside: Some(open::Beside::Alone(())),
            opens: shell(),
        };
        let asked = Asked::Open {
            beside: Beside::Alone,
            opens: Opens::Shell,
        };
        assert_eq!(Asked::of_api(Event::Open(open)), Ok(asked));
        let (one_side, every) = (resize::Sides::Direction, Some(resize::Sides::Every(())));
        let (grow, shrink) = (show_request::Growth::Grow, show_request::Growth::Shrink);
        let (grow, shrink) = (grow.into(), shrink.into());
        let around = Event::Resize(show_request::Resize {
            sides: every,
            growth: shrink,
        });
        let asked = Asked::Resize {
            sides: Sides::Every,
            growth: layout::Growth::Shrink,
        };
        assert_eq!(Asked::of_api(around), Ok(asked));
        let left = Some(one_side(show_request::Direction::Left.into()));
        let towards = Event::Resize(show_request::Resize {
            sides: left,
            growth: grow,
        });
        let (sides, growth) = (Sides::One(Direction::Left), layout::Growth::Grow);
        assert_eq!(Asked::of_api(towards), Ok(Asked::Resize { sides, growth }));
        let command = |words| {
            let runs = api::opens::Runs::Command(api::Argv { words });
            Some(api::Opens { runs: Some(runs) })
        };
        let refused = [
            Event::Go(0),
            Event::Focus(show_request::Focus { to: None, step: 0 }),
            Event::Focus(show_request::Focus {
                to: towards_left(),
                step: 0,
            }),
            Event::Resize(show_request::Resize {
                sides: None,
                growth: grow,
            }),
            Event::Resize(show_request::Resize {
                sides: Some(one_side(0)),
                growth: grow,
            }),
            Event::Resize(show_request::Resize {
                sides: every,
                growth: 0,
            }),
            Event::Resize(show_request::Resize {
                sides: every,
                growth: 3,
            }),
            Event::Size(show_request::Size {
                columns: 0,
                rows: 24,
            }),
            Event::Open(show_request::Open {
                beside: None,
                opens: Some(Opens::Shell.to_api()),
            }),
            Event::Open(show_request::Open {
                beside: largest(),
                opens: None,
            }),
            Event::Open(show_request::Open {
                beside: largest(),
                opens: command(vec![String::new()]),
            }),
            Event::Open(show_request::Open {
                beside: largest(),
                opens: command(vec!["x".to_owned(); LINE_BYTES_MAX / 2 + 1]),
            }),
            Event::Hello(show_request::Hello {
                worktree: 1,
                ..Default::default()
            }),
            Event::TakeBack(0),
        ];
        for event in refused {
            assert!(Asked::of_api(event.clone()).is_err(), "{event:?}");
        }
        assert_eq!(
            Asked::of_api(Event::TakeBack(7)),
            Ok(Asked::TakeBack(ViewId::of(7).unwrap()))
        );
        assert_eq!(Asked::of_api(Event::TakeSize(())), Ok(Asked::TakeSize));
    }

    #[test]
    fn a_terminal_going_to_sleep_reads_asleep_and_one_waking_is_looked_for() {
        let mut next = 0u64;
        let mut fresh = || {
            next += 1;
            Ok(Id::of(next).unwrap())
        };
        let dir = Dir::parse("/w/lune").unwrap();
        let main = Subfolder::parse("main").unwrap();
        let subfolders = Listed::of(BTreeSet::from([main.clone()])).unwrap();
        let (projects, made) = Projects::default()
            .changed(
                Change::AddProject {
                    spot: Spot::in_clone(dir.clone(), subfolders.clone(), None),
                    name: None,
                },
                None,
                &mut fresh,
            )
            .unwrap();
        let Some(Made::Project(project)) = made else {
            panic!("project made")
        };
        let (projects, _) = projects
            .changed(
                Change::AddWorktree {
                    project,
                    spot: Spot::in_clone(dir, subfolders, Some(main)),
                    name: None,
                    opens: Opens::Shell,
                },
                None,
                &mut fresh,
            )
            .unwrap();
        let terminal = projects.terminals().next().unwrap().1.id();
        let key = TerminalKey {
            id: 1.try_into().unwrap(),
            made: OwnMade::from_nanos(5),
        };
        let (core, commands) = mpsc::sync_channel(8);
        let sleep_store = SleepStore::in_memory();
        let mut attempts = Attempts::default();
        let located =
            |awaiting: &Awaiting, restore_round: &BTreeSet<TerminalViewId>, attempts: &Attempts| {
                tell_core_terminals(
                    &core,
                    &mut None,
                    &mut Troubles::default(),
                    &projects,
                    &BTreeMap::new(),
                    &BTreeMap::new(),
                    &sleep_store,
                    awaiting,
                    restore_round,
                    attempts,
                    true,
                );
                let Ok(Core::Terminals(told)) = commands.try_recv() else {
                    panic!("the core hears the terminals");
                };
                told[&terminal.view()].clone()
            };
        let asleep = Asleep {
            harness: Harness::ClaudeCode,
            topic: None,
            since: ReportedAt::from_parts(1_700_000_000, 0).unwrap(),
        };
        let (mut calls, _hold) = Calls::dry();
        let mut putting = Awaiting::default();
        putting.sleeping.insert(
            calls.sleep(key).unwrap(),
            PuttingToSleep {
                terminal,
                key,
                asleep: asleep.clone(),
                then: AfterSleep::StayAsleep,
                asks_left: 0,
            },
        );
        assert_eq!(
            located(&putting, &BTreeSet::new(), &attempts),
            Located::Sleeping(asleep),
            "a view going to sleep reads asleep at once, so no frame drops it"
        );
        assert_eq!(
            located(&Awaiting::default(), &BTreeSet::from([terminal]), &attempts),
            Located::Looking,
            "a view waiting to wake is looked for, not lost"
        );
        for failures in 1..=RESTORE_ATTEMPTS_MAX {
            assert_eq!(
                located(&Awaiting::default(), &BTreeSet::new(), &attempts),
                Located::Lost { restores: true },
                "a view lost is restored until its attempts run out"
            );
            let _ = attempts.failed(terminal.view(), "lune-mux is away");
            assert_eq!(
                attempts.wanted(terminal.view()),
                failures < RESTORE_ATTEMPTS_MAX
            );
        }
        assert_eq!(
            located(&Awaiting::default(), &BTreeSet::new(), &attempts),
            Located::Lost { restores: false }
        );
    }

    #[test]
    fn a_terminal_whose_title_only_cycles_spinner_glyphs_sends_no_core_terminals() {
        let mut next = 0u64;
        let mut fresh = || {
            next += 1;
            Ok(Id::of(next).unwrap())
        };
        let dir = Dir::parse("/w/lune").unwrap();
        let main = Subfolder::parse("main").unwrap();
        let subfolders = Listed::of(BTreeSet::from([main.clone()])).unwrap();
        let (projects, made) = Projects::default()
            .changed(
                Change::AddProject {
                    spot: Spot::in_clone(dir.clone(), subfolders.clone(), None),
                    name: None,
                },
                None,
                &mut fresh,
            )
            .unwrap();
        let Some(Made::Project(project)) = made else {
            panic!("project made")
        };
        let (projects, _) = projects
            .changed(
                Change::AddWorktree {
                    project,
                    spot: Spot::in_clone(dir, subfolders, Some(main)),
                    name: None,
                    opens: Opens::Shell,
                },
                None,
                &mut fresh,
            )
            .unwrap();
        let terminal = projects.terminals().next().unwrap().1.id();
        let key = TerminalKey {
            id: 1.try_into().unwrap(),
            made: OwnMade::from_nanos(5),
        };
        let known = BTreeMap::from([(
            terminal,
            Known {
                key,
                heard: Heard::Seen,
                settled: None,
                remade: None,
                sizing: TerminalSizing::Desktop,
            },
        )]);
        let before_keys = BTreeMap::from([(terminal, key)]);

        let make_listed = |title: &str, cwd: &str, size: Option<Size>, is: Is| {
            BTreeMap::from([(
                key,
                server::Terminal {
                    tag: tag(terminal.view()),
                    size,
                    cwd: Cwd::parse(cwd).ok(),
                    title: title.to_owned(),
                    is,
                },
            )])
        };
        let running = |pid: u32, argv: &[&str], doing: Option<Doing>, statuses: ProgramStatuses| {
            Is::Running {
                root: AgentPid::new(10).unwrap(),
                front: Some(Foreground {
                    pid: AgentPid::new(pid).unwrap(),
                    argv: own(argv),
                }),
                doing,
                resumes: None,
                statuses,
                viewers: 0,
                last_input_at: None,
            }
        };

        let (core, commands) = mpsc::sync_channel(8);
        let sleep_store = SleepStore::in_memory();
        let mut told = None;
        let mut troubles = Troubles::default();
        let tell = |told: &mut Option<BTreeMap<ViewId, Located>>,
                    troubles: &mut Troubles,
                    listed: &BTreeMap<TerminalKey, server::Terminal>| {
            tell_core_terminals(
                &core,
                told,
                troubles,
                &projects,
                &known,
                listed,
                &sleep_store,
                &Awaiting::default(),
                &BTreeSet::new(),
                &Attempts::default(),
                true,
            );
            commands.try_recv().ok()
        };

        let first = make_listed(
            "⠋ Fixing the tests",
            "/w/lune/main",
            Some(Size::of(80, 24).unwrap()),
            running(20, &["claude"], None, ProgramStatuses::default()),
        );
        assert!(matches!(
            tell(&mut told, &mut troubles, &first),
            Some(Core::Terminals(_))
        ));

        for spinner in [
            "⠙ Fixing the tests",
            "⠹ Fixing the tests",
            "✳ Fixing the tests",
        ] {
            let next = make_listed(
                spinner,
                "/w/lune/main",
                Some(Size::of(80, 24).unwrap()),
                running(20, &["claude"], None, ProgramStatuses::default()),
            );
            assert!(tell(&mut told, &mut troubles, &next).is_none(), "{spinner}");
            assert!(
                !runs_changed(&known, &before_keys, &first, &next),
                "{spinner}"
            );
        }

        let resized_and_osc = make_listed(
            "⠸ Fixing the tests",
            "/w/lune/main",
            Some(Size::of(120, 40).unwrap()),
            running(
                20,
                &["claude"],
                None,
                ProgramStatuses::with_root(ProgramStatus {
                    phase: ProgramPhase::Working { progress: None },
                    app: Some(AppName::parse("claude-code").unwrap()),
                    title: None,
                    at: None,
                }),
            ),
        );
        assert!(tell(&mut told, &mut troubles, &resized_and_osc).is_none());
        assert!(!runs_changed(
            &known,
            &before_keys,
            &first,
            &resized_and_osc
        ));

        let other_pid_same_command = make_listed(
            "⠼ Fixing the tests",
            "/w/lune/main",
            Some(Size::of(80, 24).unwrap()),
            running(21, &["claude"], None, ProgramStatuses::default()),
        );
        assert!(tell(&mut told, &mut troubles, &other_pid_same_command).is_none());
        assert!(runs_changed(
            &known,
            &before_keys,
            &first,
            &other_pid_same_command
        ));

        let new_topic = make_listed(
            "✳ Updating the docs",
            "/w/lune/main",
            Some(Size::of(80, 24).unwrap()),
            running(20, &["claude"], None, ProgramStatuses::default()),
        );
        assert!(matches!(
            tell(&mut told, &mut troubles, &new_topic),
            Some(Core::Terminals(_))
        ));

        let plain_one = make_listed(
            "vim a.rs",
            "/w/lune/main",
            Some(Size::of(80, 24).unwrap()),
            running(20, &["claude"], None, ProgramStatuses::default()),
        );
        assert!(matches!(
            tell(&mut told, &mut troubles, &plain_one),
            Some(Core::Terminals(_))
        ));

        let plain_two = make_listed(
            "vim b.rs",
            "/w/lune/main",
            Some(Size::of(80, 24).unwrap()),
            running(20, &["claude"], None, ProgramStatuses::default()),
        );
        assert!(tell(&mut told, &mut troubles, &plain_two).is_none());

        let moved = make_listed(
            "vim b.rs",
            "/w/lune/main/src",
            Some(Size::of(80, 24).unwrap()),
            running(20, &["claude"], None, ProgramStatuses::default()),
        );
        assert!(matches!(
            tell(&mut told, &mut troubles, &moved),
            Some(Core::Terminals(_))
        ));
        assert!(runs_changed(&known, &before_keys, &plain_two, &moved));

        let new_command = make_listed(
            "vim b.rs",
            "/w/lune/main/src",
            Some(Size::of(80, 24).unwrap()),
            running(20, &["cargo", "test"], None, ProgramStatuses::default()),
        );
        assert!(matches!(
            tell(&mut told, &mut troubles, &new_command),
            Some(Core::Terminals(_))
        ));

        let prompted = make_listed(
            "vim b.rs",
            "/w/lune/main/src",
            Some(Size::of(80, 24).unwrap()),
            running(
                20,
                &["cargo", "test"],
                Some(Doing::Ready),
                ProgramStatuses::default(),
            ),
        );
        assert!(matches!(
            tell(&mut told, &mut troubles, &prompted),
            Some(Core::Terminals(_))
        ));

        let ended = make_listed(
            "vim b.rs",
            "/w/lune/main/src",
            Some(Size::of(80, 24).unwrap()),
            Is::Ended {
                exit: lune_domain::flows::TerminalExit::Code(0),
                statuses: lune_protocol::program_status::EndedProgramStatuses::default(),
            },
        );
        assert!(matches!(
            tell(&mut told, &mut troubles, &ended),
            Some(Core::Terminals(_))
        ));
    }

    #[test]
    fn choose_closed_resume_rejects_mismatched_uid_and_resets_attempt_to_pending() {
        use lune_protocol::program_resume::{
            ProcStart, ProcessName, ProcessPid, ProcessPlacement, ReportedAt,
        };

        let make_record = |uid: u32| {
            ResumeRecord::new(
                ProcessPid::new(42).unwrap(),
                ProcStart::parse("12345".to_owned()).unwrap(),
                uid,
                ProcessName::parse("claude".to_owned()).unwrap(),
                None,
                None,
                ProcessPlacement::ShellHosted,
                ResumeArgv::parse(vec![
                    "claude".to_owned(),
                    "--resume".to_owned(),
                    "abc".to_owned(),
                ])
                .unwrap(),
                None,
                ReportedAt::from_parts(100, 0).unwrap(),
            )
        };

        let our_uid = rustix::process::getuid().as_raw();
        let other_uid = our_uid.wrapping_add(1);
        let other_record = make_record(other_uid);
        let own_record = OwnedResumeRecord::try_for_current_user(make_record(our_uid)).unwrap();

        let osc_other = server::Terminal {
            tag: lune_protocol::tag::Tag::parse(b"t".to_vec()).unwrap(),
            size: None,
            cwd: None,
            title: String::new(),
            is: Is::Running {
                root: AgentPid::new(10).unwrap(),
                front: None,
                doing: None,
                resumes: Some(Box::new(
                    TerminalResumes::new(other_record.clone(), Vec::new()).unwrap(),
                )),
                statuses: ProgramStatuses::default(),
                viewers: 0,
                last_input_at: None,
            },
        };
        let running_shell = server::Terminal {
            tag: lune_protocol::tag::Tag::parse(b"t".to_vec()).unwrap(),
            size: None,
            cwd: None,
            title: String::new(),
            is: Is::Running {
                root: AgentPid::new(10).unwrap(),
                front: None,
                doing: Some(Doing::Ready),
                resumes: None,
                statuses: ProgramStatuses::default(),
                viewers: 0,
                last_input_at: None,
            },
        };
        let shell = Shell::of("/bin/sh".into()).unwrap();
        assert_eq!(
            listed_close_state(None, false, &shell),
            ClosedListing::Unobserved
        );
        assert_eq!(
            listed_close_state(Some(&running_shell), false, &shell),
            ClosedListing::AtShell { osc: None }
        );
        assert_eq!(
            listed_close_state(Some(&running_shell), true, &shell),
            ClosedListing::Active { osc: None },
            "still_resuming prevents a ready prompt from dropping pending resume"
        );
        assert_eq!(
            listed_close_state(Some(&running(None, Some(going(None)))), false, &shell),
            ClosedListing::Active { osc: None },
            "Doing::Going without command text is active, not at shell"
        );
        assert_eq!(
            listed_close_state(Some(&running(None, None)), false, &shell),
            ClosedListing::Active { osc: None },
            "an indeterminate running listing is not treated as at shell"
        );
        assert_eq!(
            listed_close_state(
                Some(&listed(Is::Ended {
                    exit: lune_domain::flows::TerminalExit::Unknown,
                    statuses: lune_protocol::program_status::EndedProgramStatuses::default(),
                })),
                false,
                &shell,
            ),
            ClosedListing::Active { osc: None },
            "an ended terminal is not treated as at shell"
        );

        let osc_other_listing = listed_close_state(Some(&osc_other), false, &shell);
        assert_eq!(
            osc_other_listing,
            ClosedListing::Active {
                osc: Some(&other_record),
            }
        );
        assert_eq!(choose_closed_resume(osc_other_listing, None, None), None);

        let tried_own = StoredResume {
            source: RecordSource::Synthesized,
            record: own_record.clone(),
            attempt: ResumeAttempt::Tried,
            was_working: false,
        };
        assert_eq!(
            choose_closed_resume(osc_other_listing, None, Some(&tried_own)),
            Some(PendingResume {
                source: RecordSource::Synthesized,
                record: own_record.clone(),
            })
        );
        assert_eq!(
            choose_closed_resume(
                ClosedListing::AtShell {
                    osc: Some(&other_record),
                },
                None,
                Some(&tried_own),
            ),
            None,
            "a foreign-uid osc record at shell does not fall back to stored"
        );
        assert_eq!(
            choose_closed_resume(
                ClosedListing::AtShell { osc: None },
                Some(SynthesizedResume::Live(&own_record)),
                Some(&tried_own),
            ),
            Some(PendingResume {
                source: RecordSource::Synthesized,
                record: own_record.clone(),
            }),
            "a live synthesized agent is kept even if the listing still reports shell"
        );
        assert_eq!(
            choose_closed_resume(
                ClosedListing::AtShell { osc: None },
                Some(SynthesizedResume::Grace(&own_record)),
                Some(&tried_own),
            ),
            None,
            "an exiting synthesized agent in grace is dropped once back at shell"
        );
        assert_eq!(
            choose_closed_resume(
                ClosedListing::Unobserved,
                Some(SynthesizedResume::Grace(&own_record)),
                None,
            ),
            Some(PendingResume {
                source: RecordSource::Synthesized,
                record: own_record,
            }),
            "a grace synthesized agent is kept when the terminal is not back at shell"
        );
    }

    fn unkept_layouts(core: SyncSender<Core>, follower: SyncSender<()>) -> Layouts {
        let store = Store::open(Err("unkept in a test".to_owned()), core.clone()).unwrap();
        let resume_config = ConfigState::Incomplete {
            path: None,
            error: "unread in a test".to_owned(),
            warnings: Vec::new(),
        };
        Layouts {
            store,
            core,
            self_tx: mpsc::sync_channel(COMMANDS_MAX).0,
            follower,
            calls: Calls::start(mpsc::sync_channel(COMMANDS_MAX).0).unwrap(),
            awaiting: Awaiting::default(),
            errands: Errands::start(),
            homes: Homes::start(HOME_LOOK).unwrap(),
            clients: BTreeMap::new(),
            worktree_sizing: BTreeMap::new(),
            arrivals: 0,
            hold_arrivals: 0,
            known: BTreeMap::new(),
            listed: BTreeMap::new(),
            listed_watermark: None,
            looked: false,
            restore_round: BTreeSet::new(),
            restore_last_at: None,
            restore_attempts: Attempts::default(),
            told: None,
            troubles: Troubles::default(),
            shell: shells::your_shell(),
            resume_config,
            resume_store: ResumeStore::open(false).0,
            resume_synth: Synthesizer::default(),
            sleep_config: SleepConfig::default(),
            sleep_store: SleepStore::open(false).0,
            slept: BTreeSet::new(),
            idle_tracker: IdleTracker::default(),
            flows: None,
            pending_mux_lost: BTreeSet::new(),
            pending_flow_exits: BTreeMap::new(),
            pending_continues: BTreeMap::new(),
            agent_restart_wave: None,
            continue_workers: Arc::new(AtomicUsize::new(0)),
            sweep_in_flight: false,
            resume_config_gen: 0,
            sync_runs_gen: 0,
            closed_views: VecDeque::with_capacity(CLOSED_VIEWS_MAX),
            ship_logs_wanted: BTreeSet::new(),
            closing_asks: BTreeMap::new(),
            ask_input_baselines: BTreeMap::new(),
            trust: crate::trust::TrustStore::disabled(),
            mcp_runtime: McpRuntime::Disabled,
            mcp_artifacts: BTreeMap::new(),
        }
    }

    #[test]
    fn a_terminal_made_after_its_mux_emptied_or_crashed_stays_known_and_running() {
        type Went = fn(Instant) -> Command;
        let mut next = 0u64;
        let mut fresh = || {
            next += 1;
            Ok(Id::of(next).unwrap())
        };
        let projects = Projects::default();
        let [seen, stale, made] = [(); 3].map(|()| projects.fresh_terminal(&mut fresh).unwrap());
        let key = |id: u32| TerminalKey {
            id: id.try_into().unwrap(),
            made: OwnMade::from_nanos(5),
        };
        let ways: [(&str, Went); 2] = [
            ("emptied", |since| Command::Emptied { since }),
            ("crashed", |since| Command::Crashed { since }),
        ];
        for (how, went) in ways {
            let (core, _told) = mpsc::sync_channel(8);
            let (follower, woken) = mpsc::sync_channel(1);
            let mut layouts = unkept_layouts(core, follower);
            let known = |key, heard| Known {
                key,
                heard,
                settled: None,
                remade: None,
                sizing: TerminalSizing::Desktop,
            };
            layouts.known.insert(seen, known(key(1), Heard::Seen));

            layouts.made(made, key(3), Instant::now(), None, None);
            assert_eq!(
                woken.try_recv(),
                Ok(()),
                "{how}: a terminal made while another is seen wakes the follower"
            );
            let Heard::Made { at: since, .. } = layouts.known[&made].heard else {
                panic!("{how}: a made terminal is heard as made");
            };
            let before = since.checked_sub(Duration::from_nanos(1)).unwrap();
            layouts.known.insert(
                stale,
                known(
                    key(2),
                    Heard::Made {
                        at: before,
                        mux: None,
                    },
                ),
            );

            layouts.heard(went(since));
            assert_eq!(
                layouts.known.keys().copied().collect::<Vec<_>>(),
                vec![made],
                "{how}: only the terminal made since the mux was followed stays known"
            );
            assert!(
                layouts.step_running(made.view()),
                "{how}: a step in the terminal made since runs on"
            );
        }
    }

    fn flow_layouts(scratch: &std::path::Path) -> (Layouts, Spot) {
        let wake = || mpsc::sync_channel(1).0;
        let core = core::start(core::Wakes {
            git: wake(),
            github: wake(),
            projects: wake(),
        })
        .unwrap();
        let (follower, _woken) = mpsc::sync_channel(1);
        let mut layouts = unkept_layouts(core.clone(), follower);
        layouts.store = projects::store_at(Ok(scratch.join("projects")), core);
        let root = Dir::parse("/w").unwrap();
        let branch = Subfolder::parse("topic").unwrap();
        let listed = Listed::of(BTreeSet::from([branch.clone()])).unwrap();
        let spot = Spot::in_clone(root, listed, Some(branch));
        (layouts, spot)
    }

    fn prepare_ship(layouts: &mut Layouts, spot: Spot) -> WorktreeId {
        let prepare = Change::PrepareShip {
            spot,
            target: lune_domain::projects::ShipAt::Join,
        };
        let Some(Made::Worktree(worktree)) = layouts.store.change(prepare).unwrap() else {
            panic!("the ship makes a worktree");
        };
        let layout = layouts.layout(worktree).unwrap();
        assert_eq!(layout.len(), 1);
        assert!(layout.ship_log().is_some());
        worktree
    }

    fn open_flow_view(
        layouts: &mut Layouts,
        worktree: WorktreeId,
        open: FlowOpen,
    ) -> (TerminalViewId, oneshot::Receiver<Result<ViewId, String>>) {
        let before = layouts.store.revision();
        let (answer, result) = oneshot::channel();
        layouts.heard(Command::OpenNamedTerminal {
            worktree,
            name: "implement".to_owned(),
            argv: Argv::launch(Harness::ClaudeCode, &LaunchOptions::default(), None).unwrap(),
            env: MuxEnv::new(),
            open,
            answer,
        });
        assert_eq!(layouts.store.revision(), before.next());
        let (&terminal, _) = layouts.awaiting.making.first_key_value().unwrap();
        let (_, held) = layouts
            .kept()
            .unwrap()
            .holding_terminal(terminal.view())
            .unwrap();
        assert_eq!(held.name().unwrap().as_str(), "implement");
        (terminal, result)
    }

    fn mux_key(id: u32) -> TerminalKey {
        TerminalKey {
            id: id.try_into().unwrap(),
            made: OwnMade::from_nanos(5),
        }
    }

    fn lone_log(layouts: &Layouts, worktree: WorktreeId) -> TerminalViewId {
        let layout = layouts.layout(worktree).unwrap();
        assert_eq!(layout.len(), 1, "a ship shows one view");
        let log = layout.ship_log().expect("the one view is the log").id();
        assert_eq!(layout.last_focus(), Some(log.view()));
        log
    }

    fn log_made(layouts: &mut Layouts, log: TerminalViewId, key: TerminalKey) {
        layouts.heard_answer(Answer::Made {
            call: layouts.awaiting.making[&log].call,
            terminal: log,
            made: Ok(MadeTerminal {
                key,
                mux: None,
                mcp_artifact: None,
            }),
            at: Instant::now(),
            mcp_warnings: calls::McpWarnings::default(),
        });
        assert_eq!(layouts.known[&log].key, key);
    }

    fn log_runs(layouts: &mut Layouts, key: TerminalKey, subcommand: &str) {
        let listed = running(Some((10, &["lune", subcommand])), None);
        layouts.listed.insert(key, listed);
    }

    fn open_ship_step(
        layouts: &mut Layouts,
        worktree: WorktreeId,
        replaces: Option<ViewId>,
    ) -> Result<ViewId, String> {
        let (answer, mut opened) = oneshot::channel();
        layouts.heard(Command::OpenShipStep {
            worktree,
            replaces,
            argv: Argv::launch(Harness::ClaudeCode, &LaunchOptions::default(), None).unwrap(),
            answer,
        });
        opened.try_recv().expect("a ship's step opens at once")
    }

    #[test]
    fn a_ship_shows_one_log_through_its_steps_its_crashes_and_a_restart() {
        let scratch = tempfile::tempdir().unwrap();
        let (mut layouts, _) = flow_layouts(scratch.path());
        let (calls, _mux) = Calls::dry();
        layouts.calls = calls;
        layouts.looked = true;
        let root = scratch.path().join("w");
        std::fs::create_dir_all(root.join("topic")).unwrap();
        let root = Dir::parse(root.to_str().unwrap()).unwrap();
        let branch = Subfolder::parse("topic").unwrap();
        let listed = Listed::of(BTreeSet::from([branch.clone()])).unwrap();
        let spot = Spot::in_clone(root, listed, Some(branch));
        let worktree = prepare_ship(&mut layouts, spot);
        let log = lone_log(&layouts, worktree);
        assert!(layouts.awaiting.making.is_empty());
        layouts.heard(Command::ShowShipLogs(BTreeSet::from([worktree])));
        log_made(&mut layouts, log, mux_key(1));
        log_runs(&mut layouts, mux_key(1), "_ship");
        assert!(!layouts.step_running(log.view()));

        for _ in 0..2 {
            let opened = open_ship_step(&mut layouts, worktree, Some(log.view()));
            assert_eq!(opened, Ok(log.view()));
            assert_eq!(lone_log(&layouts, worktree), log);
            log_runs(&mut layouts, mux_key(1), "_step");
            assert!(layouts.step_running(log.view()));
            log_runs(&mut layouts, mux_key(1), "_ship");
            assert!(!layouts.step_running(log.view()));
            layouts.heard(Command::CloseFlowView(log.view()));
            assert!(layouts.awaiting.closing.is_empty(), "an idle log stays");
        }

        log_runs(&mut layouts, mux_key(1), "_step");
        layouts.heard(Command::CloseFlowView(log.view()));
        let (&call, _) = layouts.awaiting.closing.first_key_value().unwrap();
        layouts.heard_answer(Answer::Closed(call, Ok(true)));
        assert_eq!(lone_log(&layouts, worktree), log);
        log_made(&mut layouts, log, mux_key(2));
        assert!(layouts.closed_views.is_empty());

        layouts.store.flush().unwrap();
        drop(layouts);
        let (mut restarted, _) = flow_layouts(scratch.path());
        assert_eq!(lone_log(&restarted, worktree), log);
        assert!(
            restarted.step_running(log.view()),
            "a restarted daemon treats a kept log as running until lune-mux lists it"
        );
        restarted.looked = true;
        assert!(!restarted.step_running(log.view()));
    }

    #[test]
    fn a_ship_hears_that_the_user_closed_the_log_its_step_runs_in_and_shows_a_new_one() {
        let scratch = tempfile::tempdir().unwrap();
        let (mut layouts, _) = flow_layouts(scratch.path());
        let (calls, _mux) = Calls::dry();
        layouts.calls = calls;
        layouts.looked = true;
        let root = Dir::parse(scratch.path().to_str().unwrap()).unwrap();
        std::fs::create_dir_all(scratch.path().join("topic")).unwrap();
        let branch = Subfolder::parse("topic").unwrap();
        let listed = Listed::of(BTreeSet::from([branch.clone()])).unwrap();
        let spot = Spot::in_clone(root, listed, Some(branch));
        let worktree = prepare_ship(&mut layouts, spot);
        let log = lone_log(&layouts, worktree);
        layouts.heard(Command::ShowShipLogs(BTreeSet::from([worktree])));
        log_made(&mut layouts, log, mux_key(1));
        log_runs(&mut layouts, mux_key(1), "_step");
        let (beside, _opened) = open_flow_view(&mut layouts, worktree, FlowOpen::TakeOver);
        log_made(&mut layouts, beside, mux_key(2));

        let (flows, told) = mpsc::sync_channel(4);
        layouts.heard(Command::AttachFlows(flows));
        let Ok(Closes::Later(closing)) = layouts.close(log.view()) else {
            panic!("a log that runs closes once lune-mux closes it");
        };
        layouts.awaits_closed(closing.call, closing.then, Asker::Flow);
        let (&call, _) = layouts.awaiting.closing.first_key_value().unwrap();
        layouts.heard_answer(Answer::Closed(call, Ok(true)));
        assert!(matches!(
            told.try_recv(),
            Ok(crate::flows::Command::TerminalExited { view, .. }) if view == log.view()
        ));

        layouts.heard(Command::ShowShipLogs(BTreeSet::from([worktree])));
        let layout = layouts.layout(worktree).unwrap();
        assert_eq!(layout.len(), 2);
        assert_ne!(layout.ship_log().unwrap().id(), log);
    }

    #[test]
    fn closing_a_ship_log_restores_on_layouts_sweep_without_repeated_show_ship_logs() {
        let scratch = tempfile::tempdir().unwrap();
        let (mut layouts, _) = flow_layouts(scratch.path());
        let (calls, _mux) = Calls::dry();
        layouts.calls = calls;
        layouts.looked = true;
        let root = Dir::parse(scratch.path().to_str().unwrap()).unwrap();
        std::fs::create_dir_all(scratch.path().join("topic")).unwrap();
        let branch = Subfolder::parse("topic").unwrap();
        let listed = Listed::of(BTreeSet::from([branch.clone()])).unwrap();
        let spot = Spot::in_clone(root, listed, Some(branch));
        let worktree = prepare_ship(&mut layouts, spot);
        let log = lone_log(&layouts, worktree);
        layouts.heard(Command::ShowShipLogs(BTreeSet::from([worktree])));
        assert_eq!(layouts.ship_logs_wanted, BTreeSet::from([worktree]));
        log_made(&mut layouts, log, mux_key(1));
        log_runs(&mut layouts, mux_key(1), "_step");
        let (beside, _opened) = open_flow_view(&mut layouts, worktree, FlowOpen::TakeOver);
        log_made(&mut layouts, beside, mux_key(2));

        let Ok(Closes::Later(closing)) = layouts.close(log.view()) else {
            panic!("a log that runs closes once lune-mux closes it");
        };
        layouts.awaits_closed(closing.call, closing.then, Asker::Flow);
        let (&call, _) = layouts.awaiting.closing.first_key_value().unwrap();
        layouts.heard_answer(Answer::Closed(call, Ok(true)));
        assert!(layouts.layout(worktree).unwrap().ship_log().is_none());

        layouts.reconcile_ship_logs();
        let layout = layouts.layout(worktree).unwrap();
        assert_eq!(layout.len(), 2);
        let replacement = layout.ship_log().unwrap().id();
        assert_ne!(replacement, log);

        layouts.heard(Command::ShowShipLogs(BTreeSet::new()));
        assert!(layouts.ship_logs_wanted.is_empty());
        log_made(&mut layouts, replacement, mux_key(3));
        log_runs(&mut layouts, mux_key(3), "_step");
        let Ok(Closes::Later(closing)) = layouts.close(replacement.view()) else {
            panic!("a running replacement log closes once lune-mux closes it");
        };
        layouts.awaits_closed(closing.call, closing.then, Asker::Flow);
        let (&call, _) = layouts.awaiting.closing.first_key_value().unwrap();
        layouts.heard_answer(Answer::Closed(call, Ok(true)));
        assert!(layouts.layout(worktree).unwrap().ship_log().is_none());
        layouts.reconcile_ship_logs();
        assert!(layouts.layout(worktree).unwrap().ship_log().is_none());
    }

    #[test]
    fn a_ship_running_when_lune_is_updated_gets_its_log_in_place_of_its_one_view() {
        let scratch = tempfile::tempdir().unwrap();
        let (mut layouts, spot) = flow_layouts(scratch.path());
        let (calls, _mux) = Calls::dry();
        layouts.calls = calls;
        layouts.looked = true;
        let start = |layouts: &mut Layouts, name: &str| {
            let branch = Subfolder::parse(name).unwrap();
            let listed = Listed::of(BTreeSet::from([branch.clone()])).unwrap();
            let spot = Spot::in_clone(Dir::parse("/w").unwrap(), listed, Some(branch));
            let made = layouts.store.change(Change::Start { spot, name: None });
            let Some(Made::Worktree(worktree)) = made.unwrap() else {
                panic!("a started branch makes a worktree");
            };
            worktree
        };
        drop(spot);
        let stepping = start(&mut layouts, "stepping");
        let step = layouts.layout(stepping).unwrap().last_focus().unwrap();
        let idle = start(&mut layouts, "idle");
        let shell = layouts.layout(idle).unwrap().last_focus().unwrap();

        log_ships(&mut layouts.store, &BTreeMap::from([(stepping, step)]));
        assert_eq!(lone_log(&layouts, stepping).view(), step);

        layouts.heard(Command::ShowShipLogs(BTreeSet::from([idle, stepping])));
        let layout = layouts.layout(idle).unwrap();
        assert_eq!(layout.len(), 2, "a view the user has open stays");
        assert_eq!(layout.last_focus(), Some(shell));
        assert!(layout.ship_log().is_some());
        assert_eq!(lone_log(&layouts, stepping).view(), step);
    }

    #[test]
    fn takeovers_and_steps_for_the_user_open_beside_the_log() {
        for open in [FlowOpen::Step(None), FlowOpen::TakeOver] {
            let scratch = tempfile::tempdir().unwrap();
            let (mut layouts, spot) = flow_layouts(scratch.path());
            let (calls, _mux) = Calls::dry();
            layouts.calls = calls;
            let worktree = prepare_ship(&mut layouts, spot);
            let log = lone_log(&layouts, worktree);
            let (terminal, mut result) = open_flow_view(&mut layouts, worktree, open);
            let layout = layouts.layout(worktree).unwrap();
            assert_eq!(layout.len(), 2);
            assert!(layout.holds(log.view()));
            layouts.heard_answer(Answer::Made {
                call: layouts.awaiting.making[&terminal].call,
                terminal,
                made: Err("spawn failed".to_owned()),
                at: Instant::now(),
                mcp_warnings: calls::McpWarnings::default(),
            });
            assert_eq!(result.try_recv().unwrap(), Err("spawn failed".to_owned()));
            assert_eq!(lone_log(&layouts, worktree), log);
        }
    }

    #[test]
    fn closing_a_worktree_while_its_flow_terminal_is_closing_spares_its_other_terminal() {
        let scratch = tempfile::tempdir().unwrap();
        let (mut layouts, spot) = flow_layouts(scratch.path());
        let (calls, _mux) = Calls::dry();
        layouts.calls = calls;
        let folder = spot.place();
        let made = layouts
            .store
            .change(Change::Start { spot, name: None })
            .unwrap();
        let Some(Made::Worktree(worktree)) = made else {
            panic!("starting in a clone makes a worktree: {made:?}");
        };
        let original = layouts
            .layout(worktree)
            .unwrap()
            .terminals()
            .next()
            .unwrap()
            .id();
        let flow = layouts.store.fresh_terminal().unwrap();
        layouts
            .changed(Change::Open {
                worktree,
                view: View::Terminal(Terminal::new(flow, folder, Runs::Shell)),
                placed: Placed::Tab,
                size: UNSHOWN_SIZE,
            })
            .unwrap();

        layouts.heard(Command::CloseFlowView(flow.view()));
        let (&flow_call, _) = layouts.awaiting.closing.first_key_value().unwrap();
        let key = TerminalKey {
            id: 1.try_into().unwrap(),
            made: OwnMade::from_nanos(5),
        };
        layouts.made(original, key, Instant::now(), None, None);
        let mut listed = running(None, Some(Doing::Ready));
        listed.cwd = Some(Cwd::parse("/w/topic/moved").unwrap());
        layouts.listed.insert(key, listed);
        let revision = layouts.store.revision();
        let (answer, mut result) = oneshot::channel();
        layouts.heard(Command::Change {
            change: Ask::CloseWorktree {
                worktree,
                seen: BTreeSet::from([original.view(), flow.view()]),
            },
            answer,
        });
        let refused = tonic::Status::from(result.try_recv().unwrap().unwrap_err());
        assert_eq!(refused.code(), tonic::Code::Aborted, "{refused}");
        assert_eq!(
            layouts.calls.out(),
            1,
            "only the flow close went to the mux"
        );
        assert_eq!(
            layouts.store.revision(),
            revision,
            "the refused close kept no changes"
        );

        layouts.heard_answer(Answer::Closed(flow_call, Ok(true)));
        let remaining: Vec<_> = layouts
            .layout(worktree)
            .unwrap()
            .terminals()
            .map(Terminal::id)
            .collect();
        assert_eq!(remaining, [original]);
    }

    fn sleeping_worktree(scratch: &Path) -> (Layouts, WorktreeId, ViewId) {
        let wake = || mpsc::sync_channel(1).0;
        let core = core::start(core::Wakes {
            git: wake(),
            github: wake(),
            projects: wake(),
        })
        .unwrap();
        let (follower, _woken) = mpsc::sync_channel(1);
        let mut layouts = unkept_layouts(core.clone(), follower);
        layouts.store = projects::store_at(Ok(scratch.join("projects")), core);
        layouts.sleep_store = SleepStore::in_memory();
        let branch = Subfolder::parse("topic").unwrap();
        let listed = Listed::of(BTreeSet::from([branch.clone()])).unwrap();
        let spot = Spot::in_clone(Dir::parse("/w").unwrap(), listed, Some(branch));
        let made = layouts
            .store
            .change(Change::Start { spot, name: None })
            .unwrap();
        let Some(Made::Worktree(worktree)) = made else {
            panic!("starting in a clone makes a worktree: {made:?}");
        };
        let view = layouts
            .layout(worktree)
            .unwrap()
            .terminals()
            .next()
            .unwrap()
            .id()
            .view();
        let asleep = Asleep {
            harness: Harness::ClaudeCode,
            topic: None,
            since: ReportedAt::from_parts(1_700_000_000, 0).unwrap(),
        };
        layouts.sleep_store.insert(view, asleep).unwrap();
        (layouts, worktree, view)
    }

    #[test]
    fn closing_the_last_sleeping_view_removes_only_its_worktree_trust() {
        let scratch = tempfile::tempdir().unwrap();
        let home = scratch.path();
        let (mut layouts, worktree, view) = sleeping_worktree(home);
        let config = home.join(".claude.json");
        layouts.trust = crate::trust::TrustStore::for_test(
            home.join("agy"),
            home.join(".claude"),
            config.clone(),
            home.join("marker"),
            None,
        );
        std::fs::write(&config, r#"{"projects":{"/w/topic":{},"/w/other":{}}}"#).unwrap();
        assert!(matches!(
            layouts.close_view(CloseTarget::ViewById(view)),
            Ok(Changing::Done(Outcome::Done))
        ));
        assert!(layouts.kept().unwrap().find(worktree).is_none());
        let kept: serde_json::Value =
            serde_json::from_slice(&std::fs::read(config).unwrap()).unwrap();
        assert_eq!(kept["projects"], serde_json::json!({"/w/other": {}}));
    }

    #[test]
    fn a_sleeping_view_cannot_leave_a_worktree_that_is_already_closing() {
        let scratch = tempfile::tempdir().unwrap();
        let (mut layouts, worktree, view) = sleeping_worktree(scratch.path());
        let (calls, _mux) = Calls::dry();
        layouts.calls = calls;
        let (answer, mut result) = oneshot::channel();
        layouts.heard(Command::Change {
            change: Ask::CloseWorktree {
                worktree,
                seen: BTreeSet::from([view]),
            },
            answer,
        });
        let (&call, _) = layouts.awaiting.shutting.first_key_value().unwrap();
        let revision = layouts.store.revision();
        assert!(matches!(
            layouts.close_view(CloseTarget::ViewById(view)),
            Err(Failed::Stale(_))
        ));
        assert_eq!(layouts.store.revision(), revision);
        assert!(layouts.sleep_store.contains(view));
        layouts.heard_answer(Answer::Shut(call, Closed::All(vec![false])));
        result.try_recv().unwrap().unwrap();
        assert!(!layouts.sleep_store.contains(view));
        assert!(layouts.kept().unwrap().find(worktree).is_none());
        assert_eq!(layouts.closed_views.len(), 1);
    }

    #[test]
    fn a_closed_terminal_is_recalled_as_it_was_when_its_close_was_asked() {
        let scratch = tempfile::tempdir().unwrap();
        let file = scratch.path().join("lune").join("projects");
        let (core, _told) = mpsc::sync_channel(64);
        let (follower, _woken) = mpsc::sync_channel(1);
        let mut layouts = unkept_layouts(core.clone(), follower);
        layouts.store = projects::store_at(Ok(file), core);
        let home = Dir::parse("/w").unwrap();
        let made = layouts.store.change(Change::AddProject {
            spot: Spot::in_folder(home.clone(), None),
            name: None,
        });
        let Ok(Some(Made::Project(project))) = made else {
            panic!("a folder is made a project");
        };
        let projects = layouts.kept().unwrap();
        let worktree = projects.project_of(project).unwrap().worktrees().next();
        let worktree = worktree.expect("a folder project holds its folder").id();
        let terminal = layouts.store.fresh_terminal().unwrap();
        let view = terminal.view();
        let (placed, _) = placement(
            layouts.layout(worktree).unwrap(),
            None,
            BesideLaid::Largest,
            view,
            UNSHOWN_SIZE,
        )
        .unwrap();
        layouts
            .changed(Change::Open {
                worktree,
                view: View::Terminal(Terminal::new(terminal, home.clone(), Runs::Shell)),
                placed,
                size: UNSHOWN_SIZE,
            })
            .unwrap();
        let key = TerminalKey {
            id: 1.try_into().unwrap(),
            made: OwnMade::from_nanos(5),
        };
        layouts.made(terminal, key, Instant::now(), None, None);
        let mut moved = running(None, Some(Doing::Ready));
        moved.cwd = Some(Cwd::parse("/w/moved").unwrap());
        layouts.listed.insert(key, moved);

        let recalled = layouts.recalled(view, Recall::Kept).unwrap();
        layouts.known.clear();
        layouts.listed.clear();
        let closing = ViewClosing {
            view,
            terminal,
            recalled,
        };
        layouts.closed_view(closing, Ok(true)).unwrap();

        assert!(
            layouts.layout(worktree).unwrap().is_empty(),
            "the closed view left its layout"
        );
        let Some(ClosedView {
            kind: ClosedKind::Terminal(closed),
            ..
        }) = layouts.closed_views.back()
        else {
            panic!("the closed terminal is kept to revive");
        };
        assert_eq!(
            closed.folder.as_str(),
            "/w/moved",
            "a terminal emptied out of lune-mux before its close was answered is \
             recalled in the folder it was listed in"
        );
    }

    #[test]
    fn size_hold_rejects_departed_caller_and_settle_reaps_closed_hold_stream() {
        let scratch = tempfile::tempdir().unwrap();
        let file = scratch.path().join("lune").join("projects");
        let (core, told) = mpsc::sync_channel(64);
        let (follower, _woken) = mpsc::sync_channel(1);
        let mut layouts = unkept_layouts(core.clone(), follower);
        layouts.store = projects::store_at(Ok(file), core);
        let home = Dir::parse("/w").unwrap();
        let made = layouts.store.change(Change::AddProject {
            spot: Spot::in_folder(home.clone(), None),
            name: None,
        });
        let Ok(Some(Made::Project(project))) = made else {
            panic!("a folder is made a project");
        };
        let worktree = layouts
            .kept()
            .unwrap()
            .project_of(project)
            .unwrap()
            .worktrees()
            .next()
            .unwrap()
            .id();
        let terminal = layouts.store.fresh_terminal().unwrap();
        let view = terminal.view();
        let (placed, _) = placement(
            layouts.layout(worktree).unwrap(),
            None,
            BesideLaid::Largest,
            view,
            UNSHOWN_SIZE,
        )
        .unwrap();
        layouts
            .changed(Change::Open {
                worktree,
                view: View::Terminal(Terminal::new(terminal, home, Runs::Shell)),
                placed,
                size: UNSHOWN_SIZE,
            })
            .unwrap();
        let key = TerminalKey {
            id: 1.try_into().unwrap(),
            made: OwnMade::from_nanos(5),
        };
        layouts.made(terminal, key, Instant::now(), None, None);
        layouts.known.get_mut(&terminal).unwrap().settled = Some(UNSHOWN_SIZE);

        let phone_size = Size::of(40, 20).unwrap();

        let (closed_out, closed_rx) = answers::channel(HOLD_ANSWERS_MAX);
        drop(closed_rx);
        let cancelled = layouts.hold_size(key, phone_size, closed_out).unwrap_err();
        assert_eq!(cancelled, HoldRefused::HolderLeft);
        assert_eq!(layouts.active_size_holds(), 0);

        let (out1, mut rx1) = answers::channel(HOLD_ANSWERS_MAX);
        let first_id = layouts.hold_size(key, phone_size, out1).unwrap();
        assert!(matches!(
            rx1.try_recv(),
            Ok(Ok(api::HoldSizeResponse {
                event: Some(api::hold_size_response::Event::Held(())),
            }))
        ));
        let (closed_out2, closed_rx2) = answers::channel(HOLD_ANSWERS_MAX);
        drop(closed_rx2);
        let cancelled2 = layouts.hold_size(key, phone_size, closed_out2).unwrap_err();
        assert_eq!(cancelled2, HoldRefused::HolderLeft);
        assert_eq!(layouts.known[&terminal].phone_hold().unwrap().id, first_id);

        let (out3, _rx3) = answers::channel(HOLD_ANSWERS_MAX);
        let (answer_tx, answer_rx) = oneshot::channel();
        drop(answer_rx);
        layouts.heard(Command::HoldSize {
            terminal: key,
            size: Size::of(50, 22).unwrap(),
            out: out3,
            answer: answer_tx,
        });
        assert_eq!(
            layouts.active_size_holds(),
            0,
            "a cancelled HoldSize command releases its hold immediately"
        );
        assert!(matches!(
            layouts.known[&terminal].sizing,
            TerminalSizing::Restoring(size) if size == UNSHOWN_SIZE
        ));

        let (out4, rx4) = answers::channel(HOLD_ANSWERS_MAX);
        let _ = layouts.hold_size(key, phone_size, out4).unwrap();
        assert!(layouts.known[&terminal].phone_hold().is_some());
        drop(rx4);
        layouts.settle();
        assert_eq!(
            layouts.active_size_holds(),
            0,
            "settle reaps a hold whose response channel closed"
        );
        assert!(
            matches!(
                layouts.known[&terminal].sizing,
                TerminalSizing::Restoring(size) if size == UNSHOWN_SIZE
            ),
            "restore stays pending until lune-mux confirms the restored size"
        );
        layouts.known.get_mut(&terminal).unwrap().settled = None;
        layouts.settle();
        assert_eq!(
            layouts.known[&terminal].settled,
            Some(UNSHOWN_SIZE),
            "a failed restore retries on the next settle"
        );
        let mut confirmed = running(None, Some(Doing::Ready));
        confirmed.tag = tag(view);
        confirmed.size = Some(UNSHOWN_SIZE);
        drop(told);
        layouts.heard_listed(TerminalsListed {
            terminals: BTreeMap::from([(key, confirmed)]),
            scope: ListingScope::Whole { watermark: None },
            since: Instant::now(),
        });
        assert!(
            matches!(layouts.known[&terminal].sizing, TerminalSizing::Desktop),
            "confirming the restored size in lune-mux returns the terminal to Desktop sizing"
        );

        let (out5, mut rx5) = answers::channel(HOLD_ANSWERS_MAX);
        let _ = layouts.hold_size(key, phone_size, out5).unwrap();
        assert!(matches!(
            rx5.try_recv(),
            Ok(Ok(api::HoldSizeResponse {
                event: Some(api::hold_size_response::Event::Held(())),
            }))
        ));
        let (client_out, _client_rx) = answers::channel(ANSWERS_MAX);
        let _ = layouts
            .came(Arrival {
                worktree,
                size: UNSHOWN_SIZE,
                runs_in: Some(key),
                machine: None,
                again: false,
                asked_number: None,
                out: client_out,
            })
            .unwrap();
        layouts.settle();
        assert!(
            matches!(
                rx5.try_recv(),
                Ok(Ok(api::HoldSizeResponse {
                    event: Some(api::hold_size_response::Event::TakenBack(())),
                }))
            ),
            "a desktop client running inside the terminal takes back an active hold"
        );
        let (out6, _rx6) = answers::channel(HOLD_ANSWERS_MAX);
        let pinned = layouts.hold_size(key, phone_size, out6).unwrap_err();
        assert_eq!(pinned, HoldRefused::RunsInTerminal);
    }

    #[test]
    fn heard_listed_during_in_flight_sleep_and_concurrent_wake_preserves_view() {
        let scratch = tempfile::tempdir().unwrap();
        let file = scratch.path().join("lune").join("projects");
        let work_dir = scratch.path().join("work");
        std::fs::create_dir_all(&work_dir).unwrap();
        let home = Dir::parse(work_dir.to_str().unwrap()).unwrap();
        let (core, told) = mpsc::sync_channel(64);
        let (follower, _woken) = mpsc::sync_channel(1);
        let mut layouts = unkept_layouts(core.clone(), follower);
        let (dry_calls, _keep_calls) = Calls::dry();
        layouts.calls = dry_calls;
        layouts.store = projects::store_at(Ok(file), core);
        layouts.sleep_store = SleepStore::in_memory();
        let made = layouts.store.change(Change::AddProject {
            spot: Spot::in_folder(home.clone(), None),
            name: None,
        });
        let Ok(Some(Made::Project(project))) = made else {
            panic!("a folder is made a project");
        };
        let worktree = layouts
            .kept()
            .unwrap()
            .project_of(project)
            .unwrap()
            .worktrees()
            .next()
            .unwrap()
            .id();
        let terminal = layouts.store.fresh_terminal().unwrap();
        let view = terminal.view();
        let (placed, _) = placement(
            layouts.layout(worktree).unwrap(),
            None,
            BesideLaid::Largest,
            view,
            UNSHOWN_SIZE,
        )
        .unwrap();
        layouts
            .changed(Change::Open {
                worktree,
                view: View::Terminal(Terminal::new(terminal, home, Runs::Shell)),
                placed,
                size: UNSHOWN_SIZE,
            })
            .unwrap();

        let key = TerminalKey {
            id: NonZeroU32::new(7).unwrap(),
            made: OwnMade::from_nanos(1),
        };
        let mut listed_term = running(None, Some(Doing::Ready));
        listed_term.tag = tag(view);
        let asleep = Asleep {
            harness: Harness::ClaudeCode,
            topic: None,
            since: ReportedAt::from_parts(1_700_000_000, 0).unwrap(),
        };

        drop(told);
        let sleep_call = layouts.calls.sleep(key).unwrap();
        layouts.awaiting.sleeping.insert(
            sleep_call,
            PuttingToSleep {
                terminal,
                key,
                asleep: asleep.clone(),
                then: AfterSleep::StayAsleep,
                asks_left: 0,
            },
        );
        layouts.heard_listed(TerminalsListed {
            terminals: BTreeMap::from([(key, listed_term.clone())]),
            scope: ListingScope::Whole { watermark: None },
            since: Instant::now(),
        });
        assert!(
            !layouts.known.contains_key(&terminal),
            "in-flight sleeping terminal must not be re-adopted into known"
        );
        assert!(
            !layouts.sleep_store.contains(view),
            "sleep record is not committed until lune-mux confirms stop"
        );
        layouts.wake_terminal(terminal).unwrap();
        assert_eq!(
            layouts.awaiting.sleeping.get(&sleep_call).unwrap().then,
            AfterSleep::WakeNow
        );
        layouts.heard_listed(TerminalsListed {
            terminals: BTreeMap::from([(key, listed_term.clone())]),
            scope: ListingScope::Whole { watermark: None },
            since: Instant::now(),
        });
        layouts.heard_listed(TerminalsListed {
            terminals: BTreeMap::new(),
            scope: ListingScope::Whole { watermark: None },
            since: Instant::now(),
        });
        assert!(
            layouts.kept().unwrap().holding_terminal(view).is_some(),
            "waking during in-flight sleep must not delete the view from projects"
        );
        let putting = layouts.awaiting.sleeping.remove(&sleep_call).unwrap();
        layouts.slept_terminal(putting, Ok(()));
        assert!(
            !layouts.sleep_store.contains(view),
            "WakeNow must not leave the view sleeping"
        );
        assert!(
            layouts.awaiting.makes(terminal) || layouts.restore_round.contains(&terminal),
            "WakeNow must schedule immediate remake once lune-mux stops the old PTY"
        );

        layouts.awaiting.making.clear();
        layouts.restore_round.clear();
        layouts.sleep_store.insert(view, asleep).unwrap();
        let live = TerminalKey {
            made: OwnMade::from_nanos(2),
            ..key
        };
        layouts.heard_listed(TerminalsListed {
            terminals: BTreeMap::from([(live, listed_term)]),
            scope: ListingScope::Whole { watermark: None },
            since: Instant::now(),
        });
        assert!(layouts.known.contains_key(&terminal));
        assert!(
            !layouts.sleep_store.contains(view),
            "reconciling a live PTY clears the stale sleep record so known and sleep_store stay disjoint"
        );
        layouts.tell_core();
    }

    #[test]
    fn a_sleep_lune_mux_may_still_carry_out_is_asked_for_again_until_it_is_known() {
        let scratch = tempfile::tempdir().unwrap();
        let (mut layouts, _, view) = sleeping_worktree(scratch.path());
        let (dry_calls, _keep_calls) = Calls::dry();
        layouts.calls = dry_calls;
        let projects = layouts.kept().unwrap();
        let terminal = projects.holding_terminal(view).unwrap().1.id();
        let asleep = layouts.sleep_store.get(view).unwrap().clone();
        layouts.sleep_store.remove(view).unwrap();
        let key = TerminalKey {
            id: NonZeroU32::new(7).unwrap(),
            made: OwnMade::from_nanos(1),
        };
        let putting = |asks_left| PuttingToSleep {
            terminal,
            key,
            asleep: asleep.clone(),
            then: AfterSleep::StayAsleep,
            asks_left,
        };
        let in_doubt = || Slept::InDoubt("no answer in 1.5s".to_owned());

        layouts.heard_slept(putting(2), in_doubt());
        assert_eq!(layouts.calls.out(), 1, "lune-mux is asked again");
        let (_, again) = layouts.awaiting.sleeping.pop_first().unwrap();
        assert_eq!((again.terminal, again.key), (terminal, key));
        assert_eq!(again.asks_left, 1);
        assert!(!layouts.sleep_store.contains(view));

        layouts.heard_slept(again, in_doubt());
        let (_, last) = layouts.awaiting.sleeping.pop_first().unwrap();
        assert_eq!(last.asks_left, 0);
        layouts.heard_slept(last, in_doubt());
        assert_eq!(layouts.calls.out(), 2, "lune-mux is not asked forever");
        assert!(layouts.awaiting.sleeping.is_empty());
        assert!(!layouts.sleep_store.contains(view));

        layouts.heard_slept(putting(2), Slept::Refused("not now".to_owned()));
        assert_eq!(layouts.calls.out(), 2, "a refusal is not asked again");
        assert!(!layouts.sleep_store.contains(view));

        layouts.heard_slept(putting(1), Slept::Stopped);
        assert!(layouts.sleep_store.contains(view));
    }

    #[test]
    fn a_listing_from_before_a_sleep_neither_wakes_nor_closes_the_sleeping_view() {
        let scratch = tempfile::tempdir().unwrap();
        let (mut layouts, _, view) = sleeping_worktree(scratch.path());
        let (dry_calls, _keep_calls) = Calls::dry();
        layouts.calls = dry_calls;
        let terminal = layouts
            .kept()
            .unwrap()
            .holding_terminal(view)
            .unwrap()
            .1
            .id();
        let asleep = layouts.sleep_store.get(view).unwrap().clone();
        layouts.sleep_store.remove(view).unwrap();
        let key_made = |made| TerminalKey {
            id: NonZeroU32::new(7).unwrap(),
            made: OwnMade::from_nanos(made),
        };
        let listing = |keys: &[TerminalKey]| {
            let mut listed = running(None, Some(Doing::Ready));
            listed.tag = tag(view);
            TerminalsListed {
                terminals: keys.iter().map(|key| (*key, listed.clone())).collect(),
                scope: ListingScope::Whole { watermark: None },
                since: Instant::now(),
            }
        };
        let (slept, woken) = (key_made(1), key_made(2));
        let putting = PuttingToSleep {
            terminal,
            key: slept,
            asleep,
            then: AfterSleep::StayAsleep,
            asks_left: 0,
        };

        layouts.heard_listed(listing(&[slept]));
        layouts.remove_known(terminal);
        layouts.slept_terminal(putting, Ok(()));
        assert!(layouts.sleep_store.contains(view));
        layouts.heard_listed(listing(&[slept]));
        assert!(
            layouts.sleep_store.contains(view),
            "a listing from before the terminal stopped leaves its view asleep"
        );
        assert!(!layouts.known.contains_key(&terminal));
        assert!(layouts.listed.is_empty());

        layouts.heard_listed(listing(&[slept, woken]));
        assert!(!layouts.sleep_store.contains(view));
        assert_eq!(
            layouts.known[&terminal].key, woken,
            "a terminal made after the sleep is the view's, beside the one that stopped"
        );

        layouts.heard_listed(listing(&[woken]));
        assert!(
            layouts.slept.is_empty(),
            "a whole listing without the stopped terminal ends the wait for it"
        );
        assert!(layouts.kept().unwrap().holding_terminal(view).is_some());
    }

    #[test]
    fn wake_triggers_on_close_stranded_go_and_tiled_focus() {
        let scratch = tempfile::tempdir().unwrap();
        let file = scratch.path().join("lune").join("projects");
        let work_dir = scratch.path().join("work");
        std::fs::create_dir_all(&work_dir).unwrap();
        let home = Dir::parse(work_dir.to_str().unwrap()).unwrap();
        let (core, _told) = mpsc::sync_channel(64);
        let (follower, _woken) = mpsc::sync_channel(1);
        let mut layouts = unkept_layouts(core.clone(), follower);
        let (dry_calls, _keep_calls) = Calls::dry();
        layouts.calls = dry_calls;
        layouts.store = projects::store_at(Ok(file), core);
        layouts.sleep_store = SleepStore::in_memory();
        let made = layouts.store.change(Change::AddProject {
            spot: Spot::in_folder(home.clone(), None),
            name: None,
        });
        let Ok(Some(Made::Project(project))) = made else {
            panic!("a folder is made a project");
        };
        let worktree = layouts
            .kept()
            .unwrap()
            .project_of(project)
            .unwrap()
            .worktrees()
            .next()
            .unwrap()
            .id();
        let first = layouts.store.fresh_terminal().unwrap();
        let second = layouts.store.fresh_terminal().unwrap();
        let (placed_first, _) = placement(
            layouts.layout(worktree).unwrap(),
            None,
            BesideLaid::Largest,
            first.view(),
            UNSHOWN_SIZE,
        )
        .unwrap();
        layouts
            .changed(Change::Open {
                worktree,
                view: View::Terminal(Terminal::new(first, home.clone(), Runs::Shell)),
                placed: placed_first,
                size: UNSHOWN_SIZE,
            })
            .unwrap();
        let (placed_second, _) = placement(
            layouts.layout(worktree).unwrap(),
            Some(first.view()),
            BesideLaid::Focused,
            second.view(),
            UNSHOWN_SIZE,
        )
        .unwrap();
        layouts
            .changed(Change::Open {
                worktree,
                view: View::Terminal(Terminal::new(second, home, Runs::Shell)),
                placed: placed_second,
                size: UNSHOWN_SIZE,
            })
            .unwrap();
        layouts
            .changed(Change::Arrange {
                worktree,
                arranged: Arranged::Panes,
            })
            .unwrap();

        let (out, _rx) = answers::channel(8);
        let client = layouts
            .came(Arrival {
                worktree,
                size: UNSHOWN_SIZE,
                runs_in: None,
                machine: None,
                again: false,
                asked_number: None,
                out,
            })
            .unwrap();

        let asleep = Asleep {
            harness: Harness::ClaudeCode,
            topic: None,
            since: ReportedAt::from_parts(1_700_000_000, 0).unwrap(),
        };
        layouts
            .sleep_store
            .insert(first.view(), asleep.clone())
            .unwrap();

        layouts.focus(client, second.view()).unwrap();
        assert!(
            layouts.sleep_store.contains(first.view()),
            "focusing a sibling pane in a tiled layout must not wake a sleeping pane"
        );
        assert!(!layouts.awaiting.makes(first));

        layouts
            .closed_as(second.view(), Recalled::Forgotten)
            .unwrap();
        assert!(
            !layouts.sleep_store.contains(first.view()),
            "closing the focused pane must wake the sleeping heir that receives focus"
        );
        assert!(layouts.awaiting.makes(first) || layouts.restore_round.contains(&first));

        layouts.awaiting.making.clear();
        layouts.restore_round.clear();
        layouts.sleep_store.insert(first.view(), asleep).unwrap();
        layouts.client(client).place = ClientPlace::Stranded { left: worktree };
        layouts.asked_stranded(client, None, Ok(Asked::Go(worktree)));
        assert!(
            !layouts.sleep_store.contains(first.view()),
            "stranded client navigating to a worktree must wake visible sleeping views"
        );
        assert!(layouts.awaiting.makes(first) || layouts.restore_round.contains(&first));
    }

    #[test]
    fn terminals_reordered_into_a_tab_a_client_shows_wake() {
        let scratch = tempfile::tempdir().unwrap();
        let file = scratch.path().join("lune").join("projects");
        let work_dir = scratch.path().join("work");
        std::fs::create_dir_all(&work_dir).unwrap();
        let home = Dir::parse(work_dir.to_str().unwrap()).unwrap();
        let (core, _told) = mpsc::sync_channel(64);
        let (follower, _woken) = mpsc::sync_channel(1);
        let mut layouts = unkept_layouts(core.clone(), follower);
        let (dry_calls, _keep_calls) = Calls::dry();
        layouts.calls = dry_calls;
        layouts.store = projects::store_at(Ok(file), core);
        layouts.sleep_store = SleepStore::in_memory();
        let made = layouts.store.change(Change::AddProject {
            spot: Spot::in_folder(home.clone(), None),
            name: None,
        });
        let Ok(Some(Made::Project(project))) = made else {
            panic!("a folder is made a project");
        };
        let worktree = layouts
            .kept()
            .unwrap()
            .project_of(project)
            .unwrap()
            .worktrees()
            .next()
            .unwrap()
            .id();
        let [first, second, third] = [(); 3].map(|()| layouts.store.fresh_terminal().unwrap());
        for (terminal, beside) in [
            (first, BesideLaid::Largest),
            (second, BesideLaid::Focused),
            (third, BesideLaid::Tab),
        ] {
            let layout = layouts.layout(worktree).unwrap();
            let focus = layout.last_focus();
            let (placed, _) =
                placement(layout, focus, beside, terminal.view(), UNSHOWN_SIZE).unwrap();
            let view = View::Terminal(Terminal::new(terminal, home.clone(), Runs::Shell));
            layouts
                .changed(Change::Open {
                    worktree,
                    view,
                    placed,
                    size: UNSHOWN_SIZE,
                })
                .unwrap();
        }
        let (out, _rx) = answers::channel(8);
        let client = layouts
            .came(Arrival {
                worktree,
                size: UNSHOWN_SIZE,
                runs_in: None,
                machine: None,
                again: false,
                asked_number: None,
                out,
            })
            .unwrap();
        layouts.focus(client, second.view()).unwrap();
        layouts.awaiting.making.clear();
        layouts.restore_round.clear();
        let asleep = Asleep {
            harness: Harness::ClaudeCode,
            topic: None,
            since: ReportedAt::from_parts(1_700_000_000, 0).unwrap(),
        };
        layouts.sleep_store.insert(third.view(), asleep).unwrap();

        let [first, second, third_view] = [first, second, third].map(TerminalViewId::view);
        let reorder = Change::ReorderTerminals {
            worktree,
            seen: vec![first, second, third_view],
            terminals: vec![third_view, second, first],
        };
        assert!(layouts.changed_opening(reorder).is_ok());
        assert_eq!(
            layouts.clients[&client].showing(),
            Some((worktree, Some(second)))
        );
        assert!(
            !layouts.sleep_store.contains(third_view)
                && (layouts.awaiting.makes(third) || layouts.restore_round.contains(&third)),
            "a terminal reordered into the tab a client shows wakes"
        );
    }

    #[test]
    fn a_tab_shown_anew_wakes_its_panes_and_a_fill_stays_in_its_tab() {
        let scratch = tempfile::tempdir().unwrap();
        let file = scratch.path().join("lune").join("projects");
        let work_dir = scratch.path().join("work");
        std::fs::create_dir_all(&work_dir).unwrap();
        let home = Dir::parse(work_dir.to_str().unwrap()).unwrap();
        let (core, _told) = mpsc::sync_channel(64);
        let (follower, _woken) = mpsc::sync_channel(1);
        let mut layouts = unkept_layouts(core.clone(), follower);
        let (dry_calls, _keep_calls) = Calls::dry();
        layouts.calls = dry_calls;
        layouts.store = projects::store_at(Ok(file), core);
        layouts.sleep_store = SleepStore::in_memory();
        let made = layouts.store.change(Change::AddProject {
            spot: Spot::in_folder(home.clone(), None),
            name: None,
        });
        let Ok(Some(Made::Project(project))) = made else {
            panic!("a folder is made a project");
        };
        let worktree = layouts
            .kept()
            .unwrap()
            .project_of(project)
            .unwrap()
            .worktrees()
            .next()
            .unwrap()
            .id();
        let [first, second, third] = [(); 3].map(|()| layouts.store.fresh_terminal().unwrap());
        for (terminal, beside) in [
            (first, BesideLaid::Largest),
            (second, BesideLaid::Focused),
            (third, BesideLaid::Tab),
        ] {
            let layout = layouts.layout(worktree).unwrap();
            let focus = layout.last_focus();
            let (placed, _) =
                placement(layout, focus, beside, terminal.view(), UNSHOWN_SIZE).unwrap();
            let view = View::Terminal(Terminal::new(terminal, home.clone(), Runs::Shell));
            layouts
                .changed(Change::Open {
                    worktree,
                    view,
                    placed,
                    size: UNSHOWN_SIZE,
                })
                .unwrap();
        }
        let tabs = layouts.layout(worktree).unwrap().tabs().len();
        assert_eq!(tabs, 2, "a split tab and a tab of its own");

        let (out, _rx) = answers::channel(8);
        let client = layouts
            .came(Arrival {
                worktree,
                size: UNSHOWN_SIZE,
                runs_in: None,
                machine: None,
                again: false,
                asked_number: None,
                out,
            })
            .unwrap();
        assert_eq!(
            layouts.clients[&client].showing(),
            Some((worktree, Some(third.view())))
        );
        let asleep = Asleep {
            harness: Harness::ClaudeCode,
            topic: None,
            since: ReportedAt::from_parts(1_700_000_000, 0).unwrap(),
        };
        let sleeps = |layouts: &mut Layouts| {
            layouts.awaiting.making.clear();
            layouts.restore_round.clear();
            layouts
                .sleep_store
                .insert(first.view(), asleep.clone())
                .unwrap();
        };
        let woken = |layouts: &Layouts| {
            !layouts.sleep_store.contains(first.view())
                && (layouts.awaiting.makes(first) || layouts.restore_round.contains(&first))
        };

        sleeps(&mut layouts);
        layouts.focus(client, second.view()).unwrap();
        assert!(
            woken(&layouts),
            "a step to another tab wakes the panes beside the one it focuses"
        );

        layouts.focus(client, third.view()).unwrap();
        sleeps(&mut layouts);
        layouts
            .closed_as(third.view(), Recalled::Forgotten)
            .unwrap();
        assert_eq!(
            layouts.clients[&client].showing(),
            Some((worktree, Some(second.view())))
        );
        assert!(
            woken(&layouts),
            "a tab closed with its last view wakes the panes of the tab shown in its place"
        );

        let fourth = layouts.store.fresh_terminal().unwrap();
        let view = View::Terminal(Terminal::new(fourth, home, Runs::Shell));
        layouts
            .changed(Change::Open {
                worktree,
                view,
                placed: Placed::Tab,
                size: UNSHOWN_SIZE,
            })
            .unwrap();
        let (out, _rx) = answers::channel(8);
        let other = layouts
            .came(Arrival {
                worktree,
                size: UNSHOWN_SIZE,
                runs_in: None,
                machine: None,
                again: false,
                asked_number: None,
                out,
            })
            .unwrap();
        layouts.focus(other, fourth.view()).unwrap();
        layouts.focus(client, second.view()).unwrap();
        layouts.asked(client, Asked::Fullscreen).unwrap();
        layouts.settle();
        let focus_of = |layouts: &Layouts, client| layouts.clients[&client].showing();
        assert_eq!(
            focus_of(&layouts, client),
            Some((worktree, Some(second.view())))
        );
        assert_eq!(
            focus_of(&layouts, other),
            Some((worktree, Some(fourth.view()))),
            "a view filling its tab leaves a client on another tab where it is"
        );
    }

    #[test]
    fn remade_saved_and_revive_entry_refuse_without_mutating_state_when_calls_are_full() {
        let scratch = tempfile::tempdir().unwrap();
        let home_dir = scratch.path().join("home");
        std::fs::create_dir_all(&home_dir).unwrap();
        let home_canon = std::fs::canonicalize(&home_dir).unwrap();
        let home = Dir::parse(home_canon.to_str().unwrap()).unwrap();
        let session = home_canon.join("s.vim");
        std::fs::write(&session, "s").unwrap();

        let (core, _told) = mpsc::sync_channel(16);
        let (follower, _woken) = mpsc::sync_channel(1);
        let mut layouts = unkept_layouts(core.clone(), follower);
        let (dry_calls, _hold) = Calls::dry();
        layouts.calls = dry_calls;
        layouts.store = projects::store_at(Ok(scratch.path().join("projects")), core);
        layouts.resume_store = ResumeStore::in_memory();
        layouts.resume_config = resume_config::parse_config_toml(
            &format!(
                "[resume.trust.nvim]\ncommand = [\"nvim\", \"-S\", {{ under = {:?} }}]\n",
                home.as_str()
            ),
            None,
            Some(&home_canon),
        );

        let made = layouts.store.change(Change::AddProject {
            spot: Spot::in_folder(home.clone(), None),
            name: None,
        });
        let Ok(Some(Made::Project(project))) = made else {
            panic!("a folder is made a project");
        };
        let worktree = layouts
            .kept()
            .unwrap()
            .project_of(project)
            .unwrap()
            .worktrees()
            .next()
            .unwrap()
            .id();
        let terminal = layouts.store.fresh_terminal().unwrap();

        let uid = rustix::process::getuid().as_raw();
        let record = OwnedResumeRecord::try_for_current_user(ResumeRecord::new(
            lune_protocol::program_resume::ProcessPid::new(42).unwrap(),
            lune_protocol::program_resume::ProcStart::parse("100".to_owned()).unwrap(),
            uid,
            lune_protocol::program_resume::ProcessName::from_os("nvim"),
            None,
            None,
            lune_protocol::program_resume::ProcessPlacement::ShellHosted,
            ResumeArgv::parse(vec![
                "nvim".to_owned(),
                "-S".to_owned(),
                session.to_str().unwrap().to_owned(),
            ])
            .unwrap(),
            Some(ResumeCwdSource::Explicit(
                lune_protocol::program_resume::ResumeCwd::parse(home.as_str()).unwrap(),
            )),
            ReportedAt::from_parts(1_700_000_000, 0).unwrap(),
        ))
        .unwrap();
        layouts
            .resume_store
            .upsert(terminal.view(), RecordSource::Osc7577, record.clone())
            .unwrap();

        for _ in 0..calls::CALLS_MAX {
            assert!(layouts.calls.tags().is_some());
        }
        assert!(!layouts.calls.room());

        let stored = layouts.resume_store.get(terminal.view()).unwrap().clone();
        let err = layouts
            .remade_saved(terminal, &home, false, &Runs::Shell, UNSHOWN_SIZE, &stored)
            .err()
            .expect("full calls queue must refuse remade_saved");
        assert_eq!(err, calls::UNCALLED);
        assert_eq!(
            layouts.resume_store.get(terminal.view()).unwrap().attempt,
            ResumeAttempt::Pending,
            "refused remade_saved must not burn Pending into Tried"
        );

        let prepared = PreparedRevive {
            target: PreparedTarget::ExistingEmpty {
                worktree,
                size: UNSHOWN_SIZE,
            },
            kind: PreparedKind::Terminal(Box::new(PreparedTerminal {
                spawn_folder: home,
                changed_folder: false,
                runs: Runs::Shell,
                name: None,
                resume: Some(PendingResume {
                    source: RecordSource::Osc7577,
                    record,
                }),
            })),
        };
        let revive_err = layouts.revive_entry(prepared);
        assert!(
            matches!(
                revive_err,
                Err(ReviveFailure::Requeue(Failed::Refused(ref why))) if why == calls::UNCALLED
            ),
            "full calls queue must requeue revive_entry without mutating projects"
        );
        assert_eq!(layouts.resume_store.all().unwrap().len(), 1);
        assert!(
            layouts
                .kept()
                .unwrap()
                .find(worktree)
                .unwrap()
                .1
                .layout()
                .is_empty()
        );
    }

    #[test]
    fn decide_saved_resume_separates_invalid_dir_from_dir_gone_and_normalizes_trailing_slash() {
        let scratch = tempfile::tempdir().unwrap();
        let work_dir = scratch.path().join("work");
        std::fs::create_dir_all(&work_dir).unwrap();
        let work_canon = std::fs::canonicalize(&work_dir).unwrap();
        let work = Dir::parse(work_canon.to_str().unwrap()).unwrap();
        let session = work_canon.join("s.vim");
        std::fs::write(&session, "s").unwrap();

        let config = resume_config::parse_config_toml(
            &format!(
                "[resume.trust.nvim]\ncommand = [\"nvim\", \"-S\", {{ under = {:?} }}]\n",
                work.as_str()
            ),
            None,
            Some(&work_canon),
        );
        let shell = Shell::of(std::ffi::OsString::from("/bin/sh")).unwrap();
        let uid = rustix::process::getuid().as_raw();
        let make_stored = |cwd: &str, attempt: ResumeAttempt| StoredResume {
            source: RecordSource::Osc7577,
            record: OwnedResumeRecord::try_for_current_user(ResumeRecord::new(
                lune_protocol::program_resume::ProcessPid::new(42).unwrap(),
                lune_protocol::program_resume::ProcStart::parse("100".to_owned()).unwrap(),
                uid,
                lune_protocol::program_resume::ProcessName::from_os("nvim"),
                None,
                None,
                lune_protocol::program_resume::ProcessPlacement::ShellHosted,
                ResumeArgv::parse(vec![
                    "nvim".to_owned(),
                    "-S".to_owned(),
                    session.to_str().unwrap().to_owned(),
                ])
                .unwrap(),
                Some(ResumeCwdSource::Explicit(
                    lune_protocol::program_resume::ResumeCwd::parse(cwd).unwrap(),
                )),
                ReportedAt::from_parts(1_700_000_000, 0).unwrap(),
            ))
            .unwrap(),
            attempt,
            was_working: false,
        };

        let root_stored = make_stored("/", ResumeAttempt::Pending);
        assert!(matches!(
            decide_saved_resume(&root_stored, &config, &shell, &work),
            SavedChoice::Skip {
                reason: SkipReason::InvalidDir,
                ..
            }
        ));

        let missing_path = format!("{}/missing", work.as_str());
        let missing_stored = make_stored(&missing_path, ResumeAttempt::Pending);
        assert!(matches!(
            decide_saved_resume(&missing_stored, &config, &shell, &work),
            SavedChoice::Skip {
                reason: SkipReason::DirGone,
                ..
            }
        ));

        let trailing_slash = format!("{}/", work.as_str());
        let trailing_stored = make_stored(&trailing_slash, ResumeAttempt::Pending);
        assert!(matches!(
            decide_saved_resume(&trailing_stored, &config, &shell, &work),
            SavedChoice::Resume { cwd, .. } if cwd == work
        ));

        let tried_stored = make_stored(work.as_str(), ResumeAttempt::Tried);
        assert!(matches!(
            decide_saved_resume(&tried_stored, &config, &shell, &work),
            SavedChoice::Skip {
                reason: SkipReason::AlreadyTried,
                ..
            }
        ));
    }

    #[test]
    fn emptied_does_not_report_mux_replaced_while_crashed_buffers_until_flows_attaches() {
        let mut next = 0u64;
        let mut fresh = || {
            next += 1;
            Ok(Id::of(next).unwrap())
        };
        let projects = Projects::default();
        let tid = projects.fresh_terminal(&mut fresh).unwrap();
        let view = tid.view();
        let (core, _core_rx) = mpsc::sync_channel(8);
        let (follower, _follower_rx) = mpsc::sync_channel(1);
        let mut layouts = unkept_layouts(core, follower);
        let key = TerminalKey {
            id: 7.try_into().unwrap(),
            made: OwnMade::from_nanos(1),
        };
        let known = |key| Known {
            key,
            heard: Heard::Seen,
            settled: None,
            remade: None,
            sizing: TerminalSizing::Desktop,
        };
        layouts.known.insert(tid, known(key));
        layouts.heard(Command::Emptied {
            since: Instant::now(),
        });
        assert!(layouts.pending_mux_lost.is_empty());

        layouts.known.insert(tid, known(key));
        layouts.heard(Command::Crashed {
            since: Instant::now(),
        });
        assert_eq!(layouts.pending_mux_lost, BTreeSet::from([view]));

        let (flows_tx, flows_rx) = mpsc::sync_channel(4);
        layouts.heard(Command::AttachFlows(flows_tx));
        assert!(layouts.pending_mux_lost.is_empty());
        assert!(matches!(
            flows_rx.try_recv(),
            Ok(crate::flows::Command::MuxReplaced { lost_views })
                if lost_views == BTreeSet::from([view])
        ));
    }

    #[test]
    fn snapshot_before_mux_restart_does_not_start_agent_wave_early_and_guard_releases_on_drop() {
        let mut next = 0u64;
        let mut fresh = || {
            next += 1;
            Ok(Id::of(next).unwrap())
        };
        let projects = Projects::default();
        let terminal = projects.fresh_terminal(&mut fresh).unwrap();
        let (core, core_rx) = mpsc::sync_channel(8);
        let (follower, _follower_rx) = mpsc::sync_channel(1);
        let mut layouts = unkept_layouts(core, follower);
        drop(core_rx);
        let (tx, mut rx) = oneshot::channel();
        layouts.heard(Command::SnapshotBeforeMuxRestart { answer: tx });
        assert_eq!(rx.try_recv(), Ok(()));
        assert!(layouts.agent_restart_wave.is_none());

        let workers = Arc::new(AtomicUsize::new(1));
        let (cmd_tx, cmd_rx) = mpsc::sync_channel(4);
        let key = TerminalKey {
            id: 3.try_into().unwrap(),
            made: OwnMade::from_nanos(2),
        };
        {
            let _guard = ContinueWorkerGuard {
                workers: Arc::clone(&workers),
                tx: cmd_tx,
                terminal,
                key,
                finished: false,
            };
        }
        assert_eq!(workers.load(Ordering::Acquire), 0);
        assert!(matches!(
            cmd_rx.try_recv(),
            Ok(Command::ContinueFinished {
                terminal: got_terminal,
                key: got_key,
                outcome: Err(crate::answers::ContinueSkip::Failed(_)),
            }) if got_terminal == terminal && got_key == key
        ));
    }

    #[test]
    fn plain_shell_without_agent_handles_shells_without_osc_133() {
        let started_at = Instant::now();
        let before_grace = started_at + Duration::from_secs(1);
        let at_grace = started_at + CONTINUE_SHELL_GRACE;

        assert!(!is_plain_shell_without_agent(
            false, false, false, at_grace, started_at
        ));
        assert!(!is_plain_shell_without_agent(
            true, false, false, at_grace, started_at
        ));
        assert!(!is_plain_shell_without_agent(
            false,
            false,
            true,
            before_grace,
            started_at
        ));
        assert!(is_plain_shell_without_agent(
            false, false, true, at_grace, started_at
        ));
        assert!(is_plain_shell_without_agent(
            true,
            false,
            true,
            before_grace,
            started_at
        ));
        assert!(!is_plain_shell_without_agent(
            false,
            true,
            false,
            before_grace,
            started_at
        ));
        assert!(is_plain_shell_without_agent(
            false, true, false, at_grace, started_at
        ));

        let self_pid = std::process::id();
        let self_agent_pid = crate::process::AgentPid::new(self_pid).unwrap();
        let other_agent_pid = crate::process::AgentPid::new(self_pid.saturating_add(1)).unwrap();
        let bash_front = server::Foreground {
            pid: self_agent_pid,
            argv: vec!["/bin/bash".to_owned(), "-i".to_owned()],
        };
        let agent_front = server::Foreground {
            pid: self_agent_pid,
            argv: vec!["claude".to_owned(), "--resume".to_owned()],
        };
        assert!(!is_shell_alone(self_agent_pid, None, "bash"));
        assert!(!is_shell_alone(self_agent_pid, Some(&agent_front), "bash"));
        assert!(!is_shell_alone(other_agent_pid, Some(&bash_front), "bash"));
    }

    fn decided_status(
        harness: Harness,
        identity: &crate::process::AgentId,
        status: ActiveStatus,
    ) -> crate::statuses::Decided {
        let rung = match harness {
            Harness::ClaudeCode => lune_domain::agent::Rung::Feed,
            Harness::Codex | Harness::Pi | Harness::Antigravity => {
                lune_domain::agent::Rung::Transcript
            }
        };
        let mut statuses = crate::statuses::Statuses::default();
        statuses.record(crate::statuses::Report::new(
            lune_domain::agent::Declared::of(harness, rung),
            identity.clone(),
            crate::statuses::RungUpdate::Active { status, at: None },
        ));
        statuses.decide(identity)
    }

    fn kept_layouts_with_terminals(
        scratch: &Path,
        count: usize,
        home: &Dir,
    ) -> (
        Layouts,
        Vec<(TerminalViewId, TerminalKey)>,
        mpsc::Receiver<Core>,
    ) {
        let file = scratch.join("lune").join("projects");
        let (core, told) = mpsc::sync_channel(128);
        let (follower, _woken) = mpsc::sync_channel(8);
        let mut layouts = unkept_layouts(core.clone(), follower);
        layouts.store = projects::store_at(Ok(file), core);
        layouts.resume_store = ResumeStore::in_memory();
        layouts.sleep_store = SleepStore::in_memory();
        let shell_path = scratch.join("bash");
        fs::write(&shell_path, "").unwrap();
        fs::set_permissions(&shell_path, fs::Permissions::from_mode(0o755)).unwrap();
        layouts.shell = Shell::of(shell_path.into_os_string()).unwrap();
        layouts.resume_config = resume::config::parse_config_toml("", None, Some(scratch));
        let made = layouts.store.change(Change::AddProject {
            spot: Spot::in_folder(home.clone(), None),
            name: None,
        });
        let Ok(Some(Made::Project(project))) = made else {
            panic!("a folder is made a project");
        };
        let worktree = layouts
            .kept()
            .unwrap()
            .project_of(project)
            .unwrap()
            .worktrees()
            .next()
            .unwrap()
            .id();
        let mut terminals = Vec::with_capacity(count);
        for idx in 0..count {
            let terminal = layouts.store.fresh_terminal().unwrap();
            let view = terminal.view();
            let (placed, _) = placement(
                layouts.layout(worktree).unwrap(),
                None,
                BesideLaid::Largest,
                view,
                UNSHOWN_SIZE,
            )
            .unwrap();
            layouts
                .changed(Change::Open {
                    worktree,
                    view: View::Terminal(Terminal::new(terminal, home.clone(), Runs::Shell)),
                    placed,
                    size: UNSHOWN_SIZE,
                })
                .unwrap();
            let key = TerminalKey {
                id: u32::try_from(idx + 1).unwrap().try_into().unwrap(),
                made: OwnMade::from_nanos(5),
            };
            layouts.made(terminal, key, Instant::now(), None, None);
            terminals.push((terminal, key));
        }
        (layouts, terminals, told)
    }

    fn running_with_pids(
        root_pid: u32,
        front_pid: u32,
        front_argv: &[&str],
        cwd: &str,
        resumes: Option<Box<lune_protocol::program_resume::TerminalResumes>>,
    ) -> server::Terminal {
        let mut terminal = listed(Is::Running {
            root: crate::process::AgentPid::new(root_pid).unwrap(),
            front: Some(server::Foreground {
                pid: crate::process::AgentPid::new(front_pid).unwrap(),
                argv: front_argv.iter().map(|part| (*part).to_owned()).collect(),
            }),
            doing: None,
            viewers: 0,
            last_input_at: None,
            statuses: ProgramStatuses::default(),
            resumes,
        });
        terminal.cwd = Some(Cwd::parse(cwd).unwrap());
        terminal
    }

    fn test_agent(
        pid: u32,
        harness: Harness,
        session_id: &str,
        cwd: &str,
        status: ActiveStatus,
        terminal: Option<TerminalKey>,
    ) -> crate::agent::Agent {
        let agent_pid = crate::process::AgentPid::new(pid).unwrap();
        let identity = crate::process::AgentId::new(
            agent_pid,
            crate::process::Start::spelled("100".to_owned()).unwrap(),
        );
        crate::agent::Agent {
            pid: agent_pid,
            harness,
            session_id: Some(Said::new(session_id.to_owned()).unwrap()),
            cwd: Cwd::parse(cwd).unwrap(),
            status: decided_status(harness, &identity, status),
            started_at: Some(SystemTime::UNIX_EPOCH + Duration::from_secs(1_700_000_000)),
            name: None,
            entrypoint: None,
            terminal,
            transcript: None,
        }
    }

    fn osc_resumes(
        pid: u32,
        cwd: &str,
        session_id: &str,
    ) -> Box<lune_protocol::program_resume::TerminalResumes> {
        let uid = rustix::process::getuid().as_raw();
        let record = ResumeRecord::new(
            lune_protocol::program_resume::ProcessPid::new(pid).unwrap(),
            lune_protocol::program_resume::ProcStart::parse("100".to_owned()).unwrap(),
            uid,
            lune_protocol::program_resume::ProcessName::parse("claude".to_owned()).unwrap(),
            None,
            Some(lune_protocol::program_resume::ProcessArgv::bounded(vec![
                "claude".to_owned(),
            ])),
            lune_protocol::program_resume::ProcessPlacement::ShellHosted,
            ResumeArgv::parse(vec![
                "claude".to_owned(),
                "--resume".to_owned(),
                session_id.to_owned(),
            ])
            .unwrap(),
            Some(ResumeCwdSource::Explicit(
                lune_protocol::program_resume::ResumeCwd::parse(cwd).unwrap(),
            )),
            ReportedAt::from_parts(1_700_000_000, 0).unwrap(),
        );
        Box::new(lune_protocol::program_resume::TerminalResumes::new(record, Vec::new()).unwrap())
    }

    #[test]
    fn unified_sweep_matches_ran_stored_resume_and_sleep_observations() {
        let scratch = tempfile::tempdir().unwrap();
        let work_dir = scratch.path().join("work");
        std::fs::create_dir_all(&work_dir).unwrap();
        let home = Dir::parse(work_dir.to_str().unwrap()).unwrap();
        let moved_dir = scratch.path().join("moved");
        std::fs::create_dir_all(&moved_dir).unwrap();
        let (mut layouts, terminals, _told) = kept_layouts_with_terminals(scratch.path(), 3, &home);

        let (t1, k1) = terminals[0];
        let (t2, k2) = terminals[1];
        let (t3, k3) = terminals[2];

        let sid1 = "11111111-1111-1111-1111-111111111111";
        let sid2 = "22222222-2222-2222-2222-222222222222";
        let sid3 = "33333333-3333-3333-3333-333333333333";

        layouts.listed.insert(
            k1,
            running_with_pids(
                1000,
                1001,
                &["claude"],
                moved_dir.to_str().unwrap(),
                Some(osc_resumes(1001, work_dir.to_str().unwrap(), sid1)),
            ),
        );
        layouts.listed.insert(
            k2,
            running_with_pids(
                2000,
                2001,
                &["claude"],
                work_dir.to_str().unwrap(),
                Some(osc_resumes(2001, work_dir.to_str().unwrap(), sid2)),
            ),
        );
        layouts.listed.insert(
            k3,
            running_with_pids(
                3000,
                3000,
                &["bash"],
                work_dir.to_str().unwrap(),
                Some(osc_resumes(3001, work_dir.to_str().unwrap(), sid3)),
            ),
        );

        let agents = vec![
            test_agent(
                1001,
                Harness::ClaudeCode,
                sid1,
                work_dir.to_str().unwrap(),
                ActiveStatus::Working,
                None,
            ),
            test_agent(
                2001,
                Harness::Codex,
                sid2,
                work_dir.to_str().unwrap(),
                ActiveStatus::Idle,
                None,
            ),
            test_agent(
                2002,
                Harness::Codex,
                "22222222-2222-2222-2222-222222222223",
                work_dir.to_str().unwrap(),
                ActiveStatus::Working,
                None,
            ),
            test_agent(
                3001,
                Harness::Codex,
                sid3,
                work_dir.to_str().unwrap(),
                ActiveStatus::Idle,
                None,
            ),
        ];
        let parents = HashMap::from([
            (1001, Some(1000)),
            (1000, Some(1)),
            (2001, Some(2000)),
            (2002, Some(2000)),
            (2000, Some(1)),
            (3001, Some(3000)),
            (3000, Some(1)),
        ]);
        let now = Instant::now();
        let mut index = layouts
            .build_sweep_index_with_parent(&agents, |pid| parents.get(&pid).copied().flatten());
        layouts.read_runs_with_index(&mut index, now);

        let projects = layouts.kept().unwrap();
        let (_, held1) = projects.holding_terminal(t1.view()).unwrap();
        assert_eq!(held1.folder().as_str(), moved_dir.to_str().unwrap());
        assert!(layouts.resume_store.get(t1.view()).unwrap().was_working);
        assert!(!layouts.resume_store.get(t2.view()).unwrap().was_working);
        assert!(!layouts.resume_store.get(t3.view()).unwrap().was_working);

        let facts = SleepFacts {
            agents: agents.clone(),
            topics: BTreeMap::new(),
            flow_views: BTreeSet::new(),
            orchestrator_views: BTreeSet::new(),
        };
        let observations = layouts.sleep_observations(
            &facts,
            &mut index,
            &mut ClaudeSessions::new(
                None,
                Rescans::AfterCooldown,
                transcripts::claude_project_dirs,
            ),
            now,
        );
        assert_eq!(observations.len(), 3);
        let obs1 = observations.iter().find(|obs| obs.terminal == t1).unwrap();
        assert_eq!(obs1.agent_pid.get(), 1001);
        assert_eq!(obs1.status, Some(ActiveStatus::Working));
        assert_eq!(obs1.blocker, None);

        let obs2 = observations.iter().find(|obs| obs.terminal == t2).unwrap();
        assert_eq!(obs2.agent_pid.get(), 2001);
        assert_eq!(obs2.blocker, Some(SleepBlocker::SiblingAgentActive));

        let obs3 = observations.iter().find(|obs| obs.terminal == t3).unwrap();
        assert_eq!(obs3.agent_pid.get(), 3001);
        assert_eq!(obs3.blocker, Some(SleepBlocker::NotForeground));
    }

    #[test]
    fn the_sweep_index_leaves_out_the_agents_of_a_ship_s_log() {
        let scratch = tempfile::tempdir().unwrap();
        let work_dir = scratch.path().join("work");
        std::fs::create_dir_all(&work_dir).unwrap();
        let home = Dir::parse(work_dir.to_str().unwrap()).unwrap();
        let (mut layouts, terminals, _told) = kept_layouts_with_terminals(scratch.path(), 1, &home);
        let (shell, shell_key) = terminals[0];
        let worktree = layouts
            .kept()
            .unwrap()
            .holding_terminal(shell.view())
            .unwrap()
            .0
            .id();
        let log = layouts.store.fresh_terminal().unwrap();
        let (placed, _) = placement(
            layouts.layout(worktree).unwrap(),
            None,
            BesideLaid::Largest,
            log.view(),
            UNSHOWN_SIZE,
        )
        .unwrap();
        layouts
            .changed(Change::Open {
                worktree,
                view: View::Terminal(Terminal::ship_log(log, home)),
                placed,
                size: UNSHOWN_SIZE,
            })
            .unwrap();
        let log_key = TerminalKey {
            id: 2.try_into().unwrap(),
            made: OwnMade::from_nanos(5),
        };
        layouts.made(log, log_key, Instant::now(), None, None);

        let work = work_dir.to_str().unwrap();
        let mut agents = Vec::new();
        for (key, root) in [(shell_key, 1000), (log_key, 2000)] {
            let running = running_with_pids(root, root, &["claude"], work, None);
            layouts.listed.insert(key, running);
            agents.push(test_agent(
                root,
                Harness::ClaudeCode,
                "11111111-1111-1111-1111-111111111111",
                work,
                ActiveStatus::Idle,
                None,
            ));
        }
        let index = layouts.build_sweep_index_with_parent(&agents, |_| None);
        let indexed: Vec<TerminalViewId> = index
            .live_terminals()
            .iter()
            .map(|live| live.terminal)
            .collect();
        assert_eq!(indexed, [shell]);
        assert_eq!(index.agents_for(shell).len(), 1);
        assert_eq!(index.agents_for(log).len(), 0);
    }

    #[test]
    fn idle_claude_negative_transcript_scan_throttles_and_detects_new_transcript() {
        let scratch = tempfile::tempdir().unwrap();
        let work_dir = scratch.path().join("work");
        let projects_dir = scratch.path().join("claude").join("projects");
        let other_proj = projects_dir.join("other-project");
        std::fs::create_dir_all(&work_dir).unwrap();
        std::fs::create_dir_all(&other_proj).unwrap();
        let home = Dir::parse(work_dir.to_str().unwrap()).unwrap();
        let (mut layouts, terminals, _told) = kept_layouts_with_terminals(scratch.path(), 3, &home);

        let (t1, k1) = terminals[0];
        let (t2, k2) = terminals[1];
        let (t3, k3) = terminals[2];
        layouts.listed.insert(
            k1,
            running_with_pids(1000, 1001, &["claude"], work_dir.to_str().unwrap(), None),
        );
        layouts.listed.insert(
            k2,
            running_with_pids(2000, 2001, &["claude"], work_dir.to_str().unwrap(), None),
        );
        layouts.listed.insert(
            k3,
            running_with_pids(3000, 3001, &["claude"], work_dir.to_str().unwrap(), None),
        );

        let sid1 = "11111111-1111-1111-1111-111111111111";
        let sid2 = "22222222-2222-2222-2222-222222222222";
        let sid3 = "33333333-3333-3333-3333-333333333333";
        let agents = vec![
            test_agent(
                1001,
                Harness::ClaudeCode,
                sid1,
                work_dir.to_str().unwrap(),
                ActiveStatus::Idle,
                Some(k1),
            ),
            test_agent(
                2001,
                Harness::ClaudeCode,
                sid2,
                work_dir.to_str().unwrap(),
                ActiveStatus::Idle,
                Some(k2),
            ),
            test_agent(
                3001,
                Harness::ClaudeCode,
                sid3,
                work_dir.to_str().unwrap(),
                ActiveStatus::Idle,
                Some(k3),
            ),
        ];
        let parents = HashMap::from([(1001, Some(1000)), (2001, Some(2000)), (3001, Some(3000))]);
        let facts = SleepFacts {
            agents: agents.clone(),
            topics: BTreeMap::new(),
            flow_views: BTreeSet::new(),
            orchestrator_views: BTreeSet::new(),
        };
        let mut scans = 0usize;
        let t0 = Instant::now();

        let mut index = layouts
            .build_sweep_index_with_parent(&agents, |pid| parents.get(&pid).copied().flatten());
        let obs = layouts.sleep_observations(
            &facts,
            &mut index,
            &mut ClaudeSessions::new(
                Some(projects_dir.as_path()),
                Rescans::AfterCooldown,
                |dir| {
                    scans += 1;
                    transcripts::claude_project_dirs(dir)
                },
            ),
            t0,
        );
        assert_eq!(scans, 1);
        assert!(obs.iter().all(|item| !item.has_saved_session));

        for step in 1..=5 {
            let mut index = layouts
                .build_sweep_index_with_parent(&agents, |pid| parents.get(&pid).copied().flatten());
            let obs = layouts.sleep_observations(
                &facts,
                &mut index,
                &mut ClaudeSessions::new(
                    Some(projects_dir.as_path()),
                    Rescans::AfterCooldown,
                    |dir| {
                        scans += 1;
                        transcripts::claude_project_dirs(dir)
                    },
                ),
                t0 + Duration::from_secs(step * 2),
            );
            assert_eq!(scans, 1);
            assert!(obs.iter().all(|item| !item.has_saved_session));
        }

        let expected_dir = projects_dir.join(transcripts::claude_project_dir_name(
            &Cwd::parse(work_dir.to_str().unwrap()).unwrap(),
        ));
        std::fs::create_dir_all(&expected_dir).unwrap();
        std::fs::write(expected_dir.join(format!("{sid3}.jsonl")), "{}\n").unwrap();
        std::fs::write(other_proj.join(format!("{sid1}.jsonl")), "{}\n").unwrap();

        let mut index = layouts
            .build_sweep_index_with_parent(&agents, |pid| parents.get(&pid).copied().flatten());
        let obs = layouts.sleep_observations(
            &facts,
            &mut index,
            &mut ClaudeSessions::new(
                Some(projects_dir.as_path()),
                Rescans::AfterCooldown,
                |dir| {
                    scans += 1;
                    transcripts::claude_project_dirs(dir)
                },
            ),
            t0 + NEGATIVE_SESSION_COOLDOWN,
        );
        assert_eq!(scans, 2);
        assert!(
            obs.iter()
                .find(|item| item.terminal == t1)
                .unwrap()
                .has_saved_session
        );
        assert!(
            !obs.iter()
                .find(|item| item.terminal == t2)
                .unwrap()
                .has_saved_session
        );
        assert!(
            obs.iter()
                .find(|item| item.terminal == t3)
                .unwrap()
                .has_saved_session
        );

        let new_proj = projects_dir.join("brand-new-project");
        std::fs::create_dir_all(&new_proj).unwrap();
        std::fs::write(new_proj.join(format!("{sid2}.jsonl")), "{}\n").unwrap();
        let later = projects_dir.metadata().unwrap().modified().unwrap() + Duration::from_secs(2);
        std::fs::File::open(&projects_dir)
            .unwrap()
            .set_modified(later)
            .unwrap();
        let mut index = layouts
            .build_sweep_index_with_parent(&agents, |pid| parents.get(&pid).copied().flatten());
        let obs = layouts.sleep_observations(
            &facts,
            &mut index,
            &mut ClaudeSessions::new(
                Some(projects_dir.as_path()),
                Rescans::AfterCooldown,
                |dir| {
                    scans += 1;
                    transcripts::claude_project_dirs(dir)
                },
            ),
            t0 + NEGATIVE_SESSION_COOLDOWN + Duration::from_secs(2),
        );
        assert!(
            obs.iter()
                .find(|item| item.terminal == t2)
                .unwrap()
                .has_saved_session
        );
    }

    #[test]
    fn open_project_orchestrator_reuses_live_and_replaces_stale_view() {
        let scratch = tempfile::tempdir().unwrap();
        let (mut layouts, _) = flow_layouts(scratch.path());
        let (calls, _mux) = Calls::dry();
        layouts.calls = calls;
        let project_dir = scratch.path().join("demo");
        fs::create_dir_all(&project_dir).unwrap();
        let dir = Dir::parse(project_dir.to_str().unwrap()).unwrap();
        let made = layouts
            .store
            .change(Change::AddProject {
                spot: Spot::in_folder(dir, None),
                name: None,
            })
            .unwrap();
        let Some(Made::Project(project_id)) = made else {
            panic!("adding folder project returns a project id");
        };
        let argv = Argv::launch(Harness::ClaudeCode, &LaunchOptions::default(), None).unwrap();
        let first_opened = match layouts
            .open_project_orchestrator("demo", &argv, None)
            .unwrap()
        {
            OrchestratorOutcome::Opening { opened, .. } => opened,
            OrchestratorOutcome::Ready(_) => panic!("first open spawns a new orchestrator"),
        };
        assert!(first_opened.created);
        assert_eq!(first_opened.replaced, None);
        assert_eq!(first_opened.project, project_id);
        assert_eq!(first_opened.project_name, "demo");
        assert_eq!(first_opened.role, Role::ProjectOrchestrator);
        let first_view = first_opened.view;
        let first_terminal = layouts
            .kept()
            .unwrap()
            .holding_terminal(first_view)
            .unwrap()
            .1
            .id();
        assert_eq!(
            layouts
                .kept()
                .unwrap()
                .holding_terminal(first_view)
                .unwrap()
                .1
                .name()
                .map(Name::as_str),
            Some(ORCHESTRATOR_TERMINAL_NAME)
        );

        layouts.looked = true;
        layouts.awaiting.making.clear();
        let key = TerminalKey {
            id: 11.try_into().unwrap(),
            made: OwnMade::from_nanos(1),
        };
        layouts.known.insert(
            first_terminal,
            Known {
                key,
                heard: Heard::Seen,
                settled: None,
                remade: None,
                sizing: TerminalSizing::Desktop,
            },
        );
        layouts.listed.insert(key, running(None, None));
        let reused = match layouts
            .open_project_orchestrator("demo", &argv, None)
            .unwrap()
        {
            OrchestratorOutcome::Ready(opened) => opened,
            OrchestratorOutcome::Opening { .. } => {
                panic!("live orchestrator must be reused rather than respawned")
            }
        };
        assert!(!reused.created);
        assert_eq!(reused.replaced, None);
        assert_eq!(reused.view, first_view);
        assert_eq!(reused.role, Role::ProjectOrchestrator);

        layouts.listed.remove(&key);
        layouts.known.remove(&first_terminal);
        let replaced_opened = match layouts
            .open_project_orchestrator("demo", &argv, None)
            .unwrap()
        {
            OrchestratorOutcome::Opening { opened, .. } => opened,
            OrchestratorOutcome::Ready(_) => panic!("stale orchestrator must be replaced"),
        };
        assert!(replaced_opened.created);
        assert_eq!(replaced_opened.replaced, Some(first_view));
        assert_ne!(replaced_opened.view, first_view);
        assert_eq!(replaced_opened.project, project_id);
        assert_eq!(replaced_opened.project_name, "demo");
        assert_eq!(replaced_opened.role, Role::ProjectOrchestrator);
        let (_, old_term) = layouts
            .kept()
            .unwrap()
            .holding_terminal(first_view)
            .unwrap();
        assert_eq!(old_term.role(), None);
        assert!(
            layouts
                .awaiting
                .closing
                .values()
                .any(|(closing, asker)| closing.view == first_view && matches!(asker, Asker::Flow))
        );
        let (_, new_term) = layouts
            .kept()
            .unwrap()
            .holding_terminal(replaced_opened.view)
            .unwrap();
        assert_eq!(new_term.role(), Some(Role::ProjectOrchestrator));
        assert_eq!(
            new_term.name().map(Name::as_str),
            Some(ORCHESTRATOR_TERMINAL_NAME)
        );
    }

    #[test]
    fn open_project_orchestrator_guards_main_role_and_main_reuses_live_view() {
        let scratch = tempfile::tempdir().unwrap();
        let (mut layouts, _) = flow_layouts(scratch.path());
        let (calls, _mux) = Calls::dry();
        layouts.calls = calls;
        let project_dir = scratch.path().join("hub");
        fs::create_dir_all(&project_dir).unwrap();
        let dir = Dir::parse(project_dir.to_str().unwrap()).unwrap();
        let made = layouts
            .store
            .change(Change::AddProject {
                spot: Spot::in_folder(dir, None),
                name: None,
            })
            .unwrap();
        let Some(Made::Project(project_id)) = made else {
            panic!("adding folder project returns a project id");
        };
        let worktree = layouts
            .kept()
            .unwrap()
            .project_of(project_id)
            .unwrap()
            .worktrees()
            .next()
            .unwrap()
            .id();
        let argv = Argv::launch(Harness::ClaudeCode, &LaunchOptions::default(), None).unwrap();
        let opened = match layouts
            .open_orchestrator_in_worktree(
                project_id,
                "hub".to_owned(),
                worktree,
                Role::MainOrchestrator,
                &argv,
                None,
            )
            .unwrap()
        {
            OrchestratorOutcome::Opening { opened, .. } => opened,
            OrchestratorOutcome::Ready(_) => panic!("initial main open spawns a terminal"),
        };
        let main_view = opened.view;
        let main_terminal = layouts
            .kept()
            .unwrap()
            .holding_terminal(main_view)
            .unwrap()
            .1
            .id();

        layouts.looked = true;
        layouts.awaiting.making.clear();
        let err = layouts
            .open_project_orchestrator("hub", &argv, None)
            .err()
            .expect("project orchestrator must reject a project holding the main orchestrator");
        assert!(
            err.contains("holds the main orchestrator; use `lune orchestrate --main`"),
            "{err}"
        );
        let (_, still_main) = layouts
            .kept()
            .unwrap()
            .holding_terminal(main_view)
            .expect("rejected request must not close the main orchestrator view");
        assert_eq!(still_main.role(), Some(Role::MainOrchestrator));

        let key = TerminalKey {
            id: 12.try_into().unwrap(),
            made: OwnMade::from_nanos(2),
        };
        layouts.known.insert(
            main_terminal,
            Known {
                key,
                heard: Heard::Seen,
                settled: None,
                remade: None,
                sizing: TerminalSizing::Desktop,
            },
        );
        layouts.listed.insert(key, running(None, None));
        let reused_main = match layouts.open_main_orchestrator(&argv, None).unwrap() {
            OrchestratorOutcome::Ready(opened) => opened,
            OrchestratorOutcome::Opening { .. } => {
                panic!("live main orchestrator must be reused")
            }
        };
        assert!(!reused_main.created);
        assert_eq!(reused_main.replaced, None);
        assert_eq!(reused_main.view, main_view);
        assert_eq!(reused_main.project, project_id);
        assert_eq!(reused_main.project_name, "hub");
        assert_eq!(reused_main.role, Role::MainOrchestrator);
    }

    #[test]
    fn restart_orchestrator_keeps_ended_view_on_failure_and_guards_still_live_and_close() {
        let scratch = tempfile::tempdir().unwrap();
        let (mut layouts, _) = flow_layouts(scratch.path());
        let (calls, _mux) = Calls::dry();
        layouts.calls = calls;
        let project_dir = scratch.path().join("demo");
        fs::create_dir_all(&project_dir).unwrap();
        let dir = Dir::parse(project_dir.to_str().unwrap()).unwrap();
        let made = layouts
            .store
            .change(Change::AddProject {
                spot: Spot::in_folder(dir, None),
                name: None,
            })
            .unwrap();
        let Some(Made::Project(project_id)) = made else {
            panic!("adding folder project returns a project id");
        };
        let worktree = layouts
            .kept()
            .unwrap()
            .project_of(project_id)
            .unwrap()
            .worktrees()
            .next()
            .unwrap()
            .id();
        let argv = Argv::launch(Harness::ClaudeCode, &LaunchOptions::default(), None).unwrap();
        let initial = match layouts
            .open_orchestrator_in_worktree(
                project_id,
                "demo".to_owned(),
                worktree,
                Role::ProjectOrchestrator,
                &argv,
                None,
            )
            .unwrap()
        {
            OrchestratorOutcome::Opening { opened, .. } => opened,
            OrchestratorOutcome::Ready(_) => panic!("initial open spawns a terminal"),
        };
        let ended_view = initial.view;

        let unlooked = layouts
            .restart_orchestrator(ended_view, Harness::ClaudeCode, &LaunchOptions::default())
            .unwrap();
        assert!(matches!(
            unlooked,
            RestartStart::Done(RestartOrchestratorReply::StillLive)
        ));

        layouts.looked = true;
        layouts.awaiting.making.clear();
        let (pending, replaces, opened) = match layouts
            .restart_orchestrator(ended_view, Harness::ClaudeCode, &LaunchOptions::default())
            .unwrap()
        {
            RestartStart::Opening {
                pending,
                replaces,
                opened,
            } => (pending, replaces, opened),
            RestartStart::Done(_) => panic!("ended orchestrator must start a replacement"),
        };
        assert_eq!(replaces, ended_view);
        assert_ne!(opened.view, ended_view);
        let (_, still_ended) = layouts
            .kept()
            .unwrap()
            .holding_terminal(ended_view)
            .expect("ended view stays held while replacement opens");
        assert_eq!(still_ended.role(), Some(Role::ProjectOrchestrator));
        let (_, pending_new) = layouts
            .kept()
            .unwrap()
            .holding_terminal(opened.view)
            .expect("replacement view is opened without role yet");
        assert_eq!(pending_new.role(), None);

        let (tx, mut rx) = oneshot::channel();
        layouts.opened(
            pending.then,
            Opener::RestartOrchestrator {
                replaces,
                opened: opened.clone(),
                answer: tx,
            },
            Err("mux spawn failed".to_owned()),
            Instant::now(),
        );
        let err = rx.try_recv().unwrap().unwrap_err();
        assert_eq!(err, "mux spawn failed");
        let (_, intact_ended) = layouts
            .kept()
            .unwrap()
            .holding_terminal(ended_view)
            .expect("failed restart must leave ended orchestrator intact for retries");
        assert_eq!(intact_ended.role(), Some(Role::ProjectOrchestrator));
        assert!(
            layouts
                .kept()
                .unwrap()
                .holding_terminal(opened.view)
                .is_none(),
            "failed replacement must be unopened"
        );

        let (pending_closed, replaces_closed, opened_closed) = match layouts
            .restart_orchestrator(ended_view, Harness::ClaudeCode, &LaunchOptions::default())
            .unwrap()
        {
            RestartStart::Opening {
                pending,
                replaces,
                opened,
            } => (pending, replaces, opened),
            RestartStart::Done(_) => panic!("second restart attempt must open"),
        };
        let (tx_closed, mut rx_closed) = oneshot::channel();
        layouts
            .changed(Change::SetRole {
                terminal: ended_view,
                role: None,
            })
            .unwrap();
        layouts.opened(
            pending_closed.then,
            Opener::RestartOrchestrator {
                replaces: replaces_closed,
                opened: opened_closed.clone(),
                answer: tx_closed,
            },
            Ok((
                TerminalKey {
                    id: 98.try_into().unwrap(),
                    made: OwnMade::from_nanos(98),
                },
                None,
            )),
            Instant::now(),
        );
        assert!(matches!(
            rx_closed.try_recv().unwrap().unwrap(),
            RestartOrchestratorReply::Closed
        ));
        assert!(
            layouts
                .awaiting
                .closing
                .values()
                .any(|(closing, asker)| closing.view == opened_closed.view
                    && matches!(asker, Asker::Flow)),
            "replacement must close if ended view left orchestrator role in flight"
        );

        layouts
            .changed(Change::SetRole {
                terminal: ended_view,
                role: Some(Role::ProjectOrchestrator),
            })
            .unwrap();
        let (pending2, replaces2, opened2) = match layouts
            .restart_orchestrator(ended_view, Harness::ClaudeCode, &LaunchOptions::default())
            .unwrap()
        {
            RestartStart::Opening {
                pending,
                replaces,
                opened,
            } => (pending, replaces, opened),
            RestartStart::Done(_) => panic!("third restart attempt must open"),
        };
        let (tx2, mut rx2) = oneshot::channel();
        layouts.opened(
            pending2.then,
            Opener::RestartOrchestrator {
                replaces: replaces2,
                opened: opened2.clone(),
                answer: tx2,
            },
            Ok((
                TerminalKey {
                    id: 99.try_into().unwrap(),
                    made: OwnMade::from_nanos(99),
                },
                None,
            )),
            Instant::now(),
        );
        let reply = rx2.try_recv().unwrap().unwrap();
        assert!(matches!(
            reply,
            RestartOrchestratorReply::Started(started) if started.view == opened2.view
        ));
        let (_, promoted) = layouts
            .kept()
            .unwrap()
            .holding_terminal(opened2.view)
            .expect("successful replacement stands with orchestrator role");
        assert_eq!(promoted.role(), Some(Role::ProjectOrchestrator));
        let (_, demoted_ended) = layouts
            .kept()
            .unwrap()
            .holding_terminal(ended_view)
            .unwrap();
        assert_eq!(demoted_ended.role(), None);
        assert!(
            layouts
                .awaiting
                .closing
                .values()
                .any(|(closing, asker)| closing.view == ended_view && matches!(asker, Asker::Flow)),
            "ended view is closed once replacement succeeds"
        );
    }

    #[test]
    fn terminal_index_refreshes_across_store_revision_changes() {
        let scratch = tempfile::tempdir().unwrap();
        let (core, _commands) = mpsc::sync_channel(64);
        let (follower, _woken) = mpsc::sync_channel(1);
        let mut layouts = unkept_layouts(core.clone(), follower);
        assert!(layouts.store.kept_terminals().is_none());
        layouts.store = projects::store_at(Ok(scratch.path().join("projects")), core);

        let dir = Dir::parse("/w/lune").unwrap();
        let main = Subfolder::parse("main").unwrap();
        let subfolders = Listed::of(BTreeSet::from([main.clone()])).unwrap();
        let Some(Made::Project(project)) = layouts
            .store
            .change(Change::AddProject {
                spot: Spot::in_clone(dir.clone(), subfolders.clone(), None),
                name: None,
            })
            .unwrap()
        else {
            panic!("project made");
        };
        let Some(Made::Worktree(worktree)) = layouts
            .store
            .change(Change::AddWorktree {
                project,
                spot: Spot::in_clone(dir, subfolders, Some(main)),
                name: None,
                opens: Opens::Shell,
            })
            .unwrap()
        else {
            panic!("worktree made");
        };
        let t1 = layouts
            .store
            .projects()
            .unwrap()
            .terminals()
            .next()
            .unwrap()
            .1
            .id();
        let (hold_tx, mut hold_rx) = answers::channel(HOLD_ANSWERS_MAX);
        layouts.known.insert(
            t1,
            Known {
                key: mux_key(1),
                heard: Heard::Seen,
                settled: Some(UNSHOWN_SIZE),
                remade: None,
                sizing: TerminalSizing::Phone(SizeHold {
                    id: HoldId(NonZeroU64::new(1).unwrap()),
                    size: UNSHOWN_SIZE,
                    previous: None,
                    out: hold_tx,
                }),
            },
        );

        let rev1 = layouts.store.revision();
        layouts.settle();
        let (_, indexed) = layouts.store.kept_terminals().unwrap();
        assert_eq!(indexed.get(&t1), Some(&worktree));
        assert_eq!(indexed.len(), 1);
        assert!(matches!(
            layouts.known[&t1].sizing,
            TerminalSizing::Phone(_)
        ));

        layouts.settle();
        assert_eq!(layouts.store.revision(), rev1);
        assert_eq!(layouts.store.kept_terminals().unwrap().1.len(), 1);

        let mut next_id = 100u64;
        let t2 = layouts
            .store
            .projects()
            .unwrap()
            .fresh_terminal(&mut || {
                next_id += 1;
                Ok(Id::of(next_id).unwrap())
            })
            .unwrap();
        layouts
            .store
            .change(Change::Open {
                worktree,
                view: View::Terminal(Terminal::new(
                    t2,
                    Dir::parse("/w/lune/main").unwrap(),
                    Opens::Shell.runs(),
                )),
                placed: Placed::Tab,
                size: UNSHOWN_SIZE,
            })
            .unwrap();
        let rev2 = layouts.store.revision();
        assert_ne!(rev2, rev1);
        layouts.settle();
        let (_, indexed) = layouts.store.kept_terminals().unwrap();
        assert_eq!(indexed.get(&t1), Some(&worktree));
        assert_eq!(indexed.get(&t2), Some(&worktree));
        assert_eq!(indexed.len(), 2);

        layouts
            .store
            .relaid(lune_domain::projects::Relaid::Focus { view: t2.view() })
            .unwrap();
        assert_eq!(layouts.store.revision(), rev2);
        let (_, indexed) = layouts.store.kept_terminals().unwrap();
        assert_eq!(indexed.get(&t1), Some(&worktree));
        assert_eq!(indexed.get(&t2), Some(&worktree));

        layouts
            .store
            .change(Change::Unopen { terminal: t1 })
            .unwrap();
        let rev3 = layouts.store.revision();
        assert_ne!(rev3, rev2);
        layouts.settle();
        let (_, indexed) = layouts.store.kept_terminals().unwrap();
        assert!(!indexed.contains_key(&t1));
        assert_eq!(indexed.get(&t2), Some(&worktree));
        assert!(matches!(layouts.known[&t1].sizing, TerminalSizing::Desktop));
        assert!(matches!(
            hold_rx.try_recv(),
            Ok(Ok(api::HoldSizeResponse {
                event: Some(api::hold_size_response::Event::Closed(())),
            }))
        ));
    }

    #[test]
    fn tell_core_terminals_diffs_in_place_and_skips_unchanged_wakeups() {
        let mut next = 0u64;
        let mut fresh = || {
            next += 1;
            Ok(Id::of(next).unwrap())
        };
        let dir = Dir::parse("/w/lune").unwrap();
        let main = Subfolder::parse("main").unwrap();
        let subfolders = Listed::of(BTreeSet::from([main.clone()])).unwrap();
        let (projects, made) = Projects::default()
            .changed(
                Change::AddProject {
                    spot: Spot::in_clone(dir.clone(), subfolders.clone(), None),
                    name: None,
                },
                None,
                &mut fresh,
            )
            .unwrap();
        let Some(Made::Project(project)) = made else {
            panic!("project made");
        };
        let (projects, made) = projects
            .changed(
                Change::AddWorktree {
                    project,
                    spot: Spot::in_clone(dir, subfolders, Some(main)),
                    name: None,
                    opens: Opens::Shell,
                },
                None,
                &mut fresh,
            )
            .unwrap();
        let Some(Made::Worktree(worktree)) = made else {
            panic!("worktree made");
        };
        let folder = Dir::parse("/w/lune/main").unwrap();
        let mut projects = projects;
        for _ in 0..4 {
            let term = projects.fresh_terminal(&mut fresh).unwrap();
            (projects, _) = projects
                .changed(
                    Change::Open {
                        worktree,
                        view: View::Terminal(Terminal::new(
                            term,
                            folder.clone(),
                            Opens::Shell.runs(),
                        )),
                        placed: Placed::Tab,
                        size: UNSHOWN_SIZE,
                    },
                    None,
                    &mut fresh,
                )
                .unwrap();
        }
        let ids: Vec<TerminalViewId> = projects.terminals().map(|(_, t)| t.id()).collect();
        assert_eq!(ids.len(), 5);
        let [t_listed, t_unlisted, t_sleeping, t_lost, t_looking] =
            [ids[0], ids[1], ids[2], ids[3], ids[4]];

        let k_listed = mux_key(1);
        let k_unlisted = mux_key(2);
        let known = BTreeMap::from([
            (
                t_listed,
                Known {
                    key: k_listed,
                    heard: Heard::Seen,
                    settled: None,
                    remade: None,
                    sizing: TerminalSizing::Desktop,
                },
            ),
            (
                t_unlisted,
                Known {
                    key: k_unlisted,
                    heard: Heard::Seen,
                    settled: None,
                    remade: None,
                    sizing: TerminalSizing::Desktop,
                },
            ),
        ]);
        let make_listed = |title: &str, argv: &[&str], ended: bool| {
            let is = if ended {
                Is::Ended {
                    exit: lune_domain::flows::TerminalExit::Code(0),
                    statuses: lune_protocol::program_status::EndedProgramStatuses::default(),
                }
            } else {
                Is::Running {
                    root: AgentPid::new(10).unwrap(),
                    front: Some(Foreground {
                        pid: AgentPid::new(20).unwrap(),
                        argv: own(argv),
                    }),
                    doing: None,
                    resumes: None,
                    statuses: ProgramStatuses::default(),
                    viewers: 0,
                    last_input_at: None,
                }
            };
            BTreeMap::from([(
                k_listed,
                server::Terminal {
                    tag: tag(t_listed.view()),
                    size: Some(UNSHOWN_SIZE),
                    cwd: Cwd::parse("/w/lune/main").ok(),
                    title: title.to_owned(),
                    is,
                },
            )])
        };
        let mut sleep_store = SleepStore::in_memory();
        sleep_store
            .insert(
                t_sleeping.view(),
                Asleep {
                    harness: Harness::ClaudeCode,
                    topic: Some(Said::new("working".to_owned()).unwrap()),
                    since: ReportedAt::from_parts(1_700_000_000, 0).unwrap(),
                },
            )
            .unwrap();
        let restore_round = BTreeSet::from([t_looking]);
        let mut attempts = Attempts::default();
        let (core, commands) = mpsc::sync_channel(8);
        let mut told = None;
        let mut troubles = Troubles::default();

        let listed = make_listed("⠋ Fixing bugs", &["claude", "--resume", "abc"], false);
        tell_core_terminals(
            &core,
            &mut told,
            &mut troubles,
            &projects,
            &known,
            &listed,
            &sleep_store,
            &Awaiting::default(),
            &restore_round,
            &attempts,
            true,
        );
        assert!(matches!(commands.try_recv(), Ok(Core::Terminals(ref map)) if map.len() == 5));

        tell_core_terminals(
            &core,
            &mut told,
            &mut troubles,
            &projects,
            &known,
            &listed,
            &sleep_store,
            &Awaiting::default(),
            &restore_round,
            &attempts,
            true,
        );
        assert!(commands.try_recv().is_err());

        let spinner_only = make_listed("✳ Fixing bugs", &["claude", "--resume", "abc"], false);
        tell_core_terminals(
            &core,
            &mut told,
            &mut troubles,
            &projects,
            &known,
            &spinner_only,
            &sleep_store,
            &Awaiting::default(),
            &restore_round,
            &attempts,
            true,
        );
        assert!(commands.try_recv().is_err());

        let changed_argv = make_listed("✳ Fixing bugs", &["claude", "--resume", "xyz"], false);
        tell_core_terminals(
            &core,
            &mut told,
            &mut troubles,
            &projects,
            &known,
            &changed_argv,
            &sleep_store,
            &Awaiting::default(),
            &restore_round,
            &attempts,
            true,
        );
        assert!(matches!(commands.try_recv(), Ok(Core::Terminals(_))));
        tell_core_terminals(
            &core,
            &mut told,
            &mut troubles,
            &projects,
            &known,
            &changed_argv,
            &sleep_store,
            &Awaiting::default(),
            &restore_round,
            &attempts,
            true,
        );
        assert!(commands.try_recv().is_err());

        let ended = make_listed("✳ Fixing bugs", &[], true);
        tell_core_terminals(
            &core,
            &mut told,
            &mut troubles,
            &projects,
            &known,
            &ended,
            &sleep_store,
            &Awaiting::default(),
            &restore_round,
            &attempts,
            true,
        );
        assert!(matches!(commands.try_recv(), Ok(Core::Terminals(_))));
        tell_core_terminals(
            &core,
            &mut told,
            &mut troubles,
            &projects,
            &known,
            &ended,
            &sleep_store,
            &Awaiting::default(),
            &restore_round,
            &attempts,
            true,
        );
        assert!(commands.try_recv().is_err());

        for _ in 0..RESTORE_ATTEMPTS_MAX {
            let _ = attempts.failed(t_lost.view(), "lune-mux is away");
        }
        tell_core_terminals(
            &core,
            &mut told,
            &mut troubles,
            &projects,
            &known,
            &ended,
            &sleep_store,
            &Awaiting::default(),
            &restore_round,
            &attempts,
            true,
        );
        assert!(matches!(
            commands.try_recv(),
            Ok(Core::Terminals(ref map))
                if map.get(&t_lost.view()) == Some(&Located::Lost { restores: false })
        ));
        tell_core_terminals(
            &core,
            &mut told,
            &mut troubles,
            &projects,
            &known,
            &ended,
            &sleep_store,
            &Awaiting::default(),
            &restore_round,
            &attempts,
            true,
        );
        assert!(commands.try_recv().is_err());

        let (smaller_projects, _) = projects
            .changed(
                Change::Unopen {
                    terminal: t_looking,
                },
                None,
                &mut fresh,
            )
            .unwrap();
        tell_core_terminals(
            &core,
            &mut told,
            &mut troubles,
            &smaller_projects,
            &known,
            &ended,
            &sleep_store,
            &Awaiting::default(),
            &restore_round,
            &attempts,
            true,
        );
        assert!(matches!(commands.try_recv(), Ok(Core::Terminals(ref map)) if map.len() == 4));
    }

    #[test]
    fn moved_keeps_owner_over_earlier_spectator_and_excludes_inner_client_of_moved_terminal() {
        let scratch = tempfile::tempdir().unwrap();
        let file = scratch.path().join("lune").join("projects");
        let (core, _told) = mpsc::sync_channel(64);
        let (follower, _woken) = mpsc::sync_channel(1);
        let mut layouts = unkept_layouts(core.clone(), follower);
        layouts.store = projects::store_at(Ok(file), core);

        let dir_from = Dir::parse("/w/from").unwrap();
        let dir_to = Dir::parse("/w/to").unwrap();
        let Ok(Some(Made::Project(project_from))) = layouts.store.change(Change::AddProject {
            spot: Spot::in_folder(dir_from.clone(), None),
            name: None,
        }) else {
            panic!("first project created");
        };
        let Ok(Some(Made::Project(project_to))) = layouts.store.change(Change::AddProject {
            spot: Spot::in_folder(dir_to, None),
            name: None,
        }) else {
            panic!("second project created");
        };
        let from = layouts
            .kept()
            .unwrap()
            .project_of(project_from)
            .unwrap()
            .worktrees()
            .next()
            .unwrap()
            .id();
        let to = layouts
            .kept()
            .unwrap()
            .project_of(project_to)
            .unwrap()
            .worktrees()
            .next()
            .unwrap()
            .id();

        let terminal = layouts.store.fresh_terminal().unwrap();
        let view = terminal.view();
        layouts
            .store
            .change(Change::Open {
                worktree: from,
                placed: Placed::Alone,
                view: View::Terminal(Terminal::new(terminal, dir_from, Runs::Shell)),
                size: UNSHOWN_SIZE,
            })
            .unwrap();
        let key = TerminalKey {
            id: 42.try_into().unwrap(),
            made: OwnMade::from_nanos(1),
        };
        layouts.known.insert(
            terminal,
            Known {
                key,
                heard: Heard::Seen,
                settled: None,
                remade: None,
                sizing: TerminalSizing::Desktop,
            },
        );

        let spectator_size = Size::of(60, 20).unwrap();
        let owner_size = Size::of(120, 40).unwrap();
        let (out1, _rx1) = answers::channel(ANSWERS_MAX);
        let spectator = layouts
            .came(Arrival {
                worktree: from,
                size: spectator_size,
                runs_in: None,
                machine: MachineId::of(1),
                again: false,
                asked_number: None,
                out: out1,
            })
            .unwrap();
        let (out2, _rx2) = answers::channel(ANSWERS_MAX);
        let owner = layouts
            .came(Arrival {
                worktree: from,
                size: owner_size,
                runs_in: None,
                machine: MachineId::of(2),
                again: false,
                asked_number: None,
                out: out2,
            })
            .unwrap();
        layouts.take_size(owner);
        assert_eq!(layouts.worktree_sizing[&from].owner, Some(owner));
        assert!(spectator.0 < owner.0);

        layouts
            .moved(
                terminal.view(),
                MoveTo::Worktree(to),
                MovePlacement::FitOrTab,
            )
            .unwrap();
        layouts.settle();
        assert_eq!(layouts.worktree_sizing[&to].owner, Some(owner));
        assert_eq!(layouts.worktree_sizing[&to].size, owner_size);
        assert_eq!(layouts.worktree_sizing[&from].owner, None);

        let dir_third = Dir::parse("/w/third").unwrap();
        let Ok(Some(Made::Project(project_third))) = layouts.store.change(Change::AddProject {
            spot: Spot::in_folder(dir_third, None),
            name: None,
        }) else {
            panic!("third project created");
        };
        let third = layouts
            .kept()
            .unwrap()
            .project_of(project_third)
            .unwrap()
            .worktrees()
            .next()
            .unwrap()
            .id();

        layouts.remove_client(spectator);
        layouts.remove_client(owner);
        let inner_size = Size::of(50, 16).unwrap();
        let (out3, _rx3) = answers::channel(ANSWERS_MAX);
        let inner = layouts
            .came(Arrival {
                worktree: to,
                size: inner_size,
                runs_in: Some(key),
                machine: MachineId::of(1),
                again: false,
                asked_number: None,
                out: out3,
            })
            .unwrap();
        assert_eq!(layouts.clients[&inner].showing(), Some((to, Some(view))));

        layouts
            .moved(
                terminal.view(),
                MoveTo::Worktree(third),
                MovePlacement::FitOrTab,
            )
            .unwrap();
        layouts.settle();
        assert!(!layouts.worktree_sizing.contains_key(&third));
        assert_eq!(layouts.worktree_size(third), UNSHOWN_SIZE);
    }

    #[test]
    fn settle_drops_sizing_entry_when_owner_becomes_inner_client() {
        let scratch = tempfile::tempdir().unwrap();
        let file = scratch.path().join("lune").join("projects");
        let (core, _told) = mpsc::sync_channel(64);
        let (follower, _woken) = mpsc::sync_channel(1);
        let mut layouts = unkept_layouts(core.clone(), follower);
        layouts.store = projects::store_at(Ok(file), core);

        let dir_from = Dir::parse("/w/from").unwrap();
        let dir_to = Dir::parse("/w/to").unwrap();
        let Ok(Some(Made::Project(project_from))) = layouts.store.change(Change::AddProject {
            spot: Spot::in_folder(dir_from.clone(), None),
            name: None,
        }) else {
            panic!("first project created");
        };
        let Ok(Some(Made::Project(project_to))) = layouts.store.change(Change::AddProject {
            spot: Spot::in_folder(dir_to, None),
            name: None,
        }) else {
            panic!("second project created");
        };
        let from = layouts
            .kept()
            .unwrap()
            .project_of(project_from)
            .unwrap()
            .worktrees()
            .next()
            .unwrap()
            .id();
        let to = layouts
            .kept()
            .unwrap()
            .project_of(project_to)
            .unwrap()
            .worktrees()
            .next()
            .unwrap()
            .id();

        let terminal = layouts.store.fresh_terminal().unwrap();
        layouts
            .store
            .change(Change::Open {
                worktree: from,
                placed: Placed::Alone,
                view: View::Terminal(Terminal::new(terminal, dir_from, Runs::Shell)),
                size: UNSHOWN_SIZE,
            })
            .unwrap();
        let key = TerminalKey {
            id: 77.try_into().unwrap(),
            made: OwnMade::from_nanos(1),
        };
        layouts.known.insert(
            terminal,
            Known {
                key,
                heard: Heard::Seen,
                settled: None,
                remade: None,
                sizing: TerminalSizing::Desktop,
            },
        );

        let inner_size = Size::of(50, 16).unwrap();
        let (out, _rx) = answers::channel(ANSWERS_MAX);
        let client = layouts
            .came(Arrival {
                worktree: to,
                size: inner_size,
                runs_in: Some(key),
                machine: MachineId::of(1),
                again: false,
                asked_number: None,
                out,
            })
            .unwrap();
        assert_eq!(layouts.worktree_sizing[&to].owner, Some(client));

        layouts
            .moved(
                terminal.view(),
                MoveTo::Worktree(to),
                MovePlacement::FitOrTab,
            )
            .unwrap();
        layouts.settle();
        assert!(!layouts.worktree_sizing.contains_key(&to));
        assert_eq!(layouts.known[&terminal].settled, None);
    }

    #[test]
    fn ask_view_lifecycle_auto_closes_after_grace_and_stays_open_on_takeover_keep_or_non_answer() {
        let scratch = tempfile::tempdir().unwrap();
        let (mut layouts, _) = flow_layouts(scratch.path());
        let (calls, _mux) = Calls::dry();
        layouts.calls = calls;

        let dir = Dir::parse("/w/lune").unwrap();
        let Ok(Some(Made::Project(project_id))) = layouts.store.change(Change::AddProject {
            spot: Spot::in_folder(dir.clone(), None),
            name: Some(ProjectName::parse("lune").unwrap()),
        }) else {
            panic!("project created");
        };
        let worktree = layouts
            .kept()
            .unwrap()
            .project_of(project_id)
            .unwrap()
            .worktrees()
            .next()
            .unwrap()
            .id();

        let caller_term = layouts.store.fresh_terminal().unwrap();
        let caller_view = caller_term.view();
        layouts
            .store
            .change(Change::Open {
                worktree,
                placed: Placed::Alone,
                view: View::Terminal(
                    Terminal::new(caller_term, dir.clone(), Runs::Shell)
                        .roled(Some(Role::ProjectOrchestrator)),
                ),
                size: UNSHOWN_SIZE,
            })
            .unwrap();
        let caller_key = TerminalKey {
            id: 10.try_into().unwrap(),
            made: OwnMade::from_nanos(1),
        };
        layouts.known.insert(
            caller_term,
            Known {
                key: caller_key,
                heard: Heard::Seen,
                settled: None,
                remade: None,
                sizing: TerminalSizing::Desktop,
            },
        );
        let (out, _rx) = answers::channel(ANSWERS_MAX);
        let client = layouts
            .came(Arrival {
                worktree,
                size: UNSHOWN_SIZE,
                runs_in: None,
                machine: MachineId::of(1),
                again: false,
                asked_number: None,
                out,
            })
            .unwrap();
        assert_eq!(
            layouts.clients[&client].showing(),
            Some((worktree, Some(caller_view)))
        );

        let add_ask_view = |layouts: &mut Layouts,
                            id_num: u32,
                            keep: bool,
                            why: &str|
         -> (TerminalViewId, TerminalKey) {
            let term = layouts.store.fresh_terminal().unwrap();
            let opened_by = layouts.resolve_ask_opener(Some(caller_key));
            let ask = AskView::parse(&opened_by, why, AskState::Running { keep }).unwrap();
            let previous_focus = layouts.layout(worktree).unwrap().last_focus();
            layouts
                .changed(Change::Open {
                    worktree,
                    view: View::Terminal(
                        Terminal::new(term, dir.clone(), Runs::Shell).asked(Some(ask)),
                    ),
                    placed: Placed::Tab,
                    size: UNSHOWN_SIZE,
                })
                .unwrap();
            if let Some(prev) = previous_focus {
                layouts.relaid(Relaid::Focus { view: prev }).unwrap();
            }
            let key = TerminalKey {
                id: id_num.try_into().unwrap(),
                made: OwnMade::from_nanos(u64::from(id_num)),
            };
            layouts.known.insert(
                term,
                Known {
                    key,
                    heard: Heard::Seen,
                    settled: None,
                    remade: None,
                    sizing: TerminalSizing::Desktop,
                },
            );
            layouts.listed.insert(key, running(None, None));
            layouts
                .ask_input_baselines
                .insert(term.view(), AskInputBaseline::awaiting(None));
            (term, key)
        };

        let prompt_time = SystemTime::UNIX_EPOCH + Duration::from_secs(1000);
        let run_update = |layouts: &mut Layouts,
                          key: TerminalKey,
                          action: AskAction,
                          now: Instant,
                          wall: SystemTime|
         -> Result<AskUpdated, String> {
            let (tx, rx) = oneshot::channel();
            layouts.update_ask_view(key, action, tx, now, wall);
            rx.blocking_recv().unwrap()
        };

        let t0 = Instant::now();
        let (one_shot_term, one_shot_key) = add_ask_view(&mut layouts, 21, false, "check pricing");
        assert_eq!(
            layouts.layout(worktree).unwrap().last_focus(),
            Some(caller_view),
            "ask view opens without stealing worktree focus"
        );
        assert_eq!(
            layouts.clients[&client].showing(),
            Some((worktree, Some(caller_view))),
            "ask view opens without stealing client focus"
        );
        let initial = layouts.ask_view_of(one_shot_term.view()).unwrap();
        assert_eq!(initial.opened_by(), "lune orchestrator");
        assert_eq!(initial.why(), "check pricing");
        assert_eq!(initial.state(), AskState::Running { keep: false });

        if let Some(listed) = layouts.listed.get_mut(&one_shot_key)
            && let Is::Running { last_input_at, .. } = &mut listed.is
        {
            *last_input_at = Some(prompt_time);
        }
        layouts.observe_ask_activity();
        assert_eq!(
            layouts.ask_view_of(one_shot_term.view()).unwrap().state(),
            AskState::Running { keep: false },
            "ask's own prompt typing before PromptSent does not count as user takeover"
        );
        let _ = run_update(
            &mut layouts,
            one_shot_key,
            AskAction::PromptSent,
            t0,
            prompt_time,
        )
        .unwrap();
        if let Some(listed) = layouts.listed.get_mut(&one_shot_key)
            && let Is::Running { last_input_at, .. } = &mut listed.is
        {
            *last_input_at = Some(prompt_time + Duration::from_millis(500));
        }
        layouts.observe_ask_activity();
        assert_eq!(
            layouts.ask_view_of(one_shot_term.view()).unwrap().state(),
            AskState::Running { keep: false },
            "prompt Enter echo inside prompt window does not count as user takeover even if observed late"
        );

        let finished = run_update(
            &mut layouts,
            one_shot_key,
            AskAction::FinishTurn(AskOutcome::Answered),
            t0 + Duration::from_secs(3),
            prompt_time + Duration::from_secs(3),
        )
        .unwrap();
        assert!(matches!(
            finished,
            AskUpdated::Closing { ref ask, close_in_secs: 5 } if ask.state() == AskState::Closing
        ));
        assert!(layouts.closing_asks.contains_key(&one_shot_term.view()));

        layouts.close_due_asks(t0 + Duration::from_secs(7));
        assert!(
            layouts.closing_asks.contains_key(&one_shot_term.view()),
            "grace period keeps view open until deadline"
        );

        layouts.close_due_asks(t0 + Duration::from_secs(8));
        assert!(
            !layouts.closing_asks.contains_key(&one_shot_term.view()),
            "grace expiry initiates close"
        );
        layouts.reconcile_closing_asks(t0 + Duration::from_secs(8));
        assert!(
            !layouts.closing_asks.contains_key(&one_shot_term.view()),
            "reconcile_closing_asks does not re-arm a view whose close is already in flight"
        );

        let (focused_term, focused_key) = add_ask_view(&mut layouts, 22, false, "watch me");
        let _ = run_update(
            &mut layouts,
            focused_key,
            AskAction::FinishTurn(AskOutcome::Answered),
            t0,
            prompt_time,
        )
        .unwrap();
        assert!(layouts.closing_asks.contains_key(&focused_term.view()));
        layouts.focus(client, focused_term.view()).unwrap();
        assert_eq!(
            layouts.ask_view_of(focused_term.view()).unwrap().state(),
            AskState::TakenOver
        );
        assert!(
            !layouts.closing_asks.contains_key(&focused_term.view()),
            "focusing during grace cancels auto-close"
        );
        assert!(
            !layouts
                .ask_input_baselines
                .contains_key(&focused_term.view()),
            "taken-over views drop their input baseline"
        );
        let close_taken =
            run_update(&mut layouts, focused_key, AskAction::Close, t0, prompt_time).unwrap();
        assert!(matches!(
            close_taken,
            AskUpdated::Updated(ref ask) if ask.state() == AskState::TakenOver
        ));
        layouts.focus(client, caller_view).unwrap();

        let (typed_term, typed_key) = add_ask_view(&mut layouts, 23, false, "user types");
        let _ = run_update(
            &mut layouts,
            typed_key,
            AskAction::PromptSent,
            t0,
            prompt_time,
        )
        .unwrap();
        if let Some(listed) = layouts.listed.get_mut(&typed_key)
            && let Is::Running { last_input_at, .. } = &mut listed.is
        {
            *last_input_at = Some(prompt_time + Duration::from_secs(10));
        }
        layouts.observe_ask_activity();
        assert_eq!(
            layouts.ask_view_of(typed_term.view()).unwrap().state(),
            AskState::TakenOver,
            "user typing after prompt window latches takeover"
        );

        let (kept_term, kept_key) = add_ask_view(&mut layouts, 24, true, "multi-turn session");
        let kept_done = run_update(
            &mut layouts,
            kept_key,
            AskAction::FinishTurn(AskOutcome::Answered),
            t0,
            prompt_time,
        )
        .unwrap();
        assert!(matches!(
            kept_done,
            AskUpdated::Updated(ref ask) if ask.state() == AskState::Kept
        ));
        assert!(!layouts.closing_asks.contains_key(&kept_term.view()));

        let follow_up = run_update(
            &mut layouts,
            kept_key,
            AskAction::StartTurn {
                keep: false,
                why: Some("follow-up question".to_owned()),
            },
            t0,
            prompt_time,
        )
        .unwrap();
        assert!(matches!(
            follow_up,
            AskUpdated::Updated(ref ask)
                if ask.state() == AskState::Running { keep: true }
                    && ask.why() == "follow-up question"
        ));
        let kept_again = run_update(
            &mut layouts,
            kept_key,
            AskAction::FinishTurn(AskOutcome::Answered),
            t0,
            prompt_time,
        )
        .unwrap();
        assert!(matches!(
            kept_again,
            AskUpdated::Updated(ref ask) if ask.state() == AskState::Kept
        ));

        let non_ask_close = run_update(&mut layouts, caller_key, AskAction::Close, t0, prompt_time);
        assert!(
            non_ask_close
                .unwrap_err()
                .contains("was not opened by lune ask")
        );

        let (waiting_term, waiting_key) = add_ask_view(&mut layouts, 25, false, "needs approval");
        let waiting = run_update(
            &mut layouts,
            waiting_key,
            AskAction::FinishTurn(AskOutcome::WaitingOnUser),
            t0,
            prompt_time,
        )
        .unwrap();
        assert!(matches!(
            waiting,
            AskUpdated::Updated(ref ask) if ask.state() == AskState::WaitingOnUser { keep: false }
        ));
        assert!(!layouts.closing_asks.contains_key(&waiting_term.view()));
        if let Some(listed) = layouts.listed.get_mut(&waiting_key)
            && let Is::Running { last_input_at, .. } = &mut listed.is
        {
            *last_input_at = Some(prompt_time + Duration::from_secs(1));
        }
        layouts.observe_ask_activity();
        assert_eq!(
            layouts.ask_view_of(waiting_term.view()).unwrap().state(),
            AskState::TakenOver,
            "user input after pre-prompt WaitingOnUser latches takeover"
        );

        let (failed_term, failed_key) = add_ask_view(&mut layouts, 26, false, "crashed");
        let failed = run_update(
            &mut layouts,
            failed_key,
            AskAction::FinishTurn(AskOutcome::Failed),
            t0,
            prompt_time,
        )
        .unwrap();
        assert!(matches!(
            failed,
            AskUpdated::Updated(ref ask) if ask.state() == AskState::Failed { keep: false }
        ));
        assert!(!layouts.closing_asks.contains_key(&failed_term.view()));

        let (unanswered_term, unanswered_key) = add_ask_view(&mut layouts, 27, false, "timed out");
        let unanswered = run_update(
            &mut layouts,
            unanswered_key,
            AskAction::FinishTurn(AskOutcome::Unanswered),
            t0,
            prompt_time,
        )
        .unwrap();
        assert!(matches!(
            unanswered,
            AskUpdated::Updated(ref ask) if ask.state() == AskState::Unanswered { keep: false }
        ));
        assert!(!layouts.closing_asks.contains_key(&unanswered_term.view()));

        let (restarted_term, restarted_key) =
            add_ask_view(&mut layouts, 28, true, "persisted across restart");
        layouts.ask_input_baselines.remove(&restarted_term.view());
        if let Some(listed) = layouts.listed.get_mut(&restarted_key)
            && let Is::Running { last_input_at, .. } = &mut listed.is
        {
            *last_input_at = Some(prompt_time);
        }
        layouts.observe_ask_activity();
        assert_eq!(
            layouts.ask_view_of(restarted_term.view()).unwrap().state(),
            AskState::Running { keep: true },
            "existing input timestamp seen on first post-restart observation sets baseline"
        );
        if let Some(listed) = layouts.listed.get_mut(&restarted_key)
            && let Is::Running { last_input_at, .. } = &mut listed.is
        {
            *last_input_at = Some(prompt_time + Duration::from_secs(5));
        }
        layouts.observe_ask_activity();
        assert_eq!(
            layouts.ask_view_of(restarted_term.view()).unwrap().state(),
            AskState::TakenOver,
            "new input after post-restart baseline latches takeover"
        );
    }

    #[test]
    fn spawned_runs_and_remade_saved_do_not_write_mcp_files_on_layouts_thread() {
        let scratch = tempfile::tempdir().unwrap();
        let home_dir = scratch.path().join("home");
        std::fs::create_dir_all(&home_dir).unwrap();
        let home_canon = std::fs::canonicalize(&home_dir).unwrap();
        let home = Dir::parse(home_canon.to_str().unwrap()).unwrap();

        let (core, _told) = mpsc::sync_channel(32);
        let (follower, _woken) = mpsc::sync_channel(1);
        let mut layouts = unkept_layouts(core.clone(), follower);
        let (dry_calls, _hold) = Calls::dry();
        layouts.calls = dry_calls;
        layouts.mcp_runtime = McpRuntime::System;
        layouts.store = projects::store_at(Ok(scratch.path().join("projects")), core);

        let launch_terminal = layouts.store.fresh_terminal().unwrap();
        let runs = RunsOwned::Command {
            program: "claude".to_owned(),
            args: vec!["--model".to_owned(), "opus".to_owned()],
            env: MuxEnv::new(),
        };
        let _ = layouts
            .spawned_runs(launch_terminal, &home, runs, UNSHOWN_SIZE)
            .unwrap();
        assert!(layouts.mcp_artifacts.is_empty());

        layouts.resume_store = ResumeStore::in_memory();
        layouts.resume_config = resume_config::parse_config_toml(
            "[resume.trust.claude]\ncommand = [\"claude\", \"--resume\", \"*\"]\n",
            None,
            Some(&home_canon),
        );
        let uid = rustix::process::getuid().as_raw();
        let resume_terminal = layouts.store.fresh_terminal().unwrap();
        let record = OwnedResumeRecord::try_for_current_user(ResumeRecord::new(
            lune_protocol::program_resume::ProcessPid::new(77).unwrap(),
            lune_protocol::program_resume::ProcStart::parse("100".to_owned()).unwrap(),
            uid,
            lune_protocol::program_resume::ProcessName::from_os("claude"),
            None,
            None,
            lune_protocol::program_resume::ProcessPlacement::Root,
            ResumeArgv::parse(vec![
                "claude".to_owned(),
                "--resume".to_owned(),
                "sess-1".to_owned(),
            ])
            .unwrap(),
            Some(ResumeCwdSource::Explicit(
                lune_protocol::program_resume::ResumeCwd::parse(home.as_str()).unwrap(),
            )),
            ReportedAt::from_parts(1_700_000_000, 0).unwrap(),
        ))
        .unwrap();
        layouts
            .resume_store
            .upsert(resume_terminal.view(), RecordSource::Osc7577, record)
            .unwrap();
        let stored = layouts
            .resume_store
            .get(resume_terminal.view())
            .unwrap()
            .clone();
        let _ = layouts
            .remade_saved(
                resume_terminal,
                &home,
                false,
                &Runs::Shell,
                UNSHOWN_SIZE,
                &stored,
            )
            .unwrap();
        assert!(layouts.mcp_artifacts.is_empty());
    }

    fn written_mcp_config(runtime_dir: &Path) -> crate::mcp::EphemeralFile {
        let config = crate::mcp::parse("[mcp.servers.demo]\ncommand = \"demo-mcp\"\n");
        crate::mcp::prepare_from_registry(
            &config.registry,
            lune_domain::agent::Harness::ClaudeCode,
            None,
            runtime_dir,
            1,
            &|_: &str| None,
        )
        .unwrap()
        .artifact
        .unwrap()
    }

    #[test]
    fn heard_answer_keeps_a_known_terminals_mcp_config_until_it_goes_and_forwards_warnings() {
        let scratch = tempfile::tempdir().unwrap();
        let (core, told) = mpsc::sync_channel(16);
        let (follower, _woken) = mpsc::sync_channel(1);
        let mut layouts = unkept_layouts(core.clone(), follower);
        let (dry_calls, _hold) = Calls::dry();
        layouts.calls = dry_calls;
        layouts.store = projects::store_at(Ok(scratch.path().join("projects")), core);

        let home_dir = scratch.path().join("home");
        std::fs::create_dir_all(&home_dir).unwrap();
        let home_canon = std::fs::canonicalize(&home_dir).unwrap();
        let home = Dir::parse(home_canon.to_str().unwrap()).unwrap();
        let made = layouts
            .store
            .change(Change::AddProject {
                spot: Spot::in_folder(home.clone(), None),
                name: None,
            })
            .unwrap();
        let Some(Made::Project(project)) = made else {
            panic!("adding folder makes a project");
        };
        let worktree = layouts
            .kept()
            .unwrap()
            .project_of(project)
            .unwrap()
            .worktrees()
            .next()
            .unwrap()
            .id();

        let (terminal, _result) = open_flow_view(&mut layouts, worktree, FlowOpen::TakeOver);
        let runtime_dir = scratch.path().join("runtime");
        let tracked = written_mcp_config(&runtime_dir);
        let tracked_path = tracked.path().to_path_buf();
        let call = layouts.awaiting.making[&terminal].call;
        layouts.heard_answer(Answer::Made {
            call,
            terminal,
            made: Ok(MadeTerminal {
                key: mux_key(1),
                mux: None,
                mcp_artifact: Some(tracked),
            }),
            at: Instant::now(),
            mcp_warnings: calls::McpWarnings {
                launch: vec!["claude opens without MCP server bad: missing var".to_owned()],
                troubles: vec!["mcp argv on resume: bad".to_owned()],
            },
        });

        assert!(layouts.mcp_artifacts.contains_key(&terminal));
        let mut saw_launch_warning = false;
        while let Ok(msg) = told.try_recv() {
            if matches!(msg, Core::LaunchWarning(ref text) if text.contains("bad")) {
                saw_launch_warning = true;
            }
        }
        assert!(saw_launch_warning);
        assert!(tracked_path.exists());

        layouts.unopened(terminal);
        assert!(!layouts.mcp_artifacts.contains_key(&terminal));
        assert!(!tracked_path.exists());

        let (closed, mut closed_result) =
            open_flow_view(&mut layouts, worktree, FlowOpen::TakeOver);
        layouts
            .store
            .change(Change::Unopen { terminal: closed })
            .unwrap();
        let orphan = written_mcp_config(&runtime_dir);
        let orphan_path = orphan.path().to_path_buf();
        layouts.heard_answer(Answer::Made {
            call: layouts.awaiting.making[&closed].call,
            terminal: closed,
            made: Ok(MadeTerminal {
                key: mux_key(2),
                mux: None,
                mcp_artifact: Some(orphan),
            }),
            at: Instant::now(),
            mcp_warnings: calls::McpWarnings::default(),
        });
        assert!(closed_result.try_recv().unwrap().is_err());
        assert!(!layouts.mcp_artifacts.contains_key(&closed));
        assert!(!orphan_path.exists());
    }

    #[test]
    fn move_view_lands_as_tab_collapses_split_follows_focused_client_and_moves_sleeping_and_non_terminal()
     {
        let scratch = tempfile::tempdir().unwrap();
        let file = scratch.path().join("lune").join("projects");
        let (core, _told) = mpsc::sync_channel(64);
        let (follower, _woken) = mpsc::sync_channel(1);
        let mut layouts = unkept_layouts(core.clone(), follower);
        layouts.store = projects::store_at(Ok(file), core);
        layouts.sleep_store = SleepStore::in_memory();

        let dir_from = Dir::parse("/w/from").unwrap();
        let dir_to = Dir::parse("/w/to").unwrap();
        let Ok(Some(Made::Project(project_from))) = layouts.store.change(Change::AddProject {
            spot: Spot::in_folder(dir_from.clone(), None),
            name: None,
        }) else {
            panic!("first project created");
        };
        let Ok(Some(Made::Project(project_to))) = layouts.store.change(Change::AddProject {
            spot: Spot::in_folder(dir_to.clone(), None),
            name: None,
        }) else {
            panic!("second project created");
        };
        let from = layouts
            .kept()
            .unwrap()
            .project_of(project_from)
            .unwrap()
            .worktrees()
            .next()
            .unwrap()
            .id();
        let to = layouts
            .kept()
            .unwrap()
            .project_of(project_to)
            .unwrap()
            .worktrees()
            .next()
            .unwrap()
            .id();

        let room = Size::of(120, 40).unwrap();
        let first = layouts.store.fresh_terminal().unwrap();
        layouts
            .store
            .change(Change::Open {
                worktree: from,
                placed: Placed::Alone,
                view: View::Terminal(Terminal::new(first, dir_from.clone(), Runs::Shell)),
                size: room,
            })
            .unwrap();
        let second = layouts.store.fresh_terminal().unwrap();
        layouts
            .store
            .change(Change::Open {
                worktree: from,
                placed: Placed::Beside {
                    at: first.view(),
                    towards: lune_domain::projects::layout::Towards::Right,
                },
                view: View::Terminal(Terminal::new(second, dir_from.clone(), Runs::Shell)),
                size: room,
            })
            .unwrap();
        let dest_existing = layouts.store.fresh_terminal().unwrap();
        layouts
            .store
            .change(Change::Open {
                worktree: to,
                placed: Placed::Alone,
                view: View::Terminal(Terminal::new(dest_existing, dir_to, Runs::Shell)),
                size: room,
            })
            .unwrap();

        let (out_follow, _rx_follow) = answers::channel(ANSWERS_MAX);
        let follower_client = layouts
            .came(Arrival {
                worktree: from,
                size: room,
                runs_in: None,
                machine: MachineId::of(1),
                again: false,
                asked_number: None,
                out: out_follow,
            })
            .unwrap();
        assert_eq!(
            layouts.clients[&follower_client].showing(),
            Some((from, Some(second.view())))
        );

        layouts.homes.mark(second);
        let changed = layouts.move_view(second.view(), to).unwrap();
        assert!(matches!(changed, Changing::Done(Outcome::Done)));
        layouts.settle();

        let projects = layouts.kept().unwrap();
        let (_, from_wt) = projects.find(from).unwrap();
        assert_eq!(from_wt.layout().tabs().len(), 1);
        assert_eq!(from_wt.layout().tabs()[0].views().count(), 1);
        let (_, to_wt) = projects.find(to).unwrap();
        assert_eq!(
            to_wt.layout().tabs().len(),
            2,
            "destination receives moved view as a new tab"
        );
        assert_eq!(to_wt.layout().tabs()[0].views().count(), 1);
        assert_eq!(to_wt.layout().tabs()[1].views().count(), 1);
        assert_eq!(
            layouts.clients[&follower_client].showing(),
            Some((to, Some(second.view())))
        );

        let sleeper = layouts.store.fresh_terminal().unwrap();
        layouts
            .store
            .change(Change::Open {
                worktree: from,
                placed: Placed::Tab,
                view: View::Terminal(Terminal::new(sleeper, dir_from, Runs::Shell)),
                size: room,
            })
            .unwrap();
        let asleep = Asleep {
            harness: Harness::ClaudeCode,
            topic: None,
            since: ReportedAt::from_parts(1_700_000_000, 0).unwrap(),
        };
        layouts.sleep_store.insert(sleeper.view(), asleep).unwrap();
        layouts.move_view(sleeper.view(), to).unwrap();
        assert!(layouts.sleep_store.contains(sleeper.view()));
        assert_eq!(
            layouts
                .kept()
                .unwrap()
                .holding_view(sleeper.view())
                .map(|(wt, _)| wt.id()),
            Some(to)
        );

        let file_view = layouts.store.fresh().unwrap();
        layouts
            .store
            .change(Change::Open {
                worktree: from,
                placed: Placed::Tab,
                view: View::File {
                    id: file_view,
                    path: lune_protocol::diff::RelativePath::parse("README.md".to_owned()).unwrap(),
                },
                size: room,
            })
            .unwrap();
        layouts.move_view(file_view, to).unwrap();
        assert_eq!(
            layouts
                .kept()
                .unwrap()
                .holding_view(file_view)
                .map(|(wt, _)| wt.id()),
            Some(to)
        );
    }

    #[test]
    fn move_view_rejects_ship_logs_and_closing_views_or_worktrees() {
        let scratch = tempfile::tempdir().unwrap();
        let (mut layouts, closing_wt, closing_view) = sleeping_worktree(scratch.path());
        let (calls, _mux) = Calls::dry();
        layouts.calls = calls;

        let dir_other = Dir::parse("/x/other").unwrap();
        let Ok(Some(Made::Project(project_other))) = layouts.store.change(Change::AddProject {
            spot: Spot::in_folder(dir_other.clone(), None),
            name: None,
        }) else {
            panic!("other project created");
        };
        let other_wt = layouts
            .kept()
            .unwrap()
            .project_of(project_other)
            .unwrap()
            .worktrees()
            .next()
            .unwrap()
            .id();
        let room = Size::of(120, 40).unwrap();
        let other_view = layouts.store.fresh_terminal().unwrap();
        layouts
            .store
            .change(Change::Open {
                worktree: other_wt,
                placed: Placed::Alone,
                view: View::Terminal(Terminal::new(other_view, dir_other.clone(), Runs::Shell)),
                size: room,
            })
            .unwrap();
        let log = layouts.store.fresh_terminal().unwrap();
        layouts
            .store
            .change(Change::Open {
                worktree: other_wt,
                placed: Placed::Tab,
                view: View::Terminal(Terminal::ship_log(log, dir_other)),
                size: room,
            })
            .unwrap();

        assert!(matches!(
            layouts.move_view(log.view(), closing_wt),
            Err(Failed::Refused(_))
        ));

        let (answer, _result) = oneshot::channel();
        layouts.heard(Command::Change {
            change: Ask::CloseWorktree {
                worktree: closing_wt,
                seen: BTreeSet::from([closing_view]),
            },
            answer,
        });
        assert!(!layouts.awaiting.shutting.is_empty());
        assert!(matches!(
            layouts.move_view(closing_view, other_wt),
            Err(Failed::Refused(_))
        ));
        assert!(matches!(
            layouts.move_view(other_view.view(), closing_wt),
            Err(Failed::Refused(_))
        ));
    }

    fn watermark_test_layouts(
        scratch: &Path,
    ) -> (
        Layouts,
        WorktreeId,
        Dir,
        mpsc::Receiver<Core>,
        mpsc::Receiver<()>,
        Box<dyn std::any::Any>,
    ) {
        let (core, told) = mpsc::sync_channel(64);
        let (follower, woken) = mpsc::sync_channel(8);
        let mut layouts = unkept_layouts(core.clone(), follower);
        let (dry_calls, keep_calls) = Calls::dry();
        layouts.calls = dry_calls;
        layouts.store = projects::store_at(Ok(scratch.join("projects")), core);
        let home_dir = scratch.join("home");
        std::fs::create_dir_all(&home_dir).unwrap();
        let home_canon = std::fs::canonicalize(&home_dir).unwrap();
        let home = Dir::parse(home_canon.to_str().unwrap()).unwrap();
        let made = layouts
            .store
            .change(Change::AddProject {
                spot: Spot::in_folder(home.clone(), None),
                name: None,
            })
            .unwrap();
        let Some(Made::Project(project)) = made else {
            panic!("adding folder makes a project");
        };
        let worktree = layouts
            .kept()
            .unwrap()
            .project_of(project)
            .unwrap()
            .worktrees()
            .next()
            .unwrap()
            .id();
        (layouts, worktree, home, told, woken, keep_calls)
    }

    fn open_shell_in_worktree(
        layouts: &mut Layouts,
        worktree: WorktreeId,
    ) -> (
        TerminalViewId,
        oneshot::Receiver<Result<OpenedTerminal, String>>,
    ) {
        let (answer, rx) = oneshot::channel();
        layouts.heard(Command::OpenTerminal {
            worktree,
            placement: TerminalPlacement::Tab,
            opens: Opens::Shell,
            name: None,
            ask: None,
            answer,
        });
        let terminal = *layouts
            .awaiting
            .making
            .keys()
            .next_back()
            .expect("OpenTerminal queues a Make call");
        (terminal, rx)
    }

    #[test]
    fn shell_that_exits_while_make_is_in_flight_ends_in_both_race_orders() {
        let scratch = tempfile::tempdir().unwrap();
        let (mut layouts, worktree, _home, _told, _woken, _keep_calls) =
            watermark_test_layouts(scratch.path());

        let mux = MuxInstance::from_raw(4242);
        let since = Instant::now();
        let whole = |mux: MuxInstance, up_to: u32| ListingScope::Whole {
            watermark: Some(PlacedWatermark::new(mux, NonZeroU32::new(up_to).unwrap())),
        };

        let (order1, mut order1_rx) = open_shell_in_worktree(&mut layouts, worktree);
        let key1 = mux_key(1);
        let mut listed1 = running(None, Some(Doing::Ready));
        listed1.tag = tag(order1.view());
        layouts.heard_listed(TerminalsListed {
            terminals: BTreeMap::from([(key1, listed1)]),
            scope: whole(mux, 1),
            since,
        });
        layouts.heard_listed(TerminalsListed {
            terminals: BTreeMap::new(),
            scope: whole(mux, 1),
            since,
        });
        layouts.heard_answer(Answer::Made {
            call: layouts.awaiting.making[&order1].call,
            terminal: order1,
            made: Ok(MadeTerminal {
                key: key1,
                mux: Some(mux),
                mcp_artifact: None,
            }),
            at: Instant::now(),
            mcp_warnings: calls::McpWarnings::default(),
        });
        assert!(order1_rx.try_recv().unwrap().is_err());
        assert!(!layouts.known.contains_key(&order1));
        assert!(
            layouts
                .kept()
                .unwrap()
                .holding_terminal(order1.view())
                .is_none(),
            "order 1: terminal listed while in flight then gone is closed on Answer::Made"
        );

        let (order2, mut order2_rx) = open_shell_in_worktree(&mut layouts, worktree);
        let key2 = mux_key(2);
        layouts.heard_answer(Answer::Made {
            call: layouts.awaiting.making[&order2].call,
            terminal: order2,
            made: Ok(MadeTerminal {
                key: key2,
                mux: Some(mux),
                mcp_artifact: None,
            }),
            at: Instant::now(),
            mcp_warnings: calls::McpWarnings::default(),
        });
        assert!(order2_rx.try_recv().unwrap().is_ok());
        assert!(layouts.known.contains_key(&order2));
        layouts.heard_listed(TerminalsListed {
            terminals: BTreeMap::new(),
            scope: ListingScope::Partial,
            since,
        });
        assert!(
            layouts.known.contains_key(&order2),
            "partial listing must not end Heard::Made terminal"
        );
        layouts.heard_listed(TerminalsListed {
            terminals: BTreeMap::new(),
            scope: ListingScope::Whole { watermark: None },
            since,
        });
        assert!(
            layouts.known.contains_key(&order2),
            "listing without placed_up_to must not end Heard::Made terminal"
        );
        layouts.heard_listed(TerminalsListed {
            terminals: BTreeMap::new(),
            scope: whole(MuxInstance::from_raw(9999), 2),
            since,
        });
        assert!(
            layouts.known.contains_key(&order2),
            "listing from a different mux instance must not end Heard::Made terminal"
        );
        layouts.heard_listed(TerminalsListed {
            terminals: BTreeMap::new(),
            scope: whole(mux, 2),
            since,
        });
        assert!(!layouts.known.contains_key(&order2));
        assert!(
            layouts
                .kept()
                .unwrap()
                .holding_terminal(order2.view())
                .is_none(),
            "order 2: covered missing terminal is closed on whole listing"
        );

        let (order2b, mut order2b_rx) = open_shell_in_worktree(&mut layouts, worktree);
        let key3 = mux_key(3);
        layouts.heard_listed(TerminalsListed {
            terminals: BTreeMap::new(),
            scope: whole(mux, 3),
            since,
        });
        layouts.heard_answer(Answer::Made {
            call: layouts.awaiting.making[&order2b].call,
            terminal: order2b,
            made: Ok(MadeTerminal {
                key: key3,
                mux: Some(mux),
                mcp_artifact: None,
            }),
            at: Instant::now(),
            mcp_warnings: calls::McpWarnings::default(),
        });
        assert!(order2b_rx.try_recv().unwrap().is_err());
        assert!(!layouts.known.contains_key(&order2b));
        assert!(
            layouts
                .kept()
                .unwrap()
                .holding_terminal(order2b.view())
                .is_none(),
            "order 2b: terminal placed and closed between snapshots is closed on Answer::Made"
        );

        let (cross_mux, mut cross_mux_rx) = open_shell_in_worktree(&mut layouts, worktree);
        let new_mux = MuxInstance::from_raw(5353);
        layouts.heard_answer(Answer::Made {
            call: layouts.awaiting.making[&cross_mux].call,
            terminal: cross_mux,
            made: Ok(MadeTerminal {
                key: mux_key(1),
                mux: Some(new_mux),
                mcp_artifact: None,
            }),
            at: Instant::now(),
            mcp_warnings: calls::McpWarnings::default(),
        });
        assert!(cross_mux_rx.try_recv().unwrap().is_ok());
        assert!(
            layouts.known.contains_key(&cross_mux),
            "stale watermark from old mux instance must not end terminal made in new mux"
        );
    }

    #[test]
    fn restored_shell_covered_by_watermark_closes_without_retrying() {
        let scratch = tempfile::tempdir().unwrap();
        let (mut layouts, worktree, _home, _told, _woken, _keep_calls) =
            watermark_test_layouts(scratch.path());
        let (terminal, _open_rx) = open_shell_in_worktree(&mut layouts, worktree);
        let call = layouts.awaiting.making[&terminal].call;
        layouts.awaiting.making.insert(
            terminal,
            Making {
                call,
                then: OnMade::Restore(
                    Restoring {
                        terminal,
                        inner: UNSHOWN_SIZE,
                        restore: None,
                        care: Aftercare {
                            forget_home: false,
                            clear_resume: false,
                            ran: None,
                        },
                        continue_plan: Some(ContinuePlan::Deliver(ContinueSpec {
                            label: "claude in home".to_owned(),
                            program: "claude".to_owned(),
                            harness: Some(Harness::ClaudeCode),
                        })),
                    },
                    Remaker::Round,
                ),
            },
        );

        let mux = MuxInstance::from_raw(7777);
        let since = Instant::now();
        layouts.heard_listed(TerminalsListed {
            terminals: BTreeMap::new(),
            scope: ListingScope::Whole {
                watermark: Some(PlacedWatermark::new(mux, NonZeroU32::new(5).unwrap())),
            },
            since,
        });

        layouts.heard_answer(Answer::Made {
            call,
            terminal,
            made: Ok(MadeTerminal {
                key: mux_key(5),
                mux: Some(mux),
                mcp_artifact: None,
            }),
            at: Instant::now(),
            mcp_warnings: calls::McpWarnings::default(),
        });
        assert!(!layouts.known.contains_key(&terminal));
        assert!(
            layouts
                .kept()
                .unwrap()
                .holding_terminal(terminal.view())
                .is_none(),
            "restored shell already covered and missing closes cleanly"
        );
        assert!(
            layouts.restore_round.is_empty() && !layouts.awaiting.makes(terminal),
            "covered restored shell schedules no retry"
        );
        assert!(
            layouts.agent_restart_wave.is_none(),
            "agent restart wave finishes once the last covered restored shell ends"
        );
        let _ = worktree;
    }

    #[test]
    fn adopted_shell_carries_mux_and_ends_when_covered_by_watermark() {
        let scratch = tempfile::tempdir().unwrap();
        let (mut layouts, worktree, _home, _told, _woken, _keep_calls) =
            watermark_test_layouts(scratch.path());
        let mux = MuxInstance::from_raw(6161);
        let since = Instant::now();

        let (later_exit, _rx1) = open_shell_in_worktree(&mut layouts, worktree);
        layouts.awaiting.making.remove(&later_exit);
        let key1 = mux_key(1);
        layouts.adopt(
            BTreeMap::from([(later_exit.view(), later_exit)]),
            Ok(ListedTags {
                tags: vec![(tag(later_exit.view()), key1)],
                mux: Some(mux),
            }),
        );
        assert!(layouts.known.contains_key(&later_exit));
        layouts.heard_listed(TerminalsListed {
            terminals: BTreeMap::new(),
            scope: ListingScope::Whole {
                watermark: Some(PlacedWatermark::new(mux, NonZeroU32::new(1).unwrap())),
            },
            since,
        });
        assert!(
            !layouts.known.contains_key(&later_exit),
            "adopted shell carries mux and ends on covered whole listing"
        );
        assert!(
            layouts
                .kept()
                .unwrap()
                .holding_terminal(later_exit.view())
                .is_none(),
            "adopted shell that exited is closed from its layout"
        );

        let (already_gone, _rx2) = open_shell_in_worktree(&mut layouts, worktree);
        layouts.awaiting.making.remove(&already_gone);
        let key2 = mux_key(2);
        layouts.heard_listed(TerminalsListed {
            terminals: BTreeMap::new(),
            scope: ListingScope::Whole {
                watermark: Some(PlacedWatermark::new(mux, NonZeroU32::new(2).unwrap())),
            },
            since,
        });
        layouts.adopt(
            BTreeMap::from([(already_gone.view(), already_gone)]),
            Ok(ListedTags {
                tags: vec![(tag(already_gone.view()), key2)],
                mux: Some(mux),
            }),
        );
        assert!(
            !layouts.known.contains_key(&already_gone),
            "adopted shell already covered and missing does not enter known"
        );
        assert!(
            layouts.restore_round.is_empty(),
            "adopted shell already covered and missing is not re-queued for restore"
        );
        assert!(
            layouts
                .kept()
                .unwrap()
                .holding_terminal(already_gone.view())
                .is_none(),
            "adopted shell already covered and missing is closed from its layout"
        );
    }

    #[test]
    fn covered_missing_make_reports_error_to_flow_orchestrator_revive_and_backs_off_ship_log() {
        let scratch = tempfile::tempdir().unwrap();
        let (mut layouts, worktree, _home, _told, _woken, _keep_calls) =
            watermark_test_layouts(scratch.path());
        let mux = MuxInstance::from_raw(8181);
        let since = Instant::now();
        layouts.heard_listed(TerminalsListed {
            terminals: BTreeMap::new(),
            scope: ListingScope::Whole {
                watermark: Some(PlacedWatermark::new(mux, NonZeroU32::new(10).unwrap())),
            },
            since,
        });

        let (flow_terminal, _rx) = open_shell_in_worktree(&mut layouts, worktree);
        let flow_call = layouts.awaiting.making[&flow_terminal].call;
        let (flow_tx, mut flow_rx) = oneshot::channel();
        layouts.awaiting.making.insert(
            flow_terminal,
            Making {
                call: flow_call,
                then: OnMade::Open(
                    Opening {
                        terminal: flow_terminal,
                        inner: UNSHOWN_SIZE,
                    },
                    Opener::Flow {
                        replaces: None,
                        answer: flow_tx,
                    },
                ),
            },
        );
        layouts.heard_answer(Answer::Made {
            call: flow_call,
            terminal: flow_terminal,
            made: Ok(MadeTerminal {
                key: mux_key(1),
                mux: Some(mux),
                mcp_artifact: None,
            }),
            at: Instant::now(),
            mcp_warnings: calls::McpWarnings::default(),
        });
        assert!(
            flow_rx.try_recv().unwrap().is_err(),
            "flow opener receives Err instead of a closed ViewId"
        );

        let (found_terminal, _rx) = open_shell_in_worktree(&mut layouts, worktree);
        let found_call = layouts.awaiting.making[&found_terminal].call;
        let (found_tx, mut found_rx) = oneshot::channel();
        layouts.awaiting.making.insert(
            found_terminal,
            Making {
                call: found_call,
                then: OnMade::Open(
                    Opening {
                        terminal: found_terminal,
                        inner: UNSHOWN_SIZE,
                    },
                    Opener::Change(ChangeOpens::Found(worktree), found_tx),
                ),
            },
        );
        layouts.heard_answer(Answer::Made {
            call: found_call,
            terminal: found_terminal,
            made: Ok(MadeTerminal {
                key: mux_key(2),
                mux: Some(mux),
                mcp_artifact: None,
            }),
            at: Instant::now(),
            mcp_warnings: calls::McpWarnings::default(),
        });
        assert!(
            matches!(
                found_rx.try_recv().unwrap(),
                Ok(Changed {
                    outcome: Outcome::Found {
                        opened: Some(projects::Opened::Unopened(_)),
                        ..
                    },
                    ..
                })
            ),
            "ChangeOpens::Found reports Unopened instead of a closed ViewId"
        );

        let (revive_terminal, _rx) = open_shell_in_worktree(&mut layouts, worktree);
        let revive_call = layouts.awaiting.making[&revive_terminal].call;
        let (revive_tx, mut revive_rx) = oneshot::channel();
        let entry = layouts
            .snapshot_view(revive_terminal.view(), CloseSource::Ended(None))
            .unwrap();
        layouts.awaiting.making.insert(
            revive_terminal,
            Making {
                call: revive_call,
                then: OnMade::Restore(
                    Restoring {
                        terminal: revive_terminal,
                        inner: UNSHOWN_SIZE,
                        restore: None,
                        care: Aftercare {
                            forget_home: false,
                            clear_resume: false,
                            ran: None,
                        },
                        continue_plan: None,
                    },
                    Remaker::Revive(
                        Box::new(Revival {
                            entry,
                            worktree: RevivedWorktree::Existing(worktree),
                            staged: false,
                        }),
                        revive_tx,
                    ),
                ),
            },
        );
        layouts.heard_answer(Answer::Made {
            call: revive_call,
            terminal: revive_terminal,
            made: Ok(MadeTerminal {
                key: mux_key(3),
                mux: Some(mux),
                mcp_artifact: None,
            }),
            at: Instant::now(),
            mcp_warnings: calls::McpWarnings::default(),
        });
        assert!(
            matches!(revive_rx.try_recv().unwrap(), Err(Failed::Refused(_))),
            "Remaker::Revive reports Refused instead of a closed ViewId"
        );

        let (orch_terminal, _rx) = open_shell_in_worktree(&mut layouts, worktree);
        let orch_call = layouts.awaiting.making[&orch_terminal].call;
        let project = layouts.kept().unwrap().find(worktree).unwrap().0.id();
        let (orch_tx, mut orch_rx) = oneshot::channel();
        layouts.awaiting.making.insert(
            orch_terminal,
            Making {
                call: orch_call,
                then: OnMade::Open(
                    Opening {
                        terminal: orch_terminal,
                        inner: UNSHOWN_SIZE,
                    },
                    Opener::Orchestrator {
                        opened: crate::orchestrators::OpenedOrchestrator {
                            project,
                            project_name: "home".to_owned(),
                            worktree,
                            view: orch_terminal.view(),
                            role: lune_domain::projects::Role::ProjectOrchestrator,
                            created: true,
                            replaced: None,
                        },
                        answer: orch_tx,
                    },
                ),
            },
        );
        layouts.heard_answer(Answer::Made {
            call: orch_call,
            terminal: orch_terminal,
            made: Ok(MadeTerminal {
                key: mux_key(4),
                mux: Some(mux),
                mcp_artifact: None,
            }),
            at: Instant::now(),
            mcp_warnings: calls::McpWarnings::default(),
        });
        assert!(
            orch_rx.try_recv().unwrap().is_err(),
            "orchestrator opener receives Err instead of registering a closed ViewId"
        );

        let log = layouts.ship_log(worktree).unwrap();
        let shipped_call = layouts.awaiting.making[&log].call;
        layouts.heard_answer(Answer::Made {
            call: shipped_call,
            terminal: log,
            made: Ok(MadeTerminal {
                key: mux_key(5),
                mux: Some(mux),
                mcp_artifact: None,
            }),
            at: Instant::now(),
            mcp_warnings: calls::McpWarnings::default(),
        });
        assert_eq!(
            layouts.restore_attempts.failures.get(&log.view()).copied(),
            Some(1),
            "ship log covered missing before RESTORE_SETTLE charges a crash attempt instead of resetting backoff"
        );
    }

    #[test]
    fn flow_exit_is_delivered_once_when_ended_listing_precedes_make_adopt_or_tag_match() {
        let scratch = tempfile::tempdir().unwrap();
        let (mut layouts, _) = flow_layouts(scratch.path());
        let (dry_calls, _keep_calls) = Calls::dry();
        layouts.calls = dry_calls;
        let home_dir = scratch.path().join("home");
        std::fs::create_dir_all(&home_dir).unwrap();
        let home_canon = std::fs::canonicalize(&home_dir).unwrap();
        let home = Dir::parse(home_canon.to_str().unwrap()).unwrap();
        let Some(Made::Project(project)) = layouts
            .store
            .change(Change::AddProject {
                spot: Spot::in_folder(home, None),
                name: None,
            })
            .unwrap()
        else {
            panic!("adding folder makes a project");
        };
        let worktree = layouts
            .kept()
            .unwrap()
            .project_of(project)
            .unwrap()
            .worktrees()
            .next()
            .unwrap()
            .id();
        let (flows_tx, flows_rx) = mpsc::sync_channel(8);
        layouts.heard(Command::AttachFlows(flows_tx));

        let mux = MuxInstance::from_raw(9191);
        let since = Instant::now();
        let whole = |up_to: u32| ListingScope::Whole {
            watermark: Some(PlacedWatermark::new(mux, NonZeroU32::new(up_to).unwrap())),
        };
        let ended_terminal = |terminal: TerminalViewId, code: i32| {
            let mut item = listed(Is::Ended {
                exit: lune_domain::flows::TerminalExit::Code(code),
                statuses: lune_protocol::program_status::EndedProgramStatuses::default(),
            });
            item.tag = tag(terminal.view());
            item
        };

        let (flow_terminal, _rx) = open_shell_in_worktree(&mut layouts, worktree);
        let flow_call = layouts.awaiting.making[&flow_terminal].call;
        let (flow_tx, mut flow_rx) = oneshot::channel();
        layouts.awaiting.making.insert(
            flow_terminal,
            Making {
                call: flow_call,
                then: OnMade::Open(
                    Opening {
                        terminal: flow_terminal,
                        inner: UNSHOWN_SIZE,
                    },
                    Opener::Flow {
                        replaces: None,
                        answer: flow_tx,
                    },
                ),
            },
        );
        let key1 = mux_key(1);
        layouts.heard_listed(TerminalsListed {
            terminals: BTreeMap::from([(key1, ended_terminal(flow_terminal, 0))]),
            scope: whole(1),
            since,
        });
        assert!(
            flows_rx.try_recv().is_err(),
            "in-flight make is not yet known during heard_listed"
        );
        layouts.heard_answer(Answer::Made {
            call: flow_call,
            terminal: flow_terminal,
            made: Ok(MadeTerminal {
                key: key1,
                mux: Some(mux),
                mcp_artifact: None,
            }),
            at: Instant::now(),
            mcp_warnings: calls::McpWarnings::default(),
        });
        assert_eq!(flow_rx.try_recv().unwrap(), Ok(flow_terminal.view()));
        assert!(matches!(
            flows_rx.try_recv(),
            Ok(crate::flows::Command::TerminalExited {
                view,
                exit: lune_domain::flows::TerminalExit::Code(0),
            }) if view == flow_terminal.view()
        ));
        layouts.heard_listed(TerminalsListed {
            terminals: BTreeMap::from([(key1, ended_terminal(flow_terminal, 0))]),
            scope: whole(1),
            since,
        });
        assert!(
            flows_rx.try_recv().is_err(),
            "subsequent listing does not duplicate already-delivered flow exit"
        );

        let (adopted_terminal, _rx) = open_shell_in_worktree(&mut layouts, worktree);
        layouts.awaiting.making.remove(&adopted_terminal);
        let key2 = mux_key(2);
        layouts.heard_listed(TerminalsListed {
            terminals: BTreeMap::from([
                (key1, ended_terminal(flow_terminal, 0)),
                (
                    key2,
                    listed(Is::Ended {
                        exit: lune_domain::flows::TerminalExit::Code(1),
                        statuses: lune_protocol::program_status::EndedProgramStatuses::default(),
                    }),
                ),
            ]),
            scope: whole(2),
            since,
        });
        assert!(flows_rx.try_recv().is_err());
        layouts.adopt(
            BTreeMap::from([(adopted_terminal.view(), adopted_terminal)]),
            Ok(ListedTags {
                tags: vec![(tag(adopted_terminal.view()), key2)],
                mux: Some(mux),
            }),
        );
        assert!(matches!(
            flows_rx.try_recv(),
            Ok(crate::flows::Command::TerminalExited {
                view,
                exit: lune_domain::flows::TerminalExit::Code(1),
            }) if view == adopted_terminal.view()
        ));

        let (tag_terminal, _rx) = open_shell_in_worktree(&mut layouts, worktree);
        let key3 = mux_key(3);
        layouts.heard_listed(TerminalsListed {
            terminals: BTreeMap::from([
                (key1, ended_terminal(flow_terminal, 0)),
                (key2, ended_terminal(adopted_terminal, 1)),
                (key3, ended_terminal(tag_terminal, 2)),
            ]),
            scope: whole(3),
            since,
        });
        assert!(flows_rx.try_recv().is_err());
        layouts.awaiting.making.remove(&tag_terminal);
        layouts.heard_listed(TerminalsListed {
            terminals: BTreeMap::from([
                (key1, ended_terminal(flow_terminal, 0)),
                (key2, ended_terminal(adopted_terminal, 1)),
                (key3, ended_terminal(tag_terminal, 2)),
            ]),
            scope: whole(3),
            since,
        });
        assert!(matches!(
            flows_rx.try_recv(),
            Ok(crate::flows::Command::TerminalExited {
                view,
                exit: lune_domain::flows::TerminalExit::Code(2),
            }) if view == tag_terminal.view()
        ));
        layouts.heard_listed(TerminalsListed {
            terminals: BTreeMap::from([
                (key1, ended_terminal(flow_terminal, 0)),
                (key2, ended_terminal(adopted_terminal, 1)),
                (key3, ended_terminal(tag_terminal, 2)),
            ]),
            scope: whole(3),
            since,
        });
        assert!(flows_rx.try_recv().is_err());
    }

    #[test]
    fn read_runs_with_index_batches_32_changed_terminals_out_of_256_and_preserves_unkept() {
        let scratch = tempfile::tempdir().unwrap();
        let work_dir = scratch.path().join("work");
        fs::create_dir_all(&work_dir).unwrap();
        let home = Dir::parse(work_dir.to_str().unwrap()).unwrap();
        let (mut layouts, terminals, _told) =
            kept_layouts_with_terminals(scratch.path(), 32, &home);
        let resume_file = scratch.path().join("resume").join("records.json");
        let (mut resume_store, warning) = ResumeStore::open_at(resume_file.clone());
        assert_eq!(warning, None);

        let uid = rustix::process::getuid().as_raw();
        let mut seed_batch = BTreeMap::new();
        for (idx, &(terminal, key)) in terminals.iter().enumerate() {
            let pid = u32::try_from(1000 + idx).unwrap();
            let sid = format!("00000000-0000-0000-0000-{idx:012}");
            let record = OwnedResumeRecord::try_for_current_user(ResumeRecord::new(
                lune_protocol::program_resume::ProcessPid::new(pid).unwrap(),
                lune_protocol::program_resume::ProcStart::parse("1".to_owned()).unwrap(),
                uid,
                lune_protocol::program_resume::ProcessName::from_os("claude"),
                None,
                None,
                lune_protocol::program_resume::ProcessPlacement::ShellHosted,
                ResumeArgv::parse(vec!["claude".to_owned(), "--resume".to_owned(), sid]).unwrap(),
                Some(ResumeCwdSource::Explicit(
                    lune_protocol::program_resume::ResumeCwd::parse(work_dir.to_str().unwrap())
                        .unwrap(),
                )),
                ReportedAt::from_parts(1_800_000_000 + u64::try_from(idx).unwrap(), 0).unwrap(),
            ))
            .unwrap();
            seed_batch.insert(
                terminal.view(),
                BatchChange::Upsert {
                    source: RecordSource::Osc7577,
                    record,
                    was_working: false,
                },
            );
            let next_sid = format!("11111111-1111-1111-1111-{idx:012}");
            layouts.listed.insert(
                key,
                running_with_pids(
                    pid,
                    pid,
                    &["claude"],
                    work_dir.to_str().unwrap(),
                    Some(osc_resumes(pid, work_dir.to_str().unwrap(), &next_sid)),
                ),
            );
        }
        for idx in 32u64..256u64 {
            let raw_id = 10_000 + idx;
            let sid = format!("22222222-2222-2222-2222-{idx:012}");
            let record = OwnedResumeRecord::try_for_current_user(ResumeRecord::new(
                lune_protocol::program_resume::ProcessPid::new(5000).unwrap(),
                lune_protocol::program_resume::ProcStart::parse("1".to_owned()).unwrap(),
                uid,
                lune_protocol::program_resume::ProcessName::from_os("claude"),
                None,
                None,
                lune_protocol::program_resume::ProcessPlacement::ShellHosted,
                ResumeArgv::parse(vec!["claude".to_owned(), "--resume".to_owned(), sid]).unwrap(),
                Some(ResumeCwdSource::Explicit(
                    lune_protocol::program_resume::ResumeCwd::parse(work_dir.to_str().unwrap())
                        .unwrap(),
                )),
                ReportedAt::from_parts(1_800_000_000 + idx, 0).unwrap(),
            ))
            .unwrap();
            seed_batch.insert(
                ViewId::of(raw_id).unwrap(),
                BatchChange::Upsert {
                    source: RecordSource::Osc7577,
                    record,
                    was_working: false,
                },
            );
        }
        resume_store.apply_batch(seed_batch).unwrap();
        assert_eq!(resume_store.all().unwrap().len(), 256);
        layouts.resume_store = resume_store;

        let now = Instant::now();
        let mut index = layouts.build_sweep_index_with_parent(&[], |_| None);
        layouts.read_runs_with_index(&mut index, now);

        let (reloaded, warning) = ResumeStore::open_at(resume_file.clone());
        assert_eq!(warning, None);
        assert_eq!(reloaded.all().unwrap().len(), 256);
        for (idx, &(terminal, _)) in terminals.iter().enumerate() {
            let expected_sid = format!("11111111-1111-1111-1111-{idx:012}");
            let stored = reloaded.get(terminal.view()).unwrap();
            assert_eq!(
                stored.record.as_record().argv().words(),
                ["claude", "--resume", expected_sid.as_str()]
            );
        }

        let external = br#"{"version":1,"records":{}}"#;
        fs::write(&resume_file, external).unwrap();
        layouts.read_runs_with_index(&mut index, now);
        assert_eq!(layouts.resume_store.unkept(), None);

        let (t0, k0) = terminals[0];
        layouts.listed.insert(
            k0,
            running_with_pids(
                1000,
                1000,
                &["claude"],
                work_dir.to_str().unwrap(),
                Some(osc_resumes(
                    1000,
                    work_dir.to_str().unwrap(),
                    "33333333-3333-3333-3333-000000000000",
                )),
            ),
        );
        layouts.read_runs_with_index(&mut index, now);
        assert!(layouts.resume_store.unkept().is_some());
        assert_eq!(fs::read(&resume_file).unwrap(), external);
        assert!(layouts.resume_store.get(t0.view()).is_none());
    }

    #[test]
    fn stale_sweep_snapshot_is_rejected_after_terminal_closes_or_rekeys() {
        let scratch = tempfile::tempdir().unwrap();
        let work_dir = scratch.path().join("work");
        let moved_dir = scratch.path().join("moved");
        fs::create_dir_all(&work_dir).unwrap();
        fs::create_dir_all(&moved_dir).unwrap();
        let home = Dir::parse(work_dir.to_str().unwrap()).unwrap();
        let (mut layouts, terminals, _told) = kept_layouts_with_terminals(scratch.path(), 2, &home);

        let (t1, k1) = terminals[0];
        let (t2, k2) = terminals[1];
        let sid1 = "11111111-1111-1111-1111-111111111111";
        let sid2 = "22222222-2222-2222-2222-222222222222";

        layouts.listed.insert(
            k1,
            running_with_pids(
                1000,
                1001,
                &["claude"],
                moved_dir.to_str().unwrap(),
                Some(osc_resumes(1001, work_dir.to_str().unwrap(), sid1)),
            ),
        );
        layouts.listed.insert(
            k2,
            running_with_pids(
                2000,
                2001,
                &["claude"],
                moved_dir.to_str().unwrap(),
                Some(osc_resumes(2001, work_dir.to_str().unwrap(), sid2)),
            ),
        );

        let facts = SleepFacts {
            agents: vec![
                test_agent(
                    1001,
                    Harness::Codex,
                    sid1,
                    work_dir.to_str().unwrap(),
                    ActiveStatus::Done { message: None },
                    None,
                ),
                test_agent(
                    2001,
                    Harness::Codex,
                    sid2,
                    work_dir.to_str().unwrap(),
                    ActiveStatus::Done { message: None },
                    None,
                ),
            ],
            topics: BTreeMap::new(),
            flow_views: BTreeSet::new(),
            orchestrator_views: BTreeSet::new(),
        };
        let parents = HashMap::from([
            (1001, Some(1000)),
            (1000, Some(1)),
            (2001, Some(2000)),
            (2000, Some(1)),
        ]);

        let now = Instant::now();
        let input = layouts.build_sweep_probe_input();
        let snapshot = run_sweep_probes(
            input,
            facts,
            now,
            |pid| parents.get(&pid).copied().flatten(),
            |_| Vec::new(),
        );

        layouts.known.remove(&t1);
        layouts.listed.remove(&k1);

        let k2_new = TerminalKey {
            id: 99.try_into().unwrap(),
            made: OwnMade::from_nanos(99),
        };
        layouts.known.get_mut(&t2).unwrap().key = k2_new;
        layouts.listed.remove(&k2);
        layouts.listed.insert(
            k2_new,
            running_with_pids(2000, 2000, &["bash"], work_dir.to_str().unwrap(), None),
        );

        layouts.apply_sweep_snapshot(snapshot, now);

        assert!(layouts.resume_store.get(t1.view()).is_none());
        assert!(layouts.resume_store.get(t2.view()).is_none());
        assert!(!layouts.sleep_store.contains(t1.view()));
        assert!(!layouts.sleep_store.contains(t2.view()));
        let projects = layouts.kept().unwrap();
        let (_, held2) = projects.holding_terminal(t2.view()).unwrap();
        assert_eq!(held2.folder().as_str(), work_dir.to_str().unwrap());
    }

    #[test]
    fn periodic_sweep_skips_when_worker_is_already_in_flight() {
        let scratch = tempfile::tempdir().unwrap();
        let work_dir = scratch.path().join("work");
        fs::create_dir_all(&work_dir).unwrap();
        let home = Dir::parse(work_dir.to_str().unwrap()).unwrap();
        let (mut layouts, _terminals, told) = kept_layouts_with_terminals(scratch.path(), 1, &home);
        while told.try_recv().is_ok() {}

        layouts.sweep_in_flight = true;
        layouts.sweep_runs_and_sleep();
        assert!(told.try_recv().is_err());
        assert!(layouts.sweep_in_flight);
    }

    #[test]
    fn sweep_worker_guard_reports_panic_distinctly_and_finish_sweep_clears_in_flight() {
        let scratch = tempfile::tempdir().unwrap();
        let work_dir = scratch.path().join("work");
        fs::create_dir_all(&work_dir).unwrap();
        let home = Dir::parse(work_dir.to_str().unwrap()).unwrap();
        let (mut layouts, _terminals, _told) =
            kept_layouts_with_terminals(scratch.path(), 1, &home);
        let (tx, rx) = mpsc::sync_channel(4);
        {
            let _guard = SweepWorkerGuard { tx: Some(tx) };
        }
        let Command::SweepFinished(outcome) = rx.recv().unwrap() else {
            panic!("expected SweepFinished command");
        };
        assert!(matches!(outcome, SweepWorkerOutcome::WorkerFailed));

        layouts.sweep_in_flight = true;
        layouts.finish_sweep(outcome);
        assert!(!layouts.sweep_in_flight);
    }

    #[test]
    fn stale_front_pid_prevents_stale_sleep_and_preserves_idle_history() {
        let scratch = tempfile::tempdir().unwrap();
        let work_dir = scratch.path().join("work");
        fs::create_dir_all(&work_dir).unwrap();
        let home = Dir::parse(work_dir.to_str().unwrap()).unwrap();
        let (mut layouts, terminals, _told) = kept_layouts_with_terminals(scratch.path(), 1, &home);
        layouts.sleep_config = SleepConfig::Enabled {
            after: SleepAfter::from_secs(60).unwrap(),
        };
        let (t1, k1) = terminals[0];
        let sid1 = "11111111-1111-1111-1111-111111111111";
        layouts.listed.insert(
            k1,
            running_with_pids(
                1000,
                1001,
                &["claude"],
                work_dir.to_str().unwrap(),
                Some(osc_resumes(1001, work_dir.to_str().unwrap(), sid1)),
            ),
        );
        let parents = HashMap::from([(1001, Some(1000)), (1000, Some(1)), (1002, Some(1000))]);
        let make_facts = |status: ActiveStatus| SleepFacts {
            agents: vec![test_agent(
                1001,
                Harness::Codex,
                sid1,
                work_dir.to_str().unwrap(),
                status,
                None,
            )],
            topics: BTreeMap::new(),
            flow_views: BTreeSet::new(),
            orchestrator_views: BTreeSet::new(),
        };

        let t0 = Instant::now();
        let working_snap = run_sweep_probes(
            layouts.build_sweep_probe_input(),
            make_facts(ActiveStatus::Working),
            t0,
            |pid| parents.get(&pid).copied().flatten(),
            |_| Vec::new(),
        );
        layouts.apply_sweep_snapshot(working_snap, t0);
        assert!(layouts.idle_tracker.saw_working(
            t1,
            k1,
            crate::process::AgentPid::new(1001).unwrap()
        ));

        let t_idle = t0 + Duration::from_secs(10);
        let idle_snap = run_sweep_probes(
            layouts.build_sweep_probe_input(),
            make_facts(ActiveStatus::Done { message: None }),
            t_idle,
            |pid| parents.get(&pid).copied().flatten(),
            |_| Vec::new(),
        );
        layouts.apply_sweep_snapshot(idle_snap, t_idle);

        let t_due = t_idle + Duration::from_secs(90);
        let due_snap = run_sweep_probes(
            layouts.build_sweep_probe_input(),
            make_facts(ActiveStatus::Done { message: None }),
            t_due,
            |pid| parents.get(&pid).copied().flatten(),
            |_| Vec::new(),
        );

        layouts.listed.insert(
            k1,
            running_with_pids(
                1000,
                1002,
                &["vim"],
                work_dir.to_str().unwrap(),
                Some(osc_resumes(1001, work_dir.to_str().unwrap(), sid1)),
            ),
        );
        layouts.apply_sweep_snapshot(due_snap, t_due);

        assert!(layouts.known.contains_key(&t1));
        assert!(!layouts.awaiting.sleeps(t1));
        assert!(layouts.idle_tracker.saw_working(
            t1,
            k1,
            crate::process::AgentPid::new(1001).unwrap()
        ));
    }

    #[test]
    fn concurrent_full_read_runs_and_reload_resume_invalidate_stale_sweep_runs() {
        let scratch = tempfile::tempdir().unwrap();
        let work_dir = scratch.path().join("work");
        fs::create_dir_all(&work_dir).unwrap();
        let home = Dir::parse(work_dir.to_str().unwrap()).unwrap();
        let (mut layouts, terminals, _told) = kept_layouts_with_terminals(scratch.path(), 1, &home);
        let (t1, k1) = terminals[0];
        let sid1 = "11111111-1111-1111-1111-111111111111";
        layouts.listed.insert(
            k1,
            running_with_pids(
                1000,
                1001,
                &["claude"],
                work_dir.to_str().unwrap(),
                Some(osc_resumes(1001, work_dir.to_str().unwrap(), sid1)),
            ),
        );
        let parents = HashMap::from([(1001, Some(1000)), (1000, Some(1))]);
        let now = Instant::now();

        let stale_facts = SleepFacts {
            agents: vec![test_agent(
                1001,
                Harness::Codex,
                sid1,
                work_dir.to_str().unwrap(),
                ActiveStatus::Done { message: None },
                None,
            )],
            topics: BTreeMap::new(),
            flow_views: BTreeSet::new(),
            orchestrator_views: BTreeSet::new(),
        };
        let stale_snap = run_sweep_probes(
            layouts.build_sweep_probe_input(),
            stale_facts,
            now,
            |pid| parents.get(&pid).copied().flatten(),
            |_| Vec::new(),
        );

        let working_agents = vec![test_agent(
            1001,
            Harness::Codex,
            sid1,
            work_dir.to_str().unwrap(),
            ActiveStatus::Working,
            None,
        )];
        let mut index = layouts.build_sweep_index_with_parent(&working_agents, |pid| {
            parents.get(&pid).copied().flatten()
        });
        layouts.read_runs_with_index(&mut index, now);
        assert!(layouts.resume_store.get(t1.view()).unwrap().was_working);

        layouts.apply_sweep_snapshot(stale_snap, now);
        assert!(layouts.resume_store.get(t1.view()).unwrap().was_working);

        let reload_snap = run_sweep_probes(
            layouts.build_sweep_probe_input(),
            SleepFacts {
                agents: vec![test_agent(
                    1001,
                    Harness::Codex,
                    sid1,
                    work_dir.to_str().unwrap(),
                    ActiveStatus::Done { message: None },
                    None,
                )],
                topics: BTreeMap::new(),
                flow_views: BTreeSet::new(),
                orchestrator_views: BTreeSet::new(),
            },
            now,
            |pid| parents.get(&pid).copied().flatten(),
            |_| Vec::new(),
        );
        layouts.resume_config_gen = layouts.resume_config_gen.wrapping_add(1);
        layouts.apply_sweep_snapshot(reload_snap, now);
        assert!(layouts.resume_store.get(t1.view()).unwrap().was_working);
    }

    #[test]
    fn apply_probed_runs_still_cleans_up_ended_terminal_resume_record() {
        let scratch = tempfile::tempdir().unwrap();
        let work_dir = scratch.path().join("work");
        fs::create_dir_all(&work_dir).unwrap();
        let home = Dir::parse(work_dir.to_str().unwrap()).unwrap();
        let (mut layouts, terminals, _told) = kept_layouts_with_terminals(scratch.path(), 1, &home);
        let (t1, k1) = terminals[0];
        let sid1 = "11111111-1111-1111-1111-111111111111";
        let record = OwnedResumeRecord::try_for_current_user(
            osc_resumes(1001, work_dir.to_str().unwrap(), sid1)
                .chosen()
                .clone(),
        )
        .unwrap();
        layouts
            .resume_store
            .upsert(t1.view(), RecordSource::Osc7577, record)
            .unwrap();
        assert!(layouts.resume_store.get(t1.view()).is_some());

        let mut ended = listed(Is::Ended {
            exit: lune_domain::flows::TerminalExit::Code(0),
            statuses: lune_protocol::program_status::EndedProgramStatuses::default(),
        });
        ended.cwd = Some(Cwd::parse(work_dir.to_str().unwrap()).unwrap());
        layouts.listed.insert(k1, ended);
        let now = Instant::now();
        let snap = run_sweep_probes(
            layouts.build_sweep_probe_input(),
            SleepFacts {
                agents: Vec::new(),
                topics: BTreeMap::new(),
                flow_views: BTreeSet::new(),
                orchestrator_views: BTreeSet::new(),
            },
            now,
            |_| None,
            |_| Vec::new(),
        );
        layouts.apply_sweep_snapshot(snap, now);
        assert!(layouts.resume_store.get(t1.view()).is_none());
    }

    #[test]
    fn read_runs_for_scopes_synchronous_lookup_to_closing_terminals() {
        let scratch = tempfile::tempdir().unwrap();
        let work_dir = scratch.path().join("work");
        fs::create_dir_all(&work_dir).unwrap();
        let home = Dir::parse(work_dir.to_str().unwrap()).unwrap();
        let (mut layouts, terminals, _told) = kept_layouts_with_terminals(scratch.path(), 2, &home);
        let (t1, k1) = terminals[0];
        let (t2, k2) = terminals[1];
        layouts.listed.insert(
            k1,
            running_with_pids(
                1000,
                1001,
                &["claude"],
                work_dir.to_str().unwrap(),
                Some(osc_resumes(
                    1001,
                    work_dir.to_str().unwrap(),
                    "11111111-1111-1111-1111-111111111111",
                )),
            ),
        );
        layouts.listed.insert(
            k2,
            running_with_pids(
                2000,
                2001,
                &["claude"],
                work_dir.to_str().unwrap(),
                Some(osc_resumes(
                    2001,
                    work_dir.to_str().unwrap(),
                    "22222222-2222-2222-2222-222222222222",
                )),
            ),
        );

        let only = BTreeSet::from([t1]);
        let now = Instant::now();
        let mut index = layouts.build_sweep_index_scoped(&[], Some(&only), |_| None);
        layouts.read_runs_with_index_scoped(&mut index, Some(&only), now);

        assert!(layouts.resume_store.get(t1.view()).is_some());
        assert!(layouts.resume_store.get(t2.view()).is_none());
    }

    fn showing_client(
        layouts: &mut Layouts,
        worktree: WorktreeId,
    ) -> (
        ClientId,
        answers::Receiver<Result<api::ShowResponse, ShowEnded>>,
    ) {
        let (out, rx) = answers::channel(64);
        let client = layouts
            .came(Arrival {
                worktree,
                size: UNSHOWN_SIZE,
                runs_in: None,
                machine: None,
                again: false,
                asked_number: None,
                out,
            })
            .unwrap();
        (client, rx)
    }

    #[test]
    fn non_terminal_view_openers_open_focus_and_refocus_singletons() {
        let scratch = tempfile::tempdir().unwrap();
        let work_dir = scratch.path().join("work");
        fs::create_dir_all(&work_dir).unwrap();
        let home = Dir::parse(work_dir.to_str().unwrap()).unwrap();
        let (mut layouts, _terminals, _told) =
            kept_layouts_with_terminals(scratch.path(), 0, &home);
        let worktree = layouts
            .kept()
            .unwrap()
            .project_at(&home)
            .unwrap()
            .worktrees()
            .next()
            .unwrap()
            .id();
        let (client, _rx) = showing_client(&mut layouts, worktree);

        layouts.asked(client, Asked::Findings).unwrap();
        let findings_id = layouts.layout(worktree).unwrap().last_focus().unwrap();
        assert_eq!(
            layouts.clients[&client].showing(),
            Some((worktree, Some(findings_id)))
        );
        assert!(matches!(
            layouts
                .layout(worktree)
                .unwrap()
                .views()
                .find(|view| layout::Leaf::id(*view) == findings_id),
            Some(View::Findings(_))
        ));

        layouts.asked(client, Asked::Welcome).unwrap();
        let welcome_id = layouts.layout(worktree).unwrap().last_focus().unwrap();
        assert_ne!(welcome_id, findings_id);
        assert_eq!(
            layouts.clients[&client].showing(),
            Some((worktree, Some(welcome_id)))
        );

        layouts.asked(client, Asked::Review).unwrap();
        let review_id = layouts.layout(worktree).unwrap().last_focus().unwrap();
        assert_eq!(
            layouts.clients[&client].showing(),
            Some((worktree, Some(review_id)))
        );

        layouts.asked(client, Asked::Dashboard).unwrap();
        let dashboard_id = layouts.layout(worktree).unwrap().last_focus().unwrap();
        assert_eq!(
            layouts.clients[&client].showing(),
            Some((worktree, Some(dashboard_id)))
        );

        layouts.asked(client, Asked::Board).unwrap();
        let board_id = layouts.layout(worktree).unwrap().last_focus().unwrap();
        assert_eq!(
            layouts.clients[&client].showing(),
            Some((worktree, Some(board_id)))
        );

        let path = RelativePath::parse("src/lib.rs".to_owned()).unwrap();
        layouts.asked(client, Asked::File(path.clone())).unwrap();
        let file_id = layouts.layout(worktree).unwrap().last_focus().unwrap();
        assert_eq!(
            layouts.clients[&client].showing(),
            Some((worktree, Some(file_id)))
        );

        let count_before_refocus = layouts.layout(worktree).unwrap().views().count();
        assert_eq!(count_before_refocus, 6);

        assert_eq!(layouts.open_findings_background(worktree), Ok(findings_id));
        assert_eq!(
            layouts.layout(worktree).unwrap().last_focus(),
            Some(file_id)
        );
        assert_eq!(
            layouts.clients[&client].showing(),
            Some((worktree, Some(file_id)))
        );

        layouts.asked(client, Asked::Findings).unwrap();
        assert_eq!(
            layouts.layout(worktree).unwrap().last_focus(),
            Some(findings_id)
        );
        assert_eq!(
            layouts.clients[&client].showing(),
            Some((worktree, Some(findings_id)))
        );

        layouts.asked(client, Asked::Dashboard).unwrap();
        assert_eq!(
            layouts.layout(worktree).unwrap().last_focus(),
            Some(dashboard_id)
        );
        assert_eq!(
            layouts.clients[&client].showing(),
            Some((worktree, Some(dashboard_id)))
        );

        layouts.asked(client, Asked::Board).unwrap();
        assert_eq!(
            layouts.layout(worktree).unwrap().last_focus(),
            Some(board_id)
        );
        assert_eq!(
            layouts.clients[&client].showing(),
            Some((worktree, Some(board_id)))
        );

        layouts.asked(client, Asked::File(path)).unwrap();
        assert_eq!(
            layouts.layout(worktree).unwrap().last_focus(),
            Some(file_id)
        );
        assert_eq!(
            layouts.clients[&client].showing(),
            Some((worktree, Some(file_id)))
        );

        assert_eq!(
            layouts.layout(worktree).unwrap().views().count(),
            count_before_refocus
        );

        layouts.asked(client, Asked::Review).unwrap();
        let second_review_id = layouts.layout(worktree).unwrap().last_focus().unwrap();
        assert_ne!(second_review_id, review_id);
        assert_eq!(
            layouts.layout(worktree).unwrap().views().count(),
            count_before_refocus + 1
        );
    }

    #[test]
    fn welcome_without_focus_and_findings_background_preserve_behavior() {
        let scratch = tempfile::tempdir().unwrap();
        let work_dir = scratch.path().join("work");
        fs::create_dir_all(&work_dir).unwrap();
        let home = Dir::parse(work_dir.to_str().unwrap()).unwrap();
        let (mut layouts, _terminals, _told) =
            kept_layouts_with_terminals(scratch.path(), 0, &home);
        let worktree = layouts
            .kept()
            .unwrap()
            .project_at(&home)
            .unwrap()
            .worktrees()
            .next()
            .unwrap()
            .id();
        let (client, _rx) = showing_client(&mut layouts, worktree);
        assert_eq!(layouts.clients[&client].showing(), Some((worktree, None)));

        layouts.asked(client, Asked::Welcome).unwrap();
        let welcome_id = layouts.layout(worktree).unwrap().last_focus().unwrap();
        assert_eq!(
            layouts.clients[&client].showing(),
            Some((worktree, Some(welcome_id)))
        );

        let findings_id = layouts.open_findings_background(worktree).unwrap();
        assert_ne!(findings_id, welcome_id);
        let layout = layouts.layout(worktree).unwrap();
        assert_eq!(layout.tabs().len(), 2);
        assert_eq!(layout.last_focus(), Some(welcome_id));
        assert_eq!(
            layouts.clients[&client].showing(),
            Some((worktree, Some(welcome_id)))
        );

        layouts.asked(client, Asked::Findings).unwrap();
        assert_eq!(
            layouts.layout(worktree).unwrap().last_focus(),
            Some(findings_id)
        );
        assert_eq!(
            layouts.clients[&client].showing(),
            Some((worktree, Some(findings_id)))
        );
        assert_eq!(layouts.layout(worktree).unwrap().views().count(), 2);
    }
}

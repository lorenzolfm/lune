use std::fmt;

use lune_domain::projects::{Dir, ProjectId, WorktreeId};
use lune_protocol::said::Said;
use lune_protocol::status::ErrorCode;
use tokio::task;
use tonic::{Code, Status};

use crate::ack::Unposted;
use crate::answers::Unanswered;
use crate::flows;
use crate::hardware;
use crate::issues::Unfiled;
use crate::layouts::{self, HoldEnded, HoldRefused, ShowEnded, ShowRefused, Unrooted};
use crate::links::{Branch, Unready};
use crate::mux::Failure;
use crate::mux::own::viewer::Unrelayed;
use crate::projects::Failed;
use crate::rebases::Unrebased;
use crate::remote::{self, Destination};
use crate::repositories::{CloneError, Unmade};
use crate::review_post::Unposted as ReviewUnposted;
use crate::source_control::{Uncommitted, Uncreated};
use crate::{client, daemon};

#[derive(Debug)]
pub(crate) enum DaemonError {
    InvalidRequest(InvalidRequest),
    PreconditionFailed(PreconditionFailed),
    UnservedOverTailnet(UnservedCall),
    Core(CoreError),
    Bridge(BridgeError),
    UnsentBridge(UnsentBridge),
    TooManyBridgeStreams(Destination),
    Internal(InternalError),
    Holders(HoldersError),
    LayoutsStopped(layouts::Stopped),
    UnrootedProject(Unrooted<ProjectId>),
    UnrootedWorktree(Unrooted<WorktreeId>),
    ShowRefused(ShowRefused),
    ShowEnded(ShowEnded),
    HoldRefused(HoldRefused),
    HoldEnded(HoldEnded),
    Projects(Failed),
    Unready(Unready),
    WorktreeUnopened(WorktreeUnopened),
    Clone(CloneError),
    CloneUnopened(CloneUnopened),
    New(Unmade),
    NewUnopened(NewUnopened),
    Unrebased(Unrebased),
    Unfiled(Unfiled),
    Uncommitted(Uncommitted),
    Uncreated(Uncreated),
    Unposted(Unposted),
    ReviewUnposted(ReviewUnposted),
    Unanswered(Unanswered),
    Flows(flows::Unreached),
    Hardware(hardware::Unread),
    Relay(Unrelayed),
}

impl DaemonError {
    #[must_use]
    pub(crate) fn code(&self) -> ErrorCode {
        match self {
            DaemonError::HoldRefused(HoldRefused::HolderLeft) => ErrorCode::Cancelled,

            DaemonError::InvalidRequest(_)
            | DaemonError::HoldEnded(HoldEnded::InvalidRequest(_))
            | DaemonError::Bridge(BridgeError::InvalidDestination(_))
            | DaemonError::UnsentBridge(UnsentBridge(BridgeError::InvalidDestination(_)))
            | DaemonError::Projects(Failed::Refused(_)) => ErrorCode::InvalidArgument,

            DaemonError::PreconditionFailed(_)
            | DaemonError::UnsentBridge(UnsentBridge(BridgeError::Unreached(_)))
            | DaemonError::Holders(HoldersError::Unkept(_))
            | DaemonError::UnrootedProject(Unrooted::Unkept(_))
            | DaemonError::UnrootedWorktree(Unrooted::Unkept(_))
            | DaemonError::ShowRefused(ShowRefused::Unkept(_))
            | DaemonError::ShowEnded(ShowEnded::Unkept(_))
            | DaemonError::HoldRefused(HoldRefused::Unkept(_) | HoldRefused::RunsInTerminal)
            | DaemonError::HoldEnded(HoldEnded::Unkept(_))
            | DaemonError::Projects(Failed::NotKept(_) | Failed::Unwritten(_))
            | DaemonError::Unready(Unready::Failed(_))
            | DaemonError::Clone(CloneError::Failed(_))
            | DaemonError::New(Unmade::Failed(_))
            | DaemonError::Unrebased(Unrebased::Refused(_))
            | DaemonError::Unfiled(Unfiled::Refused(_))
            | DaemonError::Uncommitted(Uncommitted::Other(_))
            | DaemonError::Uncreated(Uncreated::Refused(_))
            | DaemonError::Unposted(Unposted::Refused(_))
            | DaemonError::ReviewUnposted(ReviewUnposted::Refused(_))
            | DaemonError::Unanswered(Unanswered::Refused(_))
            | DaemonError::Relay(Unrelayed::Socket(_)) => ErrorCode::FailedPrecondition,

            DaemonError::UnservedOverTailnet(_) => ErrorCode::PermissionDenied,

            DaemonError::UnrootedProject(Unrooted::Unknown(_))
            | DaemonError::UnrootedWorktree(Unrooted::Unknown(_))
            | DaemonError::ShowRefused(ShowRefused::UnknownWorktree(_))
            | DaemonError::HoldRefused(HoldRefused::UnknownTerminal(_))
            | DaemonError::Projects(Failed::Gone(_))
            | DaemonError::Unready(Unready::Nowhere(_)) => ErrorCode::NotFound,

            DaemonError::Projects(Failed::Nests(_))
            | DaemonError::Clone(CloneError::AlreadyCloned(_))
            | DaemonError::New(Unmade::Present(_)) => ErrorCode::AlreadyExists,

            DaemonError::Projects(Failed::Stale(_))
            | DaemonError::Unready(Unready::InDoubt(_))
            | DaemonError::WorktreeUnopened(_)
            | DaemonError::CloneUnopened(_)
            | DaemonError::New(Unmade::InDoubt(_))
            | DaemonError::NewUnopened(_)
            | DaemonError::Unrebased(Unrebased::InDoubt(_))
            | DaemonError::Unfiled(Unfiled::InDoubt(_))
            | DaemonError::Uncommitted(Uncommitted::Rejected(_))
            | DaemonError::Uncreated(Uncreated::InDoubt(_))
            | DaemonError::Unposted(Unposted::InDoubt(_))
            | DaemonError::ReviewUnposted(ReviewUnposted::InDoubt(_))
            | DaemonError::Unanswered(Unanswered::Changed) => ErrorCode::Aborted,

            DaemonError::Core(CoreError::TooManyQuestions | CoreError::TooManyWatchers)
            | DaemonError::TooManyBridgeStreams(_)
            | DaemonError::ShowRefused(ShowRefused::TooManyClients)
            | DaemonError::ShowEnded(ShowEnded::TooSlow)
            | DaemonError::HoldRefused(HoldRefused::TooManyHolds)
            | DaemonError::Relay(Unrelayed::Full) => ErrorCode::ResourceExhausted,

            DaemonError::Core(CoreError::WatchTimedOut | CoreError::AnswerTimedOut) => {
                ErrorCode::DeadlineExceeded
            }

            DaemonError::Core(CoreError::Stopped)
            | DaemonError::Bridge(BridgeError::Unreached(_))
            | DaemonError::LayoutsStopped(_)
            | DaemonError::Projects(
                Failed::Unclosed(_) | Failed::Unopened(_) | Failed::KeptUntold,
            )
            | DaemonError::Unanswered(
                Unanswered::Unreached(Failure::Own(_) | Failure::InDoubt(_))
                | Unanswered::LeftUnsent(_),
            )
            | DaemonError::Flows(flows::Unreached::Stopped | flows::Unreached::TimedOut)
            | DaemonError::Hardware(
                hardware::Unread::CpuNotANumber(_) | hardware::Unread::NoMemory,
            )
            | DaemonError::Relay(Unrelayed::Unreached(_)) => ErrorCode::Unavailable,

            DaemonError::Unanswered(Unanswered::Unreached(Failure::Called(reply))) => {
                if reply.code() == ErrorCode::NotFound {
                    ErrorCode::NotFound
                } else {
                    ErrorCode::Unavailable
                }
            }

            DaemonError::Internal(_)
            | DaemonError::Holders(HoldersError::Corrupt(_))
            | DaemonError::Unanswered(Unanswered::Unreached(Failure::Unread(_))) => {
                ErrorCode::Internal
            }

            DaemonError::Relay(Unrelayed::Mux(reply)) => reply.code(),
        }
    }
}

impl fmt::Display for DaemonError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            DaemonError::InvalidRequest(error) => write!(f, "{error}"),
            DaemonError::PreconditionFailed(error) => write!(f, "{error}"),
            DaemonError::UnservedOverTailnet(error) => write!(f, "{error}"),
            DaemonError::Core(error) => write!(f, "{error}"),
            DaemonError::Bridge(error) => write!(f, "{error}"),
            DaemonError::UnsentBridge(error) => write!(f, "{error}"),
            DaemonError::TooManyBridgeStreams(destination) => write!(
                f,
                "luned's bridge holds {} shows and frames open to {destination}, its most",
                remote::HELD_MAX
            ),
            DaemonError::Internal(error) => write!(f, "{error}"),
            DaemonError::Holders(error) => write!(f, "{error}"),
            DaemonError::LayoutsStopped(error) => write!(f, "{error}"),
            DaemonError::UnrootedProject(error) => write!(f, "{error}"),
            DaemonError::UnrootedWorktree(error) => write!(f, "{error}"),
            DaemonError::ShowRefused(error) => write!(f, "{error}"),
            DaemonError::ShowEnded(error) => write!(f, "{error}"),
            DaemonError::HoldRefused(error) => write!(f, "{error}"),
            DaemonError::HoldEnded(error) => write!(f, "{error}"),
            DaemonError::Projects(error) => write!(f, "{error}"),
            DaemonError::Unready(error) => write!(f, "{error}"),
            DaemonError::WorktreeUnopened(error) => write!(f, "{error}"),
            DaemonError::Clone(error) => write!(f, "{error}"),
            DaemonError::CloneUnopened(error) => write!(f, "{error}"),
            DaemonError::New(error) => write!(f, "{error}"),
            DaemonError::NewUnopened(error) => write!(f, "{error}"),
            DaemonError::Unrebased(error) => write!(f, "{error}"),
            DaemonError::Unfiled(error) => write!(f, "{error}"),
            DaemonError::Uncommitted(error) => write!(f, "{error}"),
            DaemonError::Uncreated(error) => write!(f, "{error}"),
            DaemonError::Unposted(error) => write!(f, "{error}"),
            DaemonError::ReviewUnposted(error) => write!(f, "{error}"),
            DaemonError::Unanswered(error) => write!(f, "{error}"),
            DaemonError::Flows(error) => write!(f, "{error}"),
            DaemonError::Hardware(error) => write!(f, "{error}"),
            DaemonError::Relay(error) => write!(f, "{error}"),
        }
    }
}

impl std::error::Error for DaemonError {}

impl From<DaemonError> for Status {
    fn from(error: DaemonError) -> Status {
        Status::new(Code::from_i32(error.code().as_i32()), error.to_string())
    }
}

pub(crate) fn answer_timed_out(within: std::time::Duration) -> Status {
    assert_eq!(within, daemon::ANSWERING_MAX);
    Status::from(CoreError::AnswerTimedOut)
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum RequestField {
    After,
    Dir,
    Harness,
    Opens,
    Path,
    RunsIn,
    Standing,
    Terminal,
    Url,
}

impl RequestField {
    #[must_use]
    const fn as_str(self) -> &'static str {
        match self {
            RequestField::After => "after",
            RequestField::Dir => "dir",
            RequestField::Harness => "harness",
            RequestField::Opens => "opens",
            RequestField::Path => "path",
            RequestField::RunsIn => "runs_in",
            RequestField::Standing => "standing",
            RequestField::Terminal => "terminal",
            RequestField::Url => "url",
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum IdField {
    Project,
    Worktree,
    TerminalId,
}

impl IdField {
    #[must_use]
    const fn as_str(self) -> &'static str {
        match self {
            IdField::Project => "project",
            IdField::Worktree => "worktree",
            IdField::TerminalId => "terminal_id",
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct InvalidRequest(String);

impl InvalidRequest {
    #[must_use]
    pub(crate) fn new(why: impl Into<String>) -> InvalidRequest {
        InvalidRequest(why.into())
    }

    #[must_use]
    pub(crate) fn field(field: RequestField, why: impl fmt::Display) -> InvalidRequest {
        InvalidRequest(format!("{}: {why}", field.as_str()))
    }

    #[must_use]
    pub(crate) fn zero_id(field: IdField) -> InvalidRequest {
        InvalidRequest(format!("{}: no id is 0", field.as_str()))
    }
}

impl fmt::Display for InvalidRequest {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.0)
    }
}

impl std::error::Error for InvalidRequest {}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct PreconditionFailed(String);

impl PreconditionFailed {
    #[must_use]
    pub(crate) fn new(why: impl Into<String>) -> PreconditionFailed {
        PreconditionFailed(why.into())
    }
}

impl fmt::Display for PreconditionFailed {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.0)
    }
}

impl std::error::Error for PreconditionFailed {}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct UnservedCall(Said);

impl UnservedCall {
    #[must_use]
    pub(crate) fn new(call: Said) -> UnservedCall {
        UnservedCall(call)
    }
}

impl fmt::Display for UnservedCall {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(
            f,
            "{} is not served over the tailnet, only on this machine",
            self.0
        )
    }
}

impl std::error::Error for UnservedCall {}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) enum TailnetOpensError {
    Unserved(UnservedCall),
    Invalid(InvalidRequest),
}

impl fmt::Display for TailnetOpensError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            TailnetOpensError::Unserved(call) => write!(f, "{call}"),
            TailnetOpensError::Invalid(invalid) => write!(f, "{invalid}"),
        }
    }
}

impl std::error::Error for TailnetOpensError {}

impl From<UnservedCall> for TailnetOpensError {
    fn from(call: UnservedCall) -> TailnetOpensError {
        TailnetOpensError::Unserved(call)
    }
}

impl From<InvalidRequest> for TailnetOpensError {
    fn from(invalid: InvalidRequest) -> TailnetOpensError {
        TailnetOpensError::Invalid(invalid)
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum CoreError {
    TooManyQuestions,
    TooManyWatchers,
    Stopped,
    WatchTimedOut,
    AnswerTimedOut,
}

impl fmt::Display for CoreError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            CoreError::TooManyQuestions => f.write_str("the daemon has too many questions open"),
            CoreError::TooManyWatchers => f.write_str("too many clients wait for the host"),
            CoreError::Stopped => f.write_str("the daemon's core has stopped"),
            CoreError::WatchTimedOut => f.write_str(&client::unanswered(daemon::WATCH)),
            CoreError::AnswerTimedOut => f.write_str(&client::unanswered(daemon::ANSWERING_MAX)),
        }
    }
}

impl std::error::Error for CoreError {}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) enum BridgeError {
    InvalidDestination(String),
    Unreached(Destination),
}

impl fmt::Display for BridgeError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            BridgeError::InvalidDestination(why) => f.write_str(why),
            BridgeError::Unreached(destination) => {
                write!(f, "luned does not reach {destination} now")
            }
        }
    }
}

impl std::error::Error for BridgeError {}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) enum HeldBridgeError {
    Bridge(BridgeError),
    TooManyStreams(Destination),
}

impl fmt::Display for HeldBridgeError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            HeldBridgeError::Bridge(error) => write!(f, "{error}"),
            HeldBridgeError::TooManyStreams(destination) => write!(
                f,
                "luned's bridge holds {} shows and frames open to {destination}, its most",
                remote::HELD_MAX
            ),
        }
    }
}

impl std::error::Error for HeldBridgeError {}

impl From<BridgeError> for HeldBridgeError {
    fn from(error: BridgeError) -> HeldBridgeError {
        HeldBridgeError::Bridge(error)
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct UnsentBridge(pub(crate) BridgeError);

impl fmt::Display for UnsentBridge {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{}", self.0)
    }
}

impl std::error::Error for UnsentBridge {}

#[derive(Debug)]
pub(crate) enum InternalError {
    TaskLost(task::JoinError),
    TurnRunnerFailed,
    InvalidRebaseRefreshVersion(String),
}

impl fmt::Display for InternalError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            InternalError::TaskLost(error) => write!(f, "luned lost its answer: {error}"),
            InternalError::TurnRunnerFailed => f.write_str(daemon::UNTALKED),
            InternalError::InvalidRebaseRefreshVersion(why) => {
                write!(f, "invalid rebase refresh version: {why}")
            }
        }
    }
}

impl std::error::Error for InternalError {}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) enum HoldersError {
    Corrupt(String),
    Unkept(String),
}

impl fmt::Display for HoldersError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            HoldersError::Corrupt(why) => f.write_str(why),
            HoldersError::Unkept(why) => {
                write!(f, "nothing made: luned keeps no projects: {why}")
            }
        }
    }
}

impl std::error::Error for HoldersError {}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) enum RootError<Id> {
    Stopped(layouts::Stopped),
    Unrooted(Unrooted<Id>),
}

impl<Id> fmt::Display for RootError<Id>
where
    Unrooted<Id>: fmt::Display,
{
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            RootError::Stopped(stopped) => write!(f, "{stopped}"),
            RootError::Unrooted(unrooted) => write!(f, "{unrooted}"),
        }
    }
}

impl<Id: fmt::Debug> std::error::Error for RootError<Id> where Unrooted<Id>: fmt::Display {}

impl<Id> From<layouts::Stopped> for RootError<Id> {
    fn from(stopped: layouts::Stopped) -> RootError<Id> {
        RootError::Stopped(stopped)
    }
}

impl<Id> From<Unrooted<Id>> for RootError<Id> {
    fn from(unrooted: Unrooted<Id>) -> RootError<Id> {
        RootError::Unrooted(unrooted)
    }
}

#[derive(Debug, PartialEq, Eq)]
pub(crate) enum ChangeError {
    Invalid(InvalidRequest),
    Stopped(layouts::Stopped),
    Failed(Failed),
}

impl fmt::Display for ChangeError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            ChangeError::Invalid(invalid) => write!(f, "{invalid}"),
            ChangeError::Stopped(stopped) => write!(f, "{stopped}"),
            ChangeError::Failed(failed) => write!(f, "{failed}"),
        }
    }
}

impl std::error::Error for ChangeError {}

impl From<InvalidRequest> for ChangeError {
    fn from(invalid: InvalidRequest) -> ChangeError {
        ChangeError::Invalid(invalid)
    }
}

impl From<layouts::Stopped> for ChangeError {
    fn from(stopped: layouts::Stopped) -> ChangeError {
        ChangeError::Stopped(stopped)
    }
}

impl From<Failed> for ChangeError {
    fn from(failed: Failed) -> ChangeError {
        ChangeError::Failed(failed)
    }
}

#[derive(Debug, PartialEq, Eq)]
pub(crate) struct WorktreeUnopened {
    pub(crate) folder: Dir,
    pub(crate) branch: Branch,
    pub(crate) error: ChangeError,
}

impl fmt::Display for WorktreeUnopened {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let WorktreeUnopened {
            folder,
            branch,
            error,
        } = self;
        write!(
            f,
            "{folder} is {branch}'s worktree, and it is not opened: {error}"
        )
    }
}

impl std::error::Error for WorktreeUnopened {}

#[derive(Debug, PartialEq, Eq)]
pub(crate) enum StartError {
    Change(ChangeError),
    UnexpectedOutcome(String),
}

impl fmt::Display for StartError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            StartError::Change(error) => write!(f, "{error}"),
            StartError::UnexpectedOutcome(why) => f.write_str(why),
        }
    }
}

impl std::error::Error for StartError {}

impl From<InvalidRequest> for StartError {
    fn from(invalid: InvalidRequest) -> StartError {
        StartError::Change(invalid.into())
    }
}

impl From<layouts::Stopped> for StartError {
    fn from(stopped: layouts::Stopped) -> StartError {
        StartError::Change(stopped.into())
    }
}

impl From<Failed> for StartError {
    fn from(failed: Failed) -> StartError {
        StartError::Change(failed.into())
    }
}

#[derive(Debug, PartialEq, Eq)]
pub(crate) struct CloneUnopened {
    pub(crate) folder: Dir,
    pub(crate) error: StartError,
}

impl fmt::Display for CloneUnopened {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let CloneUnopened { folder, error } = self;
        write!(f, "{folder} is cloned, and it is not opened: {error}")
    }
}

impl std::error::Error for CloneUnopened {}

#[derive(Debug, PartialEq, Eq)]
pub(crate) struct NewUnopened {
    pub(crate) folder: Dir,
    pub(crate) error: StartError,
}

impl fmt::Display for NewUnopened {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let NewUnopened { folder, error } = self;
        write!(f, "{folder} is made, and it is not opened: {error}")
    }
}

impl std::error::Error for NewUnopened {}

impl From<TailnetOpensError> for DaemonError {
    fn from(error: TailnetOpensError) -> DaemonError {
        match error {
            TailnetOpensError::Unserved(call) => DaemonError::UnservedOverTailnet(call),
            TailnetOpensError::Invalid(invalid) => DaemonError::InvalidRequest(invalid),
        }
    }
}

impl From<HeldBridgeError> for DaemonError {
    fn from(error: HeldBridgeError) -> DaemonError {
        match error {
            HeldBridgeError::Bridge(bridge) => DaemonError::Bridge(bridge),
            HeldBridgeError::TooManyStreams(destination) => {
                DaemonError::TooManyBridgeStreams(destination)
            }
        }
    }
}

impl From<RootError<ProjectId>> for DaemonError {
    fn from(error: RootError<ProjectId>) -> DaemonError {
        match error {
            RootError::Stopped(stopped) => DaemonError::LayoutsStopped(stopped),
            RootError::Unrooted(unrooted) => DaemonError::UnrootedProject(unrooted),
        }
    }
}

impl From<RootError<WorktreeId>> for DaemonError {
    fn from(error: RootError<WorktreeId>) -> DaemonError {
        match error {
            RootError::Stopped(stopped) => DaemonError::LayoutsStopped(stopped),
            RootError::Unrooted(unrooted) => DaemonError::UnrootedWorktree(unrooted),
        }
    }
}

impl From<ChangeError> for DaemonError {
    fn from(error: ChangeError) -> DaemonError {
        match error {
            ChangeError::Invalid(invalid) => DaemonError::InvalidRequest(invalid),
            ChangeError::Stopped(stopped) => DaemonError::LayoutsStopped(stopped),
            ChangeError::Failed(failed) => DaemonError::Projects(failed),
        }
    }
}

impl From<Failure> for DaemonError {
    fn from(failure: Failure) -> DaemonError {
        DaemonError::Unanswered(Unanswered::from(failure))
    }
}

macro_rules! daemon_error_from {
    ($($type:ty => $variant:ident),* $(,)?) => {
        $(
            impl From<$type> for DaemonError {
                fn from(error: $type) -> DaemonError {
                    DaemonError::$variant(error)
                }
            }

            impl From<$type> for Status {
                fn from(error: $type) -> Status {
                    Status::from(DaemonError::from(error))
                }
            }
        )*
    };
}

daemon_error_from! {
    InvalidRequest => InvalidRequest,
    PreconditionFailed => PreconditionFailed,
    UnservedCall => UnservedOverTailnet,
    CoreError => Core,
    BridgeError => Bridge,
    UnsentBridge => UnsentBridge,
    InternalError => Internal,
    HoldersError => Holders,
    layouts::Stopped => LayoutsStopped,
    Unrooted<ProjectId> => UnrootedProject,
    Unrooted<WorktreeId> => UnrootedWorktree,
    ShowRefused => ShowRefused,
    ShowEnded => ShowEnded,
    HoldRefused => HoldRefused,
    HoldEnded => HoldEnded,
    Failed => Projects,
    Unready => Unready,
    WorktreeUnopened => WorktreeUnopened,
    CloneError => Clone,
    CloneUnopened => CloneUnopened,
    Unmade => New,
    NewUnopened => NewUnopened,
    Unrebased => Unrebased,
    Unfiled => Unfiled,
    Uncommitted => Uncommitted,
    Uncreated => Uncreated,
    Unposted => Unposted,
    ReviewUnposted => ReviewUnposted,
    Unanswered => Unanswered,
    flows::Unreached => Flows,
    hardware::Unread => Hardware,
    Unrelayed => Relay,
}

impl From<TailnetOpensError> for Status {
    fn from(error: TailnetOpensError) -> Status {
        Status::from(DaemonError::from(error))
    }
}

impl From<HeldBridgeError> for Status {
    fn from(error: HeldBridgeError) -> Status {
        Status::from(DaemonError::from(error))
    }
}

impl From<RootError<ProjectId>> for Status {
    fn from(error: RootError<ProjectId>) -> Status {
        Status::from(DaemonError::from(error))
    }
}

impl From<RootError<WorktreeId>> for Status {
    fn from(error: RootError<WorktreeId>) -> Status {
        Status::from(DaemonError::from(error))
    }
}

impl From<ChangeError> for Status {
    fn from(error: ChangeError) -> Status {
        Status::from(DaemonError::from(error))
    }
}

impl From<Failure> for Status {
    fn from(failure: Failure) -> Status {
        Status::from(DaemonError::from(failure))
    }
}

#[cfg(test)]
mod tests {
    use lune_domain::projects::{ProjectId, WorktreeId};
    use lune_phone::{Explained, Refusals as PhoneRefusals, Unanswered as PhoneUnanswered};

    use super::*;
    use crate::changes::{Unadded, Unchanged};
    use crate::mux::own::server::{RELAYED_MAX, Reply};
    use crate::prunes::Unpruned;
    use crate::shows::{self, Heard};

    fn project_id() -> ProjectId {
        ProjectId::of(7).unwrap()
    }

    fn worktree_id() -> WorktreeId {
        WorktreeId::of(9).unwrap()
    }

    fn far() -> Destination {
        "far".parse().unwrap()
    }

    fn unserved(call: &str) -> UnservedCall {
        UnservedCall::new(Said::new(call.to_owned()).unwrap())
    }

    fn worktree_unopened(error: ChangeError) -> WorktreeUnopened {
        WorktreeUnopened {
            folder: Dir::parse("/tmp/wt").unwrap(),
            branch: Branch::parse("feat").unwrap(),
            error,
        }
    }

    #[test]
    fn every_daemon_error_maps_to_its_code_and_preserves_display() {
        let cases: Vec<(DaemonError, Code, String)> = vec![
            (
                InvalidRequest::new("bad").into(),
                Code::InvalidArgument,
                "bad".to_owned(),
            ),
            (
                InvalidRequest::field(RequestField::Dir, "relative").into(),
                Code::InvalidArgument,
                "dir: relative".to_owned(),
            ),
            (
                InvalidRequest::zero_id(IdField::Project).into(),
                Code::InvalidArgument,
                "project: no id is 0".to_owned(),
            ),
            (
                PreconditionFailed::new("not ready").into(),
                Code::FailedPrecondition,
                "not ready".to_owned(),
            ),
            (
                unserved("Info").into(),
                Code::PermissionDenied,
                "Info is not served over the tailnet, only on this machine".to_owned(),
            ),
            (
                TailnetOpensError::Invalid(InvalidRequest::field(RequestField::Opens, "bad"))
                    .into(),
                Code::InvalidArgument,
                "opens: bad".to_owned(),
            ),
            (
                CoreError::TooManyQuestions.into(),
                Code::ResourceExhausted,
                "the daemon has too many questions open".to_owned(),
            ),
            (
                CoreError::TooManyWatchers.into(),
                Code::ResourceExhausted,
                "too many clients wait for the host".to_owned(),
            ),
            (
                CoreError::Stopped.into(),
                Code::Unavailable,
                "the daemon's core has stopped".to_owned(),
            ),
            (
                CoreError::WatchTimedOut.into(),
                Code::DeadlineExceeded,
                client::unanswered(daemon::WATCH),
            ),
            (
                CoreError::AnswerTimedOut.into(),
                Code::DeadlineExceeded,
                client::unanswered(daemon::ANSWERING_MAX),
            ),
            (
                BridgeError::InvalidDestination("bad host".to_owned()).into(),
                Code::InvalidArgument,
                "bad host".to_owned(),
            ),
            (
                BridgeError::Unreached(far()).into(),
                Code::Unavailable,
                "luned does not reach far now".to_owned(),
            ),
            (
                HeldBridgeError::Bridge(BridgeError::InvalidDestination("bad host".to_owned()))
                    .into(),
                Code::InvalidArgument,
                "bad host".to_owned(),
            ),
            (
                HeldBridgeError::Bridge(BridgeError::Unreached(far())).into(),
                Code::Unavailable,
                "luned does not reach far now".to_owned(),
            ),
            (
                HeldBridgeError::TooManyStreams(far()).into(),
                Code::ResourceExhausted,
                format!(
                    "luned's bridge holds {} shows and frames open to far, its most",
                    remote::HELD_MAX
                ),
            ),
            (
                UnsentBridge(BridgeError::InvalidDestination("bad host".to_owned())).into(),
                Code::InvalidArgument,
                "bad host".to_owned(),
            ),
            (
                UnsentBridge(BridgeError::Unreached(far())).into(),
                Code::FailedPrecondition,
                "luned does not reach far now".to_owned(),
            ),
            (
                InternalError::TurnRunnerFailed.into(),
                Code::Internal,
                daemon::UNTALKED.to_owned(),
            ),
            (
                InternalError::InvalidRebaseRefreshVersion("zero pid".to_owned()).into(),
                Code::Internal,
                "invalid rebase refresh version: zero pid".to_owned(),
            ),
            (
                HoldersError::Corrupt("corrupt".to_owned()).into(),
                Code::Internal,
                "corrupt".to_owned(),
            ),
            (
                HoldersError::Unkept("locked".to_owned()).into(),
                Code::FailedPrecondition,
                "nothing made: luned keeps no projects: locked".to_owned(),
            ),
            (
                layouts::Stopped.into(),
                Code::Unavailable,
                "the layouts have stopped".to_owned(),
            ),
            (
                Unrooted::<ProjectId>::Unkept("locked".to_owned()).into(),
                Code::FailedPrecondition,
                "locked".to_owned(),
            ),
            (
                Unrooted::Unknown(project_id()).into(),
                Code::NotFound,
                format!("no project has the id {}", project_id()),
            ),
            (
                Unrooted::<WorktreeId>::Unkept("locked".to_owned()).into(),
                Code::FailedPrecondition,
                "locked".to_owned(),
            ),
            (
                Unrooted::Unknown(worktree_id()).into(),
                Code::NotFound,
                format!("no worktree has the id {}", worktree_id()),
            ),
            (
                ShowRefused::TooManyClients.into(),
                Code::ResourceExhausted,
                format!(
                    "{} clients show layouts, as many as may",
                    layouts::CLIENTS_MAX
                ),
            ),
            (
                ShowRefused::Unkept("locked".to_owned()).into(),
                Code::FailedPrecondition,
                "locked".to_owned(),
            ),
            (
                ShowRefused::UnknownWorktree(worktree_id()).into(),
                Code::NotFound,
                format!("no worktree has the id {}", worktree_id()),
            ),
            (
                ShowEnded::Unkept("locked".to_owned()).into(),
                Code::FailedPrecondition,
                "locked".to_owned(),
            ),
            (
                ShowEnded::TooSlow.into(),
                Code::ResourceExhausted,
                format!(
                    "the client read too slowly, with {} answers unread",
                    layouts::ANSWERS_MAX
                ),
            ),
            (
                HoldRefused::HolderLeft.into(),
                Code::Cancelled,
                "the size holder left".to_owned(),
            ),
            (
                HoldRefused::Unkept("locked".to_owned()).into(),
                Code::FailedPrecondition,
                "locked".to_owned(),
            ),
            (
                HoldRefused::RunsInTerminal.into(),
                Code::FailedPrecondition,
                "lune runs in this terminal, so the phone cannot hold its size".to_owned(),
            ),
            (
                HoldRefused::UnknownTerminal(std::num::NonZeroU32::new(7).unwrap()).into(),
                Code::NotFound,
                "no layout holds terminal 7".to_owned(),
            ),
            (
                HoldRefused::TooManyHolds.into(),
                Code::ResourceExhausted,
                format!(
                    "{} terminals are held at once, as many as may",
                    layouts::SIZE_HOLDS_MAX
                ),
            ),
            (
                HoldEnded::Unkept("locked".to_owned()).into(),
                Code::FailedPrecondition,
                "locked".to_owned(),
            ),
            (
                HoldEnded::InvalidRequest("a hello comes only first".to_owned()).into(),
                Code::InvalidArgument,
                "a hello comes only first".to_owned(),
            ),
            (
                Failed::Refused("bad".to_owned()).into(),
                Code::InvalidArgument,
                "bad".to_owned(),
            ),
            (
                Failed::NotKept("locked".to_owned()).into(),
                Code::FailedPrecondition,
                "locked".to_owned(),
            ),
            (
                Failed::Unwritten("readonly".to_owned()).into(),
                Code::FailedPrecondition,
                "readonly".to_owned(),
            ),
            (
                Failed::Gone("gone".to_owned()).into(),
                Code::NotFound,
                "gone".to_owned(),
            ),
            (
                Failed::Nests("inside".to_owned()).into(),
                Code::AlreadyExists,
                "inside".to_owned(),
            ),
            (
                Failed::Stale("stale".to_owned()).into(),
                Code::Aborted,
                "stale".to_owned(),
            ),
            (
                Failed::Unclosed("half".to_owned()).into(),
                Code::Unavailable,
                "half".to_owned(),
            ),
            (
                Failed::Unopened("no term".to_owned()).into(),
                Code::Unavailable,
                "no term".to_owned(),
            ),
            (
                Failed::KeptUntold.into(),
                Code::Unavailable,
                "it is kept, but the daemon's core has stopped".to_owned(),
            ),
            (
                Unready::Nowhere("no repo".to_owned()).into(),
                Code::NotFound,
                "no repo".to_owned(),
            ),
            (
                Unready::Failed("dirty".to_owned()).into(),
                Code::FailedPrecondition,
                "dirty".to_owned(),
            ),
            (
                Unready::InDoubt("killed".to_owned()).into(),
                Code::Aborted,
                "killed".to_owned(),
            ),
            (
                worktree_unopened(ChangeError::Failed(Failed::NotKept("locked".to_owned()))).into(),
                Code::Aborted,
                "/tmp/wt is feat's worktree, and it is not opened: locked".to_owned(),
            ),
            (
                Unrebased::Refused("dirty".to_owned()).into(),
                Code::FailedPrecondition,
                "dirty".to_owned(),
            ),
            (
                Unrebased::InDoubt("lost".to_owned()).into(),
                Code::Aborted,
                "lost".to_owned(),
            ),
            (
                Unfiled::Refused("no gh".to_owned()).into(),
                Code::FailedPrecondition,
                "no gh".to_owned(),
            ),
            (
                Unfiled::InDoubt("cut off".to_owned()).into(),
                Code::Aborted,
                "cut off".to_owned(),
            ),
            (
                Unanswered::Changed.into(),
                Code::Aborted,
                Unanswered::Changed.to_string(),
            ),
            (
                Unanswered::Refused("no menu".to_owned()).into(),
                Code::FailedPrecondition,
                "no menu".to_owned(),
            ),
            (
                Failure::Called(Reply::of(&Status::not_found("gone"))).into(),
                Code::NotFound,
                "lune-mux: gone".to_owned(),
            ),
            (
                Failure::Called(Reply::of(&Status::unavailable("down"))).into(),
                Code::Unavailable,
                "lune-mux: down".to_owned(),
            ),
            (
                Failure::Own("no mux".to_owned()).into(),
                Code::Unavailable,
                "no mux".to_owned(),
            ),
            (
                Failure::Unread("bad utf8".to_owned()).into(),
                Code::Internal,
                "bad utf8".to_owned(),
            ),
            (
                flows::Unreached::Stopped.into(),
                Code::Unavailable,
                "the flows actor has stopped".to_owned(),
            ),
            (
                flows::Unreached::TimedOut.into(),
                Code::Unavailable,
                format!(
                    "the flows actor did not answer within {}s",
                    flows::ASK_PATIENCE.as_secs()
                ),
            ),
            (
                hardware::Unread::CpuNotANumber("NaN".to_owned()).into(),
                Code::Unavailable,
                "the cpu use read, NaN, is no number".to_owned(),
            ),
            (
                hardware::Unread::NoMemory.into(),
                Code::Unavailable,
                "the machine has no memory to read".to_owned(),
            ),
            (
                Unrelayed::Full.into(),
                Code::ResourceExhausted,
                format!("luned relays at most {RELAYED_MAX} viewers of lune-mux at once"),
            ),
            (
                Unrelayed::Socket("no runtime".to_owned()).into(),
                Code::FailedPrecondition,
                "no runtime".to_owned(),
            ),
            (
                Unrelayed::Unreached("lune-mux does not run".to_owned()).into(),
                Code::Unavailable,
                "lune-mux does not run".to_owned(),
            ),
            (
                Unrelayed::Mux(Reply::of(&Status::not_found("no terminal"))).into(),
                Code::NotFound,
                "lune-mux: no terminal".to_owned(),
            ),
            (
                Unrelayed::Mux(Reply::of(&Status::unavailable("mux down"))).into(),
                Code::Unavailable,
                "lune-mux: mux down".to_owned(),
            ),
            (
                Unrelayed::Mux(Reply::of(&Status::ok("bogus ok"))).into(),
                Code::Internal,
                "lune-mux: bogus ok".to_owned(),
            ),
            (
                Unrelayed::Mux(Reply::of(&Status::ok(""))).into(),
                Code::Internal,
                format!("lune-mux: {}", Code::Internal.description()),
            ),
        ];
        for (error, expected_code, expected_message) in cases {
            let display = error.to_string();
            let status = Status::from(error);
            assert_eq!(status.code(), expected_code, "{display}");
            assert_eq!(status.message(), expected_message);
            assert_eq!(display, expected_message);
        }
        let timed_out = answer_timed_out(daemon::ANSWERING_MAX);
        assert_eq!(timed_out.code(), Code::DeadlineExceeded);
        assert_eq!(
            timed_out.message(),
            client::unanswered(daemon::ANSWERING_MAX)
        );
    }

    #[test]
    fn task_lost_maps_to_internal_and_preserves_display() {
        let runtime = tokio::runtime::Builder::new_current_thread()
            .build()
            .unwrap();
        let join_error = runtime.block_on(async {
            let handle = task::spawn(std::future::pending::<()>());
            handle.abort();
            handle.await.unwrap_err()
        });
        let error = DaemonError::from(InternalError::TaskLost(join_error));
        let display = error.to_string();
        assert!(display.starts_with("luned lost its answer: "), "{display}");
        let status = Status::from(error);
        assert_eq!(status.code(), Code::Internal);
        assert_eq!(status.message(), display);
    }

    #[test]
    fn change_projects_clients_branch_identically_on_mapped_codes() {
        let refused: [Status; 9] = [
            ChangeError::Invalid(InvalidRequest::new("bad")).into(),
            ChangeError::Failed(Failed::Refused("bad".to_owned())).into(),
            ChangeError::Failed(Failed::NotKept("unkept".to_owned())).into(),
            ChangeError::Failed(Failed::Unwritten("readonly".to_owned())).into(),
            ChangeError::Failed(Failed::Stale("stale".to_owned())).into(),
            ChangeError::Failed(Failed::Gone("gone".to_owned())).into(),
            UnsentBridge(BridgeError::Unreached(far())).into(),
            UnsentBridge(BridgeError::InvalidDestination("bad".to_owned())).into(),
            unserved("ChangeProjects AddProject").into(),
        ];
        for status in refused {
            assert_eq!(
                Unchanged::of(&status),
                Unchanged::Refused(status.message().to_owned()),
                "{status:?}"
            );
            assert_eq!(
                PhoneUnanswered::of(&status, PhoneRefusals::Changes),
                PhoneUnanswered::Refused {
                    why: Explained::plain(status.message()),
                },
                "{status:?}"
            );
        }

        let nests = Status::from(Failed::Nests("inside".to_owned()));
        assert_eq!(Unadded::of(&nests), Unadded::Nests("inside".to_owned()));
        assert_eq!(
            Unchanged::of(&nests),
            Unchanged::Refused("inside".to_owned())
        );
        assert_eq!(
            PhoneUnanswered::of(&nests, PhoneRefusals::Changes),
            PhoneUnanswered::Refused {
                why: Explained::plain("inside"),
            }
        );

        let in_doubt: [Status; 5] = [
            ChangeError::Stopped(layouts::Stopped).into(),
            Failed::Unclosed("half".to_owned()).into(),
            Failed::Unopened("no term".to_owned()).into(),
            Failed::KeptUntold.into(),
            Unanswered::LeftUnsent("pasted".to_owned()).into(),
        ];
        for status in in_doubt {
            assert_eq!(
                Unchanged::of(&status),
                Unchanged::InDoubt(status.message().to_owned()),
                "{status:?}"
            );
            assert_eq!(
                PhoneUnanswered::of(&status, PhoneRefusals::Changes),
                PhoneUnanswered::InDoubt {
                    why: Explained::plain(status.message()),
                },
                "{status:?}"
            );
        }
    }

    #[test]
    fn paste_and_make_worktree_clients_branch_identically_on_mapped_codes() {
        let nowhere = [
            Status::from(Unready::Nowhere("no clone".to_owned())),
            Status::from(RootError::Unrooted(Unrooted::Unknown(project_id()))),
        ];
        for status in nowhere {
            assert_eq!(
                Unready::of(None, &status),
                Unready::Nowhere(status.message().to_owned()),
                "{status:?}"
            );
            assert_eq!(
                PhoneUnanswered::of(&status, PhoneRefusals::Others),
                PhoneUnanswered::Refused {
                    why: Explained::plain(status.message()),
                },
                "{status:?}"
            );
        }

        let failed = [
            Status::from(Unready::Failed("dirty".to_owned())),
            Status::from(InvalidRequest::new("bad")),
            Status::from(HoldersError::Unkept("locked".to_owned())),
            Status::from(RootError::<ProjectId>::Unrooted(Unrooted::Unkept(
                "locked".to_owned(),
            ))),
            Status::from(PreconditionFailed::new("folder project")),
            Status::from(UnsentBridge(BridgeError::Unreached(far()))),
            Status::from(unserved("MakeWorktree that opens a shell")),
        ];
        for status in failed {
            assert_eq!(
                Unready::of(None, &status),
                Unready::Failed(status.message().to_owned()),
                "{status:?}"
            );
            assert_eq!(
                PhoneUnanswered::of(&status, PhoneRefusals::Others),
                PhoneUnanswered::Refused {
                    why: Explained::plain(status.message()),
                },
                "{status:?}"
            );
        }

        let in_doubt = [
            Status::from(Unready::InDoubt("cut off".to_owned()).for_branch()),
            Status::from(worktree_unopened(ChangeError::Stopped(layouts::Stopped))),
            Status::from(HoldersError::Corrupt("corrupt".to_owned())),
            Status::from(RootError::<ProjectId>::Stopped(layouts::Stopped)),
        ];
        for status in in_doubt {
            assert_eq!(
                Unready::of(None, &status),
                Unready::InDoubt(status.message().to_owned()),
                "{status:?}"
            );
            assert_eq!(
                PhoneUnanswered::of(&status, PhoneRefusals::Others),
                PhoneUnanswered::InDoubt {
                    why: Explained::plain(status.message()),
                },
                "{status:?}"
            );
        }
    }

    #[test]
    fn rebase_create_issue_prune_and_show_clients_branch_identically_on_mapped_codes() {
        let rebased_refused = [
            Status::from(Unrebased::Refused("dirty".to_owned())),
            Status::from(InvalidRequest::new("bad branch")),
            Status::from(UnsentBridge(BridgeError::Unreached(far()))),
            Status::from(unserved("Rebase")),
        ];
        for status in rebased_refused {
            assert_eq!(
                Unrebased::of(status.message().to_owned(), Some(status.code())),
                Unrebased::Refused(status.message().to_owned()),
                "{status:?}"
            );
            assert_eq!(
                PhoneUnanswered::of(&status, PhoneRefusals::Others),
                PhoneUnanswered::Refused {
                    why: Explained::plain(status.message()),
                },
                "{status:?}"
            );
        }
        let rebased_in_doubt = [
            Status::from(Unrebased::InDoubt("killed".to_owned())),
            Status::from(InternalError::InvalidRebaseRefreshVersion(
                "zero".to_owned(),
            )),
        ];
        for status in rebased_in_doubt {
            assert_eq!(
                Unrebased::of(status.message().to_owned(), Some(status.code())),
                Unrebased::InDoubt(status.message().to_owned()),
                "{status:?}"
            );
            assert_eq!(
                PhoneUnanswered::of(&status, PhoneRefusals::Others),
                PhoneUnanswered::InDoubt {
                    why: Explained::plain(status.message()),
                },
                "{status:?}"
            );
        }

        let filed_refused = [
            Status::from(Unfiled::Refused("no gh".to_owned())),
            Status::from(InvalidRequest::new("blank")),
            Status::from(UnsentBridge(BridgeError::Unreached(far()))),
            Status::from(UnsentBridge(BridgeError::InvalidDestination(
                "bad".to_owned(),
            ))),
            Status::from(unserved("CreateIssue")),
        ];
        for status in filed_refused {
            assert_eq!(
                Unfiled::of(status.message().to_owned(), Some(status.code())),
                Unfiled::Refused(status.message().to_owned()),
                "{status:?}"
            );
        }
        let filed_in_doubt = Status::from(Unfiled::InDoubt("lost".to_owned()));
        assert_eq!(
            Unfiled::of(
                filed_in_doubt.message().to_owned(),
                Some(filed_in_doubt.code())
            ),
            Unfiled::InDoubt("lost".to_owned())
        );

        for uncommitted in [
            Uncommitted::Rejected("hook: clippy".to_owned()),
            Uncommitted::Other("nothing is staged".to_owned()),
        ] {
            let status = Status::from(uncommitted.clone());
            assert_eq!(
                Uncommitted::of(status.message().to_owned(), status.code()),
                uncommitted
            );
        }
        let unreached = Status::from(PreconditionFailed::new("no such machine"));
        assert_eq!(
            Uncommitted::of(unreached.message().to_owned(), unreached.code()),
            Uncommitted::Other("no such machine".to_owned())
        );

        let posted_refused = Status::from(Unposted::Refused("no gh".to_owned()));
        assert_eq!(
            Unposted::of(
                posted_refused.message().to_owned(),
                Some(posted_refused.code())
            ),
            Unposted::Refused("no gh".to_owned())
        );
        let posted_in_doubt = Status::from(Unposted::InDoubt("cut off".to_owned()));
        assert_eq!(
            Unposted::of(
                posted_in_doubt.message().to_owned(),
                Some(posted_in_doubt.code())
            ),
            Unposted::InDoubt("cut off".to_owned())
        );

        let posted_refused = Status::from(ReviewUnposted::Refused("no permission".to_owned()));
        assert_eq!(
            ReviewUnposted::of(
                posted_refused.message().to_owned(),
                Some(posted_refused.code())
            ),
            ReviewUnposted::Refused("no permission".to_owned())
        );
        let posted_in_doubt = Status::from(ReviewUnposted::InDoubt("timed out".to_owned()));
        assert_eq!(
            ReviewUnposted::of(
                posted_in_doubt.message().to_owned(),
                Some(posted_in_doubt.code())
            ),
            ReviewUnposted::InDoubt("timed out".to_owned())
        );

        let pruned_refused = [
            Status::from(InvalidRequest::new("bad")),
            Status::from(PreconditionFailed::new("no repo")),
            Status::from(UnsentBridge(BridgeError::Unreached(far()))),
            Status::from(unserved("Prune")),
        ];
        for status in pruned_refused {
            assert_eq!(
                Unpruned::of(status.message().to_owned(), Some(status.code())),
                Unpruned::Refused(status.message().to_owned()),
                "{status:?}"
            );
            assert_eq!(
                PhoneUnanswered::of(&status, PhoneRefusals::Others),
                PhoneUnanswered::Refused {
                    why: Explained::plain(status.message()),
                },
                "{status:?}"
            );
        }
        let pruned_in_doubt = [Status::from(CoreError::Stopped)];
        for status in pruned_in_doubt {
            assert_eq!(
                Unpruned::of(status.message().to_owned(), Some(status.code())),
                Unpruned::InDoubt(status.message().to_owned()),
                "{status:?}"
            );
        }

        let forgotten = Status::from(ShowRefused::UnknownWorktree(worktree_id()));
        assert_eq!(
            shows::ended(&forgotten),
            Heard::Forgotten(format!("no worktree has the id {}", worktree_id()))
        );
        for lost in [
            Status::from(ShowRefused::Unkept("locked".to_owned())),
            Status::from(ShowRefused::TooManyClients),
            Status::from(ShowEnded::Unkept("locked".to_owned())),
            Status::from(ShowEnded::TooSlow),
            Status::from(layouts::Stopped),
            Status::from(InvalidRequest::new("no hello")),
        ] {
            assert_eq!(
                shows::ended(&lost),
                Heard::Lost(lost.message().to_owned()),
                "{lost:?}"
            );
        }
    }
}

use std::fmt;
use std::time::Duration;

use tokio::task;
use tonic::{Code, Status};

use crate::answers::Unanswered;
use crate::flows;
use crate::hardware;
use crate::issues::Unfiled;
use crate::layouts::{self, Unrooted, Unshown};
use crate::links::{Of, Unready};
use crate::mux::Failure;
use crate::mux::own::viewer::Unrelayed;
use crate::projects::Failed;
use crate::rebases::Unrebased;
use crate::remote::{self, Destination};
use crate::{client, daemon};

#[derive(Debug)]
pub(crate) enum DaemonError {
    InvalidRequest(InvalidRequest),
    PreconditionFailed(PreconditionFailed),
    Tailnet(TailnetError),
    Core(CoreError),
    Bridge(BridgeError),
    UnsentBridge(UnsentBridge),
    TooManyBridgeStreams(Destination),
    Internal(InternalError),
    Holders(HoldersError),
    LayoutsStopped(layouts::Stopped),
    Unrooted(Unrooted),
    Unshown(Unshown),
    Projects(Failed),
    Unready(Unready),
    WorktreeUnopened(WorktreeUnopened),
    Unrebased(Unrebased),
    Unfiled(Unfiled),
    Unanswered(Unanswered),
    Flows(flows::Unreached),
    Hardware(hardware::Unread),
    Relay(Unrelayed),
}

impl DaemonError {
    #[must_use]
    pub(crate) fn code(&self) -> Code {
        match self {
            DaemonError::InvalidRequest(_)
            | DaemonError::Tailnet(TailnetError::Invalid(_))
            | DaemonError::Bridge(BridgeError::InvalidDestination(_))
            | DaemonError::UnsentBridge(UnsentBridge(BridgeError::InvalidDestination(_)))
            | DaemonError::Projects(Failed::Refused(_)) => Code::InvalidArgument,

            DaemonError::PreconditionFailed(_)
            | DaemonError::UnsentBridge(UnsentBridge(BridgeError::Unreached(_)))
            | DaemonError::Holders(HoldersError::Unkept(_))
            | DaemonError::Unrooted(Unrooted::Unkept(_))
            | DaemonError::Unshown(Unshown::Unkept(_))
            | DaemonError::Projects(Failed::NotKept(_) | Failed::Unwritten(_))
            | DaemonError::Unready(Unready::Failed(_))
            | DaemonError::Unrebased(Unrebased::Refused(_))
            | DaemonError::Unfiled(Unfiled::Refused(_))
            | DaemonError::Unanswered(Unanswered::Refused(_))
            | DaemonError::Relay(Unrelayed::Socket(_)) => Code::FailedPrecondition,

            DaemonError::Tailnet(TailnetError::Unserved(_)) => Code::PermissionDenied,

            DaemonError::Unrooted(Unrooted::UnknownProject(_) | Unrooted::UnknownWorktree(_))
            | DaemonError::Unshown(Unshown::UnknownWorktree(_))
            | DaemonError::Projects(Failed::Gone(_))
            | DaemonError::Unready(Unready::Nowhere(_)) => Code::NotFound,

            DaemonError::Projects(Failed::Nests(_)) => Code::AlreadyExists,

            DaemonError::Projects(Failed::Stale(_))
            | DaemonError::Unready(Unready::InDoubt(_))
            | DaemonError::WorktreeUnopened(_)
            | DaemonError::Unrebased(Unrebased::InDoubt(_))
            | DaemonError::Unfiled(Unfiled::InDoubt(_))
            | DaemonError::Unanswered(Unanswered::Changed) => Code::Aborted,

            DaemonError::Core(CoreError::TooManyQuestions | CoreError::TooManyWatchers)
            | DaemonError::TooManyBridgeStreams(_)
            | DaemonError::Unshown(Unshown::TooManyClients | Unshown::TooSlow)
            | DaemonError::Relay(Unrelayed::Full) => Code::ResourceExhausted,

            DaemonError::Core(CoreError::TimedOut(_)) => Code::DeadlineExceeded,

            DaemonError::Core(CoreError::Stopped)
            | DaemonError::Bridge(BridgeError::Unreached(_))
            | DaemonError::LayoutsStopped(_)
            | DaemonError::Projects(
                Failed::Unclosed(_) | Failed::Unopened(_) | Failed::KeptUntold,
            )
            | DaemonError::Unanswered(Unanswered::Unreached(Failure::Own(_)))
            | DaemonError::Flows(flows::Unreached::Stopped | flows::Unreached::TimedOut(_))
            | DaemonError::Hardware(
                hardware::Unread::CpuNotANumber(_) | hardware::Unread::NoMemory,
            )
            | DaemonError::Relay(Unrelayed::Unreached(_)) => Code::Unavailable,

            DaemonError::Unanswered(Unanswered::Unreached(Failure::Called(reply))) => {
                if reply.code() == Code::NotFound {
                    Code::NotFound
                } else {
                    Code::Unavailable
                }
            }

            DaemonError::Internal(_)
            | DaemonError::Holders(HoldersError::Corrupt(_))
            | DaemonError::Unanswered(Unanswered::Unreached(Failure::Unread(_))) => Code::Internal,

            DaemonError::Relay(Unrelayed::Mux(status)) => {
                if status.code() == Code::Ok {
                    Code::Internal
                } else {
                    status.code()
                }
            }
        }
    }
}

impl fmt::Display for DaemonError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            DaemonError::InvalidRequest(error) => write!(f, "{error}"),
            DaemonError::PreconditionFailed(error) => write!(f, "{error}"),
            DaemonError::Tailnet(error) => write!(f, "{error}"),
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
            DaemonError::Unrooted(error) => write!(f, "{error}"),
            DaemonError::Unshown(error) => write!(f, "{error}"),
            DaemonError::Projects(error) => write!(f, "{error}"),
            DaemonError::Unready(error) => write!(f, "{error}"),
            DaemonError::WorktreeUnopened(error) => write!(f, "{error}"),
            DaemonError::Unrebased(error) => write!(f, "{error}"),
            DaemonError::Unfiled(error) => write!(f, "{error}"),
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
        let code = error.code();
        assert_ne!(code, Code::Ok, "DaemonError must never map to Code::Ok");
        Status::new(code, error.to_string())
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
    pub(crate) fn field(field: &str, why: impl fmt::Display) -> InvalidRequest {
        assert!(
            !field.is_empty(),
            "InvalidRequest::field requires a non-empty field name"
        );
        InvalidRequest(format!("{field}: {why}"))
    }

    #[must_use]
    pub(crate) fn zero_id(field: &str) -> InvalidRequest {
        assert!(
            !field.is_empty(),
            "InvalidRequest::zero_id requires a non-empty field name"
        );
        InvalidRequest(format!("{field}: no id is 0"))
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
pub(crate) enum TailnetError {
    Unserved(String),
    Invalid(InvalidRequest),
}

impl fmt::Display for TailnetError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            TailnetError::Unserved(call) => {
                write!(
                    f,
                    "{call} is not served over the tailnet, only on this machine"
                )
            }
            TailnetError::Invalid(invalid) => write!(f, "{invalid}"),
        }
    }
}

impl std::error::Error for TailnetError {}

impl From<InvalidRequest> for TailnetError {
    fn from(invalid: InvalidRequest) -> TailnetError {
        TailnetError::Invalid(invalid)
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum CoreError {
    TooManyQuestions,
    TooManyWatchers,
    Stopped,
    TimedOut(Duration),
}

impl fmt::Display for CoreError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            CoreError::TooManyQuestions => f.write_str("the daemon has too many questions open"),
            CoreError::TooManyWatchers => f.write_str("too many clients wait for the host"),
            CoreError::Stopped => f.write_str("the daemon's core has stopped"),
            CoreError::TimedOut(wait) => f.write_str(&client::unanswered(*wait)),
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
pub(crate) enum RootError {
    Stopped(layouts::Stopped),
    Unrooted(Unrooted),
}

impl fmt::Display for RootError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            RootError::Stopped(stopped) => write!(f, "{stopped}"),
            RootError::Unrooted(unrooted) => write!(f, "{unrooted}"),
        }
    }
}

impl std::error::Error for RootError {}

impl From<layouts::Stopped> for RootError {
    fn from(stopped: layouts::Stopped) -> RootError {
        RootError::Stopped(stopped)
    }
}

impl From<Unrooted> for RootError {
    fn from(unrooted: Unrooted) -> RootError {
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

#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct WorktreeUnopened {
    pub(crate) folder: String,
    pub(crate) of: Of,
    pub(crate) why: String,
}

impl fmt::Display for WorktreeUnopened {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let WorktreeUnopened { folder, of, why } = self;
        write!(
            f,
            "{folder} is {of}'s worktree, and it is not opened: {why}"
        )
    }
}

impl std::error::Error for WorktreeUnopened {}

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

impl From<RootError> for DaemonError {
    fn from(error: RootError) -> DaemonError {
        match error {
            RootError::Stopped(stopped) => DaemonError::LayoutsStopped(stopped),
            RootError::Unrooted(unrooted) => DaemonError::Unrooted(unrooted),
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
    TailnetError => Tailnet,
    CoreError => Core,
    BridgeError => Bridge,
    UnsentBridge => UnsentBridge,
    InternalError => Internal,
    HoldersError => Holders,
    layouts::Stopped => LayoutsStopped,
    Unrooted => Unrooted,
    Unshown => Unshown,
    Failed => Projects,
    Unready => Unready,
    WorktreeUnopened => WorktreeUnopened,
    Unrebased => Unrebased,
    Unfiled => Unfiled,
    Unanswered => Unanswered,
    flows::Unreached => Flows,
    hardware::Unread => Hardware,
    Unrelayed => Relay,
}

impl From<HeldBridgeError> for Status {
    fn from(error: HeldBridgeError) -> Status {
        Status::from(DaemonError::from(error))
    }
}

impl From<RootError> for Status {
    fn from(error: RootError) -> Status {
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
    use lune_phone::{Refusals as PhoneRefusals, Unanswered as PhoneUnanswered};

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

    #[test]
    fn every_daemon_error_maps_to_its_code_and_preserves_display() {
        let cases: Vec<(DaemonError, Code, String)> = vec![
            (
                InvalidRequest::new("bad").into(),
                Code::InvalidArgument,
                "bad".to_owned(),
            ),
            (
                InvalidRequest::field("dir", "relative").into(),
                Code::InvalidArgument,
                "dir: relative".to_owned(),
            ),
            (
                InvalidRequest::zero_id("project").into(),
                Code::InvalidArgument,
                "project: no id is 0".to_owned(),
            ),
            (
                PreconditionFailed::new("not ready").into(),
                Code::FailedPrecondition,
                "not ready".to_owned(),
            ),
            (
                TailnetError::Unserved("Info".to_owned()).into(),
                Code::PermissionDenied,
                "Info is not served over the tailnet, only on this machine".to_owned(),
            ),
            (
                TailnetError::Invalid(InvalidRequest::field("opens", "bad")).into(),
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
                CoreError::TimedOut(daemon::WATCH).into(),
                Code::DeadlineExceeded,
                client::unanswered(daemon::WATCH),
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
                Unrooted::Unkept("locked".to_owned()).into(),
                Code::FailedPrecondition,
                "locked".to_owned(),
            ),
            (
                Unrooted::UnknownProject(project_id()).into(),
                Code::NotFound,
                format!("no project has the id {}", project_id()),
            ),
            (
                Unrooted::UnknownWorktree(worktree_id()).into(),
                Code::NotFound,
                format!("no worktree has the id {}", worktree_id()),
            ),
            (
                Unshown::TooManyClients.into(),
                Code::ResourceExhausted,
                format!(
                    "{} clients show layouts, as many as may",
                    layouts::CLIENTS_MAX
                ),
            ),
            (
                Unshown::Unkept("locked".to_owned()).into(),
                Code::FailedPrecondition,
                "locked".to_owned(),
            ),
            (
                Unshown::UnknownWorktree(worktree_id()).into(),
                Code::NotFound,
                format!("no worktree has the id {}", worktree_id()),
            ),
            (
                Unshown::TooSlow.into(),
                Code::ResourceExhausted,
                format!(
                    "the client read too slowly, with {} answers unread",
                    layouts::ANSWERS_MAX
                ),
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
                WorktreeUnopened {
                    folder: "/tmp/wt".to_owned(),
                    of: Of::parse("feat").unwrap(),
                    why: "locked".to_owned(),
                }
                .into(),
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
                flows::Unreached::TimedOut(daemon::WATCH).into(),
                Code::Unavailable,
                format!(
                    "the flows actor did not answer within {}s",
                    daemon::WATCH.as_secs()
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
                Unrelayed::Mux(Status::not_found("no terminal")).into(),
                Code::NotFound,
                "lune-mux: no terminal".to_owned(),
            ),
            (
                Unrelayed::Mux(Status::unavailable("mux down")).into(),
                Code::Unavailable,
                "lune-mux: mux down".to_owned(),
            ),
            (
                Unrelayed::Mux(Status::ok("bogus ok")).into(),
                Code::Internal,
                "lune-mux: bogus ok".to_owned(),
            ),
        ];
        for (error, expected_code, expected_message) in cases {
            let display = error.to_string();
            let status = Status::from(error);
            assert_eq!(status.code(), expected_code, "{display}");
            assert_eq!(status.message(), expected_message);
            assert_eq!(display, expected_message);
        }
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
        let refused: [Status; 8] = [
            ChangeError::Invalid(InvalidRequest::new("bad")).into(),
            ChangeError::Failed(Failed::Refused("bad".to_owned())).into(),
            ChangeError::Failed(Failed::NotKept("unkept".to_owned())).into(),
            ChangeError::Failed(Failed::Unwritten("readonly".to_owned())).into(),
            ChangeError::Failed(Failed::Stale("stale".to_owned())).into(),
            ChangeError::Failed(Failed::Gone("gone".to_owned())).into(),
            UnsentBridge(BridgeError::Unreached(far())).into(),
            UnsentBridge(BridgeError::InvalidDestination("bad".to_owned())).into(),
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
                    why: status.message().to_owned(),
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
                why: "inside".to_owned(),
            }
        );

        let in_doubt: [Status; 4] = [
            ChangeError::Stopped(layouts::Stopped).into(),
            Failed::Unclosed("half".to_owned()).into(),
            Failed::Unopened("no term".to_owned()).into(),
            Failed::KeptUntold.into(),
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
                    why: status.message().to_owned(),
                },
                "{status:?}"
            );
        }
    }

    #[test]
    fn paste_and_make_worktree_clients_branch_identically_on_mapped_codes() {
        let nowhere = [
            Status::from(Unready::Nowhere("no clone".to_owned())),
            Status::from(RootError::Unrooted(Unrooted::UnknownProject(project_id()))),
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
                    why: status.message().to_owned(),
                },
                "{status:?}"
            );
        }

        let failed = [
            Status::from(Unready::Failed("dirty".to_owned())),
            Status::from(InvalidRequest::new("bad")),
            Status::from(HoldersError::Unkept("locked".to_owned())),
            Status::from(RootError::Unrooted(Unrooted::Unkept("locked".to_owned()))),
            Status::from(PreconditionFailed::new("folder project")),
            Status::from(UnsentBridge(BridgeError::Unreached(far()))),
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
                    why: status.message().to_owned(),
                },
                "{status:?}"
            );
        }

        let in_doubt = [
            Status::from(Unready::InDoubt("cut off".to_owned()).for_branch()),
            Status::from(WorktreeUnopened {
                folder: "/tmp/wt".to_owned(),
                of: Of::parse("feat").unwrap(),
                why: "stopped".to_owned(),
            }),
            Status::from(HoldersError::Corrupt("corrupt".to_owned())),
            Status::from(RootError::Stopped(layouts::Stopped)),
            Status::from(BridgeError::Unreached(far())),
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
                    why: status.message().to_owned(),
                },
                "{status:?}"
            );
        }
    }

    #[test]
    fn rebase_file_issue_prune_and_show_clients_branch_identically_on_mapped_codes() {
        let rebased_refused = [
            Status::from(Unrebased::Refused("dirty".to_owned())),
            Status::from(InvalidRequest::new("bad branch")),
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
                    why: status.message().to_owned(),
                },
                "{status:?}"
            );
        }
        let rebased_in_doubt = [
            Status::from(Unrebased::InDoubt("killed".to_owned())),
            Status::from(BridgeError::Unreached(far())),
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
                    why: status.message().to_owned(),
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
        ];
        for status in filed_refused {
            assert_eq!(
                Unfiled::of(status.message().to_owned(), Some(status.code())),
                Unfiled::Refused(status.message().to_owned()),
                "{status:?}"
            );
            assert_eq!(
                PhoneUnanswered::of(&status, PhoneRefusals::Filings),
                PhoneUnanswered::Refused {
                    why: status.message().to_owned(),
                },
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
        assert_eq!(
            PhoneUnanswered::of(&filed_in_doubt, PhoneRefusals::Filings),
            PhoneUnanswered::InDoubt {
                why: "lost".to_owned(),
            }
        );

        let pruned_refused = [
            Status::from(InvalidRequest::new("bad")),
            Status::from(PreconditionFailed::new("no repo")),
        ];
        for status in pruned_refused {
            assert_eq!(
                Unpruned::of(status.message().to_owned(), Some(status.code())),
                Unpruned::Refused(status.message().to_owned()),
                "{status:?}"
            );
        }
        let pruned_in_doubt = [
            Status::from(BridgeError::Unreached(far())),
            Status::from(CoreError::Stopped),
        ];
        for status in pruned_in_doubt {
            assert_eq!(
                Unpruned::of(status.message().to_owned(), Some(status.code())),
                Unpruned::InDoubt(status.message().to_owned()),
                "{status:?}"
            );
        }

        let forgotten = Status::from(Unshown::UnknownWorktree(worktree_id()));
        assert_eq!(
            shows::ended(&forgotten),
            Heard::Forgotten(format!("no worktree has the id {}", worktree_id()))
        );
        for lost in [
            Status::from(Unshown::Unkept("locked".to_owned())),
            Status::from(Unshown::TooManyClients),
            Status::from(Unshown::TooSlow),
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

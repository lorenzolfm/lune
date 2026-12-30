use std::cell::Cell;
use std::collections::{BTreeSet, HashMap, HashSet, VecDeque};
use std::convert::Infallible;
use std::fs::{self, OpenOptions};
use std::io::{self, ErrorKind, Write as _};
use std::mem;
use std::num::{NonZeroU32, NonZeroU64};
use std::os::unix::ffi::OsStrExt as _;
use std::path::{Path, PathBuf};
use std::pin::Pin;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::{self, SyncSender, TrySendError};
use std::sync::{Arc, Mutex, PoisonError};
use std::task::{Context, Poll};
use std::time::{Duration, Instant, SystemTime};

use lune_domain::agent::{FlowHarness, Harness, LaunchOptions};
use lune_domain::flows::{FlowEntry, PrOpening, StepLimitsUpdate, StepSaid, StepStamp};
use lune_domain::mux::TerminalKey;
use lune_domain::projects::{
    AskedFolder, CloneTarget, Dir, Holders, Name, Opens, OwnedFolder, ProjectName,
    folder_has_one_worktree,
};
use lune_domain::projects::{ProjectId, WorktreeId};
use lune_protocol::diff::RelativePath;
use lune_protocol::folder::Claimant;
use lune_protocol::github::NameWithOwner;
use lune_protocol::machine::MachineId;
use lune_protocol::said::Said;
use lune_protocol::socket::{Bound, Found};
use lune_protocol::watch::{HostVersion, LocalVersion};
use tokio::net::UnixListener;
use tokio::runtime::Handle;
use tokio::sync::{Mutex as AsyncMutex, OwnedSemaphorePermit, oneshot};
use tokio::task;
use tokio::time::{timeout, timeout_at};
use tokio_stream::wrappers::{ReceiverStream, UnixListenerStream};
use tokio_stream::{Stream, StreamExt as _};
use tonic::transport::Server;
use tonic::{Code, Request, Response, Status, Streaming};
use tower::layer::layer_fn;

use crate::ack::{self, Inspection as AckInspection, Submission as AckSubmission, Unposted};
use crate::answers::{self, Answer, Runs};
use crate::api::change_projects_request::{self, AddWorktree, Join};
use crate::api::clone_repository_response::Landed as ClonedLanded;
use crate::api::daemon_frames_server::{DaemonFrames, DaemonFramesServer};
use crate::api::daemon_server::{Daemon, DaemonServer};
use crate::api::keep_checks_response::{self, Failed as FailedCheck};
use crate::api::keep_image_request::{Image, Part};
use crate::api::list_github_repositories_response::GithubRepository as ApiGitHubRepository;
use crate::api::list_repositories_response::Repository;
use crate::api::list_skills_response::Skill;
use crate::api::make_worktree_response::Landed;
use crate::api::update_mux_response;
use crate::api::{
    self, AnswerRequest, AskRequest, AskResponse, AskReviewRequest, BuildsRequest, BuildsResponse,
    ChangeProjectsRequest, ChangeProjectsResponse, CloneRepositoryRequest, CloneRepositoryResponse,
    CloseForwardRequest, CloseForwardResponse, ControlFlowRequest, CreateIssueRequest,
    CreatePullRequestRequest, CreatePullRequestResponse, DraftIssueRequest, DraftIssueResponse,
    DraftSourceControlRequest, DraftSourceControlResponse, DumpTerminalRequest,
    DumpTerminalResponse, FileIssueRequest, FileIssueResponse, FlowStateResponse, FocusViewRequest,
    FramesRequest, GitCommitRequest, GitCommitResponse, GitPushRequest, GitPushResponse,
    GitStageRequest, GitStageResponse, GitStatusRequest, GitStatusResponse, HardwareRequest,
    HardwareResponse, HoldSizeRequest, HoldSizeResponse, InfoResponse, InspectPullAckRequest,
    InspectPullAckResponse, InspectReviewPostRequest, InspectReviewPostResponse,
    IssueRepositoriesRequest, IssueRepositoriesResponse, JournalRequest, JournalResponse,
    KeepChecksRequest, KeepChecksResponse, KeepHandoffRequest, KeepHandoffResponse,
    KeepImageRequest, KeepImageResponse, KeepPrintedRequest, KeepPrintedResponse,
    ListAgentsResponse, ListContentsRequest, ListContentsResponse, ListFlowsRequest,
    ListFlowsResponse, ListForwardsRequest, ListForwardsResponse, ListGithubRepositoriesRequest,
    ListGithubRepositoriesResponse, ListListeningPortsRequest, ListListeningPortsResponse,
    ListOrchestratorsRequest, ListOrchestratorsResponse, ListQuickCommandsRequest,
    ListQuickCommandsResponse, ListRepositoriesRequest, ListRepositoriesResponse,
    ListResumeRequest, ListResumeResponse, ListScratchRequest, ListScratchResponse,
    ListSessionsRequest, ListSessionsResponse, ListSkillsRequest, ListSkillsResponse,
    ListWorkRequest, ListWorkResponse, ListWorktreeFilesRequest, ListWorktreeFilesResponse,
    MakeWorktreeRequest, MakeWorktreeResponse, MoveFlowRequest, MoveFlowResponse,
    NewProjectRequest, NewProjectResponse, NoteInputRequest, OpenForwardRequest,
    OpenForwardResponse, OpenTerminalRequest, OpenTerminalResponse, PasteRequest, PasteResponse,
    PostPullAckRequest, PostPullAckResponse, PostReviewCommentsRequest, PostReviewCommentsResponse,
    PromoteScratchRequest, PromoteScratchResponse, PruneRequest, PruneResponse, PrunesRequest,
    PrunesResponse, ReadDiffRequest, ReadDiffResponse, ReadWorktreeFileRequest,
    ReadWorktreeFileResponse, RebaseRequest, RebaseResponse, ReloadResumeRequest,
    ReloadResumeResponse, ReportFlowStepRequest, ReportFlowStepResponse, SayRequest,
    SearchSessionsRequest, SearchSessionsResponse, SendInputRequest, SetFlowHoldRequest,
    SetFlowHoldResponse, SetFlowLimitsRequest, SetFlowLimitsResponse, SetReviewHiddenRequest,
    SetReviewHiddenResponse, ShowRequest, ShowResponse, StartFlowRequest, StartOrchestratorRequest,
    StartOrchestratorResponse, StartReviewFixFlowRequest, StartReviewFlowRequest,
    StartScratchRequest, StartScratchResponse, StopOrchestratorRequest, StopOrchestratorResponse,
    TalkBriefRequest, TalkBriefResponse, TranscriptEndsRequest, TranscriptEndsResponse,
    TunnelFromClient, TunnelFromServer, UnwatchReviewRequest, UnwatchReviewResponse,
    UpdateAskViewRequest, UpdateAskViewResponse, UpdateMuxRequest, UpdateMuxResponse,
    WaitingRequest, WaitingResponse, WatchReviewRequest,
};
use crate::asks::{AskMode, AskScope, Asked, ReviewAsk, SessionModes, Step};
use crate::checks::{Failing, Log};
use crate::core::{self, AllSnapshot, Command, LocalSnapshot, Wakes, WatchDecision};
use crate::files::{self, FileReadError};
use crate::folder::{self, Refusal};
use crate::forwards::{self, CloseTarget, Forwards, OpenError, OpenSpec};
use crate::hardware;
use crate::images::{self, Keeping, Size};
use crate::issues::{self, Creation, Filing, Unfiled};
use crate::layouts::{self, Root, Rooted};
use crate::links::{self, Branch, Doings, Of, Pasted, Telling, Unready};
use crate::mux::own::api::{FromViewer, PackedToViewer, ToViewer};
use crate::mux::own::{server, viewer};
use crate::panics::Hooked;
use crate::printed::Kept as KeptFile;
use crate::projects::{Changed, Lock, Outcome, Store};
use crate::prunes::{self, Lunes, Occupied};
use crate::rebases;
use crate::remote::{Bridges, Bridging, Destination, Standing};
use crate::sayings::ToSay;
use crate::source_control::{
    self, DraftKind, ManualPush, PushOutcome, StageChange, StageTarget, Uncommitted, Uncreated,
};
use crate::statuses::ReportedAgent;
use crate::tasks::AbortOnDrop;
use crate::transcripts::{self, Reading, SessionId};
use crate::{
    agent, agent_defaults, agy, builds, checks, claude, claude_status, client, codex,
    custom_agents, devices, discovery, eza, fetches, flows, git, github, journal, keeps, log,
    machine, needs, orchestrators, owns, pairing, pi, ports, printed, program, projects,
    push_devices, release, remote, repositories, review_watch, sessions, skills, state, tailnet,
    talk, terminate, topics, watch, work,
};

mod flow_terms;
mod over_tailnet;
pub(crate) mod status;
mod watching;

use over_tailnet::{OverTailnet, TailnetGate};
use status::{
    BridgeError, ChangeError, CloneUnopened, CoreError, DaemonError, HeldBridgeError, HoldersError,
    IdField, InternalError, InvalidRequest, NewUnopened, PreconditionFailed, RequestField,
    RootError, StartError, UnsentBridge, UnservedCall, WorktreeUnopened,
};
use watching::{Counted, Waits, Watching};

pub const LISTENING: lune_protocol::ReadyPrefix =
    lune_protocol::ReadyPrefix::try_new("luned: listening on ")
        .expect("luned readiness prefix is valid");

pub const SWEEP: Duration = Duration::from_secs(2);

pub const GIT_STATUS_SWEEP: Duration = Duration::from_secs(5);

const FETCH_SWEEP: Duration = Duration::from_mins(5);

const PULL_REQUEST_SWEEP: Duration = Duration::from_mins(2);

const PENDING_CHECKS_SWEEP: Duration = Duration::from_secs(15);

const STREAMED_SWEEP: Duration = Duration::from_mins(10);

const FINISHED_PULL_REQUEST_SWEEP: Duration = Duration::from_hours(24);

const PULL_REQUEST_RESTS: github::Rests =
    github::Rests::try_new(PENDING_CHECKS_SWEEP, PULL_REQUEST_SWEEP, STREAMED_SWEEP)
        .expect("pending rest cannot exceed settled rest, nor settled the streamed one")
        .with_finished(FINISHED_PULL_REQUEST_SWEEP)
        .expect("finished rest cannot be shorter than streamed rest");

const KEEPS_SWEEP: Duration = Duration::from_hours(1);

const _: () = assert!(!SWEEP.is_zero(), "daemon sweep interval is positive");
const _: () = assert!(!KEEPS_SWEEP.is_zero(), "keeps sweep interval is positive");

pub const WATCH: Duration = Duration::from_secs(4);

const _: () = assert!(!WATCH.is_zero());
const _: () = assert!(WATCH.as_millis() < client::ANSWER.waits().as_millis());

#[must_use]
pub fn parked_watch(version: HostVersion) -> String {
    format!("a watch waits for a change past {version}")
}

pub(crate) const QUESTIONS_MAX: u32 = 16;

pub const ANSWERING_MAX: Duration = Duration::from_mins(2);

const _: () = assert!(!ANSWERING_MAX.is_zero());

const BRIDGED_ASKS_MIN: usize = 4;

const _: () = assert!(remote::HELD_MAX + BRIDGED_ASKS_MIN == QUESTIONS_MAX as usize);

const RUNS_IN_ON: &str = "runs_in names a terminal of this machine, and on names another";

const STEPS_WAITING: usize = 64;

pub(super) const UNTALKED: &str =
    "the turn ended with no answer, as the daemon's runner of it failed";

pub(crate) const BRIDGED_STREAM_WINDOW_BYTES: u32 = 1024 * 1024;

pub(crate) const fn connection_window_bytes(stream_window_bytes: u32) -> u32 {
    QUESTIONS_MAX * stream_window_bytes
}

const _: () = assert!(
    connection_window_bytes(BRIDGED_STREAM_WINDOW_BYTES) <= i32::MAX as u32,
    "a window of every unread stream fits in what HTTP/2 lets a connection hold"
);

pub(crate) fn configure_server(server: Server) -> Server {
    server
        .max_concurrent_streams(QUESTIONS_MAX)
        .http2_adaptive_window(Some(false))
        .initial_stream_window_size(BRIDGED_STREAM_WINDOW_BYTES)
        .initial_connection_window_size(connection_window_bytes(BRIDGED_STREAM_WINDOW_BYTES))
}

pub const ALONE: Duration = Duration::from_secs(30);

const _: () = assert!(
    ALONE.as_secs() > SWEEP.as_secs(),
    "luned is alone over more than one look"
);

pub const DRAIN: Duration = Duration::from_secs(2);

const _: () = assert!(DRAIN.as_millis() > 0, "luned drains clients before exiting");

pub const LISTENS_WITHIN: Duration = Duration::from_secs(3);

const _: () = assert!(
    crate::projects::HELD_WAIT_MAX.as_millis() < LISTENS_WITHIN.as_millis(),
    "a fresh luned waits out the last one's projects lock within the time it has to listen"
);

pub struct Claim(lune_protocol::folder::Claim);

impl Claim {
    pub fn take(folder: &Path) -> Result<Claim, Refusal> {
        let uid = rustix::process::getuid().as_raw();
        lune_protocol::folder::claim(folder, uid, Claimant::Luned).map(Claim)
    }

    #[must_use]
    pub fn folder(&self) -> &Path {
        self.0.folder()
    }

    #[must_use]
    pub fn socket(&self) -> &Path {
        self.0.socket()
    }

    fn bind(&self) -> io::Result<(UnixListener, Bound)> {
        let (listener, bound) = self.0.bind()?;
        listener.set_nonblocking(true)?;
        Ok((UnixListener::from_std(listener)?, bound))
    }
}

pub async fn serve(
    _hooked: Hooked,
    claim: &Claim,
    projects: Result<Lock, String>,
    unkept: Option<String>,
    detached: bool,
) -> io::Result<()> {
    let (listener, bound) = claim.bind()?;
    let projects_kept = projects.is_ok();
    let devices_file = if projects_kept {
        let devices_file = tailnet::in_own_home()
            .and_then(|()| state::path(devices::FILE).map_err(|unset| unset.to_string()));
        if let Err(why) = &devices_file {
            log::say(&format!("{why}, so luned stays off the tailnet"));
        }
        devices_file.ok()
    } else {
        None
    };
    let machine = if projects_kept {
        let machine = machine::kept();
        if let Err(why) = &machine {
            log::say(&format!("{why}, so luned tells no id of its own"));
        }
        if let Ok(machine) = &machine
            && let Err(why) = journal::start(*machine)
        {
            log::say(&format!("{why}, so luned keeps no journal"));
        }
        machine.ok()
    } else {
        None
    };
    let ask_sessions = Arc::new(SessionModes::open(projects_kept));
    let started = SystemTime::now();
    let (wake_git, git_woken) = mpsc::sync_channel(1);
    let (wake_github, github_woken) = mpsc::sync_channel(1);
    let (wake_projects, projects_woken) = mpsc::sync_channel(1);
    let github = wake_github.clone();
    let wakes = Wakes {
        git: wake_git.clone(),
        github,
        projects: wake_projects.clone(),
    };
    let core = core::start(wakes)?;
    let store = Store::open(projects, core.clone())?;
    if let Some(why) = store.unkept() {
        log::say(why);
    }
    let (wake_owns, owns_woken) = mpsc::sync_channel(1);
    let saved_flows = flows::open();
    let layouts = layouts::start(
        core.clone(),
        store,
        &saved_flows.ship_steps(),
        wake_owns.clone(),
        SWEEP,
    )?;
    projects::follow(
        core.clone(),
        layouts.clone(),
        wake_projects,
        projects_woken,
        SWEEP,
    )?;
    let (end, ending) = oneshot::channel();
    let folders = transcripts::Folders {
        claude: claude::folder(),
        agy: agy::folder(),
        pi: pi::folder(),
        codex: codex::folder(),
    };
    let custom_registry = Arc::new(custom_agents::load());
    for warning in &custom_registry.warnings {
        log::say(&format!("config.toml: {warning}"));
    }
    let watchers = Arc::new(Watchers::default());
    let owns = Arc::new(AtomicBool::new(false));
    let has_forwards = Arc::new(AtomicBool::new(false));
    follow(&core, claim.folder(), folders.clone())?;
    let codex_folder = folders
        .codex
        .clone()
        .map(transcripts::Folder::into_path_buf);
    if codex_folder.is_none() {
        log::say("neither CODEX_HOME nor HOME names a folder, to find Codex's threads in");
    }
    discovery::follow(
        core.clone(),
        codex_folder,
        Arc::clone(&custom_registry),
        watchers.standing.subscribe(),
        watchers.shown.subscribe(),
        SWEEP,
    )?;
    let queued = Arc::new(AtomicBool::new(false));
    let overnight = Arc::new(AtomicBool::new(false));
    let _standing = AbortOnDrop::new(tokio::spawn(stand(
        watchers.clone(),
        owns.clone(),
        has_forwards.clone(),
        queued.clone(),
        overnight.clone(),
        bound.clone(),
        end,
    )));
    let push_devices = Arc::new(if projects_kept {
        push_devices::PushDeviceStore::open_default()
    } else {
        push_devices::PushDeviceStore::in_memory()
    });
    let talk = talk::TalkHandle::start_with_push_devices(
        core.clone(),
        projects_kept,
        Arc::clone(&ask_sessions),
        Arc::clone(&push_devices),
        machine,
        devices_file.clone(),
    )?;
    owns::follow(
        core.clone(),
        layouts.clone(),
        talk.clone(),
        (wake_owns, owns_woken),
        owns,
        Arc::clone(&custom_registry),
        SWEEP,
    )?;
    let git_refresher = git::follow(core.clone(), wake_git, git_woken, GIT_STATUS_SWEEP)?;
    let wake_fetches = fetches::follow(core.clone(), FETCH_SWEEP)?;
    let wake_github_flows = wake_github.clone();
    let wake_github_watch = wake_github.clone();
    let (flows, flows_wake) = flows::start(
        saved_flows,
        core.clone(),
        layouts.clone(),
        wake_github_flows,
        overnight,
        folders.clone(),
    )?;
    let (review_watch, watch_wake) =
        review_watch::start(core.clone(), flows.clone(), wake_github_watch)?;
    let orchestrators = orchestrators::start(core.clone(), layouts.clone(), projects_kept)?;
    let automations = crate::automations::start(core.clone(), projects_kept)?;
    flows
        .send(flows::Command::AttachReviewWatch(review_watch.clone()))
        .map_err(|_| io::Error::other("flows stopped before attaching review watch"))?;
    let (listeners, github_wake) = github::follow(
        core.clone(),
        (wake_github, github_woken),
        PULL_REQUEST_RESTS,
        wake_fetches,
        Some(watch_wake),
        Some(flows_wake),
    )?;
    core.send(Command::AttachFlows(flows.clone()))
        .map_err(|_| io::Error::other("core stopped before attaching flows"))?;
    layouts
        .send(layouts::Command::AttachFlows(flows.clone()))
        .map_err(|_| io::Error::other("layouts stopped before attaching flows"))?;
    let _queue = projects_kept.then(|| {
        AbortOnDrop::new(tokio::spawn(talk::queue::follow(
            core.clone(),
            layouts.clone(),
            flows.clone(),
            queued,
        )))
    });
    let bridges = Arc::new(Bridges::default());
    let forwards = Arc::new(Forwards::new(
        Arc::clone(&bridges),
        core.clone(),
        has_forwards,
    ));
    let folder = claim.folder().to_owned();
    let standing = watchers.standing.subscribe();
    remote::follow(
        core.clone(),
        standing,
        SWEEP,
        folder,
        Arc::clone(&bridges),
        Arc::clone(&forwards),
    )?;
    topics::follow(
        core.clone(),
        watchers.shown.subscribe(),
        folders.clone(),
        started,
        SWEEP,
    )?;
    publish_needs(&core);
    let _sweeping = AbortOnDrop::new(tokio::spawn(sweep_keeps(claim.folder().to_owned())));
    let _cleanup = projects_kept.then(|| {
        AbortOnDrop::new(tokio::spawn(sweep_cleanup(
            core.clone(),
            flows.clone(),
            prunes::config::config_path(),
        )))
    });
    log::say(&format!("listening on {}", claim.socket().display()));
    if let Some(why) = unkept {
        log::say(&format!("what goes wrong is kept in no log: {why}"));
    }
    let listings = Arc::new(work::Listings::default());
    let pairing = Arc::new(pairing::PairingManager::new());
    let tailnet_state = Arc::new(tailnet::TailnetState::default());
    let tailnet_wake = Arc::new(tokio::sync::Notify::new());
    let host = Arc::new(Host {
        started,
        machine,
        folders,
        core,
        watchers,
        bridges,
        layouts,
        flows,
        review_watch,
        orchestrators,
        automations,
        talk,
        listings,
        git_refresher,
        github_wake,
        ask_sessions,
        chat_turns: Arc::default(),
        hardware: Arc::default(),
        cloning: Arc::default(),
        promoting: Arc::default(),
        ack_posts: Arc::default(),
        forwards,
        sessions: Arc::default(),
        push_devices,
        devices_file: devices_file.clone(),
        pairing: Arc::clone(&pairing),
        tailnet_state: Arc::clone(&tailnet_state),
        tailnet_wake: Arc::clone(&tailnet_wake),
    });
    let (begun, beginning) = oneshot::channel();
    let (closing, closed) = tokio::sync::watch::channel(false);
    let ended = async move {
        if ending.await.is_err() {
            log::say("luned no longer follows what keeps it, and so it ends");
        }
        listeners.end();
        if let Err(error) = bound.unbind() {
            log::say(&format!("{}: {error}", bound.socket().display()));
        }
        let was_closed = closing.send_replace(true);
        assert!(!was_closed, "luned closes only once");
        match begun.send(()) {
            Ok(()) | Err(()) => {}
        }
    };
    let router = |server: Server| {
        configure_server(server).layer(layer_fn(|routes| {
            client::Within::new(routes, ANSWERING_MAX, status::answer_timed_out)
        }))
    };
    let mut tailnet_served = if let Some(devices_file) = devices_file {
        let mut closed = closed;
        let closed = async move {
            match closed.wait_for(|closed| *closed).await {
                Ok(_) | Err(_) => {}
            }
        };
        let incoming = tailnet::incoming(
            SWEEP,
            devices_file,
            Arc::clone(&pairing),
            Arc::clone(&tailnet_state),
            Arc::clone(&tailnet_wake),
        );
        let served = configure_server(tailnet::server())
            .layer(layer_fn(|routes| {
                client::Within::new(
                    TailnetGate::new(routes),
                    ANSWERING_MAX,
                    status::answer_timed_out,
                )
            }))
            .add_service(DaemonServer::new(OverTailnet(Arc::clone(&host))))
            .add_service(DaemonFramesServer::new(OverTailnet(Arc::clone(&host))))
            .serve_with_incoming_shutdown(incoming, closed);
        Some(AbortOnDrop::new(tokio::spawn(async move {
            if let Err(error) = served.await {
                log::say(&format!("the tailnet is no longer served: {error}"));
            }
        })))
    } else {
        None
    };
    let mut served = AbortOnDrop::new(tokio::spawn(
        router(Server::builder())
            .add_service(DaemonFramesServer::from_arc(Arc::clone(&host)))
            .add_service(DaemonServer::from_arc(host))
            .serve_with_incoming_shutdown(UnixListenerStream::new(listener), ended),
    ));
    if detached {
        announce_ready(claim);
    }
    if beginning.await.is_err() {
        log::say("luned server exited before shutdown was signalled");
    }
    let drained = async move {
        let tailnet_ended = match tailnet_served.as_mut() {
            Some(tailnet_served) => tailnet_served.await,
            None => Ok(()),
        };
        if let Err(error) = tailnet_ended {
            log::say(&format!("the tailnet's server did not end: {error}"));
        }
        (&mut served).await
    };
    match timeout(DRAIN, drained).await {
        Ok(Ok(served)) => served.map_err(io::Error::other),
        Ok(Err(error)) => Err(io::Error::other(error)),
        Err(_) => {
            let secs = DRAIN.as_secs();
            log::say(&format!("clients still connected after {secs}s are left"));
            Ok(())
        }
    }
}

fn announce_ready(claim: &Claim) {
    let socket = claim.socket();
    {
        let mut out = io::stdout().lock();
        let written = writeln!(out, "{LISTENING}{}", socket.display()).and_then(|()| out.flush());
        if let Err(error) = written
            && error.kind() != ErrorKind::BrokenPipe
        {
            log::say(&format!("stdout did not take its listening line: {error}"));
        }
    }
    match OpenOptions::new().write(true).open("/dev/null") {
        Ok(null) => {
            if let Err(error) = rustix::stdio::dup2_stdout(&null) {
                log::say(&format!("stdout did not turn to /dev/null: {error}"));
            }
        }
        Err(error) => log::say(&format!("/dev/null did not open for stdout: {error}")),
    }
}

async fn sweep_keeps(folder: PathBuf) -> Infallible {
    assert!(
        folder.is_absolute(),
        "keeps folder to sweep is absolute: {}",
        folder.display()
    );
    let mut sweeps = tokio::time::interval(KEEPS_SWEEP);
    loop {
        sweeps.tick().await;
        let folder = folder.clone();
        let swept = task::spawn_blocking(move || {
            let now = SystemTime::now();
            keeps::sweep_kind(&folder, images::FOLDER, now);
            keeps::sweep_kind(&folder, printed::FOLDER, now);
            keeps::sweep_kind(&folder, checks::FOLDER, now);
            keeps::sweep_kind(&folder, transcripts::HANDOFF_KEPT_KIND, now);
        });
        if let Err(error) = swept.await
            && !error.is_cancelled()
        {
            log::say(&format!("sweeping kept files failed: {error}"));
        }
    }
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
struct CleanupCycleSummary {
    pruned: usize,
    stripped_entries: usize,
    reclaimed_bytes: u64,
    skipped: usize,
    rate_limited: bool,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct CleanupPollOutcome {
    next_poll: Duration,
    summary: Option<CleanupCycleSummary>,
}

async fn sweep_cleanup(
    core: SyncSender<Command>,
    flows: SyncSender<flows::Command>,
    config_path: Option<PathBuf>,
) -> Infallible {
    let mut cache = prunes::config::CleanupConfigCache::new(config_path);
    let mut last_run: Option<tokio::time::Instant> = None;
    loop {
        let now_instant = tokio::time::Instant::now();
        let outcome = sweep_cleanup_poll(
            &mut cache,
            &mut last_run,
            now_instant,
            &core,
            &flows,
            SystemTime::now(),
        )
        .await;
        assert!(!outcome.next_poll.is_zero());
        assert!(outcome.next_poll <= prunes::config::CleanupInterval::POLL_MIN);
        tokio::time::sleep(outcome.next_poll).await;
    }
}

async fn sweep_cleanup_poll(
    cache: &mut prunes::config::CleanupConfigCache,
    last_run: &mut Option<tokio::time::Instant>,
    now_instant: tokio::time::Instant,
    core: &SyncSender<Command>,
    flows: &SyncSender<flows::Command>,
    now: SystemTime,
) -> CleanupPollOutcome {
    let poll_max = prunes::config::CleanupInterval::POLL_MIN;
    let refreshed = cache.refresh();
    for warning in &refreshed.warnings {
        log::say(&format!("config.toml: {warning}"));
    }
    let Some(settings) = refreshed.cleanup.enabled() else {
        *last_run = None;
        return CleanupPollOutcome {
            next_poll: poll_max,
            summary: None,
        };
    };
    let prune_config = refreshed.prune.clone();
    let period = settings.period.duration();
    assert!(period >= poll_max);
    if let Some(previous) = *last_run {
        let elapsed = now_instant.saturating_duration_since(previous);
        if elapsed < period {
            let remaining = period.saturating_sub(elapsed);
            let next_poll = remaining.min(poll_max).max(Duration::from_secs(1));
            return CleanupPollOutcome {
                next_poll,
                summary: None,
            };
        }
    }
    let summary = run_cleanup_cycle(core, flows, prune_config, settings, now).await;
    *last_run = Some(tokio::time::Instant::now().max(now_instant));
    CleanupPollOutcome {
        next_poll: period.min(poll_max),
        summary,
    }
}

async fn active_flow_cleanups(flows: &SyncSender<flows::Command>) -> Option<flows::ActiveCleanups> {
    let (answer, answered) = oneshot::channel();
    if flows
        .send(flows::Command::ActiveCleanups { answer })
        .is_err()
    {
        log::say("cleanup: flows actor unavailable; skipping cleanup cycle");
        return None;
    }
    match timeout(flows::ASK_PATIENCE, answered).await {
        Ok(Ok(active)) => Some(active),
        Ok(Err(_)) => {
            log::say("cleanup: flows actor dropped ActiveCleanups reply; skipping cleanup cycle");
            None
        }
        Err(_) => {
            log::say("cleanup: timed out waiting for flows ActiveCleanups; skipping cleanup cycle");
            None
        }
    }
}

struct TrackedRepo {
    dir: Dir,
    common: git::OsDir,
}

fn discover_tracked_repos(core: &SyncSender<Command>) -> Option<Vec<TrackedRepo>> {
    let Some(local) = core::ask(core, Command::HostLocal) else {
        log::say("cleanup: core did not answer HostLocal; skipping cleanup cycle");
        return None;
    };
    let local = local.into_local();
    let held = match holders(&local.projects) {
        Ok(held) => held,
        Err(error) => {
            log::say(&format!(
                "cleanup: could not inspect tracked projects: {error}"
            ));
            return None;
        }
    };
    let mut seen_common = BTreeSet::new();
    let mut repos = Vec::new();
    for dir in held
        .clones
        .into_iter()
        .chain(held.plain.into_iter().map(|plain| plain.dir))
    {
        let Ok(common) = git::common_dir(&dir) else {
            continue;
        };
        if seen_common.insert(common.clone()) {
            repos.push(TrackedRepo { dir, common });
        }
    }
    assert_eq!(repos.len(), seen_common.len());
    Some(repos)
}

async fn run_cleanup_cycle(
    core: &SyncSender<Command>,
    flows: &SyncSender<flows::Command>,
    prune_config: crate::prune_config::PruneConfig,
    settings: prunes::config::CleanupSettings,
    now: SystemTime,
) -> Option<CleanupCycleSummary> {
    let core_for_repos = core.clone();
    let discovered = task::spawn_blocking(move || {
        crate::panics::contained(|| discover_tracked_repos(&core_for_repos))
    });
    let repos = match discovered.await {
        Ok(Ok(Some(repos))) => repos,
        Ok(Ok(None)) => return None,
        Ok(Err(_)) => {
            log::say("cleanup repo discovery panicked");
            return None;
        }
        Err(error) => {
            if !error.is_cancelled() {
                log::say(&format!("cleanup repo discovery failed: {error}"));
            }
            return None;
        }
    };
    let mut summary = CleanupCycleSummary::default();
    for repo in repos {
        let active = active_flow_cleanups(flows).await?;
        if active.common_dirs.contains(&repo.common) {
            continue;
        }
        let core_for_repo = core.clone();
        let prune_for_repo = prune_config.clone();
        let skip_merged_for_rate_limit = summary.rate_limited;
        let swept = task::spawn_blocking(move || {
            crate::panics::contained(|| {
                sweep_repo_blocking(
                    &core_for_repo,
                    &repo.dir,
                    &prune_for_repo,
                    settings,
                    skip_merged_for_rate_limit,
                    now,
                )
            })
        });
        match swept.await {
            Ok(Ok(repo_summary)) => {
                summary.pruned = summary.pruned.saturating_add(repo_summary.pruned);
                summary.stripped_entries = summary
                    .stripped_entries
                    .saturating_add(repo_summary.stripped_entries);
                summary.reclaimed_bytes = summary
                    .reclaimed_bytes
                    .saturating_add(repo_summary.reclaimed_bytes);
                summary.skipped = summary.skipped.saturating_add(repo_summary.skipped);
                summary.rate_limited |= repo_summary.rate_limited;
            }
            Ok(Err(_)) => {
                log::say("cleanup sweep panicked");
            }
            Err(error) => {
                if !error.is_cancelled() {
                    log::say(&format!("cleanup sweep failed: {error}"));
                }
            }
        }
    }
    if summary.pruned > 0 || summary.stripped_entries > 0 {
        log::say(&format!(
            "cleanup: pruned {} worktree(s), stripped {} cache(s), reclaimed {} bytes, skipped {} \
             worktree(s)",
            summary.pruned, summary.stripped_entries, summary.reclaimed_bytes, summary.skipped
        ));
    }
    Some(summary)
}

fn sweep_repo_blocking(
    core: &SyncSender<Command>,
    dir: &Dir,
    prune_config: &crate::prune_config::PruneConfig,
    settings: prunes::config::CleanupSettings,
    skip_merged_for_rate_limit: bool,
    now: SystemTime,
) -> CleanupCycleSummary {
    let mut summary = CleanupCycleSummary::default();
    let occupied = || {
        let local = core::ask(core, Command::HostLocal)
            .ok_or("luned's core did not say")?
            .into_local();
        Occupied::of(&local, Lunes::running()?)
    };
    if settings.prunes_merged() && !skip_merged_for_rate_limit {
        match prunes::sweep_merged(dir, occupied, prune_config) {
            Ok(report) => {
                summary.pruned = summary.pruned.saturating_add(report.pruned);
                summary.reclaimed_bytes = summary
                    .reclaimed_bytes
                    .saturating_add(report.reclaimed_bytes);
                summary.skipped = summary.skipped.saturating_add(report.skipped);
                if report.rate_limited {
                    summary.rate_limited = true;
                    log::say(
                        "cleanup: GitHub rate limit reached; deferring merged-worktree \
                         pruning for this cycle",
                    );
                }
            }
            Err(why) => {
                log::say(&format!(
                    "cleanup: merged-worktree sweep failed for {dir}: {why}"
                ));
            }
        }
    }
    if let Some(idle_days) = settings.strip_caches_idle_days() {
        match prunes::strip_idle_caches(dir, idle_days.duration(), now, occupied, prune_config) {
            Ok(report) => {
                summary.stripped_entries = summary
                    .stripped_entries
                    .saturating_add(report.stripped_entries);
                summary.reclaimed_bytes = summary
                    .reclaimed_bytes
                    .saturating_add(report.reclaimed_bytes);
                summary.skipped = summary.skipped.saturating_add(report.skipped_worktrees);
            }
            Err(why) => {
                log::say(&format!("cleanup: cache strip failed for {dir}: {why}"));
            }
        }
    }
    summary
}

#[derive(Default)]
enum Alone {
    #[default]
    Kept,
    Since(Instant),
}

impl Alone {
    fn saw(&mut self, alone: bool, now: Instant) -> Option<Duration> {
        if !alone {
            *self = Alone::Kept;
            return None;
        }
        let since = match *self {
            Alone::Since(since) => since,
            Alone::Kept => {
                *self = Alone::Since(now);
                now
            }
        };
        Some(now.saturating_duration_since(since))
    }
}

fn follow(
    core: &SyncSender<Command>,
    folder: &Path,
    folders: transcripts::Folders,
) -> io::Result<()> {
    let transcripts::Folders {
        claude: claude_folder,
        agy: agy_folder,
        pi: pi_folder,
        codex: _,
    } = folders;
    match &claude_folder {
        Some(claude_dir) => {
            let mut files = claude::SessionFiles::new(claude_dir);
            let dir = files.dir().to_owned();
            let core = core.clone();
            let read = move || files.scan();
            let tell = move |found| core.send(Command::Agents(found)).is_ok();
            watch::watch_ending(
                "claude",
                watch::Target::Directory(dir),
                None,
                watch::Rests::sweeping(SWEEP),
                read,
                agent::Scan::pids,
                tell,
            )?;
        }
        None => log::say("neither CLAUDE_CONFIG_DIR nor HOME is set, to find agents in"),
    }
    let claude_path = claude_folder.map(transcripts::Folder::into_path_buf);
    let claude_extra = claude_path.clone().map(|dir| watch::Target::Files {
        dir,
        names: claude_status::WATCHED_FILES,
    });
    let claude_usage = match talk::queue::ClaudeUsageCache::open() {
        Ok(cache) => Some(cache),
        Err(why) => {
            log::say(&format!("claude's usage is not kept: {why}"));
            None
        }
    };
    let mut claude_status_files =
        claude_status::StatusFiles::new(folder, claude_path, claude_usage);
    let dir = claude_status_files.dir().to_owned();
    let read = move || claude_status_files.scan();
    let tell = {
        let core = core.clone();
        move |found| core.send(Command::ClaudeTelemetry(found)).is_ok()
    };
    let claude_status_pids = |entries: &Vec<claude_status::ClaudeTelemetry>| {
        entries
            .iter()
            .map(|entry| entry.agent.pid().get())
            .collect()
    };
    watch::watch_ending(
        "claude-status",
        watch::Target::Directory(dir),
        claude_extra,
        watch::Rests::sweeping(SWEEP),
        read,
        claude_status_pids,
        tell,
    )?;
    let pi_path = pi_folder.map(transcripts::Folder::into_path_buf);
    let pi_extra = pi_path.as_ref().map(|dir| watch::Target::Files {
        dir: dir.join("extensions"),
        names: pi::WATCHED_FILES,
    });
    let mut files = pi::AgentFiles::new(folder, pi_path);
    let dir = files.dir().to_owned();
    let read = move || files.scan();
    let tell = {
        let core = core.clone();
        move |found| core.send(Command::PiAgents(found)).is_ok()
    };
    let pids = |agents: &Vec<ReportedAgent>| {
        agents
            .iter()
            .map(|agent| agent.seen().id.pid().get())
            .collect()
    };
    watch::watch_ending(
        "pi",
        watch::Target::Directory(dir),
        pi_extra,
        watch::Rests::sweeping(SWEEP),
        read,
        agent::Scan::pids,
        tell,
    )?;
    let agy_path = agy_folder.map(transcripts::Folder::into_path_buf);
    let agy_extra = agy_path.clone().map(|dir| watch::Target::Files {
        dir,
        names: agy::WATCHED_FILES,
    });
    let mut files = agy::AgentFiles::new(folder, agy_path);
    let dir = files.dir().to_owned();
    let read = move || files.scan();
    let tell = {
        let core = core.clone();
        move |found| core.send(Command::AgyAgents(found)).is_ok()
    };
    watch::watch_ending(
        "agy",
        watch::Target::Directory(dir),
        agy_extra,
        watch::Rests::sweeping(SWEEP),
        read,
        pids,
        tell,
    )
}

fn signal_end(end: oneshot::Sender<()>) {
    match end.send(()) {
        Ok(()) | Err(()) => {}
    }
}

async fn stand(
    watchers: Arc<Watchers>,
    owns: Arc<AtomicBool>,
    has_forwards: Arc<AtomicBool>,
    queued: Arc<AtomicBool>,
    overnight: Arc<AtomicBool>,
    bound: Bound,
    end: oneshot::Sender<()>,
) {
    let mut sweeps = tokio::time::interval(SWEEP);
    let mut alone = Alone::default();
    let mut unlooked_said = false;
    let _endless: Infallible = loop {
        sweeps.tick().await;
        match bound.found() {
            Ok(Found::Ours) => unlooked_said = false,
            Ok(Found::Lost(unreached)) => {
                log::say(&format!("{unreached}: luned ends"));
                signal_end(end);
                return;
            }
            Err(error) => {
                if !unlooked_said {
                    let socket = bound.socket().display();
                    log::say(&format!(
                        "{socket} is not looked at, so luned runs on: {error}"
                    ));
                }
                unlooked_said = true;
            }
        }
        let (clients, daemons) = (watchers.clients.looked(), watchers.daemons.looked());
        let streams = watchers.streams.looked();
        let (window, far_window) = (watchers.windows.looked(), watchers.far_windows.looked());
        let terminals = owns.load(Ordering::Relaxed);
        let forwards = has_forwards.load(Ordering::Acquire);
        let standing = Standing::of(terminals || clients || forwards, window);
        watchers
            .standing
            .send_if_modified(|was| mem::replace(was, standing) != standing);
        let shown = window || far_window;
        watchers
            .shown
            .send_if_modified(|was| mem::replace(was, shown) != shown);
        let kept = standing != Standing::Idle
            || daemons
            || streams
            || queued.load(Ordering::Acquire)
            || overnight.load(Ordering::Acquire);
        if alone
            .saw(!kept, Instant::now())
            .is_some_and(|for_| for_ >= ALONE)
        {
            let secs = ALONE.as_secs();
            let none = format!(
                "lune-mux has had no terminal for {secs}s, nor luned a watcher or an open stream"
            );
            log::say(&format!("{none}, and so luned ends"));
            signal_end(end);
            return;
        }
    };
}

#[derive(Default)]
struct Watchers {
    clients: Watching,
    daemons: Watching,
    standing: tokio::sync::watch::Sender<Standing>,
    windows: Watching,
    far_windows: Watching,
    shown: tokio::sync::watch::Sender<bool>,
    streams: Watching,
}

impl Watchers {
    fn waits(&self, waiter: Waiter) -> Option<(Waits<'_>, Option<Waits<'_>>)> {
        let (watching, showing, standing) = match waiter {
            Waiter::Daemon(Standing::Idle) => return None,
            Waiter::Daemon(Standing::Kept) => (&self.daemons, None, None),
            Waiter::Daemon(Standing::Window) => (&self.daemons, Some(&self.far_windows), None),
            Waiter::Client(ClientWaiter::Client | ClientWaiter::Stays) => {
                (&self.clients, None, Some(Standing::Kept))
            }
            Waiter::Client(ClientWaiter::Window) => {
                (&self.clients, Some(&self.windows), Some(Standing::Window))
            }
        };
        let waits = (Waits::on(watching), showing.map(Waits::on));
        if let Some(standing) = standing {
            self.standing.send_if_modified(|was| {
                let before = mem::replace(was, (*was).max(standing));
                before != *was
            });
        }
        if showing.is_some() {
            self.shown.send_if_modified(|was| !mem::replace(was, true));
        }
        Some(waits)
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum ClientWaiter {
    Client,
    Window,
    Stays,
}

impl ClientWaiter {
    fn parse(said: i32) -> Result<Self, InvalidRequest> {
        match api::ClientWaiter::try_from(said) {
            Ok(api::ClientWaiter::Client) => Ok(ClientWaiter::Client),
            Ok(api::ClientWaiter::Window) => Ok(ClientWaiter::Window),
            Ok(api::ClientWaiter::Stays) => Ok(ClientWaiter::Stays),
            Ok(api::ClientWaiter::Unspecified) | Err(_) => {
                Err(InvalidRequest::new("waiter: unknown watch waiter"))
            }
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Waiter {
    Client(ClientWaiter),
    Daemon(Standing),
}

struct Host {
    started: SystemTime,
    machine: Option<MachineId>,
    folders: transcripts::Folders,
    core: SyncSender<Command>,
    watchers: Arc<Watchers>,
    bridges: Arc<Bridges>,
    layouts: SyncSender<layouts::Command>,
    flows: SyncSender<flows::Command>,
    review_watch: SyncSender<review_watch::Command>,
    orchestrators: SyncSender<orchestrators::Command>,
    automations: SyncSender<crate::automations::Command>,
    talk: talk::TalkHandle,
    listings: Arc<work::Listings>,
    git_refresher: git::Refresher,
    github_wake: github::Wake,
    ask_sessions: Arc<SessionModes>,
    chat_turns: Arc<ChatTurns>,
    hardware: Arc<AsyncMutex<hardware::Gauge>>,
    cloning: Arc<Mutex<HashSet<NameWithOwner>>>,
    promoting: Arc<Mutex<HashSet<Dir>>>,
    ack_posts: Arc<Mutex<HashSet<ack::PostKey>>>,
    forwards: Arc<Forwards>,
    sessions: Arc<sessions::SessionIndex>,
    push_devices: Arc<push_devices::PushDeviceStore>,
    devices_file: Option<PathBuf>,
    pairing: Arc<pairing::PairingManager>,
    tailnet_state: Arc<tailnet::TailnetState>,
    tailnet_wake: Arc<tokio::sync::Notify>,
}

const ACK_POSTS_MAX: usize = 64;
const _: () = assert!(ACK_POSTS_MAX > 0);

const CHAT_TURNS_MAX: usize = 256;
const _: () = assert!(CHAT_TURNS_MAX > 0);

#[derive(Clone)]
enum ChatTurnItem {
    Response(AskResponse),
    Error { code: Code, message: String },
}

impl ChatTurnItem {
    fn of_result(result: Result<AskResponse, Status>) -> ChatTurnItem {
        match result {
            Ok(response) => ChatTurnItem::Response(response),
            Err(status) => ChatTurnItem::Error {
                code: status.code(),
                message: status.message().to_owned(),
            },
        }
    }

    fn to_result(&self) -> Result<AskResponse, Status> {
        match self {
            ChatTurnItem::Response(response) => Ok(response.clone()),
            ChatTurnItem::Error { code, message } => Err(Status::new(*code, message.clone())),
        }
    }
}

struct ChatTurnProgress {
    items: Vec<ChatTurnItem>,
    finished: bool,
}

struct ChatTurn {
    progress: Mutex<ChatTurnProgress>,
    notify: tokio::sync::Notify,
}

impl ChatTurn {
    fn new() -> ChatTurn {
        ChatTurn {
            progress: Mutex::new(ChatTurnProgress {
                items: Vec::new(),
                finished: false,
            }),
            notify: tokio::sync::Notify::new(),
        }
    }

    fn push(&self, result: Result<AskResponse, Status>) {
        let mut progress = self.progress.lock().unwrap_or_else(PoisonError::into_inner);
        if progress.finished {
            return;
        }
        progress.items.push(ChatTurnItem::of_result(result));
        drop(progress);
        self.notify.notify_waiters();
    }

    fn finish(&self) {
        let mut progress = self.progress.lock().unwrap_or_else(PoisonError::into_inner);
        progress.finished = true;
        drop(progress);
        self.notify.notify_waiters();
    }

    fn finish_with_error(&self, status: Status) {
        let mut progress = self.progress.lock().unwrap_or_else(PoisonError::into_inner);
        if !progress.finished {
            progress.items.push(ChatTurnItem::of_result(Err(status)));
            progress.finished = true;
        }
        drop(progress);
        self.notify.notify_waiters();
    }

    fn subscribe(self: &Arc<Self>) -> ReceiverStream<Result<AskResponse, Status>> {
        let (tx, rx) = tokio::sync::mpsc::channel(STEPS_WAITING);
        const { assert!(STEPS_WAITING > 0) };
        let turn = Arc::clone(self);
        task::spawn(async move {
            let mut cursor = 0usize;
            loop {
                let notified = turn.notify.notified();
                tokio::pin!(notified);
                notified.as_mut().enable();
                let (batch, finished) = {
                    let progress = turn.progress.lock().unwrap_or_else(PoisonError::into_inner);
                    let batch = progress.items[cursor..].to_vec();
                    cursor += batch.len();
                    (batch, progress.finished)
                };
                for item in batch {
                    if tx.send(item.to_result()).await.is_err() {
                        return;
                    }
                }
                if finished {
                    return;
                }
                tokio::select! {
                    () = tx.closed() => return,
                    () = notified => {}
                }
            }
        });
        ReceiverStream::new(rx)
    }
}

enum ChatTurnLookup {
    Started(Arc<ChatTurn>),
    Existing(Arc<ChatTurn>),
}

struct ChatTurnsState {
    entries: HashMap<NonZeroU64, Arc<ChatTurn>>,
    order: VecDeque<NonZeroU64>,
    capacity: usize,
}

struct ChatTurns {
    state: Mutex<ChatTurnsState>,
}

impl Default for ChatTurns {
    fn default() -> Self {
        ChatTurns::with_capacity(CHAT_TURNS_MAX)
    }
}

impl ChatTurns {
    fn with_capacity(capacity: usize) -> ChatTurns {
        assert!(capacity > 0);
        ChatTurns {
            state: Mutex::new(ChatTurnsState {
                entries: HashMap::new(),
                order: VecDeque::new(),
                capacity,
            }),
        }
    }

    fn begin_or_attach(&self, key: NonZeroU64) -> ChatTurnLookup {
        let mut state = self.state.lock().unwrap_or_else(PoisonError::into_inner);
        if let Some(existing) = state.entries.get(&key) {
            return ChatTurnLookup::Existing(Arc::clone(existing));
        }
        while state.entries.len() >= state.capacity {
            let Some(oldest) = state.order.pop_front() else {
                break;
            };
            state.entries.remove(&oldest);
        }
        let turn = Arc::new(ChatTurn::new());
        let previous = state.entries.insert(key, Arc::clone(&turn));
        assert!(previous.is_none());
        state.order.push_back(key);
        ChatTurnLookup::Started(turn)
    }
}

struct PostingAckGuard {
    active: Arc<Mutex<HashSet<ack::PostKey>>>,
    key: ack::PostKey,
}

impl PostingAckGuard {
    fn try_acquire(
        active: &Arc<Mutex<HashSet<ack::PostKey>>>,
        key: ack::PostKey,
    ) -> Result<PostingAckGuard, Unposted> {
        let mut held = active.lock().unwrap_or_else(PoisonError::into_inner);
        if held.contains(&key) {
            return Err(Unposted::Refused(
                "an ACK for this pull request commit is already being posted".to_owned(),
            ));
        }
        if held.len() >= ACK_POSTS_MAX {
            return Err(Unposted::Refused(
                "too many pull request ACKs are being posted at once".to_owned(),
            ));
        }
        let inserted = held.insert(key.clone());
        assert!(inserted);
        Ok(PostingAckGuard {
            active: Arc::clone(active),
            key,
        })
    }
}

impl Drop for PostingAckGuard {
    fn drop(&mut self) {
        let mut held = self.active.lock().unwrap_or_else(PoisonError::into_inner);
        held.remove(&self.key);
    }
}

struct CloningGuard {
    cloning: Arc<Mutex<HashSet<NameWithOwner>>>,
    repository: NameWithOwner,
}

impl CloningGuard {
    fn try_acquire(
        cloning: &Arc<Mutex<HashSet<NameWithOwner>>>,
        repository: &NameWithOwner,
    ) -> Option<CloningGuard> {
        let mut active = cloning.lock().unwrap_or_else(PoisonError::into_inner);
        if !active.insert(repository.clone()) {
            return None;
        }
        Some(CloningGuard {
            cloning: Arc::clone(cloning),
            repository: repository.clone(),
        })
    }
}

impl Drop for CloningGuard {
    fn drop(&mut self) {
        let mut active = self.cloning.lock().unwrap_or_else(PoisonError::into_inner);
        active.remove(&self.repository);
    }
}

struct PromotingGuard {
    promoting: Arc<Mutex<HashSet<Dir>>>,
    dir: Dir,
}

impl PromotingGuard {
    fn try_acquire(promoting: &Arc<Mutex<HashSet<Dir>>>, dir: &Dir) -> Option<PromotingGuard> {
        let mut active = promoting.lock().unwrap_or_else(PoisonError::into_inner);
        if !active.insert(dir.clone()) {
            return None;
        }
        Some(PromotingGuard {
            promoting: Arc::clone(promoting),
            dir: dir.clone(),
        })
    }
}

impl Drop for PromotingGuard {
    fn drop(&mut self) {
        let mut active = self
            .promoting
            .lock()
            .unwrap_or_else(PoisonError::into_inner);
        active.remove(&self.dir);
    }
}

#[tonic::async_trait]
impl Daemon for Host {
    async fn info(&self, _: Request<()>) -> Result<Response<InfoResponse>, Status> {
        Ok(Response::new(InfoResponse {
            version: release::VERSION.to_owned(),
            pid: std::process::id(),
            started_at: Some(self.started.into()),
            claude_folder: self
                .folders
                .claude
                .as_ref()
                .map(|it| it.as_os_str().as_bytes().to_vec()),
            built: release::built(),
            protocol: Some(lune_protocol::PROTOCOL),
            protocol_min: Some(lune_protocol::PROTOCOL_MIN),
            mux: crate::mux::own::server::running(),
            agy_folder: self
                .folders
                .agy
                .as_ref()
                .map(|it| it.as_os_str().as_bytes().to_vec()),
            graphql_usage: Some(crate::github::client().graphql_usage().to_api()),
        }))
    }

    async fn list_agents(&self, _: Request<()>) -> Result<Response<ListAgentsResponse>, Status> {
        Ok(Response::new(self.ask(Command::List).await?))
    }

    async fn watch(&self, _: Request<api::WatchRequest>) -> Result<Response<api::Host>, Status> {
        Err(Status::unimplemented(
            "Watch is retired; use WatchChanges instead",
        ))
    }

    async fn watch_changes(
        &self,
        request: Request<api::WatchChangesRequest>,
    ) -> Result<Response<api::WatchResponse>, Status> {
        let request = request.into_inner();
        let waiter = ClientWaiter::parse(request.waiter)?;
        let after = request
            .after
            .map(HostVersion::of_api)
            .transpose()
            .map_err(|why| InvalidRequest::field(RequestField::After, why))?;
        let response = match self.watch_all(waiter, after).await? {
            WatchAnswer::Changed(snapshot) => api::WatchResponse::host_at(
                snapshot.version(),
                snapshot.to_api(self.machine),
                SystemTime::now(),
            ),
            WatchAnswer::Unchanged(snapshot) => api::WatchResponse::unchanged(snapshot.version()),
        };
        Ok(Response::new(response))
    }

    async fn watch_local_changes(
        &self,
        request: Request<api::WatchLocalChangesRequest>,
    ) -> Result<Response<api::WatchLocalResponse>, Status> {
        let request = request.into_inner();
        let standing = Standing::parse_api(request.standing)
            .map_err(|why| InvalidRequest::field(RequestField::Standing, why))?;
        let after = request
            .after
            .map(LocalVersion::of_api)
            .transpose()
            .map_err(|why| InvalidRequest::field(RequestField::After, why))?;
        let response = match self.watch_local(standing, after).await? {
            WatchAnswer::Changed(snapshot) => api::WatchLocalResponse::host_at(
                snapshot.version(),
                snapshot.to_remote_api(self.machine),
                SystemTime::now(),
            ),
            WatchAnswer::Unchanged(snapshot) => {
                api::WatchLocalResponse::unchanged(snapshot.version())
            }
        };
        Ok(Response::new(response))
    }

    async fn list_skills(
        &self,
        request: Request<ListSkillsRequest>,
    ) -> Result<Response<ListSkillsResponse>, Status> {
        let ListSkillsRequest { on, dir, harness } = request.into_inner();
        let dir = directory(&dir)?;
        if let Some(mut daemon) = self.bridged(on).await? {
            let asked = ListSkillsRequest {
                on: None,
                dir: dir.into(),
                harness,
            };
            return daemon.list_skills(asked).await;
        }
        let harness = Harness::said(harness)
            .map_err(|why| InvalidRequest::field(RequestField::Harness, why))?;
        let skills = blocking(move || skills::found_in(&dir, harness)).await?;
        let skill = |skills::Skill {
                         name,
                         description,
                         runs,
                     }| Skill {
            name: name.to_string(),
            description,
            only_you: runs == skills::Runs::OnlyForYou,
        };
        Ok(Response::new(ListSkillsResponse {
            skills: skills.into_iter().map(skill).collect(),
        }))
    }

    async fn list_quick_commands(
        &self,
        request: Request<ListQuickCommandsRequest>,
    ) -> Result<Response<ListQuickCommandsResponse>, Status> {
        let ListQuickCommandsRequest { on, dir } = request.into_inner();
        let dir = dir.as_deref().map(directory).transpose()?;
        if let Some(mut daemon) = self.bridged(on).await? {
            let asked = ListQuickCommandsRequest {
                on: None,
                dir: dir.map(Into::into),
            };
            return daemon.list_quick_commands(asked).await;
        }
        let loaded = blocking(move || crate::quick_commands::load_for_dir(dir.as_ref())).await?;
        Ok(Response::new(loaded.to_api()))
    }

    type KeepChecksStream = Counted<Result<KeepChecksResponse, Status>>;

    async fn keep_checks(
        &self,
        request: Request<KeepChecksRequest>,
    ) -> Result<Response<Self::KeepChecksStream>, Status> {
        let KeepChecksRequest { on, url } = request.into_inner();
        let page = checks::PullPage::parse(&url)
            .map_err(|why| InvalidRequest::field(RequestField::Url, why))?;
        if let Some(mut daemon) = self.bridged(on).await? {
            let answer = daemon
                .keep_checks(KeepChecksRequest { on: None, url })
                .await?;
            return Ok(Response::new(self.counted(answer.into_inner())));
        }
        let answer = late(move || {
            let kept = checks::kept_failing(&page).map_err(PreconditionFailed::new)?;
            Ok::<_, PreconditionFailed>(kept_checks(kept))
        });
        Ok(Response::new(self.counted(answer)))
    }

    async fn keep_printed(
        &self,
        request: Request<KeepPrintedRequest>,
    ) -> Result<Response<KeepPrintedResponse>, Status> {
        let KeepPrintedRequest {
            on,
            terminal,
            typed,
        } = request.into_inner();
        let (terminal, _) = terminal_named(terminal)?;
        let typed = Said::new(typed).ok_or_else(|| InvalidRequest::new("typed: nothing"))?;
        if let Some(mut daemon) = self.bridged(on).await? {
            return daemon
                .keep_printed(printed::asked(None, terminal, &typed))
                .await;
        }
        let kept = blocking(move || printed::kept_in(terminal, &typed))
            .await?
            .map_err(PreconditionFailed::new)?;
        Ok(Response::new(kept.to_api()))
    }

    async fn keep_handoff(
        &self,
        request: Request<KeepHandoffRequest>,
    ) -> Result<Response<KeepHandoffResponse>, Status> {
        let KeepHandoffRequest {
            on,
            source_harness,
            session_id,
            cwd,
            budget_tokens,
            pr_url,
        } = request.into_inner();
        let cwd = Dir::parse(&cwd).map_err(|why| InvalidRequest::new(format!("cwd: {why}")))?;
        let session_id = match session_id {
            Some(raw) => Some(
                SessionId::parse(&raw)
                    .ok_or_else(|| InvalidRequest::new("session_id: invalid session id"))?,
            ),
            None => None,
        };
        let parsed_harness = match source_harness {
            Some(raw) => match api::Harness::try_from(raw) {
                Ok(api::Harness::ClaudeCode) => Some(Harness::ClaudeCode),
                Ok(api::Harness::Pi) => Some(Harness::Pi),
                Ok(api::Harness::Antigravity) => Some(Harness::Antigravity),
                Ok(api::Harness::Codex) => Some(Harness::Codex),
                Ok(api::Harness::Custom) => None,
                Ok(api::Harness::Unspecified) => {
                    return Err(InvalidRequest::new(
                        "source_harness: unspecified harness is not valid",
                    )
                    .into());
                }
                Err(_) => {
                    return Err(InvalidRequest::new(format!(
                        "source_harness: unknown harness {raw}"
                    ))
                    .into());
                }
            },
            None => None,
        };
        let budget = match budget_tokens {
            Some(tokens) => transcripts::HandoffBudget::parse(tokens)
                .map_err(|why| InvalidRequest::new(format!("budget_tokens: {why}")))?,
            None => transcripts::HandoffBudget::DEFAULT,
        };
        let pr = pr_url
            .as_deref()
            .map(|raw| {
                lune_protocol::github::GitHubPullPage::parse(raw)
                    .map_err(|why| InvalidRequest::new(format!("pr_url: {why}")))
            })
            .transpose()?;
        if let Some(mut daemon) = self.bridged(on).await? {
            return daemon
                .keep_handoff(KeepHandoffRequest {
                    on: None,
                    source_harness,
                    session_id: session_id.map(|id| id.as_str().to_owned()),
                    cwd: cwd.as_str().to_owned(),
                    budget_tokens: budget_tokens.map(|_| budget.tokens_u32()),
                    pr_url: pr.map(|page| page.url().to_owned()),
                })
                .await;
        }
        let folders = self.folders.clone();
        let agents = self.ask(Command::AllAgents).await?;
        let runs_in = transcripts::RunsIn::of(&agents);
        let kept = blocking(move || -> Result<_, PreconditionFailed> {
            let runtime =
                folder::find().map_err(|unset| PreconditionFailed::new(unset.to_string()))?;
            let findings = match pr.as_ref() {
                Some(page) => match state::folder() {
                    Ok(state_dir) => {
                        crate::review_findings::open_handoff_findings(&state_dir, page)
                    }
                    Err(why) => {
                        log::say(&format!(
                            "handoff review findings skipped because state folder is unset: {why}"
                        ));
                        Vec::new()
                    }
                },
                None => Vec::new(),
            };
            let bundle = transcripts::build_session_handoff(
                &folders,
                &runs_in,
                parsed_harness,
                session_id.as_ref(),
                &cwd,
                &findings,
                budget,
            );
            transcripts::write_handoff_bundle(&runtime, bundle, SystemTime::now())
                .map_err(PreconditionFailed::new)
        })
        .await??;
        let has_transcript = kept.bundle.has_transcript();
        let turns_included = u32::try_from(kept.bundle.turns_included()).unwrap_or(u32::MAX);
        let turns_omitted = u32::try_from(kept.bundle.turns_omitted()).unwrap_or(u32::MAX);
        let notice = kept.bundle.notice().map(str::to_owned);
        Ok(Response::new(KeepHandoffResponse {
            path: kept.path,
            estimated_tokens: u32::try_from(kept.bundle.estimated_tokens).unwrap_or(u32::MAX),
            turns_included,
            turns_omitted,
            findings_included: u32::try_from(kept.bundle.findings_included).unwrap_or(u32::MAX),
            has_transcript,
            notice,
        }))
    }

    async fn list_repositories(
        &self,
        request: Request<ListRepositoriesRequest>,
    ) -> Result<Response<ListRepositoriesResponse>, Status> {
        let ListRepositoriesRequest { on } = request.into_inner();
        if let Some(mut daemon) = self.bridged(on).await? {
            return daemon
                .list_repositories(ListRepositoriesRequest { on: None })
                .await;
        }
        let repositories::Found {
            repositories,
            owned,
            unread,
        } = blocking(repositories::found).await?;
        let repository = |it: repositories::Repository| Repository {
            path: it.path().as_str().to_owned(),
        };
        let repositories = repositories.into_iter().map(repository).collect();
        let owned = owned
            .iter()
            .flat_map(OwnedFolder::folders)
            .map(|it| it.as_str().to_owned());
        let owned = owned.collect();
        Ok(Response::new(ListRepositoriesResponse {
            repositories,
            unread,
            owned,
        }))
    }

    type ListGithubRepositoriesStream = Counted<Result<ListGithubRepositoriesResponse, Status>>;

    async fn list_github_repositories(
        &self,
        request: Request<ListGithubRepositoriesRequest>,
    ) -> Result<Response<Self::ListGithubRepositoriesStream>, Status> {
        let ListGithubRepositoriesRequest { on } = request.into_inner();
        if let Some(mut daemon) = self.bridged(on).await? {
            let answer = daemon
                .list_github_repositories(ListGithubRepositoriesRequest { on: None })
                .await?
                .into_inner();
            return Ok(Response::new(self.counted(answer)));
        }
        let kept_dirs = self.ask(Command::KeptProjectDirs).await?;
        let answer = late(move || -> Result<_, PreconditionFailed> {
            let kept = match &kept_dirs {
                Ok(dirs) => Ok(dirs.as_slice()),
                Err(why) => Err(why.as_str()),
            };
            let found = repositories::found_github(kept).map_err(PreconditionFailed::new)?;
            let (repositories, unread) = found.into_parts();
            let repository = |it: repositories::GitHubRepository| ApiGitHubRepository {
                owner: it.name_with_owner().owner().to_owned(),
                name: it.name_with_owner().name().to_owned(),
                folder: it.folder().as_str().to_owned(),
                description: it.description().to_owned(),
            };
            let repositories = repositories.into_iter().map(repository).collect();
            Ok(ListGithubRepositoriesResponse {
                repositories,
                unread,
            })
        });
        Ok(Response::new(self.counted(answer)))
    }

    type CloneRepositoryStream = Counted<Result<CloneRepositoryResponse, Status>>;

    async fn clone_repository(
        &self,
        request: Request<CloneRepositoryRequest>,
    ) -> Result<Response<Self::CloneRepositoryStream>, Status> {
        let CloneRepositoryRequest {
            on,
            owner,
            name,
            opens,
        } = request.into_inner();
        let repository = NameWithOwner::parse(&owner, &name).map_err(InvalidRequest::new)?;
        let opens = opens_first(opens)?;
        if let Some(mut daemon) = self.bridged_unsent(on).await? {
            let asked = CloneRepositoryRequest {
                on: None,
                owner: repository.owner().to_owned(),
                name: repository.name().to_owned(),
                opens: Some(opens.to_api()),
            };
            let answer = daemon.clone_repository(asked).await?.into_inner();
            return Ok(Response::new(self.counted(answer)));
        }
        let opens = opens_here(opens)?;
        let Some(guard) = CloningGuard::try_acquire(&self.cloning, &repository) else {
            return Err(repositories::CloneError::AlreadyCloned(format!(
                "{repository} is already being cloned"
            ))
            .into());
        };
        let kept_dirs = self
            .ask(Command::KeptProjectDirs)
            .await?
            .unwrap_or_default();
        let layouts = self.layouts.clone();
        let answer = late(move || -> Result<_, DaemonError> {
            let _guard = guard;
            let folder = repositories::clone_github(&repository, &kept_dirs)?;
            let worktree = start_project(&layouts, &folder, opens)
                .map_err(|error| CloneUnopened { folder, error })?;
            Ok(CloneRepositoryResponse {
                landed: Some(ClonedLanded::Worktree(worktree.get())),
            })
        });
        Ok(Response::new(self.counted(answer)))
    }

    type NewProjectStream = Counted<Result<NewProjectResponse, Status>>;

    async fn new_project(
        &self,
        request: Request<NewProjectRequest>,
    ) -> Result<Response<Self::NewProjectStream>, Status> {
        let NewProjectRequest { on, name, opens } = request.into_inner();
        let folder = repositories::NewFolder::parse(&name).map_err(InvalidRequest::new)?;
        let opens = opens_first(opens)?;
        if let Some(mut daemon) = self.bridged_unsent(on).await? {
            let asked = NewProjectRequest {
                on: None,
                name: folder.as_str().to_owned(),
                opens: Some(opens.to_api()),
            };
            let answer = daemon.new_project(asked).await?.into_inner();
            return Ok(Response::new(self.counted(answer)));
        }
        let opens = opens_here(opens)?;
        let layouts = self.layouts.clone();
        let answer = late(move || -> Result<_, DaemonError> {
            let folder = repositories::new_project(&folder)?;
            let worktree = start_project(&layouts, &folder, opens)
                .map_err(|error| NewUnopened { folder, error })?;
            Ok(NewProjectResponse {
                worktree: worktree.get(),
            })
        });
        Ok(Response::new(self.counted(answer)))
    }

    async fn list_scratch(
        &self,
        request: Request<ListScratchRequest>,
    ) -> Result<Response<ListScratchResponse>, Status> {
        let ListScratchRequest { on } = request.into_inner();
        if let Some(mut daemon) = self.bridged(on).await? {
            return daemon.list_scratch(ListScratchRequest { on: None }).await;
        }
        let folders = blocking(repositories::scratch::list_recent_scratch).await?;
        let folders = folders
            .into_iter()
            .map(|folder| api::list_scratch_response::ScratchFolder {
                path: folder.path.as_str().to_owned(),
                name: folder.name,
                modified_at: folder.modified_at.map(prost_types::Timestamp::from),
            })
            .collect();
        Ok(Response::new(ListScratchResponse { folders }))
    }

    async fn start_scratch(
        &self,
        request: Request<StartScratchRequest>,
    ) -> Result<Response<StartScratchResponse>, Status> {
        let StartScratchRequest { on, prompt, opens } = request.into_inner();
        if prompt.len() > repositories::scratch::PROMPT_BYTES_MAX {
            return Err(InvalidRequest::new(format!(
                "prompt is longer than {} bytes",
                repositories::scratch::PROMPT_BYTES_MAX
            ))
            .into());
        }
        let opens = opens_first(opens)?;
        if let Some(mut daemon) = self.bridged_unsent(on).await? {
            return daemon
                .start_scratch(StartScratchRequest {
                    on: None,
                    prompt,
                    opens: Some(opens.to_api()),
                })
                .await;
        }
        let opens = opens_here(opens)?;
        let layouts = self.layouts.clone();
        let (worktree, dir) = blocking(move || -> Result<_, DaemonError> {
            let (dir, name) = repositories::scratch::create_scratch_folder(&prompt)
                .map_err(PreconditionFailed::new)?;
            let change =
                lune_domain::projects::Ask::Change(lune_domain::projects::Change::OpenScratch {
                    dir: dir.clone(),
                    name: Some(name),
                    opens,
                });
            let opened = (|| -> Result<WorktreeId, ChangeError> {
                let changed = ask_layouts(&layouts, |answer| layouts::Command::Change {
                    change,
                    answer,
                })?;
                let Changed { outcome, .. } = changed?;
                let (Outcome::Worktree { worktree, .. } | Outcome::Found { worktree, .. }) =
                    outcome
                else {
                    return Err(ChangeError::Invalid(InvalidRequest::new(format!(
                        "starting scratch {dir} returned unexpected outcome {outcome:?}"
                    ))));
                };
                Ok(worktree)
            })();
            match opened {
                Ok(worktree) => Ok((worktree, dir)),
                Err(error) => {
                    let _ = repositories::scratch::cleanup_if_empty(&dir);
                    Err(error.into())
                }
            }
        })
        .await??;
        Ok(Response::new(StartScratchResponse {
            worktree: worktree.get(),
            dir: dir.as_str().to_owned(),
        }))
    }

    type PromoteScratchStream = Counted<Result<PromoteScratchResponse, Status>>;

    async fn promote_scratch(
        &self,
        request: Request<PromoteScratchRequest>,
    ) -> Result<Response<Self::PromoteScratchStream>, Status> {
        let PromoteScratchRequest {
            on,
            dir,
            name,
            opens,
        } = request.into_inner();
        let scratch_dir = Dir::parse(&dir).map_err(InvalidRequest::new)?;
        let folder = repositories::NewFolder::parse(&name).map_err(InvalidRequest::new)?;
        let opens = opens_first(opens)?;
        if let Some(mut daemon) = self.bridged_unsent(on).await? {
            let asked = PromoteScratchRequest {
                on: None,
                dir: scratch_dir.as_str().to_owned(),
                name: folder.as_str().to_owned(),
                opens: Some(opens.to_api()),
            };
            let answer = daemon.promote_scratch(asked).await?.into_inner();
            return Ok(Response::new(self.counted(answer)));
        }
        let opens = opens_here(opens)?;
        let canonical_scratch = blocking({
            let scratch_dir = scratch_dir.clone();
            move || repositories::scratch::validate_scratch_dir(&scratch_dir)
        })
        .await?
        .map_err(PreconditionFailed::new)?;
        let Some(guard) = PromotingGuard::try_acquire(&self.promoting, &canonical_scratch) else {
            return Err(PreconditionFailed::new(format!(
                "{canonical_scratch} is already being promoted"
            ))
            .into());
        };
        let core = self.core.clone();
        let layouts = self.layouts.clone();
        let answer = late(move || -> Result<_, DaemonError> {
            let _guard = guard;
            let worktree_dir = repositories::promote_scratch(&canonical_scratch, &folder)?;
            close_active_scratch(&core, &layouts, &canonical_scratch);
            let worktree =
                start_project(&layouts, &worktree_dir, opens).map_err(|error| NewUnopened {
                    folder: worktree_dir,
                    error,
                })?;
            Ok(PromoteScratchResponse {
                worktree: worktree.get(),
            })
        });
        Ok(Response::new(self.counted(answer)))
    }

    async fn list_contents(
        &self,
        request: Request<ListContentsRequest>,
    ) -> Result<Response<ListContentsResponse>, Status> {
        let ListContentsRequest { on, dir } = request.into_inner();
        let dir = directory(&dir)?;
        if let Some(mut daemon) = self.bridged(on).await? {
            return daemon
                .list_contents(ListContentsRequest {
                    on: None,
                    dir: dir.into(),
                })
                .await;
        }
        let listed = blocking(move || eza::listed(&dir))
            .await?
            .map_err(PreconditionFailed::new)?;
        Ok(Response::new(ListContentsResponse { listed }))
    }

    async fn list_worktree_files(
        &self,
        request: Request<ListWorktreeFilesRequest>,
    ) -> Result<Response<ListWorktreeFilesResponse>, Status> {
        let ListWorktreeFilesRequest { on, worktree } = request.into_inner();
        let worktree =
            WorktreeId::of(worktree).ok_or_else(|| InvalidRequest::zero_id(IdField::Worktree))?;
        if let Some(mut daemon) = self.bridged(on).await? {
            return daemon
                .list_worktree_files(ListWorktreeFilesRequest {
                    on: None,
                    worktree: worktree.get(),
                })
                .await;
        }
        let layouts = self.layouts.clone();
        let listed = blocking(move || -> Result<_, DaemonError> {
            let Rooted { dir, .. } = worktree_folder(&layouts, worktree)?;
            let out = files::list_worktree_files(&dir).map_err(PreconditionFailed::new)?;
            Ok(out.into_api())
        })
        .await??;
        Ok(Response::new(listed))
    }

    async fn read_worktree_file(
        &self,
        request: Request<ReadWorktreeFileRequest>,
    ) -> Result<Response<ReadWorktreeFileResponse>, Status> {
        let ReadWorktreeFileRequest {
            on,
            worktree,
            path,
            max_bytes,
        } = request.into_inner();
        let worktree =
            WorktreeId::of(worktree).ok_or_else(|| InvalidRequest::zero_id(IdField::Worktree))?;
        let path = RelativePath::parse(path)
            .map_err(|why| InvalidRequest::field(RequestField::Path, why))?;
        if let Some(mut daemon) = self.bridged(on).await? {
            return daemon
                .read_worktree_file(ReadWorktreeFileRequest {
                    on: None,
                    worktree: worktree.get(),
                    path: path.into(),
                    max_bytes,
                })
                .await;
        }
        let layouts = self.layouts.clone();
        let read = blocking(move || -> Result<ReadWorktreeFileResponse, Status> {
            let Rooted { dir, .. } = worktree_folder(&layouts, worktree).map_err(Status::from)?;
            files::read_worktree_file(&dir, &path, max_bytes)
                .map(files::ReadFileContent::into_api)
                .map_err(|error| match error {
                    FileReadError::OutsideRoot(why) | FileReadError::Denied(why) => {
                        Status::permission_denied(why)
                    }
                    FileReadError::NotFound(why) => Status::not_found(why),
                    FileReadError::NotAFile(why) | FileReadError::Io(why) => {
                        Status::failed_precondition(why)
                    }
                })
        })
        .await
        .map_err(Status::from)??;
        Ok(Response::new(read))
    }

    async fn waiting(
        &self,
        request: Request<WaitingRequest>,
    ) -> Result<Response<WaitingResponse>, Status> {
        let WaitingRequest { on, terminal } = request.into_inner();
        if let Some(mut daemon) = self.bridged(on).await? {
            return daemon.waiting(WaitingRequest { on: None, terminal }).await;
        }
        let (key, asked) = terminal_named(terminal)?;
        let runs = self.runs_in(&asked).await;
        let waiting = blocking(move || answers::waiting(key, &runs)).await??;
        Ok(Response::new(waiting))
    }

    async fn answer(&self, request: Request<AnswerRequest>) -> Result<Response<()>, Status> {
        let AnswerRequest {
            on,
            terminal,
            shown,
            answer,
        } = request.into_inner();
        if let Some(mut daemon) = self.bridged_unsent(on).await? {
            return daemon
                .answer(AnswerRequest {
                    on: None,
                    terminal,
                    shown,
                    answer,
                })
                .await;
        }
        let (key, asked) = terminal_named(terminal)?;
        let answer = Answer::of(shown, answer).map_err(InvalidRequest::new)?;
        let runs = self.runs_in(&asked).await;
        blocking(move || answers::answer(key, &runs, answer)).await??;
        Ok(Response::new(()))
    }

    async fn transcript_ends(
        &self,
        request: Request<TranscriptEndsRequest>,
    ) -> Result<Response<TranscriptEndsResponse>, Status> {
        let TranscriptEndsRequest { on, ids, share } = request.into_inner();
        let reading = Reading::of(&ids, share).map_err(InvalidRequest::new)?;
        if let Some(mut daemon) = self.bridged(on).await? {
            return daemon.transcript_ends(reading.asked(None)).await;
        }
        let folders = self.folders.clone();
        let agents = self.ask(Command::AllAgents).await?;
        let runs_in = transcripts::RunsIn::of(&agents);
        let read = blocking(move || reading.ends(&folders, &runs_in)).await?;
        assert!(read.len() <= transcripts::IDS_MAX);
        let mut ends = HashMap::with_capacity(read.len());
        let mut typed_ends = HashMap::with_capacity(read.len());
        let mut unread = HashMap::new();
        for (id, end) in read {
            let key = id.as_str().to_owned();
            match end {
                Ok(end) => {
                    if matches!(end, transcripts::TranscriptEnd::Claude(_)) {
                        ends.insert(key.clone(), end.lines().to_owned());
                    }
                    typed_ends.insert(key, end.to_api());
                }
                Err(why) => {
                    unread.insert(key, why);
                }
            }
        }
        Ok(Response::new(TranscriptEndsResponse {
            ends,
            typed_ends,
            unread,
        }))
    }

    async fn list_sessions(
        &self,
        request: Request<ListSessionsRequest>,
    ) -> Result<Response<ListSessionsResponse>, Status> {
        let mut asked = request.into_inner();
        let on = asked.on.take();
        let parsed = sessions::ListRequest::of_api(&asked).map_err(InvalidRequest::new)?;
        if let Some(mut daemon) = self.bridged(on).await? {
            return daemon.list_sessions(asked).await;
        }
        let page = self
            .indexed(move |index, folders, context, wanted| {
                index.list_sessions_while(folders, context, &parsed, wanted)
            })
            .await?;
        Ok(Response::new(ListSessionsResponse {
            sessions: page.to_api(),
            truncated: page.truncated,
        }))
    }

    async fn search_sessions(
        &self,
        request: Request<SearchSessionsRequest>,
    ) -> Result<Response<SearchSessionsResponse>, Status> {
        let mut asked = request.into_inner();
        let on = asked.on.take();
        let parsed = sessions::SearchRequest::of_api(&asked).map_err(InvalidRequest::new)?;
        if let Some(mut daemon) = self.bridged(on).await? {
            return daemon.search_sessions(asked).await;
        }
        let page = self
            .indexed(move |index, folders, context, wanted| {
                index.search_sessions_while(folders, context, &parsed, wanted)
            })
            .await?;
        Ok(Response::new(SearchSessionsResponse {
            sessions: page.to_api(),
            truncated: page.truncated,
        }))
    }

    type AskStream = Counted<Result<AskResponse, Status>>;

    async fn ask(&self, request: Request<AskRequest>) -> Result<Response<Self::AskStream>, Status> {
        self.ask_served(request, AskScope::Local).await
    }

    type AskReviewStream = Counted<Result<AskResponse, Status>>;

    async fn ask_review(
        &self,
        request: Request<AskReviewRequest>,
    ) -> Result<Response<Self::AskReviewStream>, Status> {
        let (on, asked) = ReviewAsk::of_api(request.into_inner()).map_err(InvalidRequest::new)?;
        if let Some(mut daemon) = self.bridged(on).await? {
            let steps = daemon.ask_review(asked.to_api(None)).await?.into_inner();
            return Ok(Response::new(self.counted(steps)));
        }
        if let Some(session) = asked.resumed() {
            self.ask_sessions
                .check_resume(session, AskMode::Review)
                .map_err(PreconditionFailed::new)?;
        }
        let sessions = Arc::clone(&self.ask_sessions);
        let asked = Asked::from(asked);
        self.trust_ask(asked.trust_target()).await;
        let steps = talked(sessions, AskMode::Review, None, move |wanted, hear| {
            asked.talk(wanted, hear)
        });
        Ok(Response::new(self.counted(steps)))
    }

    type PasteStream = Counted<Result<PasteResponse, Status>>;

    async fn say(&self, request: Request<SayRequest>) -> Result<Response<()>, Status> {
        let say = request.into_inner().say.and_then(|say| say.does);
        let say = say.ok_or_else(|| InvalidRequest::new("it says nothing to do"))?;
        let said = ToSay::parse(say).map_err(InvalidRequest::new)?;
        let at = SystemTime::now();
        self.ask(|answer| Command::Say { said, at, answer }).await?;
        Ok(Response::new(()))
    }

    async fn paste(
        &self,
        request: Request<PasteRequest>,
    ) -> Result<Response<Self::PasteStream>, Status> {
        let (on, telling, pasted) =
            Pasted::of(request.into_inner()).map_err(InvalidRequest::new)?;
        if let Some(mut daemon) = self.bridged_unsent(on).await? {
            let answer = daemon
                .paste(pasted.asked(None, telling))
                .await?
                .into_inner();
            return Ok(Response::new(self.counted(answer)));
        }
        let holders = holders(&self.host_local().await?.into_local().projects)?;
        let answer = match telling {
            Telling::Quiet => late(move || pasted.answer(&holders, &Doings::quiet())),
            Telling::Doing => late_telling(move |tell| {
                let doings = Doings::telling(move |doing| {
                    tell(PasteResponse {
                        doing: Some(doing),
                        ..PasteResponse::default()
                    });
                });
                pasted.answer(&holders, &doings)
            }),
        };
        Ok(Response::new(self.counted(answer)))
    }

    type PrunesStream = Counted<Result<PrunesResponse, Status>>;

    async fn prunes(
        &self,
        request: Request<PrunesRequest>,
    ) -> Result<Response<Self::PrunesStream>, Status> {
        let PrunesRequest { on, dir } = request.into_inner();
        let dir = directory(&dir)?;
        if let Some(mut daemon) = self.bridged(on).await? {
            let answer = daemon.prunes(prunes::asked(None, &dir)).await?.into_inner();
            return Ok(Response::new(self.counted(answer)));
        }
        let local = self.host_local().await?.into_local();
        let answer = late(move || {
            let loaded = crate::prune_config::load();
            for warning in &loaded.warnings {
                log::say(&format!("config.toml: {warning}"));
            }
            let occupied = || Occupied::of(&local, Lunes::running()?);
            let planned =
                prunes::plan(&dir, occupied, &loaded.config).map_err(PreconditionFailed::new)?;
            Ok::<_, PreconditionFailed>(PrunesResponse::from(planned.plan()))
        });
        Ok(Response::new(self.counted(answer)))
    }

    type PruneStream = Counted<Result<PruneResponse, Status>>;

    async fn prune(
        &self,
        request: Request<PruneRequest>,
    ) -> Result<Response<Self::PruneStream>, Status> {
        let PruneRequest { on, dir, agreed } = request.into_inner();
        let dir = directory(&dir)?;
        if let Some(mut daemon) = self.bridged_unsent(on).await? {
            let told = PruneRequest {
                on: None,
                dir: dir.into(),
                agreed,
            };
            let answer = daemon.prune(told).await?.into_inner();
            return Ok(Response::new(self.counted(answer)));
        }
        let agreed: BTreeSet<prunes::Deleting> = agreed
            .into_iter()
            .map(prunes::Deleting::try_from)
            .collect::<Result<_, _>>()
            .map_err(InvalidRequest::new)?;
        let core = self.core.clone();
        let answer = late(move || {
            let loaded = crate::prune_config::load();
            for warning in &loaded.warnings {
                log::say(&format!("config.toml: {warning}"));
            }
            let occupied = || {
                let local = core::ask(&core, Command::HostLocal)
                    .ok_or("luned's core did not say")?
                    .into_local();
                Occupied::of(&local, Lunes::running()?)
            };
            let pruned = prunes::deleted_as_agreed(&dir, &agreed, occupied, &loaded.config)
                .map_err(PreconditionFailed::new)?;
            if let prunes::Pruned::Went(outcomes) = &pruned {
                let dropped: Vec<Dir> = outcomes
                    .iter()
                    .filter(|outcome| {
                        matches!(outcome.came, prunes::Came::Gone | prunes::Came::WentBut(_))
                    })
                    .filter_map(|outcome| Dir::parse(&outcome.folder).ok())
                    .collect();
                if !dropped.is_empty()
                    && let Err(error) =
                        crate::trust::TrustStore::system().untrust_worktrees(&dropped)
                {
                    log::say(&format!(
                        "prune: removing trust for pruned worktrees: {error}"
                    ));
                }
            }
            Ok::<_, PreconditionFailed>(PruneResponse::from(&pruned))
        });
        Ok(Response::new(self.counted(answer)))
    }

    type RebaseStream = Counted<Result<RebaseResponse, Status>>;

    async fn rebase(
        &self,
        request: Request<RebaseRequest>,
    ) -> Result<Response<Self::RebaseStream>, Status> {
        let RebaseRequest { on, dir, branch } = request.into_inner();
        let dir = directory(&dir)?;
        let unnamed = || InvalidRequest::new("branch: it names no branch");
        let branch = branch
            .map(|branch| Said::new(branch).ok_or_else(unnamed))
            .transpose()?;
        if let Some((destination, bridging)) = self.bridge_unsent(on).await? {
            let mut daemon = bridging.daemon;
            let asked = rebases::asked(None, &dir, branch.as_ref());
            let answer = daemon.rebase(asked).await?.into_inner();
            let synced = sync_bridged_rebase(
                Arc::clone(&self.bridges),
                Arc::clone(&self.watchers),
                destination,
                answer,
                git::REFRESH_WAIT_MAX,
            );
            return Ok(Response::new(self.counted(synced)));
        }
        let git_refresher = self.git_refresher.clone();
        let github_wake = self.github_wake.clone();
        let answer = late(move || {
            let attempt = rebases::rebase_at(&dir, branch.as_ref());
            let refresh_dir = attempt.top.as_ref().unwrap_or(&dir);
            github_wake.nudge_dir(refresh_dir);
            let refresh = match git_refresher.refresh(refresh_dir) {
                git::RefreshOutcome::Refreshed(version) => {
                    rebases::StatusRefresh::Refreshed(version)
                }
                git::RefreshOutcome::Untracked => rebases::StatusRefresh::Untracked,
                git::RefreshOutcome::Failed => {
                    log::say(&format!(
                        "git refresh of {refresh_dir} failed, leaving it to the next sweep"
                    ));
                    rebases::StatusRefresh::Stale
                }
                git::RefreshOutcome::Full => {
                    log::say(&format!(
                        "git refresh queue is full, leaving {refresh_dir} to the next sweep"
                    ));
                    rebases::StatusRefresh::Stale
                }
                git::RefreshOutcome::TimedOut => {
                    log::say(&format!(
                        "git refresh of {refresh_dir} did not finish within {:?}",
                        git::REFRESH_WAIT_MAX
                    ));
                    rebases::StatusRefresh::Stale
                }
                git::RefreshOutcome::Disconnected => {
                    log::say(&format!(
                        "git watcher ended before refreshing {refresh_dir}"
                    ));
                    rebases::StatusRefresh::Stale
                }
            };
            let rebased = attempt.outcome?;
            Ok::<_, rebases::Unrebased>(rebased.to_api_with(refresh))
        });
        Ok(Response::new(self.counted(answer)))
    }

    type FileIssueStream = Counted<Result<FileIssueResponse, Status>>;

    async fn file_issue(
        &self,
        _: Request<FileIssueRequest>,
    ) -> Result<Response<Self::FileIssueStream>, Status> {
        Err(Status::unimplemented(
            "FileIssue is retired; use DraftIssue and CreateIssue instead",
        ))
    }

    type DraftIssueStream = Counted<Result<DraftIssueResponse, Status>>;

    async fn draft_issue(
        &self,
        request: Request<DraftIssueRequest>,
    ) -> Result<Response<Self::DraftIssueStream>, Status> {
        let (on, filing) = Filing::of_draft(request.into_inner()).map_err(InvalidRequest::new)?;
        if let Some(mut daemon) = self.bridged_unsent(on).await? {
            let answer = daemon
                .draft_issue(filing.asked_draft(None))
                .await?
                .into_inner();
            return Ok(Response::new(self.counted(answer)));
        }
        let answer = late_cancellable(move |wanted| {
            let draft = filing.draft_while(wanted)?;
            Some(
                draft
                    .map(issues::DraftIssue::answer)
                    .map_err(PreconditionFailed::new),
            )
        });
        Ok(Response::new(self.counted(answer)))
    }

    type CreateIssueStream = Counted<Result<FileIssueResponse, Status>>;

    async fn create_issue(
        &self,
        request: Request<CreateIssueRequest>,
    ) -> Result<Response<Self::CreateIssueStream>, Status> {
        let (on, creation) = Creation::of(request.into_inner()).map_err(InvalidRequest::new)?;
        if let Some(mut daemon) = self.bridged_unsent(on).await? {
            let answer = daemon
                .create_issue(creation.asked(None))
                .await?
                .into_inner();
            return Ok(Response::new(self.counted(answer)));
        }
        let answer = late(move || Ok::<_, Unfiled>(creation.create()?.answer()));
        Ok(Response::new(self.counted(answer)))
    }

    async fn git_status(
        &self,
        request: Request<GitStatusRequest>,
    ) -> Result<Response<GitStatusResponse>, Status> {
        let GitStatusRequest { on, dir } = request.into_inner();
        let dir = directory(&dir)?;
        if let Some(mut daemon) = self.bridged(on).await? {
            return daemon
                .git_status(source_control::status_request(None, &dir))
                .await;
        }
        let github_wake = self.github_wake.clone();
        let status = blocking(move || {
            let status = git::worktree_status(&dir)?;
            github_wake.nudge_dir(&dir);
            Ok::<_, String>(status)
        })
        .await?
        .map_err(PreconditionFailed::new)?;
        Ok(Response::new(status.into_api()))
    }

    async fn git_stage(
        &self,
        request: Request<GitStageRequest>,
    ) -> Result<Response<GitStageResponse>, Status> {
        let GitStageRequest {
            on,
            dir,
            target,
            change,
        } = request.into_inner();
        let dir = directory(&dir)?;
        let target = StageTarget::of_api(target).map_err(InvalidRequest::new)?;
        let change = StageChange::of_api(change).map_err(InvalidRequest::new)?;
        if let Some(mut daemon) = self.bridged_unsent(on).await? {
            return daemon
                .git_stage(source_control::stage_request(None, &dir, target, change))
                .await;
        }
        let git_refresher = self.git_refresher.clone();
        let files = blocking(move || {
            let files = source_control::stage_at(&dir, &target, change)?;
            git_refresher.nudge(&dir);
            Ok::<_, String>(files)
        })
        .await?
        .map_err(PreconditionFailed::new)?;
        Ok(Response::new(source_control::staged_response(files)))
    }

    type GitCommitStream = Counted<Result<GitCommitResponse, Status>>;

    async fn git_commit(
        &self,
        request: Request<GitCommitRequest>,
    ) -> Result<Response<Self::GitCommitStream>, Status> {
        let GitCommitRequest {
            on,
            dir,
            message,
            amend,
        } = request.into_inner();
        let dir = directory(&dir)?;
        if let Some(mut daemon) = self.bridged_unsent(on).await? {
            let answer = daemon
                .git_commit(source_control::commit_request(None, &dir, message, amend))
                .await?
                .into_inner();
            return Ok(Response::new(self.counted(answer)));
        }
        let git_refresher = self.git_refresher.clone();
        let github_wake = self.github_wake.clone();
        let answer = late(move || {
            let committed = git::commit_changes(&dir, &message, amend)?;
            git_refresher.nudge(&dir);
            github_wake.nudge_dir(&dir);
            Ok::<_, Uncommitted>(committed.into_api())
        });
        Ok(Response::new(self.counted(answer)))
    }

    type GitPushStream = Counted<Result<GitPushResponse, Status>>;

    async fn git_push(
        &self,
        request: Request<GitPushRequest>,
    ) -> Result<Response<Self::GitPushStream>, Status> {
        let GitPushRequest { on, dir, push } = request.into_inner();
        let dir = directory(&dir)?;
        let push = ManualPush::of_api(push).map_err(InvalidRequest::new)?;
        if let Some(mut daemon) = self.bridged_unsent(on).await? {
            let answer = daemon
                .git_push(source_control::push_request(None, &dir, push))
                .await?
                .into_inner();
            return Ok(Response::new(self.counted(answer)));
        }
        let git_refresher = self.git_refresher.clone();
        let github_wake = self.github_wake.clone();
        let answer = late(move || {
            let outcome = git::push_manually(&dir, &push)
                .map_err(|rejection| PreconditionFailed::new(rejection.to_string()))?;
            if matches!(outcome, PushOutcome::Pushed { .. }) {
                git_refresher.nudge(&dir);
                source_control::forget_pulls(&dir);
                github_wake.nudge_dir(&dir);
            }
            Ok::<_, PreconditionFailed>(outcome.into_api())
        });
        Ok(Response::new(self.counted(answer)))
    }

    type CreatePullRequestStream = Counted<Result<CreatePullRequestResponse, Status>>;

    async fn create_pull_request(
        &self,
        request: Request<CreatePullRequestRequest>,
    ) -> Result<Response<Self::CreatePullRequestStream>, Status> {
        let CreatePullRequestRequest {
            on,
            dir,
            title,
            body,
            base,
            draft,
        } = request.into_inner();
        let dir = directory(&dir)?;
        if let Some(mut daemon) = self.bridged_unsent(on).await? {
            let answer = daemon
                .create_pull_request(source_control::create_pr_request(
                    None, &dir, title, body, base, draft,
                ))
                .await?
                .into_inner();
            return Ok(Response::new(self.counted(answer)));
        }
        let git_refresher = self.git_refresher.clone();
        let github_wake = self.github_wake.clone();
        let answer = late(move || {
            let created = source_control::create_pull_request_at(
                &dir,
                &title,
                &body,
                base.as_deref(),
                draft,
            )?;
            git_refresher.nudge(&dir);
            source_control::forget_pulls(&dir);
            github_wake.nudge_dir(&dir);
            Ok::<_, Uncreated>(created.to_api())
        });
        Ok(Response::new(self.counted(answer)))
    }

    type DraftSourceControlStream = Counted<Result<DraftSourceControlResponse, Status>>;

    async fn draft_source_control(
        &self,
        request: Request<DraftSourceControlRequest>,
    ) -> Result<Response<Self::DraftSourceControlStream>, Status> {
        let DraftSourceControlRequest {
            on,
            dir,
            kind,
            harness,
        } = request.into_inner();
        let dir = directory(&dir)?;
        let kind = DraftKind::of_api(kind).map_err(InvalidRequest::new)?;
        let harness =
            Harness::said(harness).map_err(|why| InvalidRequest::new(format!("harness: {why}")))?;
        if let Some(mut daemon) = self.bridged_unsent(on).await? {
            let answer = daemon
                .draft_source_control(source_control::draft_request(None, &dir, kind, harness))
                .await?
                .into_inner();
            return Ok(Response::new(self.counted(answer)));
        }
        let answer = late_cancellable(move |wanted| {
            let drafted = source_control::draft_while(&dir, kind, harness, wanted)?;
            Some(
                drafted
                    .map(|text| text.to_api())
                    .map_err(PreconditionFailed::new),
            )
        });
        Ok(Response::new(self.counted(answer)))
    }

    async fn register_push_device(
        &self,
        request: Request<api::RegisterPushDeviceRequest>,
    ) -> Result<Response<api::RegisterPushDeviceResponse>, Status> {
        let device = self.verified_tailnet_device(&request).await?;
        let req = request.into_inner();
        let environment = match api::PushEnvironment::try_from(req.environment) {
            Ok(api::PushEnvironment::Sandbox) => push_devices::PushEnvironment::Sandbox,
            Ok(api::PushEnvironment::Production) => push_devices::PushEnvironment::Production,
            Ok(api::PushEnvironment::Unspecified) | Err(_) => {
                return Err(Status::invalid_argument(
                    "push environment must be sandbox or production",
                ));
            }
        };
        let token = push_devices::PushToken::parse(&req.token).map_err(Status::invalid_argument)?;
        let bundle_id = if req.bundle_id.trim().is_empty() {
            None
        } else {
            Some(push_devices::BundleId::parse(&req.bundle_id).map_err(Status::invalid_argument)?)
        };
        let store = Arc::clone(&self.push_devices);
        blocking(move || store.register(device, token, environment, bundle_id))
            .await?
            .map_err(push_store_status)?;
        Ok(Response::new(api::RegisterPushDeviceResponse {}))
    }

    async fn unregister_push_device(
        &self,
        request: Request<api::UnregisterPushDeviceRequest>,
    ) -> Result<Response<api::UnregisterPushDeviceResponse>, Status> {
        let device = self.verified_tailnet_device(&request).await?;
        let raw_token = request.into_inner().token;
        let expected_token = if raw_token.trim().is_empty() {
            None
        } else {
            Some(push_devices::PushToken::parse(&raw_token).map_err(Status::invalid_argument)?)
        };
        let store = Arc::clone(&self.push_devices);
        blocking(move || store.unregister(&device, expected_token.as_ref()))
            .await?
            .map_err(push_store_status)?;
        Ok(Response::new(api::UnregisterPushDeviceResponse {}))
    }

    type StartPairingStream = Counted<Result<api::StartPairingResponse, Status>>;

    async fn start_pairing(
        &self,
        _request: Request<api::StartPairingRequest>,
    ) -> Result<Response<Self::StartPairingStream>, Status> {
        if self.devices_file.is_none() {
            return Err(Status::failed_precondition(
                "tailnet device pairing is unavailable because luned is off the tailnet",
            ));
        }
        let host = if let Some(host) = self.tailnet_state.host() {
            host
        } else {
            self.tailnet_wake.notify_one();
            match tailnet::current_host().await {
                Ok(host) => host,
                Err(why) => {
                    return Err(Status::failed_precondition(format!(
                        "Tailscale is not ready for pairing: {why}"
                    )));
                }
            }
        };
        let session = self.pairing.start().map_err(|error| match error {
            pairing::PairingError::TooManyActive { .. } => {
                Status::resource_exhausted(error.to_string())
            }
            pairing::PairingError::Entropy(_) => Status::internal(error.to_string()),
            pairing::PairingError::InvalidToken => Status::permission_denied(error.to_string()),
        })?;
        let (tx, rx) = tokio::sync::mpsc::channel(4);
        let started = api::StartPairingResponse {
            event: Some(api::start_pairing_response::Event::Started(
                api::start_pairing_response::Started {
                    token: session.token.as_str().to_owned(),
                    host,
                    ttl_seconds: pairing::TTL_SECONDS,
                },
            )),
        };
        let _ = tx.send(Ok(started)).await;
        let pairing = Arc::clone(&self.pairing);
        let session_id = session.id;
        let expires_at = tokio::time::Instant::from_std(session.expires_at);
        let mut claimed = session.claimed;
        tokio::spawn(async move {
            let outcome = tokio::select! {
                () = tx.closed() => {
                    pairing.cancel(session_id);
                    return;
                }
                claimed = &mut claimed => {
                    match claimed {
                        Ok(pairing::ClaimOutcome::Claimed(device)) => Ok(api::StartPairingResponse {
                            event: Some(api::start_pairing_response::Event::Claimed(
                                api::PairedDevice {
                                    id: device.id.to_string(),
                                    label: device.label,
                                },
                            )),
                        }),
                        Ok(pairing::ClaimOutcome::Failed(why)) => {
                            Err(Status::failed_precondition(why))
                        }
                        Err(_) => Err(Status::internal("pairing session ended unexpectedly")),
                    }
                }
                () = tokio::time::sleep_until(expires_at) => {
                    pairing.cancel(session_id);
                    Ok(api::StartPairingResponse {
                        event: Some(api::start_pairing_response::Event::Expired(())),
                    })
                }
            };
            let _ = tx.send(outcome).await;
        });
        Ok(Response::new(self.counted(ReceiverStream::new(rx))))
    }

    async fn list_devices(
        &self,
        _request: Request<api::ListDevicesRequest>,
    ) -> Result<Response<api::ListDevicesResponse>, Status> {
        let Some(devices_file) = self.devices_file.clone() else {
            return Err(Status::failed_precondition(
                "tailnet device allowlist is unavailable",
            ));
        };
        let entries = blocking(move || devices::list(&devices_file))
            .await?
            .map_err(Status::failed_precondition)?;
        let devices = entries
            .into_iter()
            .map(|entry| api::PairedDevice {
                id: entry.id.to_string(),
                label: entry.label,
            })
            .collect();
        Ok(Response::new(api::ListDevicesResponse { devices }))
    }

    async fn revoke_device(
        &self,
        request: Request<api::RevokeDeviceRequest>,
    ) -> Result<Response<api::RevokeDeviceResponse>, Status> {
        let Some(devices_file) = self.devices_file.clone() else {
            return Err(Status::failed_precondition(
                "tailnet device allowlist is unavailable",
            ));
        };
        let raw_id = request.into_inner().id;
        let device_id = devices::DeviceId::try_from(raw_id.trim().to_owned())
            .map_err(Status::invalid_argument)?;
        let revoke_id = device_id.clone();
        let removed = blocking(move || devices::revoke(&devices_file, &revoke_id))
            .await?
            .map_err(devices_write_status)?;
        if removed {
            log::say(&format!("revoked tailnet device {device_id}"));
            self.tailnet_wake.notify_one();
        }
        let store = Arc::clone(&self.push_devices);
        let push_id = device_id.clone();
        blocking(move || store.unregister(&push_id, None))
            .await?
            .map_err(push_store_status)?;
        Ok(Response::new(api::RevokeDeviceResponse { removed }))
    }

    async fn claim_pairing(
        &self,
        request: Request<api::ClaimPairingRequest>,
    ) -> Result<Response<api::ClaimPairingResponse>, Status> {
        let Some(info) = request.extensions().get::<tailnet::TailnetConnectInfo>() else {
            return Err(Status::permission_denied(
                "pairing claim requires a verified Tailscale peer",
            ));
        };
        let device_id = info.device().clone();
        let peer_name = info.peer_name().to_owned();
        let Some(devices_file) = self.devices_file.clone() else {
            return Err(Status::failed_precondition(
                "tailnet device allowlist is unavailable",
            ));
        };
        let token = request.into_inner().token;
        let claimed = self
            .pairing
            .claim(&token)
            .map_err(|error| Status::permission_denied(error.to_string()))?;
        let add_id = device_id.clone();
        let add_name = peer_name.clone();
        let entry = match blocking(move || devices::add(&devices_file, &add_id, &add_name)).await {
            Ok(Ok(entry)) => entry,
            Ok(Err(error)) => {
                let status = devices_write_status(error);
                claimed.fail(status.message().to_owned());
                return Err(status);
            }
            Err(error) => {
                let status = Status::from(error);
                claimed.fail(status.message().to_owned());
                return Err(status);
            }
        };
        log::say(&format!("paired tailnet device {}", entry.id));
        claimed.notify(pairing::ClaimedDevice {
            id: entry.id,
            label: entry.label,
        });
        let host = self.tailnet_state.host().unwrap_or_default();
        let machine_id = self.machine.map(|id| id.to_string()).unwrap_or_default();
        Ok(Response::new(api::ClaimPairingResponse {
            host,
            machine_id,
        }))
    }

    async fn issue_repositories(
        &self,
        request: Request<IssueRepositoriesRequest>,
    ) -> Result<Response<IssueRepositoriesResponse>, Status> {
        let IssueRepositoriesRequest { on, dir } = request.into_inner();
        let dir = directory(&dir)?;
        if let Some(mut daemon) = self.bridged(on).await? {
            let request = IssueRepositoriesRequest {
                on: None,
                dir: dir.to_string(),
            };
            return daemon.issue_repositories(request).await;
        }
        let listed = blocking(move || {
            let remotes = issues::remotes(&dir)?;
            Ok::<_, String>(issues::ListedRemotes::resolve(remotes, issues::gh_user))
        })
        .await?
        .map_err(PreconditionFailed::new)?;
        Ok(Response::new(listed.answer()))
    }

    type InspectPullAckStream = Counted<Result<InspectPullAckResponse, Status>>;

    async fn inspect_pull_ack(
        &self,
        request: Request<InspectPullAckRequest>,
    ) -> Result<Response<Self::InspectPullAckStream>, Status> {
        let (on, inspection) =
            AckInspection::of(request.into_inner()).map_err(InvalidRequest::new)?;
        if let Some(mut daemon) = self.bridged_unsent(on).await? {
            let answer = daemon
                .inspect_pull_ack(inspection.asked(None))
                .await?
                .into_inner();
            return Ok(Response::new(self.counted(answer)));
        }
        let answer = late_cancellable(move |wanted| {
            let inspected = inspection.inspect_while(wanted)?;
            Some(
                inspected
                    .map(ack::InspectedAck::answer)
                    .map_err(PreconditionFailed::new),
            )
        });
        Ok(Response::new(self.counted(answer)))
    }

    type PostPullAckStream = Counted<Result<PostPullAckResponse, Status>>;

    async fn post_pull_ack(
        &self,
        request: Request<PostPullAckRequest>,
    ) -> Result<Response<Self::PostPullAckStream>, Status> {
        let (on, submission) =
            AckSubmission::of(request.into_inner()).map_err(InvalidRequest::new)?;
        if let Some(mut daemon) = self.bridged_unsent(on).await? {
            let answer = daemon
                .post_pull_ack(submission.asked(None))
                .await?
                .into_inner();
            return Ok(Response::new(self.counted(answer)));
        }
        let guard = PostingAckGuard::try_acquire(&self.ack_posts, submission.post_key())
            .map_err(DaemonError::from)?;
        let review_watch = self.review_watch.clone();
        let answer = late(move || {
            let _guard = guard;
            let link = submission.post()?;
            journal::say(
                &format!(
                    "ACK posted on {} at {}",
                    submission.page().url(),
                    link.url()
                ),
                submission.noted(&link),
            );
            ack::record_draft_ack_posted(submission.page(), submission.head(), &link);
            if let Ok(gh_page) =
                lune_protocol::github::GitHubPullPage::of(submission.page().clone())
            {
                review_watch::notify_user_posted(
                    &review_watch,
                    &gh_page,
                    submission.head().clone(),
                    None,
                );
            }
            Ok::<_, Unposted>(link.answer())
        });
        Ok(Response::new(self.counted(answer)))
    }

    type InspectReviewPostStream = Counted<Result<InspectReviewPostResponse, Status>>;

    async fn inspect_review_post(
        &self,
        request: Request<InspectReviewPostRequest>,
    ) -> Result<Response<Self::InspectReviewPostStream>, Status> {
        let (on, inspection) = crate::review_post::Inspection::of(request.into_inner())
            .map_err(InvalidRequest::new)?;
        if let Some(mut daemon) = self.bridged_unsent(on).await? {
            let answer = daemon
                .inspect_review_post(inspection.asked(None))
                .await?
                .into_inner();
            return Ok(Response::new(self.counted(answer)));
        }
        let answer = late_cancellable(move |wanted| {
            let inspected = inspection.inspect_while(wanted)?;
            Some(
                inspected
                    .map(crate::review_post::InspectedReviewPost::answer)
                    .map_err(PreconditionFailed::new),
            )
        });
        Ok(Response::new(self.counted(answer)))
    }

    type PostReviewCommentsStream = Counted<Result<PostReviewCommentsResponse, Status>>;

    async fn post_review_comments(
        &self,
        request: Request<PostReviewCommentsRequest>,
    ) -> Result<Response<Self::PostReviewCommentsStream>, Status> {
        let (on, submission) = crate::review_post::Submission::of(request.into_inner())
            .map_err(InvalidRequest::new)?;
        if let Some(mut daemon) = self.bridged_unsent(on).await? {
            let answer = daemon
                .post_review_comments(submission.asked(None))
                .await?
                .into_inner();
            return Ok(Response::new(self.counted(answer)));
        }
        let review_watch = self.review_watch.clone();
        let answer = late(move || {
            let outcome = submission.post()?;
            if let crate::review_post::PostOutcome::Posted(ref posted) = outcome {
                journal::say(&posted.said(), posted.noted(submission.dir()));
                review_watch::notify_user_posted(
                    &review_watch,
                    posted.page(),
                    posted.reviewed_head().clone(),
                    submission.dir().cloned(),
                );
            }
            Ok::<_, crate::review_post::Unposted>(outcome.answer())
        });
        Ok(Response::new(self.counted(answer)))
    }

    async fn watch_review(
        &self,
        request: Request<WatchReviewRequest>,
    ) -> Result<Response<()>, Status> {
        let WatchReviewRequest {
            on,
            url,
            reviewed_head,
            dir,
        } = request.into_inner();
        let pr = lune_protocol::github::GitHubPullPage::parse(&url)
            .map_err(|why| InvalidRequest::new(format!("url: {why}")))?;
        let head = lune_domain::flows::GitOid::parse(&reviewed_head)
            .map_err(|why| InvalidRequest::new(format!("reviewed_head: {why}")))?;
        let parsed_dir = dir
            .as_deref()
            .map(Dir::parse)
            .transpose()
            .map_err(|why| InvalidRequest::new(format!("dir: {why}")))?;
        if let Some(mut daemon) = self.bridged_unsent(on).await? {
            return daemon
                .watch_review(WatchReviewRequest {
                    on: None,
                    url,
                    reviewed_head,
                    dir,
                })
                .await;
        }
        let review_watch = self.review_watch.clone();
        blocking(move || -> Result<(), DaemonError> {
            let result =
                review_watch::ask(&review_watch, |answer| review_watch::Command::UserPosted {
                    pr,
                    reviewed_head: head,
                    dir: parsed_dir,
                    answer,
                })
                .map_err(PreconditionFailed::new)?;
            result.map_err(|why| PreconditionFailed::new(why).into())
        })
        .await??;
        Ok(Response::new(()))
    }

    async fn unwatch_review(
        &self,
        request: Request<UnwatchReviewRequest>,
    ) -> Result<Response<UnwatchReviewResponse>, Status> {
        let UnwatchReviewRequest { on, url } = request.into_inner();
        let pr = lune_protocol::github::GitHubPullPage::parse(&url)
            .map_err(|why| InvalidRequest::new(format!("url: {why}")))?;
        if let Some(mut daemon) = self.bridged_unsent(on).await? {
            return daemon
                .unwatch_review(UnwatchReviewRequest { on: None, url })
                .await;
        }
        let review_watch = self.review_watch.clone();
        let removed = blocking(move || -> Result<bool, DaemonError> {
            review_watch::ask(&review_watch, |answer| review_watch::Command::Unwatch {
                pr,
                answer,
            })
            .map_err(|why| PreconditionFailed::new(why).into())
        })
        .await??;
        Ok(Response::new(UnwatchReviewResponse { removed }))
    }

    async fn set_review_hidden(
        &self,
        request: Request<SetReviewHiddenRequest>,
    ) -> Result<Response<SetReviewHiddenResponse>, Status> {
        let SetReviewHiddenRequest { on, url, hidden } = request.into_inner();
        let pr = lune_protocol::github::GitHubPullPage::parse(&url)
            .map_err(|why| InvalidRequest::new(format!("url: {why}")))?;
        if let Some(mut daemon) = self.bridged_unsent(on).await? {
            return daemon
                .set_review_hidden(SetReviewHiddenRequest {
                    on: None,
                    url,
                    hidden,
                })
                .await;
        }
        let review_watch = self.review_watch.clone();
        let outcome = blocking(
            move || -> Result<lune_domain::review_watch::SetHiddenOutcome, DaemonError> {
                review_watch::ask(&review_watch, |answer| review_watch::Command::SetHidden {
                    pr,
                    hidden,
                    answer,
                })
                .map_err(|why| PreconditionFailed::new(why).into())
            },
        )
        .await??;
        Ok(Response::new(SetReviewHiddenResponse {
            outcome: outcome.to_api().into(),
        }))
    }

    async fn start_orchestrator(
        &self,
        request: Request<StartOrchestratorRequest>,
    ) -> Result<Response<StartOrchestratorResponse>, Status> {
        let StartOrchestratorRequest {
            on,
            target,
            harness,
            launch_options,
        } = request.into_inner();
        let parsed_target =
            orchestrators::Target::of_api(target.clone()).map_err(InvalidRequest::new)?;
        let parsed_harness = harness
            .map(|harness| Harness::said(Some(harness)))
            .transpose()
            .map_err(InvalidRequest::new)?;
        let parsed_launch = LaunchOptions::of_api(launch_options.clone())
            .map_err(|why| InvalidRequest::new(format!("launch_options: {why}")))?;
        if let Some(parsed_harness) = parsed_harness {
            parsed_launch
                .validate(parsed_harness)
                .map_err(|why| InvalidRequest::new(format!("launch_options: {why}")))?;
        }
        if let Some(mut daemon) = self.bridged_unsent(on).await? {
            return daemon
                .start_orchestrator(StartOrchestratorRequest {
                    on: None,
                    target,
                    harness,
                    launch_options,
                })
                .await;
        }
        self.ask_orchestrators(move |answer| orchestrators::Command::Start {
            target: parsed_target,
            harness: parsed_harness,
            launch_options: parsed_launch,
            answer,
        })
        .await
    }

    async fn stop_orchestrator(
        &self,
        request: Request<StopOrchestratorRequest>,
    ) -> Result<Response<StopOrchestratorResponse>, Status> {
        let StopOrchestratorRequest { on, target } = request.into_inner();
        let parsed_target =
            orchestrators::Target::of_api(target.clone()).map_err(InvalidRequest::new)?;
        if let Some(mut daemon) = self.bridged_unsent(on).await? {
            return daemon
                .stop_orchestrator(StopOrchestratorRequest { on: None, target })
                .await;
        }
        self.ask_orchestrators(|answer| orchestrators::Command::Stop {
            target: parsed_target,
            answer,
        })
        .await
    }

    async fn list_orchestrators(
        &self,
        request: Request<ListOrchestratorsRequest>,
    ) -> Result<Response<ListOrchestratorsResponse>, Status> {
        let ListOrchestratorsRequest { on } = request.into_inner();
        if let Some(mut daemon) = self.bridged(on).await? {
            return daemon
                .list_orchestrators(ListOrchestratorsRequest { on: None })
                .await;
        }
        self.ask_orchestrators(|answer| orchestrators::Command::List { answer })
            .await
    }

    async fn note_journal(
        &self,
        request: Request<api::NoteJournalRequest>,
    ) -> Result<Response<api::NoteJournalResponse>, Status> {
        let api::NoteJournalRequest { folder, text } = request.into_inner();
        let project = project_of(&folder)?;
        let text = text.trim();
        if text.is_empty() {
            return Err(InvalidRequest::new("the note is blank").into());
        }
        if text.len() > journal::TEXT_MAX {
            return Err(InvalidRequest::new(format!(
                "the note is {} bytes, over the {} a journal line keeps: write two",
                text.len(),
                journal::TEXT_MAX
            ))
            .into());
        }
        journal::note(
            journal::Noted::of(journal::Kind::OrchestratorNote)
                .project(&project)
                .detail(text),
        );
        Ok(Response::new(api::NoteJournalResponse { project }))
    }

    async fn need_you(
        &self,
        request: Request<api::NeedYouRequest>,
    ) -> Result<Response<api::NeedYouResponse>, Status> {
        let api::NeedYouRequest {
            folder,
            what,
            action,
        } = request.into_inner();
        let project = project_of(&folder)?;
        let asked = needs::Asked::of(&project, &what, &action).map_err(InvalidRequest::new)?;
        let core = self.core.clone();
        let opened = blocking(move || {
            let at = SystemTime::now();
            needs::open(&asked, at, |opened, open| {
                let said = match opened {
                    needs::Opened::New(need) => {
                        journal::note(need.noted(journal::Kind::NeedsYou));
                        let utterance = api::Utterance { text: need.said() };
                        let said = ToSay::parse(api::say::Does::InTurn(utterance));
                        Some(said.expect("a need's line is never blank or too long to say"))
                    }
                    needs::Opened::Already(_) => None,
                };
                let needs = open.iter().map(needs::Need::to_api).collect();
                let _ = core.send(Command::Needs { needs, said, at });
            })
        })
        .await?
        .map_err(PreconditionFailed::new)?;
        Ok(Response::new(api::NeedYouResponse {
            need: Some(opened.need().to_api()),
            opened: matches!(opened, needs::Opened::New(_)),
        }))
    }

    async fn need_done(
        &self,
        request: Request<api::NeedDoneRequest>,
    ) -> Result<Response<api::NeedDoneResponse>, Status> {
        let api::NeedDoneRequest { id, on } = request.into_inner();
        if id == 0 {
            return Err(InvalidRequest::new("a need has a positive id").into());
        }
        if let Some(mut daemon) = self.bridged(on).await? {
            return daemon
                .need_done(api::NeedDoneRequest { id, on: None })
                .await;
        }
        let core = self.core.clone();
        let done = blocking(move || {
            needs::done(id, |need, open| {
                journal::note(need.noted(journal::Kind::NeedsYouDone));
                let needs = open.iter().map(needs::Need::to_api).collect();
                let at = SystemTime::now();
                let _ = core.send(Command::Needs {
                    needs,
                    said: None,
                    at,
                });
            })
        })
        .await?
        .map_err(PreconditionFailed::new)?;
        Ok(Response::new(api::NeedDoneResponse {
            need: Some(done.to_api()),
        }))
    }

    async fn list_needs(
        &self,
        request: Request<api::ListNeedsRequest>,
    ) -> Result<Response<api::ListNeedsResponse>, Status> {
        let api::ListNeedsRequest { on } = request.into_inner();
        if let Some(mut daemon) = self.bridged(on).await? {
            return daemon.list_needs(api::ListNeedsRequest { on: None }).await;
        }
        let open = blocking(needs::open_ones)
            .await?
            .map_err(PreconditionFailed::new)?;
        Ok(Response::new(api::ListNeedsResponse {
            needs: open.iter().map(needs::Need::to_api).collect(),
        }))
    }

    async fn talk_brief(
        &self,
        request: Request<TalkBriefRequest>,
    ) -> Result<Response<TalkBriefResponse>, Status> {
        let TalkBriefRequest { on, retry_failed } = request.into_inner();
        if let Some(mut daemon) = self.bridged(on).await? {
            return daemon
                .talk_brief(TalkBriefRequest {
                    on: None,
                    retry_failed,
                })
                .await;
        }
        let snapshot = self.talk.get_brief(retry_failed).await;
        Ok(Response::new(TalkBriefResponse {
            session: snapshot.session,
            briefed_at: snapshot.briefed_at.map(prost_types::Timestamp::from),
            brief: snapshot.brief,
            preparing: snapshot.preparing,
            error: snapshot.error.map(String::from),
        }))
    }

    async fn list_overnight_queue(
        &self,
        request: Request<api::ListOvernightQueueRequest>,
    ) -> Result<Response<api::ListOvernightQueueResponse>, Status> {
        let api::ListOvernightQueueRequest { on } = request.into_inner();
        if let Some(mut daemon) = self.bridged(on).await? {
            return daemon
                .list_overnight_queue(api::ListOvernightQueueRequest { on: None })
                .await;
        }
        let snapshot = blocking(talk::queue::snapshot)
            .await?
            .map_err(PreconditionFailed::new)?;
        Ok(Response::new(overnight_queue_to_api(snapshot)))
    }

    async fn add_overnight_queue(
        &self,
        _: Request<api::AddOvernightQueueRequest>,
    ) -> Result<Response<api::AddOvernightQueueResponse>, Status> {
        Err(Status::unimplemented(
            "AddOvernightQueue is retired; use `lune talk queue add` on the machine instead",
        ))
    }

    async fn remove_overnight_queue(
        &self,
        request: Request<api::RemoveOvernightQueueRequest>,
    ) -> Result<Response<api::RemoveOvernightQueueResponse>, Status> {
        let api::RemoveOvernightQueueRequest { on, issue_urls } = request.into_inner();
        if let Some(mut daemon) = self.bridged(on).await? {
            return daemon
                .remove_overnight_queue(api::RemoveOvernightQueueRequest {
                    on: None,
                    issue_urls,
                })
                .await;
        }
        let (removed, snapshot) = blocking(move || {
            let removed = talk::queue::remove_urls(&issue_urls)?;
            let snapshot = talk::queue::snapshot()?;
            Ok::<_, String>((removed, snapshot))
        })
        .await?
        .map_err(PreconditionFailed::new)?;
        Ok(Response::new(api::RemoveOvernightQueueResponse {
            removed: removed
                .into_iter()
                .map(|issue| issue.url().to_owned())
                .collect(),
            queue: Some(overnight_queue_to_api(snapshot)),
        }))
    }

    async fn prune_overnight_queue(
        &self,
        request: Request<api::PruneOvernightQueueRequest>,
    ) -> Result<Response<api::PruneOvernightQueueResponse>, Status> {
        let api::PruneOvernightQueueRequest { on } = request.into_inner();
        if let Some(mut daemon) = self.bridged(on).await? {
            return daemon
                .prune_overnight_queue(api::PruneOvernightQueueRequest { on: None })
                .await;
        }
        let (pruned, snapshot) = blocking(|| {
            let pruned = talk::queue::prune_left()?;
            let snapshot = talk::queue::snapshot()?;
            Ok::<_, String>((pruned, snapshot))
        })
        .await?
        .map_err(PreconditionFailed::new)?;
        Ok(Response::new(api::PruneOvernightQueueResponse {
            pruned,
            queue: Some(overnight_queue_to_api(snapshot)),
        }))
    }

    async fn note_input(&self, _: Request<NoteInputRequest>) -> Result<Response<()>, Status> {
        self.talk.user_input(SystemTime::now());
        Ok(Response::new(()))
    }

    async fn open_terminal(
        &self,
        request: Request<OpenTerminalRequest>,
    ) -> Result<Response<OpenTerminalResponse>, Status> {
        let OpenTerminalRequest {
            on,
            worktree,
            placement,
            beside_terminal,
            opens,
            name,
            ask,
        } = request.into_inner();
        if let Some(mut daemon) = self.bridged_unsent(on).await? {
            return daemon
                .open_terminal(OpenTerminalRequest {
                    on: None,
                    worktree,
                    placement,
                    beside_terminal,
                    opens,
                    name,
                    ask,
                })
                .await;
        }
        let worktree = layouts::id("worktree", worktree)
            .map(WorktreeId::new)
            .map_err(InvalidRequest::new)?;
        let beside = beside_terminal
            .as_ref()
            .map(TerminalKey::of)
            .transpose()
            .map_err(|why| InvalidRequest::new(format!("beside_terminal: {why}")))?;
        let placement = match api::open_terminal_request::Placement::try_from(placement) {
            Ok(api::open_terminal_request::Placement::Tab) if beside.is_none() => {
                layouts::TerminalPlacement::Tab
            }
            Ok(api::open_terminal_request::Placement::Tab) => {
                return Err(InvalidRequest::new("a tab takes no split target").into());
            }
            Ok(api::open_terminal_request::Placement::SplitRight) => {
                layouts::TerminalPlacement::Split {
                    beside,
                    towards: lune_domain::projects::layout::Towards::Right,
                }
            }
            Ok(api::open_terminal_request::Placement::SplitDown) => {
                layouts::TerminalPlacement::Split {
                    beside,
                    towards: lune_domain::projects::layout::Towards::Down,
                }
            }
            Ok(api::open_terminal_request::Placement::Unspecified) | Err(_) => {
                return Err(InvalidRequest::new(
                    "placement: must be TAB, SPLIT_RIGHT, or SPLIT_DOWN",
                )
                .into());
            }
        };
        let opens = match opens {
            None => Opens::Shell,
            some @ Some(_) => {
                Opens::of_api(some).map_err(|why| InvalidRequest::new(format!("opens: {why}")))?
            }
        };
        let name = name
            .map(|raw| Name::parse(&raw).map_err(|why| InvalidRequest::new(format!("name: {why}"))))
            .transpose()?;
        let ask = ask
            .map(|ask| -> Result<layouts::AskOpen, DaemonError> {
                if !matches!(placement, layouts::TerminalPlacement::Tab) {
                    return Err(InvalidRequest::new(
                        "ask: an ask view opens in a background tab, not a split",
                    )
                    .into());
                }
                if ask.why.len() > lune_domain::projects::ASK_WHY_RAW_BYTES_MAX {
                    return Err(InvalidRequest::new(format!(
                        "ask.why: exceeds {} bytes",
                        lune_domain::projects::ASK_WHY_RAW_BYTES_MAX
                    ))
                    .into());
                }
                let caller = ask
                    .caller
                    .as_ref()
                    .map(TerminalKey::of)
                    .transpose()
                    .map_err(|why| InvalidRequest::new(format!("ask.caller: {why}")))?;
                Ok(layouts::AskOpen {
                    caller,
                    why: ask.why,
                    keep: ask.keep,
                })
            })
            .transpose()?;
        let layouts = self.layouts.clone();
        let opened = blocking(move || -> Result<_, DaemonError> {
            let opened = ask_layouts(&layouts, |answer| layouts::Command::OpenTerminal {
                worktree,
                placement,
                opens,
                name,
                ask,
                answer,
            })?;
            opened.map_err(|why| PreconditionFailed::new(why).into())
        })
        .await??;
        Ok(Response::new(OpenTerminalResponse {
            view: opened.view.get(),
            terminal: Some(opened.key.into()),
        }))
    }

    async fn update_ask_view(
        &self,
        request: Request<UpdateAskViewRequest>,
    ) -> Result<Response<UpdateAskViewResponse>, Status> {
        let UpdateAskViewRequest {
            on,
            terminal,
            action,
        } = request.into_inner();
        if let Some(mut daemon) = self.bridged_unsent(on).await? {
            return daemon
                .update_ask_view(UpdateAskViewRequest {
                    on: None,
                    terminal,
                    action,
                })
                .await;
        }
        let (key, _) = terminal_named(terminal)?;
        let action = match action {
            Some(api::update_ask_view_request::Action::StartTurn(start)) => {
                if let Some(why) = &start.why
                    && why.len() > lune_domain::projects::ASK_WHY_RAW_BYTES_MAX
                {
                    return Err(InvalidRequest::new(format!(
                        "action.start_turn.why: exceeds {} bytes",
                        lune_domain::projects::ASK_WHY_RAW_BYTES_MAX
                    ))
                    .into());
                }
                layouts::AskAction::StartTurn {
                    keep: start.keep,
                    why: start.why,
                }
            }
            Some(api::update_ask_view_request::Action::PromptSent(())) => {
                layouts::AskAction::PromptSent
            }
            Some(api::update_ask_view_request::Action::FinishTurn(finish)) => {
                let outcome = lune_domain::projects::AskOutcome::of_api(finish.outcome)
                    .map_err(InvalidRequest::new)?;
                layouts::AskAction::FinishTurn(outcome)
            }
            Some(api::update_ask_view_request::Action::Close(())) => layouts::AskAction::Close,
            None => return Err(InvalidRequest::new("action: missing ask action").into()),
        };
        let layouts = self.layouts.clone();
        let updated = blocking(move || -> Result<_, DaemonError> {
            let updated = ask_layouts(&layouts, |answer| layouts::Command::UpdateAskView {
                key,
                action,
                answer,
            })?;
            updated.map_err(|why| PreconditionFailed::new(why).into())
        })
        .await??;
        let (ask, closed, close_in_secs) = match updated {
            layouts::AskUpdated::NotAnAsk => (None, false, None),
            layouts::AskUpdated::Closed => (None, true, None),
            layouts::AskUpdated::Closing { ask, close_in_secs } => {
                (Some(ask.to_api()), false, Some(close_in_secs))
            }
            layouts::AskUpdated::Updated(ask) => (Some(ask.to_api()), false, None),
        };
        Ok(Response::new(UpdateAskViewResponse {
            ask,
            closed,
            close_in_secs,
        }))
    }

    async fn focus_view(&self, request: Request<FocusViewRequest>) -> Result<Response<()>, Status> {
        let FocusViewRequest { on, terminal } = request.into_inner();
        if let Some(mut daemon) = self.bridged_unsent(on).await? {
            return daemon
                .focus_view(FocusViewRequest { on: None, terminal })
                .await;
        }
        let (key, _) = terminal_named(terminal)?;
        let layouts = self.layouts.clone();
        blocking(move || -> Result<_, DaemonError> {
            let focused = ask_layouts(&layouts, |answer| layouts::Command::FocusTerminal {
                key,
                answer,
            })?;
            focused.map_err(|why| PreconditionFailed::new(why).into())
        })
        .await??;
        Ok(Response::new(()))
    }

    async fn send_input(&self, request: Request<SendInputRequest>) -> Result<Response<()>, Status> {
        let SendInputRequest {
            on,
            terminal,
            pressed,
        } = request.into_inner();
        if let Some(mut daemon) = self.bridged_unsent(on).await? {
            return daemon
                .send_input(SendInputRequest {
                    on: None,
                    terminal,
                    pressed,
                })
                .await;
        }
        let (key, _) = terminal_named(terminal)?;
        let input = answers::SendInput::parse(pressed).map_err(InvalidRequest::new)?;
        let layouts = self.layouts.clone();
        blocking(move || -> Result<(), DaemonError> {
            input.send(key)?;
            if layouts
                .send(layouts::Command::NoteUserInput { key })
                .is_err()
            {
                log::say("luned: layouts stopped before noting user input on terminal");
            }
            Ok(())
        })
        .await??;
        Ok(Response::new(()))
    }

    async fn dump_terminal(
        &self,
        request: Request<DumpTerminalRequest>,
    ) -> Result<Response<DumpTerminalResponse>, Status> {
        let DumpTerminalRequest {
            on,
            terminal,
            dumped,
        } = request.into_inner();
        if let Some(mut daemon) = self.bridged(on).await? {
            return daemon
                .dump_terminal(DumpTerminalRequest {
                    on: None,
                    terminal,
                    dumped,
                })
                .await;
        }
        let (key, _) = terminal_named(terminal)?;
        let dumped = match crate::mux::own::api::Dumped::try_from(dumped) {
            Ok(crate::mux::own::api::Dumped::Screen) => crate::mux::own::api::Dumped::Screen,
            Ok(crate::mux::own::api::Dumped::Text) => crate::mux::own::api::Dumped::Text,
            Ok(crate::mux::own::api::Dumped::Unspecified) | Err(_) => {
                return Err(
                    InvalidRequest::new("dumped: must be DUMPED_SCREEN or DUMPED_TEXT").into(),
                );
            }
        };
        let response = blocking(move || answers::dump_terminal(key, dumped)).await??;
        Ok(Response::new(DumpTerminalResponse {
            text: response.text,
            size: response.size,
        }))
    }

    async fn read_review_findings(
        &self,
        request: Request<api::ReadReviewFindingsRequest>,
    ) -> Result<Response<api::ReadReviewFindingsResponse>, Status> {
        let parsed = crate::review_findings::parse_read_request(request.into_inner())
            .map_err(InvalidRequest::new)?;
        if let Some(mut daemon) = self.bridged(parsed.on).await? {
            return daemon
                .read_review_findings(crate::review_findings::read_request(
                    None,
                    &parsed.pr,
                    &parsed.target,
                ))
                .await;
        }
        let response = blocking(move || -> Result<_, PreconditionFailed> {
            let state_dir =
                state::folder().map_err(|unset| PreconditionFailed::new(unset.to_string()))?;
            Ok(crate::review_findings::execute_read(
                &state_dir,
                &parsed.pr,
                &parsed.target,
            ))
        })
        .await??;
        Ok(Response::new(response))
    }

    async fn update_review_findings(
        &self,
        request: Request<api::UpdateReviewFindingsRequest>,
    ) -> Result<Response<api::UpdateReviewFindingsResponse>, Status> {
        let parsed = crate::review_findings::parse_update_request(request.into_inner())
            .map_err(InvalidRequest::new)?;
        if let Some(mut daemon) = self.bridged(parsed.on).await? {
            return daemon
                .update_review_findings(crate::review_findings::update_request(
                    None,
                    &parsed.pr,
                    &parsed.head_sha,
                    parsed.expected_revision,
                    &parsed.op,
                ))
                .await;
        }
        let response = blocking(move || -> Result<_, PreconditionFailed> {
            let state_dir =
                state::folder().map_err(|unset| PreconditionFailed::new(unset.to_string()))?;
            crate::review_findings::execute_update(
                &state_dir,
                &parsed.pr,
                &parsed.head_sha,
                parsed.expected_revision,
                &parsed.op,
            )
            .map_err(PreconditionFailed::new)
        })
        .await??;
        Ok(Response::new(response))
    }

    async fn record_review_finding_issue(
        &self,
        request: Request<api::RecordReviewFindingIssueRequest>,
    ) -> Result<Response<api::RecordReviewFindingIssueResponse>, Status> {
        let parsed = crate::review_findings::parse_record_issue_request(request.into_inner())
            .map_err(InvalidRequest::new)?;
        if let Some(mut daemon) = self.bridged(parsed.on).await? {
            return daemon
                .record_review_finding_issue(crate::review_findings::record_issue_request(
                    None,
                    &parsed.pr,
                    &parsed.head_sha,
                    &parsed.finding_id,
                    &parsed.issue_url,
                ))
                .await;
        }
        let response = blocking(move || -> Result<_, PreconditionFailed> {
            let state_dir =
                state::folder().map_err(|unset| PreconditionFailed::new(unset.to_string()))?;
            crate::review_findings::execute_record_issue(
                &state_dir,
                &parsed.pr,
                &parsed.head_sha,
                &parsed.finding_id,
                parsed.issue_url,
            )
            .map_err(PreconditionFailed::new)
        })
        .await??;
        Ok(Response::new(response))
    }

    async fn list_saved_reviews(
        &self,
        request: Request<api::ListSavedReviewsRequest>,
    ) -> Result<Response<api::ListSavedReviewsResponse>, Status> {
        let api::ListSavedReviewsRequest { on } = request.into_inner();
        if let Some(mut daemon) = self.bridged(on).await? {
            return daemon
                .list_saved_reviews(crate::review_findings::list_request(None))
                .await;
        }
        let response = blocking(move || -> Result<_, PreconditionFailed> {
            let state_dir =
                state::folder().map_err(|unset| PreconditionFailed::new(unset.to_string()))?;
            crate::review_findings::execute_list(&state_dir).map_err(PreconditionFailed::new)
        })
        .await??;
        Ok(Response::new(response))
    }

    async fn create_automation(
        &self,
        request: Request<api::CreateAutomationRequest>,
    ) -> Result<Response<api::CreateAutomationResponse>, Status> {
        let req = request.into_inner();
        let parsed_schedule = crate::automations::schedule::Schedule::of_api(req.schedule.clone())
            .map_err(InvalidRequest::new)?;
        let parsed_session_mode = crate::automations::store::SessionMode::of_api(req.session_mode)
            .map_err(InvalidRequest::new)?;
        let parsed_harness = req
            .harness
            .map(|harness| Harness::said(Some(harness)))
            .transpose()
            .map_err(InvalidRequest::new)?;
        let parsed_launch = LaunchOptions::of_api(req.launch_options.clone())
            .map_err(|why| InvalidRequest::new(format!("launch_options: {why}")))?;
        parsed_launch
            .validate(parsed_harness.unwrap_or(Harness::ClaudeCode))
            .map_err(|why| InvalidRequest::new(format!("launch_options: {why}")))?;
        if let Some(mut daemon) = self.bridged_unsent(req.on.clone()).await? {
            let mut forwarded = req;
            forwarded.on = None;
            return daemon.create_automation(forwarded).await;
        }
        let project = self.automation_project(req.project).await?;
        let spec = crate::automations::CreateSpec {
            name: req.name,
            project,
            prompt: req.prompt,
            schedule: parsed_schedule,
            timezone: req.timezone,
            precheck: req.precheck,
            precheck_timeout_secs: req.precheck_timeout_secs,
            session_mode: parsed_session_mode,
            missed_run_grace_minutes: req.missed_run_grace_minutes,
            paused: req.paused,
            quiet: req.quiet,
            harness: parsed_harness,
            launch_options: parsed_launch,
            extra_agent_args: req.extra_agent_args,
        };
        self.ask_automations(move |answer| crate::automations::Command::Create {
            spec: Box::new(spec),
            answer,
        })
        .await
    }

    async fn list_automations(
        &self,
        request: Request<api::ListAutomationsRequest>,
    ) -> Result<Response<api::ListAutomationsResponse>, Status> {
        let api::ListAutomationsRequest { on } = request.into_inner();
        if let Some(mut daemon) = self.bridged(on).await? {
            return daemon
                .list_automations(api::ListAutomationsRequest { on: None })
                .await;
        }
        self.ask_automations(|answer| crate::automations::Command::List { answer })
            .await
    }

    async fn show_automation(
        &self,
        request: Request<api::ShowAutomationRequest>,
    ) -> Result<Response<api::ShowAutomationResponse>, Status> {
        let api::ShowAutomationRequest { on, target } = request.into_inner();
        if let Some(mut daemon) = self.bridged(on).await? {
            return daemon
                .show_automation(api::ShowAutomationRequest { on: None, target })
                .await;
        }
        self.ask_automations(move |answer| crate::automations::Command::Show { target, answer })
            .await
    }

    async fn update_automation(
        &self,
        request: Request<api::UpdateAutomationRequest>,
    ) -> Result<Response<api::UpdateAutomationResponse>, Status> {
        let req = request.into_inner();
        let parsed_schedule = req
            .schedule
            .as_ref()
            .map(|schedule| crate::automations::schedule::Schedule::of_api(Some(schedule.clone())))
            .transpose()
            .map_err(InvalidRequest::new)?;
        let parsed_session_mode = req
            .session_mode
            .map(crate::automations::store::SessionMode::of_api)
            .transpose()
            .map_err(InvalidRequest::new)?;
        let parsed_harness = req
            .harness
            .map(|harness| Harness::said(Some(harness)))
            .transpose()
            .map_err(InvalidRequest::new)?;
        let LaunchOptions {
            model,
            effort,
            permission_mode,
        } = LaunchOptions::of_api(req.launch_options.clone())
            .map_err(|why| InvalidRequest::new(format!("launch_options: {why}")))?;
        let model_patch = field_patch("model", model, req.clear_model)?;
        let effort_patch = field_patch("effort", effort, req.clear_effort)?;
        let permission_mode_patch = field_patch(
            "permission_mode",
            permission_mode,
            req.clear_permission_mode,
        )?;
        let precheck_patch = field_patch("precheck", req.precheck.clone(), req.clear_precheck)?;
        let harness_patch = field_patch("harness", parsed_harness, req.clear_harness)?;
        let extra_agent_args_patch = if req.replace_extra_agent_args {
            Some(req.extra_agent_args.clone())
        } else if !req.extra_agent_args.is_empty() {
            return Err(InvalidRequest::new(
                "extra_agent_args requires replace_extra_agent_args to be true",
            )
            .into());
        } else {
            None
        };
        if let Some(mut daemon) = self.bridged_unsent(req.on.clone()).await? {
            let mut forwarded = req;
            forwarded.on = None;
            return daemon.update_automation(forwarded).await;
        }
        let project = match req.project {
            Some(asked) => Some(self.automation_project(asked).await?),
            None => None,
        };
        let spec = crate::automations::UpdateSpec {
            target: req.target,
            name: req.name,
            project,
            prompt: req.prompt,
            schedule: parsed_schedule,
            timezone: req.timezone,
            precheck: precheck_patch,
            precheck_timeout_secs: req.precheck_timeout_secs,
            session_mode: parsed_session_mode,
            missed_run_grace_minutes: req.missed_run_grace_minutes,
            paused: req.paused,
            quiet: req.quiet,
            harness: harness_patch,
            model: model_patch,
            effort: effort_patch,
            permission_mode: permission_mode_patch,
            extra_agent_args: extra_agent_args_patch,
        };
        self.ask_automations(move |answer| crate::automations::Command::Update {
            spec: Box::new(spec),
            answer,
        })
        .await
    }

    async fn remove_automation(
        &self,
        request: Request<api::RemoveAutomationRequest>,
    ) -> Result<Response<api::RemoveAutomationResponse>, Status> {
        let api::RemoveAutomationRequest { on, target } = request.into_inner();
        if let Some(mut daemon) = self.bridged_unsent(on).await? {
            return daemon
                .remove_automation(api::RemoveAutomationRequest { on: None, target })
                .await;
        }
        self.ask_automations(move |answer| crate::automations::Command::Remove { target, answer })
            .await
    }

    async fn run_automation_now(
        &self,
        request: Request<api::RunAutomationNowRequest>,
    ) -> Result<Response<api::RunAutomationNowResponse>, Status> {
        let api::RunAutomationNowRequest { on, target } = request.into_inner();
        if let Some(mut daemon) = self.bridged_unsent(on).await? {
            return daemon
                .run_automation_now(api::RunAutomationNowRequest { on: None, target })
                .await;
        }
        self.ask_automations(move |answer| crate::automations::Command::RunNow { target, answer })
            .await
    }

    async fn list_automation_runs(
        &self,
        request: Request<api::ListAutomationRunsRequest>,
    ) -> Result<Response<api::ListAutomationRunsResponse>, Status> {
        let api::ListAutomationRunsRequest { on, target, limit } = request.into_inner();
        if let Some(mut daemon) = self.bridged(on).await? {
            return daemon
                .list_automation_runs(api::ListAutomationRunsRequest {
                    on: None,
                    target,
                    limit,
                })
                .await;
        }
        self.ask_automations(move |answer| crate::automations::Command::ListRuns {
            target,
            limit,
            answer,
        })
        .await
    }

    async fn show_automation_run(
        &self,
        request: Request<api::ShowAutomationRunRequest>,
    ) -> Result<Response<api::ShowAutomationRunResponse>, Status> {
        let api::ShowAutomationRunRequest { on, run_id } = request.into_inner();
        let run_id = crate::automations::RunId::parse(&run_id).map_err(InvalidRequest::new)?;
        if let Some(mut daemon) = self.bridged(on).await? {
            return daemon
                .show_automation_run(api::ShowAutomationRunRequest {
                    on: None,
                    run_id: run_id.as_str().to_owned(),
                })
                .await;
        }
        self.ask_automations(move |answer| crate::automations::Command::ShowRun { run_id, answer })
            .await
    }

    type KeepImageStream = Counted<Result<KeepImageResponse, Status>>;

    type ShowStream = Counted<Result<ShowResponse, Status>>;

    async fn show(
        &self,
        request: Request<Streaming<ShowRequest>>,
    ) -> Result<Response<Self::ShowStream>, Status> {
        use crate::api::show_request::{Event, Hello};
        let mut heard = request.into_inner();
        let Some(ShowRequest {
            event: Some(Event::Hello(hello)),
            asked,
        }) = heard.message().await?
        else {
            return Err(InvalidRequest::new("the first word is no hello").into());
        };
        let Hello {
            worktree,
            size,
            runs_in,
            again,
            on,
            machine,
        } = hello;
        if on.is_some() && runs_in.is_some() {
            return Err(InvalidRequest::new(RUNS_IN_ON).into());
        }
        if let Some((mut daemon, permit)) = self.bridged_held(on).await? {
            let hello = Hello {
                worktree,
                size,
                runs_in: None,
                again,
                on: None,
                machine: Some(machine.unwrap_or_else(|| MachineId::told(self.machine))),
            };
            let first = ShowRequest {
                event: Some(Event::Hello(hello)),
                asked,
            };
            let rest = heard.map_while(Result::ok);
            let answer = daemon.show(tokio_stream::once(first).chain(rest)).await?;
            let held = Held {
                stream: answer.into_inner(),
                _permit: permit,
            };
            return Ok(Response::new(self.counted(held)));
        }
        let client_machine = match machine {
            None => self.machine,
            Some(id) => MachineId::of(id),
        };
        let asked_number = crate::AskNumber::of(asked);
        let worktree = layouts::id("worktree", worktree)
            .map(WorktreeId::new)
            .map_err(InvalidRequest::new)?;
        let size = layouts::size_of(size).map_err(InvalidRequest::new)?;
        let runs_in = runs_in
            .as_ref()
            .map(TerminalKey::of)
            .transpose()
            .map_err(|why| InvalidRequest::field(RequestField::RunsIn, why))?;
        let (out, answers) = tokio::sync::mpsc::channel(layouts::ANSWERS_MAX);
        let layouts = self.layouts.clone();
        let client = blocking(move || -> Result<_, DaemonError> {
            let client = ask_layouts(&layouts, |answer| layouts::Command::Came {
                worktree,
                size,
                runs_in,
                machine: client_machine,
                again,
                asked_number,
                out,
                answer,
            })?;
            Ok(client?)
        })
        .await??;
        let layouts = self.layouts.clone();
        const { assert!(layouts::ANSWERS_MAX > 0) };
        tokio::spawn(async move {
            let leave = |layouts: SyncSender<layouts::Command>| async move {
                let left = move || layouts.send(layouts::Command::Left(client));
                match task::spawn_blocking(left).await {
                    Ok(Ok(()) | Err(_)) => {}
                    Err(error) => {
                        if !error.is_cancelled() {
                            log::say(&format!("show leave notification failed: {error}"));
                        }
                    }
                }
            };
            let _endless: Infallible = loop {
                let (asked_number, asked) = match heard.message().await {
                    Ok(Some(ShowRequest {
                        event: Some(event),
                        asked,
                    })) => (crate::AskNumber::of(asked), layouts::Asked::of_api(event)),
                    Ok(Some(ShowRequest { event: None, asked })) => (
                        crate::AskNumber::of(asked),
                        Err("a word says nothing".to_owned()),
                    ),
                    Ok(None) => {
                        leave(layouts).await;
                        return;
                    }
                    Err(error) => {
                        if error.code() != Code::Cancelled {
                            log::say(&format!("show stream ended with error: {error}"));
                        }
                        leave(layouts).await;
                        return;
                    }
                };
                let told_layouts = layouts.clone();
                let told = task::spawn_blocking(move || {
                    told_layouts
                        .send(layouts::Command::Asked {
                            client,
                            asked_number,
                            asked,
                        })
                        .is_ok()
                });
                match told.await {
                    Ok(true) => {}
                    Ok(false) => return,
                    Err(error) => {
                        if !error.is_cancelled() {
                            log::say(&format!("show command forwarding failed: {error}"));
                        }
                        leave(layouts).await;
                        return;
                    }
                }
            };
        });
        let answers = ReceiverStream::new(answers).map(|word| word.map_err(Status::from));
        Ok(Response::new(self.counted(answers)))
    }

    type FramesStream = Counted<Result<ToViewer, Status>>;

    async fn frames(
        &self,
        request: Request<Streaming<FramesRequest>>,
    ) -> Result<Response<Self::FramesStream>, Status> {
        self.frames_served(
            request,
            FramesPolicy {
                said: |_| Ok(()),
                copies: Copies::Forward,
            },
        )
        .await
    }

    type HoldSizeStream = Counted<Result<HoldSizeResponse, Status>>;

    async fn hold_size(
        &self,
        request: Request<Streaming<HoldSizeRequest>>,
    ) -> Result<Response<Self::HoldSizeStream>, Status> {
        use crate::api::hold_size_request::{Event, Hello};
        let mut heard = request.into_inner();
        let Some(HoldSizeRequest {
            event: Some(Event::Hello(hello)),
        }) = heard.message().await?
        else {
            return Err(InvalidRequest::new("the first word is no hello").into());
        };
        let Hello { on, terminal, size } = hello;
        if let Some((mut daemon, permit)) = self.bridged_held(on).await? {
            let hello = Hello {
                on: None,
                terminal,
                size,
            };
            let first = HoldSizeRequest {
                event: Some(Event::Hello(hello)),
            };
            let rest = heard.map_while(Result::ok);
            let answer = daemon
                .hold_size(tokio_stream::once(first).chain(rest))
                .await?;
            let held = Held {
                stream: answer.into_inner(),
                _permit: permit,
            };
            return Ok(Response::new(self.counted(held)));
        }
        let terminal = terminal
            .as_ref()
            .ok_or_else(|| InvalidRequest::new("it names no terminal"))?;
        let terminal = TerminalKey::of(terminal)
            .map_err(|why| InvalidRequest::field(RequestField::Terminal, why))?;
        let size = layouts::size_of(size).map_err(InvalidRequest::new)?;
        let (out, answers) = tokio::sync::mpsc::channel(layouts::HOLD_ANSWERS_MAX);
        let (answer_tx, answer_rx) = oneshot::channel();
        let layouts = self.layouts.clone();
        let sent = blocking(move || {
            layouts
                .send(layouts::Command::HoldSize {
                    terminal,
                    size,
                    out,
                    answer: answer_tx,
                })
                .is_ok()
        })
        .await?;
        if !sent {
            return Err(layouts::Stopped.into());
        }
        let holder = answer_rx.await.map_err(|_| layouts::Stopped)??;
        let layouts = self.layouts.clone();
        let (stop, mut stopped) = oneshot::channel::<()>();
        tokio::spawn(async move {
            let mut error = None;
            loop {
                let message = tokio::select! {
                    biased;
                    _ = &mut stopped => break,
                    message = heard.message() => message,
                };
                let size = match message {
                    Ok(Some(HoldSizeRequest {
                        event: Some(Event::Size(size)),
                    })) => match layouts::size_of(Some(size)) {
                        Ok(size) => size,
                        Err(why) => {
                            error = Some(layouts::HoldEnded::InvalidRequest(why));
                            break;
                        }
                    },
                    Ok(Some(HoldSizeRequest {
                        event: Some(Event::Hello(_)),
                    })) => {
                        error = Some(layouts::HoldEnded::InvalidRequest(
                            "a hello comes only first".to_owned(),
                        ));
                        break;
                    }
                    Ok(Some(HoldSizeRequest { event: None })) => {
                        error = Some(layouts::HoldEnded::InvalidRequest(
                            "a word says nothing".to_owned(),
                        ));
                        break;
                    }
                    Ok(None) | Err(_) => break,
                };
                let layouts = layouts.clone();
                let told = task::spawn_blocking(move || {
                    layouts
                        .send(layouts::Command::ResizeHold { holder, size })
                        .is_ok()
                });
                match told.await {
                    Ok(true) => {}
                    Ok(false) => return,
                    Err(join) => {
                        log::say(&format!(
                            "resizing a terminal size hold did not finish: {join}"
                        ));
                        return;
                    }
                }
            }
            let release = move || layouts.send(layouts::Command::ReleaseHold { holder, error });
            match task::spawn_blocking(release).await {
                Ok(Ok(()) | Err(_)) => {}
                Err(join) => log::say(&format!(
                    "releasing a terminal size hold did not finish: {join}"
                )),
            }
        });
        let answers = ReceiverStream::new(answers).map(|word| word.map_err(Status::from));
        let stream = StopOnDrop {
            stream: answers,
            _stop: stop,
        };
        Ok(Response::new(self.counted(stream)))
    }

    async fn change_projects(
        &self,
        request: Request<ChangeProjectsRequest>,
    ) -> Result<Response<ChangeProjectsResponse>, Status> {
        let ChangeProjectsRequest { on, change } = request.into_inner();
        if let Some(mut daemon) = self.bridged_unsent(on).await? {
            return daemon
                .change_projects(ChangeProjectsRequest { on: None, change })
                .await;
        }
        let change = change.ok_or_else(|| InvalidRequest::new("it says nothing to change"))?;
        let layouts = self.layouts.clone();
        let changed = blocking(move || change_answered(&layouts, change)).await??;
        Ok(Response::new(changed))
    }

    type MakeWorktreeStream = Counted<Result<MakeWorktreeResponse, Status>>;

    async fn make_worktree(
        &self,
        request: Request<MakeWorktreeRequest>,
    ) -> Result<Response<Self::MakeWorktreeStream>, Status> {
        let MakeWorktreeRequest {
            on,
            project,
            branch,
            opens,
            folder,
        } = request.into_inner();
        let target = match (project, folder) {
            (0, Some(folder)) => {
                let folder = AskedFolder::parse(&folder)
                    .map_err(|why| InvalidRequest::new(format!("folder: {why}")))?;
                MakeTarget::Folder(folder)
            }
            (_, Some(_)) => {
                return Err(
                    InvalidRequest::new("target: it names both a project and a folder").into(),
                );
            }
            (project, None) => {
                let project = ProjectId::of(project)
                    .ok_or_else(|| InvalidRequest::zero_id(IdField::Project))?;
                MakeTarget::Project(project)
            }
        };
        let branch = asked_branch(&branch)?;
        if let Some(mut daemon) = self.bridged_unsent(on).await? {
            let (project, folder) = target.to_api();
            let asked = MakeWorktreeRequest {
                on: None,
                project,
                branch: branch.as_str().to_owned(),
                opens,
                folder,
            };
            let answer = daemon.make_worktree(asked).await?.into_inner();
            return Ok(Response::new(self.counted(answer)));
        }
        let opens = opens_here(opens_first(opens)?)?;
        let agent_asked = matches!(opens, Opens::Agent(_));
        let layouts = self.layouts.clone();
        let answer = late(move || -> Result<_, DaemonError> {
            let (root, finish) = match target {
                MakeTarget::Project(project) => match rooted(&layouts, project)? {
                    Root::Clone(root) | Root::Git(root) => (root, MakeFinish::AddWorktree(project)),
                    Root::Folder { name, .. } => {
                        let one = folder_has_one_worktree(name.as_str());
                        return Err(PreconditionFailed::new(one).into());
                    }
                },
                MakeTarget::Folder(asked) => {
                    let raw = asked.to_string();
                    let spot = projects::spot(&raw).map_err(PreconditionFailed::new)?;
                    if !spot.is_clone() {
                        let name = ProjectName::of_folder(spot.dir())
                            .map_or_else(|_| raw, |name| name.to_string());
                        return Err(PreconditionFailed::new(folder_has_one_worktree(&name)).into());
                    }
                    let root = spot.dir().clone();
                    let _ = clone_target(&layouts, root.clone())?;
                    (root, MakeFinish::Join)
                }
            };
            let folder =
                links::worktree(&root, &Of::Branch(branch.clone())).map_err(Unready::for_branch)?;
            let opens = Some(opens.to_api());
            let change = match finish {
                MakeFinish::AddWorktree(project) => {
                    change_projects_request::Change::AddWorktree(AddWorktree {
                        project: project.get(),
                        folder: folder.to_string(),
                        name: None,
                        opens,
                    })
                }
                MakeFinish::Join => change_projects_request::Change::Join(Join {
                    prepare_ship: false,
                    folder: folder.to_string(),
                    opens,
                }),
            };
            let Changed { outcome, .. } =
                change_made(&layouts, change).map_err(|error| WorktreeUnopened {
                    folder,
                    branch,
                    error,
                })?;
            let landed = match outcome {
                Outcome::Worktree { worktree, .. } if agent_asked => {
                    Landed::Started(worktree.get())
                }
                Outcome::Worktree { worktree, .. } => Landed::Made(worktree.get()),
                Outcome::Found { worktree, .. } => Landed::Found(worktree.get()),
                outcome => unreachable!("an added worktree is made or found, not {outcome:?}"),
            };
            Ok(MakeWorktreeResponse {
                landed: Some(landed),
            })
        });
        Ok(Response::new(self.counted(answer)))
    }

    type ListWorkStream = Counted<Result<ListWorkResponse, Status>>;

    async fn list_work(
        &self,
        request: Request<ListWorkRequest>,
    ) -> Result<Response<Self::ListWorkStream>, Status> {
        let ListWorkRequest { on, project } = request.into_inner();
        let project =
            ProjectId::of(project).ok_or_else(|| InvalidRequest::zero_id(IdField::Project))?;
        if let Some(mut daemon) = self.bridged(on).await? {
            let asked = ListWorkRequest {
                on: None,
                project: project.get(),
            };
            let answer = daemon.list_work(asked).await?.into_inner();
            return Ok(Response::new(self.counted(answer)));
        }
        let (layouts, listings) = (self.layouts.clone(), Arc::clone(&self.listings));
        let answer = late(move || -> Result<_, DaemonError> {
            let root = rooted(&layouts, project)?;
            let listed = listings.list(root.dir()).map_err(PreconditionFailed::new)?;
            Ok(listed.answer())
        });
        Ok(Response::new(self.counted(answer)))
    }

    type ReadDiffStream = Counted<Result<ReadDiffResponse, Status>>;

    async fn read_diff(
        &self,
        request: Request<ReadDiffRequest>,
    ) -> Result<Response<Self::ReadDiffStream>, Status> {
        let ReadDiffRequest { on, worktree } = request.into_inner();
        let worktree =
            WorktreeId::of(worktree).ok_or_else(|| InvalidRequest::zero_id(IdField::Worktree))?;
        if let Some(mut daemon) = self.bridged(on).await? {
            let asked = ReadDiffRequest {
                on: None,
                worktree: worktree.get(),
            };
            let answer = daemon.read_diff(asked).await?.into_inner();
            return Ok(Response::new(self.counted(answer)));
        }
        let layouts = self.layouts.clone();
        let answer = late(move || -> Result<_, DaemonError> {
            let Rooted { dir, .. } = worktree_folder(&layouts, worktree)?;
            let out = git::patch(&dir).map_err(PreconditionFailed::new)?;
            Ok(out.into_api())
        });
        Ok(Response::new(self.counted(answer)))
    }

    async fn keep_image(
        &self,
        request: Request<Streaming<KeepImageRequest>>,
    ) -> Result<Response<Self::KeepImageStream>, Status> {
        let mut parts = request.into_inner();
        let Some(KeepImageRequest {
            part: Some(Part::Image(Image { on, size })),
        }) = parts.message().await?
        else {
            return Err(
                InvalidRequest::new("the first part does not say what the image is").into(),
            );
        };
        let size = Size::new(size).map_err(InvalidRequest::new)?;
        if let Some(mut daemon) = self.bridged(on).await? {
            let image = Image {
                on: None,
                size: size.get(),
            };
            let image = KeepImageRequest {
                part: Some(Part::Image(image)),
            };
            let rest = parts.map_while(Result::ok);
            let answer = daemon
                .keep_image(tokio_stream::once(image).chain(rest))
                .await?;
            return Ok(Response::new(self.counted(answer.into_inner())));
        }
        let handle = Handle::current();
        let answer = late(move || {
            let kept = kept_image(&handle, parts, size);
            kept.map(|path| KeepImageResponse { path })
                .map_err(PreconditionFailed::new)
        });
        Ok(Response::new(self.counted(answer)))
    }

    async fn list_resume(
        &self,
        request: Request<ListResumeRequest>,
    ) -> Result<Response<ListResumeResponse>, Status> {
        let ListResumeRequest { on, terminal_id } = request.into_inner();
        let terminal_id = terminal_id
            .map(|id| {
                NonZeroU32::new(id).ok_or_else(|| InvalidRequest::zero_id(IdField::TerminalId))
            })
            .transpose()?;
        if let Some(mut daemon) = self.bridged(on).await? {
            let terminal_id = terminal_id.map(NonZeroU32::get);
            return daemon
                .list_resume(ListResumeRequest {
                    on: None,
                    terminal_id,
                })
                .await;
        }
        let layouts = self.layouts.clone();
        let response = blocking(move || {
            ask_layouts(&layouts, |answer| layouts::Command::ListResume {
                terminal_id,
                answer,
            })
        })
        .await??;
        Ok(Response::new(response))
    }

    async fn reload_resume(
        &self,
        request: Request<ReloadResumeRequest>,
    ) -> Result<Response<ReloadResumeResponse>, Status> {
        let ReloadResumeRequest { on } = request.into_inner();
        if let Some(mut daemon) = self.bridged(on).await? {
            return daemon.reload_resume(ReloadResumeRequest { on: None }).await;
        }
        let layouts = self.layouts.clone();
        let response = blocking(move || {
            ask_layouts(&layouts, |answer| layouts::Command::ReloadResume { answer })
        })
        .await??;
        Ok(Response::new(response))
    }

    async fn start_flow(
        &self,
        request: Request<StartFlowRequest>,
    ) -> Result<Response<FlowStateResponse>, Status> {
        let StartFlowRequest {
            on,
            worktree,
            flow_name,
            mode,
            harness,
            entry,
            review_skills,
        } = request.into_inner();
        let worktree_id = layouts::id("worktree", worktree)
            .map(WorktreeId::new)
            .map_err(InvalidRequest::new)?;
        let parsed_mode =
            lune_domain::flows::FlowMode::of_api(mode).map_err(InvalidRequest::new)?;
        let flow_harness = parse_flow_harness(harness)?;
        let flow_terms::AskedStart {
            prompt,
            effort,
            terms: asked_terms,
        } = flow_terms::asked_start(entry.as_ref())?;
        let parsed_effort = effort
            .map(str::parse::<lune_domain::flows::Effort>)
            .transpose()
            .map_err(InvalidRequest::new)?;
        if let Some(level) = parsed_effort {
            level.validate(flow_harness).map_err(InvalidRequest::new)?;
        }
        let parsed_review_skills = match review_skills.as_ref() {
            Some(selection) => {
                lune_domain::flows::ShipReviewSkills::parse_selection(&selection.skills)
                    .map_err(|why| InvalidRequest::new(format!("review_skills: {why}")))?
            }
            None => lune_domain::flows::ShipReviewSkills::Default,
        };
        if let Some(mut daemon) = self.bridged_unsent(on).await? {
            return daemon
                .start_flow(StartFlowRequest {
                    on: None,
                    worktree,
                    flow_name,
                    mode,
                    harness,
                    entry,
                    review_skills,
                })
                .await;
        }
        let parsed_entry = match prompt {
            Some(prompt) => FlowEntry::Implement {
                prompt: prompt.to_owned(),
                pr: PrOpening::Draft,
            },
            None => FlowEntry::PullRequest,
        };
        self.start_flow_response(move |layouts, flows| {
            let folder = worktree_folder(layouts, worktree_id)?;
            let parsed_entry = match flows::ops::check_start(&folder.dir, parsed_entry) {
                Ok(entry) => entry,
                Err(why) => {
                    let _flows_gone = flows.send(flows::Command::ShipUnstarted {
                        worktree: worktree_id,
                        why: why.clone(),
                    });
                    return Err(PreconditionFailed::new(why).into());
                }
            };
            let terms = flow_terms::Resolver {
                layouts,
                flows,
                worktree: worktree_id,
                folder: &folder,
                own_pr: flow_terms::OwnPr::of_entry(&parsed_entry),
            }
            .terms(asked_terms)?;
            ask_flows(flows, |answer| flows::Command::Start {
                worktree: worktree_id,
                folder,
                flow_name,
                mode: parsed_mode,
                harness: flow_harness,
                entry: parsed_entry,
                review_skills: parsed_review_skills,
                effort: parsed_effort,
                terms,
                answer,
            })
        })
        .await
    }

    async fn start_review_flow(
        &self,
        request: Request<StartReviewFlowRequest>,
    ) -> Result<Response<FlowStateResponse>, Status> {
        let StartReviewFlowRequest {
            on,
            worktree,
            harness,
            pr_url,
            expected_head_sha,
            review_skills,
            since_head_sha,
        } = request.into_inner();
        let worktree_id = layouts::id("worktree", worktree)
            .map(WorktreeId::new)
            .map_err(InvalidRequest::new)?;
        let flow_harness = parse_flow_harness(harness)?;
        let pr = lune_protocol::github::GitHubPullPage::parse(&pr_url)
            .map_err(|why| InvalidRequest::new(format!("pr_url: {why}")))?;
        let expected_head = expected_head_sha
            .as_deref()
            .map(lune_domain::flows::GitOid::parse)
            .transpose()
            .map_err(|why| InvalidRequest::new(format!("expected_head_sha: {why}")))?;
        let since_head = since_head_sha
            .as_deref()
            .map(lune_domain::flows::GitOid::parse)
            .transpose()
            .map_err(|why| InvalidRequest::new(format!("since_head_sha: {why}")))?;
        let parsed_review_skills = review_skills
            .as_ref()
            .map(|selection| lune_domain::flows::ReviewSkills::parse_selection(&selection.skills))
            .transpose()
            .map_err(|why| InvalidRequest::new(format!("review_skills: {why}")))?;
        if let Some(mut daemon) = self.bridged_unsent(on).await? {
            return daemon
                .start_review_flow(StartReviewFlowRequest {
                    on: None,
                    worktree,
                    harness,
                    pr_url,
                    expected_head_sha,
                    review_skills,
                    since_head_sha,
                })
                .await;
        }
        self.start_flow_response(move |layouts, flows| {
            let folder = worktree_folder(layouts, worktree_id)?;
            let base = flows::ops::prepare_review_start(&folder.dir, pr, expected_head.as_ref())
                .map_err(PreconditionFailed::new)?;
            let review = match since_head {
                Some(since) => lune_domain::flows::ReviewContext::follow_up(
                    base.pr().clone(),
                    base.head_sha().clone(),
                    since,
                    base.mode(),
                ),
                None => base,
            };
            ask_flows(flows, |answer| flows::Command::StartReview {
                worktree: worktree_id,
                folder,
                harness: flow_harness,
                review,
                review_skills: parsed_review_skills,
                answer,
            })
        })
        .await
    }

    async fn start_review_fix_flow(
        &self,
        request: Request<StartReviewFixFlowRequest>,
    ) -> Result<Response<FlowStateResponse>, Status> {
        let StartReviewFixFlowRequest {
            on,
            worktree,
            harness,
            pr_url,
            reviewed_head_sha,
            finding_ids,
        } = request.into_inner();
        let worktree_id = layouts::id("worktree", worktree)
            .map(WorktreeId::new)
            .map_err(InvalidRequest::new)?;
        let flow_harness = parse_flow_harness(harness)?;
        let pr = lune_protocol::github::GitHubPullPage::parse(&pr_url)
            .map_err(|why| InvalidRequest::new(format!("pr_url: {why}")))?;
        let reviewed_head = lune_domain::flows::GitOid::parse(&reviewed_head_sha)
            .map_err(|why| InvalidRequest::new(format!("reviewed_head_sha: {why}")))?;
        let parsed_ids: Vec<lune_domain::reviews::FindingId> = finding_ids
            .iter()
            .map(|raw| lune_domain::reviews::FindingId::parse(raw))
            .collect::<Result<_, _>>()
            .map_err(|why| InvalidRequest::new(format!("finding_ids: {why}")))?;
        let fix = lune_domain::flows::ReviewFixContext::new(pr, reviewed_head, parsed_ids)
            .map_err(InvalidRequest::new)?;
        if let Some(mut daemon) = self.bridged_unsent(on).await? {
            return daemon
                .start_review_fix_flow(StartReviewFixFlowRequest {
                    on: None,
                    worktree,
                    harness,
                    pr_url,
                    reviewed_head_sha,
                    finding_ids,
                })
                .await;
        }
        self.start_flow_response(move |layouts, flows| {
            let folder = worktree_folder(layouts, worktree_id)?;
            flows::ops::check_review_fix_worktree(&folder.dir, fix.pr())
                .map_err(PreconditionFailed::new)?;
            ask_flows(flows, |answer| flows::Command::StartReviewFix {
                worktree: worktree_id,
                folder,
                harness: flow_harness,
                fix,
                answer,
            })
        })
        .await
    }

    async fn control_flow(
        &self,
        request: Request<ControlFlowRequest>,
    ) -> Result<Response<FlowStateResponse>, Status> {
        let ControlFlowRequest {
            on,
            worktree,
            control,
            harness,
        } = request.into_inner();
        let worktree_id = layouts::id("worktree", worktree)
            .map(WorktreeId::new)
            .map_err(InvalidRequest::new)?;
        let parsed_control =
            lune_domain::flows::FlowControl::of_api(control).map_err(InvalidRequest::new)?;
        let switch_to = match harness {
            Some(said) => Some(
                Harness::said(Some(said))
                    .and_then(FlowHarness::of)
                    .map_err(InvalidRequest::new)?,
            ),
            None => None,
        };
        if let Some(mut daemon) = self.bridged_unsent(on).await? {
            return daemon
                .control_flow(ControlFlowRequest {
                    on: None,
                    worktree,
                    control,
                    harness,
                })
                .await;
        }
        let layouts = self.layouts.clone();
        let flows = self.flows.clone();
        let updated = blocking(move || -> Result<_, DaemonError> {
            let folder = worktree_folder(&layouts, worktree_id).ok();
            let result = match switch_to {
                Some(to) => {
                    flows::switch(&flows, worktree_id, folder.as_ref(), to, parsed_control)?
                }
                None => flows::control(&flows, worktree_id, folder.as_ref(), parsed_control)?,
            };
            result.map_err(|why| PreconditionFailed::new(why).into())
        })
        .await??;
        Ok(Response::new(FlowStateResponse { flow: updated }))
    }

    async fn set_flow_limits(
        &self,
        request: Request<SetFlowLimitsRequest>,
    ) -> Result<Response<SetFlowLimitsResponse>, Status> {
        let SetFlowLimitsRequest {
            on,
            worktree,
            step_timeout_secs,
            step_idle_secs,
        } = request.into_inner();
        let worktree_id = layouts::id("worktree", worktree)
            .map(WorktreeId::new)
            .map_err(InvalidRequest::new)?;
        let update =
            StepLimitsUpdate::of(step_timeout_secs, step_idle_secs).map_err(InvalidRequest::new)?;
        if let Some(mut daemon) = self.bridged_unsent(on).await? {
            return daemon
                .set_flow_limits(SetFlowLimitsRequest {
                    on: None,
                    worktree,
                    step_timeout_secs,
                    step_idle_secs,
                })
                .await;
        }
        let layouts = self.layouts.clone();
        let flows = self.flows.clone();
        let updated = blocking(move || -> Result<_, DaemonError> {
            let folder = worktree_folder(&layouts, worktree_id)?;
            let result = flows::ask(&flows, |answer| flows::Command::SetLimits {
                worktree: worktree_id,
                folder,
                update,
                answer,
            })?;
            result.map_err(|why| PreconditionFailed::new(why).into())
        })
        .await??;
        Ok(Response::new(SetFlowLimitsResponse {
            flow: Some(updated),
        }))
    }

    async fn set_flow_hold(
        &self,
        request: Request<SetFlowHoldRequest>,
    ) -> Result<Response<SetFlowHoldResponse>, Status> {
        let SetFlowHoldRequest { on, worktree, hold } = request.into_inner();
        let worktree_id = layouts::id("worktree", worktree)
            .map(WorktreeId::new)
            .map_err(InvalidRequest::new)?;
        let asked = flow_terms::asked_hold(hold.as_ref())?;
        if let Some(mut daemon) = self.bridged_unsent(on).await? {
            return daemon
                .set_flow_hold(SetFlowHoldRequest {
                    on: None,
                    worktree,
                    hold,
                })
                .await;
        }
        let layouts = self.layouts.clone();
        let flows = self.flows.clone();
        let updated = blocking(move || -> Result<_, DaemonError> {
            let folder = worktree_folder(&layouts, worktree_id)?;
            let resolver = flow_terms::Resolver {
                layouts: &layouts,
                flows: &flows,
                worktree: worktree_id,
                folder: &folder,
                own_pr: flow_terms::OwnPr::Read,
            };
            let result = match asked {
                flow_terms::AskedHold::Land(hold) => {
                    let hold = resolver.land_hold(hold)?;
                    flows::ask(&flows, |answer| flows::Command::SetHold {
                        worktree: worktree_id,
                        folder: folder.clone(),
                        hold,
                        answer,
                    })?
                }
                flow_terms::AskedHold::Start(after) => {
                    let gate = resolver.start_gate(after)?;
                    flows::ask(&flows, |answer| flows::Command::SetStartAfter {
                        worktree: worktree_id,
                        folder: folder.clone(),
                        gate,
                        answer,
                    })?
                }
            };
            result.map_err(|why| PreconditionFailed::new(why).into())
        })
        .await??;
        Ok(Response::new(SetFlowHoldResponse {
            flow: Some(updated),
        }))
    }

    async fn move_flow(
        &self,
        request: Request<MoveFlowRequest>,
    ) -> Result<Response<MoveFlowResponse>, Status> {
        let MoveFlowRequest { on, worktree, to } = request.into_inner();
        let worktree_id = layouts::id("worktree", worktree)
            .map(WorktreeId::new)
            .map_err(InvalidRequest::new)?;
        let asked = flow_terms::asked_move(to.as_ref())?;
        if let Some(mut daemon) = self.bridged_unsent(on).await? {
            return daemon
                .move_flow(MoveFlowRequest {
                    on: None,
                    worktree,
                    to,
                })
                .await;
        }
        let layouts = self.layouts.clone();
        let flows = self.flows.clone();
        let moved = blocking(move || -> Result<_, DaemonError> {
            let folder = worktree_folder(&layouts, worktree_id)?;
            let result = flows::ask(&flows, |answer| flows::Command::Move {
                worktree: worktree_id,
                folder,
                to: asked,
                answer,
            })?;
            result.map_err(|why| PreconditionFailed::new(why).into())
        })
        .await??;
        Ok(Response::new(MoveFlowResponse { flow: Some(moved) }))
    }

    async fn report_flow_step(
        &self,
        request: Request<ReportFlowStepRequest>,
    ) -> Result<Response<ReportFlowStepResponse>, Status> {
        let ReportFlowStepRequest {
            on,
            worktree,
            reason,
            step_stamp,
        } = request.into_inner();
        let worktree_id = layouts::id("worktree", worktree)
            .map(WorktreeId::new)
            .map_err(InvalidRequest::new)?;
        let parsed_reason = StepSaid::parse(&reason).map_err(InvalidRequest::new)?;
        let parsed_stamp = StepStamp::parse(&step_stamp).map_err(InvalidRequest::new)?;
        if let Some(mut daemon) = self.bridged_unsent(on).await? {
            return daemon
                .report_flow_step(ReportFlowStepRequest {
                    on: None,
                    worktree,
                    reason: parsed_reason.as_str().to_owned(),
                    step_stamp: parsed_stamp.as_str().to_owned(),
                })
                .await;
        }
        let layouts = self.layouts.clone();
        let flows = self.flows.clone();
        let response = blocking(move || -> Result<_, DaemonError> {
            let folder = worktree_folder(&layouts, worktree_id)?;
            let result = flows::ask(&flows, |answer| flows::Command::ReportStep {
                worktree: worktree_id,
                folder,
                reason: parsed_reason,
                step_stamp: parsed_stamp,
                answer,
            })?;
            result.map_err(|why| PreconditionFailed::new(why).into())
        })
        .await??;
        Ok(Response::new(response))
    }

    async fn list_flows(
        &self,
        request: Request<ListFlowsRequest>,
    ) -> Result<Response<ListFlowsResponse>, Status> {
        let ListFlowsRequest { on } = request.into_inner();
        if let Some(mut daemon) = self.bridged(on).await? {
            return daemon.list_flows(ListFlowsRequest { on: None }).await;
        }
        let flows = self.flows.clone();
        let response =
            blocking(move || flows::ask(&flows, |answer| flows::Command::List { answer }))
                .await??;
        Ok(Response::new(response))
    }

    async fn hardware(
        &self,
        request: Request<HardwareRequest>,
    ) -> Result<Response<HardwareResponse>, Status> {
        let HardwareRequest { on } = request.into_inner();
        if let Some(mut daemon) = self.bridged(on).await? {
            return daemon.hardware(HardwareRequest { on: None }).await;
        }
        let mut gauge = Arc::clone(&self.hardware).lock_owned().await;
        let used = blocking(move || gauge.read()).await??;
        Ok(Response::new(used.to_api()))
    }

    async fn builds(
        &self,
        request: Request<BuildsRequest>,
    ) -> Result<Response<BuildsResponse>, Status> {
        let BuildsRequest { on } = request.into_inner();
        if let Some(mut daemon) = self.bridged(on).await? {
            return daemon.builds(BuildsRequest { on: None }).await;
        }
        let builds = blocking(builds::here).await?;
        Ok(Response::new(builds))
    }

    async fn update_mux(
        &self,
        request: Request<UpdateMuxRequest>,
    ) -> Result<Response<UpdateMuxResponse>, Status> {
        let UpdateMuxRequest { on } = request.into_inner();
        if let Some(mut daemon) = self.bridged(on).await? {
            return daemon.update_mux(UpdateMuxRequest { on: None }).await;
        }
        let installed = blocking(|| builds::installed(terminate::Program::Mux))
            .await?
            .ok_or_else(|| {
                Status::failed_precondition(
                    "no lune-mux on luned's PATH says its build, so none is there to update to",
                )
            })?;
        let layouts = self.layouts.clone();
        match blocking(move || {
            layouts::ask(&layouts, |answer| {
                layouts::Command::SnapshotBeforeMuxRestart { answer }
            })
        })
        .await
        {
            Ok(Some(())) => {}
            Ok(None) => log::say("update_mux: layouts did not answer snapshot before mux restart"),
            Err(error) => log::say(&format!(
                "update_mux: snapshot before mux restart did not finish: {}",
                Status::from(error).message()
            )),
        }
        let updated = server::update(&installed.path, installed.build)
            .await
            .map_err(Status::internal)?;
        let did = match updated {
            server::Updated::NoneRan => update_mux_response::Did::NoneRan(()),
            server::Updated::Kept => update_mux_response::Did::Kept(()),
            server::Updated::Stopped { pid, from } => {
                update_mux_response::Did::Stopped(update_mux_response::Stopped {
                    pid: pid.as_raw_pid().cast_unsigned(),
                    from: from.map(|build| build.to_string()),
                })
            }
        };
        Ok(Response::new(UpdateMuxResponse {
            to: installed.build.to_string(),
            did: Some(did),
        }))
    }

    async fn journal(
        &self,
        request: Request<JournalRequest>,
    ) -> Result<Response<JournalResponse>, Status> {
        let request = request.into_inner();
        let asked = journal::Asked::of(&request).map_err(InvalidRequest::new)?;
        if let Some(mut daemon) = self.bridged(request.on).await? {
            return daemon.journal(asked.asked(None)).await;
        }
        let read = blocking(move || journal::read(&asked))
            .await?
            .map_err(PreconditionFailed::new)?;
        Ok(Response::new(read.answer()))
    }

    async fn list_listening_ports(
        &self,
        request: Request<ListListeningPortsRequest>,
    ) -> Result<Response<ListListeningPortsResponse>, Status> {
        let ListListeningPortsRequest { on } = request.into_inner();
        if let Some(mut daemon) = self.bridged(on).await? {
            return daemon
                .list_listening_ports(ListListeningPortsRequest { on: None })
                .await;
        }
        let layouts = self.layouts.clone();
        let (answer_tx, answer_rx) = oneshot::channel();
        let sent = blocking(move || {
            layouts
                .send(layouts::Command::RunningTerminals { answer: answer_tx })
                .is_ok()
        })
        .await?;
        if !sent {
            return Err(layouts::Stopped.into());
        }
        let terminals = answer_rx.await.map_err(|_| layouts::Stopped)?;
        let scanned = blocking(move || ports::scan_terminals(&terminals)).await?;
        let ports = scanned.iter().map(ports::ListeningPort::to_api).collect();
        Ok(Response::new(ListListeningPortsResponse { ports }))
    }

    async fn open_forward(
        &self,
        request: Request<OpenForwardRequest>,
    ) -> Result<Response<OpenForwardResponse>, Status> {
        let spec = OpenSpec::parse_api(&request.into_inner()).map_err(Status::invalid_argument)?;
        let opened = self
            .forwards
            .open(spec)
            .await
            .map_err(|error| match error {
                OpenError::UnknownDestination(_) => Status::failed_precondition(error.to_string()),
                OpenError::TooManyForwards => Status::resource_exhausted(error.to_string()),
                OpenError::BindFailed(why) => Status::failed_precondition(why),
            })?;
        Ok(Response::new(opened.to_api()))
    }

    async fn close_forward(
        &self,
        request: Request<CloseForwardRequest>,
    ) -> Result<Response<CloseForwardResponse>, Status> {
        let target =
            CloseTarget::parse_api(&request.into_inner()).map_err(Status::invalid_argument)?;
        let closed = self.forwards.close(&target);
        Ok(Response::new(CloseForwardResponse { closed }))
    }

    async fn list_forwards(
        &self,
        request: Request<ListForwardsRequest>,
    ) -> Result<Response<ListForwardsResponse>, Status> {
        let destination = request
            .into_inner()
            .destination
            .map(|raw| raw.parse::<Destination>())
            .transpose()
            .map_err(Status::invalid_argument)?;
        let forwards = self
            .forwards
            .list(destination.as_ref())
            .iter()
            .map(forwards::ForwardEntry::to_api)
            .collect();
        Ok(Response::new(ListForwardsResponse { forwards }))
    }

    type TunnelStream = Counted<Result<TunnelFromServer, Status>>;

    async fn tunnel(
        &self,
        request: Request<Streaming<TunnelFromClient>>,
    ) -> Result<Response<Self::TunnelStream>, Status> {
        let stream = forwards::serve_tunnel(request.into_inner());
        Ok(Response::new(self.counted(stream)))
    }
}

fn kept_image(
    handle: &Handle,
    mut parts: Streaming<KeepImageRequest>,
    size: Size,
) -> Result<String, String> {
    const { assert!(!images::PATIENCE.is_zero()) };
    const { assert!(images::PARTS_MAX > 0) };
    let runtime = folder::find().map_err(|unfound| format!("{unfound}, to keep it in"))?;
    let mut keeping = Keeping::new(&runtime, size, SystemTime::now())?;
    let deadline = tokio::time::Instant::now() + images::PATIENCE;
    let minutes = images::PATIENCE.as_secs() / 60;
    let mut next_part = || -> Result<Option<KeepImageRequest>, String> {
        let next =
            handle.block_on(async { tokio::time::timeout_at(deadline, parts.message()).await });
        let next =
            next.map_err(|_| format!("the image had not all come after {minutes} minutes"))?;
        next.map_err(|status| format!("the image did not all come: {}", status.message()))
    };
    for _ in 0..images::PARTS_MAX {
        let Some(part) = next_part()? else {
            return keeping.kept();
        };
        match part {
            KeepImageRequest {
                part: Some(Part::Bytes(bytes)),
            } => {
                keeping = keeping.write(&bytes)?;
            }
            _ => return Err("a part after the first is not the image's bytes".to_owned()),
        }
    }
    match next_part()? {
        None => keeping.kept(),
        Some(_) => Err(format!(
            "the image came in more than {} parts",
            images::PARTS_MAX
        )),
    }
}

fn kept_checks(
    Failing {
        head,
        failed,
        pending,
        passed,
    }: Failing,
) -> KeepChecksResponse {
    let file = |kept: KeptFile| kept.to_api();
    let failed = failed
        .into_iter()
        .map(|checks::Failed { name, link, log }| FailedCheck {
            name,
            link: link.unwrap_or_default(),
            log: Some(match log {
                Log::Kept(kept) => keep_checks_response::failed::Log::Kept(file(kept)),
                Log::Unkept(why) => keep_checks_response::failed::Log::Unkept(why),
                Log::NeverStarted(why) => {
                    keep_checks_response::failed::Log::NeverStarted(why.into())
                }
            }),
        });
    KeepChecksResponse {
        head,
        failed: failed.collect(),
        pending,
        passed,
    }
}

struct Held<S> {
    stream: S,
    _permit: OwnedSemaphorePermit,
}

impl<S: Stream + Unpin> Stream for Held<S> {
    type Item = S::Item;

    fn poll_next(mut self: Pin<&mut Self>, context: &mut Context<'_>) -> Poll<Option<S::Item>> {
        Pin::new(&mut self.stream).poll_next(context)
    }
}

struct StopOnDrop<S> {
    stream: S,
    _stop: oneshot::Sender<()>,
}

impl<S: Stream + Unpin> Stream for StopOnDrop<S> {
    type Item = S::Item;

    fn poll_next(mut self: Pin<&mut Self>, context: &mut Context<'_>) -> Poll<Option<S::Item>> {
        Pin::new(&mut self.stream).poll_next(context)
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum Copies {
    Forward,
    Drop,
}

#[derive(Clone, Copy)]
pub(super) struct FramesPolicy {
    pub(super) said: fn(&FromViewer) -> Result<(), UnservedCall>,
    pub(super) copies: Copies,
}

fn is_human_frame_input(said: &FromViewer) -> bool {
    use crate::mux::own::api::{Typed as Said, from_viewer, typed};
    let Some(from_viewer::Event::Typed(Said { event, .. })) = &said.event else {
        return false;
    };
    matches!(
        event,
        Some(
            typed::Event::Key(_)
                | typed::Event::Paste(_)
                | typed::Event::Mouse(_)
                | typed::Event::Scroll(_)
        )
    )
}

fn ended_by_with<T: Send + 'static>(
    answer: impl Stream<Item = Result<T, Status>> + Send + 'static,
    mut refused: oneshot::Receiver<DaemonError>,
    copies: Copies,
    is_copied: fn(&T) -> bool,
) -> Pin<Box<dyn Stream<Item = Result<T, Status>> + Send>> {
    let answer = answer.filter(move |word| match copies {
        Copies::Forward => true,
        Copies::Drop => !matches!(word, Ok(item) if is_copied(item)),
    });
    let refusal = tokio_stream::once(()).filter_map(move |()| {
        refused
            .try_recv()
            .ok()
            .map(|error| Err(Status::from(error)))
    });
    Box::pin(answer.chain(refusal))
}

fn ended_by(
    answer: impl Stream<Item = Result<ToViewer, Status>> + Send + 'static,
    refused: oneshot::Receiver<DaemonError>,
    copies: Copies,
) -> Pin<Box<dyn Stream<Item = Result<ToViewer, Status>> + Send>> {
    ended_by_with(answer, refused, copies, |word| {
        matches!(
            word,
            ToViewer {
                event: Some(crate::mux::own::api::to_viewer::Event::Copied(_)),
            }
        )
    })
}

fn ended_by_packed(
    answer: impl Stream<Item = Result<PackedToViewer, Status>> + Send + 'static,
    refused: oneshot::Receiver<DaemonError>,
    copies: Copies,
) -> Pin<Box<dyn Stream<Item = Result<PackedToViewer, Status>> + Send>> {
    ended_by_with(answer, refused, copies, |word| {
        matches!(
            word,
            PackedToViewer {
                event: Some(crate::mux::own::api::packed_to_viewer::Event::Copied(_)),
            }
        )
    })
}

#[tonic::async_trait]
impl DaemonFrames for Host {
    type PackedFramesStream = Counted<Result<PackedToViewer, Status>>;

    async fn packed_frames(
        &self,
        request: Request<Streaming<FramesRequest>>,
    ) -> Result<Response<Self::PackedFramesStream>, Status> {
        self.packed_frames_served(
            request,
            FramesPolicy {
                said: |_| Ok(()),
                copies: Copies::Forward,
            },
        )
        .await
    }
}

type RebaseWait = Pin<Box<dyn Future<Output = RebaseResponse> + Send>>;

struct SyncedRebase<S> {
    bridges: Arc<Bridges>,
    watchers: Arc<Watchers>,
    destination: Destination,
    answer: Option<S>,
    wait: Duration,
    waiting: Option<RebaseWait>,
}

impl<S> Stream for SyncedRebase<S>
where
    S: Stream<Item = Result<RebaseResponse, Status>> + Unpin,
{
    type Item = Result<RebaseResponse, Status>;

    fn poll_next(mut self: Pin<&mut Self>, context: &mut Context<'_>) -> Poll<Option<Self::Item>> {
        if let Some(waiting) = self.waiting.as_mut() {
            return match waiting.as_mut().poll(context) {
                Poll::Ready(response) => {
                    self.waiting = None;
                    Poll::Ready(Some(Ok(response)))
                }
                Poll::Pending => Poll::Pending,
            };
        }
        let Some(answer) = self.answer.as_mut() else {
            return Poll::Ready(None);
        };
        match Pin::new(answer).poll_next(context) {
            Poll::Pending => Poll::Pending,
            Poll::Ready(None) => {
                self.answer = None;
                Poll::Ready(None)
            }
            Poll::Ready(Some(Err(status))) => {
                self.answer = None;
                Poll::Ready(Some(Err(status)))
            }
            Poll::Ready(Some(Ok(response))) => {
                let Some(api::rebase_response::StatusRefresh::RefreshedAt(raw)) =
                    response.status_refresh
                else {
                    return Poll::Ready(Some(Ok(response)));
                };
                match LocalVersion::of_api(raw) {
                    Ok(target) => {
                        let mut waiting = Box::pin(wait_bridged_rebase(
                            Arc::clone(&self.bridges),
                            Arc::clone(&self.watchers),
                            self.destination.clone(),
                            target,
                            self.wait,
                            response,
                        ));
                        match waiting.as_mut().poll(context) {
                            Poll::Ready(response) => Poll::Ready(Some(Ok(response))),
                            Poll::Pending => {
                                self.waiting = Some(waiting);
                                Poll::Pending
                            }
                        }
                    }
                    Err(why) => {
                        self.answer = None;
                        Poll::Ready(Some(Err(Status::from(
                            InternalError::InvalidRebaseRefreshVersion(why.to_owned()),
                        ))))
                    }
                }
            }
        }
    }
}

async fn wait_bridged_rebase(
    bridges: Arc<Bridges>,
    watchers: Arc<Watchers>,
    destination: Destination,
    target: LocalVersion,
    wait: Duration,
    mut response: RebaseResponse,
) -> RebaseResponse {
    assert!(!wait.is_zero());
    let _waits = watchers.waits(Waiter::Client(ClientWaiter::Client));
    if !bridges.wait_synced(&destination, target, wait).await {
        log::say(&format!(
            "{destination}: local remote cache did not reach {target} within {wait:?}"
        ));
        response.status_refresh = Some(api::rebase_response::StatusRefresh::Stale(()));
    }
    response
}

fn sync_bridged_rebase<S>(
    bridges: Arc<Bridges>,
    watchers: Arc<Watchers>,
    destination: Destination,
    answer: S,
    wait: Duration,
) -> SyncedRebase<S>
where
    S: Stream<Item = Result<RebaseResponse, Status>> + Unpin,
{
    assert!(!wait.is_zero());
    SyncedRebase {
        bridges,
        watchers,
        destination,
        answer: Some(answer),
        wait,
        waiting: None,
    }
}

fn late<T, E, J>(job: J) -> ReceiverStream<Result<T, Status>>
where
    T: Clone + Send + Sync + 'static,
    E: Into<DaemonError> + Send + 'static,
    J: FnOnce() -> Result<T, E> + Send + 'static,
{
    late_telling(|_untold| job())
}

fn late_cancellable<T, E, J>(job: J) -> ReceiverStream<Result<T, Status>>
where
    T: Send + 'static,
    E: Into<DaemonError> + Send + 'static,
    J: FnOnce(&program::Wanted) -> Option<Result<T, E>> + Send + 'static,
{
    let (answer, answered) = tokio::sync::mpsc::channel(1);
    let (cancel, wanted) = program::cancel();
    let (done, mut finished) = oneshot::channel::<()>();
    let closed = answer.clone();
    task::spawn(async move {
        let mut closing = std::pin::pin!(closed.closed());
        std::future::poll_fn(|cx| {
            if closing.as_mut().poll(cx).is_ready() {
                return Poll::Ready(());
            }
            if Pin::new(&mut finished).poll(cx).is_ready() {
                return Poll::Ready(());
            }
            Poll::Pending
        })
        .await;
        cancel.give_up();
    });
    task::spawn(async move {
        let running = task::spawn_blocking(move || {
            let result = job(&wanted);
            match done.send(()) {
                Ok(()) | Err(()) => {}
            }
            result
        });
        let outcome = match running.await {
            Ok(Some(Ok(value))) => Some(Ok(value)),
            Ok(Some(Err(error))) => Some(Err(Status::from(error.into()))),
            Ok(None) => None,
            Err(error) => Some(Err(Status::from(InternalError::TaskLost(error)))),
        };
        if let Some(outcome) = outcome {
            match answer.send(outcome).await {
                Ok(()) | Err(tokio::sync::mpsc::error::SendError(_)) => {}
            }
        }
    });
    ReceiverStream::new(answered)
}

fn late_telling<T, E, J>(job: J) -> ReceiverStream<Result<T, Status>>
where
    T: Clone + Send + Sync + 'static,
    E: Into<DaemonError> + Send + 'static,
    J: FnOnce(Box<dyn Fn(T) + Send + Sync>) -> Result<T, E> + Send + 'static,
{
    let (answer, answered) = tokio::sync::mpsc::channel(1);
    let (telling, mut told) = tokio::sync::watch::channel(None);
    let tell = Box::new(move |latest: T| {
        let _older = telling.send_replace(Some(latest));
    });
    task::spawn(async move {
        let job = task::spawn_blocking(move || job(tell));
        const { assert!(links::TELLS_MAX > 0) };
        for _ in 0..links::TELLS_MAX {
            if told.changed().await.is_err() {
                break;
            }
            let latest = told.borrow_and_update().clone();
            let latest = latest.expect("a change tells what is done now");
            if answer.send(Ok(latest)).await.is_err() {
                break;
            }
        }
        drop(told);
        let done = match job.await {
            Ok(Ok(done)) => Ok(done),
            Ok(Err(error)) => Err(Status::from(error.into())),
            Err(error) => Err(Status::from(InternalError::TaskLost(error))),
        };
        match answer.send(done).await {
            Ok(()) | Err(tokio::sync::mpsc::error::SendError(_)) => {}
        }
    });
    ReceiverStream::new(answered)
}

fn holders(projects: &api::projects::Held) -> Result<Holders, HoldersError> {
    match projects {
        api::projects::Held::Kept(kept) => {
            Holders::of_api(&kept.projects).map_err(HoldersError::Corrupt)
        }
        api::projects::Held::Unkept(why) => Err(HoldersError::Unkept(why.clone())),
    }
}

fn record_ask_step(
    sessions: &SessionModes,
    mode: AskMode,
    resumed: Option<&SessionId>,
    initial: bool,
    step: Step,
) -> Result<AskResponse, Status> {
    let recorded = match (&step, mode) {
        (Step::Session { id, runner }, AskMode::Chat(harness)) if initial && *runner == harness => {
            match resumed {
                None => sessions.start_chat(id, harness),
                Some(expected) if expected == id => Ok(()),
                Some(_) => Err("the agent changed chat sessions".to_owned()),
            }
        }
        (Step::Said(_), AskMode::Chat(_)) if !initial => Ok(()),
        (_, AskMode::Chat(_)) => Err("unexpected reply for the chat session".to_owned()),
        (Step::Session { id, .. }, _) => {
            sessions.record(id.clone(), mode);
            Ok(())
        }
        _ => Ok(()),
    };
    recorded
        .map(|()| step.answer())
        .map_err(|why| Status::from(PreconditionFailed::new(why)))
}

fn talked<T>(
    sessions: Arc<SessionModes>,
    mode: AskMode,
    resumed: Option<SessionId>,
    talk: T,
) -> ReceiverStream<Result<AskResponse, Status>>
where
    T: FnOnce(&program::Wanted, &dyn Fn(Step)) -> Option<Result<(), String>> + Send + 'static,
{
    let (heard, steps) = tokio::sync::mpsc::channel(STEPS_WAITING);
    const { assert!(STEPS_WAITING > 0) };
    let (cancel, wanted) = program::cancel();
    let (done, mut finished) = oneshot::channel::<()>();
    let closed = heard.clone();
    task::spawn(async move {
        let mut closing = std::pin::pin!(closed.closed());
        std::future::poll_fn(|cx| {
            if closing.as_mut().poll(cx).is_ready() {
                return Poll::Ready(());
            }
            if Pin::new(&mut finished).poll(cx).is_ready() {
                return Poll::Ready(());
            }
            Poll::Pending
        })
        .await;
        cancel.give_up();
    });
    let failed = heard.clone();
    let talking = task::spawn_blocking(move || {
        let first = Cell::new(true);
        let hear = |step: Step| {
            let initial = first.replace(false);
            let answer = record_ask_step(&sessions, mode, resumed.as_ref(), initial, step);
            match heard.blocking_send(answer) {
                Ok(()) | Err(tokio::sync::mpsc::error::SendError(_)) => {}
            }
        };
        if let Some(Err(why)) = talk(&wanted, &hear) {
            match heard.blocking_send(Err(Status::from(PreconditionFailed::new(why)))) {
                Ok(()) | Err(tokio::sync::mpsc::error::SendError(_)) => {}
            }
        }
        match done.send(()) {
            Ok(()) | Err(()) => {}
        }
    });
    task::spawn(async move {
        if let Err(error) = talking.await {
            if !error.is_cancelled() {
                log::say(&format!("ask task failed: {error}"));
            }
            match failed
                .send(Err(Status::from(InternalError::TurnRunnerFailed)))
                .await
            {
                Ok(()) | Err(tokio::sync::mpsc::error::SendError(_)) => {}
            }
        }
    });
    ReceiverStream::new(steps)
}

fn talked_chat<T>(
    turn: Arc<ChatTurn>,
    sessions: Arc<SessionModes>,
    mode: AskMode,
    resumed: Option<SessionId>,
    talk: T,
) where
    T: FnOnce(&program::Wanted, &dyn Fn(Step)) -> Option<Result<(), String>> + Send + 'static,
{
    let running = Arc::clone(&turn);
    let talking = task::spawn_blocking(move || {
        let wanted = program::Wanted::always();
        let first = Cell::new(true);
        let hear = |step: Step| {
            let initial = first.replace(false);
            let answer = record_ask_step(&sessions, mode, resumed.as_ref(), initial, step);
            running.push(answer);
        };
        if let Some(Err(why)) = talk(&wanted, &hear) {
            running.push(Err(Status::from(PreconditionFailed::new(why))));
        }
        running.finish();
    });
    task::spawn(async move {
        if let Err(error) = talking.await {
            if !error.is_cancelled() {
                log::say(&format!("ask task failed: {error}"));
            }
            turn.finish_with_error(Status::from(InternalError::TurnRunnerFailed));
        }
    });
}

fn project_of(folder: &str) -> Result<String, InvalidRequest> {
    let folder = Path::new(folder);
    if !folder.is_absolute() {
        return Err(InvalidRequest::new("the folder is not an absolute path"));
    }
    let main = orchestrators::config::main_folder_found();
    if main.is_some_and(|main| folder.starts_with(main)) {
        return Ok(needs::MAIN.to_owned());
    }
    Ok(journal::project_of(folder).unwrap_or_else(|| needs::MAIN.to_owned()))
}

fn publish_needs(core: &SyncSender<Command>) {
    match needs::open_ones() {
        Ok(open) => {
            let needs = open.iter().map(needs::Need::to_api).collect();
            let at = SystemTime::now();
            let _ = core.send(Command::Needs {
                needs,
                said: None,
                at,
            });
        }
        Err(why) => log::say(&format!("open needs are not shown: {why}")),
    }
}

async fn blocking<T: Send + 'static>(
    job: impl FnOnce() -> T + Send + 'static,
) -> Result<T, InternalError> {
    task::spawn_blocking(job)
        .await
        .map_err(InternalError::TaskLost)
}

async fn blocking_while<T: Send + 'static>(
    job: impl FnOnce(&program::Wanted) -> Option<T> + Send + 'static,
) -> Result<T, InternalError> {
    let (_cancel, wanted) = program::cancel();
    let done = blocking(move || job(&wanted)).await?;
    Ok(done.expect("a job is given up only once its answer is dropped"))
}

fn ask_layouts<T>(
    layouts: &SyncSender<layouts::Command>,
    question: impl FnOnce(oneshot::Sender<T>) -> layouts::Command,
) -> Result<T, layouts::Stopped> {
    layouts::ask(layouts, question).ok_or(layouts::Stopped)
}

fn directory(dir: &str) -> Result<Dir, InvalidRequest> {
    Dir::parse(dir).map_err(|why| InvalidRequest::field(RequestField::Dir, why))
}

fn asked_branch(branch: &str) -> Result<Branch, InvalidRequest> {
    match Of::parse(branch).map_err(InvalidRequest::new)? {
        Of::Branch(branch) => Ok(branch),
        Of::Pull(link) => Err(InvalidRequest::new(format!(
            "{link} is a pull request: paste its link to make its worktree"
        ))),
    }
}

enum MakeTarget {
    Project(ProjectId),
    Folder(AskedFolder),
}

impl MakeTarget {
    fn to_api(&self) -> (u64, Option<String>) {
        match self {
            MakeTarget::Project(project) => (project.get(), None),
            MakeTarget::Folder(folder) => (0, Some(folder.to_string())),
        }
    }
}

enum MakeFinish {
    AddWorktree(ProjectId),
    Join,
}

fn rooted(
    layouts: &SyncSender<layouts::Command>,
    project: ProjectId,
) -> Result<Root, RootError<ProjectId>> {
    let root = ask_layouts(layouts, |answer| layouts::Command::Root { project, answer })?;
    Ok(root?)
}

fn clone_target(
    layouts: &SyncSender<layouts::Command>,
    root: Dir,
) -> Result<CloneTarget, DaemonError> {
    let target = ask_layouts(layouts, |answer| layouts::Command::CloneTarget {
        root,
        answer,
    })?;
    target.map_err(|why| PreconditionFailed::new(why).into())
}

fn worktree_folder(
    layouts: &SyncSender<layouts::Command>,
    worktree: WorktreeId,
) -> Result<Rooted, RootError<WorktreeId>> {
    let dir = ask_layouts(layouts, |answer| layouts::Command::WorktreeFolder {
        worktree,
        answer,
    })?;
    Ok(dir?)
}

fn opens_first(opens: Option<api::Opens>) -> Result<Opens, InvalidRequest> {
    match opens {
        None => Ok(Opens::Shell),
        Some(opens) => Opens::of_api(Some(opens))
            .map_err(|why| InvalidRequest::field(RequestField::Opens, why)),
    }
}

fn opens_here(opens: Opens) -> Result<Opens, InvalidRequest> {
    match opens {
        Opens::Agent(prompted) => prompted
            .with_defaults(&agent_defaults::load_for(prompted.harness()))
            .map(Opens::Agent)
            .map_err(|why| InvalidRequest::field(RequestField::Opens, why)),
        Opens::Shell | Opens::Command(_) => Ok(opens),
    }
}

fn close_active_scratch(
    core: &SyncSender<Command>,
    layouts: &SyncSender<layouts::Command>,
    scratch_dir: &Dir,
) {
    for _ in 0..2 {
        let Some(local) = core::ask(core, Command::HostLocal) else {
            return;
        };
        let api::projects::Held::Kept(kept) = &*local.into_local().projects else {
            return;
        };
        let close = kept.projects.iter().find_map(|project| {
            let Some(api::project::Holds::Scratch(own)) = &project.holds else {
                return None;
            };
            if project.dir != scratch_dir.as_str() {
                return None;
            }
            let seen = own.terminals.iter().map(|t| t.id).collect();
            Some(change_projects_request::CloseProject {
                project: project.id,
                worktrees: vec![own.id],
                seen,
            })
        });
        let Some(close) = close else {
            return;
        };
        if !matches!(
            change_made(
                layouts,
                change_projects_request::Change::CloseProject(close),
            ),
            Err(ChangeError::Failed(projects::Failed::Stale(_)))
        ) {
            return;
        }
    }
}

fn start_project(
    layouts: &SyncSender<layouts::Command>,
    folder: &Dir,
    opens: Opens,
) -> Result<WorktreeId, StartError> {
    let change = projects::start_ask(folder, opens).map_err(InvalidRequest::new)?;
    let changed = ask_layouts(layouts, |answer| layouts::Command::Change {
        change,
        answer,
    })?;
    let Changed { outcome, .. } = changed?;
    match outcome {
        Outcome::Worktree { worktree, .. } | Outcome::Found { worktree, .. } => Ok(worktree),
        Outcome::Project(_) | Outcome::Done | Outcome::Taken { .. } | Outcome::Untaken { .. } => {
            Err(StartError::UnexpectedOutcome(format!(
                "starting {folder} returned unexpected layout outcome {outcome:?}"
            )))
        }
    }
}

fn change_made(
    layouts: &SyncSender<layouts::Command>,
    change: change_projects_request::Change,
) -> Result<Changed, ChangeError> {
    let change = projects::asked(change).map_err(InvalidRequest::new)?;
    let changed = ask_layouts(layouts, |answer| layouts::Command::Change {
        change,
        answer,
    })?;
    Ok(changed?)
}

fn change_answered(
    layouts: &SyncSender<layouts::Command>,
    change: change_projects_request::Change,
) -> Result<ChangeProjectsResponse, ChangeError> {
    let Changed { outcome, kept } = change_made(layouts, change)?;
    let (made, opened) = outcome.to_api();
    Ok(ChangeProjectsResponse {
        made,
        kept: Some(kept.to_api()),
        opened,
    })
}

fn terminal_named(
    terminal: Option<api::TerminalKey>,
) -> Result<(TerminalKey, api::TerminalKey), InvalidRequest> {
    let asked = terminal.ok_or_else(|| InvalidRequest::new("it names no terminal"))?;
    let key = TerminalKey::of(&asked)
        .map_err(|why| InvalidRequest::field(RequestField::Terminal, why))?;
    Ok((key, asked))
}

fn push_store_status(error: push_devices::PushStoreError) -> Status {
    match error {
        push_devices::PushStoreError::TooManyDevices { .. } => {
            Status::resource_exhausted(error.to_string())
        }
        push_devices::PushStoreError::Persist(why) => {
            log::say(&format!("push devices store write failed: {why}"));
            Status::internal("push device registration could not be saved")
        }
    }
}

fn devices_write_status(error: devices::DevicesWriteError) -> Status {
    match error {
        devices::DevicesWriteError::Full { .. } | devices::DevicesWriteError::TooLarge { .. } => {
            Status::resource_exhausted(error.to_string())
        }
        devices::DevicesWriteError::Io(why) => {
            log::say(&format!("tailnet devices allowlist write failed: {why}"));
            Status::internal("tailnet devices allowlist could not be updated")
        }
    }
}

impl Host {
    async fn verified_tailnet_device<T>(
        &self,
        request: &Request<T>,
    ) -> Result<devices::DeviceId, Status> {
        let Some(info) = request.extensions().get::<tailnet::TailnetConnectInfo>() else {
            return Err(Status::permission_denied(
                "push device registration requires an allowlisted Tailscale peer",
            ));
        };
        if info.is_pairing_only() {
            return Err(Status::permission_denied(
                "device must complete pairing before calling this RPC",
            ));
        }
        let Some(devices_file) = self.devices_file.clone() else {
            return Err(Status::permission_denied(
                "tailnet device allowlist is unavailable",
            ));
        };
        let device = info.device().clone();
        let check_device = device.clone();
        let allowed = blocking(move || {
            let list = devices::allowed(&devices_file)?;
            Ok::<bool, String>(list.lets_in(&check_device))
        })
        .await?
        .map_err(|why| {
            log::say(&format!("tailnet device allowlist unreadable: {why}"));
            Status::permission_denied("tailnet device allowlist could not be verified")
        })?;
        if !allowed {
            return Err(Status::permission_denied(
                "tailnet device is not in the allowlist",
            ));
        }
        Ok(device)
    }
    async fn indexed(
        &self,
        read: impl FnOnce(
            &sessions::SessionIndex,
            &transcripts::Folders,
            &sessions::ProjectContext,
            &program::Wanted,
        ) -> Option<sessions::SessionsPage>
        + Send
        + 'static,
    ) -> Result<sessions::SessionsPage, Status> {
        let context = self.session_context().await?;
        let folders = self.folders.clone();
        let index = Arc::clone(&self.sessions);
        let page = blocking_while(move |wanted| read(&index, &folders, &context, wanted)).await?;
        Ok(page)
    }

    async fn session_context(&self) -> Result<sessions::ProjectContext, CoreError> {
        let local = self.host_local().await?.into_local();
        let worktrees = match &*local.projects {
            api::projects::Held::Kept(kept) => kept
                .projects
                .iter()
                .flat_map(|project| {
                    let worktrees = match &project.holds {
                        Some(
                            api::project::Holds::Folder(own)
                            | api::project::Holds::Scratch(own)
                            | api::project::Holds::Visit(own),
                        ) => std::slice::from_ref(own),
                        Some(api::project::Holds::Clone(clone)) => &clone.worktrees[..],
                        None => &[],
                    };
                    worktrees.iter().filter_map(move |worktree| {
                        sessions::KnownWorktree::of_api(project, worktree)
                    })
                })
                .collect(),
            api::projects::Held::Unkept(_) => Vec::new(),
        };
        let agents = self.ask(Command::AllAgents).await?;
        let live = agents
            .into_iter()
            .filter_map(|agent| Some((agent.harness, agent.session_id?.as_str().to_owned())))
            .collect();
        Ok(sessions::ProjectContext { worktrees, live })
    }

    fn counted<S>(&self, stream: S) -> Counted<S::Item>
    where
        S: Stream + Send + 'static,
    {
        Counted::on(Arc::clone(&self.watchers), stream)
    }

    async fn ask_served(
        &self,
        request: Request<AskRequest>,
        scope: AskScope,
    ) -> Result<Response<<Host as Daemon>::AskStream>, Status> {
        let (on, mut asked) =
            Asked::of_scoped(request.into_inner(), scope).map_err(InvalidRequest::new)?;
        if let Some(mut daemon) = self.bridged(on).await? {
            let Some(request) = asked.asked(None) else {
                return Err(InvalidRequest::new("review asks must use AskReview").into());
            };
            let steps = daemon.ask(request).await?.into_inner();
            return Ok(Response::new(self.counted(steps)));
        }
        let defaults = agent_defaults::load_for(asked.harness());
        asked
            .with_defaults(&defaults)
            .map_err(|why| InvalidRequest::new(format!("launch_options: {why}")))?;
        let mode = asked.mode();
        if let Some(session) = asked.resumed() {
            self.ask_sessions
                .check_resume(session, mode)
                .map_err(PreconditionFailed::new)?;
        }
        self.trust_ask(asked.trust_target()).await;
        let sessions = Arc::clone(&self.ask_sessions);
        if let Some(turn_key) = asked.chat_turn() {
            let steps = match self.chat_turns.begin_or_attach(turn_key) {
                ChatTurnLookup::Existing(turn) => turn.subscribe(),
                ChatTurnLookup::Started(turn) => {
                    let steps = turn.subscribe();
                    talked_chat(
                        turn,
                        sessions,
                        mode,
                        asked.resumed().cloned(),
                        move |wanted, hear| asked.talk_with_gate(wanted, None, hear),
                    );
                    steps
                }
            };
            return Ok(Response::new(self.counted(steps)));
        }
        let turn_gate = asked.is_talk().then(|| self.talk.turn_gate());
        let steps = talked(
            sessions,
            mode,
            asked.resumed().cloned(),
            move |wanted, hear| asked.talk_with_gate(wanted, turn_gate.as_ref(), hear),
        );
        Ok(Response::new(self.counted(steps)))
    }

    async fn prepare_frames_stream(
        &self,
        request: Request<Streaming<FramesRequest>>,
        policy: FramesPolicy,
    ) -> Result<
        (
            Option<api::On>,
            crate::mux::own::api::Greeting,
            impl Stream<Item = FromViewer> + Send + 'static,
            oneshot::Receiver<DaemonError>,
            Copies,
        ),
        Status,
    > {
        use crate::api::frames_request::{Event, Hello};
        let FramesPolicy {
            said: served,
            copies,
        } = policy;
        let mut heard = request.into_inner();
        let Some(FramesRequest {
            event: Some(Event::Hello(Hello { on, greeting })),
        }) = heard.message().await?
        else {
            return Err(InvalidRequest::new("the first word is no hello").into());
        };
        let greeting = greeting.ok_or_else(|| InvalidRequest::new("the hello greets nobody"))?;
        if on.is_some() && greeting.runs_in.is_some() {
            return Err(InvalidRequest::new(RUNS_IN_ON).into());
        }
        let (refuse, refused) = oneshot::channel::<DaemonError>();
        let mut refuse = Some(refuse);
        let note_talk_input = matches!(copies, Copies::Forward).then(|| self.talk.clone());
        let mut last_noted_input: Option<Instant> = None;
        let said = heard.map_while(move |word| {
            let refusal: DaemonError = match word {
                Ok(FramesRequest {
                    event: Some(Event::Said(said)),
                }) => match served(&said) {
                    Ok(()) => {
                        if let Some(talk) = &note_talk_input
                            && is_human_frame_input(&said)
                        {
                            let now = Instant::now();
                            if last_noted_input.is_none_or(|prev| {
                                now.saturating_duration_since(prev) >= Duration::from_secs(30)
                            }) {
                                last_noted_input = Some(now);
                                talk.user_input(SystemTime::now());
                            }
                        }
                        return Some(said);
                    }
                    Err(unserved) => unserved.into(),
                },
                Ok(FramesRequest {
                    event: Some(Event::Hello(_)),
                }) => InvalidRequest::new("a hello comes only first").into(),
                Ok(FramesRequest { event: None }) => {
                    InvalidRequest::new("a word of the frames says nothing").into()
                }
                Err(_) => return None,
            };
            let refuse = refuse
                .take()
                .expect("the words for frames end at the first refused");
            match refuse.send(refusal) {
                Ok(()) | Err(_) => {}
            }
            None
        });
        Ok((on, greeting, said, refused, copies))
    }

    async fn frames_served(
        &self,
        request: Request<Streaming<FramesRequest>>,
        policy: FramesPolicy,
    ) -> Result<Response<<Host as Daemon>::FramesStream>, Status> {
        use crate::api::frames_request::{Event, Hello};
        use crate::mux::own::api::from_viewer;
        let (on, greeting, said, refused, copies) =
            self.prepare_frames_stream(request, policy).await?;
        if let Some((mut daemon, permit)) = self.bridged_held(on).await? {
            let hello = Hello {
                on: None,
                greeting: Some(greeting),
            };
            let first = FramesRequest {
                event: Some(Event::Hello(hello)),
            };
            let rest = said.map(|said| FramesRequest {
                event: Some(Event::Said(said)),
            });
            let answer = daemon.frames(tokio_stream::once(first).chain(rest)).await?;
            let stream = ended_by(answer.into_inner(), refused, copies);
            return Ok(Response::new(self.counted(Held {
                stream,
                _permit: permit,
            })));
        }
        let first = FromViewer {
            event: Some(from_viewer::Event::Hello(greeting)),
        };
        let answer = viewer::relayed(tokio_stream::once(first).chain(said))
            .await?
            .map(|word| word.map_err(|reply| Status::from(viewer::Unrelayed::Mux(reply))));
        Ok(Response::new(
            self.counted(ended_by(answer, refused, copies)),
        ))
    }

    async fn packed_frames_served(
        &self,
        request: Request<Streaming<FramesRequest>>,
        policy: FramesPolicy,
    ) -> Result<Response<<Host as DaemonFrames>::PackedFramesStream>, Status> {
        use crate::api::frames_request::{Event, Hello};
        use crate::mux::own::api::from_viewer;
        let (on, greeting, said, refused, copies) =
            self.prepare_frames_stream(request, policy).await?;
        if let Some((mut packed_frames, permit)) = self.bridged_held_packed(on).await? {
            let hello = Hello {
                on: None,
                greeting: Some(greeting),
            };
            let first = FramesRequest {
                event: Some(Event::Hello(hello)),
            };
            let rest = said.map(|said| FramesRequest {
                event: Some(Event::Said(said)),
            });
            let answer = packed_frames
                .packed_frames(tokio_stream::once(first).chain(rest))
                .await?;
            let stream = ended_by_packed(answer.into_inner(), refused, copies);
            return Ok(Response::new(self.counted(Held {
                stream,
                _permit: permit,
            })));
        }
        let first = FromViewer {
            event: Some(from_viewer::Event::Hello(greeting)),
        };
        let answer = viewer::relayed_packed(tokio_stream::once(first).chain(said))
            .await?
            .map(|word| word.map_err(|reply| Status::from(viewer::Unrelayed::Mux(reply))));
        Ok(Response::new(
            self.counted(ended_by_packed(answer, refused, copies)),
        ))
    }

    async fn runs_in(&self, terminal: &api::TerminalKey) -> Runs {
        let id = terminal.id;
        let ListAgentsResponse { agents, .. } = match self.ask(Command::List).await {
            Ok(listed) => listed,
            Err(error) => {
                return Runs::Unread(format!(
                    "luned could not list terminal {id}'s agent: {error}"
                ));
            }
        };
        let agent = agents
            .into_iter()
            .find(|agent| agent.terminal.as_ref() == Some(terminal));
        let Some(agent) = agent else {
            return Runs::Unread(format!("terminal {id} runs no agent luned knows"));
        };
        match agent.runs_in() {
            api::Harness::ClaudeCode => {
                let projects = self
                    .folders
                    .claude
                    .as_ref()
                    .map(|folder| folder.join("projects"));
                let session = agent.session_id.as_deref().and_then(SessionId::parse);
                let Some((projects, session)) = projects.zip(session) else {
                    return Runs::Claude { transcript: None };
                };
                let found =
                    task::spawn_blocking(move || transcripts::find(&projects, &session)).await;
                let transcript = found.unwrap_or_else(|error| {
                    log::say(&format!(
                        "terminal {id}: no transcript is looked for: {error}"
                    ));
                    None
                });
                Runs::Claude { transcript }
            }
            api::Harness::Codex => {
                let codex = self.folders.codex.clone();
                let session = agent.session_id.as_deref().and_then(SessionId::parse);
                let Some((codex, session)) = codex.zip(session) else {
                    return Runs::Codex { transcript: None };
                };
                let found =
                    task::spawn_blocking(move || transcripts::find_codex(&codex, &session)).await;
                let transcript = found.unwrap_or_else(|error| {
                    log::say(&format!("terminal {id}: no rollout is looked for: {error}"));
                    None
                });
                Runs::Codex { transcript }
            }
            api::Harness::Pi => Runs::Pi,
            api::Harness::Antigravity => Runs::Antigravity,
            api::Harness::Custom => {
                let name = agent.custom_harness_name().unwrap_or("a custom agent");
                let why = format!("terminal {id} runs {name}, whose menus luned does not read");
                Runs::Unread(why)
            }
            api::Harness::Unspecified => {
                Runs::Unread(format!("terminal {id} runs a harness luned does not know"))
            }
        }
    }

    async fn bridged(&self, on: Option<api::On>) -> Result<Option<client::Daemon>, BridgeError> {
        Ok(self.bridge(on).await?.map(|(_, bridging)| bridging.daemon))
    }

    async fn bridge_unsent(
        &self,
        on: Option<api::On>,
    ) -> Result<Option<(Destination, Bridging)>, UnsentBridge> {
        self.bridge(on).await.map_err(UnsentBridge)
    }

    async fn bridged_unsent(
        &self,
        on: Option<api::On>,
    ) -> Result<Option<client::Daemon>, UnsentBridge> {
        self.bridged(on).await.map_err(UnsentBridge)
    }

    async fn bridged_held(
        &self,
        on: Option<api::On>,
    ) -> Result<Option<(client::Daemon, OwnedSemaphorePermit)>, HeldBridgeError> {
        let Some((destination, Bridging { daemon, held, .. })) = self.bridge(on).await? else {
            return Ok(None);
        };
        let permit = held
            .try_acquire_owned()
            .map_err(|_| HeldBridgeError::TooManyStreams(destination))?;
        Ok(Some((daemon, permit)))
    }

    async fn bridged_held_packed(
        &self,
        on: Option<api::On>,
    ) -> Result<Option<(client::DaemonFrames, OwnedSemaphorePermit)>, HeldBridgeError> {
        let Some((
            destination,
            Bridging {
                packed_frames,
                held,
                ..
            },
        )) = self.bridge(on).await?
        else {
            return Ok(None);
        };
        let permit = held
            .try_acquire_owned()
            .map_err(|_| HeldBridgeError::TooManyStreams(destination))?;
        Ok(Some((packed_frames, permit)))
    }

    async fn bridge(
        &self,
        on: Option<api::On>,
    ) -> Result<Option<(Destination, Bridging)>, BridgeError> {
        let Some(api::On { destination }) = on else {
            return Ok(None);
        };
        let destination: Destination = destination
            .parse()
            .map_err(BridgeError::InvalidDestination)?;
        let Some(bridging) = self.bridges.to(&destination).await else {
            return Err(BridgeError::Unreached(destination));
        };
        Ok(Some((destination, bridging)))
    }

    fn send_question<T>(
        &self,
        question: impl FnOnce(oneshot::Sender<T>) -> Command,
    ) -> Result<oneshot::Receiver<T>, CoreError> {
        let (answer, answered) = oneshot::channel();
        match self.core.try_send(question(answer)) {
            Ok(()) => Ok(answered),
            Err(TrySendError::Full(_)) => Err(CoreError::TooManyQuestions),
            Err(TrySendError::Disconnected(_)) => Err(CoreError::Stopped),
        }
    }

    async fn ask<T>(
        &self,
        question: impl FnOnce(oneshot::Sender<T>) -> Command,
    ) -> Result<T, CoreError> {
        let answered = self.send_question(question)?;
        answered.await.map_err(|_| CoreError::Stopped)
    }

    async fn automation_project(&self, asked: String) -> Result<Dir, Status> {
        let name = asked.trim().to_owned();
        let registered = self
            .ask(|answer| Command::ProjectDirByName { name, answer })
            .await?;
        let found = blocking(move || {
            crate::automations::find_project(&asked, registered).map_err(automation_daemon_error)
        })
        .await??;
        Ok(found)
    }

    async fn ask_automations<T: Send + 'static>(
        &self,
        question: impl FnOnce(
            oneshot::Sender<Result<T, crate::automations::AutomationError>>,
        ) -> crate::automations::Command
        + Send
        + 'static,
    ) -> Result<Response<T>, Status> {
        let automations = self.automations.clone();
        let response = blocking(move || -> Result<T, DaemonError> {
            let reply = crate::automations::ask(&automations, question)
                .ok_or_else(|| PreconditionFailed::new("automations actor stopped"))?;
            reply.map_err(automation_daemon_error)
        })
        .await??;
        Ok(Response::new(response))
    }

    async fn ask_orchestrators<T: Send + 'static>(
        &self,
        question: impl FnOnce(oneshot::Sender<Result<T, String>>) -> orchestrators::Command
        + Send
        + 'static,
    ) -> Result<Response<T>, Status> {
        let orchestrators = self.orchestrators.clone();
        let response = blocking(move || -> Result<T, DaemonError> {
            let reply = orchestrators::ask(&orchestrators, question)
                .ok_or_else(|| PreconditionFailed::new("orchestrators actor stopped"))?;
            reply.map_err(|why| PreconditionFailed::new(why).into())
        })
        .await??;
        Ok(Response::new(response))
    }

    async fn start_flow_response(
        &self,
        start: impl FnOnce(
            &SyncSender<layouts::Command>,
            &SyncSender<flows::Command>,
        ) -> Result<api::FlowSummary, DaemonError>
        + Send
        + 'static,
    ) -> Result<Response<FlowStateResponse>, Status> {
        let layouts = self.layouts.clone();
        let flows = self.flows.clone();
        let started = blocking(move || start(&layouts, &flows)).await??;
        Ok(Response::new(FlowStateResponse {
            flow: Some(started),
        }))
    }

    async fn trust_ask(&self, target: Option<crate::asks::AskTrustTarget>) {
        let Some(target) = target else {
            return;
        };
        let worktrees = match &target {
            crate::asks::AskTrustTarget::ClaudeWorktreeCwd(_) => {
                let Ok(worktrees) = self.ask(Command::WorktreeFolders).await else {
                    return;
                };
                Some(worktrees)
            }
            crate::asks::AskTrustTarget::AgyBareFolder
            | crate::asks::AskTrustTarget::TalkFolder => None,
        };
        let joined = tokio::task::spawn_blocking(move || {
            let trust = crate::trust::TrustStore::system();
            match target {
                crate::asks::AskTrustTarget::ClaudeWorktreeCwd(cwd) => {
                    let Ok(canonical) = fs::canonicalize(&cwd) else {
                        return;
                    };
                    let Some(cwd_str) = canonical.to_str() else {
                        return;
                    };
                    let Ok(cwd_dir) = Dir::parse(cwd_str) else {
                        return;
                    };
                    let Some(root) = worktrees
                        .into_iter()
                        .flatten()
                        .find(|wt| wt.below(&cwd_dir).is_some())
                    else {
                        return;
                    };
                    let Some(trust_target) =
                        crate::trust::TrustTarget::in_worktree(cwd_dir.clone(), root)
                    else {
                        return;
                    };
                    if let Err(error) =
                        trust.trust_folder(crate::trust::TrustHarness::ClaudeCode, &trust_target)
                    {
                        log::say(&format!("ask: trusting {}: {error}", cwd_dir.as_str()));
                    }
                }
                crate::asks::AskTrustTarget::AgyBareFolder => {
                    let Ok(bare) = crate::headless::bare_folder() else {
                        return;
                    };
                    let Some(bare_str) = bare.to_str() else {
                        return;
                    };
                    let Ok(bare_dir) = Dir::parse(bare_str) else {
                        return;
                    };
                    let trust_target = crate::trust::TrustTarget::standalone(bare_dir.clone());
                    if let Err(error) =
                        trust.trust_folder(crate::trust::TrustHarness::Antigravity, &trust_target)
                    {
                        log::say(&format!("ask: trusting {}: {error}", bare_dir.as_str()));
                    }
                }
                crate::asks::AskTrustTarget::TalkFolder => {
                    let Ok(talk_dir) = talk::dir() else {
                        return;
                    };
                    let trust_target = crate::trust::TrustTarget::standalone(talk_dir.clone());
                    if let Err(error) =
                        trust.trust_folder(crate::trust::TrustHarness::ClaudeCode, &trust_target)
                    {
                        log::say(&format!("ask: trusting {}: {error}", talk_dir.as_str()));
                    }
                }
            }
        })
        .await;
        if let Err(error) = joined {
            log::say(&format!("ask: trust task failed: {error}"));
        }
    }

    async fn host_all(&self) -> Result<AllSnapshot, CoreError> {
        self.ask(Command::HostAll).await
    }

    async fn host_local(&self) -> Result<LocalSnapshot, CoreError> {
        self.ask(Command::HostLocal).await
    }

    async fn watch_all(
        &self,
        waiter: ClientWaiter,
        after: Option<HostVersion>,
    ) -> Result<WatchAnswer<AllSnapshot>, CoreError> {
        let _waits = self.watchers.waits(Waiter::Client(waiter));
        let Some(version) = after else {
            return Ok(WatchAnswer::Changed(self.host_all().await?));
        };
        let decided = self.send_question(|decision| Command::WatchAll {
            after: version,
            decision,
        })?;
        await_decision(decided, || {
            if waiter == ClientWaiter::Client {
                log::say(&parked_watch(version));
            }
        })
        .await
    }

    async fn watch_local(
        &self,
        standing: Standing,
        after: Option<LocalVersion>,
    ) -> Result<WatchAnswer<LocalSnapshot>, CoreError> {
        let _waits = self.watchers.waits(Waiter::Daemon(standing));
        let Some(version) = after else {
            return Ok(WatchAnswer::Changed(self.host_local().await?));
        };
        let decided = self.send_question(|decision| Command::WatchLocal {
            after: version,
            decision,
        })?;
        await_decision(decided, || {}).await
    }
}

async fn await_decision<S>(
    decided: oneshot::Receiver<WatchDecision<S>>,
    on_parked: impl FnOnce(),
) -> Result<WatchAnswer<S>, CoreError> {
    let deadline = tokio::time::Instant::now() + WATCH;
    match timeout_at(deadline, decided).await {
        Ok(Ok(WatchDecision::Now(snapshot))) => Ok(WatchAnswer::Changed(snapshot)),
        Ok(Ok(WatchDecision::Full)) => Err(CoreError::TooManyWatchers),
        Ok(Ok(WatchDecision::Parked { at, woken })) => {
            on_parked();
            match timeout_at(deadline, woken).await {
                Ok(Ok(snapshot)) => Ok(WatchAnswer::Changed(snapshot)),
                Ok(Err(_)) => Err(CoreError::Stopped),
                Err(_) => Ok(WatchAnswer::Unchanged(at)),
            }
        }
        Ok(Err(_)) => Err(CoreError::Stopped),
        Err(_) => Err(CoreError::WatchTimedOut),
    }
}

enum WatchAnswer<S> {
    Changed(S),
    Unchanged(S),
}

fn overnight_queue_to_api(
    snapshot: talk::queue::OvernightQueueSnapshot,
) -> api::ListOvernightQueueResponse {
    use api::list_overnight_queue_response::Admission;
    use api::overnight_order::State;
    use talk::queue::OvernightOrderState;

    let orders = snapshot
        .orders
        .into_iter()
        .map(|order| api::OvernightOrder {
            repo: order.repo.as_str().to_owned(),
            issue_url: order.issue.url().to_owned(),
            night: format!(
                "{:04}-{:02}-{:02}",
                order.night.year(),
                order.night.month(),
                order.night.day()
            ),
            state: Some(match order.state {
                OvernightOrderState::Queued => State::Queued(()),
                OvernightOrderState::Held(why) => State::Held(why),
                OvernightOrderState::Starting => State::Starting(()),
                OvernightOrderState::Left(why) => State::Left(why),
            }),
        })
        .collect();
    let admission = match snapshot.limits {
        Ok(limits) => Admission::Limits(api::OvernightQueueLimits {
            from: limits.from.to_string(),
            until: limits.until.to_string(),
            free_gib: limits.free_gib,
            per_build_gib: talk::queue::PER_BUILD_RESERVATION_GIB,
            min_percent: u32::from(limits.min_percent),
        }),
        Err(why) => Admission::Stopped(why),
    };
    api::ListOvernightQueueResponse {
        orders,
        admission: Some(admission),
        notices: snapshot.notices,
    }
}

fn field_patch<T>(
    field: &str,
    set: Option<T>,
    clear: bool,
) -> Result<crate::automations::FieldPatch<T>, InvalidRequest> {
    match (set, clear) {
        (Some(_), true) => Err(InvalidRequest::new(format!(
            "{field} and clear_{field} cannot both be set"
        ))),
        (Some(value), false) => Ok(crate::automations::FieldPatch::Set(value)),
        (None, true) => Ok(crate::automations::FieldPatch::Clear),
        (None, false) => Ok(crate::automations::FieldPatch::Keep),
    }
}

fn automation_daemon_error(error: crate::automations::AutomationError) -> DaemonError {
    match error {
        crate::automations::AutomationError::Invalid(why) => InvalidRequest::new(why).into(),
        crate::automations::AutomationError::Precondition(why) => {
            PreconditionFailed::new(why).into()
        }
    }
}

fn parse_flow_harness(harness: i32) -> Result<FlowHarness, DaemonError> {
    let parsed = match api::Harness::try_from(harness) {
        Ok(api::Harness::ClaudeCode | api::Harness::Unspecified) => Harness::ClaudeCode,
        Ok(api::Harness::Pi) => Harness::Pi,
        Ok(api::Harness::Antigravity) => Harness::Antigravity,
        Ok(api::Harness::Codex) => Harness::Codex,
        Ok(api::Harness::Custom) => {
            return Err(PreconditionFailed::new("custom agents do not run flows").into());
        }
        Err(_) => {
            return Err(InvalidRequest::field(RequestField::Harness, "unknown harness").into());
        }
    };
    FlowHarness::of(parsed).map_err(|why| PreconditionFailed::new(why).into())
}

fn ask_flows<T>(
    flows: &SyncSender<flows::Command>,
    question: impl FnOnce(oneshot::Sender<Result<T, String>>) -> flows::Command,
) -> Result<T, DaemonError> {
    let result = flows::ask(flows, question)?;
    result.map_err(|why| PreconditionFailed::new(why).into())
}

#[cfg(test)]
mod tests {
    use std::fs;
    use std::sync::Arc;
    use std::sync::mpsc;
    use std::time::{Duration, Instant, SystemTime};

    use tokio_stream::StreamExt as _;
    use tonic::{Code, Request, Status};

    use super::{
        Alone, ClientWaiter, Counted, Host, UNTALKED, Waiter, Watchers, sync_bridged_rebase, talked,
    };
    use crate::api::daemon_server::Daemon as _;
    use crate::api::watch_local_response::Answer as LocalAnswer;
    use crate::api::watch_response::Answer;
    use crate::api::{
        self, LocalVersion, Version, WatchChangesRequest, WatchLocalChangesRequest, WatchRequest,
    };
    use crate::asks::{AskMode, SessionModes, Step};
    use crate::core::{self, Wakes};
    use crate::devices;
    use crate::pairing;
    use crate::push_devices;
    use crate::remote::Standing;
    use crate::tailnet;

    #[test]
    fn a_watch_request_says_who_waits() {
        assert_eq!(
            ClientWaiter::parse(api::ClientWaiter::Client.into()).unwrap(),
            ClientWaiter::Client
        );
        assert_eq!(
            ClientWaiter::parse(api::ClientWaiter::Window.into()).unwrap(),
            ClientWaiter::Window
        );
        assert_eq!(
            ClientWaiter::parse(api::ClientWaiter::Stays.into()).unwrap(),
            ClientWaiter::Stays
        );
        assert_eq!(
            Status::from(ClientWaiter::parse(api::ClientWaiter::Unspecified.into()).unwrap_err())
                .code(),
            Code::InvalidArgument
        );
        for standing in [Standing::Idle, Standing::Kept, Standing::Window] {
            let asked = standing.question(None);
            assert_eq!(Standing::parse_api(asked.standing), Ok(standing));
        }
        assert!(Standing::parse_api(api::DaemonStanding::Unspecified.into()).is_err());
    }

    #[test]
    fn only_a_window_here_is_said_to_other_machines() {
        let watchers = Watchers::default();
        let standing = || *watchers.standing.borrow();
        let shown = || *watchers.shown.borrow();

        assert!(watchers.waits(Waiter::Daemon(Standing::Idle)).is_none());
        let _kept = watchers.waits(Waiter::Daemon(Standing::Kept));
        assert_eq!((standing(), shown()), (Standing::Idle, false));
        let _far = watchers.waits(Waiter::Daemon(Standing::Window));
        assert_eq!((standing(), shown()), (Standing::Idle, true));

        let watchers = Watchers::default();
        let standing = || *watchers.standing.borrow();
        let shown = || *watchers.shown.borrow();
        let _client = watchers.waits(Waiter::Client(ClientWaiter::Client));
        assert_eq!((standing(), shown()), (Standing::Kept, false));
        let _window = watchers.waits(Waiter::Client(ClientWaiter::Window));
        assert_eq!((standing(), shown()), (Standing::Window, true));
        let _another = watchers.waits(Waiter::Client(ClientWaiter::Client));
        assert_eq!(standing(), Standing::Window);

        let watchers = Watchers::default();
        let standing = || *watchers.standing.borrow();
        let shown = || *watchers.shown.borrow();
        let _stays = watchers.waits(Waiter::Client(ClientWaiter::Stays));
        assert_eq!(
            (standing(), shown()),
            (Standing::Kept, false),
            "a client that stays keeps luned as any client does"
        );
    }

    #[test]
    fn an_open_stream_keeps_luned_from_being_alone_until_it_closes() {
        let watchers = Arc::new(Watchers::default());
        assert!(!watchers.streams.looked());

        let open = Counted::on(Arc::clone(&watchers), tokio_stream::pending::<()>());
        assert!(watchers.streams.looked());
        assert!(watchers.streams.looked(), "a stream still open keeps it");
        drop(open);
        assert!(!watchers.streams.looked());

        drop(Counted::on(
            Arc::clone(&watchers),
            tokio_stream::pending::<()>(),
        ));
        assert!(
            watchers.streams.looked(),
            "a stream that closed between looks is seen by the next"
        );
        assert!(!watchers.streams.looked());
    }

    #[test]
    fn luned_is_alone_from_the_first_look_that_finds_nothing_keeping_it() {
        let start = Instant::now();
        let at = |secs| start + Duration::from_secs(secs);
        let mut alone = Alone::default();
        assert_eq!(alone.saw(true, at(0)), Some(Duration::ZERO));
        assert_eq!(alone.saw(true, at(20)), Some(Duration::from_secs(20)));
        assert_eq!(alone.saw(false, at(25)), None);
        assert_eq!(alone.saw(true, at(40)), Some(Duration::ZERO));
        assert_eq!(alone.saw(true, at(69)), Some(Duration::from_secs(29)));
        assert_eq!(alone.saw(true, at(70)), Some(Duration::from_secs(30)));
    }

    #[test]
    fn a_turn_whose_runner_failed_does_not_end_well() {
        let runtime = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .unwrap();
        let ended: Vec<_> = runtime.block_on(async {
            let steps = talked(
                Arc::new(SessionModes::in_memory()),
                AskMode::General,
                None,
                |_, hear| {
                    hear(Step::Said("Looking.".to_owned()));
                    panic!("the runner of the turn fails");
                },
            );
            steps.collect().await
        });
        let [Ok(heard), Err(failed)] = ended.as_slice() else {
            panic!("{ended:?}");
        };
        assert_eq!(*heard, Step::Said("Looking.".to_owned()).answer());
        assert_eq!(
            (failed.code(), failed.message()),
            (Code::Internal, UNTALKED)
        );
    }

    fn host_with(
        core: mpsc::SyncSender<super::Command>,
        automations: mpsc::SyncSender<crate::automations::Command>,
    ) -> Host {
        let (layouts, _layouts_rx) = mpsc::sync_channel(1);
        let (flows, _flows_rx) = mpsc::sync_channel(1);
        let (review_watch, _review_watch_rx) = mpsc::sync_channel(1);
        let (orchestrators, _orchestrators_rx) = mpsc::sync_channel(1);
        let bridges = Arc::default();
        let forwards = Arc::new(crate::forwards::Forwards::new(
            Arc::clone(&bridges),
            core.clone(),
            Arc::default(),
        ));
        Host {
            started: SystemTime::now(),
            machine: None,
            folders: crate::transcripts::Folders::default(),
            core,
            watchers: Arc::default(),
            bridges,
            layouts,
            flows,
            review_watch,
            orchestrators,
            automations,
            talk: crate::talk::TalkHandle::disconnected(),
            listings: Arc::default(),
            git_refresher: crate::git::Refresher::disconnected(),
            github_wake: crate::github::Wake::disconnected(),
            ask_sessions: Arc::new(SessionModes::in_memory()),
            chat_turns: Arc::default(),
            hardware: Arc::default(),
            cloning: Arc::default(),
            promoting: Arc::default(),
            ack_posts: Arc::default(),
            forwards,
            sessions: Arc::default(),
            push_devices: Arc::new(push_devices::PushDeviceStore::in_memory()),
            devices_file: None,
            pairing: Arc::new(pairing::PairingManager::new()),
            tailnet_state: Arc::new(tailnet::TailnetState::default()),
            tailnet_wake: Arc::new(tokio::sync::Notify::new()),
        }
    }

    #[test]
    fn a_watch_timeout_answers_unchanged_only_after_the_core_parked_it() {
        let runtime = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .unwrap();
        runtime.block_on(async {
            let wake = || mpsc::sync_channel(1).0;
            let host = host_with(
                core::start(Wakes {
                    git: wake(),
                    github: wake(),
                    projects: wake(),
                })
                .unwrap(),
                mpsc::sync_channel(1).0,
            );
            let first = host
                .watch_changes(Request::new(WatchChangesRequest {
                    after: None,
                    waiter: api::ClientWaiter::Window.into(),
                }))
                .await
                .unwrap()
                .into_inner();
            let version = first.read_host().unwrap().version();
            let first_local = host
                .watch_local_changes(Request::new(WatchLocalChangesRequest {
                    after: None,
                    standing: api::DaemonStanding::Kept.into(),
                }))
                .await
                .unwrap()
                .into_inner();
            let local_version = first_local.read_host().unwrap().version();

            let zero_all = host
                .watch_changes(Request::new(WatchChangesRequest {
                    after: Some(Version { pid: 0, seq: 0 }),
                    waiter: api::ClientWaiter::Window.into(),
                }))
                .await
                .unwrap_err();
            assert_eq!(zero_all.code(), Code::InvalidArgument);
            let zero_local = host
                .watch_local_changes(Request::new(WatchLocalChangesRequest {
                    after: Some(LocalVersion { pid: 0, seq: 0 }),
                    standing: api::DaemonStanding::Kept.into(),
                }))
                .await
                .unwrap_err();
            assert_eq!(zero_local.code(), Code::InvalidArgument);
            let unspecified_waiter = host
                .watch_changes(Request::new(WatchChangesRequest {
                    after: None,
                    waiter: api::ClientWaiter::Unspecified.into(),
                }))
                .await
                .unwrap_err();
            assert_eq!(unspecified_waiter.code(), Code::InvalidArgument);
            let unspecified_standing = host
                .watch_local_changes(Request::new(WatchLocalChangesRequest {
                    after: None,
                    standing: api::DaemonStanding::Unspecified.into(),
                }))
                .await
                .unwrap_err();
            assert_eq!(unspecified_standing.code(), Code::InvalidArgument);

            let (wedged_tx, _wedged_rx) = mpsc::sync_channel(3);
            let wedged = host_with(wedged_tx, mpsc::sync_channel(1).0);
            let asked = Version { pid: 1, seq: 0 };
            let asked_local = LocalVersion { pid: 1, seq: 0 };

            let (timed_out, stalled, local_timed_out, local_stalled) = tokio::join!(
                host.watch_changes(Request::new(WatchChangesRequest {
                    after: Some(version.to_api()),
                    waiter: api::ClientWaiter::Window.into(),
                })),
                wedged.watch_changes(Request::new(WatchChangesRequest {
                    after: Some(asked),
                    waiter: api::ClientWaiter::Window.into(),
                })),
                host.watch_local_changes(Request::new(WatchLocalChangesRequest {
                    after: Some(local_version.to_api()),
                    standing: api::DaemonStanding::Kept.into(),
                })),
                wedged.watch_local_changes(Request::new(WatchLocalChangesRequest {
                    after: Some(asked_local),
                    standing: api::DaemonStanding::Kept.into(),
                })),
            );
            assert_eq!(
                timed_out.unwrap().into_inner().answer,
                Some(Answer::Unchanged(version.to_api()))
            );
            assert_eq!(stalled.unwrap_err().code(), Code::DeadlineExceeded);
            assert_eq!(
                local_timed_out.unwrap().into_inner().answer,
                Some(LocalAnswer::Unchanged(local_version.to_api()))
            );
            assert_eq!(local_stalled.unwrap_err().code(), Code::DeadlineExceeded);

            let retired = host
                .watch(Request::new(WatchRequest::default()))
                .await
                .unwrap_err();
            assert_eq!(retired.code(), Code::Unimplemented);
            assert!(
                retired.message().contains("WatchChanges"),
                "unexpected message: {}",
                retired.message()
            );

            let retired_file_issue = host
                .file_issue(Request::new(api::FileIssueRequest::default()))
                .await
                .err()
                .expect("FileIssue is retired");
            assert_eq!(retired_file_issue.code(), Code::Unimplemented);
            assert!(
                retired_file_issue.message().contains("DraftIssue")
                    && retired_file_issue.message().contains("CreateIssue"),
                "unexpected message: {}",
                retired_file_issue.message()
            );

            let retired_add = host
                .add_overnight_queue(Request::new(api::AddOvernightQueueRequest {}))
                .await
                .unwrap_err();
            assert_eq!(retired_add.code(), Code::Unimplemented);
            assert!(
                retired_add.message().contains("lune talk queue add"),
                "unexpected message: {}",
                retired_add.message()
            );
        });
    }

    #[test]
    fn bridged_rebase_stream_cancels_upstream_on_drop_and_syncs_status_refresh() {
        use std::num::NonZeroU32;
        use std::pin::Pin;
        use std::task::Poll;

        use lune_protocol::watch::LocalVersion as ProtocolLocalVersion;
        use tokio_stream::Stream as _;
        use tokio_stream::wrappers::ReceiverStream;

        use crate::api::RebaseResponse;
        use crate::api::rebase_response::{Came as Told, StatusRefresh as RefreshTold};
        use crate::remote::{Bridges, Destination, TestBridge};

        let runtime = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .unwrap();
        runtime.block_on(async {
            let far: Destination = "far".parse().unwrap();
            let bridges = Arc::new(Bridges::default());
            let watchers = Arc::new(Watchers::default());
            let target = ProtocolLocalVersion::new(NonZeroU32::new(7).unwrap(), 3);
            let response_with = |refresh| RebaseResponse {
                branch: "fix".to_owned(),
                onto: "origin/main".to_owned(),
                came: Some(Told::Already(())),
                status_refresh: Some(refresh),
            };

            let (tx, rx) = tokio::sync::mpsc::channel(1);
            let synced = sync_bridged_rebase(
                Arc::clone(&bridges),
                Arc::clone(&watchers),
                far.clone(),
                ReceiverStream::new(rx),
                Duration::from_secs(5),
            );
            assert!(!tx.is_closed());
            drop(synced);
            assert!(
                tx.is_closed(),
                "dropping bridged rebase stream drops the upstream stream immediately"
            );

            let bridge = TestBridge::new(Arc::clone(&bridges), far.clone());
            let (tx, rx) = tokio::sync::mpsc::channel(1);
            tx.send(Ok(response_with(RefreshTold::RefreshedAt(target.to_api()))))
                .await
                .unwrap();
            let mut synced = sync_bridged_rebase(
                Arc::clone(&bridges),
                Arc::clone(&watchers),
                far.clone(),
                ReceiverStream::new(rx),
                Duration::from_secs(5),
            );
            let first =
                std::future::poll_fn(|cx| Poll::Ready(Pin::new(&mut synced).poll_next(cx))).await;
            assert!(first.is_pending());
            assert_eq!(*watchers.standing.borrow(), Standing::Kept);
            assert_eq!(watchers.clients.waiting(), 1);
            assert!(!tx.is_closed());
            drop(synced);
            assert!(
                tx.is_closed(),
                "dropping bridged rebase while waiting for cache drops the upstream stream"
            );
            assert_eq!(
                watchers.clients.waiting(),
                0,
                "dropping bridged rebase releases the client watcher guard"
            );

            let (tx, rx) = tokio::sync::mpsc::channel(1);
            tx.send(Ok(response_with(RefreshTold::RefreshedAt(LocalVersion {
                pid: 0,
                seq: 1,
            }))))
            .await
            .unwrap();
            let mut synced = sync_bridged_rebase(
                Arc::clone(&bridges),
                Arc::clone(&watchers),
                far.clone(),
                ReceiverStream::new(rx),
                Duration::from_secs(5),
            );
            let err = synced.next().await.unwrap().unwrap_err();
            assert_eq!(err.code(), Code::Internal);
            assert!(
                err.message().starts_with("invalid rebase refresh version:"),
                "{}",
                err.message()
            );
            assert!(
                !err.message().contains("far:"),
                "bridged status error does not duplicate the destination prefix: {}",
                err.message()
            );
            assert!(tx.is_closed());
            assert!(synced.next().await.is_none());

            let (tx, rx) = tokio::sync::mpsc::channel(1);
            tx.send(Ok(response_with(RefreshTold::RefreshedAt(target.to_api()))))
                .await
                .unwrap();
            let mut synced = sync_bridged_rebase(
                Arc::clone(&bridges),
                Arc::clone(&watchers),
                far.clone(),
                ReceiverStream::new(rx),
                Duration::from_secs(5),
            );
            let pending =
                std::future::poll_fn(|cx| Poll::Ready(Pin::new(&mut synced).poll_next(cx))).await;
            assert!(pending.is_pending());
            assert_eq!(watchers.clients.waiting(), 1);
            bridge.synced(Some(target));
            let delivered = synced.next().await.unwrap().unwrap();
            assert_eq!(
                delivered.status_refresh,
                Some(RefreshTold::RefreshedAt(target.to_api()))
            );
            assert_eq!(watchers.clients.waiting(), 0);
            drop(tx);
            assert!(synced.next().await.is_none());

            let later = ProtocolLocalVersion::new(NonZeroU32::new(7).unwrap(), 4);
            let (tx, rx) = tokio::sync::mpsc::channel(1);
            tx.send(Ok(response_with(RefreshTold::RefreshedAt(later.to_api()))))
                .await
                .unwrap();
            let mut synced = sync_bridged_rebase(
                Arc::clone(&bridges),
                Arc::clone(&watchers),
                far,
                ReceiverStream::new(rx),
                Duration::from_secs(5),
            );
            let pending =
                std::future::poll_fn(|cx| Poll::Ready(Pin::new(&mut synced).poll_next(cx))).await;
            assert!(pending.is_pending());
            assert_eq!(watchers.clients.waiting(), 1);
            drop(bridge);
            let stale = synced.next().await.unwrap().unwrap();
            assert_eq!(stale.status_refresh, Some(RefreshTold::Stale(())));
            assert_eq!(watchers.clients.waiting(), 0);
        });
    }

    #[test]
    fn ended_by_forwards_or_drops_copies_according_to_its_policy() {
        use tokio::sync::oneshot;

        use super::{Copies, ToViewer, ended_by};
        use crate::mux::own::api::{self as mux, to_viewer::Event};

        let runtime = tokio::runtime::Builder::new_current_thread()
            .build()
            .unwrap();
        runtime.block_on(async {
            let copied = Ok(ToViewer {
                event: Some(Event::Copied(mux::Copied {
                    terminal: None,
                    text: "secret".to_owned(),
                })),
            });
            let closed = Ok(ToViewer {
                event: Some(Event::Closed(mux::Closed { terminal: None })),
            });
            let events = || vec![copied.clone(), closed.clone()];

            let (_tx, rx) = oneshot::channel();
            let forwarded: Vec<_> = ended_by(tokio_stream::iter(events()), rx, Copies::Forward)
                .collect()
                .await;
            assert_eq!(forwarded.len(), 2);

            let (_tx, rx) = oneshot::channel();
            let dropped: Vec<_> = ended_by(tokio_stream::iter(events()), rx, Copies::Drop)
                .collect()
                .await;
            assert_eq!(dropped.len(), 1);
            assert!(matches!(
                dropped[0].as_ref().unwrap().event,
                Some(Event::Closed(_))
            ));
        });
    }

    #[test]
    fn older_daemons_see_no_start_entry_when_they_cannot_honor_the_effort() {
        use lune_domain::agent::FlowHarness;
        use lune_domain::flows::{
            AskedDependency, AskedTerms, FlowMode, HoldReason, ShipReviewSkills, StartLandHold,
            start_request,
        };
        use lune_domain::projects::WorktreeId;
        use prost::Message as _;

        #[derive(Clone, PartialEq, prost::Message)]
        struct LegacyStart {
            #[prost(string, optional, tag = "6")]
            implement_prompt: Option<String>,
            #[prost(message, optional, tag = "7")]
            pull_request: Option<()>,
        }

        for prompt in [None, Some("fix it".to_owned())] {
            for effort in [None, Some("high".parse().unwrap())] {
                let request = start_request(
                    WorktreeId::of(1).unwrap(),
                    FlowMode::Unattended,
                    FlowHarness::Codex,
                    None,
                    prompt.clone(),
                    &ShipReviewSkills::Default,
                    effort,
                    &AskedTerms::default(),
                );
                let bytes = request.encode_to_vec();
                assert_eq!(
                    api::StartFlowRequest::decode(bytes.as_slice()).unwrap(),
                    request
                );
                let legacy = LegacyStart::decode(bytes.as_slice()).unwrap();
                if effort.is_some() {
                    assert_eq!(legacy, LegacyStart::default());
                } else {
                    assert_eq!(legacy.implement_prompt, prompt);
                    assert_eq!(legacy.pull_request.is_some(), prompt.is_none());
                }
            }
            let on_pull = AskedDependency::Pr(
                lune_protocol::github::PullPage::parse("https://github.com/acme/repo/pull/7")
                    .unwrap(),
            );
            let on_number = AskedDependency::PrNumber(std::num::NonZeroU32::new(7).unwrap());
            let on_worktree = AskedDependency::Worktree(WorktreeId::of(2).unwrap());
            let held = |hold: StartLandHold| AskedTerms {
                land_hold: Some(hold),
                ..AskedTerms::default()
            };
            let reason = HoldReason::parse("waiting for deploy").unwrap();
            for terms in [
                held(StartLandHold::Manual(None)),
                held(StartLandHold::Manual(Some(reason.clone()))),
                held(StartLandHold::After(on_pull.clone())),
                held(StartLandHold::After(on_number.clone())),
                held(StartLandHold::After(on_worktree.clone())),
                AskedTerms {
                    first: true,
                    ..AskedTerms::default()
                },
                AskedTerms {
                    land_hold: Some(StartLandHold::Manual(Some(reason))),
                    start_after: Some(on_number),
                    first: false,
                },
                AskedTerms {
                    land_hold: Some(StartLandHold::After(on_pull)),
                    start_after: Some(on_worktree),
                    first: true,
                },
            ] {
                let held = start_request(
                    WorktreeId::of(1).unwrap(),
                    FlowMode::Unattended,
                    FlowHarness::ClaudeCode,
                    None,
                    prompt.clone(),
                    &ShipReviewSkills::Default,
                    Some("high".parse().unwrap()),
                    &terms,
                );
                let bytes = held.encode_to_vec();
                assert_eq!(
                    api::StartFlowRequest::decode(bytes.as_slice()).unwrap(),
                    held
                );
                assert_eq!(
                    LegacyStart::decode(bytes.as_slice()).unwrap(),
                    LegacyStart::default(),
                    "an older daemon refuses a start whose terms it cannot keep"
                );
                let asked = super::flow_terms::asked_start(held.entry.as_ref()).unwrap();
                assert_eq!(asked.terms, terms);
                assert_eq!(asked.prompt, prompt.as_deref());
                assert_eq!(asked.effort, Some("high"));
            }
        }
    }

    #[test]
    fn unsent_disconnected_bridge_mutations_report_failed_precondition() {
        use std::sync::mpsc;

        use crate::api::daemon_server::Daemon as _;
        use crate::api::{
            self, AnswerRequest, CloneRepositoryRequest, ControlFlowRequest, ListFlowsRequest,
            MakeWorktreeRequest, On, PruneRequest, RebaseRequest, StartFlowRequest, WaitingRequest,
        };

        let host = host_with(mpsc::sync_channel(1).0, mpsc::sync_channel(1).0);
        let far = || {
            Some(On {
                destination: "far".to_owned(),
            })
        };
        let runtime = tokio::runtime::Builder::new_current_thread()
            .build()
            .unwrap();
        runtime.block_on(async {
            let answer = host
                .answer(Request::new(AnswerRequest {
                    on: far(),
                    terminal: None,
                    shown: None,
                    answer: None,
                }))
                .await
                .unwrap_err();
            let start = |entry| {
                Request::new(StartFlowRequest {
                    on: far(),
                    worktree: 1,
                    flow_name: None,
                    mode: api::FlowMode::Interactive.into(),
                    harness: api::Harness::ClaudeCode.into(),
                    entry: Some(entry),
                    review_skills: None,
                })
            };
            for level in ["", "off", "bogus"] {
                let invalid = host
                    .start_flow(start(
                        api::start_flow_request::Entry::PullRequestWithEffort(level.to_owned()),
                    ))
                    .await
                    .unwrap_err();
                assert_eq!(invalid.code(), Code::InvalidArgument);
                assert!(invalid.message().contains("effort"), "{invalid}");
            }
            let start_flow = host
                .start_flow(start(api::start_flow_request::Entry::PullRequest(())))
                .await
                .unwrap_err();
            let control_flow = host
                .control_flow(Request::new(ControlFlowRequest {
                    on: far(),
                    worktree: 1,
                    control: api::FlowControl::Pause.into(),
                    harness: None,
                }))
                .await
                .unwrap_err();
            let make_worktree = host
                .make_worktree(Request::new(MakeWorktreeRequest {
                    on: far(),
                    project: 1,
                    branch: "feat".to_owned(),
                    opens: None,
                    folder: None,
                }))
                .await
                .err()
                .expect("disconnected bridge refuses make_worktree");
            let prune = host
                .prune(Request::new(PruneRequest {
                    on: far(),
                    dir: "/tmp/repo".to_owned(),
                    agreed: Vec::new(),
                }))
                .await
                .err()
                .expect("disconnected bridge refuses prune");
            let rebase = host
                .rebase(Request::new(RebaseRequest {
                    on: far(),
                    dir: "/tmp/repo".to_owned(),
                    branch: None,
                }))
                .await
                .err()
                .expect("disconnected bridge refuses rebase");
            let clone_repository = host
                .clone_repository(Request::new(CloneRepositoryRequest {
                    on: far(),
                    owner: "cashubtc".to_owned(),
                    name: "cdk".to_owned(),
                    opens: None,
                }))
                .await
                .err()
                .expect("disconnected bridge refuses clone_repository");
            for status in [
                answer,
                start_flow,
                control_flow,
                make_worktree,
                clone_repository,
                prune,
                rebase,
            ] {
                assert_eq!(status.code(), Code::FailedPrecondition, "{status:?}");
                assert_eq!(status.message(), "luned does not reach far now");
            }

            let waiting = host
                .waiting(Request::new(WaitingRequest {
                    on: far(),
                    terminal: None,
                }))
                .await
                .unwrap_err();
            let list_flows = host
                .list_flows(Request::new(ListFlowsRequest { on: far() }))
                .await
                .unwrap_err();
            for status in [waiting, list_flows] {
                assert_eq!(status.code(), Code::Unavailable, "{status:?}");
                assert_eq!(status.message(), "luned does not reach far now");
            }
        });
    }

    #[test]
    fn posting_ack_guard_rejects_duplicate_and_releases_on_drop() {
        use std::collections::HashSet;
        use std::sync::Mutex;

        use super::{AckSubmission, PostingAckGuard, Unposted};
        use crate::ack::{AckKind, PostKey};

        let active: Arc<Mutex<HashSet<PostKey>>> = Arc::default();
        let page = lune_protocol::github::PullPage::parse("https://github.com/owner/repo/pull/42")
            .unwrap();
        let head =
            lune_domain::flows::GitOid::parse("aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa").unwrap();
        let key = AckSubmission::new(page, head, AckKind::Ack, None).post_key();

        let guard = PostingAckGuard::try_acquire(&active, key.clone()).unwrap();
        let duplicate = PostingAckGuard::try_acquire(&active, key.clone());
        assert!(matches!(duplicate, Err(Unposted::Refused(_))));

        drop(guard);
        assert!(PostingAckGuard::try_acquire(&active, key).is_ok());
    }

    #[test]
    fn a_blocking_job_is_given_up_once_its_answer_is_dropped() {
        let runtime = tokio::runtime::Builder::new_current_thread()
            .build()
            .unwrap();
        let answered =
            runtime.block_on(super::blocking_while(|wanted| wanted.still().then_some(7)));
        assert_eq!(answered.unwrap(), 7);

        let (begun, begins) = tokio::sync::oneshot::channel();
        let (told, tells) = mpsc::channel();
        runtime.block_on(async {
            let asked = tokio::spawn(super::blocking_while(move |wanted| {
                begun.send(()).unwrap();
                told.send(wanted.wait_for(lune_waits::OUTLASTING)).unwrap();
                None::<()>
            }));
            begins.await.unwrap();
            asked.abort();
            assert!(asked.await.unwrap_err().is_cancelled());
        });
        assert!(!lune_waits::heard("the job hears it was given up", &tells));
    }

    #[test]
    fn ask_automations_returns_actor_reply() {
        let (tx, rx) = mpsc::sync_channel(1);
        let host = host_with(mpsc::sync_channel(1).0, tx);
        let responder = std::thread::spawn(move || {
            let command = rx.recv().unwrap();
            match command {
                crate::automations::Command::List { answer } => {
                    let _ = answer.send(Ok(api::ListAutomationsResponse { jobs: Vec::new() }));
                }
                _ => panic!("expected List command"),
            }
        });
        let runtime = tokio::runtime::Builder::new_current_thread()
            .build()
            .unwrap();
        let response = runtime
            .block_on(host.ask_automations(|answer| crate::automations::Command::List { answer }))
            .unwrap();
        assert_eq!(
            response.into_inner(),
            api::ListAutomationsResponse { jobs: Vec::new() }
        );
        responder.join().unwrap();
    }

    #[test]
    fn ask_automations_reports_stopped_actor_as_failed_precondition() {
        let (tx, rx) = mpsc::sync_channel(1);
        drop(rx);
        let host = host_with(mpsc::sync_channel(1).0, tx);
        let runtime = tokio::runtime::Builder::new_current_thread()
            .build()
            .unwrap();
        let status = runtime
            .block_on(host.ask_automations(|answer| crate::automations::Command::List { answer }))
            .unwrap_err();
        assert_eq!(status.code(), Code::FailedPrecondition);
        assert_eq!(status.message(), "automations actor stopped");
    }

    #[test]
    fn ask_automations_maps_domain_errors_to_tonic_statuses() {
        let (tx, rx) = mpsc::sync_channel(2);
        let host = host_with(mpsc::sync_channel(1).0, tx);
        let responder = std::thread::spawn(move || {
            match rx.recv().unwrap() {
                crate::automations::Command::Remove { target, answer } => {
                    assert_eq!(target, "bad");
                    let _ = answer.send(Err(crate::automations::AutomationError::Invalid(
                        "invalid target".to_owned(),
                    )));
                }
                _ => panic!("expected Remove command"),
            }
            match rx.recv().unwrap() {
                crate::automations::Command::RunNow { target, answer } => {
                    assert_eq!(target, "missing");
                    let _ = answer.send(Err(crate::automations::AutomationError::Precondition(
                        "automation not found".to_owned(),
                    )));
                }
                _ => panic!("expected RunNow command"),
            }
        });
        let runtime = tokio::runtime::Builder::new_current_thread()
            .build()
            .unwrap();
        runtime.block_on(async {
            let invalid = host
                .ask_automations(|answer| crate::automations::Command::Remove {
                    target: "bad".to_owned(),
                    answer,
                })
                .await
                .unwrap_err();
            assert_eq!(invalid.code(), Code::InvalidArgument);
            assert_eq!(invalid.message(), "invalid target");

            let precondition = host
                .ask_automations(|answer| crate::automations::Command::RunNow {
                    target: "missing".to_owned(),
                    answer,
                })
                .await
                .unwrap_err();
            assert_eq!(precondition.code(), Code::FailedPrecondition);
            assert_eq!(precondition.message(), "automation not found");
        });
        responder.join().unwrap();
    }

    #[test]
    fn show_automation_run_forwards_command_to_automations_actor() {
        let (tx, rx) = mpsc::sync_channel(1);
        let host = host_with(mpsc::sync_channel(1).0, tx);
        let expected_run = api::AutomationRun {
            id: "run-old-42".to_owned(),
            job_id: "job-1".to_owned(),
            job_name: "daily".to_owned(),
            timezone: Some("America/New_York".to_owned()),
            ..api::AutomationRun::default()
        };
        let reply_run = expected_run.clone();
        let responder = std::thread::spawn(move || match rx.recv().unwrap() {
            crate::automations::Command::ShowRun { run_id, answer } => {
                assert_eq!(run_id.as_str(), "run-old-42");
                let _ = answer.send(Ok(api::ShowAutomationRunResponse {
                    run: Some(reply_run),
                }));
            }
            _ => panic!("expected ShowRun command"),
        });
        let runtime = tokio::runtime::Builder::new_current_thread()
            .build()
            .unwrap();
        let blank = runtime
            .block_on(super::Daemon::show_automation_run(
                &host,
                Request::new(api::ShowAutomationRunRequest {
                    on: None,
                    run_id: "   ".to_owned(),
                }),
            ))
            .unwrap_err();
        assert_eq!(blank.code(), Code::InvalidArgument);
        let response = runtime
            .block_on(super::Daemon::show_automation_run(
                &host,
                Request::new(api::ShowAutomationRunRequest {
                    on: None,
                    run_id: "  run-old-42  ".to_owned(),
                }),
            ))
            .unwrap()
            .into_inner();
        assert_eq!(response.run, Some(expected_run));
        responder.join().unwrap();
    }

    #[test]
    fn parse_flow_harness_maps_valid_custom_and_unknown_values() {
        assert_eq!(
            super::parse_flow_harness(api::Harness::Unspecified.into()).unwrap(),
            lune_domain::agent::FlowHarness::ClaudeCode
        );
        assert_eq!(
            super::parse_flow_harness(api::Harness::ClaudeCode.into()).unwrap(),
            lune_domain::agent::FlowHarness::ClaudeCode
        );
        assert_eq!(
            super::parse_flow_harness(api::Harness::Pi.into()).unwrap(),
            lune_domain::agent::FlowHarness::Pi
        );
        assert_eq!(
            super::parse_flow_harness(api::Harness::Antigravity.into()).unwrap(),
            lune_domain::agent::FlowHarness::Antigravity
        );
        assert_eq!(
            super::parse_flow_harness(api::Harness::Codex.into()).unwrap(),
            lune_domain::agent::FlowHarness::Codex
        );

        let custom =
            Status::from(super::parse_flow_harness(api::Harness::Custom.into()).unwrap_err());
        assert_eq!(custom.code(), Code::FailedPrecondition);
        assert_eq!(custom.message(), "custom agents do not run flows");

        let unknown = Status::from(super::parse_flow_harness(999).unwrap_err());
        assert_eq!(unknown.code(), Code::InvalidArgument);
        assert_eq!(unknown.message(), "harness: unknown harness");
    }

    #[test]
    fn ask_orchestrators_returns_actor_reply() {
        let (tx, rx) = mpsc::sync_channel(1);
        let host = Host {
            orchestrators: tx,
            ..host_with(mpsc::sync_channel(1).0, mpsc::sync_channel(1).0)
        };
        let responder = std::thread::spawn(move || {
            let command = rx.recv().unwrap();
            match command {
                crate::orchestrators::Command::List { answer } => {
                    let _ = answer.send(Ok(api::ListOrchestratorsResponse::default()));
                }
                _ => panic!("expected List command"),
            }
        });
        let runtime = tokio::runtime::Builder::new_current_thread()
            .build()
            .unwrap();
        let response = runtime
            .block_on(
                host.ask_orchestrators(|answer| crate::orchestrators::Command::List { answer }),
            )
            .unwrap();
        assert_eq!(
            response.into_inner(),
            api::ListOrchestratorsResponse::default()
        );
        responder.join().unwrap();
    }

    #[test]
    fn ask_orchestrators_reports_stopped_actor_as_failed_precondition() {
        let (tx, rx) = mpsc::sync_channel(1);
        drop(rx);
        let host = Host {
            orchestrators: tx,
            ..host_with(mpsc::sync_channel(1).0, mpsc::sync_channel(1).0)
        };
        let runtime = tokio::runtime::Builder::new_current_thread()
            .build()
            .unwrap();
        let status = runtime
            .block_on(
                host.ask_orchestrators(|answer| crate::orchestrators::Command::List { answer }),
            )
            .unwrap_err();
        assert_eq!(status.code(), Code::FailedPrecondition);
        assert_eq!(status.message(), "orchestrators actor stopped");
    }

    #[test]
    fn ask_orchestrators_maps_inner_error_to_failed_precondition() {
        let (tx, rx) = mpsc::sync_channel(1);
        let host = Host {
            orchestrators: tx,
            ..host_with(mpsc::sync_channel(1).0, mpsc::sync_channel(1).0)
        };
        let responder = std::thread::spawn(move || match rx.recv().unwrap() {
            crate::orchestrators::Command::List { answer } => {
                let _ = answer.send(Err("orchestrator unavailable".to_owned()));
            }
            _ => panic!("expected List command"),
        });
        let runtime = tokio::runtime::Builder::new_current_thread()
            .build()
            .unwrap();
        let status = runtime
            .block_on(
                host.ask_orchestrators(|answer| crate::orchestrators::Command::List { answer }),
            )
            .unwrap_err();
        assert_eq!(status.code(), Code::FailedPrecondition);
        assert_eq!(status.message(), "orchestrator unavailable");
        responder.join().unwrap();
    }

    #[test]
    fn start_flow_response_wraps_reply_and_maps_errors() {
        let (tx, rx) = mpsc::sync_channel(2);
        let host = Host {
            flows: tx,
            ..host_with(mpsc::sync_channel(1).0, mpsc::sync_channel(1).0)
        };
        let expected = api::FlowSummary {
            worktree: 7,
            ..api::FlowSummary::default()
        };
        let reply = expected.clone();
        let responder = std::thread::spawn(move || {
            match rx.recv().unwrap() {
                crate::flows::Command::Start { answer, .. } => {
                    let _ = answer.send(Ok(reply));
                }
                _ => panic!("expected Start command"),
            }
            match rx.recv().unwrap() {
                crate::flows::Command::Start { answer, .. } => {
                    let _ = answer.send(Err("flow already running".to_owned()));
                }
                _ => panic!("expected Start command"),
            }
        });
        let runtime = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .unwrap();
        let sample_start = |answer| crate::flows::Command::Start {
            worktree: lune_domain::projects::WorktreeId::of(7).unwrap(),
            folder: crate::layouts::Rooted {
                dir: lune_domain::projects::Dir::parse("/tmp/repo").unwrap(),
                project: lune_domain::projects::ProjectId::of(1).unwrap(),
                revision: crate::projects::Revision::default(),
            },
            flow_name: None,
            mode: lune_domain::flows::FlowMode::Interactive,
            harness: lune_domain::agent::FlowHarness::ClaudeCode,
            entry: lune_domain::flows::FlowEntry::PullRequest,
            review_skills: lune_domain::flows::ShipReviewSkills::Default,
            effort: None,
            terms: lune_domain::flows::StartTerms::default(),
            answer,
        };
        runtime.block_on(async {
            let started = host
                .start_flow_response(move |_layouts, flows| super::ask_flows(flows, sample_start))
                .await
                .unwrap();
            assert_eq!(
                started.into_inner(),
                api::FlowStateResponse {
                    flow: Some(expected),
                }
            );

            let failed = host
                .start_flow_response(move |_layouts, flows| super::ask_flows(flows, sample_start))
                .await
                .unwrap_err();
            assert_eq!(failed.code(), Code::FailedPrecondition);
            assert_eq!(failed.message(), "flow already running");
        });
        responder.join().unwrap();

        let (stopped_tx, stopped_rx) = mpsc::sync_channel(1);
        drop(stopped_rx);
        let stopped_host = Host {
            flows: stopped_tx,
            ..host_with(mpsc::sync_channel(1).0, mpsc::sync_channel(1).0)
        };
        let stopped =
            runtime
                .block_on(stopped_host.start_flow_response(move |_layouts, flows| {
                    super::ask_flows(flows, sample_start)
                }))
                .unwrap_err();
        assert_eq!(stopped.code(), Code::Unavailable);
        assert_eq!(stopped.message(), "the flows actor has stopped");
    }

    #[test]
    fn git_stage_and_git_commit_return_before_delayed_watcher_finishes() {
        use std::fs;
        use std::time::Duration;

        use lune_domain::projects::Dir;
        use tokio_stream::StreamExt as _;

        use crate::source_control::{self, StageChange, StageTarget};

        let temp = tempfile::tempdir().unwrap();
        let repo = fs::canonicalize(temp.path()).unwrap();
        let run_git = |command: &'static str, flags: &[&'static str], names: &[&str]| {
            let mut cmd = crate::git::Git::at(&repo, command);
            cmd.args(flags.iter().copied());
            let ran = if names.is_empty() {
                cmd.run(Duration::from_secs(10))
            } else {
                cmd.named(names.iter().copied())
                    .run(Duration::from_secs(10))
            }
            .expect("git runs");
            ran.answer()
                .unwrap_or_else(|why| panic!("git {command} {flags:?} {names:?} failed: {why}"));
        };
        run_git("init", &["-q", "-b", "main"], &[]);
        run_git("config", &["user.name"], &["Lune"]);
        run_git("config", &["user.email"], &["lune@example.com"]);
        fs::write(repo.join("seed.txt"), "seed\n").unwrap();
        run_git("add", &[], &["seed.txt"]);
        run_git("commit", &["-q", "-m", "init"], &[]);

        let core = core::start(Wakes {
            git: mpsc::sync_channel(1).0,
            github: mpsc::sync_channel(1).0,
            projects: mpsc::sync_channel(1).0,
        })
        .unwrap();
        let (git_refresher, pending) = crate::git::Refresher::stalled();
        let host = Host {
            git_refresher,
            github_wake: crate::github::Wake::disconnected(),
            ..host_with(core, mpsc::sync_channel(1).0)
        };

        let dir = Dir::parse(repo.to_str().unwrap()).unwrap();
        let runtime = tokio::runtime::Builder::new_multi_thread()
            .enable_all()
            .build()
            .unwrap();
        runtime.block_on(async {
            fs::write(repo.join("fast.txt"), "one\n").unwrap();
            let staged = host
                .git_stage(Request::new(source_control::stage_request(
                    None,
                    &dir,
                    StageTarget::All,
                    StageChange::Stage,
                )))
                .await
                .unwrap()
                .into_inner();
            assert_eq!(staged.files.len(), 1);
            assert_eq!(pending.recv_nudge(), dir);

            let mut commit_stream = host
                .git_commit(Request::new(source_control::commit_request(
                    None,
                    &dir,
                    "nudge commit".to_owned(),
                    false,
                )))
                .await
                .unwrap()
                .into_inner();
            let committed = commit_stream.next().await.unwrap().unwrap();
            assert_ne!(committed.oid, "");
            assert_eq!(pending.recv_nudge(), dir);
        });
    }

    #[test]
    fn register_push_device_rejects_non_allowlisted_peers_and_persists_0600() {
        use std::os::unix::fs::PermissionsExt as _;

        let dir = tempfile::tempdir().unwrap();
        let devices_path = dir.path().join(devices::FILE);
        fs::write(&devices_path, "nAllowed1CNTRL my-iphone\n").unwrap();
        fs::set_permissions(&devices_path, fs::Permissions::from_mode(0o600)).unwrap();

        let push_path = dir.path().join(push_devices::FILE);
        let store = Arc::new(push_devices::PushDeviceStore::open_at(push_path.clone()));

        let (core, _core_rx) = mpsc::sync_channel(1);
        let (layouts, _layouts_rx) = mpsc::sync_channel(1);
        let host = Host {
            push_devices: Arc::clone(&store),
            devices_file: Some(devices_path),
            ..host_with(core, layouts)
        };

        let token = "a".repeat(64);
        let runtime = tokio::runtime::Builder::new_multi_thread()
            .enable_all()
            .build()
            .unwrap();
        runtime.block_on(async {
            let no_peer = Request::new(api::RegisterPushDeviceRequest {
                token: token.clone(),
                environment: api::PushEnvironment::Production as i32,
                bundle_id: push_devices::DEFAULT_BUNDLE_ID.to_owned(),
            });
            let err = host.register_push_device(no_peer).await.unwrap_err();
            assert_eq!(err.code(), Code::PermissionDenied);

            let mut stranger = Request::new(api::RegisterPushDeviceRequest {
                token: token.clone(),
                environment: api::PushEnvironment::Production as i32,
                bundle_id: push_devices::DEFAULT_BUNDLE_ID.to_owned(),
            });
            stranger
                .extensions_mut()
                .insert(tailnet::TailnetConnectInfo::for_test(
                    devices::DeviceId::try_from("nStranger2CNTRL".to_owned()).unwrap(),
                ));
            let err = host.register_push_device(stranger).await.unwrap_err();
            assert_eq!(err.code(), Code::PermissionDenied);
            assert_eq!(store.snapshot().len(), 0);

            let mut unspecified = Request::new(api::RegisterPushDeviceRequest {
                token: token.clone(),
                environment: api::PushEnvironment::Unspecified as i32,
                bundle_id: push_devices::DEFAULT_BUNDLE_ID.to_owned(),
            });
            unspecified
                .extensions_mut()
                .insert(tailnet::TailnetConnectInfo::for_test(
                    devices::DeviceId::try_from("nAllowed1CNTRL".to_owned()).unwrap(),
                ));
            let err = host.register_push_device(unspecified).await.unwrap_err();
            assert_eq!(err.code(), Code::InvalidArgument);
            assert_eq!(store.snapshot().len(), 0);

            let mut allowed = Request::new(api::RegisterPushDeviceRequest {
                token: token.clone(),
                environment: api::PushEnvironment::Sandbox as i32,
                bundle_id: push_devices::DEFAULT_BUNDLE_ID.to_owned(),
            });
            allowed
                .extensions_mut()
                .insert(tailnet::TailnetConnectInfo::for_test(
                    devices::DeviceId::try_from("nAllowed1CNTRL".to_owned()).unwrap(),
                ));
            host.register_push_device(allowed).await.unwrap();

            let mode = fs::metadata(&push_path).unwrap().permissions().mode() & 0o777;
            assert_eq!(mode, 0o600);
            let regs = store.snapshot();
            assert_eq!(regs.len(), 1);
            assert_eq!(regs[0].environment, push_devices::PushEnvironment::Sandbox);

            let mut unreg = Request::new(api::UnregisterPushDeviceRequest {
                token: token.clone(),
            });
            unreg
                .extensions_mut()
                .insert(tailnet::TailnetConnectInfo::for_test(
                    devices::DeviceId::try_from("nAllowed1CNTRL".to_owned()).unwrap(),
                ));
            host.unregister_push_device(unreg).await.unwrap();
            assert_eq!(store.snapshot().len(), 0);

            let (no_file_core, _rx1) = mpsc::sync_channel(1);
            let (no_file_layouts, _rx2) = mpsc::sync_channel(1);
            let host_without_allowlist = Host {
                devices_file: None,
                ..host_with(no_file_core, no_file_layouts)
            };
            let mut req = Request::new(api::RegisterPushDeviceRequest {
                token,
                environment: api::PushEnvironment::Production as i32,
                bundle_id: push_devices::DEFAULT_BUNDLE_ID.to_owned(),
            });
            req.extensions_mut()
                .insert(tailnet::TailnetConnectInfo::for_test(
                    devices::DeviceId::try_from("nAllowed1CNTRL".to_owned()).unwrap(),
                ));
            let err = host_without_allowlist
                .register_push_device(req)
                .await
                .unwrap_err();
            assert_eq!(err.code(), Code::PermissionDenied);
        });
    }

    #[test]
    fn pairing_flow_claims_once_writes_0600_lists_and_revokes_with_push_cleanup() {
        use std::os::unix::fs::PermissionsExt as _;
        use tokio_stream::StreamExt as _;

        let dir = tempfile::tempdir().unwrap();
        let devices_path = dir.path().join(devices::FILE);
        let push_path = dir.path().join(push_devices::FILE);
        let store = Arc::new(push_devices::PushDeviceStore::open_at(push_path));
        let wake = Arc::new(tokio::sync::Notify::new());

        let (core, _core_rx) = mpsc::sync_channel(1);
        let (layouts, _layouts_rx) = mpsc::sync_channel(1);
        let host = Host {
            machine: Some(lune_protocol::machine::MachineId::of(0x0123_4567_89ab_cdef).unwrap()),
            push_devices: Arc::clone(&store),
            devices_file: Some(devices_path.clone()),
            tailnet_state: Arc::new(tailnet::TailnetState::with_host("desktop.tail1.ts.net")),
            tailnet_wake: Arc::clone(&wake),
            ..host_with(core, layouts)
        };

        let runtime = tokio::runtime::Builder::new_multi_thread()
            .enable_all()
            .build()
            .unwrap();
        runtime.block_on(async {
            let mut stream = host
                .start_pairing(Request::new(api::StartPairingRequest {}))
                .await
                .unwrap()
                .into_inner();
            let first = stream.next().await.unwrap().unwrap();
            let Some(api::start_pairing_response::Event::Started(started)) = first.event else {
                panic!("expected Started event");
            };
            assert_eq!(started.host, "desktop.tail1.ts.net");
            assert_eq!(started.ttl_seconds, pairing::TTL_SECONDS);

            let mut wrong = Request::new(api::ClaimPairingRequest {
                token: "wrong-token".to_owned(),
            });
            wrong
                .extensions_mut()
                .insert(tailnet::TailnetConnectInfo::for_pairing_test(
                    devices::DeviceId::try_from("nPhone9CNTRL".to_owned()).unwrap(),
                    "iphone.tail1.ts.net".to_owned(),
                ));
            let err = host.claim_pairing(wrong).await.unwrap_err();
            assert_eq!(err.code(), Code::PermissionDenied);
            assert!(!devices_path.exists());

            let no_peer = Request::new(api::ClaimPairingRequest {
                token: started.token.clone(),
            });
            let err = host.claim_pairing(no_peer).await.unwrap_err();
            assert_eq!(err.code(), Code::PermissionDenied);

            let mut claim = Request::new(api::ClaimPairingRequest {
                token: started.token.clone(),
            });
            claim
                .extensions_mut()
                .insert(tailnet::TailnetConnectInfo::for_pairing_test(
                    devices::DeviceId::try_from("nPhone9CNTRL".to_owned()).unwrap(),
                    "iphone.tail1.ts.net".to_owned(),
                ));
            let response = host.claim_pairing(claim).await.unwrap().into_inner();
            assert_eq!(response.host, "desktop.tail1.ts.net");
            assert_eq!(response.machine_id, "0123456789abcdef");

            let mode = fs::metadata(&devices_path).unwrap().permissions().mode() & 0o777;
            assert_eq!(mode, 0o600);

            let second = stream.next().await.unwrap().unwrap();
            let Some(api::start_pairing_response::Event::Claimed(claimed)) = second.event else {
                panic!("expected Claimed event");
            };
            assert_eq!(claimed.id, "nPhone9CNTRL");
            assert_eq!(claimed.label, "iphone.tail1.ts.net");

            let mut replay = Request::new(api::ClaimPairingRequest {
                token: started.token,
            });
            replay
                .extensions_mut()
                .insert(tailnet::TailnetConnectInfo::for_pairing_test(
                    devices::DeviceId::try_from("nOther2CNTRL".to_owned()).unwrap(),
                    "other.tail1.ts.net".to_owned(),
                ));
            let err = host.claim_pairing(replay).await.unwrap_err();
            assert_eq!(err.code(), Code::PermissionDenied);

            let listed = host
                .list_devices(Request::new(api::ListDevicesRequest {}))
                .await
                .unwrap()
                .into_inner();
            assert_eq!(listed.devices.len(), 1);
            assert_eq!(listed.devices[0].id, "nPhone9CNTRL");
            assert_eq!(listed.devices[0].label, "iphone.tail1.ts.net");

            store
                .register(
                    devices::DeviceId::try_from("nPhone9CNTRL".to_owned()).unwrap(),
                    push_devices::PushToken::parse(&"b".repeat(64)).unwrap(),
                    push_devices::PushEnvironment::Production,
                    None,
                )
                .unwrap();
            assert_eq!(store.snapshot().len(), 1);

            let notified = wake.notified();
            let revoked = host
                .revoke_device(Request::new(api::RevokeDeviceRequest {
                    id: "nPhone9CNTRL".to_owned(),
                }))
                .await
                .unwrap()
                .into_inner();
            assert!(revoked.removed);
            notified.await;

            assert_eq!(store.snapshot().len(), 0);
            let listed = host
                .list_devices(Request::new(api::ListDevicesRequest {}))
                .await
                .unwrap()
                .into_inner();
            assert_eq!(listed.devices, Vec::new());

            for idx in 0..devices::DEVICES_MAX {
                devices::add(
                    &devices_path,
                    &devices::DeviceId::try_from(format!("nFill{idx}CNTRL")).unwrap(),
                    "filled",
                )
                .unwrap();
            }
            let mut full_stream = host
                .start_pairing(Request::new(api::StartPairingRequest {}))
                .await
                .unwrap()
                .into_inner();
            let first_full = full_stream.next().await.unwrap().unwrap();
            let Some(api::start_pairing_response::Event::Started(started_full)) = first_full.event
            else {
                panic!("expected Started event");
            };
            let mut full_claim = Request::new(api::ClaimPairingRequest {
                token: started_full.token,
            });
            full_claim
                .extensions_mut()
                .insert(tailnet::TailnetConnectInfo::for_pairing_test(
                    devices::DeviceId::try_from("nOverflowCNTRL".to_owned()).unwrap(),
                    "overflow.tail1.ts.net".to_owned(),
                ));
            let err = host.claim_pairing(full_claim).await.unwrap_err();
            assert_eq!(err.code(), Code::ResourceExhausted);
            let stream_err = full_stream.next().await.unwrap().unwrap_err();
            assert_eq!(stream_err.code(), Code::FailedPrecondition);
            assert!(
                stream_err.message().contains("16"),
                "{}",
                stream_err.message()
            );
        });
    }

    #[test]
    fn cleanup_poll_runs_on_startup_and_periodic_ticks_reloads_config_and_skips_active_cleanups() {
        use std::os::unix::fs::PermissionsExt as _;
        use std::path::Path;
        use std::sync::Mutex;
        use std::time::{Duration, SystemTime};

        use lune_domain::projects::Dir;

        use super::{Command, LocalSnapshot, sweep_cleanup_poll};
        use crate::{api, flows, git, prunes};

        let scratch = tempfile::tempdir().unwrap();
        let scratch_path = scratch.path().canonicalize().unwrap();
        let repo = scratch_path.join("repo");
        let wt = scratch_path.join("wt-idle");
        let config_path = scratch_path.join("config.toml");

        let run_git = |cwd: &Path, args: &[&str]| {
            let output = git::scratch(cwd, args);
            assert!(output.is_ok(), "git {args:?}: {output:?}");
        };
        run_git(
            &scratch_path,
            &["init", "-q", "-b", "main", repo.to_str().unwrap()],
        );
        run_git(&repo, &["config", "user.email", "test@example.com"]);
        run_git(&repo, &["config", "user.name", "Test"]);
        fs::write(repo.join(".gitignore"), "node_modules/\n").unwrap();
        run_git(&repo, &["add", ".gitignore"]);
        run_git(&repo, &["commit", "-q", "-m", "init"]);
        run_git(
            &repo,
            &[
                "worktree",
                "add",
                "-q",
                "-b",
                "feat/idle",
                wt.to_str().unwrap(),
            ],
        );
        fs::create_dir_all(wt.join("node_modules/pkg")).unwrap();
        fs::write(wt.join("node_modules/pkg/index.js"), "1\n").unwrap();

        let repo_dir = Dir::parse(repo.to_str().unwrap()).unwrap();
        let repo_common = git::common_dir(&repo_dir).unwrap();

        let (core_tx, core_rx) = mpsc::sync_channel::<Command>(8);
        let core_repo = repo.to_str().unwrap().to_owned();
        let core_thread = std::thread::spawn(move || {
            while let Ok(command) = core_rx.recv() {
                if let Command::HostLocal(answer) = command {
                    let project = api::Project {
                        id: 1,
                        name: "repo".to_owned(),
                        dir: core_repo.clone(),
                        holds: Some(api::project::Holds::Clone(api::project::Clone::default())),
                        ..api::Project::default()
                    };
                    let projects = api::projects::Held::Kept(api::projects::Kept {
                        projects: vec![project],
                        ..api::projects::Kept::default()
                    });
                    let _ = answer.send(LocalSnapshot::for_test_projects(projects));
                }
            }
        });

        let active_state = Arc::new(Mutex::new(flows::ActiveCleanups::default()));
        let active_for_flows = Arc::clone(&active_state);
        let (flows_tx, flows_rx) = mpsc::sync_channel::<flows::Command>(8);
        let flows_thread = std::thread::spawn(move || {
            while let Ok(command) = flows_rx.recv() {
                if let flows::Command::ActiveCleanups { answer } = command {
                    let snapshot = active_for_flows.lock().unwrap().clone();
                    let _ = answer.send(snapshot);
                }
            }
        });

        let runtime = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .unwrap();
        let future_now = SystemTime::now() + Duration::from_hours(8 * 24);
        let poll_min = prunes::config::CleanupInterval::POLL_MIN;

        runtime.block_on(async {
            let mut cache = prunes::config::CleanupConfigCache::new(Some(config_path.clone()));
            let mut last_run = None;
            let t0 = tokio::time::Instant::now();

            let outcome = sweep_cleanup_poll(
                &mut cache,
                &mut last_run,
                t0,
                &core_tx,
                &flows_tx,
                future_now,
            )
            .await;
            assert_eq!(outcome.next_poll, poll_min);
            assert_eq!(outcome.summary, None);
            assert!(last_run.is_none());
            assert!(wt.join("node_modules").exists());

            fs::write(
                &config_path,
                "[cleanup]\nenabled = true\ninterval_secs = 120\nidle_days = 7\n\
                 prune_merged = false\nstrip_caches = true\n",
            )
            .unwrap();
            fs::set_permissions(&config_path, fs::Permissions::from_mode(0o600)).unwrap();
            active_state
                .lock()
                .unwrap()
                .common_dirs
                .insert(repo_common.clone());

            let t1 = t0 + Duration::from_secs(60);
            let outcome = sweep_cleanup_poll(
                &mut cache,
                &mut last_run,
                t1,
                &core_tx,
                &flows_tx,
                future_now,
            )
            .await;
            assert_eq!(outcome.next_poll, poll_min);
            assert_eq!(outcome.summary.unwrap().stripped_entries, 0);
            assert!(last_run.is_some());
            assert!(wt.join("node_modules").exists());

            active_state.lock().unwrap().common_dirs.clear();
            let t2 = last_run.unwrap() + Duration::from_secs(60);
            let outcome = sweep_cleanup_poll(
                &mut cache,
                &mut last_run,
                t2,
                &core_tx,
                &flows_tx,
                future_now,
            )
            .await;
            assert_eq!(outcome.next_poll, Duration::from_secs(60));
            assert_eq!(outcome.summary, None);
            assert!(wt.join("node_modules").exists());

            let t3 = last_run.unwrap() + Duration::from_secs(120);
            let outcome = sweep_cleanup_poll(
                &mut cache,
                &mut last_run,
                t3,
                &core_tx,
                &flows_tx,
                future_now,
            )
            .await;
            assert_eq!(outcome.next_poll, poll_min);
            assert_eq!(outcome.summary.unwrap().stripped_entries, 1);
            assert!(!wt.join("node_modules").exists());

            fs::create_dir_all(wt.join("node_modules/pkg2")).unwrap();
            fs::write(wt.join("node_modules/pkg2/index.js"), "2\n").unwrap();
            let t4 = last_run.unwrap() + Duration::from_secs(120);
            let outcome = sweep_cleanup_poll(
                &mut cache,
                &mut last_run,
                t4,
                &core_tx,
                &flows_tx,
                future_now,
            )
            .await;
            assert_eq!(outcome.summary.unwrap().stripped_entries, 1);
            assert!(!wt.join("node_modules").exists());

            fs::write(&config_path, "[cleanup]\nenabled = false\n").unwrap();
            fs::set_permissions(&config_path, fs::Permissions::from_mode(0o600)).unwrap();
            fs::create_dir_all(wt.join("node_modules/pkg3")).unwrap();
            fs::write(wt.join("node_modules/pkg3/index.js"), "3\n").unwrap();
            let t5 = last_run.unwrap() + Duration::from_secs(120);
            let outcome = sweep_cleanup_poll(
                &mut cache,
                &mut last_run,
                t5,
                &core_tx,
                &flows_tx,
                future_now,
            )
            .await;
            assert_eq!(outcome.next_poll, poll_min);
            assert_eq!(outcome.summary, None);
            assert!(last_run.is_none());
            assert!(wt.join("node_modules").exists());
        });

        drop(core_tx);
        drop(flows_tx);
        core_thread.join().unwrap();
        flows_thread.join().unwrap();
    }

    #[test]
    fn chat_turns_ledger_replays_attaches_and_evicts_fifo() {
        use std::num::NonZeroU64;

        use super::{AskResponse, ChatTurnLookup, ChatTurns};

        let runtime = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .unwrap();
        runtime.block_on(async {
            let ledger = ChatTurns::with_capacity(2);
            let first = NonZeroU64::new(1).unwrap();
            let second = NonZeroU64::new(2).unwrap();
            let third = NonZeroU64::new(3).unwrap();

            let ChatTurnLookup::Started(turn1) = ledger.begin_or_attach(first) else {
                panic!("first key must start a turn");
            };
            let ChatTurnLookup::Existing(attached) = ledger.begin_or_attach(first) else {
                panic!("duplicate key must attach to existing turn");
            };
            let mut live = attached.subscribe();
            let first_msg = AskResponse {
                step: Some(crate::api::ask_response::Step::Said("part 1".to_owned())),
                runner: None,
            };
            let second_msg = AskResponse {
                step: Some(crate::api::ask_response::Step::Said("part 2".to_owned())),
                runner: None,
            };
            turn1.push(Ok(first_msg.clone()));
            assert_eq!(live.next().await.unwrap().unwrap(), first_msg);
            turn1.push(Ok(second_msg.clone()));
            turn1.finish();
            assert_eq!(live.next().await.unwrap().unwrap(), second_msg);
            assert!(live.next().await.is_none());

            let ChatTurnLookup::Existing(replayed_turn) = ledger.begin_or_attach(first) else {
                panic!("finished key must still replay while within capacity");
            };
            let mut replayed = replayed_turn.subscribe();
            assert_eq!(replayed.next().await.unwrap().unwrap(), first_msg);
            assert_eq!(replayed.next().await.unwrap().unwrap(), second_msg);
            assert!(replayed.next().await.is_none());

            assert!(matches!(
                ledger.begin_or_attach(second),
                ChatTurnLookup::Started(_)
            ));
            assert!(matches!(
                ledger.begin_or_attach(third),
                ChatTurnLookup::Started(_)
            ));
            assert!(matches!(
                ledger.begin_or_attach(second),
                ChatTurnLookup::Existing(_)
            ));
            assert!(matches!(
                ledger.begin_or_attach(first),
                ChatTurnLookup::Started(_)
            ));
        });
    }
}

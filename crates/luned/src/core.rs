use std::collections::{BTreeMap, BTreeSet, HashMap, HashSet};
use std::io;
use std::sync::Arc;
use std::sync::mpsc::{self, Receiver, RecvTimeoutError, SyncSender, TrySendError};
use std::thread;
use std::time::{Duration, Instant, SystemTime};

use lune_domain::agent::{Dialogs, Harness, OscReads, Rung};
use lune_domain::flows::GitOid;
use lune_domain::mux::TerminalKey;
use lune_domain::projects::layout::Leaf as _;
use lune_domain::projects::{
    Cwd, Dir, Holds, LAYOUT_VIEWS_MAX, Listed, Name, Project, ProjectName, Projects, Seen, Spot,
    Stage, Subfolder, Tab, Terminal, VIEWS_MAX, View, ViewId, WORKTREES_MAX, WorktreeId,
    WorktreeRef,
};
use lune_protocol::HOST_SUBAGENTS_BYTES_MAX;
use lune_protocol::agent_status::{AgentStatus, BlockedReason};
use lune_protocol::git::{GitStatus, Head};
use lune_protocol::github::{GitHubPullPage, Issue, PullRequest};
use lune_protocol::machine::MachineId;
use lune_protocol::program_status::{ChildProgramStatus, ProgramPhase, ProgramStatus, bound_fair};
use lune_protocol::said::Said;
use lune_protocol::shell::Doing;
use lune_protocol::telemetry::AgentTelemetry;
use lune_protocol::watch::{HostVersion, LocalVersion};
use prost::Message as _;
use tokio::sync::{oneshot, watch};

use crate::agent::{Agent, Scan, SeenAgent};
use crate::api;
use crate::claude;
use crate::claude_status::ClaudeTelemetry;
use crate::custom_agents::{CustomAgentRegistry, CustomSeenAgent};
use crate::git;
use crate::github::Found;
use crate::journal::{self, Kind, Noted};
use crate::launch_warnings::LaunchWarnings;
use crate::mux::own::server::{self, Is};
use crate::orchestrators::pacer::{PublicStatus, RunningAgent, Standing};
use crate::process::{self, AgentId, AgentPid};
use crate::projects::Revision;
use crate::remote::{Destination, Named, Reached};
use crate::restart::{RestartTracker, SideOutcome};
use crate::sayings::{Sayings, ToSay};
use crate::statuses::{
    ActiveStatus, Proof, Report, ReportedAgent, SOURCE_AGENTS_MAX, Statuses, Subagent,
};
use crate::titles::{self, Titled};
use crate::topics::TopicKey;
use crate::transcripts::{SessionId, TranscriptHarness};
use crate::watch::Troubles;
use crate::{agy, codex, osc_7501, pi};

pub use known_remotes::Remotes;

use known_remotes::KnownRemotes;
use versions::Versions;
use waiters::Waiters;

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Shown {
    Unlisted(TerminalKey),
    Listed {
        key: TerminalKey,
        cwd: Option<Cwd>,
        titled: Option<Titled>,
        program: Program,
    },
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Program {
    Running {
        command: Option<Said>,
        doing: Option<Doing>,
    },
    Ended,
}

impl Shown {
    #[must_use]
    pub fn unlisted(key: TerminalKey) -> Shown {
        Shown::Unlisted(key)
    }

    #[must_use]
    pub fn listed(key: TerminalKey, listed: &server::Terminal) -> Shown {
        let cwd = listed.cwd.clone();
        let titled = titles::titled(&listed.title);
        let program = match &listed.is {
            Is::Running { front, doing, .. } => Program::Running {
                command: front
                    .as_ref()
                    .and_then(|front| Said::new(front.argv.join(" "))),
                doing: doing.clone(),
            },
            Is::Ended { .. } => Program::Ended,
        };
        Shown::Listed {
            key,
            cwd,
            titled,
            program,
        }
    }

    #[must_use]
    pub fn matches_listed(&self, key: TerminalKey, listed: &server::Terminal) -> bool {
        let Shown::Listed {
            key: prev_key,
            cwd,
            titled,
            program,
        } = self
        else {
            return false;
        };
        *prev_key == key
            && *cwd == listed.cwd
            && titles::matches_titled(titled.as_ref(), &listed.title)
            && program.matches_is(&listed.is)
    }
}

impl Program {
    fn matches_is(&self, is: &Is) -> bool {
        match (self, is) {
            (
                Program::Running { command, doing },
                Is::Running {
                    front,
                    doing: now_doing,
                    ..
                },
            ) => {
                let parts = front
                    .as_ref()
                    .map_or(&[][..], |front| front.argv.as_slice());
                *doing == *now_doing && matches_joined(command.as_ref(), parts)
            }
            (Program::Ended, Is::Ended { .. }) => true,
            (Program::Running { .. }, Is::Ended { .. }) | (Program::Ended, Is::Running { .. }) => {
                false
            }
        }
    }
}

fn matches_joined(expected: Option<&Said>, parts: &[String]) -> bool {
    let Some(expected) = expected else {
        return parts.is_empty() || (parts.len() == 1 && parts[0].is_empty());
    };
    if parts.is_empty() {
        return false;
    }
    let mut rest = expected.as_str();
    assert_ne!(rest, "", "a Said command is non-empty");
    for (index, part) in parts.iter().enumerate() {
        if index > 0 {
            let Some(after) = rest.strip_prefix(' ') else {
                return false;
            };
            rest = after;
        }
        let Some(after) = rest.strip_prefix(part.as_str()) else {
            return false;
        };
        rest = after;
    }
    rest.is_empty()
}

#[derive(Clone, Debug, PartialEq, Eq)]
enum MuxHarness {
    Builtin(OscReads),
    Custom { id: String, program: String },
}

impl MuxHarness {
    fn dialogs(&self) -> Dialogs {
        match self {
            MuxHarness::Builtin(reads) => reads.dialogs(),
            MuxHarness::Custom { .. } => Dialogs::None,
        }
    }

    fn matches_argv(&self, argv: &[String]) -> bool {
        match self {
            MuxHarness::Builtin(reads) => argv_matches_harness(argv, reads.harness()),
            MuxHarness::Custom { program, .. } => {
                assert_ne!(program, "");
                argv_matches_program(argv, program)
            }
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct MuxTerminal {
    cwd: Option<Cwd>,
    root: AgentPid,
    front: Option<server::Foreground>,
    shell_idle: bool,
    harness: MuxHarness,
    status: ActiveStatus,
    at: Option<SystemTime>,
    subagents: Vec<Subagent>,
}

impl MuxTerminal {
    #[must_use]
    pub fn of(terminal: &server::Terminal) -> Option<MuxTerminal> {
        Self::of_with(terminal, &CustomAgentRegistry::default())
    }

    #[must_use]
    pub fn of_with(
        terminal: &server::Terminal,
        registry: &CustomAgentRegistry,
    ) -> Option<MuxTerminal> {
        let Is::Running {
            root,
            front,
            doing,
            statuses,
            ..
        } = &terminal.is
        else {
            return None;
        };
        let children = statuses.children();
        let reads_of = |status: &ProgramStatus| {
            let app = status.app.as_ref()?;
            if let Some(reads) = Harness::from_osc_7501_app(app.as_str()) {
                return Some((MuxHarness::Builtin(reads), app.clone()));
            }
            let spec = registry.by_osc_7501_app(app.as_str())?;
            Some((
                MuxHarness::Custom {
                    id: spec.id().to_owned(),
                    program: spec.program().to_owned(),
                },
                app.clone(),
            ))
        };
        let (harness, app) = match &statuses.root {
            Some(root) => reads_of(root)?,
            None => children.iter().find_map(|child| {
                let (harness, app) = reads_of(&child.status)?;
                let its_own = harness.dialogs().holds(child.id.as_str());
                its_own.then_some((harness, app))
            })?,
        };
        let (dialogs, others): (Vec<&ChildProgramStatus>, Vec<&ChildProgramStatus>) = children
            .iter()
            .filter(|child| child.status.app.as_ref() == Some(&app))
            .partition(|child| harness.dialogs().holds(child.id.as_str()));
        let asked = dialogs
            .iter()
            .find(|dialog| matches!(dialog.status.phase, ProgramPhase::Blocked { .. }));
        let told = asked
            .map(|dialog| &dialog.status)
            .or(statuses.root.as_ref())?;
        let mut status = osc_7501::phase(&told.phase);
        if asked.is_some_and(|dialog| dialog.id.as_str() == "startup/trust")
            && app.as_str() == Harness::Codex.program()
            && let ActiveStatus::Blocked { message, .. } = &mut status
            && message.is_none()
        {
            *message = lune_protocol::program_status::Message::from_raw_bytes(
                b"Codex is waiting for folder trust",
            );
        }
        let subagents: Vec<Subagent> = others.into_iter().map(osc_7501::subagent).collect();
        assert!(subagents.len() <= lune_protocol::PROGRAM_STATUS_RECORDS_MAX);
        let shell_idle = matches!(
            doing,
            Some(Doing::Ready | Doing::Ended { .. } | Doing::Stopped { .. })
        );
        Some(MuxTerminal {
            cwd: terminal.cwd.clone(),
            root: *root,
            front: front.clone(),
            shell_idle,
            harness,
            status,
            at: told.at,
            subagents,
        })
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Located {
    Shown(Shown),
    Sleeping(crate::sleep::Asleep),
    Lost { restores: bool },
    Looking,
}

fn orchestrator_agent(key: TerminalKey, agents: &[api::Agent]) -> Option<&api::Agent> {
    let api_key = api::TerminalKey::from(key);
    agents
        .iter()
        .filter(|agent| agent.terminal.as_ref() == Some(&api_key))
        .min_by_key(|agent| {
            let custom = Harness::said(agent.harness).is_err();
            let started = agent.started_at.map(|at| (at.seconds, at.nanos));
            (custom, started.is_none(), started, agent.pid)
        })
}

fn orchestrator_standing(located: &Located, agents: &[api::Agent]) -> Standing {
    let (key, at_prompt) = match located {
        Located::Shown(Shown::Listed {
            key,
            program: Program::Running { doing, .. },
            ..
        }) => {
            let at_prompt = matches!(doing, Some(Doing::Ready | Doing::Ended { .. }));
            (*key, at_prompt)
        }
        Located::Shown(Shown::Unlisted(key)) => (*key, false),
        Located::Shown(Shown::Listed {
            program: Program::Ended,
            ..
        })
        | Located::Lost { restores: false } => return Standing::Ended,
        Located::Sleeping(asleep) => {
            let harness = asleep.harness;
            return Standing::Asleep { harness };
        }
        Located::Looking | Located::Lost { restores: true } => return Standing::Looking,
    };
    let agent = orchestrator_agent(key, agents);
    if agent.is_none() && at_prompt {
        return Standing::Ended;
    }
    let running = agent.map(|agent| RunningAgent {
        harness: Harness::said(agent.harness).ok(),
        status: AgentStatus::of_api(agent),
    });
    Standing::Running {
        key,
        agent: running,
    }
}

#[derive(Clone, Debug, Default)]
pub struct SleepFacts {
    pub agents: Vec<Agent>,
    pub topics: BTreeMap<AgentPid, Said>,
    pub flow_views: BTreeSet<ViewId>,
    pub orchestrator_views: BTreeSet<ViewId>,
}

#[derive(Clone, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct Branch {
    pub repository: Said,
    pub name: Said,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Listing {
    Listed(Listed),
    Unlisted(String),
}

pub const FOLLOW_DIRS_MAX: usize = WORKTREES_MAX + VIEWS_MAX;

const _: () = assert!(FOLLOW_DIRS_MAX > 0);
const _: () = assert!(FOLLOW_DIRS_MAX <= lune_protocol::github::PULL_REQUESTS_MAX);
const _: () = assert!(FOLLOW_DIRS_MAX <= lune_protocol::git::GIT_STATUSES_MAX);

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct FollowDirs(BTreeSet<Dir>);

impl FollowDirs {
    fn new(dirs: BTreeSet<Dir>) -> Self {
        assert!(dirs.len() <= FOLLOW_DIRS_MAX);
        FollowDirs(dirs)
    }

    #[must_use]
    pub fn contains(&self, dir: &Dir) -> bool {
        self.0.contains(dir)
    }

    pub fn iter(&self) -> impl Iterator<Item = &Dir> {
        self.0.iter()
    }

    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.0.is_empty()
    }

    #[must_use]
    pub fn len(&self) -> usize {
        self.0.len()
    }

    fn is_subset(&self, other: &FollowDirs) -> bool {
        self.0.is_subset(&other.0)
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct BranchHead {
    pub name: Said,
    pub head: Option<GitOid>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum GitStatusStored {
    Published {
        version: LocalVersion,
        log: Option<String>,
    },
    Untracked,
}

pub enum Command {
    Agents(Scan),
    PiAgents(Scan),
    AgyAgents(Vec<ReportedAgent>),
    CodexAgents(Vec<ReportedAgent>),
    CodexThreads(codex::Held),
    CustomAgents(Vec<CustomSeenAgent>),
    ClaudeTelemetry(Vec<ClaudeTelemetry>),
    MuxTerminals(BTreeMap<TerminalKey, MuxTerminal>),
    Terminals(BTreeMap<ViewId, Located>),
    GitStatus {
        dir: Dir,
        status: GitStatus,
        head: Option<GitOid>,
        why: Option<git::Why>,
        answer: oneshot::Sender<GitStatusStored>,
    },
    OnGitHub(BTreeMap<Dir, Found>),
    Topics(HashMap<TopicKey, Said>),
    Hosts(Named),
    Projects {
        projects: Result<Projects, String>,
        revision: Revision,
    },
    Missing(BTreeSet<Dir>),
    Listed(BTreeMap<Dir, Listing>),
    Remote {
        destination: Destination,
        reached: Reached,
        answer: oneshot::Sender<()>,
    },
    Say {
        said: ToSay,
        at: SystemTime,
        answer: oneshot::Sender<()>,
    },
    Dirs(oneshot::Sender<FollowDirs>),
    ProjectFolders(oneshot::Sender<BTreeSet<Dir>>),
    WorktreeFolders(oneshot::Sender<BTreeSet<Dir>>),
    TerminalKey {
        view: ViewId,
        answer: oneshot::Sender<Option<TerminalKey>>,
    },
    KeptProjectDirs(oneshot::Sender<Result<Vec<Dir>, String>>),
    ProjectDirByName {
        name: String,
        answer: oneshot::Sender<Result<Option<Dir>, String>>,
    },
    ProjectHolding {
        spot: Spot,
        answer: oneshot::Sender<Result<Option<ProjectName>, String>>,
    },
    Clones(oneshot::Sender<BTreeMap<Dir, BTreeSet<WorktreeId>>>),
    Plain(oneshot::Sender<BTreeSet<Dir>>),
    Branches(oneshot::Sender<BTreeMap<Dir, BranchHead>>),
    Tracking(oneshot::Sender<BTreeMap<Dir, Branch>>),
    AllAgents(oneshot::Sender<Vec<Agent>>),
    AgentPresence(oneshot::Sender<watch::Receiver<bool>>),
    SleepFacts(oneshot::Sender<SleepFacts>),
    List(oneshot::Sender<api::ListAgentsResponse>),
    HostAll(oneshot::Sender<AllSnapshot>),
    HostLocal(oneshot::Sender<LocalSnapshot>),
    WatchAll {
        after: HostVersion,
        decision: oneshot::Sender<WatchDecision<AllSnapshot>>,
    },
    WatchLocal {
        after: LocalVersion,
        decision: oneshot::Sender<WatchDecision<LocalSnapshot>>,
    },
    Flows(BTreeMap<WorktreeId, api::FlowSummary>),
    AttachFlows(SyncSender<crate::flows::Command>),
    WatchedReviews(Vec<api::WatchedReview>),
    WorktreeForPull {
        pr: GitHubPullPage,
        hint_dir: Option<Dir>,
        answer: oneshot::Sender<Option<(WorktreeId, crate::layouts::Rooted)>>,
    },
    Forwards(ForwardsSnapshot),
    OrchestratorFacts(oneshot::Sender<crate::orchestrators::OrchestratorFacts>),
    OrchestratorStatuses(BTreeMap<ViewId, PublicStatus>),
    Needs {
        needs: Vec<api::Need>,
        said: Option<ToSay>,
        at: SystemTime,
    },
    TalkView {
        dir: Dir,
        answer: oneshot::Sender<Option<crate::talk::TalkViewFact>>,
    },
    RestartFlowsPending,
    RestartFlowsDone(SideOutcome),
    RestartAgentsPending,
    RestartAgentsDone(SideOutcome),
    LaunchWarning(String),
    Automations(Vec<api::AutomationSummary>),
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct ForwardsRevision(std::num::NonZeroU64);

impl ForwardsRevision {
    #[must_use]
    pub const fn new(raw: u64) -> Option<Self> {
        match std::num::NonZeroU64::new(raw) {
            Some(revision) => Some(Self(revision)),
            None => None,
        }
    }

    #[must_use]
    pub fn next(previous: Option<Self>) -> Self {
        let next = previous
            .map_or(0, |revision| revision.0.get())
            .checked_add(1)
            .expect("forwards revision never overflows u64");
        Self(std::num::NonZeroU64::new(next).expect("incremented revision is non-zero"))
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ForwardsSnapshot {
    revision: ForwardsRevision,
    forwards: Vec<crate::forwards::ForwardEntry>,
}

impl ForwardsSnapshot {
    #[must_use]
    pub fn new(revision: ForwardsRevision, forwards: Vec<crate::forwards::ForwardEntry>) -> Self {
        assert!(forwards.len() <= lune_protocol::forwards::FORWARDS_MAX);
        Self { revision, forwards }
    }

    #[must_use]
    pub const fn revision(&self) -> ForwardsRevision {
        self.revision
    }

    #[must_use]
    pub fn into_forwards(self) -> Vec<crate::forwards::ForwardEntry> {
        assert!(self.forwards.len() <= lune_protocol::forwards::FORWARDS_MAX);
        self.forwards
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct HeldView {
    pub worktree: WorktreeId,
    pub terminal: Option<TerminalKey>,
    pub folder: Cwd,
    pub ship_log: bool,
}

#[derive(Clone, Debug, PartialEq)]
pub struct Local {
    pub git_statuses: Arc<Vec<api::GitStatus>>,
    pub agents: Arc<Vec<api::Agent>>,
    pub unread: u32,
    pub pull_requests: Arc<Vec<api::PullRequest>>,
    pub issues: Arc<Vec<api::Issue>>,
    pub unread_files: Arc<Vec<api::UnreadFile>>,
    pub sayings: Arc<Vec<api::Saying>>,
    pub projects: Arc<api::projects::Held>,
    pub held_views: Arc<Result<Vec<HeldView>, String>>,
    pub watched_reviews: Arc<Vec<api::WatchedReview>>,
    pub needs: Arc<Vec<api::Need>>,
    pub restart_notice: Option<api::RestartNotice>,
    pub launch_warnings: Arc<Vec<api::LaunchWarning>>,
    pub automations: Arc<Vec<api::AutomationSummary>>,
}

impl Local {
    #[must_use]
    fn to_api(
        &self,
        version: api::Version,
        remotes: Vec<api::Remote>,
        unread_hosts: u32,
        machine: Option<MachineId>,
        forwards: Vec<api::ActiveForward>,
    ) -> api::Host {
        api::Host {
            id: MachineId::told(machine),
            version: Some(version),
            git_statuses: (*self.git_statuses).clone(),
            agents: (*self.agents).clone(),
            unread: self.unread,
            pull_requests: (*self.pull_requests).clone(),
            issues: (*self.issues).clone(),
            unread_files: (*self.unread_files).clone(),
            remotes,
            unread_hosts: Some(unread_hosts),
            sayings: (*self.sayings).clone(),
            projects: Some(api::Projects {
                held: Some((*self.projects).clone()),
            }),
            forwards,
            watched_reviews: (*self.watched_reviews).clone(),
            github_budget: Some(crate::github::client().snapshot().to_api()),
            needs: (*self.needs).clone(),
            restart_notice: self.restart_notice.clone(),
            launch_warnings: (*self.launch_warnings).clone(),
            automations: (*self.automations).clone(),
            server_now: None,
        }
    }

    #[must_use]
    fn to_remote_api(&self, machine: Option<MachineId>) -> api::remote::Host {
        api::remote::Host {
            id: MachineId::told(machine),
            git_statuses: (*self.git_statuses).clone(),
            agents: (*self.agents).clone(),
            unread: self.unread,
            pull_requests: (*self.pull_requests).clone(),
            issues: (*self.issues).clone(),
            unread_files: (*self.unread_files).clone(),
            sayings: (*self.sayings).clone(),
            projects: Some(api::Projects {
                held: Some((*self.projects).clone()),
            }),
            watched_reviews: (*self.watched_reviews).clone(),
            needs: (*self.needs).clone(),
            restart_notice: self.restart_notice.clone(),
            launch_warnings: (*self.launch_warnings).clone(),
            automations: (*self.automations).clone(),
        }
    }
}

#[derive(Clone, Debug)]
pub struct AllSnapshot {
    version: HostVersion,
    local: Arc<Local>,
    remotes: Remotes,
    forwards: Arc<Vec<crate::forwards::ForwardEntry>>,
}

impl AllSnapshot {
    #[must_use]
    pub const fn version(&self) -> HostVersion {
        self.version
    }

    #[must_use]
    pub(crate) fn remote_projects(&self, destination: &Destination) -> Option<&[api::Project]> {
        let remote = self
            .remotes
            .list()
            .iter()
            .find(|remote| remote.destination == destination.as_str())?;
        let projects = match remote.reached.as_ref()? {
            api::remote::Reached::Host(host) => host.projects.as_ref()?,
            api::remote::Reached::Unreached(unreached) => unreached.projects.as_ref()?,
            api::remote::Reached::Reaching(()) | api::remote::Reached::Here(()) => return None,
        };
        let api::projects::Held::Kept(kept) = projects.held.as_ref()? else {
            return None;
        };
        Some(&kept.projects)
    }

    #[must_use]
    pub fn to_api(&self, machine: Option<MachineId>) -> api::Host {
        let (remotes, unread_hosts) = self.remotes.to_api();
        let forwards = self
            .forwards
            .iter()
            .map(crate::forwards::ForwardEntry::to_api)
            .collect();
        self.local.to_api(
            self.version.to_api(),
            remotes,
            unread_hosts,
            machine,
            forwards,
        )
    }
}

#[derive(Clone, Debug)]
pub struct LocalSnapshot {
    version: LocalVersion,
    local: Arc<Local>,
}

impl LocalSnapshot {
    #[must_use]
    pub const fn version(&self) -> LocalVersion {
        self.version
    }

    #[must_use]
    pub fn into_local(self) -> Arc<Local> {
        self.local
    }

    #[must_use]
    pub fn to_remote_api(&self, machine: Option<MachineId>) -> api::remote::Host {
        self.local.to_remote_api(machine)
    }

    #[cfg(test)]
    #[must_use]
    pub(crate) fn for_test_projects(projects: api::projects::Held) -> LocalSnapshot {
        LocalSnapshot {
            version: LocalVersion::new(std::num::NonZeroU32::MIN, 0),
            local: Arc::new(Local {
                git_statuses: Arc::new(Vec::new()),
                agents: Arc::new(Vec::new()),
                unread: 0,
                pull_requests: Arc::new(Vec::new()),
                issues: Arc::new(Vec::new()),
                unread_files: Arc::new(Vec::new()),
                sayings: Arc::new(Vec::new()),
                projects: Arc::new(projects),
                held_views: Arc::new(Ok(Vec::new())),
                watched_reviews: Arc::new(Vec::new()),
                needs: Arc::new(Vec::new()),
                restart_notice: None,
                launch_warnings: Arc::new(Vec::new()),
                automations: Arc::new(Vec::new()),
            }),
        }
    }
}

#[derive(Debug)]
pub enum WatchDecision<S> {
    Now(S),
    Parked { at: S, woken: oneshot::Receiver<S> },
    Full,
}

pub struct Wakes {
    pub git: SyncSender<()>,
    pub github: SyncSender<()>,
    pub projects: SyncSender<()>,
}

impl Wakes {
    fn dirs_changed(&self, before: &FollowDirs, after: &FollowDirs) {
        if !after.is_subset(before) {
            wake(&self.git);
        }
        if !before.is_subset(after) {
            wake(&self.github);
        }
    }
}

const COMMANDS_MAX: usize = 64;

const WAITING_MAX: usize = 256;

const LEFT_AGENTS_MAX: usize = SOURCE_AGENTS_MAX;

pub fn ask<T>(
    core: &SyncSender<Command>,
    question: impl FnOnce(oneshot::Sender<T>) -> Command,
) -> Option<T> {
    let (answer, answered) = oneshot::channel();
    core.send(question(answer)).ok()?;
    answered.blocking_recv().ok()
}

pub fn start(wakes: Wakes) -> io::Result<SyncSender<Command>> {
    let (send, commands) = mpsc::sync_channel(COMMANDS_MAX);
    thread::Builder::new()
        .name("core".to_owned())
        .spawn(move || run(&commands, &wakes))?;
    Ok(send)
}

mod known_remotes {
    use std::collections::HashMap;
    use std::mem;
    use std::sync::Arc;

    use crate::api;
    use crate::remote::{Destination, Line, Named, Reached};

    #[derive(Clone, Debug)]
    pub struct Remotes {
        list: Arc<[Arc<api::Remote>]>,
        unread: u32,
    }

    impl Remotes {
        #[must_use]
        pub(super) fn list(&self) -> &[Arc<api::Remote>] {
            &self.list
        }

        #[cfg(test)]
        #[must_use]
        pub(super) fn list_arc(&self) -> &Arc<[Arc<api::Remote>]> {
            &self.list
        }

        #[cfg(test)]
        #[must_use]
        pub(super) fn unread(&self) -> u32 {
            self.unread
        }

        #[must_use]
        pub(super) fn to_api(&self) -> (Vec<api::Remote>, u32) {
            (
                self.list.iter().map(|remote| (**remote).clone()).collect(),
                self.unread,
            )
        }
    }

    enum Remote {
        Far {
            destination: Destination,
            api: Arc<api::Remote>,
        },
        Here {
            destination: Destination,
            api: Arc<api::Remote>,
        },
    }

    impl Remote {
        fn api(&self) -> &Arc<api::Remote> {
            match self {
                Remote::Far { api, .. } | Remote::Here { api, .. } => api,
            }
        }
    }

    fn here_api(destination: &Destination) -> api::Remote {
        api::Remote {
            destination: destination.to_string(),
            reached: Some(api::remote::Reached::Here(())),
        }
    }

    pub(super) struct KnownRemotes {
        entries: Vec<Remote>,
        api: Arc<[Arc<api::Remote>]>,
        unread: u32,
    }

    impl KnownRemotes {
        pub(super) fn new() -> Self {
            Self {
                entries: Vec::new(),
                api: Arc::from([]),
                unread: 0,
            }
        }

        pub(super) fn snapshot(&self) -> Remotes {
            Remotes {
                list: Arc::clone(&self.api),
                unread: self.unread,
            }
        }

        #[cfg(test)]
        pub(super) fn api_arc(&self) -> &Arc<[Arc<api::Remote>]> {
            &self.api
        }

        pub(super) fn named(&mut self, now: Named) -> bool {
            let (lines, unread) = now.into_parts();
            let old_unread = self.unread;
            let old_entries = mem::take(&mut self.entries);
            let mut before_far = HashMap::with_capacity(old_entries.len());
            let mut before_here = HashMap::with_capacity(old_entries.len());
            for remote in old_entries {
                match remote {
                    Remote::Far { destination, api } => {
                        before_far.insert(destination, api);
                    }
                    Remote::Here { destination, api } => {
                        before_here.insert(destination, api);
                    }
                }
            }
            for line in lines {
                let remote = match line {
                    Line::Far(destination) => {
                        let api = before_far
                            .remove(&destination)
                            .unwrap_or_else(|| Arc::new(Reached::Reaching.into_api(&destination)));
                        Remote::Far { destination, api }
                    }
                    Line::Here(destination) => {
                        let api = before_here
                            .remove(&destination)
                            .unwrap_or_else(|| Arc::new(here_api(&destination)));
                        Remote::Here { destination, api }
                    }
                };
                self.entries.push(remote);
            }
            self.unread = unread;
            let same_list = self.api.len() == self.entries.len()
                && self
                    .api
                    .iter()
                    .zip(&self.entries)
                    .all(|(was, now)| Arc::ptr_eq(was, now.api()));
            if !same_list {
                self.api = self
                    .entries
                    .iter()
                    .map(|remote| Arc::clone(remote.api()))
                    .collect();
            }
            !same_list || old_unread != self.unread
        }

        pub(super) fn update_far(&mut self, destination: &Destination, reached: Reached) -> bool {
            let Some(slot) = self.entries.iter_mut().find_map(|remote| match remote {
                Remote::Far {
                    destination: far,
                    api,
                } if far == destination => Some(api),
                Remote::Far { .. } | Remote::Here { .. } => None,
            }) else {
                return false;
            };
            let next = reached.into_api(destination);
            if **slot == next {
                return false;
            }
            *slot = Arc::new(next);
            self.api = self
                .entries
                .iter()
                .map(|remote| Arc::clone(remote.api()))
                .collect();
            true
        }
    }
}

mod versions {
    use std::num::NonZeroU32;

    use lune_protocol::watch::{HostVersion, LocalVersion};

    pub(super) struct Versions {
        pid: NonZeroU32,
        local: u64,
        remote: u64,
    }

    impl Versions {
        pub(super) fn new() -> Self {
            let pid =
                NonZeroU32::new(std::process::id()).expect("a running process has a non-zero pid");
            Self {
                pid,
                local: 0,
                remote: 0,
            }
        }

        pub(super) fn all(&self) -> HostVersion {
            let seq = self
                .local
                .checked_add(self.remote)
                .expect("host sequence fits in u64");
            HostVersion::new(self.pid, seq)
        }

        pub(super) fn local(&self) -> LocalVersion {
            LocalVersion::new(self.pid, self.local)
        }

        pub(super) fn bump_local(&mut self) {
            let next = self
                .local
                .checked_add(1)
                .expect("a host changes fewer than 2^64 times");
            assert!(
                next.checked_add(self.remote).is_some(),
                "a host changes fewer than 2^64 times"
            );
            self.local = next;
        }

        pub(super) fn bump_remote(&mut self) {
            let next = self
                .remote
                .checked_add(1)
                .expect("a host changes fewer than 2^64 times");
            assert!(
                self.local.checked_add(next).is_some(),
                "a host changes fewer than 2^64 times"
            );
            self.remote = next;
        }
    }
}

mod waiters {
    use tokio::sync::oneshot;

    use super::{AllSnapshot, LocalSnapshot, WAITING_MAX};

    pub(super) struct Waiters {
        all: Vec<oneshot::Sender<AllSnapshot>>,
        local: Vec<oneshot::Sender<LocalSnapshot>>,
    }

    impl Waiters {
        pub(super) fn new() -> Self {
            Self {
                all: Vec::with_capacity(WAITING_MAX),
                local: Vec::new(),
            }
        }

        pub(super) fn retain_open(&mut self) {
            self.all.retain(|answer| !answer.is_closed());
            self.local.retain(|answer| !answer.is_closed());
        }

        pub(super) fn is_full(&self) -> bool {
            self.all.len() + self.local.len() >= WAITING_MAX
        }

        pub(super) fn push_all(&mut self, answer: oneshot::Sender<AllSnapshot>) {
            assert!(!self.is_full());
            self.all.push(answer);
        }

        pub(super) fn push_local(&mut self, answer: oneshot::Sender<LocalSnapshot>) {
            assert!(!self.is_full());
            self.local.push(answer);
        }

        pub(super) fn wake_all(&mut self, all: &AllSnapshot) {
            for answer in self.all.drain(..) {
                let _ = answer.send(all.clone());
            }
        }

        pub(super) fn wake_both(&mut self, all: &AllSnapshot, local: &LocalSnapshot) {
            self.wake_all(all);
            for answer in self.local.drain(..) {
                let _ = answer.send(local.clone());
            }
        }
    }
}

struct CachedProcess {
    id: AgentId,
    started_at: Option<SystemTime>,
    cwd: Option<Cwd>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
struct CustomOscAgent {
    id: AgentId,
    custom_id: String,
    cwd: Cwd,
    started_at: Option<SystemTime>,
    terminal: TerminalKey,
    status: ActiveStatus,
    at: Option<SystemTime>,
    subagents: Vec<Subagent>,
}

struct Known {
    found: Scan,
    pi: Scan,
    agy: Vec<ReportedAgent>,
    codex_agents: Vec<ReportedAgent>,
    codex: codex::Held,
    custom_agents: Vec<CustomSeenAgent>,
    custom_osc_agents: Vec<CustomOscAgent>,
    claude_telemetry: Vec<ClaudeTelemetry>,
    contested: HashMap<AgentId, Contest>,
    mux_terminals: BTreeMap<TerminalKey, MuxTerminal>,
    osc_agents: Vec<SeenAgent>,
    osc_processes: HashMap<(TerminalKey, AgentPid), CachedProcess>,
    osc_troubles: Troubles,
    agent_statuses: Statuses,
    agent_presence: watch::Sender<bool>,
    terminals: BTreeMap<ViewId, Located>,
    statuses: BTreeMap<Dir, GitStatus>,
    heads: HashMap<Dir, GitOid>,
    swept_unheard: BTreeSet<Dir>,
    on_github: BTreeMap<Dir, Found>,
    topics: [HashMap<SessionId, Said>; TranscriptHarness::ALL.len()],
    remotes: KnownRemotes,
    projects: Result<Projects, String>,
    revision: Revision,
    missing: BTreeSet<Dir>,
    listed: BTreeMap<Dir, Listing>,
    local: Arc<Local>,
    versions: Versions,
    waiters: Waiters,
    sayings: Sayings,
    restart_tracker: RestartTracker,
    launch_warnings: LaunchWarnings,
    flows: BTreeMap<WorktreeId, api::FlowSummary>,
    flows_sink: Option<SyncSender<crate::flows::Command>>,
    flows_owed: bool,
    forwards: Arc<Vec<crate::forwards::ForwardEntry>>,
    forwards_revision: Option<ForwardsRevision>,
    told_revision: Option<Revision>,
    told_sessions: BTreeMap<ViewId, String>,
    orchestrators: BTreeMap<ViewId, PublicStatus>,
    left: LeftAgents,
}

struct LeftAgents {
    agents: Vec<api::Agent>,
    looked: Instant,
}

impl LeftAgents {
    fn due(&self) -> Option<Instant> {
        (!self.agents.is_empty()).then(|| self.looked + crate::SWEEP)
    }

    fn keep(&mut self, agents: Vec<api::Agent>, now: Instant) {
        assert!(agents.len() <= LEFT_AGENTS_MAX);
        self.agents = agents;
        self.looked = now;
    }
}

impl Known {
    fn new() -> Self {
        let initial_projects = "luned has read no projects yet";
        let initial_local = Local {
            git_statuses: Arc::new(Vec::new()),
            agents: Arc::new(Vec::new()),
            unread: 0,
            pull_requests: Arc::new(Vec::new()),
            issues: Arc::new(Vec::new()),
            unread_files: Arc::new(Vec::new()),
            sayings: Arc::new(Vec::new()),
            projects: Arc::new(api::projects::Held::Unkept(initial_projects.to_owned())),
            held_views: Arc::new(Err(initial_projects.to_owned())),
            watched_reviews: Arc::new(Vec::new()),
            needs: Arc::new(Vec::new()),
            restart_notice: None,
            launch_warnings: Arc::new(Vec::new()),
            automations: Arc::new(Vec::new()),
        };
        let known = Known {
            found: Scan {
                agents: Vec::new(),
                unread: Vec::new(),
            },
            pi: Scan {
                agents: Vec::new(),
                unread: Vec::new(),
            },
            agy: Vec::new(),
            codex_agents: Vec::new(),
            codex: codex::Held::new(),
            custom_agents: Vec::new(),
            custom_osc_agents: Vec::new(),
            claude_telemetry: Vec::new(),
            contested: HashMap::new(),
            mux_terminals: BTreeMap::new(),
            osc_agents: Vec::new(),
            osc_processes: HashMap::new(),
            osc_troubles: Troubles::default(),
            agent_statuses: Statuses::default(),
            agent_presence: watch::Sender::default(),
            terminals: BTreeMap::new(),
            statuses: BTreeMap::new(),
            heads: HashMap::new(),
            swept_unheard: BTreeSet::new(),
            on_github: BTreeMap::new(),
            topics: std::array::from_fn(|_| HashMap::new()),
            remotes: KnownRemotes::new(),
            projects: Err(initial_projects.to_owned()),
            revision: Revision::default(),
            missing: BTreeSet::new(),
            listed: BTreeMap::new(),
            local: Arc::new(initial_local),
            versions: Versions::new(),
            waiters: Waiters::new(),
            sayings: Sayings::default(),
            restart_tracker: RestartTracker::default(),
            launch_warnings: LaunchWarnings::default(),
            flows: BTreeMap::new(),
            flows_sink: None,
            flows_owed: false,
            forwards: Arc::new(Vec::new()),
            forwards_revision: None,
            told_revision: None,
            told_sessions: BTreeMap::new(),
            orchestrators: BTreeMap::new(),
            left: LeftAgents {
                agents: Vec::new(),
                looked: Instant::now(),
            },
        };
        assert_eq!(*known.local, known.built_local(SystemTime::now()));
        known
    }
}

fn next_command(commands: &Receiver<Command>, known: &mut Known) -> Option<Command> {
    loop {
        let Some(due) = known.left.due() else {
            return commands.recv().ok();
        };
        let now = Instant::now();
        if due <= now {
            known.look_for_ends(now);
            continue;
        }
        match commands.recv_timeout(due.duration_since(now)) {
            Ok(command) => return Some(command),
            Err(RecvTimeoutError::Timeout) => {}
            Err(RecvTimeoutError::Disconnected) => return None,
        }
    }
}

fn run(commands: &Receiver<Command>, wakes: &Wakes) {
    let mut known = Known::new();
    while let Some(command) = next_command(commands, &mut known) {
        match command {
            Command::Agents(now) if now == known.found => known.retry_flows_if_owed(),
            Command::Agents(now) => {
                let pids: HashSet<u32> = now.pids().into_iter().collect();
                assert_eq!(
                    pids.len(),
                    now.agents.len() + now.unread.len(),
                    "an agent's pid comes twice"
                );
                assert!(
                    now.agents
                        .iter()
                        .all(|agent| agent.report().reads() == claude::READS)
                );
                known.found = now;
                known.settle_readers();
                known.update_agents_and_unread();
            }
            Command::PiAgents(now) if now == known.pi => known.retry_flows_if_owed(),
            Command::PiAgents(now) => {
                let pids: HashSet<u32> = now.pids().into_iter().collect();
                assert_eq!(
                    pids.len(),
                    now.agents.len() + now.unread.len(),
                    "an agent's pid comes twice"
                );
                assert!(
                    now.agents
                        .iter()
                        .all(|agent| agent.report().reads() == pi::READS)
                );
                known.pi = now;
                known.settle_readers();
                known.update_agents_and_unread();
            }
            Command::AgyAgents(now) if now == known.agy => known.retry_flows_if_owed(),
            Command::AgyAgents(now) => {
                let pids: HashSet<AgentPid> =
                    now.iter().map(|agent| agent.seen().id.pid()).collect();
                assert_eq!(pids.len(), now.len(), "an agent's pid comes twice");
                assert!(now.iter().all(|agent| agent.report().reads() == agy::READS));
                known.agy = now;
                known.settle_readers();
                known.update_agents(true);
            }
            Command::CodexAgents(now) if now == known.codex_agents => known.retry_flows_if_owed(),
            Command::CodexAgents(now) => {
                assert!(now.len() <= crate::statuses::SOURCE_AGENTS_MAX);
                let pids: HashSet<AgentPid> =
                    now.iter().map(|agent| agent.seen().id.pid()).collect();
                assert_eq!(pids.len(), now.len(), "an agent's pid comes twice");
                assert!(
                    now.iter()
                        .all(|agent| agent.report().reads() == codex::READS)
                );
                known.codex_agents = now;
                known.settle_readers();
                known.update_agents(true);
            }
            Command::CodexThreads(now) if now == known.codex => known.retry_flows_if_owed(),
            Command::CodexThreads(now) => {
                assert!(now.len() <= crate::statuses::SOURCE_AGENTS_MAX);
                known.codex = now;
                known.reconcile_osc_statuses();
                known.update_agents(true);
            }
            Command::CustomAgents(now) if now == known.custom_agents => known.retry_flows_if_owed(),
            Command::CustomAgents(now) => {
                assert!(now.len() <= crate::statuses::SOURCE_AGENTS_MAX);
                let pids: HashSet<AgentPid> = now.iter().map(CustomSeenAgent::pid).collect();
                assert_eq!(pids.len(), now.len(), "a custom agent's pid comes twice");
                known.custom_agents = now;
                known.reconcile_osc_statuses();
                known.update_agents(true);
            }
            Command::ClaudeTelemetry(now) if now == known.claude_telemetry => {
                known.retry_flows_if_owed();
            }
            Command::ClaudeTelemetry(now) => {
                let pids: HashSet<AgentPid> = now.iter().map(|entry| entry.agent.pid()).collect();
                assert_eq!(
                    pids.len(),
                    now.len(),
                    "a claude telemetry entry's pid comes twice"
                );
                known.claude_telemetry = now;
                known.update_agents(false);
            }
            Command::MuxTerminals(now) if now == known.mux_terminals => {
                known.retry_flows_if_owed();
            }
            Command::MuxTerminals(now) => {
                known.mux_terminals = now;
                known.reconcile_osc_statuses();
                known.update_agents(true);
            }
            Command::Terminals(now) if now == known.terminals => known.retry_flows_if_owed(),
            Command::Terminals(now) => {
                assert!(now.len() <= VIEWS_MAX);
                let before = known.dirs();
                known.terminals = now;
                wakes.dirs_changed(&before, &known.dirs());
                known.update_projects_and_views();
            }
            Command::GitStatus {
                dir,
                status,
                head,
                why,
                answer,
            } => {
                if !known.dirs().contains(&dir) {
                    let _ = answer.send(GitStatusStored::Untracked);
                    continue;
                }
                let head = match &status {
                    GitStatus::Checkout {
                        head: Head::Branch { .. },
                        ..
                    } => head,
                    GitStatus::Checkout {
                        head: Head::Rebasing { .. },
                        ..
                    } => known.heads.get(&dir).cloned(),
                    GitStatus::Checkout {
                        head: Head::Detached,
                        ..
                    }
                    | GitStatus::NoCheckout { .. }
                    | GitStatus::Outside => None,
                };
                let status_same = known.statuses.get(&dir) == Some(&status);
                let head_changed = known.heads.get(&dir) != head.as_ref();
                if status_same && !head_changed {
                    known.retry_flows_if_owed();
                    let heard_late =
                        why == Some(git::Why::Heard) && known.swept_unheard.remove(&dir);
                    let _ = answer.send(GitStatusStored::Published {
                        version: known.versions.local(),
                        log: heard_late.then(|| git::heard_late(&dir)),
                    });
                    continue;
                }
                if let Some(oid) = head {
                    known.heads.insert(dir.clone(), oid);
                } else {
                    known.heads.remove(&dir);
                }
                let was_absent = !known.statuses.contains_key(&dir);
                let before = known.branch(&dir).map(str::to_owned);
                let log = if status_same {
                    known.retry_flows_if_owed();
                    let heard_late =
                        why == Some(git::Why::Heard) && known.swept_unheard.remove(&dir);
                    heard_late.then(|| git::heard_late(&dir))
                } else {
                    known.statuses.insert(dir.clone(), status);
                    if !was_absent && why == Some(git::Why::Swept) {
                        known.swept_unheard.insert(dir.clone());
                    } else {
                        known.swept_unheard.remove(&dir);
                    }
                    let after = known.branch(&dir);
                    let branch_changed = before.as_deref() != after;
                    known.update_git_status(was_absent, branch_changed);
                    why.filter(|_| !was_absent).map(|why| why.said(&dir))
                };
                let after = known.branch(&dir);
                let notify_github =
                    after.is_some_and(|now| before.as_deref() != Some(now) || head_changed);
                assert!(known.statuses.contains_key(&dir));
                assert!(known.statuses.len() <= FOLLOW_DIRS_MAX);
                assert!(known.heads.len() <= known.statuses.len());
                assert!(known.swept_unheard.len() <= known.statuses.len());
                if notify_github {
                    wake(&wakes.github);
                }
                let _ = answer.send(GitStatusStored::Published {
                    version: known.versions.local(),
                    log,
                });
            }
            Command::OnGitHub(now) => known.update_github(now),
            Command::Topics(now) => {
                assert!(
                    now.len() <= crate::statuses::AGENTS_MAX,
                    "topics stay bounded by AGENTS_MAX"
                );
                let mut by_harness: [HashMap<SessionId, Said>; TranscriptHarness::ALL.len()] =
                    std::array::from_fn(|_| HashMap::new());
                for (key, topic) in now {
                    let slot = key.harness().index();
                    let replaced = by_harness[slot].insert(key.into_id(), topic);
                    assert!(replaced.is_none(), "each topic key appears once");
                }
                if by_harness == known.topics {
                    known.retry_flows_if_owed();
                } else {
                    known.topics = by_harness;
                    known.update_agents(false);
                }
            }
            Command::Hosts(now) => {
                if known.remotes.named(now) {
                    known.publish_remotes();
                }
            }
            Command::Projects { projects, revision } => {
                let before = known.dirs();
                let before_projects = known.watched_projects();
                known.projects = projects;
                known.revision = revision;
                journal::places(known.places());
                wakes.dirs_changed(&before, &known.dirs());
                if known.watched_projects() != before_projects {
                    wake(&wakes.projects);
                }
                known.update_projects_and_views();
            }
            Command::Missing(now) if now == known.missing => known.retry_flows_if_owed(),
            Command::Missing(now) => {
                let before = known.dirs();
                known.missing = now;
                wakes.dirs_changed(&before, &known.dirs());
                known.update_missing();
            }
            Command::Listed(now) if now == known.listed => known.retry_flows_if_owed(),
            Command::Listed(now) => {
                known.listed = now;
                known.update_projects();
            }
            Command::Remote {
                destination,
                reached,
                answer,
            } => {
                if known.remotes.update_far(&destination, reached) {
                    known.publish_remotes();
                }
                let _ = answer.send(());
            }
            Command::Say { said, at, answer } => {
                known.sayings.take(said, at);
                let _ = answer.send(());
                known.retry_flows_if_owed();
                known.refresh_timed();
            }
            Command::Dirs(answer) => {
                let _ = answer.send(known.dirs());
            }
            Command::ProjectFolders(answer) => {
                let _ = answer.send(known.projects.iter().flat_map(Projects::folders).collect());
            }
            Command::WorktreeFolders(answer) => {
                let _ = answer.send(
                    known
                        .projects
                        .iter()
                        .flat_map(Projects::worktree_folders)
                        .collect(),
                );
            }
            Command::TerminalKey { view, answer } => {
                let key = match known.terminals.get(&view) {
                    Some(Located::Shown(Shown::Listed { key, .. } | Shown::Unlisted(key))) => {
                        Some(*key)
                    }
                    Some(Located::Sleeping(_) | Located::Lost { .. } | Located::Looking) | None => {
                        None
                    }
                };
                let _ = answer.send(key);
            }
            Command::KeptProjectDirs(answer) => {
                let dirs = known
                    .projects
                    .as_ref()
                    .map(|projects| {
                        projects
                            .all()
                            .iter()
                            .map(|project| project.dir().clone())
                            .collect()
                    })
                    .map_err(Clone::clone);
                let _ = answer.send(dirs);
            }
            Command::ProjectDirByName { name, answer } => {
                let dir = known
                    .projects
                    .as_ref()
                    .map(|projects| {
                        projects
                            .project_named(&name)
                            .map(|project| project.dir().clone())
                    })
                    .map_err(Clone::clone);
                let _ = answer.send(dir);
            }
            Command::ProjectHolding { spot, answer } => {
                let holding = known
                    .projects
                    .as_ref()
                    .map(|projects| {
                        projects
                            .project_holding(&spot)
                            .map(|project| project.name().clone())
                    })
                    .map_err(Clone::clone);
                let _ = answer.send(holding);
            }
            Command::Plain(answer) => {
                let _ = answer.send(known.projects.iter().flat_map(Projects::plain).collect());
            }
            Command::Clones(answer) => {
                let clones = known.projects.iter().flat_map(Projects::clones);
                let _ = answer.send(clones.collect());
            }
            Command::Branches(answer) => {
                let _ = answer.send(known.branches());
            }
            Command::Tracking(answer) => {
                let _ = answer.send(known.tracking());
            }
            Command::AllAgents(answer) => {
                let _ = answer.send(known.all_agents());
            }
            Command::AgentPresence(answer) => {
                let _ = answer.send(known.agent_presence.subscribe());
            }
            Command::SleepFacts(answer) => {
                let _ = answer.send(known.sleep_facts());
            }
            Command::List(answer) => {
                let (unread, unread_files) = known.unread();
                let agents = known.agents();
                let _ = answer.send(api::ListAgentsResponse {
                    agents,
                    unread,
                    unread_files,
                });
            }
            Command::HostAll(answer) => {
                let _ = answer.send(known.now_all());
            }
            Command::HostLocal(answer) => {
                let _ = answer.send(known.now_local());
            }
            Command::WatchAll { after, decision } => {
                known.watch_all(after, decision);
            }
            Command::WatchLocal { after, decision } => {
                known.watch_local(after, decision);
            }
            Command::Flows(now) if now == known.flows => known.retry_flows_if_owed(),
            Command::Flows(now) => {
                known.flows = now;
                known.update_projects();
            }
            Command::AttachFlows(sink) => {
                known.flows_sink = Some(sink);
                known.told_revision = None;
                known.told_sessions.clear();
                known.notify_flows();
            }
            Command::WatchedReviews(now) => known.update_watched_reviews(now),
            Command::OrchestratorFacts(answer) => {
                let _ = answer.send(known.orchestrator_facts());
            }
            Command::OrchestratorStatuses(now) if now == known.orchestrators => {
                known.retry_flows_if_owed();
            }
            Command::OrchestratorStatuses(now) => {
                known.orchestrators = now;
                known.update_projects();
            }
            Command::Needs { needs, said, at } => {
                assert!(needs.len() <= crate::needs::OPEN_MAX);
                if let Some(said) = said {
                    known.sayings.take(said, at);
                }
                known.retry_flows_if_owed();
                if needs == *known.local.needs {
                    known.refresh_timed();
                } else {
                    let mut next = (*known.local).clone();
                    next.needs = Arc::new(needs);
                    known.publish_local(next);
                }
            }
            Command::Automations(automations) => {
                if automations != *known.local.automations {
                    let mut next = (*known.local).clone();
                    next.automations = Arc::new(automations);
                    known.publish_local(next);
                }
            }
            Command::TalkView { dir, answer } => {
                let _ = answer.send(known.talk_view(&dir));
            }
            Command::RestartFlowsPending => {
                known.restart_tracker.flows_pending(SystemTime::now());
            }
            Command::RestartFlowsDone(outcome) => {
                let now = SystemTime::now();
                if let Some(notice) = known.restart_tracker.flows_done(outcome, now) {
                    journal::say(
                        &notice.text,
                        Noted::of(Kind::RestartResumed).detail(&notice.text),
                    );
                    known.retry_flows_if_owed();
                    known.finish_local(None, now);
                }
            }
            Command::RestartAgentsPending => {
                known.restart_tracker.agents_pending(SystemTime::now());
            }
            Command::RestartAgentsDone(outcome) => {
                let now = SystemTime::now();
                if let Some(notice) = known.restart_tracker.agents_done(outcome, now) {
                    journal::say(
                        &notice.text,
                        Noted::of(Kind::RestartResumed).detail(&notice.text),
                    );
                    known.retry_flows_if_owed();
                    known.finish_local(None, now);
                }
            }
            Command::LaunchWarning(text) => {
                known.launch_warnings.take(&text, SystemTime::now());
                known.retry_flows_if_owed();
                known.refresh_timed();
            }
            Command::WorktreeForPull {
                pr,
                hint_dir,
                answer,
            } => {
                let _ = answer.send(known.worktree_for_pull(&pr, hint_dir.as_ref()));
            }
            Command::Forwards(now) => {
                if known
                    .forwards_revision
                    .is_none_or(|seen| now.revision() > seen)
                {
                    known.forwards_revision = Some(now.revision());
                    let forwards = now.into_forwards();
                    if *known.forwards != forwards {
                        known.forwards = Arc::new(forwards);
                        known.publish_remotes();
                    }
                }
            }
        }
    }
}

fn wake(thread: &SyncSender<()>) {
    match thread.try_send(()) {
        Ok(()) | Err(TrySendError::Full(()) | TrySendError::Disconnected(())) => {}
    }
}

fn replace_if_changed<T: PartialEq>(slice: &mut Arc<T>, value: T) -> bool {
    if **slice == value {
        return false;
    }
    *slice = Arc::new(value);
    true
}

impl Known {
    fn watched_projects(&self) -> (BTreeSet<Dir>, BTreeSet<Dir>) {
        let clones = self
            .projects
            .iter()
            .flat_map(Projects::clones)
            .map(|(root, _)| root)
            .collect();
        let plain = self.projects.iter().flat_map(Projects::plain).collect();
        (clones, plain)
    }

    fn dirs(&self) -> FollowDirs {
        let listed = self.terminals.values().filter_map(|found| match found {
            Located::Shown(Shown::Listed {
                cwd: Some(Cwd::Folder(cwd)),
                ..
            }) => Some(cwd.clone()),
            Located::Shown(
                Shown::Listed {
                    cwd: Some(Cwd::Root) | None,
                    ..
                }
                | Shown::Unlisted(_),
            )
            | Located::Sleeping(_)
            | Located::Lost { .. }
            | Located::Looking => None,
        });
        let present = |folder: &Dir| !self.missing.contains(folder);
        let git_roots = self.projects.iter().flat_map(|projects| {
            projects
                .all()
                .iter()
                .filter(|project| matches!(project.holds(), Holds::Git(_)))
                .map(|project| project.dir().clone())
        });
        let folders = self
            .projects
            .iter()
            .flat_map(Projects::worktree_folders)
            .chain(git_roots)
            .filter(present);
        FollowDirs::new(listed.chain(folders).collect())
    }

    fn forget_dirs(&mut self, next: &mut Local) -> bool {
        let dirs = self.dirs();
        let before = self.statuses.len();
        self.statuses.retain(|dir, _| dirs.contains(dir));
        self.heads.retain(|dir, _| dirs.contains(dir));
        self.swept_unheard.retain(|dir| dirs.contains(dir));
        if before == self.statuses.len() {
            return false;
        }
        assert!(self.statuses.len() < before);
        next.git_statuses = Arc::new(self.built_git_statuses());
        assert_eq!(next.git_statuses.len(), self.statuses.len());
        let github_before = self.on_github.len();
        self.on_github
            .retain(|dir, _| self.statuses.contains_key(dir));
        if github_before != self.on_github.len() {
            self.refresh_github(next);
        }
        true
    }

    fn branch(&self, dir: &Dir) -> Option<&str> {
        self.branch_named(dir).map(Said::as_str)
    }

    fn branch_named(&self, dir: &Dir) -> Option<&Said> {
        match self.statuses.get(dir)? {
            GitStatus::Checkout { head, .. } => head.branch(),
            GitStatus::NoCheckout { .. } | GitStatus::Outside => None,
        }
    }

    fn found_on_branch(&self, dir: &Dir) -> Option<&Found> {
        let found = self.on_github.get(dir)?;
        let on_its_branch = self.branch(dir) == Some(found.branch());
        on_its_branch.then_some(found)
    }

    fn pull_request(&self, dir: &Dir) -> Option<&PullRequest> {
        self.found_on_branch(dir)?.pull_request()
    }

    fn issue(&self, dir: &Dir) -> Option<&Issue> {
        self.found_on_branch(dir)?.issue()
    }

    fn branches(&self) -> BTreeMap<Dir, BranchHead> {
        let branch = |dir: &Dir| {
            Some((
                dir.clone(),
                BranchHead {
                    name: self.branch_named(dir)?.clone(),
                    head: self.heads.get(dir).cloned(),
                },
            ))
        };
        self.statuses.keys().filter_map(branch).collect()
    }

    fn tracking(&self) -> BTreeMap<Dir, Branch> {
        let tracking = |(dir, status): (&Dir, &GitStatus)| {
            let GitStatus::Checkout {
                repository: Some(repository),
                head:
                    Head::Branch {
                        name,
                        upstream: Some(_),
                        ..
                    },
                ..
            } = status
            else {
                return None;
            };
            Some((
                dir.clone(),
                Branch {
                    repository: repository.clone(),
                    name: name.clone(),
                },
            ))
        };
        self.statuses.iter().filter_map(tracking).collect()
    }

    fn readers(&self) -> impl Iterator<Item = &ReportedAgent> {
        standing(
            &self.found.agents,
            &self.pi.agents,
            &self.agy,
            &self.codex_agents,
            &self.contested,
        )
    }

    fn settle_readers(&mut self) {
        self.contested = contested(
            self.found
                .agents
                .iter()
                .chain(&self.pi.agents)
                .chain(&self.agy)
                .chain(&self.codex_agents),
        );
        for (agent, contest) in &self.contested {
            for harness in Harness::ALL {
                if !contest.won_by(harness) {
                    self.agent_statuses.forget(agent, harness);
                }
            }
        }
        for reads in [claude::READS, pi::READS, agy::READS] {
            let reports: Vec<Report> = self
                .readers()
                .map(ReportedAgent::report)
                .filter(|report| report.reads() == reads)
                .cloned()
                .collect();
            self.agent_statuses.replace_rung(reads.rung(), reports);
        }
        self.reconcile_osc_statuses();
    }

    fn reconcile_osc_statuses(&mut self) {
        let mut by_terminal: HashMap<(TerminalKey, Harness), NonEmpty<&SeenAgent>> = HashMap::new();
        let mut custom_by_terminal: HashMap<(TerminalKey, &str), NonEmpty<&CustomSeenAgent>> =
            HashMap::new();
        let mut known_pids: HashSet<AgentPid> = HashSet::new();
        for reported in standing(
            &self.found.agents,
            &self.pi.agents,
            &self.agy,
            &self.codex_agents,
            &self.contested,
        ) {
            let seen = reported.seen();
            known_pids.insert(seen.id.pid());
            if let Some(terminal) = seen.terminal {
                by_terminal
                    .entry((terminal, seen.harness))
                    .and_modify(|candidates| candidates.push(seen))
                    .or_insert_with(|| NonEmpty::single(seen));
            }
        }
        let mut custom_pids: HashSet<AgentPid> = HashSet::new();
        for custom in &self.custom_agents {
            custom_pids.insert(custom.pid());
            if let Some(terminal) = custom.terminal {
                custom_by_terminal
                    .entry((terminal, custom.custom_id.as_str()))
                    .and_modify(|candidates| candidates.push(custom))
                    .or_insert_with(|| NonEmpty::single(custom));
            }
        }
        let mut osc_reports = Vec::new();
        let mut osc_agents = Vec::new();
        let mut custom_osc_agents = Vec::new();
        let mut active_processes = HashSet::new();
        for (&key, terminal) in &self.mux_terminals {
            assert!(terminal.subagents.len() <= lune_protocol::PROGRAM_STATUS_RECORDS_MAX);
            let front_pid = terminal.front.as_ref().map(|front| front.pid);
            match &terminal.harness {
                MuxHarness::Builtin(reads) => {
                    if let Some(candidates) = by_terminal.get(&(key, reads.harness())) {
                        let matched = match_osc_candidate(
                            candidates,
                            front_pid,
                            |seen| seen.id.pid(),
                            |seen| (!seen.at_a_prompt(), seen.started_at, seen.id.pid()),
                        );
                        if osc_candidate_in_foreground(
                            terminal,
                            matched.id.pid(),
                            &known_pids,
                            &custom_pids,
                        ) {
                            osc_reports.push(osc_report(*reads, matched.id.clone(), terminal));
                        }
                        continue;
                    }
                }
                MuxHarness::Custom { id: custom_id, .. } => {
                    if let Some(candidates) = custom_by_terminal.get(&(key, custom_id.as_str())) {
                        let matched = match_osc_candidate(
                            candidates,
                            front_pid,
                            CustomSeenAgent::pid,
                            |seen| (seen.started_at, seen.pid()),
                        );
                        let in_foreground = osc_candidate_in_foreground(
                            terminal,
                            matched.pid(),
                            &known_pids,
                            &custom_pids,
                        );
                        let dated = match (terminal.at, matched.started_at) {
                            (Some(recorded_at), Some(started_at)) => {
                                osc_dated_since(recorded_at, started_at)
                            }
                            _ => true,
                        };
                        if in_foreground && dated && !known_pids.contains(&matched.pid()) {
                            assert!(known_pids.insert(matched.pid()));
                            custom_osc_agents.push(CustomOscAgent {
                                id: matched.id.clone(),
                                custom_id: custom_id.clone(),
                                cwd: matched.cwd.clone(),
                                started_at: matched.started_at,
                                terminal: key,
                                status: terminal.status.clone(),
                                at: terminal.at,
                                subagents: terminal.subagents.clone(),
                            });
                        }
                        continue;
                    }
                }
            }
            let Some(resolved) = resolve_fresh_osc_process(
                &mut self.osc_processes,
                &mut self.osc_troubles,
                &known_pids,
                key,
                terminal,
            ) else {
                continue;
            };
            let pid = resolved.id.pid();
            assert!(known_pids.insert(pid));
            assert!(active_processes.insert((key, pid)));
            match &terminal.harness {
                MuxHarness::Builtin(reads) => {
                    let entrypoint = reads
                        .harness()
                        .to_api()
                        .prompt_word()
                        .and_then(|word| Said::new(word.to_owned()));
                    let thread = match reads.harness() {
                        Harness::Codex => self.codex.get(&resolved.id),
                        Harness::ClaudeCode | Harness::Pi | Harness::Antigravity => None,
                    };
                    osc_agents.push(SeenAgent {
                        id: resolved.id.clone(),
                        harness: reads.harness(),
                        session_id: thread.map(|thread| thread.session.clone()),
                        cwd: resolved.cwd,
                        started_at: resolved.started_at,
                        name: thread.and_then(|thread| thread.name.clone()),
                        entrypoint,
                        terminal: Some(key),
                        telemetry: thread.and_then(|thread| thread.telemetry.clone()),
                        transcript: None,
                    });
                    osc_reports.push(osc_report(*reads, resolved.id, terminal));
                }
                MuxHarness::Custom { id: custom_id, .. } => {
                    custom_osc_agents.push(CustomOscAgent {
                        id: resolved.id,
                        custom_id: custom_id.clone(),
                        cwd: resolved.cwd,
                        started_at: resolved.started_at,
                        terminal: key,
                        status: terminal.status.clone(),
                        at: terminal.at,
                        subagents: terminal.subagents.clone(),
                    });
                }
            }
        }
        self.osc_processes
            .retain(|key, _| active_processes.contains(key));
        self.osc_troubles.done();
        assert!(osc_agents.len() <= self.mux_terminals.len());
        assert!(osc_reports.len() <= self.mux_terminals.len());
        assert!(custom_osc_agents.len() <= self.mux_terminals.len());
        assert!(self.osc_processes.len() <= self.mux_terminals.len());
        self.osc_agents = osc_agents;
        self.custom_osc_agents = custom_osc_agents;
        self.agent_statuses.replace_rung(Rung::Osc7501, osc_reports);
        let mut transcript_reports: Vec<Report> = self
            .readers()
            .map(ReportedAgent::report)
            .filter(|report| report.reads() == codex::READS)
            .cloned()
            .collect();
        let mut reported_transcript_ids: HashSet<AgentId> = transcript_reports
            .iter()
            .map(|report| report.agent().clone())
            .collect();
        for (id, thread) in &self.codex {
            if let Some(report) = thread.report(id.clone())
                && reported_transcript_ids.insert(id.clone())
            {
                transcript_reports.push(report);
            }
        }
        self.agent_statuses
            .replace_rung(Rung::Transcript, transcript_reports);
        let live: HashSet<AgentId> = self
            .readers()
            .map(|reported| reported.seen().id.clone())
            .chain(self.osc_agents.iter().map(|seen| seen.id.clone()))
            .collect();
        self.agent_statuses.retain_live(&live);
    }

    fn all_agents(&self) -> Vec<Agent> {
        self.readers()
            .map(ReportedAgent::seen)
            .chain(&self.osc_agents)
            .map(|seen| self.agent_statuses.apply(seen))
            .collect()
    }

    fn sleep_facts(&self) -> SleepFacts {
        let agents = self.all_agents();
        assert!(agents.len() <= crate::statuses::AGENTS_MAX);
        let mut topics = BTreeMap::new();
        for agent in &agents {
            let topic = TranscriptHarness::of(agent.harness)
                .and_then(|harness| {
                    let id = agent.session_id.as_ref()?.as_str();
                    self.topics[harness.index()]
                        .get(id)
                        .and_then(|said| crate::sleep::store::clean_topic(said.as_str()))
                })
                .or_else(|| {
                    agent
                        .name
                        .as_ref()
                        .and_then(|name| name.given().or_else(|| name.auto()))
                        .and_then(crate::sleep::store::clean_topic)
                });
            if let Some(topic) = topic {
                topics.insert(agent.pid, topic);
            }
        }
        assert!(topics.len() <= agents.len());
        let flow_views: BTreeSet<ViewId> = self
            .flows
            .values()
            .filter_map(|summary| summary.active_view.and_then(ViewId::of))
            .collect();
        assert!(flow_views.len() <= self.flows.len());
        let orchestrator_views: BTreeSet<ViewId> = self
            .projects
            .iter()
            .flat_map(Projects::orchestrators)
            .filter(|(_, _, terminal, _)| {
                self.orchestrators
                    .get(&terminal.id().view())
                    .is_none_or(|status| status.pacing)
            })
            .map(|(_, _, terminal, _)| terminal.id().view())
            .collect();
        SleepFacts {
            agents,
            topics,
            flow_views,
            orchestrator_views,
        }
    }

    fn orchestrator_facts(&self) -> crate::orchestrators::OrchestratorFacts {
        let Ok(projects) = self.projects.as_ref() else {
            return crate::orchestrators::OrchestratorFacts {
                kept: false,
                views: Vec::new(),
            };
        };
        let mut orchestrators = projects.orchestrators().peekable();
        if orchestrators.peek().is_none() {
            return crate::orchestrators::OrchestratorFacts {
                kept: true,
                views: Vec::new(),
            };
        }
        let agents: &[api::Agent] = &self.local.agents;
        let mut views = Vec::new();
        for (project, worktree_id, terminal, role) in orchestrators {
            let view_id = terminal.id().view();
            let located = self.terminals.get(&view_id).unwrap_or(&Located::Looking);
            let standing = orchestrator_standing(located, agents);
            views.push(crate::orchestrators::OrchestratorFact {
                project_id: project.id(),
                project_name: project.name().as_str().to_owned(),
                project_dir: project.dir().clone(),
                worktree_id,
                view_id,
                role,
                standing,
            });
        }
        crate::orchestrators::OrchestratorFacts { kept: true, views }
    }

    fn talk_view(&self, dir: &Dir) -> Option<crate::talk::TalkViewFact> {
        let projects = self.projects.as_ref().ok()?;
        let project = projects
            .all()
            .iter()
            .find(|project| *project.dir() == *dir)?;
        let worktree = project.worktrees().next()?;
        let agents = self.agents();
        let mut fallback: Option<crate::talk::TalkViewFact> = None;
        for terminal in worktree.layout().terminals() {
            let view_id = terminal.id().view();
            let key = match self.terminals.get(&view_id) {
                Some(Located::Shown(Shown::Listed {
                    key,
                    program: Program::Running { .. },
                    ..
                })) => *key,
                _ => continue,
            };
            let api_key = api::TerminalKey::from(key);
            let agent = agents
                .iter()
                .find(|agent| agent.terminal.as_ref() == Some(&api_key));
            let view_agent = match agent {
                None => crate::talk::TalkViewAgent::None,
                Some(agent) => match AgentStatus::of_api(agent) {
                    AgentStatus::Shell => crate::talk::TalkViewAgent::Shell,
                    status => match Harness::said(Some(agent.runs_in().into())) {
                        Ok(harness) => crate::talk::TalkViewAgent::Known { status, harness },
                        Err(_) => crate::talk::TalkViewAgent::Unknown { status },
                    },
                },
            };
            let fact = crate::talk::TalkViewFact {
                key,
                agent: view_agent,
            };
            if matches!(
                fact.agent,
                crate::talk::TalkViewAgent::Known { .. }
                    | crate::talk::TalkViewAgent::Unknown { .. }
            ) {
                return Some(fact);
            }
            if fallback.is_none() {
                fallback = Some(fact);
            }
        }
        fallback
    }

    fn claude_telemetry_for(
        &self,
        id: &AgentId,
        harness: Harness,
        session_id: Option<&Said>,
    ) -> Option<AgentTelemetry> {
        if harness != Harness::ClaudeCode {
            return None;
        }
        self.claude_telemetry
            .iter()
            .find(|entry| entry.agent == *id)
            .or_else(|| {
                let session_id = session_id?;
                self.claude_telemetry
                    .iter()
                    .find(|entry| entry.session_id.as_ref() == Some(session_id))
            })
            .map(|entry| entry.telemetry.clone())
    }

    fn agents(&self) -> Vec<api::Agent> {
        let mut agents: Vec<api::Agent> = self
            .readers()
            .map(ReportedAgent::seen)
            .chain(&self.osc_agents)
            .map(|seen| {
                let agent = self.agent_statuses.apply(seen);
                let topic = TranscriptHarness::of(agent.harness).and_then(|harness| {
                    let id = agent.session_id.as_ref()?.as_str();
                    self.topics[harness.index()].get(id).cloned()
                });
                let telemetry = seen.telemetry.clone().or_else(|| {
                    self.claude_telemetry_for(&seen.id, seen.harness, seen.session_id.as_ref())
                });
                agent.to_api(topic, telemetry)
            })
            .collect();
        let custom_entrypoint = api::Harness::Custom.prompt_word().map(str::to_owned);
        let mut seen_pids: HashSet<u32> = agents.iter().map(|agent| agent.pid).collect();
        for custom in &self.custom_osc_agents {
            if !seen_pids.insert(custom.id.pid().get()) {
                continue;
            }
            let reported = custom.status.to_api();
            agents.push(api::Agent {
                pid: custom.id.pid().get(),
                harness: Some(api::Harness::Custom.into()),
                session_id: None,
                cwd: custom.cwd.clone().into(),
                status: None,
                status_since: custom.at.map(Into::into),
                started_at: custom.started_at.map(Into::into),
                name: None,
                entrypoint: custom_entrypoint.clone(),
                waiting_for: None,
                terminal: Some(custom.terminal.into()),
                topic: None,
                reported_status: Some(reported),
                status_rung: Some(Rung::Osc7501.to_api().into()),
                subagents: custom.subagents.iter().map(Subagent::to_api).collect(),
                telemetry: None,
                custom_harness: Some(custom.custom_id.clone()),
            });
        }
        for custom in &self.custom_agents {
            if !seen_pids.insert(custom.id.pid().get()) {
                continue;
            }
            agents.push(api::Agent {
                pid: custom.id.pid().get(),
                harness: Some(api::Harness::Custom.into()),
                session_id: None,
                cwd: custom.cwd.clone().into(),
                status: None,
                status_since: custom.started_at.map(Into::into),
                started_at: custom.started_at.map(Into::into),
                name: None,
                entrypoint: custom_entrypoint.clone(),
                waiting_for: None,
                terminal: custom.terminal.map(Into::into),
                topic: None,
                reported_status: Some(api::agent::ReportedStatus::Idle(())),
                status_rung: None,
                subagents: Vec::new(),
                telemetry: None,
                custom_harness: Some(custom.custom_id.clone()),
            });
        }
        bound_fair(
            &mut agents,
            |agent| Some(&mut agent.subagents),
            |subagent| subagent.encoded_len().saturating_add(16),
            HOST_SUBAGENTS_BYTES_MAX,
        );
        agents
    }

    fn unread(&self) -> (u32, Vec<api::UnreadFile>) {
        let claude_code = self.found.unread.iter();
        let claude_code = claude_code.map(|file| file.to_api(Harness::ClaudeCode));
        let pi = self.pi.unread.iter().map(|file| file.to_api(Harness::Pi));
        let mut files: Vec<api::UnreadFile> = claude_code.chain(pi).collect();
        files.sort_by_key(|file| file.pid);
        let count =
            u32::try_from(files.len()).expect("a folder listed in memory has under 2^32 files");
        (count, files)
    }

    fn built_agents(&self) -> Vec<api::Agent> {
        let mut agents = self.agents();
        agents.sort_by_key(|agent| agent.pid);
        agents
    }

    fn built_pull_requests(&self) -> Vec<api::PullRequest> {
        let pull_requests: Vec<_> = self
            .on_github
            .keys()
            .filter_map(|dir| Some(self.pull_request(dir)?.to_api(dir.as_str())))
            .collect();
        assert!(pull_requests.len() <= lune_protocol::github::PULL_REQUESTS_MAX);
        pull_requests
    }

    fn built_issues(&self) -> Vec<api::Issue> {
        let issues: Vec<_> = self
            .on_github
            .keys()
            .filter_map(|dir| Some(self.issue(dir)?.to_api(dir.as_str())))
            .collect();
        assert!(issues.len() <= lune_protocol::github::ISSUES_MAX);
        issues
    }

    fn built_git_statuses(&self) -> Vec<api::GitStatus> {
        let git_statuses: Vec<_> = self
            .statuses
            .iter()
            .map(|(dir, status)| status.to_api(dir.as_str()))
            .collect();
        assert!(git_statuses.len() <= lune_protocol::git::GIT_STATUSES_MAX);
        git_statuses
    }

    fn built_local(&self, now: SystemTime) -> Local {
        let (unread, unread_files) = self.unread();
        Local {
            git_statuses: Arc::new(self.built_git_statuses()),
            agents: Arc::new(self.built_agents()),
            unread,
            pull_requests: Arc::new(self.built_pull_requests()),
            issues: Arc::new(self.built_issues()),
            unread_files: Arc::new(unread_files),
            sayings: Arc::new(self.sayings.fresh(now)),
            projects: Arc::new(self.built_projects()),
            held_views: Arc::new(self.built_held_views()),
            watched_reviews: Arc::clone(&self.local.watched_reviews),
            needs: Arc::clone(&self.local.needs),
            restart_notice: self.restart_tracker.fresh(now),
            launch_warnings: Arc::new(self.launch_warnings.fresh(now)),
            automations: Arc::clone(&self.local.automations),
        }
    }

    fn worktree_for_pull(
        &self,
        pr: &GitHubPullPage,
        hint_dir: Option<&Dir>,
    ) -> Option<(WorktreeId, crate::layouts::Rooted)> {
        let projects = self.projects.as_ref().ok()?;
        let mut by_hint = None;
        for project in projects.all() {
            for (dir, worktree) in project.placed() {
                match self.pull_request(&dir) {
                    Some(found) if found.page.url() == pr.url() => {
                        return Some((
                            worktree.id(),
                            crate::layouts::Rooted {
                                dir,
                                project: project.id(),
                                revision: self.revision,
                            },
                        ));
                    }
                    None if hint_dir == Some(&dir) && by_hint.is_none() => {
                        by_hint = Some((
                            worktree.id(),
                            crate::layouts::Rooted {
                                dir,
                                project: project.id(),
                                revision: self.revision,
                            },
                        ));
                    }
                    Some(_) | None => {}
                }
            }
        }
        by_hint
    }

    fn built_held_views(&self) -> Result<Vec<HeldView>, String> {
        let projects = match &self.projects {
            Ok(projects) => projects,
            Err(why) => return Err(why.clone()),
        };
        let mut held = Vec::new();
        for project in projects.all() {
            for worktree in project.worktrees() {
                for terminal in worktree.layout().terminals() {
                    let (key, folder) = match self.terminals.get(&terminal.id().view()) {
                        Some(Located::Shown(Shown::Listed { key, cwd, .. })) => (
                            Some(*key),
                            cwd.clone()
                                .unwrap_or_else(|| Cwd::Folder(terminal.folder().clone())),
                        ),
                        Some(Located::Shown(Shown::Unlisted(key))) => {
                            (Some(*key), Cwd::Folder(terminal.folder().clone()))
                        }
                        Some(Located::Sleeping(_) | Located::Lost { .. } | Located::Looking)
                        | None => (None, Cwd::Folder(terminal.folder().clone())),
                    };
                    held.push(HeldView {
                        worktree: worktree.id(),
                        terminal: key,
                        folder,
                        ship_log: terminal.is_ship_log(),
                    });
                }
            }
        }
        assert!(
            held.len() <= VIEWS_MAX,
            "at most {VIEWS_MAX} views are kept"
        );
        Ok(held)
    }

    fn built_projects(&self) -> api::projects::Held {
        let projects = match &self.projects {
            Ok(projects) => projects,
            Err(why) => return api::projects::Held::Unkept(why.clone()),
        };
        let worktree = |folder: Dir, given: &str, worktree: WorktreeRef<'_>| {
            let renamed = worktree.renamed().map(Name::as_str);
            let terminals = self.built_terminals(worktree);
            let layout = worktree.layout();
            let tabs = layout.tabs().iter().map(Tab::to_listed).collect();
            let listed_views: Vec<api::ListedView> = layout
                .views()
                .map(|view| {
                    let kind = match view {
                        View::Terminal(_) => api::listed_view::Kind::Terminal(()),
                        View::Welcome(_) => api::listed_view::Kind::Welcome(()),
                        View::Review(_) => api::listed_view::Kind::Review(()),
                        View::Findings(_) => api::listed_view::Kind::Findings(()),
                        View::Dashboard(_) => api::listed_view::Kind::Dashboard(()),
                        View::File { .. } => api::listed_view::Kind::File(()),
                        View::Board(_) => api::listed_view::Kind::Board(()),
                    };
                    api::ListedView {
                        id: view.id().get(),
                        kind: Some(kind),
                    }
                })
                .collect();
            assert!(
                listed_views.len() <= LAYOUT_VIEWS_MAX,
                "a worktree layout holds at most {LAYOUT_VIEWS_MAX} views"
            );
            assert!(
                listed_views
                    .iter()
                    .filter(|view| matches!(view.kind, Some(api::listed_view::Kind::Terminal(()))))
                    .map(|view| view.id)
                    .eq(terminals.iter().map(|terminal| terminal.id)),
                "listed terminal views match terminals in order"
            );
            api::Worktree {
                id: worktree.id().get(),
                name: renamed.unwrap_or(given).to_owned(),
                renamed: renamed.is_some(),
                seen: Some(self.seen(&folder).to_api()),
                folder: folder.as_str().to_owned(),
                terminals,
                used_at: worktree.used().map(|used| used.time().into()),
                tabs,
                listed_views,
                flow: self.flows.get(&worktree.id()).cloned(),
            }
        };
        let holds = |project: &Project| match project.holds() {
            Holds::Folder(own) => {
                let dir = project.dir();
                let given = self.branch(dir).unwrap_or_else(|| dir.last());
                api::project::Holds::Folder(worktree(dir.clone(), given, own.as_ref()))
            }
            Holds::Scratch(own) => {
                let dir = project.dir();
                let given = project.name().as_str();
                api::project::Holds::Scratch(worktree(dir.clone(), given, own.as_ref()))
            }
            Holds::Visit(own) => {
                let dir = project.dir();
                let given = dir.last();
                api::project::Holds::Visit(worktree(dir.clone(), given, own.as_ref()))
            }
            Holds::Clone(rows) => {
                let listing = self.listing(project.dir(), |listed| {
                    let opened: BTreeSet<&Subfolder> = rows.iter().map(|(it, _)| it).collect();
                    let unopened = listed.subfolders()?.iter();
                    let unopened = unopened.filter(|it| !opened.contains(it));
                    Some(api::project::Unopened {
                        subfolders: unopened.map(|it| it.as_str().to_owned()).collect(),
                        folders: Vec::new(),
                    })
                });
                let rows = rows.iter().map(|(subfolder, it)| {
                    let folder = project
                        .dir()
                        .try_at(subfolder)
                        .expect("a held clone worktree's folder fits PATH_BYTES_MAX");
                    let given = match self.branch(&folder) {
                        Some(branch) if subfolder.named_for(branch) => branch,
                        Some(_) | None => subfolder.as_str(),
                    };
                    worktree(folder, given, it.as_ref())
                });
                let clone = api::project::Clone {
                    worktrees: rows.collect(),
                    listing: Some(listing),
                };
                api::project::Holds::Clone(clone)
            }
            Holds::Git(rows) => {
                let listing = self.listing(project.dir(), |listed| {
                    let opened: BTreeSet<&Dir> = rows.iter().map(|(it, _)| it).collect();
                    let unopened = listed.dirs()?.iter().filter(|it| !opened.contains(it));
                    Some(api::project::Unopened {
                        subfolders: Vec::new(),
                        folders: unopened.map(|it| it.as_str().to_owned()).collect(),
                    })
                });
                let rows = rows.iter().map(|(folder, it)| {
                    let given = self.branch(folder).unwrap_or_else(|| folder.last());
                    worktree(folder.clone(), given, it.as_ref())
                });
                let clone = api::project::Clone {
                    worktrees: rows.collect(),
                    listing: Some(listing),
                };
                api::project::Holds::Clone(clone)
            }
        };
        let project = |project: &Project| api::Project {
            id: project.id().get(),
            name: project.name().as_str().to_owned(),
            dir: project.dir().as_str().to_owned(),
            missing: self.missing.contains(project.dir()),
            holds: Some(holds(project)),
        };
        let projects = projects.all().iter().map(project).collect();
        let kept = api::projects::Kept {
            projects,
            version: Some(self.revision.to_api()),
        };
        api::projects::Held::Kept(kept)
    }

    fn listing(
        &self,
        dir: &Dir,
        unopened: impl FnOnce(&Listed) -> Option<api::project::Unopened>,
    ) -> api::project::clone::Listing {
        use api::project::clone::Listing as Said;
        match self.listed.get(dir) {
            None => Said::Unlisted("not listed yet".to_owned()),
            Some(Listing::Unlisted(why)) => Said::Unlisted(why.clone()),
            Some(Listing::Listed(listed)) => unopened(listed).map_or_else(
                || Said::Unlisted("it is laid out as another kind of clone now".to_owned()),
                Said::Unopened,
            ),
        }
    }

    fn built_terminals(&self, worktree: WorktreeRef<'_>) -> Vec<api::Terminal> {
        let terminals: Vec<api::Terminal> = worktree
            .layout()
            .terminals()
            .map(|terminal| self.built_terminal(terminal))
            .collect();
        assert!(
            terminals.len() <= LAYOUT_VIEWS_MAX,
            "a worktree layout holds at most {LAYOUT_VIEWS_MAX} views"
        );
        terminals
    }

    fn built_terminal(&self, terminal: &Terminal) -> api::Terminal {
        use api::terminal::{Ended, Running, State};
        let id = terminal.id().view();
        let found = self.terminals.get(&id).unwrap_or(&Located::Looking);
        let (state, folder) = match found {
            Located::Shown(Shown::Listed {
                key,
                cwd,
                titled,
                program,
            }) => {
                let api_key: api::TerminalKey = (*key).into();
                let folder = cwd
                    .as_ref()
                    .and_then(Cwd::folder)
                    .unwrap_or_else(|| terminal.folder());
                let titled = titled.as_ref().map(Titled::to_api);
                let state = match program {
                    Program::Running { command, doing } => {
                        let command = if terminal.is_ship_log() {
                            terminal.name().map(|name| name.as_str().to_owned())
                        } else {
                            command.as_ref().map(|it| it.as_str().to_owned())
                        };
                        let shell = doing.as_ref().map(Doing::to_api);
                        State::Running(Running {
                            key: Some(api_key),
                            command,
                            titled,
                            shell,
                        })
                    }
                    Program::Ended => State::Ended(Ended {
                        key: Some(api_key),
                        titled,
                    }),
                };
                (state, folder)
            }
            Located::Shown(Shown::Unlisted(key)) => {
                let api_key: api::TerminalKey = (*key).into();
                (State::Unlisted(api_key), terminal.folder())
            }
            Located::Sleeping(asleep) => (
                State::Sleeping(api::terminal::Sleeping {
                    harness: asleep.harness.to_api().into(),
                    topic: asleep.topic.as_ref().map(|topic| topic.as_str().to_owned()),
                    since: Some(asleep.since.to_timestamp()),
                }),
                terminal.folder(),
            ),
            Located::Lost { .. } => (State::StateLost(()), terminal.folder()),
            Located::Looking => (State::StateLooking(()), terminal.folder()),
        };
        let role = terminal.role();
        let orchestrator = role.map(|_| {
            let status = self
                .orchestrators
                .get(&id)
                .copied()
                .unwrap_or(PublicStatus::UNSEEN);
            api::OrchestratorStatus {
                pacing: status.pacing,
                last_pass: status.last_pass.map(prost_types::Timestamp::from),
                state: status.state.to_api().into(),
                end_noted_at: status
                    .state
                    .end_noted_at()
                    .map(prost_types::Timestamp::from),
            }
        });
        #[expect(
            deprecated,
            reason = "state alone says what a terminal does, so its legacy fields stay unset"
        )]
        let built = api::Terminal {
            id: id.get(),
            found: None,
            folder: folder.as_str().to_owned(),
            command: None,
            titled: None,
            shell: None,
            held: false,
            name: terminal.name().map(|name| name.as_str().to_owned()),
            state: Some(state),
            role: role.map(|role| role.to_api().into()),
            orchestrator,
            ship_log: Some(terminal.is_ship_log()),
            ask: terminal.ask().map(lune_domain::projects::AskView::to_api),
        };
        assert_ne!(built.id, 0, "a terminal id is never 0");
        if built.ask.is_some() {
            assert!(
                built.role.is_none(),
                "an ask view cannot carry an orchestrator role"
            );
            assert_eq!(
                built.ship_log,
                Some(false),
                "an ask view cannot be a ship's log"
            );
        }
        built
    }

    fn seen(&self, folder: &Dir) -> Seen {
        if self.missing.contains(folder) {
            return Seen::Missing;
        }
        if !self.statuses.contains_key(folder) {
            return Seen::Unread;
        }
        Seen::Read(Stage::of(self.branch(folder), self.pull_request(folder)))
    }

    fn all_snapshot(&self) -> AllSnapshot {
        AllSnapshot {
            version: self.versions.all(),
            local: Arc::clone(&self.local),
            remotes: self.remotes.snapshot(),
            forwards: Arc::clone(&self.forwards),
        }
    }

    fn local_snapshot(&self) -> LocalSnapshot {
        LocalSnapshot {
            version: self.versions.local(),
            local: Arc::clone(&self.local),
        }
    }

    fn retry_flows_if_owed(&mut self) {
        if self.flows_owed {
            self.notify_flows();
        }
    }

    fn refresh_github(&self, next: &mut Local) -> bool {
        let pulls = replace_if_changed(&mut next.pull_requests, self.built_pull_requests());
        let issues = replace_if_changed(&mut next.issues, self.built_issues());
        pulls || issues
    }

    fn update_agents_and_unread(&mut self) {
        self.notify_flows();
        let agents = self.built_agents();
        let (unread, unread_files) = self.unread();
        let agents_changed = agents != *self.local.agents;
        let unread_changed =
            unread != self.local.unread || unread_files != *self.local.unread_files;
        if !agents_changed && !unread_changed {
            return;
        }
        let mut next = (*self.local).clone();
        if agents_changed {
            next.agents = Arc::new(agents);
        }
        if unread_changed {
            next.unread = unread;
            next.unread_files = Arc::new(unread_files);
        }
        self.publish_local(next);
    }

    fn update_agents(&mut self, flows: bool) {
        if flows {
            self.notify_flows();
        } else {
            self.retry_flows_if_owed();
        }
        let agents = self.built_agents();
        if agents == *self.local.agents {
            return;
        }
        let mut next = (*self.local).clone();
        next.agents = Arc::new(agents);
        self.publish_local(next);
    }

    fn update_git_status(&mut self, was_absent: bool, branch_changed: bool) {
        self.retry_flows_if_owed();
        let mut next = (*self.local).clone();
        let mut changed = replace_if_changed(&mut next.git_statuses, self.built_git_statuses());
        if branch_changed {
            changed |= self.refresh_github(&mut next);
        }
        if was_absent || branch_changed {
            changed |= replace_if_changed(&mut next.projects, self.built_projects());
        }
        if changed {
            self.publish_local(next);
        }
    }

    fn update_github(&mut self, mut found: BTreeMap<Dir, Found>) {
        self.retry_flows_if_owed();
        found.retain(|dir, _| self.statuses.contains_key(dir));
        if found == self.on_github {
            return;
        }
        self.on_github = found;
        let mut next = (*self.local).clone();
        let mut changed = self.refresh_github(&mut next);
        changed |= replace_if_changed(&mut next.projects, self.built_projects());
        if changed {
            self.publish_local(next);
        }
    }

    fn update_projects_and_views(&mut self) {
        self.notify_flows();
        let mut next = (*self.local).clone();
        let mut changed = self.forget_dirs(&mut next);
        changed |= replace_if_changed(&mut next.projects, self.built_projects());
        changed |= replace_if_changed(&mut next.held_views, self.built_held_views());
        if changed {
            self.publish_local(next);
        }
    }

    fn update_missing(&mut self) {
        self.retry_flows_if_owed();
        let mut next = (*self.local).clone();
        let mut changed = self.forget_dirs(&mut next);
        changed |= replace_if_changed(&mut next.projects, self.built_projects());
        if changed {
            self.publish_local(next);
        }
    }

    fn update_projects(&mut self) {
        self.retry_flows_if_owed();
        let projects = self.built_projects();
        if projects == *self.local.projects {
            return;
        }
        let mut next = (*self.local).clone();
        next.projects = Arc::new(projects);
        self.publish_local(next);
    }

    fn update_watched_reviews(&mut self, reviews: Vec<api::WatchedReview>) {
        self.retry_flows_if_owed();
        if reviews == *self.local.watched_reviews {
            return;
        }
        let mut next = (*self.local).clone();
        next.watched_reviews = Arc::new(reviews);
        self.publish_local(next);
    }

    fn places(&self) -> BTreeMap<Dir, String> {
        let Ok(projects) = self.projects.as_ref() else {
            return BTreeMap::new();
        };
        let mut places = BTreeMap::new();
        for project in projects.all() {
            if matches!(project.holds(), Holds::Git(_)) {
                places.insert(project.dir().clone(), project.name().as_str().to_owned());
            }
            for (folder, _) in project.placed() {
                places.insert(folder, project.name().as_str().to_owned());
            }
        }
        places
    }

    fn worktree_dirs(&self) -> Option<BTreeMap<WorktreeId, crate::layouts::Home>> {
        let projects = self.projects.as_ref().ok()?;
        let mut dirs = BTreeMap::new();
        for project in projects.all() {
            for (dir, worktree) in project.placed() {
                let home = crate::layouts::Home {
                    dir,
                    project: project.id(),
                    project_name: project.name().as_str().to_owned(),
                };
                dirs.insert(worktree.id(), home);
            }
        }
        Some(dirs)
    }

    fn view_sessions(&self) -> BTreeMap<ViewId, String> {
        let mut by_key = HashMap::new();
        for (&view, located) in &self.terminals {
            if let Located::Shown(Shown::Listed { key, .. } | Shown::Unlisted(key)) = located {
                by_key.insert(*key, view);
            }
        }
        let mut sessions = BTreeMap::new();
        for agent in self.all_agents() {
            if let (Some(key), Some(session)) = (agent.terminal, agent.session_id.as_ref())
                && let Some(&view) = by_key.get(&key)
            {
                sessions.insert(view, session.as_str().to_owned());
            }
        }
        sessions
    }

    fn notify_flows(&mut self) {
        let Some(sink) = &self.flows_sink else {
            assert!(!self.flows_owed);
            return;
        };
        let mut owed = false;
        if self.told_revision != Some(self.revision)
            && let Some(dirs) = self.worktree_dirs()
        {
            let known = crate::flows::Command::WorktreesKnown {
                dirs,
                revision: self.revision,
            };
            match sink.try_send(known) {
                Ok(()) => self.told_revision = Some(self.revision),
                Err(TrySendError::Full(_) | TrySendError::Disconnected(_)) => owed = true,
            }
        }
        let sessions = self.view_sessions();
        if sessions != self.told_sessions {
            match sink.try_send(crate::flows::Command::AgentSessions(sessions.clone())) {
                Ok(()) => self.told_sessions = sessions,
                Err(TrySendError::Full(_) | TrySendError::Disconnected(_)) => owed = true,
            }
        }
        self.flows_owed = owed;
    }

    fn refresh_timed(&mut self) {
        self.finish_local(None, SystemTime::now());
    }

    fn publish_local(&mut self, next: Local) {
        self.finish_local(Some(next), SystemTime::now());
    }

    fn finish_local(&mut self, mut next: Option<Local>, now: SystemTime) {
        self.sayings.prune(now);
        if !self.sayings.matches(&self.local.sayings) {
            next.get_or_insert_with(|| (*self.local).clone()).sayings =
                Arc::new(self.sayings.fresh(now));
        }
        self.launch_warnings.prune(now);
        if !self.launch_warnings.matches(&self.local.launch_warnings) {
            next.get_or_insert_with(|| (*self.local).clone())
                .launch_warnings = Arc::new(self.launch_warnings.fresh(now));
        }
        if let Some(notice) = self.restart_tracker.tick(now) {
            journal::say(
                &notice.text,
                Noted::of(Kind::RestartResumed).detail(&notice.text),
            );
        }
        let restart = self.restart_tracker.fresh(now);
        if restart != self.local.restart_notice {
            next.get_or_insert_with(|| (*self.local).clone())
                .restart_notice = restart;
        }
        let Some(local) = next else {
            return;
        };
        assert!(self.sayings.matches(&local.sayings));
        assert!(self.launch_warnings.matches(&local.launch_warnings));
        assert_eq!(local.unread as usize, local.unread_files.len());
        if self.local.agents.is_empty() != local.agents.is_empty() {
            let previous = self.agent_presence.send_replace(!local.agents.is_empty());
            assert_eq!(previous, !self.local.agents.is_empty());
        }
        if !Arc::ptr_eq(&self.local.agents, &local.agents) {
            self.note_agent_changes(&local.agents, Instant::now());
        }
        self.versions.bump_local();
        self.local = Arc::new(local);
        let all = self.all_snapshot();
        let only_local = self.local_snapshot();
        self.waiters.wake_both(&all, &only_local);
    }

    fn note_agent_changes(&mut self, agents: &[api::Agent], now: Instant) {
        let was: Vec<&api::Agent> = self.local.agents.iter().chain(&self.left.agents).collect();
        let changes = agent_changes(&was, agents, still_runs);
        self.journal_agent_changes(changes, now);
    }

    fn look_for_ends(&mut self, now: Instant) {
        let left: Vec<&api::Agent> = self.left.agents.iter().collect();
        let changes = agent_changes(&left, &[], still_runs);
        self.journal_agent_changes(changes, now);
    }

    fn journal_agent_changes(&mut self, changes: AgentChanges, now: Instant) {
        let AgentChanges { said, left } = changes;
        for (line, noted) in said {
            journal::say(&line, noted);
        }
        self.left.keep(left, now);
    }

    fn publish_remotes(&mut self) {
        self.versions.bump_remote();
        let all = self.all_snapshot();
        self.waiters.wake_all(&all);
    }

    fn now_all(&mut self) -> AllSnapshot {
        self.refresh_timed();
        self.all_snapshot()
    }

    fn now_local(&mut self) -> LocalSnapshot {
        self.refresh_timed();
        self.local_snapshot()
    }

    fn watch_all(
        &mut self,
        asked: HostVersion,
        decision: oneshot::Sender<WatchDecision<AllSnapshot>>,
    ) {
        self.refresh_timed();
        if asked != self.versions.all() {
            let _ = decision.send(WatchDecision::Now(self.all_snapshot()));
            return;
        }
        self.waiters.retain_open();
        if decision.is_closed() {
            return;
        }
        if self.waiters.is_full() {
            let _ = decision.send(WatchDecision::Full);
            return;
        }
        let (wake, woken) = oneshot::channel();
        let at = self.all_snapshot();
        if decision.send(WatchDecision::Parked { at, woken }).is_ok() {
            self.waiters.push_all(wake);
        }
    }

    fn watch_local(
        &mut self,
        asked: LocalVersion,
        decision: oneshot::Sender<WatchDecision<LocalSnapshot>>,
    ) {
        self.refresh_timed();
        if asked != self.versions.local() {
            let _ = decision.send(WatchDecision::Now(self.local_snapshot()));
            return;
        }
        self.waiters.retain_open();
        if decision.is_closed() {
            return;
        }
        if self.waiters.is_full() {
            let _ = decision.send(WatchDecision::Full);
            return;
        }
        let (wake, woken) = oneshot::channel();
        let at = self.local_snapshot();
        if decision.send(WatchDecision::Parked { at, woken }).is_ok() {
            self.waiters.push_local(wake);
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Contest {
    Won(Harness),
    Unproven,
}

impl Contest {
    fn won_by(self, harness: Harness) -> bool {
        match self {
            Contest::Won(winner) => winner == harness,
            Contest::Unproven => false,
        }
    }
}

fn standing<'a>(
    claude: &'a [ReportedAgent],
    pi: &'a [ReportedAgent],
    agy: &'a [ReportedAgent],
    codex: &'a [ReportedAgent],
    contested: &'a HashMap<AgentId, Contest>,
) -> impl Iterator<Item = &'a ReportedAgent> {
    let stands = |reported: &&ReportedAgent| {
        let seen = reported.seen();
        contested
            .get(&seen.id)
            .is_none_or(|contest| contest.won_by(seen.harness))
    };
    claude
        .iter()
        .chain(pi)
        .chain(agy)
        .chain(codex)
        .filter(stands)
}

fn contested<'a>(reported: impl Iterator<Item = &'a ReportedAgent>) -> HashMap<AgentId, Contest> {
    let mut claims: HashMap<&AgentId, Vec<(Harness, Proof)>> = HashMap::new();
    for reported in reported {
        let seen = reported.seen();
        claims
            .entry(&seen.id)
            .or_default()
            .push((seen.harness, reported.proof()));
    }
    let mut contested = HashMap::new();
    for (agent, claims) in claims {
        assert!(
            claims.len() <= Harness::ALL.len(),
            "each harness's reader claims an agent once"
        );
        if claims.len() == 1 {
            continue;
        }
        let harnesses: HashSet<Harness> = claims.iter().map(|(harness, _)| *harness).collect();
        assert_eq!(
            harnesses.len(),
            claims.len(),
            "each harness's reader claims an agent once"
        );
        contested.insert(agent.clone(), contest_of(&claims));
    }
    contested
}

fn contest_of(claims: &[(Harness, Proof)]) -> Contest {
    let mut started: Vec<(SystemTime, Harness)> = claims
        .iter()
        .filter_map(|(harness, proof)| match proof {
            Proof::Started { written } => Some((*written, *harness)),
            Proof::Dated => None,
        })
        .collect();
    started.sort_unstable_by_key(|(written, _)| std::cmp::Reverse(*written));
    match started.as_slice() {
        [(_, harness)] => Contest::Won(*harness),
        [(last, harness), (before, _), ..] if last > before => Contest::Won(*harness),
        [] | [_, _, ..] => Contest::Unproven,
    }
}

fn osc_report(reads: OscReads, agent: AgentId, terminal: &MuxTerminal) -> Report {
    let (status, subagents) = (terminal.status.clone(), terminal.subagents.clone());
    Report::osc_7501(reads, agent, status, terminal.at, subagents)
}

const OSC_DATED_LATE: Duration = Duration::from_secs(1);

const RUNNERS: [&str; 12] = [
    "sh", "bash", "dash", "zsh", "fish", "env", "node", "bun", "deno", "npx", "bunx", "tsx",
];

fn osc_dated_since(recorded_at: SystemTime, started_at: SystemTime) -> bool {
    recorded_at
        .checked_add(OSC_DATED_LATE)
        .is_none_or(|late| started_at <= late)
}

fn argv_matches_harness(argv: &[String], harness: Harness) -> bool {
    let mut rest = argv;
    loop {
        let Some((first, tail)) = rest.split_first() else {
            return false;
        };
        if arg_matches_harness(first, harness) {
            return true;
        }
        let Some(runner) = basename_lower(first) else {
            return false;
        };
        if runner == "lune" && step_matches_harness(tail, harness) {
            return true;
        }
        if !RUNNERS.contains(&runner.as_str()) {
            return false;
        }
        let Some(next) = tail.iter().position(|word| {
            let word = word.as_str();
            !(word.is_empty() || word.starts_with('-') || (runner == "env" && word.contains('=')))
        }) else {
            return false;
        };
        rest = &tail[next..];
    }
}

fn step_matches_harness(tail: &[String], harness: Harness) -> bool {
    let Some((subcommand, args)) = tail.split_first() else {
        return false;
    };
    if subcommand != "_step" {
        return false;
    }
    let mut index = 0;
    while index < args.len() {
        let arg = args[index].as_str();
        if let Some(value) = arg.strip_prefix("--harness=") {
            return arg_matches_harness(value, harness);
        }
        if arg == "--harness" {
            return args
                .get(index + 1)
                .is_some_and(|value| arg_matches_harness(value, harness));
        }
        index += 1;
    }
    false
}

fn basename_lower(arg: &str) -> Option<String> {
    let base = arg.rsplit('/').next()?;
    let trimmed = base.trim_start_matches('-');
    (!trimmed.is_empty()).then(|| trimmed.to_ascii_lowercase())
}

fn argv_matches_program(argv: &[String], program: &str) -> bool {
    let expected = program.to_ascii_lowercase();
    let mut rest = argv;
    for _ in 0..argv.len() {
        let Some((first, tail)) = rest.split_first() else {
            return false;
        };
        if arg_matches_name(first, &expected) {
            return true;
        }
        let Some(runner) = basename_lower(first) else {
            return false;
        };
        if !RUNNERS.contains(&runner.as_str()) {
            return false;
        }
        let Some(next) = tail.iter().position(|word| {
            let word = word.as_str();
            !(word.is_empty() || word.starts_with('-') || (runner == "env" && word.contains('=')))
        }) else {
            return false;
        };
        rest = &tail[next..];
    }
    false
}

fn arg_matches_name(arg: &str, expected: &str) -> bool {
    arg.split('/').any(|segment| {
        let segment = segment.trim_start_matches('-').trim_start_matches('.');
        let lower = segment.to_ascii_lowercase();
        lower == expected
            || lower
                .strip_prefix(expected)
                .is_some_and(|rest| rest.starts_with('-') || rest.starts_with('.'))
    })
}

fn arg_matches_harness(arg: &str, harness: Harness) -> bool {
    let names: &[&str] = match harness {
        Harness::ClaudeCode => &["claude", "claude-code"],
        Harness::Pi => &["pi", "pi-coding-agent"],
        Harness::Antigravity => &["agy", "antigravity", "antigravity-cli"],
        Harness::Codex => &["codex"],
    };
    arg.split('/').any(|segment| {
        let segment = segment.trim_start_matches('-').trim_start_matches('.');
        let lower = segment.to_ascii_lowercase();
        names.iter().any(|name| {
            lower == *name
                || lower
                    .strip_prefix(name)
                    .is_some_and(|rest| rest.starts_with('-') || rest.starts_with('.'))
        })
    })
}

struct NonEmpty<T> {
    first: T,
    rest: Vec<T>,
}

impl<T> NonEmpty<T> {
    fn single(first: T) -> Self {
        Self {
            first,
            rest: Vec::new(),
        }
    }

    fn push(&mut self, item: T) {
        self.rest.push(item);
    }
}

struct ResolvedOscProcess {
    id: AgentId,
    started_at: Option<SystemTime>,
    cwd: Cwd,
}

fn match_osc_candidate<'a, T, K: Ord>(
    candidates: &NonEmpty<&'a T>,
    front_pid: Option<AgentPid>,
    pid_of: impl Fn(&T) -> AgentPid,
    fallback_key: impl Fn(&T) -> K,
) -> &'a T {
    if let Some(front_pid) = front_pid {
        if pid_of(candidates.first) == front_pid {
            return candidates.first;
        }
        if let Some(&matched) = candidates
            .rest
            .iter()
            .find(|&&seen| pid_of(seen) == front_pid)
        {
            return matched;
        }
    }
    if candidates.rest.is_empty() {
        return candidates.first;
    }
    let mut best = candidates.first;
    let mut best_key = fallback_key(best);
    for &candidate in &candidates.rest {
        let key = fallback_key(candidate);
        if key < best_key {
            best = candidate;
            best_key = key;
        }
    }
    best
}

fn osc_candidate_in_foreground(
    terminal: &MuxTerminal,
    pid: AgentPid,
    known_pids: &HashSet<AgentPid>,
    custom_pids: &HashSet<AgentPid>,
) -> bool {
    assert!(known_pids.contains(&pid) || custom_pids.contains(&pid));
    match &terminal.front {
        None => true,
        Some(front) if front.pid == pid => true,
        Some(front) if front.pid == terminal.root => false,
        Some(front) => !known_pids.contains(&front.pid) && !custom_pids.contains(&front.pid),
    }
}

fn resolve_fresh_osc_process(
    cache: &mut HashMap<(TerminalKey, AgentPid), CachedProcess>,
    troubles: &mut Troubles,
    known_pids: &HashSet<AgentPid>,
    key: TerminalKey,
    terminal: &MuxTerminal,
) -> Option<ResolvedOscProcess> {
    if terminal.shell_idle {
        return None;
    }
    let front = terminal.front.as_ref()?;
    if !terminal.harness.matches_argv(&front.argv) {
        return None;
    }
    let pid = front.pid;
    if known_pids.contains(&pid) {
        return None;
    }
    let (id, started_at, cwd) = resolve_osc_process(cache, troubles, key, terminal, pid)?;
    assert_eq!(id.pid(), pid);
    assert!(!known_pids.contains(&id.pid()));
    if let (Some(recorded_at), Some(started_at)) = (terminal.at, started_at)
        && !osc_dated_since(recorded_at, started_at)
    {
        return None;
    }
    Some(ResolvedOscProcess {
        id,
        started_at,
        cwd,
    })
}

fn resolve_osc_process(
    cache: &mut HashMap<(TerminalKey, AgentPid), CachedProcess>,
    troubles: &mut Troubles,
    key: TerminalKey,
    terminal: &MuxTerminal,
    pid: AgentPid,
) -> Option<(AgentId, Option<SystemTime>, Cwd)> {
    let parsed_cwd = terminal.cwd.clone();
    if let Some(cached) = cache.get(&(key, pid)) {
        let cwd = parsed_cwd.or_else(|| cached.cwd.clone())?;
        return Some((cached.id.clone(), cached.started_at, cwd));
    }
    let start = process::start(pid.get())?;
    let id = AgentId::new(pid, start);
    let started_at = process::started(pid.get());
    let process_cwd = if parsed_cwd.is_some() {
        None
    } else {
        process_cwd_or_trouble(pid, troubles)
    };
    let cwd = parsed_cwd.or_else(|| process_cwd.clone())?;
    cache.insert(
        (key, pid),
        CachedProcess {
            id: id.clone(),
            started_at,
            cwd: process_cwd,
        },
    );
    Some((id, started_at, cwd))
}

fn process_cwd_or_trouble(pid: AgentPid, troubles: &mut Troubles) -> Option<Cwd> {
    match process::cwd(pid.get()) {
        Ok(path) => {
            let Some(text) = path.to_str() else {
                troubles.say(format!("agent {pid}'s cwd {} is not UTF-8", path.display()));
                return None;
            };
            match Cwd::parse_normalized(text) {
                Ok(cwd) => Some(cwd),
                Err(why) => {
                    troubles.say(format!("agent {pid}'s cwd is invalid: {why}"));
                    None
                }
            }
        }
        Err(process::Unread::Gone) => None,
        Err(process::Unread::Failed(why)) => {
            troubles.say(format!("agent {pid}'s cwd is unread: {why}"));
            None
        }
    }
}

fn still_runs(pid: u32) -> bool {
    let Some(pid) = rustix::process::Pid::from_raw(i32::try_from(pid).unwrap_or(0)) else {
        return false;
    };
    match rustix::process::test_kill_process(pid) {
        Ok(()) => true,
        Err(error) => error != rustix::io::Errno::SRCH,
    }
}

fn agent_named(agent: &api::Agent) -> String {
    let named = agent
        .name
        .as_ref()
        .map(|name| name.text.trim())
        .filter(|text| !text.is_empty());
    match named {
        Some(name) => name.to_owned(),
        None => format!("pid {}", agent.pid),
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
enum AgentChange {
    Waits(BlockedReason),
    StopsWaiting,
    Ends,
}

fn agent_change(agent: &api::Agent, change: AgentChange) -> (String, Noted) {
    let named = agent_named(agent);
    let (kind, said, detail, reason) = match change {
        AgentChange::Waits(waits) => {
            let (detail, reason) = match waits {
                BlockedReason::Permission => ("a permission prompt", "permission"),
                BlockedReason::Question => ("an answer", "question"),
                BlockedReason::Auth => ("a sign-in", "auth"),
                BlockedReason::Dialog => ("a dialog", "dialog"),
                BlockedReason::Other(_) | BlockedReason::Unspecified => ("you", "wants"),
            };
            (
                Kind::AgentWaiting,
                format!("waits on {detail}"),
                Some(detail),
                Some(reason),
            )
        }
        AgentChange::StopsWaiting => (
            Kind::AgentStoppedWaiting,
            "no longer waits".to_owned(),
            None,
            None,
        ),
        AgentChange::Ends => (Kind::AgentEnded, "ended".to_owned(), None, None),
    };
    let line = format!("agent pid {} in {} {said}", agent.pid, agent.cwd);
    let mut noted = Noted::of(kind).agent(&named).worktree(&agent.cwd);
    if let Some(detail) = detail {
        noted = noted.detail(detail);
    }
    if let Some(reason) = reason {
        noted = noted.reason(reason);
    }
    if let Some(terminal) = agent.terminal.as_ref()
        && let Some(id) = std::num::NonZeroU32::new(terminal.id)
        && let Some(made_at) = terminal.made_at
        && let Ok(made) = lune_protocol::made::Made::read(made_at)
    {
        noted = noted.terminal(id, made);
    }
    (line, noted)
}

struct AgentChanges {
    said: Vec<(String, Noted)>,
    left: Vec<api::Agent>,
}

fn agent_changes(
    was: &[&api::Agent],
    now: &[api::Agent],
    runs: impl Fn(u32) -> bool,
) -> AgentChanges {
    let now_by_pid: HashMap<u32, &api::Agent> =
        now.iter().map(|agent| (agent.pid, agent)).collect();
    let mut said = Vec::new();
    let mut left = Vec::new();
    for &agent in was {
        match now_by_pid.get(&agent.pid) {
            Some(after) => match (AgentStatus::of_api(agent), AgentStatus::of_api(after)) {
                (AgentStatus::Blocked { .. }, AgentStatus::Blocked { .. }) => {}
                (_, AgentStatus::Blocked { reason, .. }) => {
                    said.push(agent_change(after, AgentChange::Waits(reason)));
                }
                (AgentStatus::Blocked { .. }, _) => {
                    said.push(agent_change(after, AgentChange::StopsWaiting));
                }
                _ => {}
            },
            None if !runs(agent.pid) => said.push(agent_change(agent, AgentChange::Ends)),
            None if left.len() < LEFT_AGENTS_MAX => left.push(agent.clone()),
            None => {}
        }
    }
    assert!(said.len() + left.len() <= was.len());
    AgentChanges { said, left }
}

#[cfg(test)]
mod tests {
    use std::num::NonZeroU32;
    use std::time::{Duration, UNIX_EPOCH};

    use lune_domain::agent::Declared;
    use lune_domain::mux::OwnMade;
    use lune_domain::projects::{Change, Id, Made, Opens, Spot, Subfolder, View};
    use lune_protocol::agent_status::{AgentStatus, BlockedReason};
    use lune_protocol::program_status::{
        AppName, ChildId, ChildProgramStatus, Message, OscBlockedKind, ProgramPhase, ProgramStatus,
        ProgramStatuses, Progress, Title,
    };

    use super::*;
    use crate::agent::Sighting;
    use crate::statuses::{ActiveStatus, RungUpdate};

    #[test]
    fn an_orchestrator_stands_by_its_terminal_and_its_agent() {
        let terminal = TerminalKey::of(&api::TerminalKey {
            id: 1,
            made_at: Some(prost_types::Timestamp::default()),
        })
        .unwrap();
        let claude = api::Agent {
            pid: 9,
            harness: Some(api::Harness::ClaudeCode.into()),
            reported_status: Some(api::agent::ReportedStatus::Idle(())),
            terminal: Some(terminal.into()),
            ..api::Agent::default()
        };
        let runs = |doing: Option<Doing>| {
            Located::Shown(Shown::Listed {
                key: terminal,
                cwd: None,
                titled: None,
                program: Program::Running {
                    command: None,
                    doing,
                },
            })
        };
        let ended = Located::Shown(Shown::Listed {
            key: terminal,
            cwd: None,
            titled: None,
            program: Program::Ended,
        });
        let at_prompt = runs(Some(Doing::Ready));
        let stands = |located: &Located, agents: &[api::Agent]| {
            let standing = orchestrator_standing(located, agents);
            assert!(standing.status().is_none() || standing.harness() == Some(Harness::ClaudeCode));
            standing
        };
        let none = Standing::Running {
            key: terminal,
            agent: None,
        };
        assert_eq!(stands(&Located::Looking, &[]), Standing::Looking);
        let lost = |restores| stands(&Located::Lost { restores }, &[]);
        assert_eq!(lost(false), Standing::Ended);
        assert_eq!(lost(true), Standing::Looking, "it is being restored");
        assert_eq!(stands(&ended, &[]), Standing::Ended);
        assert_eq!(stands(&at_prompt, &[]), Standing::Ended);
        assert_eq!(stands(&runs(None), &[]), none);
        assert_eq!(
            stands(&Located::Shown(Shown::unlisted(terminal)), &[]),
            none
        );
        let agents = [claude];
        assert!(matches!(
            stands(&at_prompt, &agents),
            Standing::Running { agent: Some(_), .. }
        ));
    }

    #[test]
    fn an_orchestrator_is_the_first_started_of_the_agents_in_its_terminal() {
        let started = |pid: u32, harness: api::Harness, seconds: Option<i64>| api::Agent {
            pid,
            harness: Some(harness.into()),
            started_at: seconds.map(|seconds| prost_types::Timestamp { seconds, nanos: 0 }),
            reported_status: Some(api::agent::ReportedStatus::Idle(())),
            terminal: Some(key(1).into()),
            ..api::Agent::default()
        };
        let custom = started(100, api::Harness::Custom, Some(5));
        let undated = started(200, api::Harness::Codex, None);
        let child = started(300, api::Harness::Pi, Some(20));
        let elsewhere = api::Agent {
            terminal: Some(key(2).into()),
            ..started(400, api::Harness::Pi, Some(1))
        };
        let orchestrator = started(90_000, api::Harness::ClaudeCode, Some(10));
        let located = Located::Shown(Shown::unlisted(key(1)));

        let by_pid = [custom, undated, child, elsewhere, orchestrator];
        let mut reversed = by_pid.clone();
        reversed.reverse();
        for agents in [&by_pid, &reversed] {
            let standing = orchestrator_standing(&located, agents);
            assert_eq!(standing.harness(), Some(Harness::ClaudeCode));
            assert_eq!(
                orchestrator_agent(key(1), agents).map(|agent| agent.pid),
                Some(90_000)
            );
        }
    }

    #[test]
    fn agents_are_journaled_as_they_wait_stop_waiting_and_end() {
        let agent = |pid: u32, reported_status: api::agent::ReportedStatus| api::Agent {
            pid,
            session_id: Some(format!("session-{pid}")),
            cwd: format!("/w/{pid}"),
            reported_status: Some(reported_status),
            ..api::Agent::default()
        };
        let busy = || api::agent::ReportedStatus::Working(());
        let idle = || api::agent::ReportedStatus::Idle(());
        let waiting = |reason| {
            api::agent::ReportedStatus::Blocked(api::BlockedStatus {
                reason,
                message: None,
            })
        };
        let asks = api::Agent {
            name: Some(api::Name {
                text: "fix the bug".to_owned(),
                source: None,
            }),
            ..agent(
                1,
                waiting(Some(api::blocked_status::Reason::Known(
                    api::WaitingFor::PermissionPrompt.into(),
                ))),
            )
        };
        let was = [
            agent(1, busy()),
            agent(2, waiting(None)),
            agent(3, busy()),
            agent(4, busy()),
            agent(5, idle()),
        ];
        let now = [
            asks,
            agent(2, busy()),
            agent(5, waiting(None)),
            agent(6, waiting(None)),
        ];
        let runs = |pid| pid == 4;
        let was: Vec<&api::Agent> = was.iter().collect();
        let AgentChanges {
            said: changes,
            left,
        } = agent_changes(&was, &now, runs);
        let left: Vec<u32> = left.iter().map(|agent| agent.pid).collect();
        assert_eq!(left, [4], "it left the list and still runs");
        let told: Vec<(Kind, Option<&str>, Option<&str>)> = changes
            .iter()
            .map(|(_, noted)| (noted.kind, noted.agent.as_deref(), noted.detail.as_deref()))
            .collect();
        assert_eq!(
            told,
            [
                (
                    Kind::AgentWaiting,
                    Some("fix the bug"),
                    Some("a permission prompt")
                ),
                (Kind::AgentStoppedWaiting, Some("pid 2"), None),
                (Kind::AgentEnded, Some("pid 3"), None),
                (Kind::AgentWaiting, Some("pid 5"), Some("you")),
            ]
        );
        let (line, noted) = &changes[0];
        assert_eq!(line, "agent pid 1 in /w/1 waits on a permission prompt");
        for (line, noted) in &changes {
            assert!(!line.contains("session-"), "{line}");
            assert!(!format!("{noted:?}").contains("session-"), "{noted:?}");
        }
        assert_eq!(noted.worktree.as_deref(), Some("/w/1"));
        let nothing = agent_changes(&[], &now, runs);
        assert!(nothing.said.is_empty() && nothing.left.is_empty());
    }

    fn key(id: u32) -> TerminalKey {
        TerminalKey {
            id: NonZeroU32::new(id).unwrap(),
            made: OwnMade::from_nanos(10),
        }
    }

    fn mux_terminals(
        terminals: impl IntoIterator<Item = (TerminalKey, server::Terminal)>,
    ) -> BTreeMap<TerminalKey, MuxTerminal> {
        terminals
            .into_iter()
            .filter_map(|(key, terminal)| Some((key, MuxTerminal::of(&terminal)?)))
            .collect()
    }

    fn cwd(path: &str) -> Cwd {
        Cwd::parse(path).unwrap()
    }

    fn heard(written: &str) -> server::Terminal {
        let square = lune_mux::screen::Size::new(80, 80).unwrap();
        let mut screen = lune_mux::screen::Screen::new(square, 0).unwrap();
        screen.write(written.as_bytes()).unwrap();
        server::Terminal {
            tag: lune_protocol::tag::Tag::parse(b"t".to_vec()).unwrap(),
            size: None,
            cwd: Some(cwd("/w")),
            title: String::new(),
            is: Is::Running {
                root: AgentPid::new(100).unwrap(),
                front: None,
                doing: None,
                resumes: None,
                statuses: screen.program_statuses(),
                viewers: 0,
                last_input_at: None,
            },
        }
    }

    #[test]
    fn a_harness_s_own_dialog_blocks_the_agent_itself_and_is_no_subagent() {
        let told = |written: &str| {
            let terminal = MuxTerminal::of(&heard(written))?;
            let subagents: Vec<String> = terminal
                .subagents
                .iter()
                .map(|subagent| subagent.id.as_str().to_owned())
                .collect();
            let MuxHarness::Builtin(reads) = terminal.harness else {
                return None;
            };
            Some((reads.harness(), terminal.status, subagents))
        };
        let blocked = |reason| ActiveStatus::Blocked {
            reason,
            message: None,
        };
        let trust = "\x1b]7501;state=blocked:app=codex:kind=permission:id=startup/trust\x1b\\";
        let update = "\x1b]7501;state=blocked:app=codex:kind=question:id=startup/update\x1b\\";
        let answered = "\x1b]7501;state=clear:id=startup/trust\x1b\\";
        let idle = "\x1b]7501;state=idle:app=codex\x1b\\";
        let subagent = "\x1b]7501;state=working:id=sub-1\x1b\\";

        assert_eq!(
            told(trust),
            Some((
                Harness::Codex,
                ActiveStatus::Blocked {
                    reason: BlockedReason::Permission,
                    message: Some(
                        lune_protocol::program_status::Message::parse(
                            "message",
                            "Codex is waiting for folder trust"
                        )
                        .unwrap()
                    ),
                },
                vec![]
            )),
            "Codex asks for trust before it reports a root record"
        );
        assert_eq!(told(&format!("{trust}{answered}")), None);
        assert_eq!(
            told(&format!("{trust}{answered}{idle}")),
            Some((Harness::Codex, ActiveStatus::Stopped, vec![]))
        );
        assert_eq!(
            told(&format!("{idle}{update}{subagent}")),
            Some((
                Harness::Codex,
                blocked(BlockedReason::Question),
                vec!["sub-1".to_owned()]
            )),
            "a dialog over the chat blocks the agent, and a child that is no dialog stays a subagent"
        );

        let claude = "\x1b]7501;state=working:app=claude-code\x1b\\";
        let claude_child = "\x1b]7501;state=blocked:kind=permission:id=startup/trust\x1b\\";
        assert_eq!(
            told(&format!("{claude}{claude_child}")),
            Some((
                Harness::ClaudeCode,
                ActiveStatus::Working,
                vec!["startup/trust".to_owned()]
            )),
            "a harness that declares no dialogs keeps every child as a subagent"
        );
        let rootless =
            "\x1b]7501;state=blocked:app=claude-code:kind=permission:id=startup/trust\x1b\\";
        assert_eq!(told(rootless), None);
        let no_dialog = "\x1b]7501;state=working:app=codex:id=sub-1\x1b\\";
        assert_eq!(told(no_dialog), None, "a subagent alone names no agent");
    }

    #[test]
    fn custom_agent_from_osc_7501_and_process_scan_reports_custom_harness() {
        let registry = crate::custom_agents::parse_agents_toml(
            r#"
[agents.opencode]
program = "opencode"
osc_7501_app = "opencode"
"#,
        );
        let screen_state = heard("\x1b]7501;state=working:app=opencode\x1b\\");
        let terminal = MuxTerminal::of_with(&screen_state, &registry).unwrap();
        assert_eq!(
            terminal.harness,
            MuxHarness::Custom {
                id: "opencode".to_owned(),
                program: "opencode".to_owned(),
            }
        );
        assert_eq!(terminal.status, ActiveStatus::Working);

        let wake = || mpsc::sync_channel(1).0;
        let core = start(Wakes {
            git: wake(),
            github: wake(),
            projects: wake(),
        })
        .unwrap();
        let pid = AgentPid::new(std::process::id()).unwrap();
        let start_id = process::start(pid.get()).unwrap();
        let id = AgentId::new(pid, start_id);
        let seen = crate::custom_agents::CustomSeenAgent {
            id,
            custom_id: "opencode".to_owned(),
            cwd: Cwd::parse("/w").unwrap(),
            started_at: None,
            terminal: Some(key(12)),
        };
        core.send(Command::CustomAgents(vec![seen])).unwrap();
        let listed = ask(&core, Command::List).unwrap();
        let custom = listed
            .agents
            .iter()
            .find(|agent| agent.custom_harness.as_deref() == Some("opencode"))
            .expect("custom agent is listed");
        assert_eq!(custom.harness, Some(api::Harness::Custom.into()));
        assert_eq!(custom.custom_harness.as_deref(), Some("opencode"));
        assert_eq!(custom.status, None);
        assert_eq!(custom.waiting_for, None);
        assert_eq!(
            custom.reported_status,
            Some(api::agent::ReportedStatus::Idle(()))
        );

        let child_pid = AgentPid::new(pid.get().saturating_add(1)).unwrap();
        let shell_pid = AgentPid::new(pid.get().saturating_add(2)).unwrap();
        let mux_terminal = MuxTerminal {
            cwd: Some(Cwd::parse("/w").unwrap()),
            root: shell_pid,
            front: Some(server::Foreground {
                pid: child_pid,
                argv: vec!["cargo".to_owned(), "test".to_owned()],
            }),
            shell_idle: false,
            harness: MuxHarness::Custom {
                id: "opencode".to_owned(),
                program: "opencode".to_owned(),
            },
            status: ActiveStatus::Working,
            at: None,
            subagents: Vec::new(),
        };
        core.send(Command::MuxTerminals(BTreeMap::from([(
            key(12),
            mux_terminal,
        )])))
        .unwrap();
        let listed = ask(&core, Command::List).unwrap();
        let working = listed
            .agents
            .iter()
            .find(|agent| agent.custom_harness_name() == Some("opencode"))
            .expect("custom agent stays listed while running child command");
        assert_eq!(working.pid, pid.get());
        assert_eq!(working.status, None);
        assert_eq!(working.waiting_for, None);
        assert_eq!(
            working.reported_status,
            Some(api::agent::ReportedStatus::Working(()))
        );
        assert_eq!(working.status_rung, Some(api::StatusRung::Osc7501.into()));
    }

    #[test]
    fn osc_7501_overrides_lower_rung_and_yields_when_agent_leaves_foreground() {
        let wake = || mpsc::sync_channel(1).0;
        let core = start(Wakes {
            git: wake(),
            github: wake(),
            projects: wake(),
        })
        .unwrap();
        let pid = AgentPid::new(std::process::id()).unwrap();
        let start_id = process::start(pid.get()).unwrap();
        let id = AgentId::new(pid, start_id);
        let terminal = key(7);
        let at = |secs| UNIX_EPOCH + Duration::from_secs(secs);

        let sighting = Sighting {
            session_id: Said::new("s1".to_owned()),
            cwd: Cwd::parse("/w").unwrap(),
            started_at: Some(at(1)),
            name: None,
            entrypoint: Said::new("cli".to_owned()),
            terminal: Some(terminal),
        };
        let feed = RungUpdate::Active {
            status: ActiveStatus::Working,
            at: Some(at(10)),
        };
        let proof = Proof::Started { written: at(10) };
        let reported = ReportedAgent::new(claude::READS, id, sighting, feed, proof);
        core.send(Command::Agents(Scan {
            agents: vec![reported],
            unread: Vec::new(),
        }))
        .unwrap();

        let listed = || ask(&core, Command::List).unwrap().agents;
        let initial = listed();
        assert_eq!(initial.len(), 1);
        assert_eq!(AgentStatus::of_api(&initial[0]), AgentStatus::Working);
        assert_eq!(initial[0].status_rung, Some(api::StatusRung::Feed.into()));

        let app = AppName::parse("claude-code").unwrap();
        let root_status = ProgramStatus {
            phase: ProgramPhase::Blocked {
                kind: Some(OscBlockedKind::Permission),
                message: Some(Message::parse("message", "approve touch").unwrap()),
            },
            app: Some(app.clone()),
            title: None,
            at: Some(at(20)),
        };
        let child_status = ChildProgramStatus {
            id: ChildId::parse("sub-1").unwrap(),
            status: ProgramStatus {
                phase: ProgramPhase::Working {
                    progress: Progress::new(50),
                },
                app: Some(app.clone()),
                title: Some(Title::parse("title", "Explore").unwrap()),
                at: Some(at(21)),
            },
        };
        let mux_terminal = |front_pid: AgentPid, statuses: ProgramStatuses| {
            (
                terminal,
                server::Terminal {
                    tag: lune_protocol::tag::Tag::parse(b"t".to_vec()).unwrap(),
                    size: None,
                    cwd: Some(cwd("/w")),
                    title: String::new(),
                    is: Is::Running {
                        root: AgentPid::new(100).unwrap(),
                        front: Some(server::Foreground {
                            pid: front_pid,
                            argv: vec!["claude".to_owned()],
                        }),
                        doing: None,
                        resumes: None,
                        statuses,
                        viewers: 0,
                        last_input_at: None,
                    },
                },
            )
        };

        let statuses = ProgramStatuses::new(Some(root_status), vec![child_status]).unwrap();
        core.send(Command::MuxTerminals(mux_terminals([mux_terminal(
            pid,
            statuses.clone(),
        )])))
        .unwrap();
        let after = listed();
        assert_eq!(after.len(), 1);
        assert_eq!(
            AgentStatus::of_api(&after[0]),
            AgentStatus::Blocked {
                reason: BlockedReason::Permission,
                message: Message::parse("message", "approve touch").ok(),
            }
        );
        assert_eq!(after[0].status_rung, Some(api::StatusRung::Osc7501.into()));
        assert_eq!(after[0].subagents.len(), 1);
        assert_eq!(after[0].subagents[0].id, "sub-1");
        assert_eq!(after[0].subagents[0].title.as_deref(), Some("Explore"));
        assert_eq!(
            after[0].subagents[0].phase,
            Some(api::subagent::Phase::Working(api::WorkingStatus {
                progress: Some(50)
            }))
        );

        let stopped = ProgramStatuses::with_root(ProgramStatus {
            phase: ProgramPhase::Idle,
            app: Some(app),
            title: None,
            at: Some(at(22)),
        });
        core.send(Command::MuxTerminals(mux_terminals([mux_terminal(
            pid, stopped,
        )])))
        .unwrap();
        let interrupted = listed();
        assert_eq!(AgentStatus::of_api(&interrupted[0]), AgentStatus::Stopped);
        assert!(!interrupted[0].is_finished_turn());

        core.send(Command::MuxTerminals(mux_terminals([mux_terminal(
            AgentPid::new(100).unwrap(),
            statuses,
        )])))
        .unwrap();
        let fallback = listed();
        assert_eq!(fallback.len(), 1);
        assert_eq!(AgentStatus::of_api(&fallback[0]), AgentStatus::Working);
        assert_eq!(fallback[0].status_rung, Some(api::StatusRung::Feed.into()));
        assert_eq!(fallback[0].subagents, []);
    }

    #[test]
    fn a_line_naming_this_machine_takes_no_word_of_a_watch_until_it_names_another() {
        use crate::remote::Line;

        let wake = || mpsc::sync_channel(1).0;
        let core = start(Wakes {
            git: wake(),
            github: wake(),
            projects: wake(),
        })
        .unwrap();
        let machine = |name: &str| name.parse::<Destination>().unwrap();
        let hosts = |lines| Command::Hosts(Named::new(lines, 0).unwrap());
        let heard = |name: &str| {
            let (answer, _answered) = oneshot::channel();
            Command::Remote {
                destination: machine(name),
                reached: Reached::Host(Box::default()),
                answer,
            }
        };
        let told = || {
            let snapshot = ask(&core, Command::HostAll).unwrap();
            snapshot
                .remotes
                .list()
                .iter()
                .map(|remote| (remote.destination.clone(), remote.reached.clone().unwrap()))
                .collect::<Vec<_>>()
        };
        let said = |name: &str, reached| (name.to_owned(), reached);
        let host = || api::remote::Reached::Host(api::remote::Host::default());
        let (here, reaching) = (
            api::remote::Reached::Here(()),
            api::remote::Reached::Reaching(()),
        );

        core.send(hosts(vec![
            Line::Here(machine("nixos")),
            Line::Far(machine("vps")),
        ]))
        .unwrap();
        assert_eq!(
            told(),
            [said("nixos", here.clone()), said("vps", reaching.clone())]
        );
        core.send(heard("nixos")).unwrap();
        core.send(heard("vps")).unwrap();
        assert_eq!(told(), [said("nixos", here), said("vps", host())]);

        core.send(hosts(vec![
            Line::Far(machine("nixos")),
            Line::Far(machine("vps")),
        ]))
        .unwrap();
        assert_eq!(told(), [said("nixos", reaching), said("vps", host())]);
    }

    #[test]
    fn osc_7501_rejects_unrelated_foreground_stopped_and_stale_unmatched_records() {
        let words = |items: &[&str]| items.iter().map(|s| (*s).to_owned()).collect::<Vec<_>>();
        assert!(argv_matches_harness(
            &words(&["claude"]),
            Harness::ClaudeCode
        ));
        assert!(argv_matches_harness(
            &words(&["/usr/bin/env", "FOO=1", "node", "/opt/claude-code/cli.js"]),
            Harness::ClaudeCode,
        ));
        assert!(argv_matches_harness(
            &words(&["/bin/sh", "/tmp/claude.sh"]),
            Harness::ClaudeCode
        ));
        assert!(argv_matches_harness(
            &words(&["pi", "--continue"]),
            Harness::Pi
        ));
        assert!(argv_matches_harness(&words(&["agy"]), Harness::Antigravity));
        assert!(!argv_matches_harness(
            &words(&["vim", "README.md"]),
            Harness::ClaudeCode
        ));
        assert!(!argv_matches_harness(
            &words(&["cat", "claude.log"]),
            Harness::ClaudeCode
        ));
        assert!(!argv_matches_harness(&words(&["zsh"]), Harness::ClaudeCode));
        assert!(!argv_matches_harness(
            &words(&["/bin/sh", "-c", "echo hi"]),
            Harness::ClaudeCode
        ));
        assert!(!argv_matches_harness(&[], Harness::ClaudeCode));

        let at = |secs| UNIX_EPOCH + Duration::from_secs(secs);
        assert!(osc_dated_since(at(10), at(10)));
        assert!(osc_dated_since(at(10), at(11)));
        assert!(!osc_dated_since(at(10), at(12)));

        let wake = || mpsc::sync_channel(1).0;
        let core = start(Wakes {
            git: wake(),
            github: wake(),
            projects: wake(),
        })
        .unwrap();
        let pid = AgentPid::new(std::process::id()).unwrap();
        let root_pid = AgentPid::new(if pid.get() == 100 { 101 } else { 100 }).unwrap();
        let app = AppName::parse("claude-code").unwrap();
        let make_terminal = |argv: &[&str], doing: Option<Doing>, recorded_at: SystemTime| {
            (
                key(9),
                server::Terminal {
                    tag: lune_protocol::tag::Tag::parse(b"t".to_vec()).unwrap(),
                    size: None,
                    cwd: Some(cwd("/w")),
                    title: String::new(),
                    is: Is::Running {
                        root: root_pid,
                        front: Some(server::Foreground {
                            pid,
                            argv: words(argv),
                        }),
                        doing,
                        resumes: None,
                        statuses: ProgramStatuses::with_root(ProgramStatus {
                            phase: ProgramPhase::Working { progress: None },
                            app: Some(app.clone()),
                            title: None,
                            at: Some(recorded_at),
                        }),
                        viewers: 0,
                        last_input_at: None,
                    },
                },
            )
        };
        let listed = || ask(&core, Command::List).unwrap().agents;
        let mut presence = ask(&core, Command::AgentPresence).unwrap();
        assert!(!*presence.borrow());

        core.send(Command::MuxTerminals(mux_terminals([make_terminal(
            &["vim", "notes.txt"],
            None,
            SystemTime::now(),
        )])))
        .unwrap();
        assert_eq!(listed(), []);

        core.send(Command::MuxTerminals(mux_terminals([make_terminal(
            &["claude"],
            Some(Doing::Stopped {
                command: None,
                at: SystemTime::now(),
            }),
            SystemTime::now(),
        )])))
        .unwrap();
        assert_eq!(listed(), []);

        core.send(Command::MuxTerminals(mux_terminals([make_terminal(
            &["claude"],
            None,
            at(1),
        )])))
        .unwrap();
        assert_eq!(listed(), []);

        core.send(Command::MuxTerminals(mux_terminals([make_terminal(
            &["claude"],
            None,
            SystemTime::now(),
        )])))
        .unwrap();
        let active = listed();
        assert_eq!(active.len(), 1);
        assert_eq!(active[0].status_rung, Some(api::StatusRung::Osc7501.into()));
        assert!(*presence.borrow_and_update());
        core.send(Command::MuxTerminals(BTreeMap::new())).unwrap();
        assert_eq!(listed(), []);
        assert!(!*presence.borrow());
    }

    #[test]
    fn a_process_that_execs_into_another_harness_is_that_harness() {
        let wake = || mpsc::sync_channel(1).0;
        let core = start(Wakes {
            git: wake(),
            github: wake(),
            projects: wake(),
        })
        .unwrap();
        let pid = AgentPid::new(std::process::id()).unwrap();
        let root_pid = AgentPid::new(if pid.get() == 100 { 101 } else { 100 }).unwrap();
        let running = |program: &str, app: &str| {
            let terminal = server::Terminal {
                tag: lune_protocol::tag::Tag::parse(b"t".to_vec()).unwrap(),
                size: None,
                cwd: Some(Cwd::parse("/w").unwrap()),
                title: String::new(),
                is: Is::Running {
                    root: root_pid,
                    front: Some(server::Foreground {
                        pid,
                        argv: vec![program.to_owned()],
                    }),
                    doing: None,
                    resumes: None,
                    statuses: ProgramStatuses::with_root(ProgramStatus {
                        phase: ProgramPhase::Working { progress: None },
                        app: Some(AppName::parse(app).unwrap()),
                        title: None,
                        at: Some(SystemTime::now()),
                    }),
                    viewers: 0,
                    last_input_at: None,
                },
            };
            Command::MuxTerminals(mux_terminals([(key(11), terminal)]))
        };
        let listed = || ask(&core, Command::List).unwrap().agents;

        core.send(running("pi", "pi")).unwrap();
        let before = listed();
        assert_eq!(before.len(), 1);
        assert_eq!(before[0].harness, Some(api::Harness::Pi.into()));

        core.send(running("claude", "claude-code")).unwrap();
        let after = listed();
        assert_eq!(after.len(), 1);
        assert_eq!(after[0].harness, Some(api::Harness::ClaudeCode.into()));
        assert_eq!(after[0].status_rung, Some(api::StatusRung::Osc7501.into()));
    }

    #[test]
    fn readers_that_claim_one_process_settle_on_the_claim_its_start_proves() {
        let wake = || mpsc::sync_channel(1).0;
        let core = start(Wakes {
            git: wake(),
            github: wake(),
            projects: wake(),
        })
        .unwrap();
        let start_id = process::start(std::process::id()).unwrap();
        let id = AgentId::new(AgentPid::new(301).unwrap(), start_id);
        let claim = |reads: Declared, proof: Proof| {
            let sighting = Sighting {
                session_id: Said::new("s-301".to_owned()),
                cwd: Cwd::parse("/w").unwrap(),
                started_at: None,
                name: None,
                entrypoint: Said::new("cli".to_owned()),
                terminal: None,
            };
            let working = RungUpdate::Active {
                status: ActiveStatus::Working,
                at: None,
            };
            ReportedAgent::new(reads, id.clone(), sighting, working, proof)
        };
        let listed = || ask(&core, Command::List).unwrap().agents;
        let claude_said = |agents| {
            Command::Agents(Scan {
                agents,
                unread: Vec::new(),
            })
        };
        let pi_said = |agents| {
            Command::PiAgents(Scan {
                agents,
                unread: Vec::new(),
            })
        };

        core.send(Command::AgyAgents(vec![claim(agy::READS, Proof::Dated)]))
            .unwrap();
        assert_eq!(listed().len(), 1);
        core.send(pi_said(vec![claim(pi::READS, Proof::Dated)]))
            .unwrap();
        assert_eq!(listed().len(), 0, "two dated claims prove neither");

        let written = |secs| Proof::Started {
            written: UNIX_EPOCH + Duration::from_secs(secs),
        };
        core.send(claude_said(vec![claim(claude::READS, written(5))]))
            .unwrap();
        let settled = listed();
        assert_eq!(settled.len(), 1);
        assert_eq!(settled[0].harness, Some(api::Harness::ClaudeCode.into()));
        assert_eq!(settled[0].status_rung, Some(api::StatusRung::Feed.into()));

        core.send(pi_said(vec![claim(pi::READS, written(7))]))
            .unwrap();
        let execed = listed();
        assert_eq!(
            execed.len(),
            1,
            "of two started claims, the one written last stands"
        );
        assert_eq!(execed[0].harness, Some(api::Harness::Pi.into()));
        assert_eq!(
            execed[0].status_rung,
            Some(api::StatusRung::Extension.into())
        );

        core.send(pi_said(vec![claim(pi::READS, written(5))]))
            .unwrap();
        assert_eq!(
            listed().len(),
            0,
            "two started claims written at once prove neither"
        );

        core.send(pi_said(vec![claim(pi::READS, Proof::Dated)]))
            .unwrap();
        assert_eq!(listed()[0].harness, Some(api::Harness::ClaudeCode.into()));

        core.send(claude_said(Vec::new())).unwrap();
        assert_eq!(listed().len(), 0, "two dated claims still prove neither");
        core.send(pi_said(Vec::new())).unwrap();
        let left = listed();
        assert_eq!(left.len(), 1);
        assert_eq!(left[0].harness, Some(api::Harness::Antigravity.into()));
        assert_eq!(left[0].status_rung, Some(api::StatusRung::Hook.into()));
    }

    #[test]
    fn osc_7501_attributes_deterministically_when_multiple_agents_share_a_terminal() {
        let wake = || mpsc::sync_channel(1).0;
        let core = start(Wakes {
            git: wake(),
            github: wake(),
            projects: wake(),
        })
        .unwrap();
        let at = |secs| UNIX_EPOCH + Duration::from_secs(secs);
        let terminal = key(11);
        let start_id = process::start(std::process::id()).unwrap();

        let sdk_pid = AgentPid::new(201).unwrap();
        let cli_pid = AgentPid::new(202).unwrap();
        let pi_pid = AgentPid::new(203).unwrap();
        let sdk_agent = AgentId::new(sdk_pid, start_id.clone());
        let cli_agent = AgentId::new(cli_pid, start_id.clone());
        let pi_agent = AgentId::new(pi_pid, start_id);

        let reported = |id: &AgentId, harness: Harness, entrypoint: &str, started: u64| {
            let reads = match harness {
                Harness::ClaudeCode => claude::READS,
                Harness::Pi => pi::READS,
                Harness::Antigravity => agy::READS,
                Harness::Codex => OscReads::of(Harness::Codex).declared(),
            };
            let sighting = Sighting {
                session_id: Said::new(format!("s-{}", id.pid())),
                cwd: Cwd::parse("/w").unwrap(),
                started_at: Some(at(started)),
                name: None,
                entrypoint: Said::new(entrypoint.to_owned()),
                terminal: Some(terminal),
            };
            let working = RungUpdate::Active {
                status: ActiveStatus::Working,
                at: Some(at(10)),
            };
            let proof = Proof::Started {
                written: at(started),
            };
            ReportedAgent::new(reads, id.clone(), sighting, working, proof)
        };

        core.send(Command::Agents(Scan {
            agents: vec![
                reported(&sdk_agent, Harness::ClaudeCode, "sdk-cli", 1),
                reported(&cli_agent, Harness::ClaudeCode, "cli", 2),
            ],
            unread: Vec::new(),
        }))
        .unwrap();
        core.send(Command::PiAgents(Scan {
            agents: vec![reported(&pi_agent, Harness::Pi, "pi", 3)],
            unread: Vec::new(),
        }))
        .unwrap();

        let osc_terminal = |front: Option<AgentPid>| {
            (
                terminal,
                server::Terminal {
                    tag: lune_protocol::tag::Tag::parse(b"t".to_vec()).unwrap(),
                    size: None,
                    cwd: Some(cwd("/w")),
                    title: String::new(),
                    is: Is::Running {
                        root: AgentPid::new(100).unwrap(),
                        front: front.map(|pid| server::Foreground {
                            pid,
                            argv: vec!["claude".to_owned()],
                        }),
                        doing: None,
                        resumes: None,
                        statuses: ProgramStatuses::with_root(ProgramStatus {
                            phase: ProgramPhase::Blocked {
                                kind: Some(OscBlockedKind::Permission),
                                message: None,
                            },
                            app: Some(AppName::parse("claude-code").unwrap()),
                            title: None,
                            at: Some(at(20)),
                        }),
                        viewers: 0,
                        last_input_at: None,
                    },
                },
            )
        };

        let osc_pids = || {
            ask(&core, Command::List)
                .unwrap()
                .agents
                .into_iter()
                .filter(|agent| agent.status_rung == Some(api::StatusRung::Osc7501.into()))
                .map(|agent| agent.pid)
                .collect::<Vec<_>>()
        };

        core.send(Command::MuxTerminals(mux_terminals([osc_terminal(None)])))
            .unwrap();
        assert_eq!(osc_pids(), [cli_pid.get()]);

        core.send(Command::MuxTerminals(mux_terminals([osc_terminal(Some(
            sdk_pid,
        ))])))
        .unwrap();
        assert_eq!(osc_pids(), [sdk_pid.get()]);

        core.send(Command::MuxTerminals(mux_terminals([osc_terminal(Some(
            pi_pid,
        ))])))
        .unwrap();
        assert_eq!(osc_pids(), [] as [u32; 0]);
    }

    #[test]
    fn known_agents_bounds_total_subagent_bytes() {
        let wake = || mpsc::sync_channel(1).0;
        let core = start(Wakes {
            git: wake(),
            github: wake(),
            projects: wake(),
        })
        .unwrap();
        let at = UNIX_EPOCH + Duration::from_secs(10);
        let app = AppName::parse("claude-code").unwrap();
        let title = Title::parse(
            "title",
            &"t".repeat(lune_protocol::program_status::TITLE_BYTES_MAX),
        )
        .unwrap();
        let message = Message::parse(
            "message",
            &"m".repeat(lune_protocol::program_status::MESSAGE_BYTES_MAX),
        )
        .unwrap();

        let agent_count = 20u32;
        let start_id = process::start(std::process::id()).unwrap();
        let mut agents = Vec::new();
        let mut terminals = Vec::new();
        for index in 1..=agent_count {
            let pid = AgentPid::new(1000 + index).unwrap();
            let id = AgentId::new(pid, start_id.clone());
            let term = key(index);
            let sighting = Sighting {
                session_id: Said::new(format!("s-{index}")),
                cwd: Cwd::parse("/w").unwrap(),
                started_at: Some(at),
                name: None,
                entrypoint: Said::new("cli".to_owned()),
                terminal: Some(term),
            };
            let working = RungUpdate::Active {
                status: ActiveStatus::Working,
                at: Some(at),
            };
            let proof = Proof::Started { written: at };
            agents.push(ReportedAgent::new(
                claude::READS,
                id,
                sighting,
                working,
                proof,
            ));
            let children = (0..lune_protocol::PROGRAM_STATUS_RECORDS_MAX)
                .map(|child| ChildProgramStatus {
                    id: ChildId::parse(&format!(
                        "{}-{child:03}",
                        "s".repeat(lune_protocol::program_status::ID_BYTES_MAX - 4)
                    ))
                    .unwrap(),
                    status: ProgramStatus {
                        phase: ProgramPhase::Done {
                            message: Some(message.clone()),
                        },
                        app: Some(app.clone()),
                        title: Some(title.clone()),
                        at: Some(at),
                    },
                })
                .collect();
            terminals.push((
                term,
                server::Terminal {
                    tag: lune_protocol::tag::Tag::parse(b"t".to_vec()).unwrap(),
                    size: None,
                    cwd: Some(cwd("/w")),
                    title: String::new(),
                    is: Is::Running {
                        root: AgentPid::new(100).unwrap(),
                        front: Some(server::Foreground {
                            pid,
                            argv: vec!["claude".to_owned()],
                        }),
                        doing: None,
                        resumes: None,
                        statuses: ProgramStatuses::new(
                            Some(ProgramStatus {
                                phase: ProgramPhase::Working { progress: None },
                                app: Some(app.clone()),
                                title: None,
                                at: Some(at),
                            }),
                            children,
                        )
                        .unwrap(),
                        viewers: 0,
                        last_input_at: None,
                    },
                },
            ));
        }
        core.send(Command::Agents(Scan {
            agents,
            unread: Vec::new(),
        }))
        .unwrap();
        core.send(Command::MuxTerminals(mux_terminals(terminals)))
            .unwrap();

        let listed = ask(&core, Command::List).unwrap().agents;
        assert_eq!(listed.len(), usize::try_from(agent_count).unwrap());
        let total_bytes: usize = listed
            .iter()
            .flat_map(|agent| &agent.subagents)
            .map(prost::Message::encoded_len)
            .sum();
        assert!(total_bytes <= lune_protocol::HOST_SUBAGENTS_BYTES_MAX);
        assert!(listed.iter().all(|agent| !agent.subagents.is_empty()));
    }

    #[test]
    fn dirs_and_git_status_preserve_validated_dir_keys() {
        let wake = || mpsc::sync_channel(1).0;
        let core = start(Wakes {
            git: wake(),
            github: wake(),
            projects: wake(),
        })
        .unwrap();
        let make_terminal = |id: u32, cwd: Option<Cwd>| {
            let terminal = server::Terminal {
                tag: lune_protocol::tag::Tag::parse(b"t".to_vec()).unwrap(),
                size: None,
                cwd,
                title: String::new(),
                is: Is::Ended {
                    exit: lune_domain::flows::TerminalExit::Code(0),
                    statuses: lune_protocol::program_status::EndedProgramStatuses::default(),
                },
            };
            (
                ViewId::of(u64::from(id)).unwrap(),
                Located::Shown(Shown::listed(key(id), &terminal)),
            )
        };
        let terminals = BTreeMap::from([
            make_terminal(1, Some(cwd("/w/repo"))),
            make_terminal(2, None),
            make_terminal(3, Some(Cwd::Root)),
            (
                ViewId::of(4).unwrap(),
                Located::Shown(Shown::unlisted(key(4))),
            ),
        ]);
        core.send(Command::Terminals(terminals)).unwrap();

        let expected = Dir::parse("/w/repo").unwrap();
        let dirs = ask(&core, Command::Dirs).unwrap();
        assert_eq!(dirs.len(), 1);
        assert!(dirs.contains(&expected));

        let stored = ask(&core, |answer| Command::GitStatus {
            dir: expected.clone(),
            status: GitStatus::Outside,
            head: None,
            why: Some(git::Why::Swept),
            answer,
        })
        .unwrap();
        let GitStatusStored::Published { version, log } = stored else {
            panic!("tracked dir must publish: {stored:?}");
        };
        assert_eq!(log, None);
        assert_eq!(version, ask(&core, Command::HostLocal).unwrap().version());

        let untracked = ask(&core, |answer| Command::GitStatus {
            dir: Dir::parse("/w/other").unwrap(),
            status: GitStatus::Outside,
            head: None,
            why: None,
            answer,
        })
        .unwrap();
        assert_eq!(untracked, GitStatusStored::Untracked);

        let host = ask(&core, Command::HostAll).unwrap().to_api(None);
        assert_eq!(host.git_statuses.len(), 1);
        assert_eq!(host.git_statuses[0].dir, expected.as_str());
    }

    #[test]
    fn flows_hear_each_revision_of_the_projects_even_with_the_same_worktrees() {
        let wake = || mpsc::sync_channel(1).0;
        let core = start(Wakes {
            git: wake(),
            github: wake(),
            projects: wake(),
        })
        .unwrap();
        let (flows, heard) = mpsc::sync_channel(16);
        core.send(Command::AttachFlows(flows)).unwrap();
        let mut next = 0u64;
        let mut fresh = || {
            next += 1;
            Ok(Id::of(next).unwrap())
        };
        let root = Dir::parse("/w/lune").unwrap();
        let (projects, _) = Projects::default()
            .changed(
                Change::AddProject {
                    spot: Spot::in_folder(root.clone(), None),
                    name: None,
                },
                None,
                &mut fresh,
            )
            .unwrap();
        let first = Revision::default().next();
        let second = first.next();
        for revision in [first, second] {
            core.send(Command::Projects {
                projects: Ok(projects.clone()),
                revision,
            })
            .unwrap();
        }
        ask(&core, Command::HostAll).unwrap();

        let told: Vec<(Revision, Vec<Dir>)> = heard
            .try_iter()
            .filter_map(|command| match command {
                crate::flows::Command::WorktreesKnown { dirs, revision } => {
                    Some((revision, dirs.into_values().map(|home| home.dir).collect()))
                }
                _ => None,
            })
            .collect();
        let held = vec![root];
        assert_eq!(told, vec![(first, held.clone()), (second, held)]);
    }

    #[test]
    fn a_repeated_scan_still_tells_flows_a_revision_a_full_queue_dropped() {
        let wake = || mpsc::sync_channel(1).0;
        let core = start(Wakes {
            git: wake(),
            github: wake(),
            projects: wake(),
        })
        .unwrap();
        let (flows, heard) = mpsc::sync_channel(1);
        core.send(Command::AttachFlows(flows)).unwrap();
        let mut next = 0u64;
        let mut fresh = || {
            next += 1;
            Ok(Id::of(next).unwrap())
        };
        let (projects, _) = Projects::default()
            .changed(
                Change::AddProject {
                    spot: Spot::in_folder(Dir::parse("/w/lune").unwrap(), None),
                    name: None,
                },
                None,
                &mut fresh,
            )
            .unwrap();
        let first = Revision::default().next();
        let second = first.next();
        for revision in [first, second] {
            core.send(Command::Projects {
                projects: Ok(projects.clone()),
                revision,
            })
            .unwrap();
        }
        ask(&core, Command::HostAll).unwrap();
        let told_revisions = |heard: &Receiver<crate::flows::Command>| -> Vec<Revision> {
            heard
                .try_iter()
                .filter_map(|command| match command {
                    crate::flows::Command::WorktreesKnown { revision, .. } => Some(revision),
                    _ => None,
                })
                .collect()
        };
        assert_eq!(told_revisions(&heard), vec![first]);

        core.send(Command::Agents(Scan {
            agents: Vec::new(),
            unread: Vec::new(),
        }))
        .unwrap();
        ask(&core, Command::HostAll).unwrap();
        assert_eq!(told_revisions(&heard), vec![second]);
    }

    #[test]
    fn shown_terminal_renders_what_the_core_displays_and_ignores_spinner_frames() {
        let wake = || mpsc::sync_channel(1).0;
        let core = start(Wakes {
            git: wake(),
            github: wake(),
            projects: wake(),
        })
        .unwrap();
        let mut next = 0u64;
        let mut fresh = || {
            next += 1;
            Ok(Id::of(next).unwrap())
        };
        let root = Dir::parse("/w/lune").unwrap();
        let main = Subfolder::parse("main").unwrap();
        let listed = Listed::of(BTreeSet::from([main.clone()])).unwrap();
        let (projects, made) = Projects::default()
            .changed(
                Change::AddProject {
                    spot: Spot::in_clone(root.clone(), listed.clone(), None),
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
                    spot: Spot::in_clone(root, listed, Some(main)),
                    name: None,
                    opens: Opens::Shell,
                },
                None,
                &mut fresh,
            )
            .unwrap();
        let view = projects.terminals().next().unwrap().1.id().view();
        core.send(Command::Projects {
            projects: Ok(projects),
            revision: Revision::default(),
        })
        .unwrap();

        let term_key = key(5);
        let frame = |title: &str, cwd_str: &str, is: Is| server::Terminal {
            tag: lune_protocol::tag::Tag::parse(b"t".to_vec()).unwrap(),
            size: None,
            cwd: Some(cwd(cwd_str)),
            title: title.to_owned(),
            is,
        };
        let running = Is::Running {
            root: AgentPid::new(10).unwrap(),
            front: Some(server::Foreground {
                pid: AgentPid::new(20).unwrap(),
                argv: vec!["claude".to_owned(), "--resume".to_owned()],
            }),
            doing: Some(Doing::Ready),
            resumes: None,
            statuses: ProgramStatuses::default(),
            viewers: 0,
            last_input_at: None,
        };
        let unlisted = Shown::unlisted(term_key);
        let first = Shown::listed(
            term_key,
            &frame("⠋ Fixing the tests", "/w/lune/main/src", running.clone()),
        );
        let second = Shown::listed(
            term_key,
            &frame("⠙ Fixing the tests", "/w/lune/main/src", running),
        );
        assert_eq!(first, second);
        assert_ne!(unlisted, first);

        core.send(Command::Terminals(BTreeMap::from([(
            view,
            Located::Shown(unlisted),
        )])))
        .unwrap();
        let host = ask(&core, Command::HostAll).unwrap().to_api(None);
        let Some(api::projects::Held::Kept(kept)) = host.projects.and_then(|it| it.held) else {
            panic!("projects kept");
        };
        let terminal = &kept.projects[0].worktrees().unwrap()[0].terminals[0];
        assert_eq!(
            terminal.state,
            Some(api::terminal::State::Unlisted(term_key.into()))
        );
        #[expect(
            deprecated,
            reason = "verify emitted snapshots leave deprecated terminal fields unset"
        )]
        {
            assert_eq!(terminal.found, None);
            assert_eq!(terminal.command, None);
            assert_eq!(terminal.titled, None);
            assert_eq!(terminal.shell, None);
            assert!(!terminal.held);
        }

        core.send(Command::Terminals(BTreeMap::from([(
            view,
            Located::Shown(first),
        )])))
        .unwrap();
        let host = ask(&core, Command::HostAll).unwrap().to_api(None);
        let Some(api::projects::Held::Kept(kept)) = host.projects.and_then(|it| it.held) else {
            panic!("projects kept");
        };
        let terminal = &kept.projects[0].worktrees().unwrap()[0].terminals[0];
        assert_eq!(terminal.folder, "/w/lune/main/src");
        #[expect(
            deprecated,
            reason = "verify emitted snapshots leave deprecated terminal fields unset"
        )]
        {
            assert_eq!(terminal.found, None);
            assert_eq!(terminal.command, None);
            assert_eq!(terminal.titled, None);
            assert_eq!(terminal.shell, None);
            assert!(!terminal.held);
        }
        assert!(matches!(
            &terminal.state,
            Some(api::terminal::State::Running(api::terminal::Running {
                key: Some(k),
                command: Some(cmd),
                titled: Some(titled),
                shell: Some(shell),
            })) if *k == term_key.into()
                && cmd == "claude --resume"
                && titled.topic.as_deref() == Some("Fixing the tests")
                && *shell == Doing::Ready.to_api()
        ));
        assert!(
            ask(&core, Command::Dirs)
                .unwrap()
                .contains(&Dir::parse("/w/lune/main/src").unwrap())
        );

        let ended = Shown::listed(
            term_key,
            &frame(
                "✳ Fixing the tests",
                "/w/lune/main/src",
                Is::Ended {
                    exit: lune_domain::flows::TerminalExit::Code(0),
                    statuses: lune_protocol::program_status::EndedProgramStatuses::default(),
                },
            ),
        );
        core.send(Command::Terminals(BTreeMap::from([(
            view,
            Located::Shown(ended),
        )])))
        .unwrap();
        let host = ask(&core, Command::HostAll).unwrap().to_api(None);
        let Some(api::projects::Held::Kept(kept)) = host.projects.and_then(|it| it.held) else {
            panic!("projects kept");
        };
        let terminal = &kept.projects[0].worktrees().unwrap()[0].terminals[0];
        #[expect(
            deprecated,
            reason = "verify emitted snapshots leave deprecated terminal fields unset"
        )]
        {
            assert_eq!(terminal.found, None);
            assert_eq!(terminal.command, None);
            assert_eq!(terminal.titled, None);
            assert_eq!(terminal.shell, None);
            assert!(!terminal.held);
        }
        assert!(matches!(
            &terminal.state,
            Some(api::terminal::State::Ended(api::terminal::Ended {
                key: Some(k),
                titled: Some(titled),
            })) if *k == term_key.into() && titled.topic.as_deref() == Some("Fixing the tests")
        ));
    }

    #[test]
    fn a_local_change_reuses_remote_hosts_without_cloning_and_remote_changes_reuse_the_rest() {
        use tokio::sync::oneshot::error::TryRecvError;

        use crate::remote::Line;

        let wake = || mpsc::sync_channel(1).0;
        let core = start(Wakes {
            git: wake(),
            github: wake(),
            projects: wake(),
        })
        .unwrap();
        let machine = |name: &str| name.parse::<Destination>().unwrap();
        let remote_host = |unread| api::remote::Host {
            unread,
            ..api::remote::Host::default()
        };
        let say = |text: &str| {
            let said = ToSay::parse(api::say::Does::InTurn(api::Utterance {
                text: text.to_owned(),
            }))
            .unwrap();
            let (answer, answered) = oneshot::channel();
            core.send(Command::Say {
                said,
                at: SystemTime::now(),
                answer,
            })
            .unwrap();
            answered.blocking_recv().unwrap();
        };

        let lines = vec![Line::Far(machine("vps-1")), Line::Far(machine("vps-2"))];
        core.send(Command::Hosts(Named::new(lines.clone(), 0).unwrap()))
            .unwrap();
        ask(&core, |answer| Command::Remote {
            destination: machine("vps-1"),
            reached: Reached::Host(Box::new(remote_host(1))),
            answer,
        })
        .unwrap();
        ask(&core, |answer| Command::Remote {
            destination: machine("vps-2"),
            reached: Reached::Host(Box::new(remote_host(2))),
            answer,
        })
        .unwrap();

        let before = ask(&core, Command::HostAll).unwrap();
        assert_eq!(before.remotes.list().len(), 2);

        let (decision_tx, decision_rx) = oneshot::channel();
        core.send(Command::WatchAll {
            after: before.version,
            decision: decision_tx,
        })
        .unwrap();
        let WatchDecision::Parked {
            at,
            woken: mut watch_rx,
        } = decision_rx.blocking_recv().unwrap()
        else {
            panic!("watch at current version must park");
        };
        assert_eq!(at.version, before.version);
        assert!(matches!(watch_rx.try_recv(), Err(TryRecvError::Empty)));

        say("local change");
        let after_local = watch_rx.blocking_recv().unwrap();
        assert!(after_local.version.seq() > before.version.seq());
        assert!(!Arc::ptr_eq(&before.local, &after_local.local));
        assert!(Arc::ptr_eq(
            before.remotes.list_arc(),
            after_local.remotes.list_arc()
        ));
        assert!(Arc::ptr_eq(
            &before.remotes.list()[0],
            &after_local.remotes.list()[0]
        ));
        assert!(Arc::ptr_eq(
            &before.remotes.list()[1],
            &after_local.remotes.list()[1]
        ));

        ask(&core, |answer| Command::Remote {
            destination: machine("vps-1"),
            reached: Reached::Host(Box::new(remote_host(1))),
            answer,
        })
        .unwrap();
        let same_remote = ask(&core, Command::HostAll).unwrap();
        assert_eq!(same_remote.version, after_local.version);
        assert!(Arc::ptr_eq(
            after_local.remotes.list_arc(),
            same_remote.remotes.list_arc()
        ));

        ask(&core, |answer| Command::Remote {
            destination: machine("vps-1"),
            reached: Reached::Host(Box::new(remote_host(3))),
            answer,
        })
        .unwrap();
        let after_remote = ask(&core, Command::HostAll).unwrap();
        assert!(after_remote.version.seq() > after_local.version.seq());
        assert!(Arc::ptr_eq(&after_local.local, &after_remote.local));
        assert!(!Arc::ptr_eq(
            &after_local.remotes.list()[0],
            &after_remote.remotes.list()[0]
        ));
        assert!(Arc::ptr_eq(
            &after_local.remotes.list()[1],
            &after_remote.remotes.list()[1]
        ));

        core.send(Command::Hosts(Named::new(lines.clone(), 0).unwrap()))
            .unwrap();
        let same_hosts = ask(&core, Command::HostAll).unwrap();
        assert_eq!(same_hosts.version, after_remote.version);
        assert!(Arc::ptr_eq(
            after_remote.remotes.list_arc(),
            same_hosts.remotes.list_arc()
        ));

        core.send(Command::Hosts(Named::new(lines, 2).unwrap()))
            .unwrap();
        let unread_changed = ask(&core, Command::HostAll).unwrap();
        assert!(unread_changed.version.seq() > after_remote.version.seq());
        assert_eq!(unread_changed.remotes.unread(), 2);
        assert!(Arc::ptr_eq(
            after_remote.remotes.list_arc(),
            unread_changed.remotes.list_arc()
        ));
    }

    #[test]
    fn a_local_scope_watch_wakes_only_on_local_changes_and_carries_no_remotes() {
        use tokio::sync::oneshot::error::TryRecvError;

        use crate::remote::Line;

        let wake = || mpsc::sync_channel(1).0;
        let core = start(Wakes {
            git: wake(),
            github: wake(),
            projects: wake(),
        })
        .unwrap();
        let machine = |name: &str| name.parse::<Destination>().unwrap();
        let remote_host = |unread| api::remote::Host {
            unread,
            ..api::remote::Host::default()
        };

        core.send(Command::Hosts(
            Named::new(vec![Line::Far(machine("vps"))], 0).unwrap(),
        ))
        .unwrap();
        ask(&core, |answer| Command::Remote {
            destination: machine("vps"),
            reached: Reached::Host(Box::new(remote_host(1))),
            answer,
        })
        .unwrap();

        let all_before = ask(&core, Command::HostAll).unwrap();
        let local_before = ask(&core, Command::HostLocal).unwrap();

        let (all_tx, all_rx) = oneshot::channel();
        core.send(Command::WatchAll {
            after: all_before.version,
            decision: all_tx,
        })
        .unwrap();
        let WatchDecision::Parked {
            at: all_at,
            woken: all_watch_rx,
        } = all_rx.blocking_recv().unwrap()
        else {
            panic!("all watch must park");
        };
        assert_eq!(all_at.version, all_before.version);

        let (local_tx, local_rx) = oneshot::channel();
        core.send(Command::WatchLocal {
            after: local_before.version,
            decision: local_tx,
        })
        .unwrap();
        let WatchDecision::Parked {
            at: local_at,
            woken: mut local_watch_rx,
        } = local_rx.blocking_recv().unwrap()
        else {
            panic!("local watch must park");
        };
        assert_eq!(local_at.version, local_before.version);

        ask(&core, |answer| Command::Remote {
            destination: machine("vps"),
            reached: Reached::Host(Box::new(remote_host(9))),
            answer,
        })
        .unwrap();
        let all_after = all_watch_rx.blocking_recv().unwrap();
        assert!(all_after.version.seq() > all_before.version.seq());
        assert!(matches!(
            local_watch_rx.try_recv(),
            Err(TryRecvError::Empty)
        ));
        let local_still = ask(&core, Command::HostLocal).unwrap();
        assert_eq!(local_still.version, local_before.version);

        let said = ToSay::parse(api::say::Does::InTurn(api::Utterance {
            text: "here".to_owned(),
        }))
        .unwrap();
        let (answer, answered) = oneshot::channel();
        core.send(Command::Say {
            said,
            at: SystemTime::now(),
            answer,
        })
        .unwrap();
        answered.blocking_recv().unwrap();

        let local_after = local_watch_rx.blocking_recv().unwrap();
        assert!(local_after.version.seq() > local_before.version.seq());
        let local_after_api = local_after.to_remote_api(None);
        assert_eq!(local_after_api.sayings.len(), 1);
    }

    #[test]
    fn an_unrelated_update_expires_sayings_and_restart_notices_before_waking_watchers() {
        let mut known = Known::new();
        let at = UNIX_EPOCH + Duration::from_hours(1);
        known.sayings.take(ToSay::Stop, at);
        let outcome = crate::restart::SideOutcome {
            resumed: 1,
            failed: Vec::new(),
        };
        assert!(known.restart_tracker.agents_done(outcome, at).is_some());
        known.finish_local(None, at);
        assert_eq!(known.local.sayings.len(), 1);
        assert!(known.local.restart_notice.is_some());

        let before = known.versions.local();
        let (watch, mut woken) = oneshot::channel();
        known.waiters.push_local(watch);
        known.update_watched_reviews(vec![api::WatchedReview::default()]);

        let snapshot = woken.try_recv().unwrap();
        assert_eq!(snapshot.version.seq(), before.seq() + 1);
        assert_eq!(snapshot.local.watched_reviews.len(), 1);
        assert!(snapshot.local.sayings.is_empty());
        assert!(snapshot.local.restart_notice.is_none());
        assert_eq!(*snapshot.local, known.built_local(SystemTime::now()));
    }

    #[test]
    fn stale_sayings_expire_on_refresh_pruning_storage_and_waking_local_watchers() {
        use crate::remote::Line;

        let mut known = Known::new();
        let machine: Destination = "vps".parse().unwrap();
        assert!(
            known
                .remotes
                .named(Named::new(vec![Line::Far(machine)], 0).unwrap())
        );
        known.publish_remotes();
        let remotes_before = Arc::clone(known.remotes.api_arc());

        let at = UNIX_EPOCH + Duration::from_hours(1);
        let said = ToSay::parse(api::say::Does::InTurn(api::Utterance {
            text: "soon stale".to_owned(),
        }))
        .unwrap();
        known.sayings.take(said, at);
        known.finish_local(None, at);
        assert_eq!(known.local.sayings.len(), 1);
        assert!(!known.sayings.is_empty());

        let version_before = known.versions.local();
        let (watch_tx, mut watch_rx) = oneshot::channel();
        known.waiters.push_local(watch_tx);

        let expired_at = at + crate::sayings::STALE + Duration::from_secs(1);
        known.finish_local(None, expired_at);

        assert!(known.sayings.is_empty());
        assert_eq!(known.local.sayings.as_slice(), []);
        assert!(Arc::ptr_eq(&remotes_before, known.remotes.api_arc()));
        let woken = watch_rx.try_recv().unwrap();
        assert!(woken.version.seq() > version_before.seq());
        assert_eq!(woken.local.sayings.as_slice(), []);

        let seq_after = known.versions.all().seq();
        known.finish_local(None, expired_at + Duration::from_secs(5));
        assert_eq!(known.versions.all().seq(), seq_after);
    }

    #[test]
    fn argv_matches_harness_recognizes_lune_step_runner() {
        let argv = |words: &[&str]| words.iter().map(|s| (*s).to_owned()).collect::<Vec<_>>();
        assert!(argv_matches_harness(
            &argv(&[
                "lune",
                "_step",
                "--harness",
                "claude",
                "--stage",
                "tigerstyle"
            ]),
            Harness::ClaudeCode
        ));
        assert!(argv_matches_harness(
            &argv(&[
                "/usr/local/bin/lune",
                "_step",
                "--harness=agy",
                "--stage",
                "land"
            ]),
            Harness::Antigravity
        ));
        assert!(argv_matches_harness(
            &argv(&["lune", "_step", "--stage", "t", "--harness", "pi"]),
            Harness::Pi
        ));
        assert!(!argv_matches_harness(
            &argv(&["lune", "_step", "--harness", "claude"]),
            Harness::Pi
        ));
        assert!(!argv_matches_harness(
            &argv(&["lune", "agents", "--harness", "claude"]),
            Harness::ClaudeCode
        ));
    }

    #[test]
    fn built_projects_lists_a_layout_s_terminals_and_not_its_other_views() {
        use lune_domain::projects::layout::Towards;
        use lune_domain::projects::{Change, Id, Made, Opens, Placed, Size, Spot};

        let wake = || mpsc::sync_channel(1).0;
        let core = start(Wakes {
            git: wake(),
            github: wake(),
            projects: wake(),
        })
        .unwrap();
        let mut next = 0u64;
        let mut fresh = || {
            next += 1;
            Ok(Id::of(next).unwrap())
        };
        let root = Dir::parse("/w/lune").unwrap();
        let main = Subfolder::parse("main").unwrap();
        let listed = Listed::of(BTreeSet::from([main.clone()])).unwrap();
        let (projects, made) = Projects::default()
            .changed(
                Change::AddProject {
                    spot: Spot::in_clone(root.clone(), listed.clone(), None),
                    name: None,
                },
                None,
                &mut fresh,
            )
            .unwrap();
        let Some(Made::Project(project)) = made else {
            panic!("project made")
        };
        let (projects, made) = projects
            .changed(
                Change::AddWorktree {
                    project,
                    spot: Spot::in_clone(root, listed, Some(main)),
                    name: None,
                    opens: Opens::Shell,
                },
                None,
                &mut fresh,
            )
            .unwrap();
        let Some(Made::Worktree(worktree)) = made else {
            panic!("worktree made")
        };
        let terminal_id = projects.terminals().next().unwrap().1.id().view();
        let size = Size::of(120, 40).unwrap();
        let welcome_id = ViewId::new(fresh().unwrap());
        let review_id = ViewId::new(fresh().unwrap());
        let mut open_after = |projects: Projects, after: ViewId, view: View| {
            let placed = Placed::Beside {
                at: after,
                towards: Towards::Right,
            };
            projects
                .changed(
                    Change::Open {
                        worktree,
                        view,
                        placed,
                        size,
                    },
                    None,
                    &mut fresh,
                )
                .unwrap()
                .0
        };
        let projects = open_after(projects, terminal_id, View::Welcome(welcome_id));
        let projects = open_after(projects, welcome_id, View::Review(review_id));

        core.send(Command::Projects {
            projects: Ok(projects.clone()),
            revision: Revision::default(),
        })
        .unwrap();
        let host = ask(&core, Command::HostAll).unwrap().to_api(None);
        let Some(api::projects::Held::Kept(kept)) = host.projects.and_then(|it| it.held) else {
            panic!("projects kept");
        };
        let worktree_row = &kept.projects[0].worktrees().unwrap()[0];
        assert_eq!(worktree_row.terminals.len(), 1);
        assert_eq!(worktree_row.terminals[0].id, terminal_id.get());
        let local = ask(&core, Command::HostLocal).unwrap().into_local();
        let held_views = (*local.held_views).as_ref().unwrap();
        assert_eq!(held_views.len(), 1, "the terminal alone holds the worktree");
        assert!(
            held_views
                .iter()
                .all(|view| view.folder.as_str() == "/w/lune/main")
        );

        let at_root = server::Terminal {
            tag: lune_protocol::tag::Tag::parse(b"t".to_vec()).unwrap(),
            size: None,
            cwd: Some(Cwd::Root),
            title: String::new(),
            is: Is::Ended {
                exit: lune_domain::flows::TerminalExit::Code(0),
                statuses: lune_protocol::program_status::EndedProgramStatuses::default(),
            },
        };
        core.send(Command::Terminals(BTreeMap::from([(
            terminal_id,
            Located::Shown(Shown::listed(key(1), &at_root)),
        )])))
        .unwrap();
        let local = ask(&core, Command::HostLocal).unwrap().into_local();
        let held_views = (*local.held_views).as_ref().unwrap();
        assert_eq!(held_views.len(), 1);
        assert_eq!(
            held_views[0].folder,
            Cwd::Root,
            "a live terminal at / does not fall back to holding its saved worktree folder"
        );
    }

    #[test]
    fn resolve_osc_process_keeps_agents_running_at_root() {
        let pid = AgentPid::new(std::process::id()).unwrap();
        let terminal = MuxTerminal {
            cwd: Some(Cwd::Root),
            root: pid,
            front: None,
            shell_idle: false,
            harness: MuxHarness::Builtin(OscReads::of(Harness::Codex)),
            status: ActiveStatus::Working,
            at: None,
            subagents: Vec::new(),
        };
        let mut cache = HashMap::new();
        let mut troubles = Troubles::default();
        let (_, _, resolved) =
            resolve_osc_process(&mut cache, &mut troubles, key(1), &terminal, pid)
                .expect("an OSC agent running at / must stay visible");
        assert_eq!(resolved, Cwd::Root);
        let (_, _, cached) = resolve_osc_process(&mut cache, &mut troubles, key(1), &terminal, pid)
            .expect("cached OSC agent running at / must stay visible");
        assert_eq!(cached, Cwd::Root);
    }

    #[test]
    fn custom_fresh_osc_process_rejects_stale_records_and_deduplicates_known_pids() {
        let wake = || mpsc::sync_channel(1).0;
        let core = start(Wakes {
            git: wake(),
            github: wake(),
            projects: wake(),
        })
        .unwrap();
        let pid = AgentPid::new(std::process::id()).unwrap();
        let root_pid = AgentPid::new(if pid.get() == 100 { 101 } else { 100 }).unwrap();
        let start_id = process::start(pid.get()).unwrap();
        let listed = || ask(&core, Command::List).unwrap().agents;

        let custom_terminal = |recorded_at: SystemTime| MuxTerminal {
            cwd: Some(Cwd::parse("/w").unwrap()),
            root: root_pid,
            front: Some(server::Foreground {
                pid,
                argv: vec!["opencode".to_owned()],
            }),
            shell_idle: false,
            harness: MuxHarness::Custom {
                id: "opencode".to_owned(),
                program: "opencode".to_owned(),
            },
            status: ActiveStatus::Working,
            at: Some(recorded_at),
            subagents: Vec::new(),
        };

        core.send(Command::MuxTerminals(BTreeMap::from([(
            key(12),
            custom_terminal(UNIX_EPOCH + Duration::from_secs(1)),
        )])))
        .unwrap();
        assert_eq!(
            listed(),
            [],
            "stale custom OSC record older than process start must be rejected"
        );

        let now = SystemTime::now();
        core.send(Command::MuxTerminals(BTreeMap::from([
            (key(12), custom_terminal(now)),
            (key(13), custom_terminal(now)),
        ])))
        .unwrap();
        let active = listed();
        assert_eq!(
            active.len(),
            1,
            "duplicate custom OSC terminals sharing a pid must deduplicate via known_pids"
        );
        assert_eq!(active[0].pid, pid.get());
        assert_eq!(active[0].terminal, Some(key(12).into()));
        assert_eq!(active[0].custom_harness.as_deref(), Some("opencode"));
        assert_eq!(active[0].status_rung, Some(api::StatusRung::Osc7501.into()));

        let mut cache = HashMap::new();
        let mut troubles = Troubles::default();
        let mut known_pids = HashSet::new();
        let terminal = custom_terminal(now);
        let resolved =
            resolve_fresh_osc_process(&mut cache, &mut troubles, &known_pids, key(12), &terminal)
                .expect("fresh custom OSC process resolves when pid is not yet known");
        assert_eq!(resolved.id.pid(), pid);
        assert!(cache.contains_key(&(key(12), pid)));
        known_pids.insert(pid);
        assert!(
            resolve_fresh_osc_process(&mut cache, &mut troubles, &known_pids, key(13), &terminal)
                .is_none(),
            "known pid must be skipped before populating cache for a second terminal"
        );
        assert!(!cache.contains_key(&(key(13), pid)));

        let sighting = Sighting {
            session_id: Said::new("s-known".to_owned()),
            cwd: Cwd::parse("/w").unwrap(),
            started_at: None,
            name: None,
            entrypoint: Said::new("cli".to_owned()),
            terminal: None,
        };
        let standing_agent = ReportedAgent::new(
            claude::READS,
            AgentId::new(pid, start_id),
            sighting,
            RungUpdate::Active {
                status: ActiveStatus::Working,
                at: None,
            },
            Proof::Started { written: now },
        );
        core.send(Command::Agents(Scan {
            agents: vec![standing_agent],
            unread: Vec::new(),
        }))
        .unwrap();
        let with_standing = listed();
        assert_eq!(
            with_standing.len(),
            1,
            "fresh custom OSC terminal must not duplicate a pid already in known_pids"
        );
        assert_eq!(
            with_standing[0].harness,
            Some(api::Harness::ClaudeCode.into())
        );
    }

    #[test]
    fn osc_candidate_helpers_match_foreground_tiebreak_and_classify_front() {
        let first_pid = AgentPid::new(201).unwrap();
        let second_pid = AgentPid::new(202).unwrap();
        let third_pid = AgentPid::new(203).unwrap();
        let root_pid = AgentPid::new(200).unwrap();
        let child_pid = AgentPid::new(204).unwrap();
        let other_agent_pid = AgentPid::new(205).unwrap();

        let first = (first_pid, 2_u8);
        let second = (second_pid, 1_u8);
        let third = (third_pid, 1_u8);
        let mut candidates = NonEmpty::single(&first);
        candidates.push(&second);
        candidates.push(&third);

        let by_front =
            match_osc_candidate(&candidates, Some(third_pid), |item| item.0, |item| item.1);
        assert_eq!(by_front.0, third_pid);
        let by_fallback = match_osc_candidate(&candidates, None, |item| item.0, |item| item.1);
        assert_eq!(by_fallback.0, second_pid);

        let terminal_with_front = |root: AgentPid, front: Option<AgentPid>| MuxTerminal {
            cwd: Some(Cwd::Root),
            root,
            front: front.map(|pid| server::Foreground {
                pid,
                argv: vec!["opencode".to_owned()],
            }),
            shell_idle: false,
            harness: MuxHarness::Custom {
                id: "opencode".to_owned(),
                program: "opencode".to_owned(),
            },
            status: ActiveStatus::Working,
            at: None,
            subagents: Vec::new(),
        };
        let known_pids = HashSet::from([first_pid]);
        let custom_pids = HashSet::from([other_agent_pid]);

        assert!(osc_candidate_in_foreground(
            &terminal_with_front(root_pid, None),
            first_pid,
            &known_pids,
            &custom_pids,
        ));
        assert!(osc_candidate_in_foreground(
            &terminal_with_front(first_pid, Some(first_pid)),
            first_pid,
            &known_pids,
            &custom_pids,
        ));
        assert!(!osc_candidate_in_foreground(
            &terminal_with_front(root_pid, Some(root_pid)),
            first_pid,
            &known_pids,
            &custom_pids,
        ));
        assert!(!osc_candidate_in_foreground(
            &terminal_with_front(root_pid, Some(other_agent_pid)),
            first_pid,
            &known_pids,
            &custom_pids,
        ));
        assert!(osc_candidate_in_foreground(
            &terminal_with_front(root_pid, Some(child_pid)),
            first_pid,
            &known_pids,
            &custom_pids,
        ));
    }

    #[test]
    fn forwards_snapshot_ignores_out_of_order_stale_revisions() {
        let wake = || mpsc::sync_channel(1).0;
        let core = start(Wakes {
            git: wake(),
            github: wake(),
            projects: wake(),
        })
        .unwrap();
        let entry = crate::forwards::ForwardEntry {
            id: lune_protocol::forwards::ForwardId::new(1).unwrap(),
            destination: "vps".parse().unwrap(),
            bind_address: lune_protocol::forwards::BindAddress::localhost(),
            local_port: lune_protocol::forwards::Port::new(3000).unwrap(),
            remote_host: lune_protocol::forwards::RemoteHost::localhost(),
            remote_port: lune_protocol::forwards::Port::new(3000).unwrap(),
            process_name: None,
            terminal: None,
            health: crate::forwards::ForwardHealth::Healthy,
        };
        core.send(Command::Forwards(ForwardsSnapshot::new(
            ForwardsRevision::new(2).unwrap(),
            Vec::new(),
        )))
        .unwrap();
        core.send(Command::Forwards(ForwardsSnapshot::new(
            ForwardsRevision::new(1).unwrap(),
            vec![entry.clone()],
        )))
        .unwrap();
        let host = ask(&core, Command::HostAll).unwrap().to_api(None);
        assert_eq!(
            host.forwards.len(),
            0,
            "stale revision 1 must not overwrite revision 2"
        );

        core.send(Command::Forwards(ForwardsSnapshot::new(
            ForwardsRevision::new(3).unwrap(),
            vec![entry],
        )))
        .unwrap();
        let host = ask(&core, Command::HostAll).unwrap().to_api(None);
        assert_eq!(host.forwards.len(), 1);
    }

    #[test]
    fn unchanged_git_status_does_not_bump_version_and_first_status_does() {
        use lune_protocol::git::{Changes, Head, Upstream};

        let wake = || mpsc::sync_channel(4).0;
        let (github, heard_github) = mpsc::sync_channel(4);
        let core = start(Wakes {
            git: wake(),
            github,
            projects: wake(),
        })
        .unwrap();

        let (flows, heard_flows) = mpsc::sync_channel(1);
        core.send(Command::AttachFlows(flows)).unwrap();

        let mut next = 0u64;
        let mut fresh = || {
            next += 1;
            Ok(Id::of(next).unwrap())
        };
        let dir = Dir::parse("/w/lune").unwrap();
        let (projects, _) = Projects::default()
            .changed(
                Change::AddProject {
                    spot: Spot::in_folder(dir.clone(), None),
                    name: None,
                },
                None,
                &mut fresh,
            )
            .unwrap();
        let first_rev = Revision::default().next();
        core.send(Command::Projects {
            projects: Ok(projects.clone()),
            revision: first_rev,
        })
        .unwrap();

        let before = ask(&core, Command::HostLocal).unwrap();
        let checkout = |modified: u32| GitStatus::Checkout {
            repository: Said::new("owner/lune".to_owned()),
            head: Head::Branch {
                name: Said::new("main".to_owned()).unwrap(),
                upstream: Some(Upstream {
                    ahead: 0,
                    behind: 0,
                }),
                changed: None,
            },
            changes: Changes {
                modified,
                ..Changes::default()
            },
            stashes: 0,
        };

        let first = ask(&core, |answer| Command::GitStatus {
            dir: dir.clone(),
            status: checkout(1),
            head: None,
            why: Some(git::Why::Swept),
            answer,
        })
        .unwrap();
        let GitStatusStored::Published {
            version: after_first_version,
            log: first_log,
        } = first
        else {
            panic!("first git status must publish: {first:?}");
        };
        assert_eq!(first_log, None);
        assert!(after_first_version.seq() > before.version().seq());
        let after_first = ask(&core, Command::HostLocal).unwrap();
        assert_eq!(after_first.version(), after_first_version);
        assert_eq!(heard_github.try_iter().count(), 1);
        assert!(!Arc::ptr_eq(
            &before.local.git_statuses,
            &after_first.local.git_statuses
        ));
        assert!(!Arc::ptr_eq(
            &before.local.projects,
            &after_first.local.projects
        ));
        assert!(Arc::ptr_eq(&before.local.agents, &after_first.local.agents));
        assert!(Arc::ptr_eq(
            &before.local.held_views,
            &after_first.local.held_views
        ));

        let repeated = ask(&core, |answer| Command::GitStatus {
            dir: dir.clone(),
            status: checkout(1),
            head: None,
            why: Some(git::Why::Swept),
            answer,
        })
        .unwrap();
        assert_eq!(
            repeated,
            GitStatusStored::Published {
                version: after_first_version,
                log: None,
            }
        );
        let after_repeat = ask(&core, Command::HostLocal).unwrap();
        assert_eq!(after_repeat.version(), after_first_version);
        assert!(Arc::ptr_eq(&after_first.local, &after_repeat.local));

        let modified = ask(&core, |answer| Command::GitStatus {
            dir: dir.clone(),
            status: checkout(2),
            head: None,
            why: Some(git::Why::Swept),
            answer,
        })
        .unwrap();
        let GitStatusStored::Published {
            version: after_modified_version,
            log: modified_log,
        } = modified
        else {
            panic!("changed git status must publish: {modified:?}");
        };
        assert_eq!(modified_log, Some(git::Why::Swept.said(&dir)));
        let log_of_same = |why| {
            let same = ask(&core, |answer| Command::GitStatus {
                dir: dir.clone(),
                status: checkout(2),
                head: None,
                why: Some(why),
                answer,
            })
            .unwrap();
            let GitStatusStored::Published { version, log } = same else {
                panic!("the same git status must publish: {same:?}");
            };
            assert_eq!(version, after_modified_version);
            log
        };
        assert_eq!(log_of_same(git::Why::Swept), None);
        assert_eq!(
            log_of_same(git::Why::Heard),
            Some(git::heard_late(&dir)),
            "a change the sweep found first is said once the watch hears it"
        );
        assert_eq!(log_of_same(git::Why::Heard), None);
        assert!(after_modified_version.seq() > after_first_version.seq());
        let after_modified = ask(&core, Command::HostLocal).unwrap();
        assert!(!Arc::ptr_eq(
            &after_first.local.git_statuses,
            &after_modified.local.git_statuses
        ));
        assert!(Arc::ptr_eq(
            &after_first.local.projects,
            &after_modified.local.projects
        ));
        assert!(Arc::ptr_eq(
            &after_first.local.pull_requests,
            &after_modified.local.pull_requests
        ));
        assert!(Arc::ptr_eq(
            &after_first.local.issues,
            &after_modified.local.issues
        ));
        assert!(Arc::ptr_eq(
            &after_first.local.agents,
            &after_modified.local.agents
        ));
        assert!(Arc::ptr_eq(
            &after_first.local.held_views,
            &after_modified.local.held_views
        ));

        let second_rev = first_rev.next();
        core.send(Command::Projects {
            projects: Ok(projects),
            revision: second_rev,
        })
        .unwrap();
        let version_before_owed = ask(&core, Command::HostLocal).unwrap().version();
        let drained: Vec<Revision> = heard_flows
            .try_iter()
            .filter_map(|command| match command {
                crate::flows::Command::WorktreesKnown { revision, .. } => Some(revision),
                _ => None,
            })
            .collect();
        assert_eq!(drained, vec![first_rev]);

        let owed_repeat = ask(&core, |answer| Command::GitStatus {
            dir,
            status: checkout(2),
            head: None,
            why: Some(git::Why::Swept),
            answer,
        })
        .unwrap();
        assert_eq!(
            owed_repeat,
            GitStatusStored::Published {
                version: version_before_owed,
                log: None,
            }
        );
        let retried: Vec<Revision> = heard_flows
            .try_iter()
            .filter_map(|command| match command {
                crate::flows::Command::WorktreesKnown { revision, .. } => Some(revision),
                _ => None,
            })
            .collect();
        assert_eq!(retried, vec![second_rev]);
        assert_eq!(heard_github.try_iter().count(), 0);

        core.send(Command::Projects {
            projects: Ok(Projects::default()),
            revision: second_rev.next(),
        })
        .unwrap();
        assert!(ask(&core, Command::Branches).unwrap().is_empty());
        assert_eq!(heard_github.try_iter().count(), 1, "the branch was removed");
    }

    #[test]
    fn incremental_local_slice_updates_match_built_local_across_commands() {
        use lune_protocol::git::{Changes, Head, Upstream};
        use lune_protocol::github::{
            GitHubIssuePage, Issue, IssueState, Others, PullPage, PullRequest, State,
        };

        let mut known = Known::new();
        let now = SystemTime::now();
        let check = |known: &Known| {
            assert_eq!(*known.local, known.built_local(now));
        };
        check(&known);

        let mut next = 0u64;
        let mut fresh = || {
            next += 1;
            Ok(Id::of(next).unwrap())
        };
        let root = Dir::parse("/w/lune").unwrap();
        let alpha_sub = Subfolder::parse("wt-a").unwrap();
        let beta_sub = Subfolder::parse("wt-b").unwrap();
        let gamma_sub = Subfolder::parse("wt-c").unwrap();
        let listed_two = Listed::of(BTreeSet::from([alpha_sub.clone(), beta_sub.clone()])).unwrap();
        let (projects, made) = Projects::default()
            .changed(
                Change::AddProject {
                    spot: Spot::in_clone(root.clone(), listed_two.clone(), None),
                    name: None,
                },
                None,
                &mut fresh,
            )
            .unwrap();
        let Some(Made::Project(project)) = made else {
            panic!("project made")
        };
        let (projects, made) = projects
            .changed(
                Change::AddWorktree {
                    project,
                    spot: Spot::in_clone(root.clone(), listed_two.clone(), Some(alpha_sub)),
                    name: None,
                    opens: Opens::Shell,
                },
                None,
                &mut fresh,
            )
            .unwrap();
        let Some(Made::Worktree(wt_a_id)) = made else {
            panic!("worktree a made")
        };
        let (projects, _) = projects
            .changed(
                Change::AddWorktree {
                    project,
                    spot: Spot::in_clone(root.clone(), listed_two, Some(beta_sub)),
                    name: None,
                    opens: Opens::Shell,
                },
                None,
                &mut fresh,
            )
            .unwrap();

        let wt_a = Dir::parse("/w/lune/wt-a").unwrap();
        let wt_b = Dir::parse("/w/lune/wt-b").unwrap();
        let extra = Dir::parse("/w/extra").unwrap();

        known.projects = Ok(projects.clone());
        known.revision = Revision::default().next();
        known.update_projects_and_views();
        check(&known);

        let mut term_views: Vec<ViewId> = projects
            .terminals()
            .map(|(_, terminal)| terminal.id().view())
            .collect();
        term_views.sort();
        let make_shown = |id: u32, path: &str| {
            let mut terminal = heard("");
            terminal.cwd = Some(cwd(path));
            Located::Shown(Shown::listed(key(id), &terminal))
        };
        known.terminals = BTreeMap::from([
            (term_views[0], make_shown(1, wt_a.as_str())),
            (term_views[1], make_shown(2, wt_b.as_str())),
            (ViewId::of(99).unwrap(), make_shown(3, extra.as_str())),
        ]);
        known.update_projects_and_views();
        check(&known);

        let checkout = |branch: &str, modified: u32| GitStatus::Checkout {
            repository: Said::new("owner/lune".to_owned()),
            head: Head::Branch {
                name: Said::new(branch.to_owned()).unwrap(),
                upstream: Some(Upstream {
                    ahead: 1,
                    behind: 0,
                }),
                changed: None,
            },
            changes: Changes {
                modified,
                ..Changes::default()
            },
            stashes: 0,
        };
        for (dir, status) in [
            (wt_a.clone(), checkout("feat-1", 1)),
            (wt_b.clone(), checkout("main", 0)),
            (extra.clone(), GitStatus::Outside),
        ] {
            let was_absent = !known.statuses.contains_key(&dir);
            let before = known.branch(&dir).map(str::to_owned);
            known.statuses.insert(dir.clone(), status);
            let branch_changed = before.as_deref() != known.branch(&dir);
            known.update_git_status(was_absent, branch_changed);
            check(&known);
        }

        let pr = PullRequest {
            page: PullPage::parse("https://github.com/owner/lune/pull/42").unwrap(),
            state: State::Open {
                draft: false,
                checks: None,
                mergeability: None,
            },
            stale: false,
        };
        let issue = Issue::github(
            GitHubIssuePage::parse("https://github.com/owner/lune/issues/7").unwrap(),
            IssueState::Open,
            Others::NONE,
        );
        let found = Found::of("feat-1".to_owned(), Some(pr), Some(issue)).unwrap();
        let before_github = Arc::clone(&known.local);
        let github = BTreeMap::from([(wt_a.clone(), found)]);
        known.update_github(github.clone());
        check(&known);
        assert_eq!(known.local.pull_requests.len(), 1);
        assert_eq!(known.local.issues.len(), 1);
        assert!(Arc::ptr_eq(
            &before_github.git_statuses,
            &known.local.git_statuses
        ));
        assert!(Arc::ptr_eq(&before_github.agents, &known.local.agents));
        assert!(Arc::ptr_eq(
            &before_github.held_views,
            &known.local.held_views
        ));

        let before_branch_preserving = Arc::clone(&known.local);
        known.statuses.insert(wt_a.clone(), checkout("feat-1", 3));
        known.update_git_status(false, false);
        check(&known);
        assert!(Arc::ptr_eq(
            &before_branch_preserving.pull_requests,
            &known.local.pull_requests
        ));
        assert!(Arc::ptr_eq(
            &before_branch_preserving.issues,
            &known.local.issues
        ));
        assert!(Arc::ptr_eq(
            &before_branch_preserving.projects,
            &known.local.projects
        ));

        known.statuses.insert(wt_a.clone(), checkout("feat-2", 3));
        known.update_git_status(false, true);
        check(&known);
        assert!(known.local.pull_requests.is_empty());
        assert!(known.local.issues.is_empty());

        known.statuses.insert(wt_a.clone(), checkout("feat-1", 3));
        known.update_git_status(false, true);
        check(&known);
        assert_eq!(known.local.pull_requests.len(), 1);
        assert_eq!(known.local.issues.len(), 1);

        let start_id = process::start(std::process::id()).unwrap();
        let make_reported = |pid: u32, reads: Declared, sess: &str| {
            let id = AgentId::new(AgentPid::new(pid).unwrap(), start_id.clone());
            let sighting = Sighting {
                session_id: Said::new(sess.to_owned()),
                cwd: Cwd::Folder(wt_a.clone()),
                started_at: Some(now),
                name: None,
                entrypoint: Said::new("cli".to_owned()),
                terminal: Some(key(1)),
            };
            let feed = RungUpdate::Active {
                status: ActiveStatus::Working,
                at: Some(now),
            };
            ReportedAgent::new(reads, id, sighting, feed, Proof::Started { written: now })
        };
        let claude_agent = make_reported(20_001, claude::READS, "c-1");
        let claude_id = claude_agent.seen().id.clone();
        let before_agents = Arc::clone(&known.local);
        known.found = Scan {
            agents: vec![claude_agent],
            unread: vec![crate::agent::Unread {
                pid: 20_002,
                terminal: Some(key(1)),
            }],
        };
        known.settle_readers();
        known.update_agents_and_unread();
        check(&known);
        assert!(Arc::ptr_eq(&before_agents.projects, &known.local.projects));
        assert!(Arc::ptr_eq(
            &before_agents.git_statuses,
            &known.local.git_statuses
        ));

        known.pi = Scan {
            agents: vec![make_reported(20_003, pi::READS, "p-1")],
            unread: vec![crate::agent::Unread {
                pid: 20_004,
                terminal: Some(key(2)),
            }],
        };
        known.settle_readers();
        known.update_agents_and_unread();
        check(&known);

        let before_agy = Arc::clone(&known.local);
        known.agy = vec![make_reported(20_005, agy::READS, "a-1")];
        known.settle_readers();
        known.update_agents(true);
        check(&known);
        assert!(Arc::ptr_eq(
            &before_agy.unread_files,
            &known.local.unread_files
        ));

        known.claude_telemetry = vec![ClaudeTelemetry {
            agent: claude_id,
            session_id: Said::new("c-1".to_owned()),
            telemetry: AgentTelemetry::of_api(&api::AgentTelemetry {
                model: Some("claude-sonnet".to_owned()),
                ..api::AgentTelemetry::default()
            })
            .unwrap(),
        }];
        known.update_agents(false);
        check(&known);

        known.topics[TranscriptHarness::Claude.index()].insert(
            SessionId::parse("c-1").unwrap(),
            Said::new("slice update".to_owned()).unwrap(),
        );
        known.update_agents(false);
        check(&known);

        let before_flows = Arc::clone(&known.local);
        known.flows = BTreeMap::from([(
            wt_a_id,
            api::FlowSummary {
                flow_name: "ship".to_owned(),
                ..api::FlowSummary::default()
            },
        )]);
        known.update_projects();
        check(&known);
        assert!(Arc::ptr_eq(&before_flows.agents, &known.local.agents));
        assert!(Arc::ptr_eq(
            &before_flows.git_statuses,
            &known.local.git_statuses
        ));
        assert!(Arc::ptr_eq(
            &before_flows.held_views,
            &known.local.held_views
        ));

        let listed_three = Listed::of(BTreeSet::from([
            Subfolder::parse("wt-a").unwrap(),
            Subfolder::parse("wt-b").unwrap(),
            gamma_sub,
        ]))
        .unwrap();
        known.listed = BTreeMap::from([(root, Listing::Listed(listed_three))]);
        known.update_projects();
        check(&known);

        let before_say = Arc::clone(&known.local);
        let said = ToSay::parse(api::say::Does::InTurn(api::Utterance {
            text: "ready".to_owned(),
        }))
        .unwrap();
        known.sayings.take(said, now);
        known.finish_local(None, now);
        check(&known);
        assert!(Arc::ptr_eq(&before_say.projects, &known.local.projects));
        assert!(Arc::ptr_eq(&before_say.agents, &known.local.agents));

        let before_watched = Arc::clone(&known.local);
        known.update_watched_reviews(vec![api::WatchedReview {
            pr_url: "https://github.com/owner/lune/pull/42".to_owned(),
            ..api::WatchedReview::default()
        }]);
        assert_eq!(known.local.watched_reviews.len(), 1);
        check(&known);
        assert!(Arc::ptr_eq(&before_watched.projects, &known.local.projects));
        assert!(Arc::ptr_eq(&before_watched.sayings, &known.local.sayings));

        known.terminals.remove(&ViewId::of(99).unwrap());
        known.update_projects_and_views();
        check(&known);
        assert!(!known.statuses.contains_key(&extra));

        known.terminals.remove(&term_views[0]);
        known.update_projects_and_views();
        check(&known);

        known.missing = BTreeSet::from([wt_a.clone()]);
        known.update_missing();
        check(&known);
        assert!(!known.statuses.contains_key(&wt_a));
        assert!(known.local.pull_requests.is_empty());
        assert!(known.local.issues.is_empty());

        known.update_github(github);
        assert!(!known.on_github.contains_key(&wt_a));
        known.missing.clear();
        known.update_missing();
        known.statuses.insert(wt_a.clone(), checkout("feat-1", 0));
        known.update_git_status(true, true);
        check(&known);
        assert!(known.local.pull_requests.is_empty());
        assert!(known.local.issues.is_empty());

        known.projects = Err("gone".to_owned());
        known.update_projects_and_views();
        check(&known);
    }

    #[test]
    fn orchestrator_facts_short_circuits_empty_and_uses_cached_local_agents() {
        let mut known = Known::new();
        let mut next_id = 0u64;
        let mut fresh = || {
            next_id += 1;
            Ok(Id::of(next_id).unwrap())
        };
        let root = Dir::parse("/w/lune").unwrap();
        let alpha_sub = Subfolder::parse("wt-a").unwrap();
        let listed = Listed::of(BTreeSet::from([alpha_sub.clone()])).unwrap();
        let (projects, made) = Projects::default()
            .changed(
                Change::AddProject {
                    spot: Spot::in_clone(root.clone(), listed.clone(), None),
                    name: None,
                },
                None,
                &mut fresh,
            )
            .unwrap();
        let Some(Made::Project(project)) = made else {
            panic!("project made")
        };
        let (projects_without_orchestrators, _) = projects
            .changed(
                Change::AddWorktree {
                    project,
                    spot: Spot::in_clone(root, listed, Some(alpha_sub)),
                    name: None,
                    opens: Opens::Shell,
                },
                None,
                &mut fresh,
            )
            .unwrap();
        let wt_a = Dir::parse("/w/lune/wt-a").unwrap();
        let term_view = projects_without_orchestrators
            .terminals()
            .next()
            .unwrap()
            .1
            .id()
            .view();
        let (projects_with_orchestrator, _) = projects_without_orchestrators
            .changed(
                Change::SetRole {
                    terminal: term_view,
                    role: Some(lune_domain::projects::Role::ProjectOrchestrator),
                },
                None,
                &mut fresh,
            )
            .unwrap();
        let located = Located::Shown(Shown::Listed {
            key: key(1),
            cwd: Some(cwd(wt_a.as_str())),
            titled: None,
            program: Program::Running {
                command: None,
                doing: None,
            },
        });
        known.terminals = BTreeMap::from([(term_view, located.clone())]);

        let now = SystemTime::UNIX_EPOCH + Duration::from_secs(1_765_000_000);
        let start_id = process::start(std::process::id()).unwrap();
        let id = AgentId::new(AgentPid::new(30_001).unwrap(), start_id);
        let sighting = Sighting {
            session_id: Said::new("sess-1".to_owned()),
            cwd: Cwd::Folder(wt_a),
            started_at: Some(now),
            name: None,
            entrypoint: Said::new("cli".to_owned()),
            terminal: Some(key(1)),
        };
        let feed = RungUpdate::Active {
            status: ActiveStatus::Working,
            at: Some(now),
        };
        known.found = Scan {
            agents: vec![ReportedAgent::new(
                claude::READS,
                id,
                sighting,
                feed,
                Proof::Started { written: now },
            )],
            unread: Vec::new(),
        };
        known.settle_readers();
        known.update_agents_and_unread();

        known.projects = Ok(projects_without_orchestrators);
        known.update_projects_and_views();
        let empty = known.orchestrator_facts();
        assert!(empty.kept);
        assert!(empty.views.is_empty());

        known.projects = Ok(projects_with_orchestrator);
        known.update_projects_and_views();
        let expected_agents = known.agents();
        let expected_standing = orchestrator_standing(&located, &expected_agents);
        assert_eq!(expected_standing.status(), Some(&AgentStatus::Working));

        let active = known.orchestrator_facts();
        assert!(active.kept);
        assert_eq!(active.views.len(), 1);
        assert_eq!(active.views[0].standing, expected_standing);

        known.found.agents.clear();
        assert_eq!(known.agents(), Vec::new());
        let from_cache = known.orchestrator_facts();
        assert!(from_cache.kept);
        assert_eq!(from_cache.views.len(), 1);
        assert_eq!(from_cache.views[0].standing, expected_standing);
    }

    #[test]
    fn shown_matches_listed_agrees_with_listed_equality() {
        let make_running = |argv: Option<&[&str]>, doing: Option<Doing>| Is::Running {
            root: AgentPid::new(10).unwrap(),
            front: argv.map(|words| server::Foreground {
                pid: AgentPid::new(20).unwrap(),
                argv: words.iter().map(|word| (*word).to_owned()).collect(),
            }),
            doing,
            resumes: None,
            statuses: ProgramStatuses::default(),
            viewers: 0,
            last_input_at: None,
        };
        let make_ended = || Is::Ended {
            exit: lune_domain::flows::TerminalExit::Code(0),
            statuses: lune_protocol::program_status::EndedProgramStatuses::default(),
        };
        let make_terminal = |title: &str, dir: Option<&str>, is: Is| server::Terminal {
            tag: lune_protocol::tag::Tag::parse(b"t".to_vec()).unwrap(),
            size: None,
            cwd: dir.map(cwd),
            title: title.to_owned(),
            is,
        };
        let cases = [
            (
                key(1),
                make_terminal("bash", None, make_running(None, None)),
            ),
            (
                key(1),
                make_terminal("bash", None, make_running(Some(&[]), None)),
            ),
            (
                key(1),
                make_terminal("bash", None, make_running(Some(&[""]), None)),
            ),
            (
                key(1),
                make_terminal("bash", None, make_running(Some(&["", ""]), None)),
            ),
            (
                key(1),
                make_terminal("bash", None, make_running(Some(&["a", "b"]), None)),
            ),
            (
                key(1),
                make_terminal("bash", None, make_running(Some(&["a b"]), None)),
            ),
            (
                key(1),
                make_terminal("bash", None, make_running(Some(&["a", "b", ""]), None)),
            ),
            (
                key(1),
                make_terminal("bash", None, make_running(Some(&["a", "b", "c"]), None)),
            ),
            (
                key(1),
                make_terminal(
                    "⠋ Fixing bugs",
                    Some("/w/lune/main"),
                    make_running(Some(&["claude", "--resume"]), Some(Doing::Ready)),
                ),
            ),
            (
                key(1),
                make_terminal(
                    "✳ Fixing bugs",
                    Some("/w/lune/main"),
                    make_running(Some(&["claude", "--resume"]), Some(Doing::Ready)),
                ),
            ),
            (
                key(1),
                make_terminal(
                    "✳ Fixing bugs",
                    Some("/w/lune/main"),
                    make_running(Some(&["claude", "--resume"]), None),
                ),
            ),
            (
                key(1),
                make_terminal(
                    "✳ Claude Code",
                    Some("/w/lune/main"),
                    make_running(Some(&["claude"]), None),
                ),
            ),
            (
                key(1),
                make_terminal("✳ Fixing bugs", Some("/w/lune/main"), make_ended()),
            ),
            (
                key(2),
                make_terminal("✳ Fixing bugs", Some("/w/lune/main"), make_ended()),
            ),
        ];

        for (left_key, left_terminal) in &cases {
            let shown = Shown::listed(*left_key, left_terminal);
            let unlisted = Shown::unlisted(*left_key);
            for (right_key, right_terminal) in &cases {
                let other = Shown::listed(*right_key, right_terminal);
                assert_eq!(
                    shown.matches_listed(*right_key, right_terminal),
                    shown == other
                );
                assert!(!unlisted.matches_listed(*right_key, right_terminal));
            }
        }
    }

    #[test]
    fn branch_head_change_wakes_github_and_reports_updated_head() {
        use lune_protocol::git::{Changes, Head};

        let wake = || mpsc::sync_channel(4).0;
        let (github, heard_github) = mpsc::sync_channel(4);
        let core = start(Wakes {
            git: wake(),
            github,
            projects: wake(),
        })
        .unwrap();

        let dir = Dir::parse("/w/head-watch").unwrap();
        let terminal = server::Terminal {
            tag: lune_protocol::tag::Tag::parse(b"t".to_vec()).unwrap(),
            size: None,
            cwd: Some(Cwd::Folder(dir.clone())),
            title: String::new(),
            is: Is::Ended {
                exit: lune_domain::flows::TerminalExit::Code(0),
                statuses: lune_protocol::program_status::EndedProgramStatuses::default(),
            },
        };
        let terminals = BTreeMap::from([(
            ViewId::of(1).unwrap(),
            Located::Shown(Shown::listed(key(1), &terminal)),
        )]);
        core.send(Command::Terminals(terminals)).unwrap();

        let checkout = || GitStatus::Checkout {
            repository: Some(Said::new("repo".to_owned()).unwrap()),
            head: Head::Branch {
                name: Said::new("feat".to_owned()).unwrap(),
                upstream: None,
                changed: None,
            },
            changes: Changes::default(),
            stashes: 0,
        };
        let oid_a = GitOid::parse("aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa").unwrap();
        let oid_b = GitOid::parse("bbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbb").unwrap();

        ask(&core, |answer| Command::GitStatus {
            dir: dir.clone(),
            status: checkout(),
            head: Some(oid_a.clone()),
            why: Some(git::Why::Swept),
            answer,
        })
        .unwrap();
        while heard_github.try_recv().is_ok() {}
        let before = ask(&core, Command::Branches).unwrap();
        assert_eq!(before[&dir].head.as_ref(), Some(&oid_a));

        ask(&core, |answer| Command::GitStatus {
            dir: dir.clone(),
            status: checkout(),
            head: Some(oid_a),
            why: Some(git::Why::Swept),
            answer,
        })
        .unwrap();
        assert!(heard_github.try_recv().is_err());

        ask(&core, |answer| Command::GitStatus {
            dir: dir.clone(),
            status: checkout(),
            head: Some(oid_b.clone()),
            why: Some(git::Why::Heard),
            answer,
        })
        .unwrap();
        assert!(
            heard_github.try_recv().is_ok(),
            "changing the branch head must wake github follow even when GitStatus is unchanged"
        );
        let after = ask(&core, Command::Branches).unwrap();
        assert_eq!(after[&dir].head.as_ref(), Some(&oid_b));

        let rebasing = GitStatus::Checkout {
            repository: Some(Said::new("repo".to_owned()).unwrap()),
            head: Head::Rebasing {
                name: Said::new("feat".to_owned()).unwrap(),
                changed: None,
            },
            changes: Changes::default(),
            stashes: 0,
        };
        let oid_rebase_onto = GitOid::parse("cccccccccccccccccccccccccccccccccccccccc").unwrap();
        ask(&core, |answer| Command::GitStatus {
            dir: dir.clone(),
            status: rebasing,
            head: Some(oid_rebase_onto),
            why: Some(git::Why::Heard),
            answer,
        })
        .unwrap();
        assert!(
            heard_github.try_recv().is_err(),
            "entering mid-rebase must keep the branch head and not wake github follow"
        );
        let mid_rebase = ask(&core, Command::Branches).unwrap();
        assert_eq!(mid_rebase[&dir].head.as_ref(), Some(&oid_b));

        ask(&core, |answer| Command::GitStatus {
            dir: dir.clone(),
            status: checkout(),
            head: Some(oid_b.clone()),
            why: Some(git::Why::Heard),
            answer,
        })
        .unwrap();
        assert!(
            heard_github.try_recv().is_err(),
            "aborting a rebase back to the same head must not wake github follow"
        );
        let aborted = ask(&core, Command::Branches).unwrap();
        assert_eq!(aborted[&dir].head.as_ref(), Some(&oid_b));
    }
}

use std::cmp::Reverse;
use std::collections::{HashMap, HashSet};
use std::num::NonZeroU32;
use std::sync::Arc;
use std::time::SystemTime;

use lune_domain::flows::{AskedDependency, DependencySummary, flow_lands};
use lune_domain::projects::{ViewId, WorktreeId};
use lune_domain::rows;
use lune_protocol::agent_status::{AgentStatus, BlockedReason};
use lune_protocol::clock::ClockOffset;
use lune_protocol::git::{GitStatus, Head, ParsedGitStatuses};
use lune_protocol::github::{ParsedPullRequests, PullPage};
use lune_protocol::launch_warnings;
use lune_protocol::machine::MachineId;
use lune_protocol::made::Made;
use lune_protocol::project_colour;
use lune_protocol::telemetry::{self, AgentUsage};

use crate::api::{self, projects, remote};
use crate::marks::{self, Mark, Spot, Stamp, Tally};
use crate::moonlight::MoonlightHue;
use crate::unanswered::Explained;

#[derive(Clone, Debug, PartialEq, Eq, Hash, uniffi::Record)]
pub struct At {
    pub via: String,
    pub on: Option<String>,
}

impl At {
    #[must_use]
    pub fn luned(via: &str) -> At {
        assert!(!via.is_empty(), "a luned has a name");
        At {
            via: via.to_owned(),
            on: None,
        }
    }

    fn bridged(via: &str, on: &str) -> At {
        assert!(!via.is_empty(), "a luned has a name");
        assert!(!on.is_empty(), "a bridge has a destination");
        At {
            via: via.to_owned(),
            on: Some(on.to_owned()),
        }
    }
}

#[derive(Debug, PartialEq, Eq, Hash, uniffi::Object)]
#[uniffi::export(Eq, Hash)]
pub struct TerminalKey {
    machine: String,
    id: NonZeroU32,
    made: Made,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, uniffi::Enum)]
pub enum PushEnvironment {
    Sandbox,
    Production,
}

#[uniffi::export]
#[must_use]
pub fn terminal_key_from_parts(
    machine: &str,
    id: u32,
    made_nanos: u64,
) -> Option<Arc<TerminalKey>> {
    let machine = machine.trim();
    if machine.is_empty() {
        return None;
    }
    let id = NonZeroU32::new(id)?;
    Some(Arc::new(TerminalKey {
        machine: machine.to_owned(),
        id,
        made: Made::from_nanos(made_nanos),
    }))
}

#[uniffi::export]
impl TerminalKey {
    #[must_use]
    pub fn machine(&self) -> String {
        self.machine.clone()
    }

    #[must_use]
    pub fn visit_key(&self) -> String {
        format!("{}-{}", self.id, self.made.nanos())
    }
}

impl TerminalKey {
    pub(crate) fn machine_name(&self) -> &str {
        &self.machine
    }

    pub(crate) fn spot(&self) -> Spot {
        (self.id, self.made)
    }

    fn from_domain(machine: &str, key: lune_domain::mux::TerminalKey) -> Arc<TerminalKey> {
        assert!(!machine.is_empty(), "a machine has a name");
        Arc::new(TerminalKey {
            machine: machine.to_owned(),
            id: key.id,
            made: key.made,
        })
    }

    pub(crate) fn of(machine: &str, said: &api::TerminalKey) -> Result<Arc<TerminalKey>, String> {
        let key = lune_domain::mux::TerminalKey::of(said)?;
        let built = TerminalKey::from_domain(machine, key);
        assert_eq!(built.to_api(), *said);
        Ok(built)
    }

    fn on_machine(self: &Arc<TerminalKey>, machine: &str) -> Arc<TerminalKey> {
        assert!(!machine.is_empty(), "a machine has a name");
        if self.machine == machine {
            Arc::clone(self)
        } else {
            Arc::new(TerminalKey {
                machine: machine.to_owned(),
                id: self.id,
                made: self.made,
            })
        }
    }

    pub(crate) fn to_api(&self) -> api::TerminalKey {
        api::TerminalKey {
            id: self.id.get(),
            made_at: Some(self.made.into()),
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Hash, uniffi::Record)]
#[uniffi::export(Eq, Hash)]
pub struct Need {
    pub id: u32,
    pub machine: String,
    pub project: String,
    pub what: String,
    pub action: String,
    pub since: Option<SystemTime>,
    pub terminal: Option<Arc<TerminalKey>>,
}

impl Need {
    pub(crate) fn on_machine(&self, machine: &str) -> Need {
        Need {
            machine: machine.to_owned(),
            terminal: self.terminal.as_ref().map(|key| key.on_machine(machine)),
            ..self.clone()
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Hash, uniffi::Record)]
pub struct LaunchWarning {
    pub machine: String,
    pub pid: u32,
    pub number: u64,
    pub text: String,
}

impl LaunchWarning {
    pub(crate) fn on_machine(&self, machine: &str) -> LaunchWarning {
        assert!(!machine.is_empty(), "a machine has a name");
        LaunchWarning {
            machine: machine.to_owned(),
            ..self.clone()
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq, uniffi::Record)]
pub struct Model {
    pub machines: Vec<Machine>,
    pub inbox: Vec<Agent>,
    pub flows: Vec<FlowEntry>,
    pub needs: Vec<Need>,
    pub subscriptions: Vec<Subscription>,
    pub launch_warnings: Vec<LaunchWarning>,
}

#[derive(Debug, PartialEq, Eq, uniffi::Object)]
pub struct Telling {
    pub(crate) own: Seated,
    pub(crate) bridged: Vec<Seated>,
}

#[uniffi::export]
impl Telling {
    #[must_use]
    pub fn id(&self) -> Option<u64> {
        self.own.id.map(MachineId::get)
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct Seated {
    pub(crate) id: Option<MachineId>,
    pub(crate) machine: Machine,
    pub(crate) agents: Vec<Agent>,
    pub(crate) needs: Vec<Need>,
    pub(crate) launch_warnings: Vec<LaunchWarning>,
    pub(crate) usage: Vec<(Harness, AgentUsage)>,
}

#[derive(Clone, Debug, PartialEq, Eq, uniffi::Record)]
pub struct Machine {
    pub name: String,
    pub at: At,
    pub reached: Reached,
    pub main_orchestrator: Option<PinnedOrchestrator>,
    pub held: Held,
    pub tally: Tally,
}

impl Machine {
    pub(crate) fn is_reached(&self) -> bool {
        matches!(self.reached, Reached::Reached)
    }

    pub(crate) fn shown_as(mut self, name: &str) -> Machine {
        assert!(!name.is_empty(), "a machine has a name");
        if self.name == name {
            return self;
        }
        if let Some(orch) = &mut self.main_orchestrator
            && let Found::Key { key } = &mut orch.view.found
        {
            *key = key.on_machine(name);
        }
        if let Held::Kept { projects } = &mut self.held {
            for project in projects {
                if let Some(orch) = &mut project.orchestrator
                    && let Found::Key { key } = &mut orch.view.found
                {
                    *key = key.on_machine(name);
                }
                for worktree in project.holds.worktrees_mut() {
                    for view in &mut worktree.views {
                        if let Found::Key { key } = &mut view.found {
                            *key = key.on_machine(name);
                        }
                    }
                }
            }
        }
        name.clone_into(&mut self.name);
        self
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Hash, uniffi::Record)]
pub struct FlowEntry {
    pub machine: String,
    pub project: ProjectTag,
    pub worktree: u64,
    pub worktree_name: String,
    pub flow: Flow,
    pub terminal: Option<FlowTerminal>,
}

#[derive(Clone, Debug, PartialEq, Eq, Hash, uniffi::Record)]
pub struct FlowTerminal {
    pub key: Arc<TerminalKey>,
    pub title: String,
}

#[derive(Clone, Debug, PartialEq, Eq, uniffi::Enum)]
pub enum Reached {
    Reaching,
    Reached,
    Unreached {
        why: Explained,
        since: Option<SystemTime>,
    },
}

#[derive(Clone, Debug, PartialEq, Eq, uniffi::Enum)]
pub enum Held {
    Kept { projects: Vec<Project> },
    Unkept { why: String },
    Untold,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, uniffi::Enum)]
pub enum OrchestratorRole {
    Project,
    Main,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, uniffi::Record)]
pub struct Orchestrator {
    pub role: OrchestratorRole,
    pub pacing: bool,
    pub last_pass: Option<SystemTime>,
}

#[derive(Clone, Debug, PartialEq, Eq, uniffi::Record)]
pub struct PinnedOrchestrator {
    pub project: ProjectTag,
    pub worktree: u64,
    pub worktree_name: String,
    pub view: View,
}

#[derive(Clone, Debug, PartialEq, Eq, uniffi::Record)]
pub struct Project {
    pub tag: ProjectTag,
    pub dir: String,
    pub missing: bool,
    pub orchestrator: Option<PinnedOrchestrator>,
    pub holds: Holds,
    pub tally: Tally,
}

#[derive(Clone, Debug, PartialEq, Eq, uniffi::Enum)]
pub enum Holds {
    Folder {
        worktree: Worktree,
    },
    Clone {
        worktrees: Vec<Worktree>,
        unopened: Unopened,
    },
    Untold,
}

#[derive(Clone, Debug, PartialEq, Eq, uniffi::Enum)]
pub enum Unopened {
    Listed { subfolders: Vec<String> },
    Unlisted { why: String },
    Untold,
}

impl Holds {
    #[must_use]
    pub fn worktrees(&self) -> &[Worktree] {
        match self {
            Holds::Folder { worktree } => std::slice::from_ref(worktree),
            Holds::Clone { worktrees, .. } => worktrees,
            Holds::Untold => &[],
        }
    }

    pub(crate) fn worktrees_mut(&mut self) -> &mut [Worktree] {
        match self {
            Holds::Folder { worktree } => std::slice::from_mut(worktree),
            Holds::Clone { worktrees, .. } => worktrees,
            Holds::Untold => &mut [],
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq, uniffi::Record)]
pub struct Checkout {
    pub branch: String,
    pub rebasing: bool,
}

#[derive(Clone, Debug, PartialEq, Eq, uniffi::Record)]
pub struct Worktree {
    pub id: u64,
    pub name: String,
    pub renamed: bool,
    pub folder: String,
    pub checkout: Option<Checkout>,
    pub seen: Seen,
    pub views: Vec<View>,
    pub flow: WorktreeFlow,
    pub tally: Tally,
}

#[derive(Clone, Debug, PartialEq, Eq, Hash, uniffi::Enum)]
pub enum WorktreeFlow {
    None,
    Active { flow: Box<Flow> },
    Unread { why: String },
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, uniffi::Enum)]
pub enum FlowState {
    Queued,
    Running,
    Landing,
    WaitingForGithub,
    WaitingForAgentQuota,
    WaitingInteractive,
    Held { notice_dismissed: bool },
    ConfirmMerge,
    Paused { notice_dismissed: bool },
    Merged,
    ReadyToMerge,
    Reviewed,
}

#[uniffi::export]
impl FlowState {
    #[must_use]
    pub fn waits(&self) -> bool {
        match self {
            Self::Paused { notice_dismissed } | Self::Held { notice_dismissed } => {
                !notice_dismissed
            }
            Self::WaitingInteractive | Self::ConfirmMerge => true,
            Self::Queued
            | Self::Running
            | Self::Landing
            | Self::WaitingForGithub
            | Self::WaitingForAgentQuota
            | Self::Merged
            | Self::ReadyToMerge
            | Self::Reviewed => false,
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, uniffi::Enum)]
pub enum FlowControl {
    Advance,
    AutoRest,
    Pause,
    Resume,
    RetryStep,
    SkipStep,
    TakeOver,
    DismissNotice,
    Abort,
}

impl FlowControl {
    pub(crate) fn to_api(self) -> api::FlowControl {
        match self {
            FlowControl::Advance => api::FlowControl::Advance,
            FlowControl::AutoRest => api::FlowControl::AutoRest,
            FlowControl::Pause => api::FlowControl::Pause,
            FlowControl::Resume => api::FlowControl::Resume,
            FlowControl::RetryStep => api::FlowControl::RetryStep,
            FlowControl::SkipStep => api::FlowControl::SkipStep,
            FlowControl::TakeOver => api::FlowControl::TakeOver,
            FlowControl::DismissNotice => api::FlowControl::DismissNotice,
            FlowControl::Abort => api::FlowControl::Abort,
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Hash, uniffi::Record)]
pub struct Flow {
    pub harness: Option<Harness>,
    pub harness_next: Option<Harness>,
    pub flow_name: String,
    pub title: Option<String>,
    pub progress: String,
    pub active_view: Option<u64>,
    pub since: Option<SystemTime>,
    pub badge: String,
    pub state: FlowState,
    pub detail: Option<String>,
    pub awaiting_idle: Option<String>,
    pub limit_resets_at: Option<SystemTime>,
    pub controls: Vec<FlowControl>,
    pub interactive: bool,
    pub overnight: bool,
    pub pending_land_hold: Option<String>,
    pub land_hold_editable: bool,
    pub up_next: Option<u32>,
    pub start_after: Option<String>,
    pub land_after: Option<LandAfter>,
}

#[uniffi::export]
impl Flow {
    #[must_use]
    pub fn lands(&self) -> bool {
        flow_lands(&self.flow_name)
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Hash, uniffi::Enum)]
pub enum LandAfter {
    PullRequest { label: String, url: String },
    Worktree { label: String, id: u64 },
    LabelOnly { label: String },
}

impl From<&DependencySummary> for LandAfter {
    fn from(after: &DependencySummary) -> Self {
        let label = after.target.clone();
        assert_ne!(label.trim(), "");
        if let Some(pull) = &after.pull {
            return Self::PullRequest {
                label,
                url: pull.url().to_owned(),
            };
        }
        match after.worktree {
            Some(worktree) => Self::Worktree {
                label,
                id: worktree.get(),
            },
            None => Self::LabelOnly { label },
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Hash, uniffi::Enum)]
pub enum LandAfterTarget {
    Worktree { id: u64 },
    PrNumber { number: u32 },
    PrUrl { url: String },
}

impl From<AskedDependency> for LandAfterTarget {
    fn from(after: AskedDependency) -> LandAfterTarget {
        match after {
            AskedDependency::Worktree(id) => LandAfterTarget::Worktree { id: id.get() },
            AskedDependency::PrNumber(number) => LandAfterTarget::PrNumber {
                number: number.get(),
            },
            AskedDependency::Pr(page) => LandAfterTarget::PrUrl {
                url: page.url().to_owned(),
            },
        }
    }
}

impl TryFrom<LandAfterTarget> for AskedDependency {
    type Error = String;

    fn try_from(target: LandAfterTarget) -> Result<AskedDependency, String> {
        match target {
            LandAfterTarget::Worktree { id } => WorktreeId::of(id)
                .map(AskedDependency::Worktree)
                .ok_or_else(|| "worktree has id 0".to_owned()),
            LandAfterTarget::PrNumber { number } => NonZeroU32::new(number)
                .map(AskedDependency::PrNumber)
                .ok_or_else(|| "a pull request number is positive".to_owned()),
            LandAfterTarget::PrUrl { url } => PullPage::of_link(&url).map(AskedDependency::Pr),
        }
    }
}

#[uniffi::export]
#[must_use]
pub fn land_after_typed(typed: &str) -> Option<LandAfterTarget> {
    let after = AskedDependency::typed(typed)?.ok()?;
    Some(after.into())
}

#[derive(Clone, Debug, PartialEq, Eq, Hash, uniffi::Enum)]
pub enum LandHold {
    Unheld,
    Manual { reason: Option<String> },
    LandAfter { target: LandAfterTarget },
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, uniffi::Enum)]
pub enum Seen {
    Missing,
    Unread,
    NoBranch,
    Working,
    PullRequestOpen { conflicting: bool },
    ChecksFailing { conflicting: bool },
    Merged,
    Untold,
}

#[derive(Clone, Debug, PartialEq, Eq, uniffi::Record)]
pub struct View {
    pub id: u64,
    pub found: Found,
    pub name: Option<String>,
    pub topic: Option<String>,
    pub command: Option<String>,
    pub folder: String,
    pub stamp: Option<Stamp>,
    pub orchestrator: Option<Orchestrator>,
    pub ship_log: Option<bool>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, uniffi::Enum)]
pub enum Harness {
    ClaudeCode,
    Pi,
    Antigravity,
    Codex,
}

#[uniffi::export]
impl Harness {
    #[must_use]
    pub fn allowed_for_overnight(&self) -> bool {
        lune_domain::agent::FlowHarness::from(*self).allowed_for_overnight()
    }
}

impl From<Harness> for api::Harness {
    fn from(harness: Harness) -> Self {
        match harness {
            Harness::ClaudeCode => Self::ClaudeCode,
            Harness::Antigravity => Self::Antigravity,
            Harness::Codex => Self::Codex,
            Harness::Pi => Self::Pi,
        }
    }
}

impl From<Harness> for lune_domain::agent::FlowHarness {
    fn from(harness: Harness) -> Self {
        match harness {
            Harness::ClaudeCode => Self::ClaudeCode,
            Harness::Pi => Self::Pi,
            Harness::Antigravity => Self::Antigravity,
            Harness::Codex => Self::Codex,
        }
    }
}

impl From<lune_domain::agent::Harness> for Harness {
    fn from(harness: lune_domain::agent::Harness) -> Self {
        match harness {
            lune_domain::agent::Harness::ClaudeCode => Harness::ClaudeCode,
            lune_domain::agent::Harness::Pi => Harness::Pi,
            lune_domain::agent::Harness::Antigravity => Harness::Antigravity,
            lune_domain::agent::Harness::Codex => Harness::Codex,
        }
    }
}

impl From<Harness> for lune_domain::agent::Harness {
    fn from(harness: Harness) -> Self {
        match harness {
            Harness::ClaudeCode => Self::ClaudeCode,
            Harness::Pi => Self::Pi,
            Harness::Antigravity => Self::Antigravity,
            Harness::Codex => Self::Codex,
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, uniffi::Enum)]
pub enum PermissionMode {
    Supervised,
    AutoAcceptEdits,
    Auto,
    FullAccess,
}

impl From<PermissionMode> for lune_domain::agent::PermissionMode {
    fn from(mode: PermissionMode) -> Self {
        match mode {
            PermissionMode::Supervised => Self::Supervised,
            PermissionMode::AutoAcceptEdits => Self::AutoAcceptEdits,
            PermissionMode::Auto => Self::Auto,
            PermissionMode::FullAccess => Self::FullAccess,
        }
    }
}

#[derive(Clone, Debug, Default, PartialEq, Eq, Hash, uniffi::Record)]
pub struct LaunchOptions {
    pub model: Option<String>,
    pub effort: Option<String>,
    pub permission_mode: Option<PermissionMode>,
}

impl LaunchOptions {
    #[must_use]
    pub(crate) fn to_api(&self) -> Option<api::LaunchOptions> {
        let model = self
            .model
            .as_deref()
            .map(str::trim)
            .filter(|value| !value.is_empty())
            .map(str::to_owned);
        let effort = self
            .effort
            .as_deref()
            .map(str::trim)
            .filter(|value| !value.is_empty())
            .map(str::to_owned);
        let permission_mode = self.permission_mode.map(|mode| {
            lune_domain::agent::PermissionMode::from(mode)
                .to_api()
                .into()
        });
        if model.is_none() && effort.is_none() && permission_mode.is_none() {
            None
        } else {
            Some(api::LaunchOptions {
                model,
                effort,
                permission_mode,
            })
        }
    }
}

#[uniffi::export]
#[must_use]
pub fn permission_notice(harness: Harness, mode: PermissionMode) -> Option<String> {
    lune_domain::agent::PermissionMode::from(mode).notice(harness.into())
}

#[uniffi::export]
#[must_use]
pub fn effort_levels(harness: Harness) -> Vec<String> {
    lune_domain::agent::Effort::levels_for_harness(harness.into())
        .iter()
        .map(|level| (*level).to_owned())
        .collect()
}

#[derive(Clone, Debug, PartialEq, Eq, Hash, uniffi::Enum)]
#[uniffi::export(Eq, Hash)]
pub enum Found {
    Key { key: Arc<TerminalKey> },
    Lost,
    Looking,
    Sleeping { harness: Harness },
    Unread { why: String },
    Untold,
}

impl Agent {
    pub(crate) fn on_machine(&self, machine: &str) -> Agent {
        Agent {
            machine: machine.to_owned(),
            terminal: self.terminal.as_ref().map(|key| key.on_machine(machine)),
            ..self.clone()
        }
    }
}

impl View {
    pub(crate) fn key(&self) -> Option<&Arc<TerminalKey>> {
        match &self.found {
            Found::Key { key } => Some(key),
            Found::Lost
            | Found::Looking
            | Found::Sleeping { .. }
            | Found::Unread { .. }
            | Found::Untold => None,
        }
    }

    fn title_or<'a>(&'a self, fallback: &'a str) -> &'a str {
        if let Some(orchestrator) = &self.orchestrator {
            return match orchestrator.role {
                OrchestratorRole::Main => "Main orchestrator",
                OrchestratorRole::Project => "Orchestrator",
            };
        }
        self.name
            .as_deref()
            .or(self.topic.as_deref())
            .or(self.command.as_deref())
            .unwrap_or(fallback)
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Hash, uniffi::Record)]
#[uniffi::export(Eq, Hash)]
pub struct Agent {
    pub machine: String,
    pub pid: u32,
    pub started_at: Option<SystemTime>,
    pub harness: Option<Harness>,
    pub session_cost_micro_usd: Option<u64>,
    pub terminal: Option<Arc<TerminalKey>>,
    pub name: String,
    pub flow_title: Option<String>,
    pub placed: Option<Placed>,
    pub status: Status,
    pub mark: Mark,
    pub since: Option<SystemTime>,
    pub seated: bool,
}

#[derive(Clone, Debug, PartialEq, Eq, Hash, uniffi::Record)]
pub struct ProjectTag {
    pub id: u64,
    pub name: String,
    pub colour: MoonlightHue,
}

#[derive(Clone, Debug, PartialEq, Eq, Hash, uniffi::Record)]
pub struct Placed {
    pub project: ProjectTag,
    pub worktree: u64,
    pub worktree_name: String,
}

#[derive(Clone, Debug, PartialEq, Eq, Hash, uniffi::Enum)]
pub enum Status {
    Busy,
    Idle,
    Stopped,
    Done { message: Option<String> },
    Waiting { why: Why, message: Option<String> },
    Error { message: Option<String> },
    Shell,
    Other { said: String },
    Untold,
}

#[derive(Clone, Debug, PartialEq, Eq, Hash, uniffi::Enum)]
pub enum Why {
    Permission,
    Input,
    Auth,
    Dialog,
    Other { said: String },
    Untold,
}

struct Seat<'a> {
    name: &'a str,
    id: Option<MachineId>,
    at: At,
    offset: ClockOffset,
    agents: &'a [api::Agent],
    git_statuses: &'a [api::GitStatus],
    pull_requests: &'a [api::PullRequest],
    projects: Option<&'a api::Projects>,
    needs: &'a [api::Need],
    launch_warnings: &'a [api::LaunchWarning],
}

impl Telling {
    #[must_use]
    pub fn of(luned: &str, host: &api::Host) -> Telling {
        Self::of_rebased(luned, host, ClockOffset::ZERO)
    }

    #[must_use]
    pub(crate) fn of_rebased(luned: &str, host: &api::Host, offset: ClockOffset) -> Telling {
        let here = Seat {
            name: luned,
            id: MachineId::of(host.id),
            at: At::luned(luned),
            offset,
            agents: &host.agents,
            git_statuses: &host.git_statuses,
            pull_requests: &host.pull_requests,
            projects: host.projects.as_ref(),
            needs: &host.needs,
            launch_warnings: &host.launch_warnings,
        };
        let own = seated(&here, Reached::Reached);
        let mut bridged: Vec<Seated> = Vec::with_capacity(host.remotes.len());
        let mut named = HashSet::with_capacity(host.remotes.len());
        for remote in &host.remotes {
            let on = remote.destination.as_str();
            if on.is_empty() || on.contains(char::is_whitespace) || !named.insert(on) {
                continue;
            }
            let seat =
                |id, agents, git_statuses, pull_requests, projects, needs, launch_warnings| Seat {
                    name: on,
                    id,
                    at: At::bridged(luned, on),
                    offset,
                    agents,
                    git_statuses,
                    pull_requests,
                    projects,
                    needs,
                    launch_warnings,
                };
            match &remote.reached {
                Some(remote::Reached::Here(())) => {}
                Some(remote::Reached::Host(far)) => {
                    let seat = seat(
                        MachineId::of(far.id),
                        &far.agents,
                        &far.git_statuses,
                        &far.pull_requests,
                        far.projects.as_ref(),
                        &far.needs,
                        &far.launch_warnings,
                    );
                    bridged.push(seated(&seat, Reached::Reached));
                }
                Some(remote::Reached::Unreached(unreached)) => {
                    let since = unreached
                        .since
                        .and_then(|since| SystemTime::try_from(since).ok())
                        .map(|since| offset.rebase_system_time(since));
                    let why = Explained::plain(unreached.why.clone());
                    let seat = seat(None, &[], &[], &[], unreached.projects.as_ref(), &[], &[]);
                    bridged.push(seated(&seat, Reached::Unreached { why, since }));
                }
                Some(remote::Reached::Reaching(())) | None => {
                    let seat = seat(None, &[], &[], &[], None, &[], &[]);
                    bridged.push(seated(&seat, Reached::Reaching));
                }
            }
        }
        assert!(bridged.len() <= host.remotes.len());
        assert_eq!(own.machine.name, luned);
        assert_eq!(own.machine.at.on, None);
        Telling { own, bridged }
    }
}

enum AgentSeat {
    Unattached,
    Attached {
        terminal: Arc<TerminalKey>,
        seated: bool,
    },
}

struct NotedAgent {
    stamp: Stamp,
    seat: AgentSeat,
}

#[derive(Default)]
struct Noting {
    offset: ClockOffset,
    agents: Vec<NotedAgent>,
    at: HashMap<Spot, Stamp>,
}

impl Noting {
    fn of(seat: &Seat<'_>) -> Noting {
        let mut agents = Vec::with_capacity(seat.agents.len());
        let mut seats: HashMap<Spot, usize> = HashMap::with_capacity(seat.agents.len());
        for (index, agent) in seat.agents.iter().enumerate() {
            let stamp = marks::of_agent(agent, seat.offset);
            let agent_seat = match agent
                .terminal
                .as_ref()
                .and_then(|key| TerminalKey::of(seat.name, key).ok())
            {
                Some(terminal) => {
                    assert_eq!(terminal.machine_name(), seat.name);
                    seats
                        .entry(terminal.spot())
                        .and_modify(|seated| {
                            if agent.seat_rank() < seat.agents[*seated].seat_rank() {
                                *seated = index;
                            }
                        })
                        .or_insert(index);
                    AgentSeat::Attached {
                        terminal,
                        seated: false,
                    }
                }
                None => AgentSeat::Unattached,
            };
            agents.push(NotedAgent {
                stamp,
                seat: agent_seat,
            });
        }
        let mut at = HashMap::with_capacity(seats.len());
        let mut seated_count = 0usize;
        for (spot, index) in seats {
            if let AgentSeat::Attached { seated, .. } = &mut agents[index].seat {
                assert!(!*seated, "an agent sits in one terminal");
                *seated = true;
                seated_count += 1;
            }
            at.insert(spot, agents[index].stamp.clone());
        }
        assert_eq!(agents.len(), seat.agents.len());
        assert_eq!(seated_count, at.len());
        assert_eq!(
            !at.is_empty(),
            agents
                .iter()
                .any(|agent| matches!(agent.seat, AgentSeat::Attached { .. }))
        );
        Noting {
            offset: seat.offset,
            agents,
            at,
        }
    }

    fn has_terminals(&self) -> bool {
        !self.at.is_empty()
    }

    fn stamp(&self, key: &TerminalKey, told: Option<&rows::Told>) -> Option<Stamp> {
        match self.at.get(&key.spot()) {
            Some(stamp) => Some(stamp.clone()),
            None => told.and_then(|told| marks::of_shell(told, self.offset)),
        }
    }
}

fn seated(seat: &Seat<'_>, reached: Reached) -> Seated {
    let noting = Noting::of(seat);
    let (held, main_orchestrator) = held_of(seat, &noting);
    let placements = if noting.has_terminals() {
        Placements::of(seat.name, &held, main_orchestrator.as_ref())
    } else {
        Placements::empty(seat.name)
    };
    let mut usage = Vec::new();
    let agents: Vec<Agent> = seat
        .agents
        .iter()
        .zip(noting.agents)
        .map(|(agent, noted)| {
            let (row, reading) = agent_of(seat, &placements, agent, noted);
            if let (Some(harness), Some(reading)) = (row.harness, reading)
                && reading.has_windows()
            {
                usage.push((harness, reading));
            }
            row
        })
        .collect();
    let mut machine = Machine {
        name: seat.name.to_owned(),
        at: seat.at.clone(),
        reached,
        main_orchestrator,
        held,
        tally: Tally::default(),
    };
    marks::tallied(&mut machine);
    let needs = needs_of(&machine, seat.needs, seat.offset);
    let launch_warnings = launch_warnings_of(&machine.name, seat.launch_warnings);
    assert_eq!(agents.len(), seat.agents.len());
    Seated {
        id: seat.id,
        machine,
        agents,
        needs,
        launch_warnings,
        usage,
    }
}

fn launch_warnings_of(machine: &str, warnings: &[api::LaunchWarning]) -> Vec<LaunchWarning> {
    assert!(!machine.is_empty(), "a machine has a name");
    let kept: Vec<LaunchWarning> = launch_warnings::parse_all(warnings)
        .into_iter()
        .map(|warning| LaunchWarning {
            machine: machine.to_owned(),
            pid: warning.key().pid().get(),
            number: warning.key().number().get(),
            text: warning.into_text(),
        })
        .collect();
    assert!(kept.len() <= launch_warnings::MAX);
    kept
}

#[derive(Clone, Debug, PartialEq, Eq, uniffi::Record)]
pub struct Subscription {
    pub harness: Harness,
    pub windows: Vec<UsageWindow>,
}

#[derive(Clone, Debug, PartialEq, Eq, uniffi::Record)]
pub struct UsageWindow {
    pub label: String,
    pub used_permille: u16,
    pub resets_at: Option<SystemTime>,
}

fn subscriptions(usage: &[(Harness, &AgentUsage)]) -> Vec<Subscription> {
    let mut subscriptions = Vec::new();
    for harness in lune_domain::agent::Harness::ALL.map(Harness::from) {
        let readings = usage
            .iter()
            .filter_map(|&(kind, reading)| (kind == harness).then_some(reading));
        let windows = telemetry::freshest_windows(readings);
        if !windows.is_empty() {
            assert!(windows.len() <= telemetry::USAGE_WINDOWS_MAX);
            subscriptions.push(Subscription {
                harness,
                windows: windows
                    .into_iter()
                    .map(|window| UsageWindow {
                        label: window.label.as_str().to_owned(),
                        used_permille: window.used_permille.get(),
                        resets_at: window.resets_at,
                    })
                    .collect(),
            });
        }
    }
    assert!(subscriptions.len() <= lune_domain::agent::Harness::ALL.len());
    subscriptions
}

impl Model {
    pub(crate) fn assemble(
        machines: Vec<Machine>,
        mut inbox: Vec<Agent>,
        mut needs: Vec<Need>,
        launch_warnings: Vec<LaunchWarning>,
        usage: &[(Harness, &AgentUsage)],
    ) -> Model {
        inbox.sort_by_key(|agent| Reverse(agent.since));
        needs.sort_by_key(|need| Reverse(need.since));
        let mut flows: Vec<FlowEntry> = machines.iter().flat_map(flows_of).collect();
        flows.sort_by_cached_key(|entry| {
            let flow = &entry.flow;
            let up_next = flow.up_next.map(|number| (entry.machine.clone(), number));
            (
                flow.up_next.is_none(),
                up_next,
                flow.since.is_none(),
                flow.since,
            )
        });
        Model {
            machines,
            inbox,
            flows,
            needs,
            subscriptions: subscriptions(usage),
            launch_warnings,
        }
    }
}

fn project_orchestrators_of<'a>(
    machine: &str,
    projects: &'a [Project],
) -> HashMap<&'a str, Option<&'a Arc<TerminalKey>>> {
    assert!(!machine.is_empty(), "a machine has a name");
    let mut by_name: HashMap<&'a str, Option<&'a Arc<TerminalKey>>> =
        HashMap::with_capacity(projects.len());
    for project in projects {
        by_name.entry(project.tag.name.as_str()).or_insert_with(|| {
            let key = project
                .orchestrator
                .as_ref()
                .and_then(|pinned| pinned.view.key());
            if let Some(key) = key {
                assert_eq!(key.machine_name(), machine);
            }
            key
        });
    }
    assert!(by_name.len() <= projects.len());
    by_name
}

fn needs_of(machine: &Machine, needs: &[api::Need], offset: ClockOffset) -> Vec<Need> {
    let open: Vec<_> = lune_protocol::needs::open(needs).collect();
    if open.is_empty() {
        return Vec::new();
    }
    assert!(open.len() <= lune_protocol::needs::OPEN_MAX);
    let projects = match &machine.held {
        Held::Kept { projects } => projects.as_slice(),
        Held::Unkept { .. } | Held::Untold => &[],
    };
    let orchestrators = if !projects.is_empty()
        && open
            .iter()
            .any(|(_, need)| need.project != lune_protocol::needs::MAIN)
    {
        project_orchestrators_of(machine.name.as_str(), projects)
    } else {
        HashMap::new()
    };
    let resolved: Vec<Need> = open
        .into_iter()
        .map(|(id, need)| {
            let terminal = if need.project == lune_protocol::needs::MAIN {
                machine
                    .main_orchestrator
                    .as_ref()
                    .and_then(|pinned| pinned.view.key().cloned())
            } else {
                orchestrators
                    .get(need.project.as_str())
                    .copied()
                    .flatten()
                    .cloned()
            };
            if let Some(key) = &terminal {
                assert_eq!(key.machine_name(), machine.name);
            }
            Need {
                id: id.get(),
                machine: machine.name.clone(),
                project: need.project.clone(),
                what: need.what.clone(),
                action: need.action.clone(),
                since: need
                    .since
                    .and_then(|since| SystemTime::try_from(since).ok())
                    .map(|since| offset.rebase_system_time(since)),
                terminal,
            }
        })
        .collect();
    assert!(resolved.len() <= lune_protocol::needs::OPEN_MAX);
    resolved
}

const LEGACY_SHIP_LOG_NAME: &str = "Ship log";

fn flow_terminal(worktree: &Worktree, flow: &Flow) -> Option<FlowTerminal> {
    let mut has_log_metadata = false;
    let mut log = None;
    let mut legacy = None;
    let mut active = None;
    for view in &worktree.views {
        has_log_metadata |= view.ship_log.is_some();
        let Some(key) = view.key() else {
            continue;
        };
        if flow.active_view == Some(view.id) {
            active = Some((view, key));
            break;
        }
        match view.ship_log {
            Some(true) => {
                log.get_or_insert((view, key));
            }
            None if view.name.as_deref() == Some(LEGACY_SHIP_LOG_NAME) => {
                legacy.get_or_insert((view, key));
            }
            Some(false) | None => {}
        }
    }
    let fallback = if has_log_metadata { log } else { legacy };
    let (view, key) = active.or(fallback)?;
    Some(FlowTerminal {
        key: key.clone(),
        title: flow
            .title
            .as_deref()
            .unwrap_or_else(|| view.title_or(&worktree.name))
            .to_owned(),
    })
}

fn flows_of(machine: &Machine) -> Vec<FlowEntry> {
    let Held::Kept { projects } = &machine.held else {
        return Vec::new();
    };
    let mut flows = Vec::new();
    for project in projects {
        for worktree in project.holds.worktrees() {
            let WorktreeFlow::Active { flow } = &worktree.flow else {
                continue;
            };
            let terminal = flow_terminal(worktree, flow);
            if let Some(target) = &terminal {
                assert_eq!(target.key.machine_name(), machine.name);
            }
            flows.push(FlowEntry {
                machine: machine.name.clone(),
                project: project.tag.clone(),
                worktree: worktree.id,
                worktree_name: worktree.name.clone(),
                flow: flow.as_ref().clone(),
                terminal,
            });
        }
    }
    flows
}

fn held_of(seat: &Seat<'_>, noting: &Noting) -> (Held, Option<PinnedOrchestrator>) {
    let kept = match seat.projects.and_then(|projects| projects.held.as_ref()) {
        Some(projects::Held::Kept(kept)) => kept,
        Some(projects::Held::Unkept(why)) => return (Held::Unkept { why: why.clone() }, None),
        None => return (Held::Untold, None),
    };
    let listed = match rows::listed(&kept.projects) {
        Ok(listed) => listed,
        Err(why) => return (Held::Unkept { why }, None),
    };
    assert!(listed.len() <= lune_domain::projects::PROJECTS_MAX);
    let statuses = ParsedGitStatuses::of_api(seat.git_statuses);
    let checkouts: HashMap<&str, Checkout> = statuses
        .by_dir
        .iter()
        .filter_map(|(&dir, status)| match status {
            GitStatus::Checkout { head, .. } => {
                let checkout = Checkout {
                    branch: head.branch()?.as_str().to_owned(),
                    rebasing: matches!(head, Head::Rebasing { .. }),
                };
                Some((dir, checkout))
            }
            GitStatus::Outside | GitStatus::NoCheckout { .. } => None,
        })
        .collect();
    let pulls = ParsedPullRequests::of_api(seat.pull_requests);
    let conflicts: HashSet<&str> = pulls
        .by_dir
        .iter()
        .filter(|(_, pull)| pull.has_conflicts())
        .map(|(&dir, _)| dir)
        .collect();
    let mut main_orchestrator = None;
    let mut projects = Vec::with_capacity(listed.len());
    for it in listed.projects() {
        match project_of(
            seat.name,
            it,
            &checkouts,
            &conflicts,
            noting,
            main_orchestrator.is_some(),
        ) {
            BuiltProject::MainOnly(pinned) => {
                assert!(
                    main_orchestrator.replace(pinned).is_none(),
                    "at most one main orchestrator is pinned per machine"
                );
            }
            BuiltProject::Project {
                project,
                main_orchestrator: main_orch,
            } => {
                if let Some(pinned) = main_orch {
                    assert!(
                        main_orchestrator.replace(pinned).is_none(),
                        "at most one main orchestrator is pinned per machine"
                    );
                }
                projects.push(*project);
            }
        }
    }
    assert!(projects.len() <= listed.len());
    (Held::Kept { projects }, main_orchestrator)
}

enum BuiltProject {
    MainOnly(PinnedOrchestrator),
    Project {
        project: Box<Project>,
        main_orchestrator: Option<PinnedOrchestrator>,
    },
}

fn project_of(
    machine: &str,
    project: &rows::Project,
    checkouts: &HashMap<&str, Checkout>,
    conflicts: &HashSet<&str>,
    noting: &Noting,
    has_main: bool,
) -> BuiltProject {
    assert!(!machine.is_empty(), "a machine has a name");
    let id = project.id().get();
    let tag = ProjectTag {
        id,
        name: project.name().as_str().to_owned(),
        colour: project_colour::of(id).into(),
    };
    let mut main_orchestrator = None;
    let mut project_orchestrator = None;
    let mut take_pinned = |worktree: &mut Worktree| {
        let mut kept = Vec::with_capacity(worktree.views.len());
        for view in std::mem::take(&mut worktree.views) {
            if let Some(orchestrator) = view.orchestrator {
                let pinned = PinnedOrchestrator {
                    project: tag.clone(),
                    worktree: worktree.id,
                    worktree_name: worktree.name.clone(),
                    view,
                };
                match orchestrator.role {
                    OrchestratorRole::Main => {
                        assert!(
                            !has_main,
                            "rows::listed keeps at most one main orchestrator"
                        );
                        assert!(
                            main_orchestrator.replace(pinned).is_none(),
                            "rows::listed keeps at most one orchestrator per project"
                        );
                        assert!(
                            project_orchestrator.is_none(),
                            "rows::listed keeps at most one orchestrator per project"
                        );
                    }
                    OrchestratorRole::Project => {
                        assert!(
                            project_orchestrator.replace(pinned).is_none(),
                            "rows::listed keeps at most one orchestrator per project"
                        );
                        assert!(
                            main_orchestrator.is_none(),
                            "rows::listed keeps at most one orchestrator per project"
                        );
                    }
                }
            } else {
                kept.push(view);
            }
        }
        worktree.views = kept;
    };
    let holds = match project.holds() {
        rows::Holds::Folder(worktree)
        | rows::Holds::Scratch(worktree)
        | rows::Holds::Visit(worktree) => {
            let mut worktree = worktree_of(machine, worktree, checkouts, conflicts, noting);
            take_pinned(&mut worktree);
            if project_orchestrator.is_none()
                && worktree.views.is_empty()
                && matches!(worktree.flow, WorktreeFlow::None)
                && let Some(pinned) = main_orchestrator.take()
            {
                assert!(
                    pinned
                        .view
                        .orchestrator
                        .is_some_and(|orch| orch.role == OrchestratorRole::Main),
                    "a main-only project pins the main orchestrator"
                );
                return BuiltProject::MainOnly(pinned);
            }
            Holds::Folder { worktree }
        }
        rows::Holds::Clone {
            worktrees,
            unopened,
        } => {
            let worktrees = worktrees
                .iter()
                .map(|it| {
                    let mut worktree = worktree_of(machine, it, checkouts, conflicts, noting);
                    take_pinned(&mut worktree);
                    worktree
                })
                .collect();
            let unopened = match unopened {
                rows::Unopened::Listed(dirs) => Unopened::Listed {
                    subfolders: dirs
                        .iter()
                        .map(|dir| {
                            project.dir().subfolder(dir).map_or_else(
                                || dir.as_str().to_owned(),
                                |sub| sub.as_str().to_owned(),
                            )
                        })
                        .collect(),
                },
                rows::Unopened::Unlisted(why) => Unopened::Unlisted { why: why.clone() },
            };
            Holds::Clone {
                worktrees,
                unopened,
            }
        }
    };
    let built = Project {
        tag,
        dir: project.dir().as_str().to_owned(),
        missing: project.missing(),
        orchestrator: project_orchestrator,
        holds,
        tally: Tally::default(),
    };
    BuiltProject::Project {
        project: Box::new(built),
        main_orchestrator,
    }
}

fn worktree_of(
    machine: &str,
    worktree: &rows::Worktree,
    checkouts: &HashMap<&str, Checkout>,
    conflicts: &HashSet<&str>,
    noting: &Noting,
) -> Worktree {
    assert!(!machine.is_empty(), "a machine has a name");
    let folder = worktree.folder().as_str();
    let conflicting = conflicts.contains(folder);
    let seen = match worktree.seen() {
        lune_domain::projects::Seen::Missing => Seen::Missing,
        lune_domain::projects::Seen::Unread => Seen::Unread,
        lune_domain::projects::Seen::Read(lune_domain::projects::Stage::NoBranch) => Seen::NoBranch,
        lune_domain::projects::Seen::Read(lune_domain::projects::Stage::Working) => Seen::Working,
        lune_domain::projects::Seen::Read(lune_domain::projects::Stage::PullRequestOpen) => {
            Seen::PullRequestOpen { conflicting }
        }
        lune_domain::projects::Seen::Read(lune_domain::projects::Stage::ChecksFailing) => {
            Seen::ChecksFailing { conflicting }
        }
        lune_domain::projects::Seen::Read(lune_domain::projects::Stage::Merged) => Seen::Merged,
    };
    Worktree {
        id: worktree.id().get(),
        name: worktree.name().as_str().to_owned(),
        renamed: worktree.renamed(),
        folder: folder.to_owned(),
        checkout: checkouts.get(folder).cloned(),
        seen,
        views: worktree
            .terminals()
            .map(|it| view_of(machine, it, noting))
            .collect(),
        flow: match worktree.flow() {
            None => WorktreeFlow::None,
            Some(row) => WorktreeFlow::Active {
                flow: Box::new(flow_of_row(row, noting.offset)),
            },
        },
        tally: Tally::default(),
    }
}

fn flow_state_of(row: &rows::FlowRow) -> FlowState {
    use lune_domain::flows::FlowStatus;
    let state = match row.status {
        FlowStatus::Queued => FlowState::Queued,
        FlowStatus::Running if row.landing => FlowState::Landing,
        FlowStatus::Running | FlowStatus::StoppingForTakeOver => FlowState::Running,
        FlowStatus::WaitingInteractive => FlowState::WaitingInteractive,
        FlowStatus::Held { notice_dismissed } => FlowState::Held { notice_dismissed },
        FlowStatus::ConfirmMerge => FlowState::ConfirmMerge,
        FlowStatus::Paused { .. } if row.status.waits_for_github_limit() => {
            FlowState::WaitingForGithub
        }
        FlowStatus::Paused { .. } if row.status.waits_for_agent_quota() => {
            FlowState::WaitingForAgentQuota
        }
        FlowStatus::Paused {
            notice_dismissed, ..
        } => FlowState::Paused { notice_dismissed },
        FlowStatus::Merged => FlowState::Merged,
        FlowStatus::PrOpen => FlowState::ReadyToMerge,
        FlowStatus::Reviewed => FlowState::Reviewed,
    };
    assert_eq!(state.waits(), row.status.needs_you());
    state
}

fn flow_control_of(control: lune_domain::flows::FlowControl) -> FlowControl {
    match control {
        lune_domain::flows::FlowControl::Advance => FlowControl::Advance,
        lune_domain::flows::FlowControl::AutoRest => FlowControl::AutoRest,
        lune_domain::flows::FlowControl::Pause => FlowControl::Pause,
        lune_domain::flows::FlowControl::Resume => FlowControl::Resume,
        lune_domain::flows::FlowControl::RetryStep => FlowControl::RetryStep,
        lune_domain::flows::FlowControl::SkipStep => FlowControl::SkipStep,
        lune_domain::flows::FlowControl::TakeOver => FlowControl::TakeOver,
        lune_domain::flows::FlowControl::DismissNotice => FlowControl::DismissNotice,
        lune_domain::flows::FlowControl::Abort => FlowControl::Abort,
    }
}

fn flow_of_row(row: &rows::FlowRow, offset: ClockOffset) -> Flow {
    let state = flow_state_of(row);
    let controls = row.controls.iter().copied().map(flow_control_of).collect();
    let interactive = row.mode == lune_domain::flows::FlowMode::Interactive;
    let start_detail = row
        .start_after
        .as_ref()
        .map(DependencySummary::start_detail);
    let detail = row
        .detail
        .as_deref()
        .map(str::trim)
        .filter(|text| !text.is_empty() && start_detail.as_deref() != Some(*text))
        .map(str::to_owned);
    let flow = Flow {
        harness: row.harness.map(Into::into),
        harness_next: row.harness_next.map(|next| next.harness().into()),
        title: row.title.as_ref().map(ToString::to_string),
        flow_name: row.flow_name.as_str().to_owned(),
        progress: if row.badge.starts_with(&row.step.to_string()) {
            row.badge.clone()
        } else {
            format!("{} {} · {}", row.step, row.stage_label, row.badge)
        },
        active_view: row.active_view.map(ViewId::get),
        since: row.since.map(|at| offset.rebase_system_time(at)),
        badge: row.badge.clone(),
        state,
        detail,
        awaiting_idle: row.awaiting_idle.clone(),
        limit_resets_at: row.limit_resets_at.map(|at| offset.rebase_system_time(at)),
        controls,
        interactive,
        overnight: row.overnight,
        pending_land_hold: row.pending_land_hold.clone(),
        land_hold_editable: row.land_hold_editable,
        up_next: row.up_next.map(NonZeroU32::get),
        start_after: row.start_after.as_ref().map(|after| after.target.clone()),
        land_after: row.land_after.as_ref().map(LandAfter::from),
    };
    assert!(flow.controls.len() <= lune_domain::flows::FlowControl::ALL.len());
    assert!(
        flow.limit_resets_at.is_none()
            || matches!(
                flow.state,
                FlowState::WaitingForGithub | FlowState::WaitingForAgentQuota
            )
    );
    flow
}

pub(crate) fn flow_of(worktree: u64, said: &api::FlowSummary) -> Result<Flow, String> {
    let owner = WorktreeId::of(said.worktree).ok_or("flow has no worktree")?;
    if owner.get() != worktree {
        return Err(format!(
            "flow belongs to worktree {owner}, expected {worktree}"
        ));
    }
    let row = rows::FlowRow::of_api(said)?;
    Ok(flow_of_row(&row, ClockOffset::ZERO))
}

fn view_of(machine: &str, view: &rows::Terminal, noting: &Noting) -> View {
    assert!(!machine.is_empty(), "a machine has a name");
    let (found, topic, command, told) = match view.found() {
        rows::Found::Running {
            key,
            command,
            titled,
            told,
        } => (
            Found::Key {
                key: TerminalKey::from_domain(machine, *key),
            },
            titled
                .as_ref()
                .and_then(|titled| titled.topic.as_ref().map(|topic| topic.as_str().to_owned())),
            command.as_ref().map(|command| command.as_str().to_owned()),
            Some(told),
        ),
        rows::Found::Ended { key, titled } => (
            Found::Key {
                key: TerminalKey::from_domain(machine, *key),
            },
            titled
                .as_ref()
                .and_then(|titled| titled.topic.as_ref().map(|topic| topic.as_str().to_owned())),
            None,
            None,
        ),
        rows::Found::Unlisted(key) => (
            Found::Key {
                key: TerminalKey::from_domain(machine, *key),
            },
            None,
            None,
            None,
        ),
        rows::Found::Lost => (Found::Lost, None, None, None),
        rows::Found::Looking => (Found::Looking, None, None, None),
        rows::Found::Sleeping { harness, topic, .. } => (
            Found::Sleeping {
                harness: (*harness).into(),
            },
            topic.as_ref().map(|topic| topic.as_str().to_owned()),
            None,
            None,
        ),
    };
    assert_eq!(matches!(found, Found::Key { .. }), view.key().is_some());
    let stamp = match &found {
        Found::Key { key } => noting.stamp(key, told),
        Found::Lost
        | Found::Looking
        | Found::Sleeping { .. }
        | Found::Unread { .. }
        | Found::Untold => None,
    };
    let orchestrator = view.orchestrator().map(|orch| {
        let (pacing, last_pass) = match orch.status {
            Some(status) => (
                status.pacing,
                status
                    .last_pass
                    .map(|at| noting.offset.rebase_system_time(at)),
            ),
            None => (false, None),
        };
        Orchestrator {
            role: match orch.role {
                lune_domain::projects::Role::ProjectOrchestrator => OrchestratorRole::Project,
                lune_domain::projects::Role::MainOrchestrator => OrchestratorRole::Main,
            },
            pacing,
            last_pass,
        }
    });
    View {
        id: view.id().get(),
        found,
        name: view.name().map(|name| name.as_str().to_owned()),
        topic,
        command,
        folder: view.cwd().as_str().to_owned(),
        stamp,
        orchestrator,
        ship_log: view.ship_log_said(),
    }
}

#[derive(Clone, Copy)]
struct Placement<'a> {
    project: &'a ProjectTag,
    worktree: u64,
    worktree_name: &'a str,
    flow_title: Option<&'a str>,
}

fn flow_title_of<'a>(worktree: &'a Worktree, view: &View) -> Option<&'a str> {
    let WorktreeFlow::Active { flow } = &worktree.flow else {
        return None;
    };
    let runs_the_flow = flow.active_view == Some(view.id) || view.ship_log == Some(true);
    flow.title.as_deref().filter(|_| runs_the_flow)
}

impl Placement<'_> {
    fn to_placed(self) -> Placed {
        Placed {
            project: self.project.clone(),
            worktree: self.worktree,
            worktree_name: self.worktree_name.to_owned(),
        }
    }
}

struct Placements<'a> {
    machine: &'a str,
    by_spot: HashMap<Spot, Placement<'a>>,
}

impl<'a> Placements<'a> {
    fn empty(machine: &'a str) -> Placements<'a> {
        assert!(!machine.is_empty(), "a machine has a name");
        Placements {
            machine,
            by_spot: HashMap::new(),
        }
    }

    fn of(
        machine: &'a str,
        held: &'a Held,
        main_orchestrator: Option<&'a PinnedOrchestrator>,
    ) -> Placements<'a> {
        assert!(!machine.is_empty(), "a machine has a name");
        let capacity = usize::from(main_orchestrator.is_some())
            + match held {
                Held::Kept { projects } => projects
                    .iter()
                    .map(|project| {
                        usize::from(project.orchestrator.is_some())
                            + project
                                .holds
                                .worktrees()
                                .iter()
                                .map(|worktree| worktree.views.len())
                                .sum::<usize>()
                    })
                    .sum(),
                Held::Unkept { .. } | Held::Untold => 0,
            };
        let mut by_spot = HashMap::with_capacity(capacity);
        let mut record = |view: &View, placement: Placement<'a>| {
            if let Some(key) = view.key() {
                assert_eq!(key.machine_name(), machine);
                let previous = by_spot.insert(key.spot(), placement);
                assert!(
                    previous.is_none(),
                    "every view on a machine holds a distinct terminal key"
                );
            }
        };
        if let Some(main) = main_orchestrator {
            record(
                &main.view,
                Placement {
                    project: &main.project,
                    worktree: main.worktree,
                    worktree_name: main.worktree_name.as_str(),
                    flow_title: None,
                },
            );
        }
        if let Held::Kept { projects } = held {
            for project in projects {
                if let Some(orchestrator) = &project.orchestrator {
                    record(
                        &orchestrator.view,
                        Placement {
                            project: &project.tag,
                            worktree: orchestrator.worktree,
                            worktree_name: orchestrator.worktree_name.as_str(),
                            flow_title: None,
                        },
                    );
                }
                for worktree in project.holds.worktrees() {
                    for view in &worktree.views {
                        record(
                            view,
                            Placement {
                                project: &project.tag,
                                worktree: worktree.id,
                                worktree_name: worktree.name.as_str(),
                                flow_title: flow_title_of(worktree, view),
                            },
                        );
                    }
                }
            }
        }
        assert!(by_spot.len() <= capacity);
        Placements { machine, by_spot }
    }

    fn get(&self, terminal: &TerminalKey) -> Option<Placement<'_>> {
        assert_eq!(terminal.machine_name(), self.machine);
        self.by_spot.get(&terminal.spot()).copied()
    }
}

fn agent_of(
    seat: &Seat<'_>,
    placements: &Placements<'_>,
    agent: &api::Agent,
    noted: NotedAgent,
) -> (Agent, Option<AgentUsage>) {
    let (terminal, placed, seated) = match noted.seat {
        AgentSeat::Attached { terminal, seated } => {
            assert_eq!(terminal.machine_name(), seat.name);
            let placed = placements.get(&terminal);
            (Some(terminal), placed, seated)
        }
        AgentSeat::Unattached => (None, None, false),
    };
    let mut usage = agent
        .telemetry
        .as_ref()
        .and_then(|telemetry| telemetry.usage.as_ref())
        .and_then(AgentUsage::of_api);
    if let Some(usage) = usage.as_mut() {
        usage.rebase(seat.offset);
    }
    let row = Agent {
        machine: seat.name.to_owned(),
        pid: agent.pid,
        started_at: agent
            .started_at
            .and_then(|at| SystemTime::try_from(at).ok())
            .map(|at| seat.offset.rebase_system_time(at)),
        harness: lune_domain::agent::Harness::said(agent.harness)
            .ok()
            .map(Into::into),
        session_cost_micro_usd: usage.as_ref().and_then(AgentUsage::session_cost_micro_usd),
        terminal,
        name: name_of(agent),
        flow_title: placed
            .and_then(|placed| placed.flow_title)
            .map(str::to_owned),
        placed: placed.map(Placement::to_placed),
        status: status_of(agent),
        mark: noted.stamp.mark,
        since: noted.stamp.since,
        seated,
    };
    (row, usage)
}

fn name_of(agent: &api::Agent) -> String {
    let given = agent.name.as_ref().and_then(api::Name::given);
    let topic = || agent.live_topic();
    let auto = || agent.name.as_ref().and_then(api::Name::auto);
    let folder = || agent.cwd.rsplit('/').find(|part| !part.is_empty());
    let name = given
        .or_else(topic)
        .or_else(auto)
        .or_else(folder)
        .unwrap_or(agent.cwd.as_str())
        .to_owned();
    if !agent.cwd.is_empty() {
        assert!(
            !name.is_empty(),
            "an agent with a cwd gets a non-empty name"
        );
    }
    name
}

fn status_of(agent: &api::Agent) -> Status {
    match AgentStatus::of_api(agent) {
        AgentStatus::Working => Status::Busy,
        AgentStatus::Idle => Status::Idle,
        AgentStatus::Stopped => Status::Stopped,
        AgentStatus::Done { message } => Status::Done {
            message: message.map(Into::into),
        },
        AgentStatus::Error { message } => Status::Error {
            message: message.map(Into::into),
        },
        AgentStatus::Shell => Status::Shell,
        AgentStatus::Blocked { reason, message } => Status::Waiting {
            why: why_of(reason),
            message: message.map(Into::into),
        },
        AgentStatus::Other(said) => Status::Other { said: said.into() },
        AgentStatus::Unreported => Status::Untold,
    }
}

fn why_of(reason: BlockedReason) -> Why {
    match reason {
        BlockedReason::Permission => Why::Permission,
        BlockedReason::Question => Why::Input,
        BlockedReason::Auth => Why::Auth,
        BlockedReason::Dialog => Why::Dialog,
        BlockedReason::Other(said) => Why::Other { said: said.into() },
        BlockedReason::Unspecified => Why::Untold,
    }
}

#[cfg(test)]
mod tests {
    use std::time::{Duration, UNIX_EPOCH};

    use lune_protocol::shell::{Doing, Ending, Front};
    use prost_types::Timestamp;

    use super::*;
    use crate::api::project::clone;
    use crate::api::{project, terminal, worktree};
    use crate::gather::{Watched, gathered};
    use crate::marks::{Visit, Visits};

    fn told(luned: &str, host: &api::Host) -> Model {
        visited(luned, host, &[])
    }

    fn visited(luned: &str, host: &api::Host, visits: &[Visit]) -> Model {
        gathered(
            &[Watched {
                luned: luned.to_owned(),
                reached: Reached::Reached,
                known: None,
                telling: Some(Arc::new(Telling::of(luned, host))),
            }],
            &Visits::kept(visits.to_vec()),
        )
    }

    fn try_view(machine: &str, terminal: &api::Terminal) -> Result<View, String> {
        let mut terminal = terminal.clone();
        if terminal.id == 0 {
            terminal.id = 1;
        }
        if terminal.folder.is_empty() {
            terminal.folder = "/w/lune".to_owned();
        }
        let project = api::Project {
            id: 1,
            name: "lune".to_owned(),
            dir: "/w/lune".to_owned(),
            holds: Some(project::Holds::Folder(api::Worktree {
                id: 1,
                name: "lune".to_owned(),
                folder: "/w/lune".to_owned(),
                seen: Some(worktree::Seen::Unread(())),
                terminals: vec![terminal],
                ..api::Worktree::default()
            })),
            ..api::Project::default()
        };
        let listed = rows::listed(&[project])?;
        let parsed = listed.projects()[0].worktrees()[0]
            .terminals()
            .next()
            .expect("the terminal was parsed");
        Ok(view_of(machine, parsed, &Noting::default()))
    }

    fn view(machine: &str, terminal: &api::Terminal) -> View {
        try_view(machine, terminal).expect("valid terminal")
    }

    fn key(id: u32) -> api::TerminalKey {
        api::TerminalKey {
            id,
            made_at: Some(Timestamp {
                seconds: 1_700_000_000,
                nanos: 7,
            }),
        }
    }

    fn agent(pid: u32, status: api::Status, since: i64, terminal: Option<u32>) -> api::Agent {
        let reported_status = match status {
            api::Status::Busy => Some(api::agent::ReportedStatus::Working(())),
            api::Status::Idle => Some(api::agent::ReportedStatus::Idle(())),
            api::Status::Stopped => Some(api::agent::ReportedStatus::Stopped(())),
            api::Status::Done => Some(api::agent::ReportedStatus::Done(api::DoneStatus {
                message: None,
            })),
            api::Status::Waiting => Some(api::agent::ReportedStatus::Blocked(api::BlockedStatus {
                reason: Some(api::blocked_status::Reason::Known(
                    api::WaitingFor::PermissionPrompt.into(),
                )),
                message: None,
            })),
            api::Status::Error => Some(api::agent::ReportedStatus::Error(api::ErrorStatus {
                message: None,
            })),
            api::Status::Shell => Some(api::agent::ReportedStatus::Shell(())),
            api::Status::Unspecified => None,
        };
        api::Agent {
            pid,
            cwd: format!("/w/lune/agent-{pid}"),
            status_since: Some(Timestamp {
                seconds: since,
                nanos: 0,
            }),
            terminal: terminal.map(key),
            reported_status,
            ..api::Agent::default()
        }
    }

    fn kept(projects: Vec<api::Project>) -> api::Projects {
        let kept = projects::Kept {
            projects,
            version: None,
        };
        api::Projects {
            held: Some(projects::Held::Kept(kept)),
        }
    }

    fn clone_of(worktrees: Vec<api::Worktree>) -> api::Project {
        let clone = project::Clone {
            worktrees,
            listing: None,
        };
        api::Project {
            id: 1,
            name: "lune".to_owned(),
            dir: "/w/lune".to_owned(),
            holds: Some(project::Holds::Clone(clone)),
            ..api::Project::default()
        }
    }

    fn worktree_with(id: u64, name: &str, terminal: u32) -> api::Worktree {
        let view = api::Terminal {
            id: u64::from(terminal) + 100,
            state: Some(terminal::State::Running(terminal::Running {
                key: Some(key(terminal)),
                ..terminal::Running::default()
            })),
            folder: format!("/w/lune/{name}"),
            ..api::Terminal::default()
        };
        api::Worktree {
            id,
            name: name.to_owned(),
            folder: format!("/w/lune/{name}"),
            seen: Some(worktree::Seen::Unread(())),
            terminals: vec![view],
            ..api::Worktree::default()
        }
    }

    fn here(model: &Model) -> &Held {
        let machine = &model.machines[0];
        assert_eq!(machine.at, At::luned("nixos"));
        &machine.held
    }

    fn paused(worktree: u64) -> api::FlowSummary {
        api::FlowSummary {
            worktree,
            title: None,
            flow_name: "default".to_owned(),
            mode: api::FlowMode::Unattended.into(),
            harness: api::Harness::ClaudeCode.into(),
            harness_next: None,
            step_number: 2,
            step_total: 4,
            stage_label: "illegal-states".to_owned(),
            badge: "paused".to_owned(),
            detail: Some("working tree has uncommitted changes".to_owned()),
            active_view: Some(109),
            resume_session: Some("sess-123".to_owned()),
            controls: vec![
                api::FlowControl::Resume.into(),
                api::FlowControl::TakeOver.into(),
                api::FlowControl::Abort.into(),
            ],
            past_steps: Vec::new(),
            stage_skills: vec!["make-illegal-states-unrepresentable".to_owned()],
            status: Some(api::flow_summary::Status::Paused(api::FlowPausedStatus {
                reason: api::FlowPauseReason::DirtyTree.into(),
                taken_over: false,
                notice_dismissed: false,
                limit_resets_at_secs: None,
                awaiting_idle: None,
            })),
            effort: None,
            step_limits: None,
            landing: false,
            overnight: false,
            pending_land_hold: None,
            land_hold_editable: false,
            up_next: None,
            start_after: None,
            land_after: None,
            stage_kind: None,
            place: None,
            label: None,
            since_secs: None,
            harness_reason: None,
        }
    }

    #[test]
    fn the_inbox_puts_the_agent_whose_status_changed_last_on_top_whatever_it_does() {
        let host = api::Host {
            agents: vec![
                agent(1, api::Status::Busy, 10, None),
                agent(2, api::Status::Waiting, 30, None),
                agent(3, api::Status::Idle, 5, None),
                agent(4, api::Status::Waiting, 20, None),
                api::Agent {
                    status_since: None,
                    ..agent(5, api::Status::Waiting, 0, None)
                },
            ],
            ..api::Host::default()
        };
        let model = told("nixos", &host);
        let names: Vec<&str> = model
            .inbox
            .iter()
            .map(|agent| agent.name.as_str())
            .collect();
        assert_eq!(
            names,
            ["agent-2", "agent-4", "agent-1", "agent-3", "agent-5"]
        );
        assert_eq!(
            model.inbox[0].status,
            Status::Waiting {
                why: Why::Permission,
                message: None
            }
        );
    }

    #[test]
    fn every_row_names_its_machine_the_watched_one_included() {
        let mut flowing = worktree_with(5, "fix", 9);
        flowing.flow = Some(paused(5));
        let far = remote::Host {
            agents: vec![agent(7, api::Status::Busy, 3, None)],
            ..remote::Host::default()
        };
        let host = api::Host {
            agents: vec![agent(1, api::Status::Waiting, 9, Some(9))],
            projects: Some(kept(vec![clone_of(vec![flowing])])),
            remotes: vec![api::Remote {
                destination: "lorenzo@mac".to_owned(),
                reached: Some(remote::Reached::Host(far)),
            }],
            ..api::Host::default()
        };
        let model = told("nixos", &host);
        let rows: Vec<&str> = model
            .inbox
            .iter()
            .map(|agent| agent.machine.as_str())
            .collect();
        assert_eq!(rows, ["nixos", "lorenzo@mac"]);
        let flows: Vec<(&str, &str)> = model
            .flows
            .iter()
            .map(|flow| (flow.machine.as_str(), flow.worktree_name.as_str()))
            .collect();
        assert_eq!(flows, [("nixos", "fix")]);
        let machines: Vec<(&str, &At)> = model
            .machines
            .iter()
            .map(|it| (it.name.as_str(), &it.at))
            .collect();
        let bridged = At::bridged("nixos", "lorenzo@mac");
        assert_eq!(
            machines,
            [("nixos", &At::luned("nixos")), ("lorenzo@mac", &bridged)]
        );
    }

    #[test]
    fn a_luned_tells_each_machine_once_under_a_name_of_its_own() {
        let remote = |destination: &str| api::Remote {
            destination: destination.to_owned(),
            reached: Some(remote::Reached::Reaching(())),
        };
        let host = api::Host {
            remotes: vec![
                remote("mac"),
                remote(""),
                remote("nixos"),
                remote("mac"),
                remote("two words"),
                remote("vps"),
            ],
            ..api::Host::default()
        };
        let telling = Telling::of("nixos", &host);
        let bridged: Vec<&str> = telling
            .bridged
            .iter()
            .map(|it| it.machine.name.as_str())
            .collect();
        assert_eq!(bridged, ["mac", "nixos", "vps"]);
        let model = told("nixos", &host);
        let machines: Vec<&str> = model.machines.iter().map(|it| it.name.as_str()).collect();
        assert_eq!(
            machines,
            ["nixos", "mac", "vps"],
            "with no id told, a destination that is the luned's name is the luned"
        );
    }

    #[test]
    fn a_telling_holds_the_id_its_luned_and_each_machine_it_reaches_told() {
        let far = |id| {
            Some(remote::Reached::Host(remote::Host {
                id,
                ..remote::Host::default()
            }))
        };
        let remote = |destination: &str, reached| api::Remote {
            destination: destination.to_owned(),
            reached,
        };
        let host = api::Host {
            id: 7,
            remotes: vec![
                remote("mac", far(9)),
                remote("old", far(0)),
                remote("down", Some(remote::Reached::Reaching(()))),
            ],
            ..api::Host::default()
        };
        let telling = Telling::of("nixos", &host);
        assert_eq!(telling.id(), Some(7));
        let ids: Vec<Option<u64>> = telling
            .bridged
            .iter()
            .map(|it| it.id.map(MachineId::get))
            .collect();
        assert_eq!(ids, [Some(9), None, None]);
        assert_eq!(Telling::of("nixos", &api::Host::default()).id(), None);
    }

    #[test]
    fn a_terminal_and_its_machine_keep_their_names_when_the_route_to_them_changes() {
        let agents = vec![agent(1, api::Status::Waiting, 9, Some(9))];
        let projects = Some(kept(vec![clone_of(vec![worktree_with(5, "fix", 9)])]));
        let own = api::Host {
            agents: agents.clone(),
            projects: projects.clone(),
            ..api::Host::default()
        };
        let bridge = api::Host {
            remotes: vec![api::Remote {
                destination: "lorenzo@nixos".to_owned(),
                reached: Some(remote::Reached::Host(remote::Host {
                    agents,
                    projects,
                    ..remote::Host::default()
                })),
            }],
            ..api::Host::default()
        };
        let watched = |luned: &str, reached: Reached, host: &api::Host| Watched {
            luned: luned.to_owned(),
            reached,
            known: None,
            telling: Some(Arc::new(Telling::of(luned, host))),
        };
        let lost = Reached::Unreached {
            why: Explained::plain("luned is out of reach"),
            since: None,
        };
        let direct = gathered(
            &[
                watched("nixos", Reached::Reached, &own),
                watched("mac", Reached::Reached, &bridge),
            ],
            &Visits::default(),
        );
        let through = gathered(
            &[
                watched("nixos", lost, &own),
                watched("mac", Reached::Reached, &bridge),
            ],
            &Visits::default(),
        );
        assert_eq!(direct.machines[0].at, At::luned("nixos"));
        assert_eq!(through.machines[0].at, At::bridged("mac", "lorenzo@nixos"));
        assert_eq!(through.machines[0].reached, Reached::Reached);
        assert_eq!(direct.machines[0].name, through.machines[0].name);
        assert_eq!(direct.machines[0].held, through.machines[0].held);
        assert_eq!(direct.inbox, through.inbox);
        let key = direct.inbox[0].terminal.as_ref().unwrap();
        assert_eq!(key.machine(), "nixos");
        let Held::Kept { projects } = &through.machines[0].held else {
            panic!("the projects are kept");
        };
        assert_eq!(projects[0].holds.worktrees()[0].views[0].key(), Some(key));
    }

    #[test]
    fn all_flows_use_their_own_age_and_only_waiting_flows_count() {
        let flowing = |id: u64, name: &str, terminal: u32, status: api::flow_summary::Status| {
            let mut worktree = worktree_with(id, name, terminal);
            worktree.flow = Some(api::FlowSummary {
                status: Some(status),
                since_secs: (id != 1).then_some(id * 10),
                landing: id == 3,
                ..paused(id)
            });
            worktree
        };
        let worktrees = vec![
            flowing(
                1,
                "quiet",
                11,
                api::flow_summary::Status::Paused(api::FlowPausedStatus {
                    reason: api::FlowPauseReason::DirtyTree.into(),
                    taken_over: false,
                    notice_dismissed: false,
                    limit_resets_at_secs: None,
                    awaiting_idle: None,
                }),
            ),
            flowing(2, "old", 12, api::flow_summary::Status::ConfirmMerge(())),
            flowing(3, "running", 13, api::flow_summary::Status::Running(())),
            flowing(
                4,
                "new",
                14,
                api::flow_summary::Status::WaitingInteractive(()),
            ),
            flowing(5, "merged", 15, api::flow_summary::Status::Merged(())),
        ];
        let host = api::Host {
            agents: vec![
                agent(1, api::Status::Idle, 20, Some(12)),
                agent(2, api::Status::Busy, 90, Some(13)),
                agent(3, api::Status::Waiting, 40, Some(14)),
                agent(4, api::Status::Idle, 30, Some(14)),
            ],
            projects: Some(kept(vec![clone_of(worktrees)])),
            ..api::Host::default()
        };
        let model = told("nixos", &host);
        let flows: Vec<_> = model
            .flows
            .iter()
            .map(|entry| (entry.worktree_name.as_str(), entry.flow.state.waits()))
            .collect();
        assert_eq!(
            flows,
            [
                ("old", true),
                ("running", false),
                ("new", true),
                ("merged", false),
                ("quiet", true)
            ]
        );
        let running = &model.flows[1];
        assert_eq!(running.flow.state, FlowState::Landing);
        assert_eq!(
            running.flow.since,
            Some(UNIX_EPOCH + Duration::from_secs(30))
        );
        assert_eq!(model.flows[4].flow.since, None);
        assert!(running.terminal.is_none());
    }

    #[test]
    fn a_flow_opens_only_its_active_view_using_the_displayed_machine_name() {
        let mut tree = worktree_with(5, "fix", 11);
        tree.terminals[0].ship_log = Some(true);
        tree.terminals[0].name = Some("Ship log".to_owned());
        tree.terminals.extend(worktree_with(5, "fix", 9).terminals);
        tree.terminals[1].name = Some("claude".to_owned());
        tree.flow = Some(paused(5));
        let host = api::Host {
            remotes: vec![api::Remote {
                destination: "me@desk".to_owned(),
                reached: Some(remote::Reached::Host(remote::Host {
                    projects: Some(kept(vec![clone_of(vec![tree])])),
                    ..remote::Host::default()
                })),
            }],
            ..api::Host::default()
        };
        let model = gathered(
            &[
                Watched {
                    luned: "desk".to_owned(),
                    reached: Reached::Reaching,
                    known: None,
                    telling: None,
                },
                Watched {
                    luned: "mac".to_owned(),
                    reached: Reached::Reached,
                    known: None,
                    telling: Some(Arc::new(Telling::of("mac", &host))),
                },
            ],
            &Visits::default(),
        );
        let entry = &model.flows[0];
        assert_eq!(entry.machine, "desk");
        assert_eq!(entry.flow.active_view, Some(109));
        assert_eq!(entry.flow.progress, "2/4 illegal-states · paused");
        let target = entry.terminal.as_ref().unwrap();
        assert_eq!(target.key, TerminalKey::of("desk", &key(9)).unwrap());
        assert_eq!(target.title, "claude");
    }

    #[test]
    fn a_flow_falls_back_to_its_persistent_ship_log_when_active_view_is_absent_or_unmatched() {
        let mut ship_log_term = on(11, None);
        ship_log_term.ship_log = Some(true);
        ship_log_term.name = Some("Ship log".to_owned());
        let mut tree = worktree_with(5, "fix", 7);
        tree.terminals[0].ship_log = Some(false);
        tree.terminals.push(ship_log_term);

        for (active_view, status, landing) in [
            (None, api::flow_summary::Status::Queued(()), false),
            (None, api::flow_summary::Status::Running(()), true),
            (None, api::flow_summary::Status::ConfirmMerge(()), false),
            (None, api::flow_summary::Status::Merged(()), false),
            (
                None,
                api::flow_summary::Status::Paused(api::FlowPausedStatus {
                    reason: api::FlowPauseReason::DirtyTree.into(),
                    taken_over: false,
                    notice_dismissed: false,
                    limit_resets_at_secs: None,
                    awaiting_idle: None,
                }),
                false,
            ),
            (Some(999), api::flow_summary::Status::Running(()), false),
        ] {
            let mut case_tree = tree.clone();
            case_tree.flow = Some(api::FlowSummary {
                active_view,
                status: Some(status),
                landing,
                ..paused(5)
            });
            let host = api::Host {
                projects: Some(kept(vec![clone_of(vec![case_tree])])),
                ..api::Host::default()
            };
            let model = told("nixos", &host);
            let Held::Kept { projects } = here(&model) else {
                panic!("the projects are kept");
            };
            let views = &projects[0].holds.worktrees()[0].views;
            assert_eq!(views[0].ship_log, Some(false));
            assert_eq!(views[1].ship_log, Some(true));

            let entry = &model.flows[0];
            let target = entry.terminal.as_ref().unwrap();
            assert_eq!(target.key, TerminalKey::of("nixos", &key(11)).unwrap());
            assert_eq!(target.title, "Ship log");
        }
    }

    #[test]
    fn a_flow_s_title_leads_its_row_its_terminal_and_its_agent_in_the_inbox() {
        let mut log = on(11, None);
        log.ship_log = Some(true);
        let mut tree = worktree_with(5, "issue-662", 7);
        tree.terminals.push(log);
        let titled = |title: Option<&str>| {
            let mut tree = tree.clone();
            tree.flow = Some(api::FlowSummary {
                title: title.map(str::to_owned),
                active_view: None,
                status: Some(api::flow_summary::Status::Running(())),
                controls: Vec::new(),
                ..paused(5)
            });
            let host = api::Host {
                projects: Some(kept(vec![clone_of(vec![tree])])),
                agents: vec![
                    agent(1, api::Status::Waiting, 100, Some(11)),
                    agent(2, api::Status::Waiting, 90, Some(7)),
                ],
                ..api::Host::default()
            };
            told("nixos", &host)
        };

        let model = titled(Some("Cache proofs\u{1b}[2J\nbetween   runs"));
        let shown = "Cache proofs[2J between runs";
        let entry = &model.flows[0];
        assert_eq!(entry.flow.title.as_deref(), Some(shown));
        assert_eq!(entry.worktree_name, "issue-662");
        assert_eq!(entry.terminal.as_ref().unwrap().title, shown);
        let flow_title_of = |model: &Model, pid: u32| {
            let mut inbox = model.inbox.iter();
            let row = inbox.find(|row| row.pid == pid).expect("the agent's row");
            assert_eq!(row.placed.as_ref().unwrap().worktree_name, "issue-662");
            row.flow_title.clone()
        };
        assert_eq!(flow_title_of(&model, 1).as_deref(), Some(shown));
        assert_eq!(
            flow_title_of(&model, 2),
            None,
            "an agent of yours beside the flow keeps its own name"
        );

        for untitled in [None, Some(" \n\t ")] {
            let model = titled(untitled);
            assert_eq!(model.flows[0].flow.title, None);
            assert_eq!(flow_title_of(&model, 1), None);
        }
    }

    #[test]
    fn a_flow_falls_back_to_legacy_ship_log_name_only_without_explicit_ship_log_views() {
        let mut legacy = on(12, None);
        legacy.name = Some("Ship log".to_owned());
        let mut tree = worktree_with(5, "fix", 7);
        tree.terminals.push(legacy.clone());
        tree.flow = Some(api::FlowSummary {
            active_view: None,
            status: Some(api::flow_summary::Status::Queued(())),
            ..paused(5)
        });
        let host = api::Host {
            projects: Some(kept(vec![clone_of(vec![tree])])),
            ..api::Host::default()
        };
        let model = told("nixos", &host);
        let entry = &model.flows[0];
        let target = entry.terminal.as_ref().unwrap();
        assert_eq!(target.key, TerminalKey::of("nixos", &key(12)).unwrap());
        assert_eq!(target.title, "Ship log");

        let lost_ship_log = api::Terminal {
            id: 113,
            folder: "/w/lune/fix".to_owned(),
            name: Some("Ship log".to_owned()),
            state: Some(terminal::State::StateLost(())),
            ship_log: Some(true),
            ..api::Terminal::default()
        };
        let mut tree_with_lost = worktree_with(5, "fix", 7);
        tree_with_lost.terminals.push(lost_ship_log);
        tree_with_lost.terminals.push(legacy);
        tree_with_lost.flow = Some(api::FlowSummary {
            active_view: None,
            status: Some(api::flow_summary::Status::Queued(())),
            ..paused(5)
        });
        let host = api::Host {
            projects: Some(kept(vec![clone_of(vec![tree_with_lost])])),
            ..api::Host::default()
        };
        let model = told("nixos", &host);
        let entry = &model.flows[0];
        assert!(entry.terminal.is_none());
    }

    #[test]
    fn a_named_terminal_cannot_override_an_explicit_non_log_marker() {
        let mut tree = worktree_with(5, "fix", 7);
        tree.terminals[0].name = Some("Ship log".to_owned());
        tree.terminals[0].ship_log = Some(false);
        tree.flow = Some(api::FlowSummary {
            active_view: None,
            ..paused(5)
        });
        let host = api::Host {
            projects: Some(kept(vec![clone_of(vec![tree])])),
            ..api::Host::default()
        };
        assert!(told("nixos", &host).flows[0].terminal.is_none());
    }

    #[test]
    fn a_flow_with_no_active_or_ship_log_terminal_has_no_terminal_and_uses_worktree_name_for_unnamed_views()
     {
        let mut unnamed_tree = worktree_with(5, "fix", 9);
        unnamed_tree.flow = Some(paused(5));
        let host = api::Host {
            projects: Some(kept(vec![clone_of(vec![unnamed_tree])])),
            ..api::Host::default()
        };
        let model = told("nixos", &host);
        let entry = &model.flows[0];
        let target = entry.terminal.as_ref().unwrap();
        assert_eq!(target.key, TerminalKey::of("nixos", &key(9)).unwrap());
        assert_eq!(target.title, "fix");

        let mut no_terminal_tree = worktree_with(5, "fix", 7);
        no_terminal_tree.flow = Some(api::FlowSummary {
            active_view: None,
            status: Some(api::flow_summary::Status::Queued(())),
            ..paused(5)
        });
        let host = api::Host {
            projects: Some(kept(vec![clone_of(vec![no_terminal_tree])])),
            ..api::Host::default()
        };
        let model = told("nixos", &host);
        let entry = &model.flows[0];
        assert!(entry.terminal.is_none());
    }

    #[test]
    fn a_malformed_flow_never_offers_controls_for_the_enclosing_worktree() {
        let mut summary = paused(5);
        summary.active_view = None;
        assert!(flow_of(5, &summary).unwrap().active_view.is_none());
        assert!(flow_of(0, &paused(0)).is_err());
        let invalid = [
            paused(6),
            api::FlowSummary {
                active_view: Some(0),
                ..paused(5)
            },
            api::FlowSummary {
                since_secs: Some(u64::MAX),
                ..paused(5)
            },
            api::FlowSummary {
                step_number: 5,
                ..paused(5)
            },
        ];
        for flow in invalid {
            let mut tree = worktree_with(5, "fix", 9);
            tree.flow = Some(flow);
            let host = api::Host {
                projects: Some(kept(vec![clone_of(vec![tree])])),
                ..api::Host::default()
            };
            let model = told("nixos", &host);
            assert_eq!(model.flows, []);
            assert!(
                matches!(here(&model), Held::Unkept { .. }),
                "malformed flow rejects host: {:?}",
                here(&model)
            );
        }
    }

    #[test]
    fn a_rate_limited_flow_waits_only_when_taken_over() {
        for taken_over in [false, true] {
            let mut summary = paused(5);
            summary.status = Some(api::flow_summary::Status::Paused(api::FlowPausedStatus {
                reason: api::FlowPauseReason::GithubRateLimited.into(),
                taken_over,
                notice_dismissed: false,
                limit_resets_at_secs: (!taken_over).then_some(1_700_000_000),
                awaiting_idle: None,
            }));
            summary
                .controls
                .push(api::FlowControl::DismissNotice.into());
            let parsed = flow_of(5, &summary).unwrap();
            assert_eq!(parsed.state.waits(), taken_over);
            assert_eq!(parsed.state == FlowState::WaitingForGithub, !taken_over);
            assert_eq!(
                parsed.limit_resets_at,
                (!taken_over).then_some(UNIX_EPOCH + Duration::from_secs(1_700_000_000))
            );
        }

        let mut taken_over_with_reset = paused(5);
        taken_over_with_reset.status =
            Some(api::flow_summary::Status::Paused(api::FlowPausedStatus {
                reason: api::FlowPauseReason::GithubRateLimited.into(),
                taken_over: true,
                notice_dismissed: false,
                limit_resets_at_secs: Some(1_700_000_000),
                awaiting_idle: None,
            }));
        assert!(flow_of(5, &taken_over_with_reset).is_err());

        let mut dirty_with_reset = paused(5);
        dirty_with_reset.status = Some(api::flow_summary::Status::Paused(api::FlowPausedStatus {
            reason: api::FlowPauseReason::DirtyTree.into(),
            taken_over: false,
            notice_dismissed: false,
            limit_resets_at_secs: Some(1_700_000_000),
            awaiting_idle: None,
        }));
        assert!(flow_of(5, &dirty_with_reset).is_err());

        for (reason, expected) in [
            (
                api::FlowPauseReason::GithubRateLimited,
                FlowState::WaitingForGithub,
            ),
            (
                api::FlowPauseReason::AgentQuotaLimited,
                FlowState::WaitingForAgentQuota,
            ),
        ] {
            let mut dismissed_wait = paused(5);
            dismissed_wait.status =
                Some(api::flow_summary::Status::Paused(api::FlowPausedStatus {
                    reason: reason.into(),
                    taken_over: false,
                    notice_dismissed: true,
                    limit_resets_at_secs: Some(1_700_000_000),
                    awaiting_idle: None,
                }));
            let parsed = flow_of(5, &dismissed_wait).unwrap();
            assert_eq!(parsed.state, expected);
            assert_eq!(
                parsed.limit_resets_at,
                Some(UNIX_EPOCH + Duration::from_secs(1_700_000_000))
            );
            dismissed_wait
                .controls
                .push(api::FlowControl::DismissNotice.into());
            assert!(flow_of(5, &dismissed_wait).is_err());
        }
    }

    #[test]
    fn an_agent_quota_limited_flow_waits_only_when_taken_over() {
        for taken_over in [false, true] {
            let mut summary = paused(5);
            summary.badge = "agent quota limit".to_owned();
            summary.detail =
                Some("waiting for agent quota until 18:20 UTC: 5-hour limit reached".to_owned());
            summary.status = Some(api::flow_summary::Status::Paused(api::FlowPausedStatus {
                reason: api::FlowPauseReason::AgentQuotaLimited.into(),
                taken_over,
                notice_dismissed: false,
                limit_resets_at_secs: None,
                awaiting_idle: None,
            }));
            summary.controls = vec![
                api::FlowControl::RetryStep.into(),
                api::FlowControl::Resume.into(),
                api::FlowControl::Pause.into(),
                api::FlowControl::DismissNotice.into(),
                api::FlowControl::Abort.into(),
            ];
            let flow = flow_of(5, &summary).unwrap();
            assert_eq!(flow.state.waits(), taken_over);
            assert_eq!(flow.state == FlowState::WaitingForAgentQuota, !taken_over);
            assert!(flow.controls.contains(&FlowControl::Pause));
            assert!(flow.controls.contains(&FlowControl::Resume));
            assert!(flow.controls.contains(&FlowControl::RetryStep));
            assert!(flow.controls.contains(&FlowControl::Abort));
        }
    }

    #[test]
    fn session_cost_changes_keep_the_process_identity_and_the_terminal_seat() {
        let reading = |pid, cost| api::Agent {
            cwd: "/w/lune".to_owned(),
            started_at: Some(Timestamp {
                seconds: 10,
                nanos: 0,
            }),
            telemetry: Some(api::AgentTelemetry {
                usage: Some(api::AgentUsage {
                    windows: Vec::new(),
                    session_cost_micro_usd: Some(cost),
                }),
                ..api::AgentTelemetry::default()
            }),
            ..agent(pid, api::Status::Busy, 20, Some(3))
        };
        for cost in [0, 123] {
            let host = api::Host {
                agents: vec![reading(7, cost), reading(8, 0)],
                ..api::Host::default()
            };
            let model = told("nixos", &host);
            assert_eq!(model.subscriptions, []);
            let rows: Vec<_> = model
                .inbox
                .iter()
                .map(|a| (a.pid, a.started_at, a.session_cost_micro_usd, a.seated))
                .collect();
            assert_eq!(
                rows,
                [
                    (7, Some(at(10)), Some(cost), true),
                    (8, Some(at(10)), Some(0), false),
                ]
            );
        }
    }

    #[test]
    fn subscriptions_share_valid_windows_across_machines_but_costs_stay_per_agent() {
        let reading = |pid, harness: api::Harness, used, cost| api::Agent {
            harness: Some(harness.into()),
            telemetry: Some(api::AgentTelemetry {
                usage: Some(api::AgentUsage {
                    windows: vec![
                        api::UsageWindow {
                            label: "5h".into(),
                            used_permille: used,
                            resets_at: Some(Timestamp {
                                seconds: 2_000_000_000,
                                nanos: 0,
                            }),
                        },
                        api::UsageWindow {
                            label: "7d".into(),
                            used_permille: 210,
                            resets_at: None,
                        },
                        api::UsageWindow {
                            label: "bad".into(),
                            used_permille: 1001,
                            resets_at: None,
                        },
                    ],
                    session_cost_micro_usd: cost,
                }),
                ..api::AgentTelemetry::default()
            }),
            ..agent(pid, api::Status::Busy, i64::from(pid), None)
        };
        let host = api::Host {
            agents: vec![
                reading(1, api::Harness::Codex, 125, Some(0)),
                reading(2, api::Harness::ClaudeCode, 340, Some(1_234_567)),
                agent(3, api::Status::Idle, 3, None),
            ],
            remotes: vec![api::Remote {
                destination: "desk".to_owned(),
                reached: Some(remote::Reached::Host(remote::Host {
                    agents: vec![reading(4, api::Harness::Codex, 760, None)],
                    ..remote::Host::default()
                })),
            }],
            ..api::Host::default()
        };
        let model = told("mac", &host);
        assert_eq!(model.subscriptions.len(), 2);
        let windows = |kind| {
            &model
                .subscriptions
                .iter()
                .find(|s| s.harness == kind)
                .unwrap()
                .windows
        };
        assert_eq!(windows(Harness::ClaudeCode)[0].used_permille, 340);
        assert_eq!(
            *windows(Harness::Codex),
            [
                UsageWindow {
                    label: "5h".into(),
                    used_permille: 760,
                    resets_at: Some(UNIX_EPOCH + Duration::from_secs(2_000_000_000))
                },
                UsageWindow {
                    label: "7d".into(),
                    used_permille: 210,
                    resets_at: None
                },
            ]
        );
        assert_eq!(model.inbox[0].harness, Some(Harness::Codex));
        assert_eq!(model.inbox[0].machine, "desk");
        assert_eq!(
            model
                .inbox
                .iter()
                .map(|a| a.session_cost_micro_usd)
                .collect::<Vec<_>>(),
            [None, None, Some(1_234_567), Some(0)]
        );
    }

    #[test]
    fn an_agent_name_prefers_given_then_topic_then_auto_then_folder() {
        let named = |text: &str, source: api::NameSource| {
            Some(api::Name {
                text: text.to_owned(),
                source: Some(source.into()),
            })
        };
        let mut given = agent(1, api::Status::Idle, 1, None);
        given.name = named("fold", api::NameSource::User);
        given.topic = Some("Session folds".to_owned());
        assert_eq!(name_of(&given), "fold");

        let mut auto_with_topic = agent(2, api::Status::Idle, 2, None);
        auto_with_topic.name = named("Initial title", api::NameSource::Auto);
        auto_with_topic.topic = Some("View tabs".to_owned());
        assert_eq!(name_of(&auto_with_topic), "View tabs");

        let mut auto_only = agent(3, api::Status::Idle, 3, None);
        auto_only.name = named("Initial title", api::NameSource::Auto);
        auto_only.topic = Some("   ".to_owned());
        assert_eq!(name_of(&auto_only), "Initial title");

        let mut derived_only = agent(4, api::Status::Idle, 4, None);
        derived_only.name = named("lune-main", api::NameSource::Derived);
        assert_eq!(name_of(&derived_only), "agent-4");
    }

    #[test]
    fn a_project_wears_the_colour_the_terminal_gives_its_id() {
        let mut second = clone_of(Vec::new());
        second.id = 2;
        let host = api::Host {
            projects: Some(kept(vec![clone_of(Vec::new()), second])),
            ..api::Host::default()
        };
        let model = told("nixos", &host);
        let Held::Kept { projects } = here(&model) else {
            panic!("the projects are kept: {:?}", here(&model));
        };
        let worn: Vec<MoonlightHue> = projects.iter().map(|it| it.tag.colour).collect();
        assert_eq!(worn, [MoonlightHue::Yellow, MoonlightHue::Mauve]);
    }

    #[test]
    fn an_agent_is_placed_in_the_worktree_whose_view_holds_its_terminal() {
        let worktrees = vec![worktree_with(5, "fix", 9), worktree_with(6, "feat", 8)];
        let host = api::Host {
            agents: vec![agent(1, api::Status::Waiting, 1, Some(8))],
            projects: Some(kept(vec![clone_of(worktrees)])),
            ..api::Host::default()
        };
        let model = told("nixos", &host);
        let agent = &model.inbox[0];
        let Held::Kept { projects } = here(&model) else {
            panic!("the projects are kept: {:?}", here(&model));
        };
        assert_eq!(projects[0].tag.id, 1);
        assert_eq!(projects[0].tag.name, "lune");
        let placed = Placed {
            project: projects[0].tag.clone(),
            worktree: 6,
            worktree_name: "feat".to_owned(),
        };
        assert_eq!(agent.placed, Some(placed));
        assert_eq!(agent.terminal.as_ref().map(|it| it.id.get()), Some(8));
        assert_eq!(agent.terminal.as_ref().map(|it| it.to_api()), Some(key(8)));
        let Holds::Clone { worktrees, .. } = &projects[0].holds else {
            panic!("the project is a clone: {:?}", projects[0].holds);
        };
        assert_eq!(worktrees[1].views[0].key(), agent.terminal.as_ref());
    }

    #[test]
    fn a_worktree_s_branch_is_the_one_its_folder_has_checked_out() {
        let branch = api::Branch {
            name: "issue-723".to_owned(),
            ..api::Branch::default()
        };
        let rebasing = api::Rebasing {
            name: "issue-836".to_owned(),
            changed: None,
        };
        let heads = [
            ("/w/lune/fix", api::checkout::Head::Branch(branch)),
            ("/w/lune/keep", api::checkout::Head::Rebasing(rebasing)),
            ("/w/lune/look", api::checkout::Head::Detached(())),
        ];
        let git_statuses = heads
            .into_iter()
            .map(|(dir, head)| api::GitStatus {
                dir: dir.to_owned(),
                stands: Some(api::git_status::Stands::Checkout(api::Checkout {
                    head: Some(head),
                    changes: Some(api::Changes::default()),
                    ..api::Checkout::default()
                })),
            })
            .collect();
        let worktrees = vec![
            worktree_with(5, "fix", 9),
            worktree_with(6, "keep", 10),
            worktree_with(7, "look", 11),
        ];
        let host = api::Host {
            git_statuses,
            projects: Some(kept(vec![clone_of(worktrees)])),
            ..api::Host::default()
        };
        let model = told("nixos", &host);
        let Held::Kept { projects } = here(&model) else {
            panic!("the projects are kept");
        };
        let checkouts: Vec<Option<Checkout>> = projects[0]
            .holds
            .worktrees()
            .iter()
            .map(|it| it.checkout.clone())
            .collect();
        let checkout = |branch: &str, rebasing| {
            Some(Checkout {
                branch: branch.to_owned(),
                rebasing,
            })
        };
        assert_eq!(
            checkouts,
            [
                checkout("issue-723", false),
                checkout("issue-836", true),
                None
            ]
        );
    }

    #[test]
    fn a_worktree_says_when_its_open_pull_request_has_merge_conflicts() {
        use lune_protocol::github::{Mergeability, PullPage, PullRequest, State};

        let open_pull = |dir: &str, draft, mergeability| {
            PullRequest {
                page: PullPage::parse("https://github.com/o/r/pull/1").unwrap(),
                state: State::Open {
                    draft,
                    checks: None,
                    mergeability,
                },
                stale: false,
            }
            .to_api(dir)
        };
        let worktree = |id, name: &str, seen| api::Worktree {
            seen,
            ..worktree_with(id, name, u32::try_from(id).unwrap())
        };
        let stage = |stage: api::Stage| Some(worktree::Seen::Stage(stage.into()));
        let worktrees = vec![
            worktree(1, "open", stage(api::Stage::PullRequestOpen)),
            worktree(2, "draft", stage(api::Stage::ChecksFailing)),
            worktree(3, "clean", stage(api::Stage::PullRequestOpen)),
            worktree(4, "merged", stage(api::Stage::Merged)),
            worktree(5, "gone", Some(worktree::Seen::Missing(()))),
            worktree(6, "working", stage(api::Stage::Working)),
            worktree(7, "unread", Some(worktree::Seen::Unread(()))),
            worktree(8, "detached", stage(api::Stage::NoBranch)),
            worktree(10, "dup", stage(api::Stage::PullRequestOpen)),
            worktree(11, "legacy", stage(api::Stage::PullRequestOpen)),
        ];
        let conflicting = Some(Mergeability::Conflicting);
        let mergeable = Some(Mergeability::Mergeable);
        let corrupt_merged = api::PullRequest {
            dir: "/w/lune/merged".to_owned(),
            url: "https://github.com/o/r/pull/1".to_owned(),
            detail: None,
            ..api::PullRequest::default()
        };
        #[expect(
            deprecated,
            reason = "verifies legacy state without detail is rejected"
        )]
        let legacy_open = api::PullRequest {
            dir: "/w/lune/legacy".to_owned(),
            state: api::PullRequestState::Open.into(),
            url: "https://github.com/o/r/pull/2".to_owned(),
            checks: None,
            stale: false,
            detail: None,
        };
        let host = api::Host {
            pull_requests: vec![
                open_pull("/w/lune/open", false, conflicting),
                open_pull("/w/lune/draft", true, conflicting),
                open_pull("/w/lune/clean", false, mergeable),
                corrupt_merged,
                open_pull("/w/lune/gone", false, conflicting),
                open_pull("/w/lune/working", false, conflicting),
                open_pull("/w/lune/unread", false, conflicting),
                open_pull("/w/lune/detached", false, conflicting),
                open_pull("/w/lune/untold", false, conflicting),
                open_pull("/w/lune/dup", false, mergeable),
                open_pull("/w/lune/dup", false, conflicting),
                legacy_open,
            ],
            projects: Some(kept(vec![clone_of(worktrees)])),
            ..api::Host::default()
        };
        let model = told("nixos", &host);
        let Held::Kept { projects } = here(&model) else {
            panic!("the projects are kept");
        };
        let seen: Vec<(&str, Seen)> = projects[0]
            .holds
            .worktrees()
            .iter()
            .map(|worktree| (worktree.name.as_str(), worktree.seen))
            .collect();
        assert_eq!(
            seen,
            [
                ("open", Seen::PullRequestOpen { conflicting: true }),
                ("draft", Seen::ChecksFailing { conflicting: true }),
                ("clean", Seen::PullRequestOpen { conflicting: false }),
                ("merged", Seen::Merged),
                ("gone", Seen::Missing),
                ("working", Seen::Working),
                ("unread", Seen::Unread),
                ("detached", Seen::NoBranch),
                ("dup", Seen::PullRequestOpen { conflicting: false }),
                ("legacy", Seen::PullRequestOpen { conflicting: false }),
            ]
        );

        let untold_host = api::Host {
            projects: Some(kept(vec![clone_of(vec![worktree(9, "untold", None)])])),
            ..api::Host::default()
        };
        assert!(matches!(
            here(&told("nixos", &untold_host)),
            Held::Unkept { .. }
        ));
    }

    #[test]
    fn a_terminal_key_names_the_machine_its_terminal_runs_on() {
        let made = key(17);
        let here = TerminalKey::of("nixos", &made).unwrap();
        let far = TerminalKey::of("far", &made).unwrap();
        assert_eq!(here.to_api(), made);
        assert_eq!(far.to_api(), made);
        assert_ne!(here, far, "terminal 17 here is not terminal 17 on far");
        assert_eq!(
            (here.machine(), far.machine()),
            ("nixos".to_owned(), "far".to_owned())
        );
        let renamed = far.on_machine("nixos");
        assert_eq!(
            renamed, here,
            "the machine is the key's, however it is reached"
        );
        assert!(Arc::ptr_eq(&here.on_machine("nixos"), &here));
    }

    #[test]
    fn a_view_says_whether_its_terminal_is_found_lost_looked_for_or_unread() {
        let found = |found| {
            try_view(
                "far",
                &api::Terminal {
                    found,
                    ..api::Terminal::default()
                },
            )
            .map(|view| view.found)
        };
        let three = TerminalKey::of("far", &key(3)).unwrap();
        #[expect(
            deprecated,
            reason = "a luned from before Terminal.state says a terminal in these fields alone"
        )]
        {
            assert_eq!(
                found(Some(terminal::Found::Key(key(3)))),
                Ok(Found::Key { key: three.clone() })
            );
            assert_eq!(found(Some(terminal::Found::Lost(()))), Ok(Found::Lost));
            assert_eq!(
                found(Some(terminal::Found::Looking(()))),
                Ok(Found::Looking)
            );
            assert!(found(None).is_err());
            let unmade = [
                api::TerminalKey {
                    made_at: None,
                    ..key(3)
                },
                key(0),
            ];
            for unmade in unmade {
                assert!(
                    found(Some(terminal::Found::Key(unmade))).is_err(),
                    "{unmade:?}"
                );
            }
        }

        let running = view(
            "far",
            &api::Terminal {
                state: Some(terminal::State::Running(terminal::Running {
                    key: Some(key(3)),
                    command: Some("claude".to_owned()),
                    titled: Some(api::Titled {
                        topic: Some("Fixing".to_owned()),
                    }),
                    shell: None,
                })),
                ..api::Terminal::default()
            },
        );
        assert_eq!(running.found, Found::Key { key: three.clone() });
        assert_eq!(running.command.as_deref(), Some("claude"));
        assert_eq!(running.topic.as_deref(), Some("Fixing"));

        #[expect(
            deprecated,
            reason = "an ended terminal that still runs a command is no state"
        )]
        let contradictory = try_view(
            "far",
            &api::Terminal {
                found: Some(terminal::Found::Key(key(3))),
                command: Some("claude".to_owned()),
                held: true,
                ..api::Terminal::default()
            },
        );
        assert!(contradictory.is_err());

        #[expect(
            deprecated,
            reason = "verify oneof state takes precedence over stale legacy terminal fields"
        )]
        let ended = view(
            "far",
            &api::Terminal {
                command: Some("stale".to_owned()),
                state: Some(terminal::State::Ended(terminal::Ended {
                    key: Some(key(3)),
                    titled: Some(api::Titled {
                        topic: Some("Done".to_owned()),
                    }),
                })),
                ..api::Terminal::default()
            },
        );
        assert_eq!(ended.found, Found::Key { key: three.clone() });
        assert_eq!(ended.command, None);
        assert_eq!(ended.topic.as_deref(), Some("Done"));

        let unlisted = view(
            "far",
            &api::Terminal {
                state: Some(terminal::State::Unlisted(key(3))),
                ..api::Terminal::default()
            },
        );
        assert_eq!(unlisted.found, Found::Key { key: three });
        assert_eq!(unlisted.command, None);
        assert_eq!(unlisted.topic, None);

        let lost = view(
            "far",
            &api::Terminal {
                state: Some(terminal::State::StateLost(())),
                ..api::Terminal::default()
            },
        );
        assert_eq!(lost.found, Found::Lost);
        let looking = view(
            "far",
            &api::Terminal {
                state: Some(terminal::State::StateLooking(())),
                ..api::Terminal::default()
            },
        );
        assert_eq!(looking.found, Found::Looking);
    }

    #[test]
    fn a_clone_whose_worktrees_luned_could_not_list_says_why() {
        let unlisted = clone::Listing::Unlisted("/w/lune is missing".to_owned());
        let listed = clone::Listing::Unopened(api::project::Unopened {
            subfolders: vec!["old".to_owned()],
            folders: vec!["/data/feat".to_owned()],
        });
        let unopened = |listing| {
            let mut project = clone_of(vec![worktree_with(5, "fix", 9)]);
            let Some(project::Holds::Clone(clone)) = &mut project.holds else {
                panic!("the project is a clone");
            };
            clone.listing = listing;
            let host = api::Host {
                projects: Some(kept(vec![project])),
                ..api::Host::default()
            };
            match told("nixos", &host).machines.remove(0).held {
                Held::Kept { mut projects } => match projects.remove(0).holds {
                    Holds::Clone {
                        worktrees,
                        unopened,
                    } => (worktrees.len(), unopened),
                    holds => panic!("the project is a clone: {holds:?}"),
                },
                held => panic!("the projects are kept: {held:?}"),
            }
        };
        let why = Unopened::Unlisted {
            why: "/w/lune is missing".to_owned(),
        };
        assert_eq!(unopened(Some(unlisted)), (1, why));
        let subfolders = vec!["old".to_owned(), "/data/feat".to_owned()];
        assert_eq!(unopened(Some(listed)), (1, Unopened::Listed { subfolders }));
        assert_eq!(
            unopened(None),
            (
                1,
                Unopened::Unlisted {
                    why: "luned says nothing of them".to_owned()
                }
            )
        );
    }

    #[test]
    fn each_machine_watched_is_a_machine_but_this_one_named_again() {
        let far = remote::Host {
            agents: vec![agent(7, api::Status::Waiting, 3, None)],
            ..remote::Host::default()
        };
        let unreached = remote::Unreached {
            why: "ssh ended".to_owned(),
            ..remote::Unreached::default()
        };
        let remote = |destination: &str, reached| api::Remote {
            destination: destination.to_owned(),
            reached: Some(reached),
        };
        let host = api::Host {
            remotes: vec![
                remote("far", remote::Reached::Host(far)),
                remote("me@here", remote::Reached::Here(())),
                remote("vps", remote::Reached::Unreached(unreached)),
                remote("mac", remote::Reached::Reaching(())),
            ],
            ..api::Host::default()
        };
        let model = told("nixos", &host);
        let far: Vec<(&str, &Reached)> = model
            .machines
            .iter()
            .map(|it| (it.name.as_str(), &it.reached))
            .collect();
        let unreached = Reached::Unreached {
            why: Explained::plain("ssh ended"),
            since: None,
        };
        assert_eq!(
            far,
            [
                ("nixos", &Reached::Reached),
                ("far", &Reached::Reached),
                ("vps", &unreached),
                ("mac", &Reached::Reaching)
            ]
        );
        assert_eq!(model.inbox[0].machine, "far");
        assert_eq!(model.machines[1].at, At::bridged("nixos", "far"));
        assert_eq!(here(&model), &Held::Untold);
    }

    #[test]
    fn done_error_auth_and_status_messages_map_onto_the_phone_model() {
        let with_reported = |pid, reported_status: api::agent::ReportedStatus| api::Agent {
            pid,
            cwd: format!("/w/a-{pid}"),
            reported_status: Some(reported_status),
            ..api::Agent::default()
        };
        let host = api::Host {
            agents: vec![
                with_reported(
                    1,
                    api::agent::ReportedStatus::Done(api::DoneStatus {
                        message: Some("All tests pass".to_owned()),
                    }),
                ),
                with_reported(
                    2,
                    api::agent::ReportedStatus::Error(api::ErrorStatus {
                        message: Some("Token expired".to_owned()),
                    }),
                ),
                with_reported(
                    3,
                    api::agent::ReportedStatus::Blocked(api::BlockedStatus {
                        reason: Some(api::blocked_status::Reason::Known(
                            api::WaitingFor::Auth.into(),
                        )),
                        message: Some("Log in".to_owned()),
                    }),
                ),
                with_reported(4, api::agent::ReportedStatus::Stopped(())),
            ],
            ..api::Host::default()
        };
        let model = told("nixos", &host);
        assert_eq!(
            model.inbox[0].status,
            Status::Done {
                message: Some("All tests pass".to_owned())
            }
        );
        assert_eq!(
            model.inbox[1].status,
            Status::Error {
                message: Some("Token expired".to_owned())
            }
        );
        assert_eq!(
            model.inbox[2].status,
            Status::Waiting {
                why: Why::Auth,
                message: Some("Log in".to_owned())
            }
        );
        assert_eq!(model.inbox[3].status, Status::Stopped);
    }

    #[test]
    fn a_worktree_flow_maps_badge_controls_and_pause_detail_onto_the_phone_model() {
        let mut wt = worktree_with(5, "fix", 9);
        wt.flow = Some(api::FlowSummary {
            harness: api::Harness::Antigravity.into(),
            ..paused(5)
        });
        let host = api::Host {
            projects: Some(kept(vec![clone_of(vec![wt])])),
            ..api::Host::default()
        };
        let model = told("nixos", &host);
        let Held::Kept { projects } = here(&model) else {
            panic!("the projects are kept");
        };
        let WorktreeFlow::Active { flow } = &projects[0].holds.worktrees()[0].flow else {
            panic!("the worktree has an active flow");
        };
        assert_eq!(flow.harness, Some(Harness::Antigravity));
        assert_eq!(model.flows[0].flow.harness, flow.harness);
        assert_eq!(flow.flow_name, "default");
        assert_eq!(flow.badge, "paused");
        assert_eq!(
            flow.state,
            FlowState::Paused {
                notice_dismissed: false
            }
        );
        assert_eq!(
            flow.detail.as_deref(),
            Some("working tree has uncommitted changes")
        );
        assert_eq!(
            flow.controls,
            vec![
                FlowControl::Resume,
                FlowControl::TakeOver,
                FlowControl::Abort
            ]
        );
        assert!(!flow.interactive);
    }

    #[test]
    fn a_flow_without_a_valid_status_is_rejected_and_marked_unread() {
        let summary = |status: Option<api::flow_summary::Status>| api::FlowSummary {
            title: None,
            worktree: 5,
            flow_name: "default".to_owned(),
            mode: api::FlowMode::Interactive.into(),
            harness: api::Harness::ClaudeCode.into(),
            harness_next: None,
            step_number: 4,
            step_total: 4,
            stage_label: "land".to_owned(),
            badge: "4/4 merge?".to_owned(),
            detail: None,
            active_view: None,
            resume_session: None,
            controls: vec![api::FlowControl::Advance.into()],
            past_steps: Vec::new(),
            stage_skills: Vec::new(),
            status,
            effort: None,
            step_limits: None,
            landing: false,
            overnight: false,
            pending_land_hold: None,
            land_hold_editable: false,
            up_next: None,
            start_after: None,
            land_after: None,
            stage_kind: None,
            place: None,
            label: None,
            since_secs: None,
            harness_reason: None,
        };
        let confirming = flow_of(
            5,
            &summary(Some(api::flow_summary::Status::ConfirmMerge(()))),
        )
        .unwrap();
        assert_eq!(confirming.state, FlowState::ConfirmMerge);
        assert_eq!(confirming.progress, "4/4 merge?");
        assert_eq!(confirming.awaiting_idle, None);

        let awaiting = |why: &str| {
            let mut settling = paused(5);
            settling.status = Some(api::flow_summary::Status::Paused(api::FlowPausedStatus {
                reason: api::FlowPauseReason::UserPaused.into(),
                taken_over: false,
                notice_dismissed: false,
                limit_resets_at_secs: None,
                awaiting_idle: Some(why.to_owned()),
            }));
            flow_of(5, &settling).map(|flow| flow.awaiting_idle)
        };
        assert_eq!(
            awaiting("  current step is still ending  ")
                .unwrap()
                .as_deref(),
            Some("current step is still ending")
        );
        assert_eq!(awaiting("   ").unwrap(), None);
        assert!(awaiting(&"w".repeat(lune_domain::flows::REASON_BYTES_MAX + 1)).is_err());

        let missing_status = summary(None);
        assert!(flow_of(5, &missing_status).is_err());

        let mut with_hold = summary(Some(api::flow_summary::Status::Running(())));
        with_hold.pending_land_hold = Some("  wait for release  ".to_owned());
        assert_eq!(
            flow_of(5, &with_hold).unwrap().pending_land_hold.as_deref(),
            Some("wait for release")
        );

        let mut blank_hold = summary(Some(api::flow_summary::Status::Running(())));
        blank_hold.pending_land_hold = Some("   ".to_owned());
        assert_eq!(flow_of(5, &blank_hold).unwrap().pending_land_hold, None);

        let mut oversized_hold = summary(Some(api::flow_summary::Status::Running(())));
        oversized_hold.pending_land_hold = Some("h".repeat(5000));
        assert!(flow_of(5, &oversized_hold).is_err());

        let mut running_with_dismiss = summary(Some(api::flow_summary::Status::Running(())));
        running_with_dismiss
            .controls
            .push(api::FlowControl::DismissNotice.into());
        assert!(flow_of(5, &running_with_dismiss).is_err());

        let mut unspecified_control = summary(Some(api::flow_summary::Status::Running(())));
        unspecified_control
            .controls
            .push(api::FlowControl::Unspecified.into());
        assert!(flow_of(5, &unspecified_control).is_err());

        let mut duplicate_control = summary(Some(api::flow_summary::Status::Running(())));
        duplicate_control.controls = vec![
            api::FlowControl::Advance.into(),
            api::FlowControl::Advance.into(),
        ];
        assert!(flow_of(5, &duplicate_control).is_err());

        let mut too_many_controls = summary(Some(api::flow_summary::Status::Running(())));
        too_many_controls.controls =
            vec![api::FlowControl::Pause.into(); lune_domain::flows::FlowControl::ALL.len() + 1];
        assert!(flow_of(5, &too_many_controls).is_err());

        let mut paused_with_dismiss = paused(5);
        paused_with_dismiss
            .controls
            .push(api::FlowControl::DismissNotice.into());
        assert!(
            flow_of(5, &paused_with_dismiss)
                .unwrap()
                .controls
                .contains(&FlowControl::DismissNotice)
        );

        let mut dismissed_with_dismiss = paused_with_dismiss;
        dismissed_with_dismiss.status =
            Some(api::flow_summary::Status::Paused(api::FlowPausedStatus {
                reason: api::FlowPauseReason::DirtyTree.into(),
                taken_over: false,
                notice_dismissed: true,
                limit_resets_at_secs: None,
                awaiting_idle: None,
            }));
        assert!(flow_of(5, &dismissed_with_dismiss).is_err());

        let mut dismissed = paused(5);
        dismissed.status = Some(api::flow_summary::Status::Paused(api::FlowPausedStatus {
            reason: api::FlowPauseReason::DirtyTree.into(),
            taken_over: false,
            notice_dismissed: true,
            limit_resets_at_secs: None,
            awaiting_idle: None,
        }));
        let parsed_dismissed = flow_of(5, &dismissed).unwrap();
        assert_eq!(
            parsed_dismissed.state,
            FlowState::Paused {
                notice_dismissed: true
            }
        );
        assert!(!parsed_dismissed.state.waits());

        let structured_unspecified = summary(Some(api::flow_summary::Status::Paused(
            api::FlowPausedStatus {
                reason: api::FlowPauseReason::Unspecified.into(),
                taken_over: false,
                notice_dismissed: false,
                limit_resets_at_secs: None,
                awaiting_idle: None,
            },
        )));
        assert!(flow_of(5, &structured_unspecified).is_err());

        let stopping_take_over = summary(Some(api::flow_summary::Status::StoppingTakeOver(())));
        assert_eq!(
            flow_of(5, &stopping_take_over).unwrap().state,
            FlowState::Running
        );

        let mut control_label = summary(Some(api::flow_summary::Status::Running(())));
        control_label.stage_label = "\x07".to_owned();
        assert!(flow_of(5, &control_label).is_err());

        let mut bad_limits = summary(Some(api::flow_summary::Status::Running(())));
        bad_limits.step_limits = Some(api::FlowStepLimits {
            timeout_secs: 0,
            idle_secs: 60,
        });
        assert!(flow_of(5, &bad_limits).is_err());

        let mut future_pause = summary(Some(api::flow_summary::Status::Paused(
            api::FlowPausedStatus {
                reason: 999,
                taken_over: false,
                notice_dismissed: false,
                limit_resets_at_secs: Some(1_700_000_000),
                awaiting_idle: None,
            },
        )));
        future_pause.controls = vec![api::FlowControl::Resume.into(), 999];
        future_pause.mode = 99;
        assert!(flow_of(5, &future_pause).is_err());

        let mut wt = worktree_with(5, "fix", 9);
        wt.flow = Some(missing_status);
        let host = api::Host {
            projects: Some(kept(vec![clone_of(vec![wt])])),
            ..api::Host::default()
        };
        let model = told("nixos", &host);
        assert!(matches!(here(&model), Held::Unkept { .. }));
    }

    fn at(secs: u64) -> SystemTime {
        UNIX_EPOCH + Duration::from_secs(secs)
    }

    fn on(terminal: u32, shell: Option<&Doing>) -> api::Terminal {
        let running = terminal::Running {
            key: Some(key(terminal)),
            command: None,
            titled: None,
            shell: shell.map(Doing::to_api),
        };
        api::Terminal {
            id: u64::from(terminal) + 100,
            folder: "/w/lune/fix".to_owned(),
            state: Some(terminal::State::Running(running)),
            ..api::Terminal::default()
        }
    }

    fn worktree_on(views: Vec<api::Terminal>) -> api::Host {
        let worktree = api::Worktree {
            id: 5,
            name: "fix".to_owned(),
            folder: "/w/lune/fix".to_owned(),
            seen: Some(worktree::Seen::Unread(())),
            terminals: views,
            ..api::Worktree::default()
        };
        api::Host {
            projects: Some(kept(vec![clone_of(vec![worktree])])),
            ..api::Host::default()
        }
    }

    fn first_project(model: &Model) -> &Project {
        let Held::Kept { projects } = here(model) else {
            panic!("the projects are kept");
        };
        &projects[0]
    }

    fn marks(model: &Model) -> Vec<Option<Mark>> {
        let worktree = &first_project(model).holds.worktrees()[0];
        let stamps = worktree.views.iter().map(|view| view.stamp.as_ref());
        stamps
            .map(|stamp| stamp.map(|it| it.mark.clone()))
            .collect()
    }

    fn inbox(model: &Model) -> Vec<(&str, &Mark)> {
        let marks = model.inbox.iter();
        marks
            .map(|agent| (agent.name.as_str(), &agent.mark))
            .collect()
    }

    fn visit(machine: &str, terminal: u32, secs: u64) -> Visit {
        Visit {
            machine: machine.to_owned(),
            terminal: TerminalKey::of(machine, &key(terminal))
                .unwrap()
                .visit_key(),
            at: at(secs),
        }
    }

    #[test]
    fn a_view_shows_its_agent_s_mark_and_each_row_above_counts_what_waits_works_and_is_new() {
        let host = api::Host {
            agents: vec![
                agent(1, api::Status::Waiting, 10, Some(1)),
                agent(2, api::Status::Busy, 15, Some(2)),
                agent(3, api::Status::Idle, 20, Some(3)),
                agent(4, api::Status::Error, 30, Some(4)),
                agent(5, api::Status::Stopped, 40, Some(5)),
            ],
            ..worktree_on((1..=6).map(|terminal| on(terminal, None)).collect())
        };
        let model = told("nixos", &host);
        assert_eq!(
            marks(&model),
            [
                Some(Mark::Waiting),
                Some(Mark::Busy),
                Some(Mark::Finished),
                Some(Mark::Failed),
                Some(Mark::Idle),
                None
            ]
        );
        let stamp = &first_project(&model).holds.worktrees()[0].views[0].stamp;
        assert_eq!(stamp.as_ref().and_then(|it| it.since), Some(at(10)));
        let tally = Tally {
            waiting: 1,
            dots: 2,
            busy: 1,
        };
        assert_eq!(first_project(&model).holds.worktrees()[0].tally, tally);
        assert_eq!(first_project(&model).tally, tally);
        assert_eq!(model.machines[0].tally, tally);
        assert_eq!(
            inbox(&model),
            [
                ("agent-5", &Mark::Idle),
                ("agent-4", &Mark::Failed),
                ("agent-3", &Mark::Finished),
                ("agent-2", &Mark::Busy),
                ("agent-1", &Mark::Waiting)
            ]
        );
    }

    #[test]
    fn what_an_agent_finished_is_new_until_the_phone_visits_its_terminal_after_it_ended() {
        let host = api::Host {
            agents: vec![
                agent(3, api::Status::Idle, 20, Some(3)),
                agent(4, api::Status::Error, 30, Some(4)),
            ],
            ..worktree_on(vec![on(3, None), on(4, None)])
        };
        let new = [Some(Mark::Finished), Some(Mark::Failed)];
        let read = [Some(Mark::Idle), Some(Mark::Error)];
        let cases: [(&[Visit], _); 5] = [
            (&[], new.clone()),
            (&[visit("nixos", 3, 19), visit("nixos", 4, 29)], new.clone()),
            (&[visit("mac", 3, 50), visit("mac", 4, 50)], new.clone()),
            (&[visit("nixos", 3, 20), visit("nixos", 4, 30)], read),
            (
                &[visit("nixos", 3, 10), visit("nixos", 3, 60)],
                [Some(Mark::Idle), Some(Mark::Failed)],
            ),
        ];
        for (visits, shown) in cases {
            let model = visited("nixos", &host, visits);
            assert_eq!(marks(&model), shown, "{visits:?}");
            let inboxed: Vec<Option<Mark>> = model
                .inbox
                .iter()
                .rev()
                .map(|it| Some(it.mark.clone()))
                .collect();
            assert_eq!(inboxed, shown, "the inbox reads as the tree: {visits:?}");
            let dots = shown.iter().flatten().filter(|it| it.is_news()).count();
            assert_eq!(
                first_project(&model).tally.dots,
                u32::try_from(dots).unwrap()
            );
        }
    }

    #[test]
    fn a_shell_shows_a_command_that_runs_or_ran_long_and_drops_what_ran_once_visited() {
        let going = |front| Doing::Going {
            command: None,
            since: at(10),
            front,
        };
        let ended = |ending, took| Doing::Ended {
            command: None,
            at: at(20),
            ending,
            took: Duration::from_millis(took),
        };
        let shells = [
            Some(going(Front::Working)),
            Some(going(Front::Asking)),
            Some(going(Front::Interactive)),
            Some(ended(Some(Ending::Exited(0)), 1000)),
            Some(ended(Some(Ending::Exited(1)), 5000)),
            Some(ended(Some(Ending::Resumed), 5000)),
            Some(ended(Some(Ending::Exited(1)), 999)),
            Some(Doing::Ready),
            None,
        ];
        let views = (1..)
            .zip(shells)
            .map(|(terminal, shell)| on(terminal, shell.as_ref()));
        let host = worktree_on(views.collect());
        let model = told("nixos", &host);
        assert_eq!(
            marks(&model),
            [
                Some(Mark::Busy),
                Some(Mark::Waiting),
                None,
                Some(Mark::Passed),
                Some(Mark::Broke),
                Some(Mark::Ran),
                None,
                None,
                None
            ]
        );
        let tally = Tally {
            waiting: 1,
            dots: 3,
            busy: 1,
        };
        assert_eq!(first_project(&model).tally, tally);

        let visits = [visit("nixos", 4, 20), visit("nixos", 5, 19)];
        let model = visited("nixos", &host, &visits);
        let shown = marks(&model);
        assert_eq!(shown[3..6], [None, Some(Mark::Broke), Some(Mark::Ran)]);
        assert_eq!(first_project(&model).tally.dots, 2);
    }

    #[test]
    fn agents_sharing_a_terminal_each_read_the_news_they_made_themselves() {
        let host = api::Host {
            agents: vec![
                agent(1, api::Status::Idle, 20, Some(3)),
                agent(2, api::Status::Error, 50, Some(3)),
            ],
            ..worktree_on(vec![on(3, None)])
        };
        let cases = [
            (30, [("agent-2", &Mark::Failed), ("agent-1", &Mark::Idle)]),
            (60, [("agent-2", &Mark::Error), ("agent-1", &Mark::Idle)]),
            (
                10,
                [("agent-2", &Mark::Failed), ("agent-1", &Mark::Finished)],
            ),
        ];
        for (secs, shown) in cases {
            let model = visited("nixos", &host, &[visit("nixos", 3, secs)]);
            assert_eq!(inbox(&model), shown, "visited at {secs}");
        }
    }

    #[test]
    fn a_terminal_shows_its_agent_at_a_prompt_else_the_first_started_as_the_sidebar_does() {
        let sharing = |pid, status, prompt: bool, started| api::Agent {
            entrypoint: prompt.then(|| "cli".to_owned()),
            started_at: Some(Timestamp {
                seconds: started,
                nanos: 0,
            }),
            ..agent(pid, status, 40, Some(3))
        };
        let cases = [
            (
                [
                    sharing(1, api::Status::Busy, false, 10),
                    sharing(2, api::Status::Waiting, true, 20),
                ],
                Mark::Waiting,
                "agent-2",
            ),
            (
                [
                    sharing(1, api::Status::Waiting, false, 30),
                    sharing(2, api::Status::Busy, false, 20),
                ],
                Mark::Busy,
                "agent-2",
            ),
        ];
        for (agents, mark, shown) in cases {
            let host = api::Host {
                agents: agents.to_vec(),
                ..worktree_on(vec![on(3, None)])
            };
            let model = told("nixos", &host);
            assert_eq!(marks(&model), [Some(mark.clone())]);
            let seated: Vec<(&str, bool)> = model
                .inbox
                .iter()
                .map(|it| (it.name.as_str(), it.seated))
                .collect();
            assert_eq!(seated.iter().filter(|it| it.1).count(), 1);
            assert!(seated.contains(&(shown, true)), "{seated:?} shows {mark:?}");
        }
    }

    #[test]
    fn an_agent_with_no_terminal_to_visit_reads_its_news_as_seen() {
        let host = api::Host {
            agents: vec![
                agent(1, api::Status::Idle, 20, None),
                agent(2, api::Status::Error, 30, None),
            ],
            ..api::Host::default()
        };
        let model = told("nixos", &host);
        assert_eq!(
            inbox(&model),
            [("agent-2", &Mark::Error), ("agent-1", &Mark::Idle)]
        );
        assert!(model.inbox.iter().all(|it| !it.seated));
    }

    #[test]
    fn a_shell_whose_report_does_not_read_shows_it_says_nothing_of_itself() {
        let mut unread = on(1, None);
        let Some(terminal::State::Running(running)) = &mut unread.state else {
            panic!("the view runs");
        };
        running.shell = Some(api::Shell::default());
        let model = told("nixos", &worktree_on(vec![unread, on(2, None)]));
        assert_eq!(marks(&model), [Some(Mark::Unreported), None]);
        assert_eq!(first_project(&model).tally, Tally::default());
    }

    #[test]
    fn a_terminal_visited_under_the_name_the_phone_shows_reads_wherever_its_luned_is_reached() {
        let far = remote::Host {
            agents: vec![agent(3, api::Status::Idle, 20, Some(3))],
            projects: Some(kept(vec![clone_of(vec![worktree_with(5, "fix", 3)])])),
            ..remote::Host::default()
        };
        let host = api::Host {
            remotes: vec![api::Remote {
                destination: "mac".to_owned(),
                reached: Some(remote::Reached::Host(far)),
            }],
            ..api::Host::default()
        };
        let unread = visited("nixos", &host, &[]);
        assert_eq!(inbox(&unread), [("agent-3", &Mark::Finished)]);
        assert_eq!(unread.machines[1].tally.dots, 1);
        let model = visited("nixos", &host, &[visit("mac", 3, 20)]);
        assert_eq!(model.machines[1].name, "mac");
        assert_eq!(inbox(&model), [("agent-3", &Mark::Idle)]);
        assert_eq!(model.machines[1].tally, Tally::default());
    }

    #[test]
    fn a_sleeping_terminal_reports_its_harness_and_topic() {
        let sleeping = api::Terminal {
            id: 7,
            folder: "/w/lune".to_owned(),
            state: Some(terminal::State::Sleeping(terminal::Sleeping {
                harness: api::Harness::Codex.into(),
                topic: Some("Idle refactor".to_owned()),
                since: Some(Timestamp {
                    seconds: 1_700_000_000,
                    nanos: 0,
                }),
            })),
            ..api::Terminal::default()
        };
        let model = told("nixos", &worktree_on(vec![sleeping]));
        let view = match &first_project(&model).holds {
            Holds::Folder { worktree } => &worktree.views[0],
            Holds::Clone { worktrees, .. } => &worktrees[0].views[0],
            Holds::Untold => panic!("expected worktree views"),
        };
        assert_eq!(
            view.found,
            Found::Sleeping {
                harness: Harness::Codex
            }
        );
        assert_eq!(view.topic.as_deref(), Some("Idle refactor"));
    }

    #[test]
    fn a_sleeping_terminal_rejects_unspecified_harness_and_empty_topic() {
        let bad_harness = api::Terminal {
            id: 8,
            folder: "/w/lune".to_owned(),
            state: Some(terminal::State::Sleeping(terminal::Sleeping {
                harness: api::Harness::Unspecified.into(),
                topic: None,
                since: Some(Timestamp {
                    seconds: 1_700_000_000,
                    nanos: 0,
                }),
            })),
            ..api::Terminal::default()
        };
        let model = told("nixos", &worktree_on(vec![bad_harness]));
        assert!(matches!(here(&model), Held::Unkept { .. }));

        let empty_topic = api::Terminal {
            id: 9,
            folder: "/w/lune".to_owned(),
            state: Some(terminal::State::Sleeping(terminal::Sleeping {
                harness: api::Harness::ClaudeCode.into(),
                topic: Some("   ".to_owned()),
                since: Some(Timestamp {
                    seconds: 1_700_000_000,
                    nanos: 0,
                }),
            })),
            ..api::Terminal::default()
        };
        let model = told("nixos", &worktree_on(vec![empty_topic]));
        assert!(matches!(here(&model), Held::Unkept { .. }));
    }

    #[test]
    fn orchestrators_pin_main_above_projects_and_each_project_orchestrator_first() {
        let last_pass_main = 1_700_000_120;
        let last_pass_lune = 1_700_000_240;
        let main_term = api::Terminal {
            id: 31,
            state: Some(terminal::State::Running(terminal::Running {
                key: Some(key(31)),
                ..terminal::Running::default()
            })),
            folder: "/state/Orchestrator".to_owned(),
            role: Some(api::TerminalRole::MainOrchestrator.into()),
            orchestrator: Some(api::OrchestratorStatus {
                pacing: true,
                last_pass: Some(Timestamp {
                    seconds: last_pass_main,
                    nanos: 0,
                }),
                ..api::OrchestratorStatus::default()
            }),
            ..api::Terminal::default()
        };
        let lune_orch_term = api::Terminal {
            id: 13,
            state: Some(terminal::State::Running(terminal::Running {
                key: Some(key(13)),
                ..terminal::Running::default()
            })),
            folder: "/w/lune/main".to_owned(),
            role: Some(api::TerminalRole::ProjectOrchestrator.into()),
            orchestrator: Some(api::OrchestratorStatus {
                pacing: true,
                last_pass: Some(Timestamp {
                    seconds: last_pass_lune,
                    nanos: 0,
                }),
                ..api::OrchestratorStatus::default()
            }),
            ..api::Terminal::default()
        };
        let regular_term = api::Terminal {
            id: 12,
            state: Some(terminal::State::Running(terminal::Running {
                key: Some(key(12)),
                command: Some("fish".to_owned()),
                ..terminal::Running::default()
            })),
            folder: "/w/lune/main".to_owned(),
            ..api::Terminal::default()
        };
        let mut talk_wt = worktree_with(100, "Talk", 1);
        talk_wt.folder = "/state/Talk".to_owned();
        let talk = api::Project {
            id: 10,
            name: "Talk".to_owned(),
            dir: "/state/Talk".to_owned(),
            holds: Some(project::Holds::Folder(talk_wt)),
            ..api::Project::default()
        };
        let lune = api::Project {
            id: 20,
            name: "lune".to_owned(),
            dir: "/w/lune".to_owned(),
            holds: Some(project::Holds::Clone(project::Clone {
                worktrees: vec![
                    worktree_with(200, "feat", 11),
                    api::Worktree {
                        id: 201,
                        name: "main".to_owned(),
                        folder: "/w/lune/main".to_owned(),
                        seen: Some(worktree::Seen::Unread(())),
                        terminals: vec![regular_term, lune_orch_term],
                        ..api::Worktree::default()
                    },
                ],
                listing: None,
            })),
            ..api::Project::default()
        };
        let main_wrapper = api::Project {
            id: 40,
            name: "Orchestrator".to_owned(),
            dir: "/state/Orchestrator".to_owned(),
            holds: Some(project::Holds::Folder(api::Worktree {
                id: 400,
                name: "Orchestrator".to_owned(),
                folder: "/state/Orchestrator".to_owned(),
                seen: Some(worktree::Seen::Unread(())),
                terminals: vec![main_term],
                ..api::Worktree::default()
            })),
            ..api::Project::default()
        };
        let host = api::Host {
            agents: vec![
                agent(1, api::Status::Waiting, 1_700_000_010, Some(31)),
                agent(2, api::Status::Busy, 1_700_000_020, Some(13)),
            ],
            projects: Some(kept(vec![talk, lune, main_wrapper])),
            ..api::Host::default()
        };

        let model = told("nixos", &host);
        let machine = &model.machines[0];
        let main = machine
            .main_orchestrator
            .as_ref()
            .expect("main orchestrator pinned on machine");
        assert_eq!(main.view.id, 31);
        assert_eq!(
            main.view.orchestrator,
            Some(Orchestrator {
                role: OrchestratorRole::Main,
                pacing: true,
                last_pass: Some(UNIX_EPOCH + Duration::from_secs(1_700_000_120)),
            })
        );
        assert_eq!(
            main.view.stamp.as_ref().map(|s| &s.mark),
            Some(&crate::marks::Mark::Waiting)
        );
        assert_eq!(machine.tally.waiting, 1);
        assert_eq!(machine.tally.busy, 1);

        let Held::Kept { projects } = &machine.held else {
            panic!("kept projects");
        };
        let names: Vec<&str> = projects.iter().map(|p| p.tag.name.as_str()).collect();
        assert_eq!(
            names,
            ["Talk", "lune"],
            "main orchestrator wrapper project is omitted"
        );
        let lune_project = &projects[1];
        let lune_orch = lune_project
            .orchestrator
            .as_ref()
            .expect("lune orchestrator pinned on project");
        assert_eq!(lune_orch.view.id, 13);
        assert_eq!(lune_orch.worktree, 201);
        assert_eq!(lune_project.tally.busy, 1);
        assert_eq!(
            lune_orch.view.orchestrator,
            Some(Orchestrator {
                role: OrchestratorRole::Project,
                pacing: true,
                last_pass: Some(UNIX_EPOCH + Duration::from_secs(1_700_000_240)),
            })
        );
        let wt_names: Vec<&str> = lune_project
            .holds
            .worktrees()
            .iter()
            .map(|wt| wt.name.as_str())
            .collect();
        assert_eq!(wt_names, ["feat", "main"]);
        assert_eq!(
            lune_project.holds.worktrees()[1]
                .views
                .iter()
                .map(|v| v.id)
                .collect::<Vec<_>>(),
            [12]
        );
        assert!(
            model.inbox.iter().all(|agent| agent.placed.is_some()),
            "every orchestrator agent is placed: {:#?}",
            model.inbox
        );
        let renamed = machine.clone().shown_as("other");
        assert_eq!(
            renamed
                .main_orchestrator
                .unwrap()
                .view
                .key()
                .unwrap()
                .machine(),
            "other"
        );
        let Held::Kept { projects } = renamed.held else {
            panic!("kept projects");
        };
        assert_eq!(
            projects[1]
                .orchestrator
                .as_ref()
                .unwrap()
                .view
                .key()
                .unwrap()
                .machine(),
            "other"
        );
    }

    #[test]
    fn duplicate_orchestrators_on_phone_keep_first_pinned_without_dropping_extra_views() {
        let orch = |id: u32, role: api::TerminalRole| api::Terminal {
            id: u64::from(id),
            state: Some(terminal::State::Running(terminal::Running {
                key: Some(key(id)),
                ..terminal::Running::default()
            })),
            folder: "/w/lune/main".to_owned(),
            role: Some(role.into()),
            ..api::Terminal::default()
        };
        let first_main = api::Project {
            id: 40,
            name: "MainA".to_owned(),
            dir: "/state/MainA".to_owned(),
            holds: Some(project::Holds::Folder(api::Worktree {
                id: 400,
                name: "MainA".to_owned(),
                folder: "/state/MainA".to_owned(),
                seen: Some(worktree::Seen::Unread(())),
                terminals: vec![orch(41, api::TerminalRole::MainOrchestrator)],
                ..api::Worktree::default()
            })),
            ..api::Project::default()
        };
        let second_main = api::Project {
            id: 50,
            name: "MainB".to_owned(),
            dir: "/state/MainB".to_owned(),
            holds: Some(project::Holds::Folder(api::Worktree {
                id: 500,
                name: "MainB".to_owned(),
                folder: "/state/MainB".to_owned(),
                seen: Some(worktree::Seen::Unread(())),
                terminals: vec![orch(51, api::TerminalRole::MainOrchestrator)],
                ..api::Worktree::default()
            })),
            ..api::Project::default()
        };
        let lune = api::Project {
            id: 20,
            name: "lune".to_owned(),
            dir: "/w/lune".to_owned(),
            holds: Some(project::Holds::Clone(project::Clone {
                worktrees: vec![api::Worktree {
                    id: 201,
                    name: "main".to_owned(),
                    folder: "/w/lune/main".to_owned(),
                    seen: Some(worktree::Seen::Unread(())),
                    terminals: vec![
                        orch(21, api::TerminalRole::ProjectOrchestrator),
                        orch(22, api::TerminalRole::ProjectOrchestrator),
                    ],
                    ..api::Worktree::default()
                }],
                listing: None,
            })),
            ..api::Project::default()
        };
        let dup_main_host = api::Host {
            projects: Some(kept(vec![first_main, second_main])),
            ..api::Host::default()
        };
        let model = told("nixos", &dup_main_host);
        assert!(matches!(here(&model), Held::Unkept { .. }));
        assert!(model.machines[0].main_orchestrator.is_none());

        let dup_project_host = api::Host {
            projects: Some(kept(vec![lune])),
            ..api::Host::default()
        };
        assert!(matches!(
            here(&told("nixos", &dup_project_host)),
            Held::Unkept { .. }
        ));
    }

    fn projects_with_orchestrators() -> api::Projects {
        let orch = |id: u32, role: api::TerminalRole| api::Terminal {
            id: u64::from(id),
            folder: "/w".to_owned(),
            role: Some(role.into()),
            state: Some(terminal::State::Running(terminal::Running {
                key: Some(key(id)),
                ..terminal::Running::default()
            })),
            ..api::Terminal::default()
        };
        let main_project = api::Project {
            id: 40,
            name: "Main".to_owned(),
            dir: "/state/main".to_owned(),
            holds: Some(project::Holds::Folder(api::Worktree {
                id: 400,
                name: "Main".to_owned(),
                folder: "/state/main".to_owned(),
                seen: Some(worktree::Seen::Unread(())),
                terminals: vec![orch(41, api::TerminalRole::MainOrchestrator)],
                ..api::Worktree::default()
            })),
            ..api::Project::default()
        };
        let lune_project = api::Project {
            id: 20,
            name: "lune".to_owned(),
            dir: "/w/lune".to_owned(),
            holds: Some(project::Holds::Folder(api::Worktree {
                id: 200,
                name: "main".to_owned(),
                folder: "/w/lune".to_owned(),
                seen: Some(worktree::Seen::Unread(())),
                terminals: vec![orch(21, api::TerminalRole::ProjectOrchestrator)],
                ..api::Worktree::default()
            })),
            ..api::Project::default()
        };
        kept(vec![main_project, lune_project])
    }

    #[test]
    fn needs_project_from_local_and_remote_hosts_with_orchestrator_terminals() {
        let ts = |seconds: i64| Timestamp { seconds, nanos: 0 };
        let far = remote::Host {
            id: 2,
            needs: vec![api::Need {
                id: 7,
                project: "other".to_owned(),
                what: "disk full".to_owned(),
                action: "clean /tmp".to_owned(),
                since: Some(ts(300)),
            }],
            ..remote::Host::default()
        };
        let host = api::Host {
            id: 1,
            projects: Some(projects_with_orchestrators()),
            needs: vec![
                api::Need {
                    id: 1,
                    project: "main".to_owned(),
                    what: "check alerts".to_owned(),
                    action: "review status".to_owned(),
                    since: Some(ts(100)),
                },
                api::Need {
                    id: 2,
                    project: "lune".to_owned(),
                    what: "token expired".to_owned(),
                    action: "gh auth login".to_owned(),
                    since: Some(ts(200)),
                },
            ],
            remotes: vec![api::Remote {
                destination: "devbox".to_owned(),
                reached: Some(remote::Reached::Host(far)),
            }],
            ..api::Host::default()
        };

        let model = told("nixos", &host);
        assert_eq!(model.needs.len(), 3);
        assert_eq!(model.needs[0].id, 7);
        assert_eq!(model.needs[0].machine, "devbox");
        assert_eq!(model.needs[0].terminal, None);

        assert_eq!(model.needs[1].id, 2);
        assert_eq!(model.needs[1].machine, "nixos");
        assert_eq!(model.needs[1].project, "lune");
        assert_eq!(
            model.needs[1].terminal.as_deref(),
            Some(TerminalKey::of("nixos", &key(21)).unwrap().as_ref())
        );

        assert_eq!(model.needs[2].id, 1);
        assert_eq!(model.needs[2].machine, "nixos");
        assert_eq!(model.needs[2].project, "main");
        assert_eq!(
            model.needs[2].terminal.as_deref(),
            Some(TerminalKey::of("nixos", &key(41)).unwrap().as_ref())
        );
    }

    #[test]
    fn a_bridged_need_and_its_terminal_follow_the_watched_machine_name() {
        let far = remote::Host {
            projects: Some(projects_with_orchestrators()),
            id: 2,
            needs: vec![api::Need {
                id: 7,
                project: "main".to_owned(),
                what: "disk full".to_owned(),
                action: "free space".to_owned(),
                since: None,
            }],
            ..remote::Host::default()
        };
        let host = api::Host {
            id: 1,
            remotes: vec![api::Remote {
                destination: "user@devbox".to_owned(),
                reached: Some(remote::Reached::Host(far)),
            }],
            ..api::Host::default()
        };
        let watched = [
            Watched {
                luned: "devbox".to_owned(),
                reached: Reached::Reaching,
                known: Some(2),
                telling: None,
            },
            Watched {
                luned: "nixos".to_owned(),
                reached: Reached::Reached,
                known: None,
                telling: Some(Arc::new(Telling::of("nixos", &host))),
            },
        ];
        let model = gathered(&watched, &Visits::kept(Vec::new()));
        assert_eq!(model.needs.len(), 1);
        assert_eq!(model.needs[0].machine, "devbox");
        assert_eq!(
            model.needs[0].terminal,
            Some(TerminalKey::of("devbox", &key(41)).unwrap())
        );
        assert_eq!(model.machines[0].at, At::bridged("nixos", "user@devbox"));
    }

    #[test]
    fn waiting_flows_keep_their_machine_s_order_and_say_what_they_wait_for() {
        let queued = |id: u64, up_next: Option<u32>| api::FlowSummary {
            status: Some(api::flow_summary::Status::Queued(())),
            badge: "queued".to_owned(),
            detail: Some("starts after #7 lands".to_owned()),
            since_secs: Some(100 - id),
            up_next,
            start_after: (id == 1).then(|| api::FlowDependency {
                target: "#7".to_owned(),
                worktree: None,
                pr_url: None,
            }),
            land_after: (id == 1).then(|| api::FlowDependency {
                target: "#8".to_owned(),
                worktree: None,
                pr_url: None,
            }),
            ..paused(id)
        };
        let worktrees = [
            (1, "first", Some(1)),
            (2, "second", Some(2)),
            (3, "old", None),
        ]
        .map(|(id, name, up_next)| {
            let mut worktree = worktree_with(id, name, 10 + u32::try_from(id).unwrap());
            worktree.flow = Some(queued(id, up_next));
            worktree
        });
        let host = api::Host {
            projects: Some(kept(vec![clone_of(worktrees.to_vec())])),
            ..api::Host::default()
        };
        let model = told("nixos", &host);
        let flows: Vec<_> = model
            .flows
            .iter()
            .map(|entry| (entry.worktree_name.as_str(), entry.flow.up_next))
            .collect();
        assert_eq!(
            flows,
            [("first", Some(1)), ("second", Some(2)), ("old", None)]
        );
        let first = &model.flows[0].flow;
        assert_eq!(first.start_after.as_deref(), Some("#7"));
        assert_eq!(
            first.land_after,
            Some(LandAfter::LabelOnly {
                label: "#8".to_owned(),
            })
        );
        assert_eq!(model.flows[2].flow.start_after, None);

        assert!(flow_of(1, &queued(1, Some(0))).is_err());
        let running = |id: u64, up_next: Option<u32>| api::FlowSummary {
            status: Some(api::flow_summary::Status::Running(())),
            ..queued(id, up_next)
        };
        assert!(flow_of(2, &running(2, None)).is_ok());
        assert!(flow_of(2, &running(2, Some(1))).is_err());
        assert!(flow_of(1, &running(1, None)).is_err());
    }

    #[test]
    fn land_after_keeps_the_dependency_even_when_the_label_and_awaited_flow_are_identical() {
        let waiting = |pr_url: Option<&str>| api::FlowSummary {
            pending_land_hold: Some("lands after #42".to_owned()),
            land_after: Some(api::FlowDependency {
                target: "#42".to_owned(),
                worktree: Some(2),
                pr_url: pr_url.map(str::to_owned),
            }),
            ..paused(1)
        };
        assert_eq!(
            flow_of(1, &waiting(None)).unwrap().land_after,
            Some(LandAfter::Worktree {
                label: "#42".to_owned(),
                id: 2,
            })
        );
        let url = "https://github.com/other/repo/pull/42";
        assert_eq!(
            flow_of(1, &waiting(Some(url))).unwrap().land_after,
            Some(LandAfter::PullRequest {
                label: "#42".to_owned(),
                url: url.to_owned(),
            })
        );
        assert!(flow_of(1, &waiting(Some("invalid"))).is_err());
    }

    #[test]
    fn a_waiting_flow_s_detail_leaves_out_what_its_start_dependency_already_says() {
        let waits = |detail: &str| {
            let said = api::FlowSummary {
                status: Some(api::flow_summary::Status::Queued(())),
                badge: "queued".to_owned(),
                detail: Some(detail.to_owned()),
                up_next: Some(1),
                start_after: Some(api::FlowDependency {
                    target: "#7".to_owned(),
                    worktree: None,
                    pr_url: None,
                }),
                ..paused(1)
            };
            let flow = flow_of(1, &said).unwrap();
            assert_eq!(flow.start_after.as_deref(), Some("#7"));
            flow.detail
        };
        assert_eq!(waits("starts after #7 lands"), None);
        let limited = "waiting for GitHub (retry in 30s): rate limited";
        assert_eq!(waits(limited).as_deref(), Some(limited));
    }

    #[test]
    fn a_typed_target_crosses_to_the_phone_and_back_as_the_same_dependency() {
        let url = "https://github.com/lorenzolfm/lune/pull/42".to_owned();
        let number = LandAfterTarget::PrNumber { number: 42 };
        assert_eq!(land_after_typed(" #42 "), Some(number.clone()));
        let page = LandAfterTarget::PrUrl { url };
        for link in [
            "https://github.com/lorenzolfm/lune/pull/42",
            "http://www.github.com/lorenzolfm/lune/pull/42/files",
            "github.com/lorenzolfm/lune/pull/42#issuecomment-9",
        ] {
            assert_eq!(land_after_typed(link), Some(page.clone()), "{link}");
        }
        for untold in ["", "#", "#0", "#+1", "wait", "https://example.com/pull/42"] {
            assert_eq!(land_after_typed(untold), None, "{untold}");
        }
        for target in [number, page, LandAfterTarget::Worktree { id: 7 }] {
            let asked = AskedDependency::try_from(target.clone()).unwrap();
            assert_eq!(LandAfterTarget::from(asked), target);
        }
        assert!(AskedDependency::try_from(LandAfterTarget::Worktree { id: 0 }).is_err());
        assert!(AskedDependency::try_from(LandAfterTarget::PrNumber { number: 0 }).is_err());
    }

    #[test]
    fn flow_of_normalizes_whitespace_only_detail_to_none() {
        let summary = api::FlowSummary {
            worktree: 5,
            flow_name: "ship".to_owned(),
            mode: api::FlowMode::Unattended.into(),
            step_number: 1,
            step_total: 3,
            stage_label: "implement".to_owned(),
            badge: "queued".to_owned(),
            status: Some(api::flow_summary::Status::Queued(())),
            detail: Some("   \n\t ".to_owned()),
            ..api::FlowSummary::default()
        };
        let parsed = flow_of(5, &summary).unwrap();
        assert_eq!(parsed.state, FlowState::Queued);
        assert_eq!(parsed.detail, None);
    }

    #[test]
    fn flow_of_maps_harness_next() {
        let mut summary = api::FlowSummary {
            worktree: 5,
            harness: api::Harness::ClaudeCode.into(),
            harness_next: Some(api::Harness::Codex.into()),
            flow_name: "ship".to_owned(),
            mode: api::FlowMode::Unattended.into(),
            step_number: 1,
            step_total: 3,
            stage_label: "implement".to_owned(),
            badge: "1/3 implement".to_owned(),
            status: Some(api::flow_summary::Status::Running(())),
            ..api::FlowSummary::default()
        };
        let parsed = flow_of(5, &summary).unwrap();
        assert_eq!(parsed.harness, Some(Harness::ClaudeCode));
        assert_eq!(parsed.harness_next, Some(Harness::Codex));

        summary.harness_next = None;
        assert_eq!(flow_of(5, &summary).unwrap().harness_next, None);

        summary.harness_next = Some(api::Harness::Unspecified.into());
        assert_eq!(flow_of(5, &summary).unwrap().harness_next, None);
    }

    #[test]
    fn flow_of_maps_overnight() {
        let mut summary = api::FlowSummary {
            worktree: 5,
            harness: api::Harness::ClaudeCode.into(),
            flow_name: "ship".to_owned(),
            mode: api::FlowMode::Unattended.into(),
            step_number: 1,
            step_total: 3,
            stage_label: "implement".to_owned(),
            badge: "1/3 implement".to_owned(),
            status: Some(api::flow_summary::Status::Running(())),
            overnight: true,
            ..api::FlowSummary::default()
        };
        assert!(flow_of(5, &summary).unwrap().overnight);

        summary.overnight = false;
        assert!(!flow_of(5, &summary).unwrap().overnight);

        for harness in lune_domain::agent::FlowHarness::ALL {
            let phone = Harness::from(harness.harness());
            assert_eq!(
                phone.allowed_for_overnight(),
                harness.allowed_for_overnight()
            );
        }
    }

    #[test]
    fn agent_placement_prefers_main_orchestrator_then_project_orchestrator_then_first_view() {
        let terminal_with = |id: u64, key_id: u32, role: Option<api::TerminalRole>| api::Terminal {
            id,
            state: Some(terminal::State::Running(terminal::Running {
                key: Some(key(key_id)),
                ..terminal::Running::default()
            })),
            folder: "/w".to_owned(),
            role: role.map(Into::into),
            ..api::Terminal::default()
        };
        let main_project = api::Project {
            id: 1,
            name: "Main".to_owned(),
            dir: "/w/main".to_owned(),
            holds: Some(project::Holds::Folder(api::Worktree {
                id: 10,
                name: "main-wt".to_owned(),
                folder: "/w/main".to_owned(),
                seen: Some(worktree::Seen::Unread(())),
                terminals: vec![terminal_with(
                    100,
                    10,
                    Some(api::TerminalRole::MainOrchestrator),
                )],
                ..api::Worktree::default()
            })),
            ..api::Project::default()
        };
        let first_project = api::Project {
            id: 2,
            name: "first".to_owned(),
            dir: "/w/first".to_owned(),
            holds: Some(project::Holds::Clone(project::Clone {
                worktrees: vec![
                    api::Worktree {
                        id: 20,
                        name: "first-plain-wt".to_owned(),
                        folder: "/w/first/plain".to_owned(),
                        seen: Some(worktree::Seen::Unread(())),
                        terminals: vec![terminal_with(203, 30, None)],
                        ..api::Worktree::default()
                    },
                    api::Worktree {
                        id: 21,
                        name: "first-orch-wt".to_owned(),
                        folder: "/w/first/orch".to_owned(),
                        seen: Some(worktree::Seen::Unread(())),
                        terminals: vec![terminal_with(
                            201,
                            20,
                            Some(api::TerminalRole::ProjectOrchestrator),
                        )],
                        ..api::Worktree::default()
                    },
                ],
                listing: None,
            })),
            ..api::Project::default()
        };
        let host = api::Host {
            projects: Some(kept(vec![main_project, first_project])),
            agents: vec![
                agent(1, api::Status::Busy, 40, Some(10)),
                agent(2, api::Status::Busy, 30, Some(20)),
                agent(3, api::Status::Busy, 20, Some(30)),
            ],
            ..api::Host::default()
        };
        let model = told("nixos", &host);
        let placed = |pid: u32| -> (&str, u64, &str) {
            let row = model
                .inbox
                .iter()
                .find(|row| row.pid == pid)
                .and_then(|row| row.placed.as_ref())
                .unwrap();
            (
                row.project.name.as_str(),
                row.worktree,
                row.worktree_name.as_str(),
            )
        };
        assert_eq!(placed(1), ("Main", 10, "main-wt"));
        assert_eq!(placed(2), ("first", 21, "first-orch-wt"));
        assert_eq!(placed(3), ("first", 20, "first-plain-wt"));
    }

    #[test]
    fn needs_of_keeps_first_matching_project_even_without_an_orchestrator() {
        let orch = |id: u32, role: api::TerminalRole| api::Terminal {
            id: u64::from(id),
            folder: "/w".to_owned(),
            role: Some(role.into()),
            state: Some(terminal::State::Running(terminal::Running {
                key: Some(key(id)),
                ..terminal::Running::default()
            })),
            ..api::Terminal::default()
        };
        let project_with = |id: u64, name: &str, terminals: Vec<api::Terminal>| api::Project {
            id,
            name: name.to_owned(),
            dir: format!("/w/{name}-{id}"),
            holds: Some(project::Holds::Folder(api::Worktree {
                id: id * 10,
                name: "main".to_owned(),
                folder: format!("/w/{name}-{id}"),
                seen: Some(worktree::Seen::Unread(())),
                terminals,
                ..api::Worktree::default()
            })),
            ..api::Project::default()
        };
        let need = |id: u32, project: &str, since: i64| api::Need {
            id,
            project: project.to_owned(),
            what: format!("need-{id}"),
            action: "act".to_owned(),
            since: Some(Timestamp {
                seconds: since,
                nanos: 0,
            }),
        };
        let host = api::Host {
            projects: Some(kept(vec![
                project_with(
                    1,
                    "Main",
                    vec![orch(11, api::TerminalRole::MainOrchestrator)],
                ),
                project_with(2, "lune", vec![]),
                project_with(
                    3,
                    "lune",
                    vec![orch(31, api::TerminalRole::ProjectOrchestrator)],
                ),
                project_with(
                    4,
                    "alpha",
                    vec![orch(41, api::TerminalRole::ProjectOrchestrator)],
                ),
                project_with(
                    5,
                    "alpha",
                    vec![orch(51, api::TerminalRole::ProjectOrchestrator)],
                ),
            ])),
            needs: vec![
                need(1, "lune", 400),
                need(2, "alpha", 300),
                need(3, "main", 200),
                need(4, "missing", 100),
            ],
            ..api::Host::default()
        };
        let model = told("nixos", &host);
        let terminal_of = |id: u32| {
            model
                .needs
                .iter()
                .find(|entry| entry.id == id)
                .unwrap()
                .terminal
                .clone()
        };
        assert_eq!(terminal_of(1), None);
        assert_eq!(
            terminal_of(2),
            Some(TerminalKey::of("nixos", &key(41)).unwrap())
        );
        assert_eq!(
            terminal_of(3),
            Some(TerminalKey::of("nixos", &key(11)).unwrap())
        );
        assert_eq!(terminal_of(4), None);

        let unkept_host = api::Host {
            projects: Some(api::Projects {
                held: Some(projects::Held::Unkept("disk error".to_owned())),
            }),
            needs: vec![need(10, "alpha", 100)],
            ..api::Host::default()
        };
        assert_eq!(told("nixos", &unkept_host).needs[0].terminal, None);
    }

    #[test]
    fn agents_with_invalid_terminal_keys_or_unkept_projects_stay_unplaced() {
        let mut zero_id = agent(1, api::Status::Busy, 30, None);
        zero_id.terminal = Some(key(0));
        let mut missing_made_at = agent(2, api::Status::Busy, 20, None);
        missing_made_at.terminal = Some(api::TerminalKey {
            id: 9,
            made_at: None,
        });
        let valid = agent(3, api::Status::Busy, 10, Some(9));
        let host = api::Host {
            projects: Some(kept(vec![clone_of(vec![worktree_with(5, "wt", 9)])])),
            agents: vec![zero_id, missing_made_at, valid.clone()],
            ..api::Host::default()
        };
        let model = told("nixos", &host);
        let by_pid = |pid: u32| model.inbox.iter().find(|row| row.pid == pid).unwrap();
        assert_eq!(by_pid(1).terminal, None);
        assert_eq!(by_pid(1).placed, None);
        assert!(!by_pid(1).seated);
        assert_eq!(by_pid(2).terminal, None);
        assert_eq!(by_pid(2).placed, None);
        assert!(!by_pid(2).seated);
        assert!(by_pid(3).terminal.is_some());
        assert!(by_pid(3).placed.is_some());
        assert!(by_pid(3).seated);

        for projects in [
            Some(api::Projects {
                held: Some(projects::Held::Unkept("unreadable".to_owned())),
            }),
            None,
        ] {
            let unplaced_host = api::Host {
                projects,
                agents: vec![valid.clone()],
                ..api::Host::default()
            };
            let unplaced = told("nixos", &unplaced_host);
            assert_eq!(unplaced.inbox.len(), 1);
            assert!(unplaced.inbox[0].terminal.is_some());
            assert_eq!(unplaced.inbox[0].placed, None);
            assert!(unplaced.inbox[0].seated);
        }
    }

    #[test]
    fn bridged_machines_place_agents_and_needs_against_their_own_projects() {
        let orch = |id: u32| api::Terminal {
            id: u64::from(id),
            folder: "/w".to_owned(),
            role: Some(api::TerminalRole::ProjectOrchestrator.into()),
            state: Some(terminal::State::Running(terminal::Running {
                key: Some(key(id)),
                ..terminal::Running::default()
            })),
            ..api::Terminal::default()
        };
        let local_project = api::Project {
            id: 1,
            name: "app".to_owned(),
            dir: "/w/app".to_owned(),
            holds: Some(project::Holds::Clone(project::Clone {
                worktrees: vec![api::Worktree {
                    id: 10,
                    name: "local-wt".to_owned(),
                    folder: "/w/app/local".to_owned(),
                    seen: Some(worktree::Seen::Unread(())),
                    terminals: vec![orch(7)],
                    ..api::Worktree::default()
                }],
                listing: None,
            })),
            ..api::Project::default()
        };
        let remote_project = api::Project {
            id: 2,
            name: "app".to_owned(),
            dir: "/r/app".to_owned(),
            holds: Some(project::Holds::Clone(project::Clone {
                worktrees: vec![api::Worktree {
                    id: 20,
                    name: "remote-wt".to_owned(),
                    folder: "/r/app/remote".to_owned(),
                    seen: Some(worktree::Seen::Unread(())),
                    terminals: vec![orch(7)],
                    ..api::Worktree::default()
                }],
                listing: None,
            })),
            ..api::Project::default()
        };
        let need = |id: u32, since: i64| api::Need {
            id,
            project: "app".to_owned(),
            what: format!("check-{id}"),
            action: "review".to_owned(),
            since: Some(Timestamp {
                seconds: since,
                nanos: 0,
            }),
        };
        let host = api::Host {
            id: 1,
            projects: Some(kept(vec![local_project])),
            agents: vec![agent(1, api::Status::Busy, 20, Some(7))],
            needs: vec![need(1, 20)],
            remotes: vec![
                api::Remote {
                    destination: "devbox".to_owned(),
                    reached: Some(remote::Reached::Host(remote::Host {
                        id: 2,
                        projects: Some(kept(vec![remote_project.clone()])),
                        agents: vec![agent(2, api::Status::Busy, 10, Some(7))],
                        needs: vec![need(2, 10)],
                        ..remote::Host::default()
                    })),
                },
                api::Remote {
                    destination: "offline".to_owned(),
                    reached: Some(remote::Reached::Unreached(remote::Unreached {
                        why: "ssh timed out".to_owned(),
                        since: None,
                        projects: Some(kept(vec![remote_project])),
                        ..remote::Unreached::default()
                    })),
                },
                api::Remote {
                    destination: "connecting".to_owned(),
                    reached: Some(remote::Reached::Reaching(())),
                },
            ],
            ..api::Host::default()
        };
        let model = told("nixos", &host);
        let local_agent = model.inbox.iter().find(|row| row.pid == 1).unwrap();
        let remote_agent = model.inbox.iter().find(|row| row.pid == 2).unwrap();
        assert_eq!(
            local_agent
                .placed
                .as_ref()
                .map(|placed| (placed.worktree, placed.worktree_name.as_str())),
            Some((10, "local-wt"))
        );
        assert_eq!(
            remote_agent
                .placed
                .as_ref()
                .map(|placed| (placed.worktree, placed.worktree_name.as_str())),
            Some((20, "remote-wt"))
        );
        assert_eq!(
            local_agent.terminal,
            Some(TerminalKey::of("nixos", &key(7)).unwrap())
        );
        assert_eq!(
            remote_agent.terminal,
            Some(TerminalKey::of("devbox", &key(7)).unwrap())
        );
        let local_need = model.needs.iter().find(|entry| entry.id == 1).unwrap();
        let remote_need = model.needs.iter().find(|entry| entry.id == 2).unwrap();
        assert_eq!(
            local_need.terminal,
            Some(TerminalKey::of("nixos", &key(7)).unwrap())
        );
        assert_eq!(
            remote_need.terminal,
            Some(TerminalKey::of("devbox", &key(7)).unwrap())
        );
        assert_eq!(model.machines.len(), 4);
    }

    #[test]
    fn main_only_host_places_its_agent_and_resolves_main_need_without_projects() {
        let main_project = api::Project {
            id: 40,
            name: "Main".to_owned(),
            dir: "/state/main".to_owned(),
            holds: Some(project::Holds::Folder(api::Worktree {
                id: 400,
                name: "Main".to_owned(),
                folder: "/state/main".to_owned(),
                seen: Some(worktree::Seen::Unread(())),
                terminals: vec![api::Terminal {
                    id: 41,
                    folder: "/state/main".to_owned(),
                    role: Some(api::TerminalRole::MainOrchestrator.into()),
                    state: Some(terminal::State::Running(terminal::Running {
                        key: Some(key(41)),
                        ..terminal::Running::default()
                    })),
                    ..api::Terminal::default()
                }],
                ..api::Worktree::default()
            })),
            ..api::Project::default()
        };
        let host = api::Host {
            projects: Some(kept(vec![main_project])),
            agents: vec![agent(1, api::Status::Busy, 10, Some(41))],
            needs: vec![api::Need {
                id: 1,
                project: "main".to_owned(),
                what: "check".to_owned(),
                action: "review".to_owned(),
                since: None,
            }],
            ..api::Host::default()
        };
        let model = told("nixos", &host);
        assert_eq!(
            model.machines[0].held,
            Held::Kept {
                projects: Vec::new()
            }
        );
        assert_eq!(
            model.inbox[0]
                .placed
                .as_ref()
                .map(|placed| (placed.project.name.as_str(), placed.worktree)),
            Some(("Main", 400))
        );
        assert_eq!(
            model.needs[0].terminal,
            Some(TerminalKey::of("nixos", &key(41)).unwrap())
        );
    }

    #[test]
    #[should_panic(expected = "assertion `left == right` failed")]
    fn placements_rejects_lookup_from_another_machine() {
        let placements = Placements::empty("nixos");
        let far = TerminalKey::of("devbox", &key(7)).unwrap();
        let _ = placements.get(&far);
    }

    #[test]
    fn terminal_key_from_parts_builds_valid_key_and_rejects_empty_or_zero_id() {
        let built = terminal_key_from_parts(" devbox ", 7, 123_456).expect("valid terminal key");
        assert_eq!(built.machine(), "devbox");
        assert_eq!(built.id.get(), 7);
        assert_eq!(built.made, Made::from_nanos(123_456));
        assert!(terminal_key_from_parts("   ", 7, 123_456).is_none());
        assert!(terminal_key_from_parts("devbox", 0, 123_456).is_none());
    }

    #[test]
    fn launch_warnings_project_local_and_remote_while_filtering_invalid_and_duplicates() {
        let warning = |pid, number, text: &str| api::LaunchWarning {
            pid,
            number,
            text: text.to_owned(),
        };
        let host = api::Host {
            launch_warnings: vec![
                warning(0, 1, "zero pid"),
                warning(42, 0, "zero number"),
                warning(42, 1, "   "),
                warning(42, 2, "  local mcp failed  "),
                warning(42, 2, "duplicate local"),
                warning(42, 3, &"x".repeat(launch_warnings::TEXT_BYTES_MAX + 1)),
            ],
            remotes: vec![api::Remote {
                destination: "lorenzo@mac".to_owned(),
                reached: Some(remote::Reached::Host(remote::Host {
                    launch_warnings: vec![
                        warning(0, 5, "bad remote"),
                        warning(99, 1, "remote mcp \x1b[31mfailed\u{202e}"),
                        warning(99, 1, "duplicate remote"),
                    ],
                    ..remote::Host::default()
                })),
            }],
            ..api::Host::default()
        };
        let model = told("nixos", &host);
        assert_eq!(
            model.launch_warnings,
            vec![
                LaunchWarning {
                    machine: "nixos".to_owned(),
                    pid: 42,
                    number: 2,
                    text: "local mcp failed".to_owned(),
                },
                LaunchWarning {
                    machine: "lorenzo@mac".to_owned(),
                    pid: 99,
                    number: 1,
                    text: "remote mcp \\x1b[31mfailed\\u{202e}".to_owned(),
                },
            ]
        );

        let flood: Vec<api::LaunchWarning> = (1..=u64::try_from(launch_warnings::MAX + 8).unwrap())
            .map(|n| warning(55, n, &format!("warning {n}")))
            .collect();
        let flooded = told(
            "nixos",
            &api::Host {
                launch_warnings: flood,
                ..api::Host::default()
            },
        );
        assert_eq!(flooded.launch_warnings.len(), launch_warnings::MAX);
    }

    #[test]
    fn telling_rebases_own_bridged_and_unreached_timestamps_once() {
        use lune_protocol::clock::ClockSkew;
        use prost_types::Timestamp;

        let phone_now = UNIX_EPOCH + Duration::from_secs(20_000);
        let gateway_now = phone_now + Duration::from_mins(5);
        let remote_now = gateway_now - Duration::from_mins(5);

        let mut gateway_clock = ClockSkew::new();
        let gw_offset = gateway_clock.observe(gateway_now, Some(Timestamp::from(remote_now)));
        let mut bridged_host = remote::Host {
            agents: vec![api::Agent {
                pid: 42,
                reported_status: Some(api::agent::ReportedStatus::Blocked(api::BlockedStatus {
                    reason: Some(api::blocked_status::Reason::Known(
                        api::WaitingFor::PermissionPrompt.into(),
                    )),
                    message: None,
                })),
                status_since: Some(Timestamp::from(remote_now - Duration::from_secs(30))),
                started_at: Some(Timestamp::from(remote_now - Duration::from_secs(90))),
                ..api::Agent::default()
            }],
            needs: vec![api::Need {
                id: 1,
                project: "lune".to_owned(),
                what: "approve".to_owned(),
                action: "open".to_owned(),
                since: Some(Timestamp::from(remote_now - Duration::from_secs(45))),
            }],
            ..remote::Host::default()
        };
        gw_offset.rebase_remote_host(&mut bridged_host);

        let host = api::Host {
            server_now: Some(Timestamp::from(gateway_now)),
            agents: vec![api::Agent {
                pid: 7,
                reported_status: Some(api::agent::ReportedStatus::Working(())),
                status_since: Some(Timestamp::from(gateway_now - Duration::from_secs(15))),
                started_at: Some(Timestamp::from(gateway_now - Duration::from_secs(60))),
                ..api::Agent::default()
            }],
            needs: vec![api::Need {
                id: 2,
                project: "lune".to_owned(),
                what: "review".to_owned(),
                action: "open".to_owned(),
                since: Some(Timestamp::from(gateway_now - Duration::from_secs(25))),
            }],
            remotes: vec![
                api::Remote {
                    destination: "far".to_owned(),
                    reached: Some(remote::Reached::Host(bridged_host)),
                },
                api::Remote {
                    destination: "away".to_owned(),
                    reached: Some(remote::Reached::Unreached(remote::Unreached {
                        since: Some(Timestamp::from(gateway_now - Duration::from_secs(50))),
                        why: "offline".to_owned(),
                        ..remote::Unreached::default()
                    })),
                },
            ],
            ..api::Host::default()
        };

        let mut phone_clock = ClockSkew::new();
        let phone_offset = phone_clock.observe(phone_now, host.server_now);
        let telling = Telling::of_rebased("gateway", &host, phone_offset);

        assert_eq!(
            telling.own.agents[0].since,
            Some(phone_now - Duration::from_secs(15))
        );
        assert_eq!(
            telling.own.agents[0].started_at,
            Some(phone_now - Duration::from_secs(60))
        );
        assert_eq!(
            telling.own.needs[0].since,
            Some(phone_now - Duration::from_secs(25))
        );

        let far = telling
            .bridged
            .iter()
            .find(|seat| seat.machine.name == "far")
            .unwrap();
        assert_eq!(
            far.agents[0].since,
            Some(phone_now - Duration::from_secs(30))
        );
        assert_eq!(
            far.needs[0].since,
            Some(phone_now - Duration::from_secs(45))
        );

        let away = telling
            .bridged
            .iter()
            .find(|seat| seat.machine.name == "away")
            .unwrap();
        let Reached::Unreached { since, .. } = &away.machine.reached else {
            panic!("away is unreached");
        };
        assert_eq!(*since, Some(phone_now - Duration::from_secs(50)));
    }

    #[test]
    fn rows_listed_errors_map_to_held_unkept_and_preserve_missing_and_renamed() {
        let mut valid_wt = worktree_with(5, "fix", 9);
        valid_wt.renamed = true;
        let mut valid_project = clone_of(vec![valid_wt]);
        valid_project.missing = true;
        let valid_host = api::Host {
            projects: Some(kept(vec![valid_project])),
            ..api::Host::default()
        };
        let valid_model = told("nixos", &valid_host);
        let project = first_project(&valid_model);
        assert!(project.missing);
        assert!(project.holds.worktrees()[0].renamed);

        let dup_worktree = api::Host {
            projects: Some(kept(vec![clone_of(vec![
                worktree_with(5, "a", 9),
                worktree_with(5, "b", 10),
            ])])),
            ..api::Host::default()
        };
        assert!(matches!(
            here(&told("nixos", &dup_worktree)),
            Held::Unkept { .. }
        ));

        let dup_key = api::Host {
            projects: Some(kept(vec![clone_of(vec![
                worktree_with(5, "a", 9),
                worktree_with(6, "b", 9),
            ])])),
            ..api::Host::default()
        };
        assert!(matches!(
            here(&told("nixos", &dup_key)),
            Held::Unkept { .. }
        ));

        let bad_folder = api::Host {
            projects: Some(kept(vec![api::Project {
                id: 1,
                name: "lune".to_owned(),
                dir: "/w/lune".to_owned(),
                holds: Some(project::Holds::Folder(worktree_with(5, "elsewhere", 9))),
                ..api::Project::default()
            }])),
            ..api::Host::default()
        };
        assert!(matches!(
            here(&told("nixos", &bad_folder)),
            Held::Unkept { .. }
        ));
    }

    #[test]
    fn terminal_key_of_matches_domain_validation() {
        let valid = key(12);
        let domain = lune_domain::mux::TerminalKey::of(&valid).unwrap();
        let phone = TerminalKey::of("nixos", &valid).unwrap();
        assert_eq!(phone.id, domain.id);
        assert_eq!(phone.made, domain.made);
        assert_eq!(phone.machine(), "nixos");

        for invalid in [
            key(0),
            api::TerminalKey {
                id: 12,
                made_at: None,
            },
        ] {
            assert_eq!(
                TerminalKey::of("nixos", &invalid).unwrap_err(),
                lune_domain::mux::TerminalKey::of(&invalid).unwrap_err()
            );
        }
    }
}

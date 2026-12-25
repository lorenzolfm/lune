use std::collections::BTreeMap;
use std::num::NonZeroU32;
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use lune_domain::agent::{FlowHarness, Harness};
use lune_domain::flows::{FlowStatus, StepAt};
use lune_domain::mux::TerminalKey;
use lune_domain::projects::{ViewId, WorktreeId};
use lune_domain::review_watch::WATCHED_PRS_MAX;
use lune_domain::rows::{self, FlowRow};
use lune_protocol::agent_status::{AgentStatus, BlockedReason};
use lune_protocol::github::{PullRequest, State as PullState};
use lune_protocol::telemetry::{self, AgentUsage, UsageWindow, UsedPermille};
use luned::api::{self, Host};
use luned::hardware::Use;

use crate::agents;
use crate::hardware;
use crate::machines::{self, Machine};
use crate::projected::Projected;

use super::plots::sanitize_inline;

pub const PROJECT_SPEND_TOP: usize = 4;

const _: () = assert!(PROJECT_SPEND_TOP >= 1);

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Jump {
    View {
        on: Machine,
        worktree: WorktreeId,
        view: ViewId,
    },
    Worktree {
        on: Machine,
        worktree: WorktreeId,
    },
    Machine(Machine),
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct NeedTarget {
    pub on: Machine,
    pub id: NonZeroU32,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct AutomationTarget {
    pub on: Machine,
    pub id: String,
    pub name: String,
    pub paused: bool,
}

impl AutomationTarget {
    #[must_use]
    pub(super) fn is_same_automation(&self, other: &AutomationTarget) -> bool {
        self.on == other.on && self.id == other.id
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct AutomationRunDetail {
    pub id: String,
    pub trigger: String,
    pub status: api::AutomationRunStatus,
    pub started_at: Option<SystemTime>,
    pub finished_at: Option<SystemTime>,
    pub summary: Option<String>,
    pub error: Option<String>,
    pub precheck_exit_code: Option<i32>,
}

impl AutomationRunDetail {
    #[must_use]
    pub fn of_api(run: &api::AutomationRun) -> AutomationRunDetail {
        AutomationRunDetail {
            id: run.id.clone(),
            trigger: run.trigger.clone(),
            status: api::AutomationRunStatus::try_from(run.status)
                .unwrap_or(api::AutomationRunStatus::Unspecified),
            started_at: run.started_at.and_then(|ts| SystemTime::try_from(ts).ok()),
            finished_at: run.finished_at.and_then(|ts| SystemTime::try_from(ts).ok()),
            summary: run.summary.clone(),
            error: run.error.clone(),
            precheck_exit_code: run.precheck_exit_code,
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct AutomationDetail {
    pub id: String,
    pub name: String,
    pub project: String,
    pub prompt: String,
    pub schedule_label: String,
    pub timezone: String,
    pub paused: bool,
    pub quiet: bool,
    pub session_mode: api::AutomationSessionMode,
    pub missed_run_grace_minutes: u32,
    pub precheck: Option<String>,
    pub precheck_timeout_secs: u32,
    pub next_run_at: Option<SystemTime>,
    pub last_run_at: Option<SystemTime>,
    pub last_run_status: api::AutomationRunStatus,
    pub recent_runs: Vec<AutomationRunDetail>,
}

impl AutomationDetail {
    #[must_use]
    pub fn of_api(job: &api::AutomationJob, runs: &[api::AutomationRun]) -> AutomationDetail {
        let schedule_label = luned::automations::schedule::Schedule::of_api(job.schedule.clone())
            .map_or_else(|_| "-".to_owned(), |schedule| schedule.label());
        AutomationDetail {
            id: job.id.clone(),
            name: job.name.clone(),
            project: job.project.clone(),
            prompt: job.prompt.clone(),
            schedule_label,
            timezone: job.timezone.clone(),
            paused: job.paused,
            quiet: job.quiet,
            session_mode: api::AutomationSessionMode::try_from(job.session_mode)
                .unwrap_or(api::AutomationSessionMode::Fresh),
            missed_run_grace_minutes: job.missed_run_grace_minutes,
            precheck: job.precheck.clone(),
            precheck_timeout_secs: job.precheck_timeout_secs,
            next_run_at: job.next_run_at.and_then(|ts| SystemTime::try_from(ts).ok()),
            last_run_at: job.last_run_at.and_then(|ts| SystemTime::try_from(ts).ok()),
            last_run_status: api::AutomationRunStatus::try_from(job.last_run_status)
                .unwrap_or(api::AutomationRunStatus::Unspecified),
            recent_runs: runs.iter().map(AutomationRunDetail::of_api).collect(),
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum State {
    Blocked,
    Error,
    Working,
    Idle,
    Done,
    Stopped,
    Other,
}

impl State {
    fn of(status: &AgentStatus) -> Option<State> {
        Some(match status {
            AgentStatus::Blocked { .. } => State::Blocked,
            AgentStatus::Error { .. } => State::Error,
            AgentStatus::Working => State::Working,
            AgentStatus::Idle => State::Idle,
            AgentStatus::Done { .. } => State::Done,
            AgentStatus::Stopped => State::Stopped,
            AgentStatus::Other(_) | AgentStatus::Unreported => State::Other,
            AgentStatus::Shell => return None,
        })
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Cost {
    Reported(u64),
    Unreported,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct AgentLine {
    pub name: String,
    pub spot: Option<Spot>,
    pub harness: Option<Harness>,
    pub state: State,
    pub reason: Option<String>,
    pub since: Option<SystemTime>,
    pub context: Option<UsedPermille>,
    pub cost: Cost,
    pub usage: Option<AgentUsage>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Place {
    pub project: String,
    pub worktree: String,
    pub flow: Option<String>,
}

impl Place {
    #[must_use]
    pub fn named(&self) -> String {
        format!("{}/{}", self.project, self.worktree)
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Spot {
    pub place: Place,
    pub jump: Jump,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct FlowLine {
    pub harness: Option<Harness>,
    pub harness_next: Option<FlowHarness>,
    pub name: String,
    pub place: Place,
    pub step: StepAt,
    pub stage: String,
    pub badge: String,
    pub status: FlowStatus,
    pub detail: Option<String>,
    pub awaiting_idle: Option<String>,
    pub limit_resets_at: Option<SystemTime>,
    pub up_next: Option<NonZeroU32>,
    pub pending_land_hold: Option<String>,
    pub land_after: Option<String>,
    pub since: Option<SystemTime>,
    pub jump: Jump,
}

impl FlowLine {
    #[must_use]
    pub fn placed(&self) -> String {
        if self.name == self.place.worktree {
            self.place.project.clone()
        } else {
            self.place.named()
        }
    }
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Checks {
    pub pending: u32,
    pub failed: u32,
    pub passed: u32,
}

impl Checks {
    #[must_use]
    pub const fn total(self) -> u32 {
        self.pending
            .saturating_add(self.failed)
            .saturating_add(self.passed)
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct PullLine {
    pub number: String,
    pub spot: Option<Spot>,
    pub draft: bool,
    pub conflicting: bool,
    pub checks: Checks,
}

impl PullLine {
    #[must_use]
    pub const fn needs_you(&self) -> bool {
        self.checks.failed > 0 || self.conflicting
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ReviewLine {
    pub number: String,
    pub spot: Option<Spot>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct AskLine {
    pub id: NonZeroU32,
    pub project: String,
    pub what: String,
    pub action: String,
    pub since: Option<SystemTime>,
    pub jump: Jump,
}

impl AskLine {
    fn of(on: &Machine, id: NonZeroU32, need: &api::Need, projects: &[rows::Project]) -> AskLine {
        assert_eq!(id.get(), need.id);
        let jump = match crate::projected::orchestrator(projects, &need.project) {
            Some((_, worktree, view)) => Jump::View {
                on: on.clone(),
                worktree: worktree.id,
                view,
            },
            None => Jump::Machine(on.clone()),
        };
        AskLine {
            id,
            project: sanitize_inline(&need.project),
            what: sanitize_inline(&need.what),
            action: sanitize_inline(&need.action),
            since: need
                .since
                .and_then(|since| SystemTime::try_from(since).ok()),
            jump,
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Reach {
    Here,
    Reached,
    Reaching,
    Unreached(String),
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct AutomationLine {
    pub id: String,
    pub name: String,
    pub project: String,
    pub schedule_label: String,
    pub timezone: String,
    pub paused: bool,
    pub next_run_at: Option<SystemTime>,
    pub last_run_at: Option<SystemTime>,
    pub last_run_status: api::AutomationRunStatus,
    pub recent_statuses: Vec<api::AutomationRunStatus>,
}

impl AutomationLine {
    fn of(summary: &api::AutomationSummary) -> AutomationLine {
        AutomationLine {
            id: sanitize_inline(&summary.id),
            name: sanitize_inline(&summary.name),
            project: sanitize_inline(&summary.project),
            schedule_label: sanitize_inline(&summary.schedule_label),
            timezone: sanitize_inline(&summary.timezone),
            paused: summary.paused,
            next_run_at: summary
                .next_run_at
                .and_then(|ts| SystemTime::try_from(ts).ok()),
            last_run_at: summary
                .last_run_at
                .and_then(|ts| SystemTime::try_from(ts).ok()),
            last_run_status: api::AutomationRunStatus::try_from(summary.last_run_status)
                .unwrap_or(api::AutomationRunStatus::Unspecified),
            recent_statuses: summary
                .recent_statuses
                .iter()
                .filter_map(|&raw| api::AutomationRunStatus::try_from(raw).ok())
                .collect(),
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct MachineWork {
    pub on: Machine,
    pub name: String,
    pub reach: Reach,
    pub agents: Vec<AgentLine>,
    pub flows: Vec<FlowLine>,
    pub pulls: Vec<PullLine>,
    pub reviews: Vec<ReviewLine>,
    pub asks: Vec<AskLine>,
    pub automations: Vec<AutomationLine>,
}

impl MachineWork {
    #[must_use]
    pub fn jump(&self) -> Option<Jump> {
        match self.reach {
            Reach::Here | Reach::Reached => Some(Jump::Machine(self.on.clone())),
            Reach::Reaching | Reach::Unreached(_) => None,
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct GitHubQuotaView {
    pub limit: u32,
    pub remaining: u32,
    pub resets_at: SystemTime,
}

impl GitHubQuotaView {
    fn of(quota: &api::GitHubQuota) -> Option<GitHubQuotaView> {
        if quota.limit == 0 {
            return None;
        }
        let resets_at = UNIX_EPOCH.checked_add(Duration::from_secs(quota.reset_secs))?;
        Some(GitHubQuotaView {
            limit: quota.limit,
            remaining: quota.remaining.min(quota.limit),
            resets_at,
        })
    }

    #[must_use]
    pub fn used_permille(self) -> UsedPermille {
        let used = self.limit.saturating_sub(self.remaining);
        let permille = u64::from(used)
            .saturating_mul(1000)
            .div_euclid(u64::from(self.limit.max(1)))
            .min(1000) as u16;
        UsedPermille::try_new(permille).expect("github used permille is bounded to 0..=1000")
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct GitHubBudgetView {
    pub rest: Option<GitHubQuotaView>,
    pub graphql: Option<GitHubQuotaView>,
    pub backoff_until: Option<SystemTime>,
    pub rate_limit_hits: u64,
}

impl GitHubBudgetView {
    fn of(budget: &api::GitHubBudget) -> Option<GitHubBudgetView> {
        let rest = budget.rest.as_ref().and_then(GitHubQuotaView::of);
        let graphql = budget.graphql.as_ref().and_then(GitHubQuotaView::of);
        let backoff_until = budget
            .backoff_until_secs
            .and_then(|secs| UNIX_EPOCH.checked_add(Duration::from_secs(secs)));
        if rest.is_none()
            && graphql.is_none()
            && backoff_until.is_none()
            && budget.rate_limit_hits == 0
        {
            return None;
        }
        Some(GitHubBudgetView {
            rest,
            graphql,
            backoff_until,
            rate_limit_hits: budget.rate_limit_hits,
        })
    }
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Work {
    pub machines: Vec<MachineWork>,
    pub github_budget: Option<GitHubBudgetView>,
}

struct Held<'a> {
    agents: &'a [api::Agent],
    pulls: &'a [api::PullRequest],
    watched: &'a [api::WatchedReview],
    needs: &'a [api::Need],
    automations: &'a [api::AutomationSummary],
}

impl Work {
    #[must_use]
    pub fn context_of(
        &self,
        on: &Machine,
        worktree: WorktreeId,
        view: ViewId,
    ) -> Option<UsedPermille> {
        let wanted = Jump::View {
            on: on.clone(),
            worktree,
            view,
        };
        let machine = self.machines.iter().find(|machine| machine.on == *on)?;
        let mut agents = machine.agents.iter();
        let agent = agents.find(|agent| agent.spot.as_ref().is_some_and(|it| it.jump == wanted))?;
        agent.context
    }

    #[must_use]
    pub fn of(host: &Host, projected: &Projected, here: &str) -> Work {
        let mut machines = vec![machine_work(
            &Machine::Local,
            here.to_owned(),
            Reach::Here,
            &Held {
                agents: &host.agents,
                pulls: &host.pull_requests,
                watched: &host.watched_reviews,
                needs: &host.needs,
                automations: &host.automations,
            },
            projected,
        )];
        let named = machines::named_once(&host.remotes);
        for (remote, destination) in host.remotes.iter().zip(named) {
            if machines.len() >= hardware::MACHINES_MAX {
                break;
            }
            let Some(destination) = destination else {
                continue;
            };
            let on = Machine::Remote(destination.clone());
            let name = destination.to_string();
            let empty = Held {
                agents: &[],
                pulls: &[],
                watched: &[],
                needs: &[],
                automations: &[],
            };
            let work = match &remote.reached {
                Some(api::remote::Reached::Here(())) => continue,
                Some(api::remote::Reached::Host(far)) => {
                    let held = Held {
                        agents: &far.agents,
                        pulls: &far.pull_requests,
                        watched: &far.watched_reviews,
                        needs: &far.needs,
                        automations: &far.automations,
                    };
                    machine_work(&on, name, Reach::Reached, &held, projected)
                }
                Some(api::remote::Reached::Unreached(unreached)) => {
                    let clean = sanitize_inline(&unreached.why);
                    let why = clean.trim();
                    let why = if why.is_empty() { "unreached" } else { why };
                    machine_work(
                        &on,
                        name,
                        Reach::Unreached(why.to_owned()),
                        &empty,
                        projected,
                    )
                }
                Some(api::remote::Reached::Reaching(())) | None => {
                    machine_work(&on, name, Reach::Reaching, &empty, projected)
                }
            };
            machines.push(work);
        }
        assert!(
            !machines.is_empty(),
            "the dashboard always shows this machine"
        );
        assert!(
            machines.len() <= hardware::MACHINES_MAX,
            "machines stay within hardware polling bound"
        );
        let github_budget = host.github_budget.as_ref().and_then(GitHubBudgetView::of);
        Work {
            machines,
            github_budget,
        }
    }

    #[must_use]
    pub fn reached(&self) -> Vec<Machine> {
        let reached = self
            .machines
            .iter()
            .filter(|it| matches!(it.reach, Reach::Here | Reach::Reached));
        reached.map(|it| it.on.clone()).collect()
    }
}

fn machine_work(
    on: &Machine,
    name: String,
    reach: Reach,
    held: &Held<'_>,
    projected: &Projected,
) -> MachineWork {
    let projects = projected.projects(on);
    let spot_of_folder = |folder: &str| {
        projects.iter().find_map(|project| {
            let worktree = project
                .worktrees()
                .iter()
                .find(|it| it.folder.as_str() == folder)?;
            Some(Spot {
                place: place(project, worktree),
                jump: Jump::Worktree {
                    on: on.clone(),
                    worktree: worktree.id,
                },
            })
        })
    };
    let mut agents: Vec<AgentLine> = held
        .agents
        .iter()
        .filter_map(|agent| agent_line(on, agent, projects))
        .collect();
    agents.sort_by_key(|agent| (agent.state, agent.since));
    let mut flows = Vec::new();
    for project in projects {
        for worktree in project.worktrees() {
            let Some(flow) = &worktree.flow else {
                continue;
            };
            flows.push(flow_line(on, project, worktree, flow));
        }
    }
    let pulls = held
        .pulls
        .iter()
        .filter_map(|pull| {
            let parsed = PullRequest::of_api(pull)?;
            let PullState::Open { draft, checks, .. } = parsed.state else {
                return None;
            };
            let checks = checks.unwrap_or_default();
            Some(PullLine {
                number: format!("#{}", parsed.number().get()),
                spot: spot_of_folder(&pull.dir),
                draft,
                conflicting: parsed.has_conflicts(),
                checks: Checks {
                    pending: checks.pending,
                    failed: checks.failed,
                    passed: checks.passed,
                },
            })
        })
        .collect();
    let ready = i32::from(api::WatchedReviewState::Ready);
    let reviews = held
        .watched
        .iter()
        .take(WATCHED_PRS_MAX)
        .filter(|watched| watched.state == ready && !watched.hidden)
        .map(|watched| ReviewLine {
            number: pull_number(&watched.pr_url),
            spot: watched.worktree_dir.as_deref().and_then(spot_of_folder),
        })
        .collect();
    let asks = lune_protocol::needs::open(held.needs)
        .map(|(id, need)| AskLine::of(on, id, need, projects))
        .collect();
    let automations = held.automations.iter().map(AutomationLine::of).collect();
    MachineWork {
        on: on.clone(),
        name,
        reach,
        agents,
        flows,
        pulls,
        reviews,
        asks,
        automations,
    }
}

fn place(project: &rows::Project, worktree: &rows::Worktree) -> Place {
    Place {
        project: project.name.to_string(),
        worktree: worktree.name.to_string(),
        flow: worktree
            .flow
            .as_ref()
            .map(|flow| flow.flow_name.to_string()),
    }
}

fn agent_line(on: &Machine, agent: &api::Agent, projects: &[rows::Project]) -> Option<AgentLine> {
    let status = AgentStatus::of_api(agent);
    let state = State::of(&status)?;
    let reason = match &status {
        AgentStatus::Blocked { reason, .. } => Some(blocked_phrase(reason)),
        AgentStatus::Error { message } => Some(message.as_ref().map_or_else(
            || "errored".to_owned(),
            |m| {
                let clean = sanitize_inline(m.as_str());
                let trimmed = clean.trim();
                if trimmed.is_empty() {
                    "errored".to_owned()
                } else {
                    trimmed.to_owned()
                }
            },
        )),
        AgentStatus::Working
        | AgentStatus::Idle
        | AgentStatus::Stopped
        | AgentStatus::Done { .. }
        | AgentStatus::Shell
        | AgentStatus::Other(_)
        | AgentStatus::Unreported => None,
    };
    let key = agent
        .terminal
        .as_ref()
        .and_then(|key| TerminalKey::of(key).ok());
    let spot = key.and_then(|key| {
        projects.iter().find_map(|project| {
            let (worktree, view) = project.view_of(key)?;
            let held = project.worktrees().iter().find(|it| it.id == worktree)?;
            Some(Spot {
                place: place(project, held),
                jump: Jump::View {
                    on: on.clone(),
                    worktree,
                    view,
                },
            })
        })
    });
    let telemetry = agent.parsed_telemetry();
    let usage = telemetry.as_ref().and_then(|it| it.usage().cloned());
    let cost = usage
        .as_ref()
        .and_then(AgentUsage::session_cost_micro_usd)
        .map_or(Cost::Unreported, Cost::Reported);
    let harness = agents::of(agent);
    let name = agent_name(agent, harness);
    let since = agent
        .status_since
        .and_then(|at| SystemTime::try_from(at).ok());
    Some(AgentLine {
        name,
        spot,
        harness,
        state,
        reason,
        since,
        context: telemetry
            .as_ref()
            .and_then(telemetry::AgentTelemetry::context)
            .map(|context| context.used_permille),
        cost,
        usage,
    })
}

fn agent_name(agent: &api::Agent, harness: Option<Harness>) -> String {
    let named = agent.name.as_ref();
    let given = named.and_then(|name| name.given());
    let auto = named.and_then(|name| name.auto());
    let topic = agent.live_topic();
    let program = harness
        .map(Harness::program)
        .or_else(|| agent.custom_harness_name())
        .unwrap_or("agent");
    let raw = given.or(topic).or(auto).unwrap_or(program);
    let clean = sanitize_inline(raw);
    let trimmed = clean.trim();
    if trimmed.is_empty() {
        program.to_owned()
    } else {
        trimmed.to_owned()
    }
}

fn blocked_phrase(reason: &BlockedReason) -> String {
    match reason {
        BlockedReason::Permission => "asks permission".to_owned(),
        BlockedReason::Question => "asks a question".to_owned(),
        BlockedReason::Auth => "needs sign-in".to_owned(),
        BlockedReason::Dialog => "dialog open".to_owned(),
        BlockedReason::Other(word) => sanitize_inline(word.as_str()),
        BlockedReason::Unspecified => "waits for input".to_owned(),
    }
}

fn flow_line(
    on: &Machine,
    project: &rows::Project,
    worktree: &rows::Worktree,
    flow: &FlowRow,
) -> FlowLine {
    let jump = match flow.active_view {
        Some(view) if worktree.view(view).is_some() => Jump::View {
            on: on.clone(),
            worktree: worktree.id,
            view,
        },
        Some(_) | None => Jump::Worktree {
            on: on.clone(),
            worktree: worktree.id,
        },
    };
    FlowLine {
        harness: flow.harness,
        harness_next: flow.harness_next,
        name: sanitize_inline(flow.title_or(worktree.name.as_str())),
        place: place(project, worktree),
        step: flow.step,
        stage: sanitize_inline(flow.stage_label.as_ref()),
        badge: sanitize_inline(&flow.badge),
        status: flow.status,
        detail: flow.detail.as_deref().map(sanitize_inline),
        awaiting_idle: flow.awaiting_idle.as_deref().map(sanitize_inline),
        limit_resets_at: flow.limit_resets_at,
        up_next: flow.up_next,
        pending_land_hold: flow.pending_land_hold.as_deref().map(sanitize_inline),
        land_after: flow
            .land_after
            .as_ref()
            .map(|dep| sanitize_inline(&dep.target)),
        since: flow.since,
        jump,
    }
}

fn pull_number(url: &str) -> String {
    let tail = url.trim_end_matches('/').rsplit('/').next().unwrap_or("");
    if !tail.is_empty() && tail.bytes().all(|byte| byte.is_ascii_digit()) {
        format!("#{tail}")
    } else {
        sanitize_inline(url)
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Gauges {
    pub used: Option<Use>,
    pub samples: Vec<Use>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Board {
    pub(super) machines: Vec<(MachineWork, Gauges)>,
    pub(super) github_budget: Option<GitHubBudgetView>,
    pub(super) wall: SystemTime,
}

impl Board {
    #[must_use]
    pub fn new(work: Work, poll: &hardware::Poll, wall: SystemTime) -> Board {
        let Work {
            machines,
            github_budget,
        } = work;
        let machines = machines
            .into_iter()
            .map(|machine| {
                let gauges = Gauges {
                    used: poll.used(&machine.on),
                    samples: poll.samples(&machine.on),
                };
                (machine, gauges)
            })
            .collect();
        Board {
            machines,
            github_budget,
            wall,
        }
    }

    #[must_use]
    pub(super) fn view(&self) -> BoardView<'_> {
        BoardView::of(self)
    }

    #[cfg(test)]
    #[must_use]
    pub fn jumps(&self) -> Vec<Jump> {
        let view = self.view();
        let mut jumps = Vec::new();
        jumps.extend(view.needs.iter().filter_map(|it| it.kind.jump().cloned()));
        jumps.extend(view.flows.iter().map(|it| it.flow.jump.clone()));
        jumps.extend(
            view.agents
                .iter()
                .filter_map(|it| it.agent.spot.as_ref().map(|spot| spot.jump.clone())),
        );
        jumps.extend(
            view.pulls
                .iter()
                .filter_map(|it| it.pull.spot.as_ref().map(|spot| spot.jump.clone())),
        );
        jumps.extend(view.machines.iter().filter_map(|it| it.jump.clone()));
        jumps
    }
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(super) struct Spend {
    pub micro_usd: u64,
    pub reported: usize,
    pub unreported: usize,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) enum SpendLabel {
    Project(String),
    Other,
}

impl SpendLabel {
    #[must_use]
    pub fn as_str(&self) -> &str {
        match self {
            SpendLabel::Project(name) => name.as_str(),
            SpendLabel::Other => "other",
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) struct ProjectSpend {
    pub label: SpendLabel,
    pub micro_usd: u64,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) struct HarnessQuota {
    pub harness: Harness,
    pub windows: Vec<UsageWindow>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) struct UsageView {
    pub quotas: Vec<HarnessQuota>,
    pub total_spend: Spend,
    pub project_spend: Vec<ProjectSpend>,
    pub has_agents: bool,
    pub github_budget: Option<GitHubBudgetView>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum NeedsKind<'a> {
    Asked(&'a AskLine),
    AgentError(Option<&'a Spot>),
    Pull(Option<&'a Spot>),
    Flow(&'a FlowLine),
    AgentBlocked(Option<&'a Spot>),
    Review(Option<&'a Spot>),
}

impl<'a> NeedsKind<'a> {
    pub fn jump(self) -> Option<&'a Jump> {
        match self {
            Self::Asked(ask) => Some(&ask.jump),
            Self::Flow(flow) => Some(&flow.jump),
            Self::AgentError(spot)
            | Self::Pull(spot)
            | Self::AgentBlocked(spot)
            | Self::Review(spot) => spot.map(|spot| &spot.jump),
        }
    }

    #[must_use]
    pub const fn label(self) -> &'static str {
        match self {
            NeedsKind::AgentError(_) | NeedsKind::AgentBlocked(_) => "agent",
            NeedsKind::Pull(_) => "PR",
            NeedsKind::Flow(_) => "flow",
            NeedsKind::Review(_) => "review",
            NeedsKind::Asked(_) => "asked",
        }
    }

    #[must_use]
    pub const fn is_failed(self) -> bool {
        matches!(self, NeedsKind::AgentError(_) | NeedsKind::Pull(_))
    }

    #[must_use]
    const fn sort_rank(self) -> u8 {
        match self {
            NeedsKind::Asked(_) | NeedsKind::AgentError(_) | NeedsKind::Pull(_) => 0,
            NeedsKind::Flow(_) => 1,
            NeedsKind::AgentBlocked(_) => 2,
            NeedsKind::Review(_) => 3,
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) struct NeedsItem<'a> {
    pub kind: NeedsKind<'a>,
    pub name: &'a str,
    pub place: String,
    pub why_wide: String,
    pub why_narrow: String,
    pub since: Option<SystemTime>,
    pub machine: &'a str,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub(super) enum QuietFlowStatus {
    Running,
    Waiting,
    Queued,
    Held,
    Paused,
    Done,
}

impl QuietFlowStatus {
    pub(super) const fn word(self) -> Option<&'static str> {
        match self {
            QuietFlowStatus::Queued => Some("queued"),
            QuietFlowStatus::Held => Some("held"),
            QuietFlowStatus::Waiting => Some("waiting"),
            QuietFlowStatus::Running | QuietFlowStatus::Paused | QuietFlowStatus::Done => None,
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) struct FlowItem<'a> {
    pub flow: &'a FlowLine,
    pub status: QuietFlowStatus,
    pub machine: &'a str,
}

impl<'a> FlowItem<'a> {
    fn waits_unnumbered(&self) -> bool {
        self.flow.up_next.is_none()
    }

    fn numbered_on(&self) -> Option<&'a str> {
        self.flow.up_next.map(|_| self.machine)
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub(super) enum ActiveAgentState {
    Working,
    Idle,
    Done,
    Stopped,
    Other,
}

impl ActiveAgentState {
    #[must_use]
    pub const fn word(self) -> &'static str {
        match self {
            ActiveAgentState::Working => "working",
            ActiveAgentState::Idle => "idle",
            ActiveAgentState::Done => "done",
            ActiveAgentState::Stopped => "stopped",
            ActiveAgentState::Other => "unknown",
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) struct AgentItem<'a> {
    pub agent: &'a AgentLine,
    pub state: ActiveAgentState,
    pub machine: &'a str,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) struct PullItem<'a> {
    pub pull: &'a PullLine,
    pub machine: &'a str,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) struct MachineItem<'a> {
    pub machine: &'a MachineWork,
    pub gauges: &'a Gauges,
    pub agent_count: usize,
    pub jump: Option<Jump>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) struct SummaryCounts {
    pub needs_you: usize,
    pub working_agents: usize,
    pub running_flows: usize,
    pub open_pulls: usize,
    pub machines_total: usize,
    pub machines_down: usize,
    pub machines_reaching: usize,
    pub header_windows: Vec<(Harness, UsageWindow)>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) struct AutomationItem<'a> {
    pub automation: &'a AutomationLine,
    pub on: &'a Machine,
    pub machine: &'a str,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) struct BoardView<'a> {
    pub wall: SystemTime,
    pub many_machines: bool,
    pub summary: SummaryCounts,
    pub needs: Vec<NeedsItem<'a>>,
    pub flows: Vec<FlowItem<'a>>,
    pub automations: Vec<AutomationItem<'a>>,
    pub agents: Vec<AgentItem<'a>>,
    pub pulls: Vec<PullItem<'a>>,
    pub usage: UsageView,
    pub machines: Vec<MachineItem<'a>>,
}

impl<'a> BoardView<'a> {
    fn of(board: &'a Board) -> BoardView<'a> {
        let many_machines = board.machines.len() > 1;
        let mut needs = Vec::new();
        let mut flows = Vec::new();
        let mut automations = Vec::new();
        let mut agents = Vec::new();
        let mut pulls = Vec::new();
        let mut machines = Vec::with_capacity(board.machines.len());
        let mut all_agents: Vec<&'a AgentLine> = Vec::new();
        let mut total_flows = 0usize;
        let mut open_pulls = 0usize;
        let mut needs_agents = 0usize;
        let mut needs_flows = 0usize;
        let mut needs_pulls = 0usize;
        let mut machines_down = 0usize;
        let mut machines_reaching = 0usize;

        for (machine, gauges) in &board.machines {
            let machine_name = machine.name.as_str();
            match &machine.reach {
                Reach::Here | Reach::Reached => {}
                Reach::Reaching => machines_reaching += 1,
                Reach::Unreached(_) => machines_down += 1,
            }
            machines.push(MachineItem {
                machine,
                gauges,
                agent_count: machine.agents.len(),
                jump: machine.jump(),
            });

            for agent in &machine.agents {
                all_agents.push(agent);
                match agent.state {
                    State::Blocked => {
                        needs_agents += 1;
                        let why = agent
                            .reason
                            .clone()
                            .unwrap_or_else(|| "waits for input".to_owned());
                        needs.push(NeedsItem {
                            kind: NeedsKind::AgentBlocked(agent.spot.as_ref()),
                            name: agent.name.as_str(),
                            place: agent
                                .spot
                                .as_ref()
                                .map_or_else(String::new, |spot| spot.place.named()),
                            why_narrow: why.clone(),
                            why_wide: why,
                            since: agent.since,
                            machine: machine_name,
                        });
                    }
                    State::Error => {
                        needs_agents += 1;
                        let why = agent.reason.clone().unwrap_or_else(|| "errored".to_owned());
                        needs.push(NeedsItem {
                            kind: NeedsKind::AgentError(agent.spot.as_ref()),
                            name: agent.name.as_str(),
                            place: agent
                                .spot
                                .as_ref()
                                .map_or_else(String::new, |spot| spot.place.named()),
                            why_narrow: why.clone(),
                            why_wide: why,
                            since: agent.since,
                            machine: machine_name,
                        });
                    }
                    State::Working => agents.push(AgentItem {
                        agent,
                        state: ActiveAgentState::Working,
                        machine: machine_name,
                    }),
                    State::Idle => agents.push(AgentItem {
                        agent,
                        state: ActiveAgentState::Idle,
                        machine: machine_name,
                    }),
                    State::Done => agents.push(AgentItem {
                        agent,
                        state: ActiveAgentState::Done,
                        machine: machine_name,
                    }),
                    State::Stopped => agents.push(AgentItem {
                        agent,
                        state: ActiveAgentState::Stopped,
                        machine: machine_name,
                    }),
                    State::Other => agents.push(AgentItem {
                        agent,
                        state: ActiveAgentState::Other,
                        machine: machine_name,
                    }),
                }
            }

            for flow in &machine.flows {
                total_flows += 1;
                match flow.status {
                    FlowStatus::Paused {
                        reason,
                        taken_over,
                        notice_dismissed: false,
                    } if flow.status.needs_you() => {
                        needs_flows += 1;
                        let detail = flow_detail(flow);
                        let short = if taken_over {
                            "taken over"
                        } else {
                            reason.label()
                        };
                        let wide_reason = detail.unwrap_or(short);
                        let wait = flow
                            .awaiting_idle
                            .as_deref()
                            .map_or_else(String::new, |why| format!(" · {why}"));
                        needs.push(NeedsItem {
                            kind: NeedsKind::Flow(flow),
                            name: flow.name.as_str(),
                            place: flow.placed(),
                            why_wide: format!(
                                "paused at {} {}: {wide_reason}{wait}",
                                flow.step, flow.stage
                            ),
                            why_narrow: format!("paused {} {}: {short}", flow.step, flow.stage),
                            since: flow.since,
                            machine: machine_name,
                        });
                    }
                    FlowStatus::WaitingInteractive => {
                        needs_flows += 1;
                        let wide = match flow_detail(flow) {
                            Some(text) => {
                                format!("waiting at {} {}: {text}", flow.step, flow.stage)
                            }
                            None => format!("waiting at {} {}", flow.step, flow.stage),
                        };
                        needs.push(NeedsItem {
                            kind: NeedsKind::Flow(flow),
                            name: flow.name.as_str(),
                            place: flow.placed(),
                            why_wide: wide,
                            why_narrow: format!("waiting {} {}", flow.step, flow.stage),
                            since: flow.since,
                            machine: machine_name,
                        });
                    }
                    FlowStatus::Held {
                        notice_dismissed: false,
                    } => {
                        needs_flows += 1;
                        let wide = match flow_detail(flow) {
                            Some(text) => format!("held before land: {text}"),
                            None => "held before land".to_owned(),
                        };
                        needs.push(NeedsItem {
                            kind: NeedsKind::Flow(flow),
                            name: flow.name.as_str(),
                            place: flow.placed(),
                            why_wide: wide,
                            why_narrow: "held".to_owned(),
                            since: flow.since,
                            machine: machine_name,
                        });
                    }
                    FlowStatus::ConfirmMerge => {
                        needs_flows += 1;
                        needs.push(NeedsItem {
                            kind: NeedsKind::Flow(flow),
                            name: flow.name.as_str(),
                            place: flow.placed(),
                            why_wide: format!("confirm merge at {} {}", flow.step, flow.stage),
                            why_narrow: format!("confirm merge {} {}", flow.step, flow.stage),
                            since: flow.since,
                            machine: machine_name,
                        });
                    }
                    FlowStatus::Running | FlowStatus::StoppingForTakeOver => flows.push(FlowItem {
                        flow,
                        status: QuietFlowStatus::Running,
                        machine: machine_name,
                    }),
                    FlowStatus::Paused { .. } if flow.status.waits_for_limit() => {
                        flows.push(FlowItem {
                            flow,
                            status: QuietFlowStatus::Waiting,
                            machine: machine_name,
                        });
                    }
                    FlowStatus::Queued => flows.push(FlowItem {
                        flow,
                        status: QuietFlowStatus::Queued,
                        machine: machine_name,
                    }),
                    FlowStatus::Held {
                        notice_dismissed: true,
                    } => flows.push(FlowItem {
                        flow,
                        status: QuietFlowStatus::Held,
                        machine: machine_name,
                    }),
                    FlowStatus::Paused { .. } => flows.push(FlowItem {
                        flow,
                        status: QuietFlowStatus::Paused,
                        machine: machine_name,
                    }),
                    FlowStatus::PrOpen | FlowStatus::Reviewed | FlowStatus::Merged => {
                        flows.push(FlowItem {
                            flow,
                            status: QuietFlowStatus::Done,
                            machine: machine_name,
                        });
                    }
                }
            }

            for pull in &machine.pulls {
                open_pulls += 1;
                if pull.needs_you() {
                    needs_pulls += 1;
                    let why = pull_wait_why(pull);
                    needs.push(NeedsItem {
                        kind: NeedsKind::Pull(pull.spot.as_ref()),
                        name: pull.number.as_str(),
                        place: pull
                            .spot
                            .as_ref()
                            .map_or_else(String::new, |spot| spot.place.named()),
                        why_narrow: why.clone(),
                        why_wide: why,
                        since: None,
                        machine: machine_name,
                    });
                } else {
                    pulls.push(PullItem {
                        pull,
                        machine: machine_name,
                    });
                }
            }

            for review in &machine.reviews {
                let why = "findings to act on".to_owned();
                needs.push(NeedsItem {
                    kind: NeedsKind::Review(review.spot.as_ref()),
                    name: review.number.as_str(),
                    place: review
                        .spot
                        .as_ref()
                        .map_or_else(String::new, |spot| spot.place.named()),
                    why_narrow: why.clone(),
                    why_wide: why,
                    since: None,
                    machine: machine_name,
                });
            }

            for ask in &machine.asks {
                let why = format!("{} — do: {}", ask.what, ask.action);
                needs.push(NeedsItem {
                    kind: NeedsKind::Asked(ask),
                    name: ask.project.as_str(),
                    place: format!("need {}", ask.id),
                    why_wide: why.clone(),
                    why_narrow: why,
                    since: ask.since,
                    machine: if many_machines { machine_name } else { "" },
                });
            }

            for automation in &machine.automations {
                automations.push(AutomationItem {
                    automation,
                    on: &machine.on,
                    machine: machine_name,
                });
            }
        }

        assert_eq!(
            needs_agents + agents.len(),
            all_agents.len(),
            "every agent appears in Needs you xor Agents"
        );
        assert_eq!(
            needs_flows + flows.len(),
            total_flows,
            "every flow appears in Needs you xor Flows"
        );
        assert_eq!(
            needs_pulls + pulls.len(),
            open_pulls,
            "every open PR appears in Needs you xor Pull requests"
        );

        needs.sort_by(|left, right| {
            left.since
                .is_none()
                .cmp(&right.since.is_none())
                .then_with(|| left.since.cmp(&right.since))
                .then_with(|| left.kind.sort_rank().cmp(&right.kind.sort_rank()))
                .then_with(|| left.name.cmp(right.name))
                .then_with(|| left.place.cmp(&right.place))
                .then_with(|| left.machine.cmp(right.machine))
        });

        flows.sort_by(|left, right| {
            left.status
                .cmp(&right.status)
                .then_with(|| left.waits_unnumbered().cmp(&right.waits_unnumbered()))
                .then_with(|| left.numbered_on().cmp(&right.numbered_on()))
                .then_with(|| left.flow.up_next.cmp(&right.flow.up_next))
                .then_with(|| left.flow.since.is_none().cmp(&right.flow.since.is_none()))
                .then_with(|| left.flow.since.cmp(&right.flow.since))
                .then_with(|| left.flow.name.cmp(&right.flow.name))
                .then_with(|| left.flow.place.project.cmp(&right.flow.place.project))
                .then_with(|| left.flow.place.worktree.cmp(&right.flow.place.worktree))
                .then_with(|| left.machine.cmp(right.machine))
        });

        automations.sort_by(|left, right| {
            left.automation
                .paused
                .cmp(&right.automation.paused)
                .then_with(|| {
                    left.automation
                        .next_run_at
                        .is_none()
                        .cmp(&right.automation.next_run_at.is_none())
                })
                .then_with(|| {
                    left.automation
                        .next_run_at
                        .cmp(&right.automation.next_run_at)
                })
                .then_with(|| left.automation.name.cmp(&right.automation.name))
                .then_with(|| left.machine.cmp(right.machine))
        });

        agents.sort_by(|left, right| {
            left.state
                .cmp(&right.state)
                .then_with(|| left.agent.since.is_none().cmp(&right.agent.since.is_none()))
                .then_with(|| left.agent.since.cmp(&right.agent.since))
                .then_with(|| left.agent.name.cmp(&right.agent.name))
                .then_with(|| left.machine.cmp(right.machine))
        });

        pulls.sort_by(|left, right| {
            pull_sort_rank(left.pull)
                .cmp(&pull_sort_rank(right.pull))
                .then_with(|| left.pull.number.cmp(&right.pull.number))
                .then_with(|| left.machine.cmp(right.machine))
        });

        let mut usage = build_usage(&all_agents, board.wall);
        usage.github_budget.clone_from(&board.github_budget);
        let header_windows = usage
            .quotas
            .iter()
            .filter_map(|quota| {
                let top = quota
                    .windows
                    .iter()
                    .max_by_key(|window| window.used_permille)?;
                Some((quota.harness, top.clone()))
            })
            .collect();

        let working_agents = agents
            .iter()
            .filter(|item| item.state == ActiveAgentState::Working)
            .count();
        let running_flows = flows
            .iter()
            .filter(|item| item.status == QuietFlowStatus::Running)
            .count();

        let summary = SummaryCounts {
            needs_you: needs.len(),
            working_agents,
            running_flows,
            open_pulls,
            machines_total: machines.len(),
            machines_down,
            machines_reaching,
            header_windows,
        };

        BoardView {
            wall: board.wall,
            many_machines,
            summary,
            needs,
            flows,
            automations,
            agents,
            pulls,
            usage,
            machines,
        }
    }
}

fn flow_detail(flow: &FlowLine) -> Option<&str> {
    flow.detail
        .as_deref()
        .map(str::trim)
        .filter(|text| !text.is_empty())
}

fn pull_wait_why(pull: &PullLine) -> String {
    assert!(
        pull.needs_you(),
        "pull_wait_why is called only for PRs needing attention"
    );
    let total = pull.checks.total();
    if pull.checks.failed > 0 && pull.conflicting {
        format!(
            "{} of {total} checks failed · conflicts with base",
            pull.checks.failed
        )
    } else if pull.checks.failed > 0 {
        format!("{} of {total} checks failed", pull.checks.failed)
    } else {
        "conflicts with base".to_owned()
    }
}

const fn pull_sort_rank(pull: &PullLine) -> u8 {
    if !pull.draft && pull.checks.pending > 0 {
        0
    } else if !pull.draft && pull.checks.passed > 0 {
        1
    } else if pull.draft {
        2
    } else {
        3
    }
}

fn build_usage(agents: &[&AgentLine], wall: SystemTime) -> UsageView {
    let mut quotas = Vec::new();
    for harness in Harness::ALL {
        let of_harness: Vec<&AgentLine> = agents
            .iter()
            .copied()
            .filter(|agent| agent.harness == Some(harness))
            .collect();
        if of_harness.is_empty() {
            continue;
        }
        let windows =
            telemetry::freshest_windows(of_harness.iter().filter_map(|agent| agent.usage.as_ref()));
        let running: Vec<UsageWindow> = windows
            .into_iter()
            .filter(|window| window.resets_at.is_none_or(|at| at > wall))
            .collect();
        if !running.is_empty() {
            quotas.push(HarnessQuota {
                harness,
                windows: running,
            });
        }
    }

    let mut total_spend = Spend::default();
    let mut by_project: BTreeMap<&str, u64> = BTreeMap::new();
    let mut unspotted_micro_usd = 0u64;
    for agent in agents {
        match agent.cost {
            Cost::Reported(micro_usd) => {
                total_spend.micro_usd = total_spend.micro_usd.saturating_add(micro_usd);
                total_spend.reported += 1;
                if let Some(spot) = &agent.spot {
                    let entry = by_project.entry(spot.place.project.as_str()).or_insert(0);
                    *entry = entry.saturating_add(micro_usd);
                } else {
                    unspotted_micro_usd = unspotted_micro_usd.saturating_add(micro_usd);
                }
            }
            Cost::Unreported => {
                total_spend.unreported += 1;
            }
        }
    }

    let mut ranked: Vec<ProjectSpend> = by_project
        .into_iter()
        .filter(|(_, micro_usd)| *micro_usd > 0)
        .map(|(project, micro_usd)| ProjectSpend {
            label: SpendLabel::Project(project.to_owned()),
            micro_usd,
        })
        .collect();
    ranked.sort_by(|left, right| {
        right
            .micro_usd
            .cmp(&left.micro_usd)
            .then_with(|| left.label.as_str().cmp(right.label.as_str()))
    });
    let mut other_micro_usd = unspotted_micro_usd;
    if ranked.len() > PROJECT_SPEND_TOP {
        let tail: Vec<ProjectSpend> = ranked.split_off(PROJECT_SPEND_TOP);
        for item in tail {
            other_micro_usd = other_micro_usd.saturating_add(item.micro_usd);
        }
    }
    if other_micro_usd > 0 {
        ranked.push(ProjectSpend {
            label: SpendLabel::Other,
            micro_usd: other_micro_usd,
        });
    }
    assert!(ranked.len() <= PROJECT_SPEND_TOP + 1);

    UsageView {
        quotas,
        total_spend,
        project_spend: ranked,
        has_agents: !agents.is_empty(),
        github_budget: None,
    }
}

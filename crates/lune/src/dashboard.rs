use std::collections::BTreeMap;
use std::time::SystemTime;

use crossterm::event::{KeyCode, KeyEvent, KeyEventKind, KeyModifiers, MouseEvent, MouseEventKind};
use lune_domain::agent::Harness;
use lune_domain::flows::FlowStatus;
use lune_domain::mux::TerminalKey;
use lune_domain::projects::{ViewId, WorktreeId};
use lune_domain::rows::{self, FlowRow};
use lune_protocol::agent_status::{AgentStatus, BlockedReason};
use lune_protocol::telemetry::{self, AgentUsage, UsageWindow, UsedPermille};
use luned::api::{self, Host};
use luned::hardware::Use;
use ratatui::buffer::Buffer;
use ratatui::layout::Rect;
use ratatui::style::{Color, Modifier, Style};
use ratatui::text::{Line, Span};
use unicode_width::UnicodeWidthStr as _;

use crate::agents;
use crate::hardware;
use crate::machines::{self, Machine};
use crate::moonlight;
use crate::projected::Projected;
use crate::sidebar;
use crate::statusbar;

pub const TAB: &str = "Dashboard";

pub const ENTRIES_MAX: usize = 2048;

const GAUGE_CELLS: usize = 20;
const SPARK_CELLS: usize = hardware::SAMPLES_MAX / 2;
const STACK_CELLS: usize = 24;
const MOUSE_SCROLL_ROWS: usize = 3;
const INDENT: &str = "  ";
const DOT: &str = " · ";
const EIGHTHS: [char; 8] = [' ', '▏', '▎', '▍', '▌', '▋', '▊', '▉'];
const BRAILLE_BASE: u32 = 0x2800;
const BRAILLE_LEFT: [u32; 4] = [0x40, 0x04, 0x02, 0x01];
const BRAILLE_RIGHT: [u32; 4] = [0x80, 0x20, 0x10, 0x08];

const _: () = assert!(GAUGE_CELLS > 0);
const _: () = assert!(SPARK_CELLS * 2 == hardware::SAMPLES_MAX);
const _: () = assert!(STACK_CELLS >= State::ALL.len());
const _: () = assert!(ENTRIES_MAX >= 64);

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
    pub const ALL: [State; 7] = [
        State::Blocked,
        State::Error,
        State::Working,
        State::Idle,
        State::Done,
        State::Stopped,
        State::Other,
    ];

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

    #[must_use]
    pub const fn word(self) -> &'static str {
        match self {
            State::Blocked => "blocked",
            State::Error => "error",
            State::Working => "working",
            State::Idle => "idle",
            State::Done => "done",
            State::Stopped => "stopped",
            State::Other => "unknown",
        }
    }

    const fn colour(self) -> Color {
        match self {
            State::Blocked => moonlight::YELLOW,
            State::Error => moonlight::RED,
            State::Working => moonlight::BLUE,
            State::Idle => moonlight::CYAN,
            State::Done => moonlight::GREEN,
            State::Stopped | State::Other => moonlight::MUTE,
        }
    }

    const fn waits(self) -> bool {
        matches!(self, State::Blocked | State::Error)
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
    fn named(&self) -> String {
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
    pub name: String,
    pub place: Place,
    pub step: String,
    pub stage: String,
    pub badge: String,
    pub status: FlowStatus,
    pub jump: Jump,
}

impl FlowLine {
    #[must_use]
    pub fn waits(&self) -> bool {
        self.status.needs_you()
    }
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Checks {
    pub pending: u32,
    pub failed: u32,
    pub passed: u32,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct PullLine {
    pub number: String,
    pub spot: Option<Spot>,
    pub draft: bool,
    pub checks: Checks,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ReviewLine {
    pub number: String,
    pub spot: Option<Spot>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Reach {
    Here,
    Reached,
    Reaching,
    Unreached(String),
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
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Work {
    pub machines: Vec<MachineWork>,
}

impl MachineWork {
    fn jump(&self) -> Option<Jump> {
        match self.reach {
            Reach::Here | Reach::Reached => Some(Jump::Machine(self.on.clone())),
            Reach::Reaching | Reach::Unreached(_) => None,
        }
    }
}

struct Held<'a> {
    agents: &'a [api::Agent],
    pulls: &'a [api::PullRequest],
    watched: &'a [api::WatchedReview],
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
            },
            projected,
        )];
        let named = machines::named_once(&host.remotes);
        for (remote, destination) in host.remotes.iter().zip(named) {
            let Some(destination) = destination else {
                continue;
            };
            let on = Machine::Remote(destination.clone());
            let name = destination.to_string();
            let empty = Held {
                agents: &[],
                pulls: &[],
                watched: &[],
            };
            let work = match &remote.reached {
                Some(api::remote::Reached::Here(())) => continue,
                Some(api::remote::Reached::Host(far)) => {
                    let held = Held {
                        agents: &far.agents,
                        pulls: &far.pull_requests,
                        watched: &far.watched_reviews,
                    };
                    machine_work(&on, name, Reach::Reached, &held, projected)
                }
                Some(api::remote::Reached::Unreached(unreached)) => {
                    let why = unreached.why.trim();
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
            if machines.len() >= hardware::MACHINES_MAX {
                break;
            }
        }
        assert!(
            !machines.is_empty(),
            "the dashboard always shows this machine"
        );
        Work { machines }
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
            let open = pull_open(pull)?;
            Some(PullLine {
                number: pull_number(&pull.url),
                spot: spot_of_folder(&pull.dir),
                draft: open.0,
                checks: open.1,
            })
        })
        .collect();
    let ready = i32::from(api::WatchedReviewState::Ready);
    let reviews = held
        .watched
        .iter()
        .filter(|watched| watched.state == ready)
        .map(|watched| ReviewLine {
            number: pull_number(&watched.pr_url),
            spot: watched.worktree_dir.as_deref().and_then(spot_of_folder),
        })
        .collect();
    MachineWork {
        on: on.clone(),
        name,
        reach,
        agents,
        flows,
        pulls,
        reviews,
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
        AgentStatus::Blocked { reason, .. } => Some(blocked_word(reason)),
        AgentStatus::Working
        | AgentStatus::Idle
        | AgentStatus::Stopped
        | AgentStatus::Done { .. }
        | AgentStatus::Error { .. }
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
    let program = harness.map_or("agent", Harness::program);
    given
        .or(topic)
        .or(auto)
        .map_or_else(|| program.to_owned(), str::to_owned)
}

fn blocked_word(reason: &BlockedReason) -> String {
    match reason {
        BlockedReason::Permission => "permission".to_owned(),
        BlockedReason::Question => "question".to_owned(),
        BlockedReason::Auth => "sign-in".to_owned(),
        BlockedReason::Dialog => "dialog".to_owned(),
        BlockedReason::Other(word) => word.as_str().to_owned(),
        BlockedReason::Unspecified => "input".to_owned(),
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
        name: flow.flow_name.to_string(),
        place: place(project, worktree),
        step: flow.step.to_string(),
        stage: flow.stage_label.to_string(),
        badge: flow.badge.clone(),
        status: flow.status,
        jump,
    }
}

fn pull_open(pull: &api::PullRequest) -> Option<(bool, Checks)> {
    let checks = |said: Option<&api::Checks>| {
        said.map_or_else(Checks::default, |said| Checks {
            pending: said.pending,
            failed: said.failed,
            passed: said.passed,
        })
    };
    match &pull.detail {
        Some(api::pull_request::Detail::Open(open)) => Some((
            open.draft,
            checks(open.checks.as_ref().or(pull.checks.as_ref())),
        )),
        Some(api::pull_request::Detail::Merged(()) | api::pull_request::Detail::Closed(())) => None,
        None => match api::PullRequestState::try_from(pull.state) {
            Ok(api::PullRequestState::Open) => Some((false, checks(pull.checks.as_ref()))),
            Ok(api::PullRequestState::Draft) => Some((true, checks(pull.checks.as_ref()))),
            Ok(
                api::PullRequestState::Merged
                | api::PullRequestState::Closed
                | api::PullRequestState::Unspecified,
            )
            | Err(_) => None,
        },
    }
}

fn pull_number(url: &str) -> String {
    let tail = url.trim_end_matches('/').rsplit('/').next().unwrap_or("");
    if !tail.is_empty() && tail.bytes().all(|byte| byte.is_ascii_digit()) {
        format!("#{tail}")
    } else {
        url.to_owned()
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Gauges {
    pub used: Option<Use>,
    pub samples: Vec<Use>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Board {
    machines: Vec<(MachineWork, Gauges)>,
    wall: SystemTime,
}

impl Board {
    #[must_use]
    pub fn new(work: Work, poll: &hardware::Poll, wall: SystemTime) -> Board {
        let machines = work
            .machines
            .into_iter()
            .map(|machine| {
                let gauges = Gauges {
                    used: poll.used(&machine.on),
                    samples: poll.samples(&machine.on),
                };
                (machine, gauges)
            })
            .collect();
        Board { machines, wall }
    }

    fn work(&self) -> impl Iterator<Item = &MachineWork> {
        self.machines.iter().map(|(machine, _)| machine)
    }

    #[must_use]
    pub fn jumps(&self) -> Vec<Jump> {
        self.entries().iter().filter_map(Entry::jump).collect()
    }

    fn entries(&self) -> Vec<Entry<'_>> {
        let mut entries = Vec::new();
        self.needs_you(&mut entries);
        entries.push(Entry::Blank);
        for (machine, gauges) in &self.machines {
            Self::machine(&mut entries, machine, gauges);
            entries.push(Entry::Blank);
        }
        self.usage(&mut entries);
        entries.truncate(ENTRIES_MAX);
        entries
    }

    fn needs_you<'a>(&'a self, entries: &mut Vec<Entry<'a>>) {
        let start = entries.len();
        entries.push(Entry::Heading("Needs you", None));
        let many = self.machines.len() > 1;
        for machine in self.work() {
            let on = many.then_some(machine.name.as_str());
            for agent in machine.agents.iter().filter(|it| it.state.waits()) {
                entries.push(Entry::Agent { agent, on });
            }
            for flow in machine.flows.iter().filter(|it| it.waits()) {
                entries.push(Entry::Flow { flow, on });
            }
            for pull in machine.pulls.iter().filter(|it| it.checks.failed > 0) {
                entries.push(Entry::Pull { pull, on });
            }
            for review in &machine.reviews {
                entries.push(Entry::Review { review, on });
            }
        }
        let waiting = entries.len() - start - 1;
        entries[start] = Entry::Heading("Needs you", Some(waiting));
        if waiting == 0 {
            entries.push(Entry::Quiet("nothing waits on you"));
        }
    }

    fn machine<'a>(entries: &mut Vec<Entry<'a>>, machine: &'a MachineWork, gauges: &'a Gauges) {
        entries.push(Entry::Machine(machine));
        match &machine.reach {
            Reach::Here | Reach::Reached => {}
            Reach::Reaching => {
                entries.push(Entry::Quiet("reaching…"));
                return;
            }
            Reach::Unreached(why) => {
                entries.push(Entry::Unreached(why));
                return;
            }
        }
        match gauges.used {
            Some(used) => {
                let samples = &gauges.samples;
                entries.push(Entry::Gauge {
                    label: "cpu",
                    used: used.cpu,
                    samples: samples.iter().map(|it| it.cpu).collect(),
                });
                entries.push(Entry::Gauge {
                    label: "mem",
                    used: used.memory,
                    samples: samples.iter().map(|it| it.memory).collect(),
                });
                if let Some(disk) = used.disk {
                    entries.push(Entry::Gauge {
                        label: "disk",
                        used: disk,
                        samples: Vec::new(),
                    });
                }
            }
            None => entries.push(Entry::Quiet("hardware not read yet")),
        }
        if machine.agents.is_empty() {
            entries.push(Entry::Quiet("no agents"));
        } else {
            entries.push(Entry::States(&machine.agents));
            for agent in &machine.agents {
                entries.push(Entry::Agent { agent, on: None });
            }
        }
        for flow in &machine.flows {
            entries.push(Entry::Flow { flow, on: None });
        }
        for pull in &machine.pulls {
            entries.push(Entry::Pull { pull, on: None });
        }
    }

    fn usage<'a>(&'a self, entries: &mut Vec<Entry<'a>>) {
        entries.push(Entry::Heading("Tokens and money", None));
        let agents: Vec<&AgentLine> = self.work().flat_map(|machine| &machine.agents).collect();
        if agents.is_empty() {
            entries.push(Entry::Quiet("no agents run now"));
            return;
        }
        for harness in Harness::ALL {
            let of_harness: Vec<&AgentLine> = agents
                .iter()
                .copied()
                .filter(|it| it.harness == Some(harness))
                .collect();
            if of_harness.is_empty() {
                continue;
            }
            let windows = telemetry::freshest_windows(
                of_harness.iter().filter_map(|agent| agent.usage.as_ref()),
            );
            let running: Vec<UsageWindow> = windows
                .into_iter()
                .filter(|window| window.resets_at.is_none_or(|at| at > self.wall))
                .collect();
            entries.push(Entry::Subscription {
                harness,
                windows: running,
            });
        }
        entries.push(Entry::Spend(Spent::Total(spent(agents.iter().copied()))));
        for harness in Harness::ALL {
            let of_harness = agents
                .iter()
                .copied()
                .filter(|it| it.harness == Some(harness));
            let mut of_harness = of_harness.peekable();
            if of_harness.peek().is_some() {
                entries.push(Entry::Spend(Spent::Harness(harness, spent(of_harness))));
            }
        }
        let mut projects: BTreeMap<&str, Vec<&AgentLine>> = BTreeMap::new();
        let mut flows: BTreeMap<&str, Vec<&AgentLine>> = BTreeMap::new();
        for agent in &agents {
            let Some(Spot { place, .. }) = &agent.spot else {
                continue;
            };
            projects
                .entry(place.project.as_str())
                .or_default()
                .push(agent);
            if let Some(flow) = &place.flow {
                flows.entry(flow.as_str()).or_default().push(agent);
            }
        }
        for (project, held) in projects {
            entries.push(Entry::Spend(Spent::Project(project, spent(held))));
        }
        for (flow, held) in flows {
            entries.push(Entry::Spend(Spent::Flow(flow, spent(held))));
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct Spend {
    micro_usd: u64,
    reported: usize,
    unreported: usize,
}

fn spent<'a>(agents: impl IntoIterator<Item = &'a AgentLine>) -> Spend {
    let mut spend = Spend {
        micro_usd: 0,
        reported: 0,
        unreported: 0,
    };
    for agent in agents {
        match agent.cost {
            Cost::Reported(micro_usd) => {
                spend.micro_usd = spend.micro_usd.saturating_add(micro_usd);
                spend.reported += 1;
            }
            Cost::Unreported => spend.unreported += 1,
        }
    }
    spend
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Spent<'a> {
    Total(Spend),
    Harness(Harness, Spend),
    Project(&'a str, Spend),
    Flow(&'a str, Spend),
}

#[derive(Clone, Debug, PartialEq, Eq)]
enum Entry<'a> {
    Blank,
    Heading(&'static str, Option<usize>),
    Quiet(&'static str),
    Unreached(&'a str),
    Machine(&'a MachineWork),
    Gauge {
        label: &'static str,
        used: UsedPermille,
        samples: Vec<UsedPermille>,
    },
    States(&'a [AgentLine]),
    Agent {
        agent: &'a AgentLine,
        on: Option<&'a str>,
    },
    Flow {
        flow: &'a FlowLine,
        on: Option<&'a str>,
    },
    Pull {
        pull: &'a PullLine,
        on: Option<&'a str>,
    },
    Review {
        review: &'a ReviewLine,
        on: Option<&'a str>,
    },
    Subscription {
        harness: Harness,
        windows: Vec<UsageWindow>,
    },
    Spend(Spent<'a>),
}

impl Entry<'_> {
    fn jump(&self) -> Option<Jump> {
        let spot = |spot: &Option<Spot>| spot.as_ref().map(|it| it.jump.clone());
        match self {
            Entry::Machine(machine) => machine.jump(),
            Entry::Agent { agent, .. } => spot(&agent.spot),
            Entry::Flow { flow, .. } => Some(flow.jump.clone()),
            Entry::Pull { pull, .. } => spot(&pull.spot),
            Entry::Review { review, .. } => spot(&review.spot),
            Entry::Blank
            | Entry::Heading(..)
            | Entry::Quiet(_)
            | Entry::Unreached(_)
            | Entry::Gauge { .. }
            | Entry::States(_)
            | Entry::Subscription { .. }
            | Entry::Spend(_) => None,
        }
    }
}

#[derive(Clone, Debug)]
struct Seg {
    text: String,
    style: Style,
    kept: bool,
}

fn kept(text: impl Into<String>, style: Style) -> Seg {
    Seg {
        text: text.into(),
        style,
        kept: true,
    }
}

fn shed(text: impl Into<String>, style: Style) -> Seg {
    Seg {
        text: text.into(),
        style,
        kept: false,
    }
}

fn mute() -> Style {
    Style::new().fg(moonlight::MUTE)
}

fn text() -> Style {
    Style::new().fg(moonlight::TEXT)
}

fn fitted(mut segs: Vec<Seg>, width: usize) -> Vec<Seg> {
    let cells = |segs: &[Seg]| segs.iter().map(|seg| seg.text.width()).sum::<usize>();
    while cells(&segs) > width {
        let Some(last) = segs.iter().rposition(|seg| !seg.kept) else {
            break;
        };
        segs.remove(last);
    }
    segs
}

fn gauge(used: UsedPermille, cells: usize) -> Vec<Seg> {
    assert!(cells > 0);
    let eighths = usize::from(used.get()) * cells * 8 / 1000;
    let full = (eighths / 8).min(cells);
    let part = eighths % 8;
    let colour = statusbar::pressure_style(used)
        .fg
        .unwrap_or(moonlight::GREEN);
    let track = Style::new().fg(moonlight::LIFTED);
    let mut segs = vec![kept("█".repeat(full), Style::new().fg(colour))];
    let mut left = cells - full;
    if left > 0 && part > 0 {
        let style = Style::new().fg(colour).bg(moonlight::LIFTED);
        segs.push(kept(EIGHTHS[part].to_string(), style));
        left -= 1;
    }
    segs.push(kept("█".repeat(left), track));
    let drawn: usize = segs.iter().map(|seg| seg.text.chars().count()).sum();
    assert_eq!(drawn, cells, "a gauge fills exactly its cells");
    segs
}

#[must_use]
pub fn spark(samples: &[UsedPermille], cells: usize) -> String {
    let taken = samples.len().min(cells * 2);
    let shown = &samples[samples.len() - taken..];
    let height = |used: UsedPermille| {
        let permille = usize::from(used.get());
        if permille == 0 {
            0
        } else {
            (permille * 4).div_ceil(1000).clamp(1, 4)
        }
    };
    let dots = |column: &[u32; 4], high: usize| column[..high].iter().sum::<u32>();
    let spark: String = shown
        .chunks(2)
        .map(|pair| {
            let left = dots(&BRAILLE_LEFT, height(pair[0]));
            let right = pair
                .get(1)
                .map_or(0, |used| dots(&BRAILLE_RIGHT, height(*used)));
            char::from_u32(BRAILLE_BASE + left + right).expect("braille is a char")
        })
        .collect();
    assert!(spark.chars().count() <= cells);
    spark
}

fn stacked(agents: &[AgentLine], cells: usize) -> Vec<Seg> {
    assert!(cells >= State::ALL.len());
    let total = agents.len();
    assert!(total > 0, "a stack is drawn for some agents");
    let mut segs = Vec::new();
    let mut drawn = 0;
    let counts: Vec<(State, usize)> = State::ALL
        .iter()
        .map(|state| {
            (
                *state,
                agents.iter().filter(|it| it.state == *state).count(),
            )
        })
        .filter(|(_, count)| *count > 0)
        .collect();
    let last = counts.len().saturating_sub(1);
    for (at, (state, count)) in counts.iter().enumerate() {
        let share = if at == last {
            cells - drawn
        } else {
            (count * cells / total)
                .max(1)
                .min(cells - drawn - (last - at))
        };
        drawn += share;
        segs.push(kept("█".repeat(share), Style::new().fg(state.colour())));
    }
    assert_eq!(drawn, cells, "the stack fills exactly its cells");
    for (state, count) in counts {
        segs.push(shed(DOT, mute()));
        segs.push(shed(
            format!("{count} {}", state.word()),
            Style::new().fg(state.colour()),
        ));
    }
    segs
}

fn on_seg(on: Option<&str>) -> Option<Seg> {
    on.map(|name| shed(format!("{DOT}{name}"), mute()))
}

fn agent_segs(agent: &AgentLine, on: Option<&str>, wall: SystemTime) -> Vec<Seg> {
    let colour = Style::new().fg(agent.state.colour());
    let mut segs = vec![
        kept("● ", colour),
        kept(agent.name.clone(), text().add_modifier(Modifier::BOLD)),
    ];
    if let Some(Spot { place, .. }) = &agent.spot {
        segs.push(kept(DOT, mute()));
        segs.push(kept(place.named(), text()));
    }
    let word = match &agent.reason {
        Some(reason) => format!("{DOT}{} ({reason})", agent.state.word()),
        None => format!("{DOT}{}", agent.state.word()),
    };
    segs.push(kept(word, colour));
    if let Some(since) = agent.since {
        segs.push(shed(format!(" {}", sidebar::age(since, wall)), mute()));
    }
    if let Some(harness) = agent.harness {
        segs.push(shed(format!("{DOT}{}", harness.program()), mute()));
    }
    if let Some(context) = agent.context {
        segs.push(shed(format!("{DOT}ctx "), mute()));
        let mut bar = gauge(context, 8);
        for seg in &mut bar {
            seg.kept = false;
        }
        segs.extend(bar);
        segs.push(shed(
            format!(" {}", statusbar::format_percent(context, false)),
            statusbar::pressure_style(context),
        ));
    }
    match agent.cost {
        Cost::Reported(micro_usd) => segs.push(shed(
            format!("{DOT}{}", statusbar::format_cost(micro_usd)),
            Style::new().fg(moonlight::PEACH),
        )),
        Cost::Unreported => segs.push(shed(format!("{DOT}cost not reported"), mute())),
    }
    segs.extend(on_seg(on));
    segs
}

fn flow_segs(flow: &FlowLine, on: Option<&str>) -> Vec<Seg> {
    let hue = moonlight::colour_of(flow.status.hue());
    vec![
        kept("◆ ", Style::new().fg(hue)),
        kept(
            format!("flow {}", flow.name),
            text().add_modifier(Modifier::BOLD),
        ),
        kept(DOT, mute()),
        kept(flow.place.named(), text()),
        kept(format!("{DOT}{}", flow.badge), Style::new().fg(hue)),
        shed(format!("{DOT}step {} {}", flow.step, flow.stage), mute()),
    ]
    .into_iter()
    .chain(on_seg(on))
    .collect()
}

fn checks_segs(checks: Checks) -> Vec<Seg> {
    let mut segs = Vec::new();
    let mut said = |count: u32, word: &str, colour: Color| {
        if count > 0 {
            segs.push(kept(
                format!("{DOT}{count} {word}"),
                Style::new().fg(colour),
            ));
        }
    };
    said(checks.failed, "failed", moonlight::RED);
    said(checks.pending, "pending", moonlight::YELLOW);
    said(checks.passed, "green", moonlight::GREEN);
    if segs.is_empty() {
        segs.push(shed(format!("{DOT}no checks"), mute()));
    }
    segs
}

fn pull_segs(pull: &PullLine, on: Option<&str>) -> Vec<Seg> {
    let colour = if pull.checks.failed > 0 {
        moonlight::RED
    } else if pull.checks.pending > 0 {
        moonlight::YELLOW
    } else {
        moonlight::GREEN
    };
    let mut segs = vec![
        kept("⇡ ", Style::new().fg(colour)),
        kept(
            format!("PR {}", pull.number),
            text().add_modifier(Modifier::BOLD),
        ),
    ];
    if let Some(Spot { place, .. }) = &pull.spot {
        segs.push(kept(DOT, mute()));
        segs.push(kept(place.named(), text()));
    }
    if pull.draft {
        segs.push(shed(format!("{DOT}draft"), mute()));
    }
    segs.extend(checks_segs(pull.checks));
    segs.extend(on_seg(on));
    segs
}

fn review_segs(review: &ReviewLine, on: Option<&str>) -> Vec<Seg> {
    let mut segs = vec![
        kept("✎ ", Style::new().fg(moonlight::MAUVE)),
        kept(
            format!("review {}", review.number),
            text().add_modifier(Modifier::BOLD),
        ),
    ];
    if let Some(Spot { place, .. }) = &review.spot {
        segs.push(kept(DOT, mute()));
        segs.push(kept(place.named(), text()));
    }
    segs.push(kept(
        format!("{DOT}findings to act on"),
        Style::new().fg(moonlight::MAUVE),
    ));
    segs.extend(on_seg(on));
    segs
}

fn spend_segs(row: Spent<'_>) -> Vec<Seg> {
    let (label, spend) = match row {
        Spent::Total(spend) => ("running now".to_owned(), spend),
        Spent::Harness(harness, spend) => (harness.program().to_owned(), spend),
        Spent::Project(project, spend) => (format!("project {project}"), spend),
        Spent::Flow(flow, spend) => (format!("flow {flow}"), spend),
    };
    let bold = matches!(row, Spent::Total(_));
    let named = if bold {
        text().add_modifier(Modifier::BOLD)
    } else {
        text()
    };
    let mut segs = vec![
        kept("$ ", Style::new().fg(moonlight::PEACH)),
        kept(label, named),
    ];
    if spend.reported > 0 {
        segs.push(kept(
            format!("{DOT}{}", statusbar::format_cost(spend.micro_usd)),
            Style::new().fg(moonlight::PEACH),
        ));
    }
    if spend.unreported > 0 {
        let word = if spend.reported == 0 {
            "not reported".to_owned()
        } else {
            format!("{} not reported", spend.unreported)
        };
        segs.push(kept(format!("{DOT}{word}"), mute()));
    }
    segs
}

fn subscription_segs(harness: Harness, windows: &[UsageWindow], wall: SystemTime) -> Vec<Seg> {
    let mut segs = vec![kept(
        format!("{:<7}", harness.program()),
        text().add_modifier(Modifier::BOLD),
    )];
    if windows.is_empty() {
        segs.push(kept("usage windows not reported", mute()));
        return segs;
    }
    for (at, window) in windows.iter().enumerate() {
        if at > 0 {
            segs.push(kept(DOT, mute()));
        }
        segs.push(kept(format!("{} ", window.label.as_str()), mute()));
        segs.extend(gauge(window.used_permille, 10));
        segs.push(kept(
            format!(
                " {}",
                statusbar::format_percent(window.used_permille, false)
            ),
            statusbar::pressure_style(window.used_permille),
        ));
        if let Some(resets_at) = window.resets_at
            && let Some((countdown, _)) = statusbar::format_countdown(resets_at, wall)
        {
            segs.push(shed(format!(" resets in {countdown}"), mute()));
        }
    }
    segs
}

fn machine_segs(machine: &MachineWork) -> Vec<Seg> {
    let reach = match &machine.reach {
        Reach::Here => "here",
        Reach::Reached => "reached",
        Reach::Reaching => "reaching",
        Reach::Unreached(_) => "unreached",
    };
    let colour = match &machine.reach {
        Reach::Here | Reach::Reached => moonlight::GREEN,
        Reach::Reaching => moonlight::YELLOW,
        Reach::Unreached(_) => moonlight::RED,
    };
    vec![
        kept("▣ ", Style::new().fg(colour)),
        kept(
            machine.name.clone(),
            Style::new()
                .fg(moonlight::ACCENT)
                .add_modifier(Modifier::BOLD),
        ),
        shed(format!("{DOT}{reach}"), Style::new().fg(colour)),
    ]
}

fn gauge_segs(label: &str, used: UsedPermille, samples: &[UsedPermille], width: usize) -> Vec<Seg> {
    let mut segs = vec![kept(format!("{label:<7}"), mute())];
    segs.extend(gauge(used, GAUGE_CELLS));
    segs.push(kept(
        format!(" {:>4}", statusbar::format_percent(used, false)),
        statusbar::pressure_style(used),
    ));
    let fixed: usize = segs.iter().map(|seg| seg.text.width()).sum::<usize>() + 2;
    let room = width.saturating_sub(fixed).min(SPARK_CELLS);
    if samples.len() >= 2 && room > 0 {
        segs.push(shed("  ", mute()));
        segs.push(shed(spark(samples, room), Style::new().fg(moonlight::BLUE)));
    }
    segs
}

struct Drawn {
    segs: Vec<Seg>,
    item: Option<usize>,
    indent: usize,
}

fn drawn(entries: &[Entry<'_>], width: usize, wall: SystemTime) -> Vec<Drawn> {
    let mut item = 0;
    entries
        .iter()
        .map(|entry| {
            let (segs, indent) = match entry {
                Entry::Blank => (Vec::new(), 0),
                Entry::Heading(name, count) => {
                    let style = Style::new()
                        .fg(moonlight::ACCENT)
                        .add_modifier(Modifier::BOLD);
                    let mut segs = vec![kept(*name, style)];
                    if let Some(count) = count {
                        segs.push(kept(format!(" ({count})"), mute()));
                    }
                    (segs, 0)
                }
                Entry::Quiet(said) => (vec![kept(*said, mute())], 1),
                Entry::Unreached(why) => (
                    vec![kept(
                        format!("unreached: {why}"),
                        Style::new().fg(moonlight::RED),
                    )],
                    1,
                ),
                Entry::Machine(machine) => (machine_segs(machine), 0),
                Entry::Gauge {
                    label,
                    used,
                    samples,
                } => (
                    gauge_segs(label, *used, samples, width.saturating_sub(INDENT.len())),
                    1,
                ),
                Entry::States(agents) => {
                    let mut segs = vec![kept(format!("{:<7}", "agents"), mute())];
                    segs.extend(stacked(agents, STACK_CELLS));
                    (segs, 1)
                }
                Entry::Agent { agent, on } => (agent_segs(agent, *on, wall), 1),
                Entry::Flow { flow, on } => (flow_segs(flow, *on), 1),
                Entry::Pull { pull, on } => (pull_segs(pull, *on), 1),
                Entry::Review { review, on } => (review_segs(review, *on), 1),
                Entry::Subscription { harness, windows } => {
                    (subscription_segs(*harness, windows, wall), 1)
                }
                Entry::Spend(spent) => (spend_segs(*spent), 1),
            };
            let selectable = entry.jump().is_some();
            let at = selectable.then(|| {
                item += 1;
                item - 1
            });
            let room = width.saturating_sub(indent * INDENT.len() + 2);
            Drawn {
                segs: fitted(segs, room),
                item: at,
                indent,
            }
        })
        .collect()
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum DashboardAction {
    None,
    Redraw,
    Jump(Jump),
}

#[derive(Clone, Debug, PartialEq, Eq)]
struct Chosen {
    jump: Jump,
    at: usize,
}

impl Chosen {
    fn again(self, jumps: &[Jump]) -> Option<Chosen> {
        let last = jumps.len().checked_sub(1)?;
        if jumps.get(self.at) == Some(&self.jump) {
            return Some(self);
        }
        let nearest = jumps
            .iter()
            .enumerate()
            .filter(|(_, jump)| **jump == self.jump)
            .min_by_key(|(at, _)| at.abs_diff(self.at))
            .map(|(at, _)| at);
        let at = nearest.unwrap_or(self.at.min(last));
        Some(Chosen {
            jump: jumps[at].clone(),
            at,
        })
    }
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
enum ScrollMode {
    #[default]
    FollowCursor,
    Manual,
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct DashboardPane {
    chosen: Option<Chosen>,
    top: usize,
    scroll: ScrollMode,
    body_height: usize,
    board: Option<Board>,
}

impl DashboardPane {
    pub fn show(&mut self, board: Board) {
        let jumps = board.jumps();
        let first = jumps.first().map(|jump| Chosen {
            jump: jump.clone(),
            at: 0,
        });
        self.chosen = match self.chosen.take() {
            Some(chosen) => chosen.again(&jumps),
            None => first,
        };
        if let Some(chosen) = &self.chosen {
            assert_eq!(jumps.get(chosen.at), Some(&chosen.jump));
        } else {
            assert!(jumps.is_empty(), "a board with jumps has one chosen");
        }
        let max_top = board.entries().len().saturating_sub(self.body_height);
        self.top = self.top.min(max_top);
        self.board = Some(board);
    }

    #[cfg(test)]
    #[must_use]
    pub fn board(&self) -> Option<&Board> {
        self.board.as_ref()
    }

    #[cfg(test)]
    #[must_use]
    pub fn top(&self) -> usize {
        self.top
    }

    fn max_top(&self) -> usize {
        self.board.as_ref().map_or(0, |board| {
            board.entries().len().saturating_sub(self.body_height)
        })
    }

    fn viewport(&self) -> usize {
        self.body_height.max(1)
    }

    fn scroll_down(&mut self, rows: usize) -> bool {
        if self.board.is_none() {
            return false;
        }
        let next = self.top.saturating_add(rows).min(self.max_top());
        if next == self.top {
            return false;
        }
        self.top = next;
        self.scroll = ScrollMode::Manual;
        true
    }

    fn scroll_up(&mut self, rows: usize) -> bool {
        if self.board.is_none() {
            return false;
        }
        let next = self.top.saturating_sub(rows);
        if next == self.top {
            return false;
        }
        self.top = next;
        self.scroll = ScrollMode::Manual;
        true
    }

    pub fn mouse(&mut self, mouse: MouseEvent) {
        match mouse.kind {
            MouseEventKind::ScrollDown => {
                let _ = self.scroll_down(MOUSE_SCROLL_ROWS);
            }
            MouseEventKind::ScrollUp => {
                let _ = self.scroll_up(MOUSE_SCROLL_ROWS);
            }
            _ => {}
        }
    }

    #[must_use]
    pub fn key(&mut self, key: &KeyEvent) -> DashboardAction {
        if key.kind == KeyEventKind::Release {
            return DashboardAction::None;
        }
        if self.board.is_none() {
            return DashboardAction::None;
        }
        let bare = key.modifiers.is_empty();
        let shift = key.modifiers == KeyModifiers::SHIFT;
        let ctrl = key.modifiers == KeyModifiers::CONTROL;
        let viewport = self.viewport();
        let half_page = viewport.div_ceil(2);

        match key.code {
            KeyCode::Char('d') if ctrl => {
                if self.scroll_down(half_page) {
                    DashboardAction::Redraw
                } else {
                    DashboardAction::None
                }
            }
            KeyCode::Char('u') if ctrl => {
                if self.scroll_up(half_page) {
                    DashboardAction::Redraw
                } else {
                    DashboardAction::None
                }
            }
            KeyCode::PageDown if bare => {
                if self.scroll_down(viewport) {
                    DashboardAction::Redraw
                } else {
                    DashboardAction::None
                }
            }
            KeyCode::PageUp if bare => {
                if self.scroll_up(viewport) {
                    DashboardAction::Redraw
                } else {
                    DashboardAction::None
                }
            }
            KeyCode::Char('G') if shift || bare => self.jump_end(),
            KeyCode::End if bare => self.jump_end(),
            KeyCode::Char('g') | KeyCode::Home if bare => self.jump_start(),
            KeyCode::Char('j') | KeyCode::Down if bare => self.step_chosen(1),
            KeyCode::Char('k') | KeyCode::Up if bare => self.step_chosen(-1),
            KeyCode::Enter if bare => self
                .chosen
                .as_ref()
                .map_or(DashboardAction::None, |chosen| {
                    DashboardAction::Jump(chosen.jump.clone())
                }),
            _ => DashboardAction::None,
        }
    }

    fn jump_start(&mut self) -> DashboardAction {
        let mut changed = self.top != 0 || self.scroll != ScrollMode::FollowCursor;
        self.top = 0;
        self.scroll = ScrollMode::FollowCursor;
        if let (Some(board), Some(chosen)) = (&self.board, &mut self.chosen) {
            let jumps = board.jumps();
            assert_eq!(
                jumps.get(chosen.at),
                Some(&chosen.jump),
                "the chosen jump is on the board shown"
            );
            if chosen.at != 0 {
                *chosen = Chosen {
                    jump: jumps[0].clone(),
                    at: 0,
                };
                changed = true;
            }
        }
        if changed {
            DashboardAction::Redraw
        } else {
            DashboardAction::None
        }
    }

    fn jump_end(&mut self) -> DashboardAction {
        let max_top = self.max_top();
        let mut changed = self.top != max_top || self.scroll != ScrollMode::Manual;
        self.top = max_top;
        self.scroll = ScrollMode::Manual;
        if let (Some(board), Some(chosen)) = (&self.board, &mut self.chosen) {
            let jumps = board.jumps();
            assert_eq!(
                jumps.get(chosen.at),
                Some(&chosen.jump),
                "the chosen jump is on the board shown"
            );
            let last = jumps.len() - 1;
            if chosen.at != last {
                *chosen = Chosen {
                    jump: jumps[last].clone(),
                    at: last,
                };
                changed = true;
            }
        }
        if changed {
            DashboardAction::Redraw
        } else {
            DashboardAction::None
        }
    }

    fn step_chosen(&mut self, delta: isize) -> DashboardAction {
        let (Some(board), Some(chosen)) = (&self.board, &mut self.chosen) else {
            return DashboardAction::None;
        };
        let jumps = board.jumps();
        assert_eq!(
            jumps.get(chosen.at),
            Some(&chosen.jump),
            "the chosen jump is on the board shown"
        );
        let last = jumps.len() - 1;
        let at = if delta >= 0 {
            chosen.at.saturating_add(delta.unsigned_abs()).min(last)
        } else {
            chosen.at.saturating_sub(delta.unsigned_abs())
        };
        let scroll_changed = self.scroll != ScrollMode::FollowCursor;
        self.scroll = ScrollMode::FollowCursor;
        let moved = at != chosen.at;
        if moved {
            *chosen = Chosen {
                jump: jumps[at].clone(),
                at,
            };
        }
        if moved || scroll_changed {
            DashboardAction::Redraw
        } else {
            DashboardAction::None
        }
    }

    pub fn draw(&mut self, buffer: &mut Buffer, area: Rect, focused: bool) {
        if area.is_empty() {
            return;
        }
        let has_footer = area.height >= 2;
        let body_height = if has_footer {
            usize::from(area.height - 1)
        } else {
            usize::from(area.height)
        };
        self.body_height = body_height;
        let Some(board) = &self.board else {
            let style = mute();
            buffer.set_stringn(area.x, area.y, "reading…", usize::from(area.width), style);
            return;
        };
        let entries = board.entries();
        let lines = drawn(&entries, usize::from(area.width), board.wall);
        let cursor = self.chosen.as_ref().map(|chosen| chosen.at);
        let selected = lines
            .iter()
            .position(|line| line.item.is_some() && line.item == cursor);
        if self.scroll == ScrollMode::FollowCursor
            && let Some(selected) = selected
        {
            if selected < self.top {
                self.top = selected;
            } else if selected >= self.top + body_height {
                self.top = selected + 1 - body_height;
            }
        }
        self.top = self.top.min(lines.len().saturating_sub(body_height));
        for (row, line) in lines.iter().skip(self.top).take(body_height).enumerate() {
            let y = area.y + u16::try_from(row).expect("a row fits the area's height");
            let mine = line.item.is_some() && line.item == cursor;
            let marker = if mine {
                Span::styled(
                    "▸ ",
                    Style::new().fg(if focused {
                        moonlight::ACCENT
                    } else {
                        moonlight::MUTE
                    }),
                )
            } else {
                Span::raw("  ")
            };
            let mut spans = vec![marker, Span::raw(INDENT.repeat(line.indent))];
            spans.extend(
                line.segs
                    .iter()
                    .map(|seg| Span::styled(seg.text.clone(), seg.style)),
            );
            let mut drawn = Line::from(spans);
            if mine && focused {
                drawn = drawn.style(Style::new().bg(moonlight::SURFACE));
                let fill = Rect::new(area.x, y, area.width, 1);
                buffer.set_style(fill, Style::new().bg(moonlight::SURFACE));
            }
            buffer.set_line(area.x, y, &drawn, area.width);
        }
        if has_footer {
            let footer = Rect::new(area.x, area.bottom() - 1, area.width, 1);
            draw_footer(buffer, footer, self.top, body_height, lines.len());
        }
    }
}

fn draw_footer(buffer: &mut Buffer, area: Rect, top: usize, body_height: usize, total: usize) {
    let bg = moonlight::SURFACE;
    buffer.set_style(area, Style::new().bg(bg));
    let hints = " j/k select · Enter jump · PgDn/PgUp scroll · g/G top/end";
    let hint_style = Style::new().fg(moonlight::MUTE).bg(bg);
    let width = usize::from(area.width);
    if total <= body_height {
        buffer.set_stringn(area.x, area.y, hints, width, hint_style);
        return;
    }
    let first = top + 1;
    let last = top.saturating_add(body_height).min(total);
    let arrow = match (top > 0, last < total) {
        (true, true) => "↕",
        (false, true) => "↓",
        (true, false) => "↑",
        (false, false) => "",
    };
    let indicator = format!(" {arrow} {first}-{last}/{total} ");
    let indicator_width = indicator.width();
    let indicator_style = Style::new().fg(moonlight::ACCENT).bg(bg);
    if indicator_width >= width {
        buffer.set_stringn(area.x, area.y, &indicator, width, indicator_style);
        return;
    }
    let hint_room = width - indicator_width;
    buffer.set_stringn(area.x, area.y, hints, hint_room, hint_style);
    let indicator_x = area
        .x
        .saturating_add(u16::try_from(hint_room).unwrap_or(area.width));
    buffer.set_stringn(
        indicator_x,
        area.y,
        &indicator,
        indicator_width,
        indicator_style,
    );
}

#[cfg(test)]
mod tests {
    use std::time::Duration;

    use super::*;

    fn wall() -> SystemTime {
        SystemTime::UNIX_EPOCH + Duration::from_hours(500_000)
    }

    fn permille(value: u16) -> UsedPermille {
        UsedPermille::try_new(value).unwrap()
    }

    fn place() -> Place {
        Place {
            project: "lune".to_owned(),
            worktree: "issue-1".to_owned(),
            flow: None,
        }
    }

    fn view_jump(view: u64) -> Jump {
        Jump::View {
            on: Machine::Local,
            worktree: WorktreeId::of(2).unwrap(),
            view: ViewId::of(view).unwrap(),
        }
    }

    fn agent(name: &str, state: State, cost: Cost) -> AgentLine {
        AgentLine {
            name: name.to_owned(),
            spot: Some(Spot {
                place: place(),
                jump: view_jump(3),
            }),
            harness: Some(Harness::ClaudeCode),
            state,
            reason: None,
            since: Some(wall() - Duration::from_secs(300)),
            context: Some(permille(420)),
            cost,
            usage: None,
        }
    }

    fn agent_at(name: &str, state: State, view: u64) -> AgentLine {
        let mut agent = agent(name, state, Cost::Unreported);
        agent.spot = Some(Spot {
            place: place(),
            jump: view_jump(view),
        });
        agent
    }

    fn board_with(agents: Vec<AgentLine>, flows: Vec<FlowLine>) -> Board {
        let work = Work {
            machines: vec![MachineWork {
                on: Machine::Local,
                name: "box".to_owned(),
                reach: Reach::Here,
                agents,
                flows,
                pulls: Vec::new(),
                reviews: Vec::new(),
            }],
        };
        Board::new(work, &hardware::Poll::default(), wall())
    }

    fn board(agents: Vec<AgentLine>) -> Board {
        board_with(agents, Vec::new())
    }

    fn screen(pane: &mut DashboardPane, width: u16, height: u16) -> Vec<String> {
        let area = Rect::new(0, 0, width, height);
        let mut buffer = Buffer::empty(area);
        pane.draw(&mut buffer, area, true);
        (0..height)
            .map(|y| {
                let row: String = (0..width)
                    .map(|x| buffer[(x, y)].symbol().to_owned())
                    .collect();
                row.trim_end().to_owned()
            })
            .collect()
    }

    #[test]
    fn a_gauge_fills_its_cells_by_eighths() {
        let cells = |used| -> String {
            gauge(permille(used), 4)
                .iter()
                .map(|seg| seg.text.clone())
                .collect()
        };
        assert_eq!(cells(0), "████");
        assert_eq!(cells(500), "████");
        assert_eq!(gauge(permille(500), 4)[0].text, "██");
        assert_eq!(gauge(permille(1000), 4)[0].text, "████");
        assert_eq!(gauge(permille(62), 4)[1].text, "▏");
    }

    #[test]
    fn a_sparkline_draws_two_samples_a_cell_from_the_bottom_up() {
        let samples = [permille(0), permille(1000), permille(250), permille(500)];
        assert_eq!(spark(&samples, 2), "⢸⣠");
        assert_eq!(spark(&samples, 1), "⣠", "only the newest samples fit");
        assert_eq!(spark(&[permille(1000)], 3), "⡇");
    }

    #[test]
    fn what_waits_on_the_user_comes_first_and_every_agent_is_a_jump() {
        let board = board(vec![
            agent("builder", State::Working, Cost::Reported(1_230_000)),
            agent("asker", State::Blocked, Cost::Unreported),
        ]);
        let mut pane = DashboardPane::default();
        pane.show(board);
        let shown = screen(&mut pane, 120, 30);
        assert_eq!(shown[0].trim_start(), "Needs you (1)");
        assert!(
            shown[1].starts_with("▸   ● asker · lune/issue-1 · blocked 5m"),
            "{shown:#?}"
        );
        let jumps = pane.board().unwrap().jumps();
        assert_eq!(
            jumps.len(),
            4,
            "the waiting agent, then the machine and both its agents"
        );
        assert_eq!(jumps[1], Jump::Machine(Machine::Local));
    }

    #[test]
    fn names_are_kept_whole_and_details_are_shed_on_a_narrow_view() {
        let board = board(vec![agent(
            "a-rather-long-agent-name",
            State::Working,
            Cost::Reported(5_000_000),
        )]);
        let mut pane = DashboardPane::default();
        pane.show(board);
        let mut agent_line = |width| {
            let shown = screen(&mut pane, width, 30);
            let line = shown.iter().find(|line| line.contains("● a-rather"));
            line.expect("the agent has a line").clone()
        };
        let wide = agent_line(140);
        assert!(wide.contains("5m · claude · ctx"), "{wide}");
        assert!(wide.ends_with("42% · $5.00"), "{wide}");
        let narrow = agent_line(60);
        assert_eq!(
            narrow.trim(),
            "● a-rather-long-agent-name · lune/issue-1 · working 5m"
        );
    }

    #[test]
    fn spend_is_summed_by_harness_and_project_and_unreported_cost_is_said() {
        let board = board(vec![
            agent("one", State::Working, Cost::Reported(1_000_000)),
            agent("two", State::Idle, Cost::Reported(2_500_000)),
            agent("three", State::Idle, Cost::Unreported),
        ]);
        let mut pane = DashboardPane::default();
        pane.show(board);
        let shown = screen(&mut pane, 120, 40).join("\n");
        assert!(
            shown.contains("$ running now · $3.50 · 1 not reported"),
            "{shown}"
        );
        assert!(
            shown.contains("$ project lune · $3.50 · 1 not reported"),
            "{shown}"
        );
        assert!(
            shown.contains("claude usage windows not reported"),
            "{shown}"
        );
    }

    #[test]
    fn the_cursor_moves_over_jumps_and_enter_gives_the_one_under_it() {
        let board = board(vec![
            agent("one", State::Working, Cost::Unreported),
            agent("two", State::Idle, Cost::Unreported),
        ]);
        let mut pane = DashboardPane::default();
        pane.show(board);
        let press = |code| KeyEvent::new(code, KeyModifiers::NONE);
        assert_eq!(pane.key(&press(KeyCode::Char('k'))), DashboardAction::None);
        assert_eq!(
            pane.key(&press(KeyCode::Char('j'))),
            DashboardAction::Redraw
        );
        assert_eq!(
            pane.key(&press(KeyCode::Char('j'))),
            DashboardAction::Redraw
        );
        assert_eq!(pane.key(&press(KeyCode::Char('j'))), DashboardAction::None);
        let DashboardAction::Jump(jump) = pane.key(&press(KeyCode::Enter)) else {
            panic!("Enter jumps");
        };
        assert!(matches!(jump, Jump::View { .. }));
        assert_eq!(
            pane.key(&press(KeyCode::Char('g'))),
            DashboardAction::Redraw
        );
    }

    #[test]
    fn the_cursor_stays_on_its_agent_when_the_board_reorders_under_it() {
        let mut pane = DashboardPane::default();
        pane.show(board(vec![
            agent_at("one", State::Working, 3),
            agent_at("two", State::Working, 4),
        ]));
        let press = |code| KeyEvent::new(code, KeyModifiers::NONE);
        assert_eq!(pane.key(&press(KeyCode::End)), DashboardAction::Redraw);

        pane.show(board(vec![
            agent_at("one", State::Blocked, 3),
            agent_at("two", State::Working, 4),
        ]));
        assert_eq!(
            pane.key(&press(KeyCode::Enter)),
            DashboardAction::Jump(view_jump(4)),
            "an agent that came to need the user above does not move the cursor"
        );
        let shown = screen(&mut pane, 120, 30);
        let marked: Vec<&String> = shown.iter().filter(|line| line.starts_with('▸')).collect();
        assert_eq!(marked.len(), 1, "{shown:#?}");
        assert!(marked[0].contains("● two"), "{shown:#?}");

        pane.show(board(vec![agent_at("one", State::Blocked, 3)]));
        assert_eq!(
            pane.key(&press(KeyCode::Enter)),
            DashboardAction::Jump(view_jump(3)),
            "a gone agent leaves the cursor on a jump still there"
        );
    }

    #[test]
    fn a_paused_flow_waits_on_the_user_until_its_notice_is_dismissed() {
        let flow = |notice_dismissed| FlowLine {
            name: "ship".to_owned(),
            place: place(),
            step: "2".to_owned(),
            stage: "review".to_owned(),
            badge: "paused".to_owned(),
            status: FlowStatus::Paused {
                reason: lune_domain::flows::PauseReason::StepFailed,
                taken_over: false,
                notice_dismissed,
            },
            jump: view_jump(3),
        };
        let needs_you = |notice_dismissed| {
            let mut pane = DashboardPane::default();
            pane.show(board_with(Vec::new(), vec![flow(notice_dismissed)]));
            screen(&mut pane, 120, 30)[0].trim_start().to_owned()
        };
        assert_eq!(needs_you(false), "Needs you (1)");
        assert_eq!(needs_you(true), "Needs you (0)");
    }

    fn tall_board() -> Board {
        let agents: Vec<AgentLine> = (1..=14)
            .map(|i| {
                let mut line = agent_at(
                    &format!("worker-{i:02}"),
                    if i == 1 {
                        State::Blocked
                    } else {
                        State::Working
                    },
                    i + 10,
                );
                line.cost = Cost::Reported(1_000_000);
                line
            })
            .collect();
        board(agents)
    }

    fn wheel(kind: MouseEventKind) -> MouseEvent {
        MouseEvent {
            kind,
            column: 0,
            row: 0,
            modifiers: KeyModifiers::NONE,
        }
    }

    #[test]
    fn viewport_scrolling_reaches_tokens_and_money_and_persists_across_draws() {
        let board = tall_board();
        let total = board.entries().len();
        assert!(total >= 25, "expected at least 25 lines, got {total}");

        let mut pane = DashboardPane::default();
        pane.show(board);
        let initial = screen(&mut pane, 120, 10);
        assert!(
            !initial.iter().any(|line| line.contains("Tokens and money")),
            "Tokens and money should be clipped initially on a 10-row viewport"
        );

        let press = |code| KeyEvent::new(code, KeyModifiers::NONE);
        let ctrl = |ch| KeyEvent::new(KeyCode::Char(ch), KeyModifiers::CONTROL);

        // PageDown moves by body height (9) and persists across subsequent draws.
        assert_eq!(pane.key(&press(KeyCode::PageDown)), DashboardAction::Redraw);
        assert_eq!(pane.top(), 9);
        let _ = screen(&mut pane, 120, 10);
        assert_eq!(pane.top(), 9, "manual scroll persists across draw");

        // Another PageDown reaches the bottom and reveals Tokens and money + spend.
        assert_eq!(pane.key(&press(KeyCode::PageDown)), DashboardAction::Redraw);
        let bottom = screen(&mut pane, 120, 10).join("\n");
        assert!(bottom.contains("Tokens and money"), "{bottom}");
        assert!(bottom.contains("$ running now"), "{bottom}");
        let max_top = total - 9;
        assert_eq!(pane.top(), max_top);
        let _ = screen(&mut pane, 120, 10);
        assert_eq!(pane.top(), max_top);

        // PageUp scrolls back up by body height.
        assert_eq!(pane.key(&press(KeyCode::PageUp)), DashboardAction::Redraw);
        assert_eq!(pane.top(), max_top - 9);

        // Reset to top and scroll down with Ctrl+d / Ctrl+u (half-page = 5).
        assert_eq!(
            pane.key(&press(KeyCode::Char('g'))),
            DashboardAction::Redraw
        );
        assert_eq!(pane.top(), 0);
        assert_eq!(pane.key(&ctrl('d')), DashboardAction::Redraw);
        assert_eq!(pane.top(), 5);
        assert_eq!(pane.key(&ctrl('u')), DashboardAction::Redraw);
        assert_eq!(pane.top(), 0);
        while pane.key(&ctrl('d')) == DashboardAction::Redraw {}
        let via_ctrl_d = screen(&mut pane, 120, 10).join("\n");
        assert!(via_ctrl_d.contains("Tokens and money"), "{via_ctrl_d}");
        assert!(via_ctrl_d.contains("$ running now"), "{via_ctrl_d}");

        // G (with SHIFT) selects last jump and scrolls to the bottom of all lines.
        assert_eq!(pane.key(&press(KeyCode::Home)), DashboardAction::Redraw);
        assert_eq!(pane.top(), 0);
        assert_eq!(
            pane.key(&KeyEvent::new(KeyCode::Char('G'), KeyModifiers::SHIFT)),
            DashboardAction::Redraw
        );
        let at_end = screen(&mut pane, 120, 10).join("\n");
        assert!(at_end.contains("Tokens and money"), "{at_end}");
        assert!(at_end.contains("$ running now"), "{at_end}");
        assert_eq!(pane.top(), max_top);
        let _ = screen(&mut pane, 120, 10);
        assert_eq!(pane.top(), max_top, "G scroll persists across draw");
    }

    #[test]
    fn cursor_keys_re_enable_follow_mode_and_home_returns_to_top() {
        let mut pane = DashboardPane::default();
        pane.show(tall_board());
        let _ = screen(&mut pane, 120, 10);
        let press = |code| KeyEvent::new(code, KeyModifiers::NONE);

        // Scroll to the bottom via PageDown while cursor stays at index 0.
        while pane.key(&press(KeyCode::PageDown)) == DashboardAction::Redraw {}
        assert!(pane.top() > 0);

        // Pressing k at index 0 while in Manual mode re-enables FollowCursor and snaps back.
        assert_eq!(
            pane.key(&press(KeyCode::Char('k'))),
            DashboardAction::Redraw
        );
        let shown = screen(&mut pane, 120, 10);
        assert!(
            shown.iter().any(|line| line.starts_with('▸')),
            "selected item should be visible after k:\n{shown:#?}"
        );

        // Scroll away again, then press Down to snap back.
        while pane.key(&press(KeyCode::PageDown)) == DashboardAction::Redraw {}
        assert_eq!(pane.key(&press(KeyCode::Down)), DashboardAction::Redraw);
        let shown = screen(&mut pane, 120, 10);
        assert!(
            shown.iter().any(|line| line.starts_with('▸')),
            "selected item should be visible after Down:\n{shown:#?}"
        );

        // G jumps to bottom, then g returns to row 0 and first jump.
        assert_eq!(pane.key(&press(KeyCode::End)), DashboardAction::Redraw);
        assert!(pane.top() > 0);
        assert_eq!(
            pane.key(&press(KeyCode::Char('g'))),
            DashboardAction::Redraw
        );
        assert_eq!(pane.top(), 0);
        let shown = screen(&mut pane, 120, 10);
        assert_eq!(shown[0].trim_start(), "Needs you (1)");
        assert!(shown[1].starts_with('▸'), "{shown:#?}");
    }

    #[test]
    fn scrolling_works_when_no_jumpable_entries_exist() {
        let empty_work = Work {
            machines: Vec::new(),
        };
        let board = Board::new(empty_work, &hardware::Poll::default(), wall());
        assert_eq!(board.jumps(), Vec::new());
        assert!(board.entries().len() >= 5);

        let mut pane = DashboardPane::default();
        pane.show(board);
        assert!(pane.chosen.is_none());

        // 4-row viewport -> body height 3, footer 1.
        let initial = screen(&mut pane, 80, 4);
        assert!(
            !initial[..3]
                .iter()
                .any(|line| line.contains("Tokens and money")),
            "{initial:#?}"
        );

        let press = |code| KeyEvent::new(code, KeyModifiers::NONE);
        assert_eq!(pane.key(&press(KeyCode::PageDown)), DashboardAction::Redraw);
        let scrolled = screen(&mut pane, 80, 4);
        assert!(
            scrolled[..3]
                .iter()
                .any(|line| line.contains("Tokens and money")),
            "{scrolled:#?}"
        );

        // Mouse wheel also scrolls when chosen is None.
        pane.mouse(wheel(MouseEventKind::ScrollUp));
        assert_eq!(pane.top(), 0);
        pane.mouse(wheel(MouseEventKind::ScrollDown));
        assert!(pane.top() > 0);

        // g returns to top; j/k/Enter are no-ops.
        assert_eq!(
            pane.key(&press(KeyCode::Char('g'))),
            DashboardAction::Redraw
        );
        assert_eq!(pane.top(), 0);
        assert_eq!(pane.key(&press(KeyCode::Char('j'))), DashboardAction::None);
        assert_eq!(pane.key(&press(KeyCode::Enter)), DashboardAction::None);
    }

    #[test]
    fn unrelated_control_chords_are_ignored() {
        let mut pane = DashboardPane::default();
        pane.show(tall_board());
        let _ = screen(&mut pane, 120, 10);
        for ch in ['w', 'h', 'j', 'k', 'l', 'g', 'c'] {
            let key = KeyEvent::new(KeyCode::Char(ch), KeyModifiers::CONTROL);
            assert_eq!(
                pane.key(&key),
                DashboardAction::None,
                "Ctrl+{ch} must remain unhandled"
            );
        }
    }

    #[test]
    fn board_shrink_clamps_scroll_offset() {
        let mut pane = DashboardPane::default();
        pane.show(tall_board());
        let _ = screen(&mut pane, 120, 10);
        let press = |code| KeyEvent::new(code, KeyModifiers::NONE);
        assert_eq!(pane.key(&press(KeyCode::End)), DashboardAction::Redraw);
        assert!(pane.top() > 10);

        // Replace with a small board whose entries fit in the 9-row body.
        let small = board(vec![agent_at("only", State::Working, 3)]);
        let expected_max = small.entries().len().saturating_sub(9);
        pane.show(small);
        assert_eq!(
            pane.top(),
            expected_max,
            "show() must clamp top when the board shrinks"
        );
    }

    #[test]
    fn footer_shows_hints_and_overflow_indicator_and_omits_on_one_row() {
        let mut pane = DashboardPane::default();
        pane.show(tall_board());

        // Tall board on 10-row viewport -> footer on row 9 has hints and ↓ indicator.
        let top_view = screen(&mut pane, 100, 10);
        assert!(top_view[9].contains("j/k select"), "{:?}", top_view[9]);
        assert!(top_view[9].contains("↓ 1-9/"), "{:?}", top_view[9]);

        // Middle of board -> ↕ indicator.
        let _ = pane.key(&KeyEvent::new(KeyCode::Char('d'), KeyModifiers::CONTROL));
        let mid_view = screen(&mut pane, 100, 10);
        assert!(mid_view[9].contains("↕ 6-14/"), "{:?}", mid_view[9]);

        // Bottom of board -> ↑ indicator.
        let _ = pane.key(&KeyEvent::new(KeyCode::End, KeyModifiers::NONE));
        let bot_view = screen(&mut pane, 100, 10);
        assert!(bot_view[9].contains("↑ "), "{:?}", bot_view[9]);

        // Viewport tall enough for all rows -> hints shown, no overflow arrows.
        let fit_view = screen(&mut pane, 100, 40);
        assert!(fit_view[39].contains("j/k select"), "{:?}", fit_view[39]);
        assert!(!fit_view[39].contains('↓'), "{:?}", fit_view[39]);
        assert!(!fit_view[39].contains('↑'), "{:?}", fit_view[39]);
        assert!(!fit_view[39].contains('↕'), "{:?}", fit_view[39]);

        // 1-row viewport -> omits footer without panicking.
        let tiny_view = screen(&mut pane, 100, 1);
        assert_eq!(tiny_view.len(), 1);
        assert_eq!(tiny_view[0].trim_start(), "Needs you (1)");
    }
}

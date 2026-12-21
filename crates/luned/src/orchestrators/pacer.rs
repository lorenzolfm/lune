use std::collections::{BTreeMap, BTreeSet};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use lune_domain::agent::Harness;
use lune_domain::mux::TerminalKey;
use lune_domain::projects::{Role, VIEWS_MAX, ViewId};
use lune_domain::rows::OrchestratorState;
use lune_protocol::agent_status::AgentStatus;

use crate::journal::{Kind, Noted};

use super::store::{BriefState, StoredOrchestrator};

pub const START_GRACE: Duration = Duration::from_secs(10);

pub const RETRY_BACKOFF: Duration = Duration::from_secs(15);

pub const END_SETTLE: Duration = Duration::from_secs(3);

const _: () = assert!(!START_GRACE.is_zero());
const _: () = assert!(!RETRY_BACKOFF.is_zero());
const _: () = assert!(!END_SETTLE.is_zero());

#[derive(Clone, Copy, Debug)]
pub struct TickTime {
    pub wall: SystemTime,
    pub mono: Instant,
}

impl TickTime {
    #[must_use]
    pub fn now() -> TickTime {
        TickTime {
            wall: SystemTime::now(),
            mono: Instant::now(),
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum PassKind {
    InitialBrief,
    Pass,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct PublicStatus {
    pub pacing: bool,
    pub last_pass: Option<SystemTime>,
    pub state: OrchestratorState,
}

impl PublicStatus {
    pub const UNSEEN: PublicStatus = PublicStatus {
        pacing: true,
        last_pass: None,
        state: OrchestratorState::Looking,
    };
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct RunningAgent {
    pub harness: Option<Harness>,
    pub status: AgentStatus,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Standing {
    Looking,
    Running {
        key: TerminalKey,
        agent: Option<RunningAgent>,
    },
    Asleep {
        harness: Harness,
    },
    Ended,
}

impl Standing {
    #[must_use]
    pub fn harness(&self) -> Option<Harness> {
        match self {
            Standing::Running { agent, .. } => agent.as_ref()?.harness,
            Standing::Asleep { harness } => Some(*harness),
            Standing::Looking | Standing::Ended => None,
        }
    }

    #[must_use]
    pub fn status(&self) -> Option<&AgentStatus> {
        match self {
            Standing::Running { agent, .. } => agent.as_ref().map(|agent| &agent.status),
            Standing::Looking | Standing::Asleep { .. } | Standing::Ended => None,
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Observed {
    pub view: ViewId,
    pub role: Role,
    pub project: String,
    pub standing: Standing,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct DuePass {
    pub view: ViewId,
    pub role: Role,
    pub project: String,
    pub key: TerminalKey,
    pub harness: Harness,
    pub kind: PassKind,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct End {
    pub view: ViewId,
    pub role: Role,
    pub project: String,
    pub harness: Option<Harness>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Act {
    Send(DuePass),
    Wake(ViewId),
    NoteEnd(End),
}

#[derive(Clone, Debug, PartialEq, Eq)]
enum Identity {
    Main,
    Project(String),
}

impl Identity {
    fn of(role: Role, project: String) -> Identity {
        match role {
            Role::MainOrchestrator => Identity::Main,
            Role::ProjectOrchestrator => Identity::Project(project),
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum PassPhase {
    Ready { retry_after: Option<Instant> },
    InFlight { was_urgent: bool },
    Dispatched { sent_at: Instant },
    Working,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Pacing {
    Active { urgent: bool },
    Stopped,
}

impl Pacing {
    const fn is_active(self) -> bool {
        matches!(self, Pacing::Active { .. })
    }

    const fn is_urgent(self) -> bool {
        matches!(self, Pacing::Active { urgent: true })
    }

    fn take_urgent(&mut self) -> bool {
        match self {
            Pacing::Active { urgent } => std::mem::replace(urgent, false),
            Pacing::Stopped => false,
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum EndWatch {
    Clear,
    Settling { since: Instant },
    Noted { at: SystemTime },
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Seen {
    Looking,
    Running,
    Asleep,
    Ended,
}

impl Seen {
    const fn of(standing: &Standing) -> Seen {
        match standing {
            Standing::Looking => Seen::Looking,
            Standing::Running { .. } => Seen::Running,
            Standing::Asleep { .. } => Seen::Asleep,
            Standing::Ended => Seen::Ended,
        }
    }
}

#[derive(Clone, Debug)]
struct Tracked {
    identity: Option<Identity>,
    pacing: Pacing,
    brief: BriefState,
    last_pass_mono: Option<Instant>,
    phase: PassPhase,
    harness: Option<Harness>,
    seen: Seen,
    end: EndWatch,
    wake_after: Option<Instant>,
}

impl Tracked {
    fn from_stored(stored: StoredOrchestrator) -> Tracked {
        let pacing = if stored.pacing {
            Pacing::Active { urgent: false }
        } else {
            Pacing::Stopped
        };
        Tracked {
            identity: None,
            pacing,
            brief: stored.brief,
            last_pass_mono: None,
            phase: PassPhase::Ready { retry_after: None },
            harness: stored.harness,
            seen: Seen::Looking,
            end: stored
                .end_noted_at
                .map_or(EndWatch::Clear, |at| EndWatch::Noted { at }),
            wake_after: None,
        }
    }

    fn end_noted_at(&self) -> Option<SystemTime> {
        match self.end {
            EndWatch::Noted { at } => Some(at),
            EndWatch::Clear | EndWatch::Settling { .. } => None,
        }
    }

    fn as_stored(&self) -> StoredOrchestrator {
        StoredOrchestrator {
            pacing: self.pacing.is_active(),
            brief: self.brief,
            harness: self.harness,
            end_noted_at: self.end_noted_at(),
        }
    }

    fn as_public(&self) -> PublicStatus {
        PublicStatus {
            pacing: self.pacing.is_active(),
            last_pass: self.brief.last_pass(),
            state: match self.seen {
                Seen::Looking => OrchestratorState::Looking,
                Seen::Running => OrchestratorState::Running,
                Seen::Asleep => OrchestratorState::Asleep,
                Seen::Ended => OrchestratorState::Ended {
                    noted_at: self.end_noted_at(),
                },
            },
        }
    }

    fn ends(&mut self, standing: &Standing, now: TickTime) -> bool {
        match standing {
            Standing::Ended => match self.end {
                EndWatch::Clear => {
                    self.end = EndWatch::Settling { since: now.mono };
                    false
                }
                EndWatch::Settling { since } => {
                    let settled = now.mono.saturating_duration_since(since) >= END_SETTLE;
                    if settled && self.pacing.is_active() {
                        self.end = EndWatch::Noted {
                            at: whole_millis(now.wall),
                        };
                        return true;
                    }
                    false
                }
                EndWatch::Noted { .. } => false,
            },
            Standing::Running { agent: Some(_), .. } | Standing::Asleep { .. } => {
                self.end = EndWatch::Clear;
                false
            }
            Standing::Running { agent: None, .. } | Standing::Looking => {
                if matches!(self.end, EndWatch::Settling { .. }) {
                    self.end = EndWatch::Clear;
                }
                false
            }
        }
    }

    fn wakes(&mut self, now: Instant) -> bool {
        if self.wake_after.is_some_and(|until| now < until) {
            return false;
        }
        self.wake_after = Some(now + RETRY_BACKOFF);
        true
    }
}

fn whole_millis(at: SystemTime) -> SystemTime {
    let Ok(since) = at.duration_since(UNIX_EPOCH) else {
        return UNIX_EPOCH;
    };
    at - Duration::from_nanos(u64::from(since.subsec_nanos() % 1_000_000))
}

pub struct Pacer {
    entries: BTreeMap<ViewId, Tracked>,
}

impl Pacer {
    #[must_use]
    pub fn new(initial: BTreeMap<ViewId, StoredOrchestrator>) -> Pacer {
        assert!(initial.len() <= VIEWS_MAX);
        let entries = initial
            .into_iter()
            .map(|(view, stored)| (view, Tracked::from_stored(stored)))
            .collect();
        Pacer { entries }
    }

    pub fn register(
        &mut self,
        view: ViewId,
        role: Role,
        project: String,
        started: Option<Harness>,
    ) {
        let reset_brief = started.is_some();
        if !self.entries.contains_key(&view) && self.entries.len() >= VIEWS_MAX {
            return;
        }
        let entry = self
            .entries
            .entry(view)
            .or_insert_with(|| Tracked::from_stored(StoredOrchestrator::default()));
        entry.identity = Some(Identity::of(role, project));
        entry.pacing = Pacing::Active {
            urgent: !reset_brief && entry.pacing.is_urgent(),
        };
        if let Some(harness) = started {
            entry.harness = Some(harness);
            entry.end = EndWatch::Clear;
            entry.brief = BriefState::Pending;
            entry.last_pass_mono = None;
            entry.phase = PassPhase::Ready { retry_after: None };
        } else if let PassPhase::Ready { retry_after } = &mut entry.phase {
            *retry_after = None;
        }
        assert!(self.entries.len() <= VIEWS_MAX);
    }

    pub fn stop(&mut self, view: ViewId, role: Role, project: String) -> bool {
        let identity = Identity::of(role, project);
        if let Some(entry) = self.entries.get_mut(&view) {
            entry.identity = Some(identity);
            let was_pacing = entry.pacing.is_active();
            entry.pacing = Pacing::Stopped;
            if let PassPhase::Ready { retry_after } = &mut entry.phase {
                *retry_after = None;
            }
            return was_pacing;
        }
        if self.entries.len() < VIEWS_MAX {
            let mut stopped = Tracked::from_stored(StoredOrchestrator {
                pacing: false,
                ..StoredOrchestrator::default()
            });
            stopped.identity = Some(identity);
            self.entries.insert(view, stopped);
        }
        assert!(self.entries.len() <= VIEWS_MAX);
        true
    }

    pub fn remove(&mut self, view: ViewId) {
        self.entries.remove(&view);
    }

    pub fn on_journal_event(&mut self, noted: &Noted) {
        if !is_early_wake_event(noted.kind) {
            return;
        }
        for entry in self.entries.values_mut() {
            let Pacing::Active { urgent } = &mut entry.pacing else {
                continue;
            };
            let matches = match &entry.identity {
                Some(Identity::Main) => true,
                Some(Identity::Project(name)) => noted.project.as_deref() == Some(name.as_str()),
                None => false,
            };
            if matches {
                *urgent = true;
            }
        }
    }

    pub fn step(
        &mut self,
        now: TickTime,
        pass_interval: Duration,
        observed: &[Observed],
        prune_missing: bool,
    ) -> Vec<Act> {
        assert!(!pass_interval.is_zero());
        assert!(observed.len() <= VIEWS_MAX);
        let seen: BTreeSet<ViewId> = observed.iter().map(|it| it.view).collect();
        if prune_missing {
            self.entries.retain(|view, _| seen.contains(view));
        }
        let mut acts = Vec::new();
        let grace = START_GRACE.min(pass_interval);
        for obs in observed {
            if !self.entries.contains_key(&obs.view) && self.entries.len() >= VIEWS_MAX {
                continue;
            }
            let entry = self
                .entries
                .entry(obs.view)
                .or_insert_with(|| Tracked::from_stored(StoredOrchestrator::default()));
            entry.identity = Some(Identity::of(obs.role, obs.project.clone()));
            entry.seen = Seen::of(&obs.standing);
            if let Some(harness) = obs.standing.harness() {
                entry.harness = Some(harness);
            }
            if entry.ends(&obs.standing, now) {
                acts.push(Act::NoteEnd(End {
                    view: obs.view,
                    role: obs.role,
                    project: obs.project.clone(),
                    harness: entry.harness,
                }));
            }
            update_phase(entry, &obs.standing, now.mono, grace);

            if !entry.pacing.is_active() {
                continue;
            }
            let PassPhase::Ready { retry_after } = entry.phase else {
                continue;
            };
            if retry_after.is_some_and(|until| now.mono < until) {
                continue;
            }
            let asleep = matches!(obs.standing, Standing::Asleep { .. });
            if !asleep && !status_ready(obs.standing.status()) {
                continue;
            }
            let kind = match entry.brief {
                BriefState::Pending => Some(PassKind::InitialBrief),
                BriefState::Sent { last_pass } => {
                    if entry.pacing.is_urgent()
                        || interval_elapsed(entry.last_pass_mono, last_pass, now, pass_interval)
                    {
                        Some(PassKind::Pass)
                    } else {
                        None
                    }
                }
            };
            let Some(kind) = kind else {
                continue;
            };
            let (key, harness) = match &obs.standing {
                Standing::Asleep { .. } => {
                    if entry.wakes(now.mono) {
                        acts.push(Act::Wake(obs.view));
                    }
                    continue;
                }
                Standing::Running {
                    key,
                    agent:
                        Some(RunningAgent {
                            harness: Some(harness),
                            ..
                        }),
                } => (*key, *harness),
                Standing::Running { .. } | Standing::Looking | Standing::Ended => continue,
            };
            entry.wake_after = None;
            let was_urgent = entry.pacing.take_urgent();
            entry.phase = PassPhase::InFlight { was_urgent };
            acts.push(Act::Send(DuePass {
                view: obs.view,
                role: obs.role,
                project: obs.project.clone(),
                key,
                harness,
                kind,
            }));
        }
        assert!(
            acts.len() <= observed.len(),
            "an orchestrator is ended, asleep or ready, never two at once"
        );
        assert!(self.entries.len() <= VIEWS_MAX);
        acts
    }

    pub fn delivered(&mut self, view: ViewId, _kind: PassKind, now: TickTime, ok: bool) {
        let Some(entry) = self.entries.get_mut(&view) else {
            return;
        };
        let was_urgent = match entry.phase {
            PassPhase::InFlight { was_urgent } => was_urgent,
            PassPhase::Ready { .. } | PassPhase::Dispatched { .. } | PassPhase::Working => false,
        };
        if ok {
            entry.brief = BriefState::Sent {
                last_pass: now.wall,
            };
            entry.last_pass_mono = Some(now.mono);
            entry.phase = PassPhase::Dispatched { sent_at: now.mono };
        } else {
            if was_urgent && let Pacing::Active { urgent } = &mut entry.pacing {
                *urgent = true;
            }
            let retry_after = entry.pacing.is_active().then_some(now.mono + RETRY_BACKOFF);
            entry.phase = PassPhase::Ready { retry_after };
        }
    }

    #[must_use]
    pub fn status(&self, view: ViewId) -> Option<PublicStatus> {
        self.entries.get(&view).map(Tracked::as_public)
    }

    #[must_use]
    pub fn harness(&self, view: ViewId) -> Option<Harness> {
        self.entries.get(&view)?.harness
    }

    #[must_use]
    pub fn statuses(&self) -> BTreeMap<ViewId, PublicStatus> {
        assert!(self.entries.len() <= VIEWS_MAX);
        self.entries
            .iter()
            .map(|(&view, entry)| (view, entry.as_public()))
            .collect()
    }

    #[must_use]
    pub fn matches_stored(&self, stored: &BTreeMap<ViewId, StoredOrchestrator>) -> bool {
        self.entries.len() == stored.len()
            && self.entries.iter().zip(stored.iter()).all(
                |((view, entry), (stored_view, stored_entry))| {
                    view == stored_view && entry.as_stored() == *stored_entry
                },
            )
    }

    #[must_use]
    pub fn stored(&self) -> BTreeMap<ViewId, StoredOrchestrator> {
        assert!(self.entries.len() <= VIEWS_MAX);
        self.entries
            .iter()
            .map(|(&view, entry)| (view, entry.as_stored()))
            .collect()
    }
}

#[must_use]
pub(crate) fn is_early_wake_event(kind: Kind) -> bool {
    matches!(
        kind,
        Kind::FlowPaused | Kind::FlowLanded | Kind::FlowDone | Kind::FlowAborted
    )
}

fn status_ready(status: Option<&AgentStatus>) -> bool {
    matches!(
        status,
        Some(AgentStatus::Idle | AgentStatus::Done { .. } | AgentStatus::Stopped)
    )
}

fn update_phase(entry: &mut Tracked, standing: &Standing, now_mono: Instant, grace: Duration) {
    if matches!(entry.phase, PassPhase::InFlight { .. }) {
        return;
    }
    if matches!(standing, Standing::Asleep { .. })
        && matches!(
            entry.phase,
            PassPhase::Dispatched { .. } | PassPhase::Working
        )
    {
        entry.phase = PassPhase::Ready { retry_after: None };
    }
    match standing.status() {
        Some(AgentStatus::Working) => {
            entry.phase = PassPhase::Working;
        }
        status if status_ready(status) => match entry.phase {
            PassPhase::Working => {
                entry.phase = PassPhase::Ready { retry_after: None };
            }
            PassPhase::Dispatched { sent_at } => {
                if now_mono.saturating_duration_since(sent_at) >= grace {
                    entry.phase = PassPhase::Ready { retry_after: None };
                }
            }
            PassPhase::Ready { .. } | PassPhase::InFlight { .. } => {}
        },
        _ => {}
    }
}

fn interval_elapsed(
    last_pass_mono: Option<Instant>,
    last_pass_wall: SystemTime,
    now: TickTime,
    interval: Duration,
) -> bool {
    match last_pass_mono {
        Some(at) => now.mono.saturating_duration_since(at) >= interval,
        None => now.wall.duration_since(last_pass_wall).unwrap_or_default() >= interval,
    }
}

#[cfg(test)]
mod tests {
    use std::num::NonZeroU32;
    use std::time::UNIX_EPOCH;

    use lune_domain::mux::OwnMade;

    use super::*;

    struct FakeClock {
        wall: SystemTime,
        mono: Instant,
    }

    impl FakeClock {
        fn new(secs: u64) -> FakeClock {
            FakeClock {
                wall: UNIX_EPOCH + Duration::from_secs(secs),
                mono: Instant::now(),
            }
        }

        fn advance(&mut self, secs: u64) {
            let step = Duration::from_secs(secs);
            self.wall += step;
            self.mono += step;
        }

        fn step_wall_back(&mut self, secs: u64) {
            self.wall -= Duration::from_secs(secs);
        }

        fn now(&self) -> TickTime {
            TickTime {
                wall: self.wall,
                mono: self.mono,
            }
        }

        fn wall(&self) -> SystemTime {
            self.wall
        }
    }

    struct FakeAgent {
        view: ViewId,
        role: Role,
        project: String,
        key: TerminalKey,
        status: AgentStatus,
        elsewhere: Option<Standing>,
        received: Vec<(SystemTime, PassKind)>,
    }

    impl FakeAgent {
        fn new(id: u64, role: Role, project: &str) -> FakeAgent {
            let term_id = u32::try_from(id).unwrap();
            FakeAgent {
                view: ViewId::of(id).unwrap(),
                role,
                project: project.to_owned(),
                key: TerminalKey {
                    id: NonZeroU32::new(term_id).unwrap(),
                    made: OwnMade::from_nanos(1),
                },
                status: AgentStatus::Idle,
                elsewhere: None,
                received: Vec::new(),
            }
        }

        fn observed(&self) -> Observed {
            Observed {
                view: self.view,
                role: self.role,
                project: self.project.clone(),
                standing: self.elsewhere.clone().unwrap_or_else(|| Standing::Running {
                    key: self.key,
                    agent: Some(RunningAgent {
                        harness: Some(Harness::ClaudeCode),
                        status: self.status.clone(),
                    }),
                }),
            }
        }

        fn receive(&mut self, at: SystemTime, kind: PassKind) {
            self.received.push((at, kind));
            self.status = AgentStatus::Working;
        }

        fn finish_turn(&mut self) {
            self.status = AgentStatus::Idle;
        }
    }

    fn tick(
        pacer: &mut Pacer,
        clock: &FakeClock,
        interval_secs: u64,
        agents: &mut [FakeAgent],
    ) -> Vec<Act> {
        let obs: Vec<Observed> = agents.iter().map(FakeAgent::observed).collect();
        let acts = pacer.step(clock.now(), Duration::from_secs(interval_secs), &obs, true);
        let (sends, others) = acts
            .into_iter()
            .partition(|act| matches!(act, Act::Send(_)));
        for pass in sent(sends) {
            let agent = agents.iter_mut().find(|a| a.view == pass.view).unwrap();
            agent.receive(clock.wall(), pass.kind);
            pacer.delivered(pass.view, pass.kind, clock.now(), true);
        }
        others
    }

    fn sent(acts: Vec<Act>) -> Vec<DuePass> {
        acts.into_iter()
            .map(|act| match act {
                Act::Send(pass) => pass,
                Act::Wake(_) | Act::NoteEnd(_) => panic!("no pass to send: {act:?}"),
            })
            .collect()
    }

    fn state(pacer: &Pacer, agent: &FakeAgent) -> OrchestratorState {
        pacer.status(agent.view).unwrap().state
    }

    fn asleep() -> Standing {
        Standing::Asleep {
            harness: Harness::ClaudeCode,
        }
    }

    #[test]
    fn sends_initial_brief_then_passes_on_interval_only_after_turn_ends() {
        let mut clock = FakeClock::new(1_000);
        let mut pacer = Pacer::new(BTreeMap::new());
        let mut agent = FakeAgent::new(1, Role::ProjectOrchestrator, "lune");

        tick(&mut pacer, &clock, 600, std::slice::from_mut(&mut agent));
        assert_eq!(agent.received, [(clock.wall(), PassKind::InitialBrief)]);

        clock.advance(600);
        tick(&mut pacer, &clock, 600, std::slice::from_mut(&mut agent));
        assert_eq!(
            agent.received.len(),
            1,
            "does not send pass while agent is still working"
        );

        clock.advance(120);
        agent.finish_turn();
        tick(&mut pacer, &clock, 600, std::slice::from_mut(&mut agent));
        assert_eq!(agent.received.len(), 2);
        assert_eq!(agent.received[1], (clock.wall(), PassKind::Pass));

        clock.advance(30);
        agent.finish_turn();
        clock.advance(569);
        tick(&mut pacer, &clock, 600, std::slice::from_mut(&mut agent));
        assert_eq!(
            agent.received.len(),
            2,
            "does not send pass before pass_secs elapses"
        );

        clock.advance(1);
        tick(&mut pacer, &clock, 600, std::slice::from_mut(&mut agent));
        assert_eq!(agent.received.len(), 3);
        assert_eq!(agent.received[2], (clock.wall(), PassKind::Pass));
    }

    #[test]
    fn wakes_early_on_flow_pause_land_or_abort_for_matching_project_after_turn_ends() {
        let mut clock = FakeClock::new(2_000);
        let mut pacer = Pacer::new(BTreeMap::new());
        let mut agents = [
            FakeAgent::new(1, Role::ProjectOrchestrator, "lune"),
            FakeAgent::new(2, Role::ProjectOrchestrator, "garimpo"),
            FakeAgent::new(3, Role::MainOrchestrator, "Orchestrator"),
        ];

        tick(&mut pacer, &clock, 600, &mut agents);
        for agent in &mut agents {
            assert_eq!(agent.received.len(), 1);
            agent.finish_turn();
        }
        clock.advance(30);
        tick(&mut pacer, &clock, 600, &mut agents);
        assert_eq!(agents[0].received.len(), 1);
        assert_eq!(agents[1].received.len(), 1);
        assert_eq!(agents[2].received.len(), 1);

        pacer.on_journal_event(&Noted::of(Kind::FlowPaused).project("lune"));
        clock.advance(5);
        tick(&mut pacer, &clock, 600, &mut agents);
        assert_eq!(
            agents[0].received.len(),
            2,
            "lune orchestrator wakes early on lune flow pause"
        );
        assert_eq!(
            agents[1].received.len(),
            1,
            "garimpo orchestrator does not wake on lune flow pause"
        );
        assert_eq!(
            agents[2].received.len(),
            2,
            "main orchestrator wakes early on flow pause"
        );

        pacer.on_journal_event(&Noted::of(Kind::FlowLanded).project("lune"));
        clock.advance(5);
        tick(&mut pacer, &clock, 600, &mut agents);
        assert_eq!(
            agents[0].received.len(),
            2,
            "early wake waits while lune orchestrator is working"
        );

        agents[0].finish_turn();
        clock.advance(5);
        tick(&mut pacer, &clock, 600, &mut agents);
        assert_eq!(
            agents[0].received.len(),
            3,
            "latched early wake fires as soon as turn ends"
        );
    }

    #[test]
    fn stop_halts_passes_and_register_resumes_them() {
        let mut clock = FakeClock::new(3_000);
        let mut pacer = Pacer::new(BTreeMap::new());
        let mut agent = FakeAgent::new(1, Role::ProjectOrchestrator, "lune");

        tick(&mut pacer, &clock, 600, std::slice::from_mut(&mut agent));
        agent.finish_turn();
        assert!(pacer.stop(agent.view, agent.role, agent.project.clone()));
        assert!(!pacer.stop(agent.view, agent.role, agent.project.clone()));

        pacer.on_journal_event(&Noted::of(Kind::FlowPaused).project("lune"));
        clock.advance(1_200);
        tick(&mut pacer, &clock, 600, std::slice::from_mut(&mut agent));
        assert_eq!(
            agent.received.len(),
            1,
            "stopped orchestrator receives no pass"
        );

        pacer.register(
            agent.view,
            Role::ProjectOrchestrator,
            "lune".to_owned(),
            None,
        );
        tick(&mut pacer, &clock, 600, std::slice::from_mut(&mut agent));
        assert_eq!(agent.received.len(), 2);
        assert_eq!(agent.received[1].1, PassKind::Pass);
    }

    #[test]
    fn stop_on_unobserved_view_persists_stopped_state_and_blocks_first_tick() {
        let clock = FakeClock::new(3_500);
        let mut pacer = Pacer::new(BTreeMap::new());
        let mut agent = FakeAgent::new(7, Role::ProjectOrchestrator, "lune");

        assert!(pacer.stop(agent.view, agent.role, agent.project.clone()));
        assert!(!pacer.stop(agent.view, agent.role, agent.project.clone()));

        tick(&mut pacer, &clock, 600, std::slice::from_mut(&mut agent));
        assert!(
            agent.received.is_empty(),
            "stopped view never sends brief on subsequent tick"
        );
    }

    #[test]
    fn journal_event_arriving_while_pass_in_flight_is_not_lost() {
        let mut clock = FakeClock::new(5_000);
        let mut pacer = Pacer::new(BTreeMap::new());
        let mut agent = FakeAgent::new(1, Role::ProjectOrchestrator, "lune");

        let obs = [agent.observed()];
        let due = sent(pacer.step(clock.now(), Duration::from_secs(600), &obs, true));
        assert_eq!(due.len(), 1);
        assert_eq!(due[0].kind, PassKind::InitialBrief);

        pacer.on_journal_event(&Noted::of(Kind::FlowPaused).project("lune"));

        agent.receive(clock.wall(), due[0].kind);
        pacer.delivered(due[0].view, due[0].kind, clock.now(), true);

        clock.advance(2);
        tick(&mut pacer, &clock, 600, std::slice::from_mut(&mut agent));
        assert_eq!(agent.received.len(), 1, "waits while turn is still working");

        clock.advance(3);
        agent.finish_turn();
        tick(&mut pacer, &clock, 600, std::slice::from_mut(&mut agent));
        assert_eq!(
            agent.received.len(),
            2,
            "urgent event received while delivery was in flight triggers follow-up pass"
        );
    }

    #[test]
    fn failed_urgent_delivery_keeps_urgency_after_retry_backoff() {
        let mut clock = FakeClock::new(6_000);
        let mut pacer = Pacer::new(BTreeMap::new());
        let mut agent = FakeAgent::new(1, Role::ProjectOrchestrator, "lune");

        tick(&mut pacer, &clock, 600, std::slice::from_mut(&mut agent));
        agent.finish_turn();

        pacer.on_journal_event(&Noted::of(Kind::FlowPaused).project("lune"));
        clock.advance(15);
        let obs = [agent.observed()];
        let due = sent(pacer.step(clock.now(), Duration::from_secs(600), &obs, true));
        assert_eq!(due.len(), 1);
        pacer.delivered(due[0].view, due[0].kind, clock.now(), false);

        clock.advance(10);
        assert!(
            pacer
                .step(
                    clock.now(),
                    Duration::from_secs(600),
                    &[agent.observed()],
                    true
                )
                .is_empty(),
            "respects RETRY_BACKOFF"
        );

        clock.advance(5);
        tick(&mut pacer, &clock, 600, std::slice::from_mut(&mut agent));
        assert_eq!(
            agent.received.len(),
            2,
            "retries urgent pass after backoff without waiting full 600s"
        );
    }

    #[test]
    fn backward_wall_clock_jump_does_not_stall_in_session_pacing() {
        let mut clock = FakeClock::new(10_000);
        let mut pacer = Pacer::new(BTreeMap::new());
        let mut agent = FakeAgent::new(1, Role::ProjectOrchestrator, "lune");

        tick(&mut pacer, &clock, 600, std::slice::from_mut(&mut agent));
        agent.finish_turn();

        clock.step_wall_back(3_600);
        clock.advance(600);
        tick(&mut pacer, &clock, 600, std::slice::from_mut(&mut agent));
        assert_eq!(
            agent.received.len(),
            2,
            "monotonic clock still fires pass on interval despite backward wall jump"
        );
    }

    #[test]
    fn does_not_send_pass_when_blocked_and_resumes_after_restart() {
        let mut clock = FakeClock::new(4_000);
        let mut pacer = Pacer::new(BTreeMap::new());
        let mut agent = FakeAgent::new(1, Role::ProjectOrchestrator, "lune");

        tick(&mut pacer, &clock, 600, std::slice::from_mut(&mut agent));
        agent.finish_turn();

        let saved = pacer.stored();
        let mut restarted = Pacer::new(saved);
        agent.status = AgentStatus::Blocked {
            reason: lune_protocol::agent_status::BlockedReason::Permission,
            message: None,
        };
        clock.advance(600);
        tick(
            &mut restarted,
            &clock,
            600,
            std::slice::from_mut(&mut agent),
        );
        assert_eq!(agent.received.len(), 1, "never types into a blocked agent");

        agent.status = AgentStatus::Idle;
        tick(
            &mut restarted,
            &clock,
            600,
            std::slice::from_mut(&mut agent),
        );
        assert_eq!(agent.received.len(), 2);
        assert_eq!(
            agent.received[1].1,
            PassKind::Pass,
            "after restart sends run one pass instead of re-sending brief"
        );
    }

    #[test]
    fn an_end_is_noted_once_after_it_settles_and_never_again_after_a_restart() {
        let mut clock = FakeClock::new(7_000);
        let mut pacer = Pacer::new(BTreeMap::new());
        let mut agent = FakeAgent::new(1, Role::ProjectOrchestrator, "lune");
        tick(&mut pacer, &clock, 600, std::slice::from_mut(&mut agent));
        assert_eq!(state(&pacer, &agent), OrchestratorState::Running);

        agent.elsewhere = Some(Standing::Ended);
        let first = tick(&mut pacer, &clock, 600, std::slice::from_mut(&mut agent));
        assert_eq!(first, [], "an end waits to settle before it is noted");
        assert_eq!(
            state(&pacer, &agent),
            OrchestratorState::Ended { noted_at: None }
        );

        clock.advance(END_SETTLE.as_secs());
        let noted = tick(&mut pacer, &clock, 600, std::slice::from_mut(&mut agent));
        let end = End {
            view: agent.view,
            role: agent.role,
            project: "lune".to_owned(),
            harness: Some(Harness::ClaudeCode),
        };
        assert_eq!(noted, [Act::NoteEnd(end)]);
        let ended = OrchestratorState::Ended {
            noted_at: Some(clock.wall()),
        };
        assert_eq!(state(&pacer, &agent), ended);

        let mut restarted = Pacer::new(pacer.stored());
        for standing in [Standing::Looking, Standing::Ended, Standing::Ended] {
            agent.elsewhere = Some(standing);
            clock.advance(1_200);
            for pacer in [&mut pacer, &mut restarted] {
                let acts = tick(pacer, &clock, 600, std::slice::from_mut(&mut agent));
                assert_eq!(acts, [], "one end is noted once");
            }
        }
        assert_eq!(state(&restarted, &agent), ended);
        assert_eq!(restarted.harness(agent.view), Some(Harness::ClaudeCode));
        assert_eq!(
            agent.received.len(),
            1,
            "an ended orchestrator gets no pass"
        );
    }

    #[test]
    fn an_orchestrator_not_looked_at_yet_or_gone_for_a_moment_has_not_ended() {
        let mut clock = FakeClock::new(7_500);
        let mut pacer = Pacer::new(BTreeMap::new());
        let mut agent = FakeAgent::new(1, Role::MainOrchestrator, "Orchestrator");
        for standing in [
            Standing::Looking,
            Standing::Looking,
            Standing::Ended,
            Standing::Looking,
            Standing::Ended,
            Standing::Running {
                key: agent.key,
                agent: None,
            },
            Standing::Ended,
            asleep(),
        ] {
            clock.advance(END_SETTLE.as_secs());
            agent.elsewhere = Some(standing);
            let acts = tick(&mut pacer, &clock, 600, std::slice::from_mut(&mut agent));
            assert!(
                !acts.iter().any(|act| matches!(act, Act::NoteEnd(_))),
                "{acts:?}"
            );
        }
    }

    #[test]
    fn a_stopped_orchestrators_end_shows_but_is_not_noted() {
        let mut clock = FakeClock::new(7_800);
        let mut pacer = Pacer::new(BTreeMap::new());
        let mut agent = FakeAgent::new(1, Role::ProjectOrchestrator, "lune");
        pacer.stop(agent.view, agent.role, agent.project.clone());
        agent.elsewhere = Some(Standing::Ended);
        for _ in 0..3 {
            clock.advance(END_SETTLE.as_secs());
            let acts = tick(&mut pacer, &clock, 600, std::slice::from_mut(&mut agent));
            assert_eq!(acts, []);
        }
        assert_eq!(
            state(&pacer, &agent),
            OrchestratorState::Ended { noted_at: None }
        );
    }

    #[test]
    fn an_agent_run_again_in_the_same_view_ends_anew() {
        let mut clock = FakeClock::new(8_000);
        let mut pacer = Pacer::new(BTreeMap::new());
        let mut agent = FakeAgent::new(1, Role::ProjectOrchestrator, "lune");
        let mut noted = 0;
        for _ in 0..2 {
            agent.elsewhere = None;
            tick(&mut pacer, &clock, 600, std::slice::from_mut(&mut agent));
            assert_eq!(state(&pacer, &agent), OrchestratorState::Running);
            agent.elsewhere = Some(Standing::Ended);
            for _ in 0..3 {
                clock.advance(END_SETTLE.as_secs());
                noted += tick(&mut pacer, &clock, 600, std::slice::from_mut(&mut agent)).len();
            }
        }
        assert_eq!(noted, 2);
    }

    #[test]
    fn a_due_pass_wakes_a_paced_sleeper_and_reaches_it_once() {
        let mut clock = FakeClock::new(9_000);
        let mut pacer = Pacer::new(BTreeMap::new());
        let mut agent = FakeAgent::new(1, Role::ProjectOrchestrator, "lune");
        tick(&mut pacer, &clock, 600, std::slice::from_mut(&mut agent));
        assert_eq!(agent.received.len(), 1);

        agent.elsewhere = Some(asleep());
        clock.advance(599);
        let early = tick(&mut pacer, &clock, 600, std::slice::from_mut(&mut agent));
        assert_eq!(early, [], "it sleeps on until a pass is due");
        assert_eq!(state(&pacer, &agent), OrchestratorState::Asleep);

        clock.advance(1);
        let due = tick(&mut pacer, &clock, 600, std::slice::from_mut(&mut agent));
        assert_eq!(due, [Act::Wake(agent.view)]);
        clock.advance(1);
        let again = tick(&mut pacer, &clock, 600, std::slice::from_mut(&mut agent));
        assert_eq!(again, [], "one wake is asked for at a time");
        clock.advance(RETRY_BACKOFF.as_secs());
        let retried = tick(&mut pacer, &clock, 600, std::slice::from_mut(&mut agent));
        assert_eq!(
            retried,
            [Act::Wake(agent.view)],
            "a wake lost is asked again"
        );

        for standing in [
            Standing::Looking,
            Standing::Running {
                key: agent.key,
                agent: None,
            },
        ] {
            agent.elsewhere = Some(standing);
            clock.advance(1);
            let acts = tick(&mut pacer, &clock, 600, std::slice::from_mut(&mut agent));
            assert_eq!(acts, []);
            assert_eq!(agent.received.len(), 1, "the pass waits for its agent");
        }

        agent.elsewhere = None;
        agent.finish_turn();
        for _ in 0..3 {
            clock.advance(START_GRACE.as_secs());
            tick(&mut pacer, &clock, 600, std::slice::from_mut(&mut agent));
            agent.finish_turn();
        }
        assert_eq!(agent.received.len(), 2, "the due pass reaches it once");
        assert_eq!(agent.received[1].1, PassKind::Pass);
    }

    #[test]
    fn an_urgent_event_wakes_a_sleeper_and_its_pass_still_comes() {
        let mut clock = FakeClock::new(9_500);
        let mut pacer = Pacer::new(BTreeMap::new());
        let mut agent = FakeAgent::new(1, Role::ProjectOrchestrator, "lune");
        tick(&mut pacer, &clock, 600, std::slice::from_mut(&mut agent));
        agent.elsewhere = Some(asleep());
        clock.advance(5);
        pacer.on_journal_event(&Noted::of(Kind::FlowPaused).project("lune"));
        let acts = tick(&mut pacer, &clock, 600, std::slice::from_mut(&mut agent));
        assert_eq!(acts, [Act::Wake(agent.view)]);
        agent.elsewhere = None;
        agent.finish_turn();
        clock.advance(5);
        tick(&mut pacer, &clock, 600, std::slice::from_mut(&mut agent));
        assert_eq!(agent.received.len(), 2);
    }

    #[test]
    fn a_stopped_sleeper_is_never_woken() {
        let mut clock = FakeClock::new(9_800);
        let mut pacer = Pacer::new(BTreeMap::new());
        let mut agent = FakeAgent::new(1, Role::ProjectOrchestrator, "lune");
        tick(&mut pacer, &clock, 600, std::slice::from_mut(&mut agent));
        pacer.stop(agent.view, agent.role, agent.project.clone());
        agent.elsewhere = Some(asleep());
        pacer.on_journal_event(&Noted::of(Kind::FlowPaused).project("lune"));
        for _ in 0..3 {
            clock.advance(1_200);
            let acts = tick(&mut pacer, &clock, 600, std::slice::from_mut(&mut agent));
            assert_eq!(acts, []);
        }
        assert_eq!(state(&pacer, &agent), OrchestratorState::Asleep);
    }

    #[test]
    fn matches_stored_detects_unchanged_and_diverging_entries() {
        let empty = Pacer::new(BTreeMap::new());
        assert!(empty.matches_stored(&BTreeMap::new()));

        let view = ViewId::of(1).unwrap();
        let other = ViewId::of(2).unwrap();
        let at = UNIX_EPOCH + Duration::from_secs(5_000);
        let entry = StoredOrchestrator {
            pacing: true,
            brief: BriefState::Sent { last_pass: at },
            harness: Some(Harness::ClaudeCode),
            end_noted_at: None,
        };
        let stored = BTreeMap::from([(view, entry)]);
        let mut pacer = Pacer::new(stored.clone());
        assert!(pacer.matches_stored(&stored));
        assert!(!pacer.matches_stored(&BTreeMap::new()));

        let mut different_view = BTreeMap::new();
        different_view.insert(other, entry);
        assert!(!pacer.matches_stored(&different_view));

        let mut different_pacing = stored.clone();
        different_pacing.get_mut(&view).unwrap().pacing = false;
        assert!(!pacer.matches_stored(&different_pacing));

        pacer.stop(view, Role::ProjectOrchestrator, "lune".to_owned());
        assert!(!pacer.matches_stored(&stored));
        assert!(pacer.matches_stored(&different_pacing));
    }
}

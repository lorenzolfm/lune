use std::collections::{BTreeMap, BTreeSet};
use std::time::{Duration, SystemTime};

use lune_domain::agent::Harness;
use lune_domain::mux::TerminalKey;
use lune_domain::projects::{Role, ViewId};
use lune_protocol::agent_status::AgentStatus;

use crate::journal::{Kind, Noted};

use super::store::StoredOrchestrator;

pub const START_GRACE: Duration = Duration::from_secs(10);

pub const RETRY_BACKOFF: Duration = Duration::from_secs(15);

const _: () = assert!(!START_GRACE.is_zero());
const _: () = assert!(!RETRY_BACKOFF.is_zero());

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum PassKind {
    InitialBrief,
    Pass,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct PublicStatus {
    pub pacing: bool,
    pub last_pass: Option<SystemTime>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Observed {
    pub view: ViewId,
    pub role: Role,
    pub project: String,
    pub key: Option<TerminalKey>,
    pub harness: Option<Harness>,
    pub status: Option<AgentStatus>,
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

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum PassPhase {
    Ready,
    Dispatched { sent_at: SystemTime },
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
}

#[derive(Clone, Debug)]
struct Tracked {
    role: Option<Role>,
    project: Option<String>,
    pacing: Pacing,
    brief_sent: bool,
    last_pass: Option<SystemTime>,
    phase: PassPhase,
    in_flight: bool,
    retry_after: Option<SystemTime>,
}

impl Tracked {
    fn from_stored(stored: StoredOrchestrator) -> Tracked {
        let pacing = if stored.pacing {
            Pacing::Active { urgent: false }
        } else {
            Pacing::Stopped
        };
        Tracked {
            role: None,
            project: None,
            pacing,
            brief_sent: stored.brief_sent,
            last_pass: stored.last_pass,
            phase: PassPhase::Ready,
            in_flight: false,
            retry_after: None,
        }
    }

    fn as_stored(&self) -> StoredOrchestrator {
        StoredOrchestrator {
            pacing: self.pacing.is_active(),
            brief_sent: self.brief_sent,
            last_pass: self.last_pass,
        }
    }

    fn as_public(&self) -> PublicStatus {
        PublicStatus {
            pacing: self.pacing.is_active(),
            last_pass: self.last_pass,
        }
    }
}

pub struct Pacer {
    entries: BTreeMap<ViewId, Tracked>,
}

impl Pacer {
    #[must_use]
    pub fn new(initial: BTreeMap<ViewId, StoredOrchestrator>) -> Pacer {
        let entries = initial
            .into_iter()
            .map(|(view, stored)| (view, Tracked::from_stored(stored)))
            .collect();
        Pacer { entries }
    }

    pub fn register(&mut self, view: ViewId, role: Role, project: String, reset_brief: bool) {
        let entry = self
            .entries
            .entry(view)
            .or_insert_with(|| Tracked::from_stored(StoredOrchestrator::default()));
        entry.role = Some(role);
        entry.project = Some(project);
        entry.pacing = Pacing::Active {
            urgent: !reset_brief && entry.pacing.is_urgent(),
        };
        entry.retry_after = None;
        if reset_brief {
            entry.brief_sent = false;
            entry.last_pass = None;
            entry.phase = PassPhase::Ready;
            entry.in_flight = false;
        }
    }

    pub fn stop(&mut self, view: ViewId) -> bool {
        let Some(entry) = self.entries.get_mut(&view) else {
            return false;
        };
        let was_pacing = entry.pacing.is_active();
        entry.pacing = Pacing::Stopped;
        entry.retry_after = None;
        was_pacing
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
            let matches = match entry.role {
                Some(Role::MainOrchestrator) => true,
                Some(Role::ProjectOrchestrator) => {
                    entry.project.is_some() && entry.project == noted.project
                }
                None => false,
            };
            if matches {
                *urgent = true;
            }
        }
    }

    pub fn step(
        &mut self,
        now: SystemTime,
        pass_interval: Duration,
        observed: &[Observed],
        prune_missing: bool,
    ) -> Vec<DuePass> {
        let seen: BTreeSet<ViewId> = observed.iter().map(|it| it.view).collect();
        if prune_missing {
            self.entries.retain(|view, _| seen.contains(view));
        }
        let mut due = Vec::new();
        let grace = START_GRACE.min(pass_interval);
        for obs in observed {
            let entry = self
                .entries
                .entry(obs.view)
                .or_insert_with(|| Tracked::from_stored(StoredOrchestrator::default()));
            entry.role = Some(obs.role);
            entry.project = Some(obs.project.clone());
            update_phase(entry, obs.status.as_ref(), now, grace);

            if !entry.pacing.is_active() || entry.in_flight {
                continue;
            }
            if entry.retry_after.is_some_and(|until| now < until) {
                continue;
            }
            if entry.phase != PassPhase::Ready {
                continue;
            }
            if !status_ready(obs.status.as_ref()) {
                continue;
            }
            let (Some(key), Some(harness)) = (obs.key, obs.harness) else {
                continue;
            };
            let kind = if !entry.brief_sent {
                Some(PassKind::InitialBrief)
            } else if entry.pacing.is_urgent()
                || interval_elapsed(entry.last_pass, now, pass_interval)
            {
                Some(PassKind::Pass)
            } else {
                None
            };
            let Some(kind) = kind else {
                continue;
            };
            entry.in_flight = true;
            due.push(DuePass {
                view: obs.view,
                role: obs.role,
                project: obs.project.clone(),
                key,
                harness,
                kind,
            });
        }
        due
    }

    pub fn delivered(&mut self, view: ViewId, kind: PassKind, now: SystemTime, ok: bool) {
        let Some(entry) = self.entries.get_mut(&view) else {
            return;
        };
        entry.in_flight = false;
        if ok {
            if kind == PassKind::InitialBrief {
                entry.brief_sent = true;
            }
            entry.last_pass = Some(now);
            entry.phase = PassPhase::Dispatched { sent_at: now };
            if let Pacing::Active { urgent } = &mut entry.pacing {
                *urgent = false;
            }
            entry.retry_after = None;
        } else {
            entry.retry_after = Some(now + RETRY_BACKOFF);
        }
    }

    #[must_use]
    pub fn status(&self, view: ViewId) -> Option<PublicStatus> {
        self.entries.get(&view).map(Tracked::as_public)
    }

    #[must_use]
    pub fn statuses(&self) -> BTreeMap<ViewId, PublicStatus> {
        self.entries
            .iter()
            .map(|(&view, entry)| (view, entry.as_public()))
            .collect()
    }

    #[must_use]
    pub fn stored(&self) -> BTreeMap<ViewId, StoredOrchestrator> {
        self.entries
            .iter()
            .map(|(&view, entry)| (view, entry.as_stored()))
            .collect()
    }
}

fn is_early_wake_event(kind: Kind) -> bool {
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

fn update_phase(
    entry: &mut Tracked,
    status: Option<&AgentStatus>,
    now: SystemTime,
    grace: Duration,
) {
    match status {
        Some(AgentStatus::Working) => {
            entry.phase = PassPhase::Working;
        }
        status if status_ready(status) => match entry.phase {
            PassPhase::Working => {
                entry.phase = PassPhase::Ready;
            }
            PassPhase::Dispatched { sent_at } => {
                if now.duration_since(sent_at).unwrap_or_default() >= grace {
                    entry.phase = PassPhase::Ready;
                }
            }
            PassPhase::Ready => {}
        },
        _ => {}
    }
}

fn interval_elapsed(last_pass: Option<SystemTime>, now: SystemTime, interval: Duration) -> bool {
    match last_pass {
        None => true,
        Some(at) => now.duration_since(at).unwrap_or_default() >= interval,
    }
}

#[cfg(test)]
mod tests {
    use std::num::NonZeroU32;
    use std::time::UNIX_EPOCH;

    use lune_domain::mux::OwnMade;

    use super::*;

    struct FakeClock {
        now: SystemTime,
    }

    impl FakeClock {
        fn new(secs: u64) -> FakeClock {
            FakeClock {
                now: UNIX_EPOCH + Duration::from_secs(secs),
            }
        }

        fn advance(&mut self, secs: u64) {
            self.now += Duration::from_secs(secs);
        }

        fn now(&self) -> SystemTime {
            self.now
        }
    }

    struct FakeAgent {
        view: ViewId,
        role: Role,
        project: String,
        key: TerminalKey,
        status: AgentStatus,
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
                received: Vec::new(),
            }
        }

        fn observed(&self) -> Observed {
            Observed {
                view: self.view,
                role: self.role,
                project: self.project.clone(),
                key: Some(self.key),
                harness: Some(Harness::ClaudeCode),
                status: Some(self.status.clone()),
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

    fn tick(pacer: &mut Pacer, clock: &FakeClock, interval_secs: u64, agents: &mut [FakeAgent]) {
        let obs: Vec<Observed> = agents.iter().map(FakeAgent::observed).collect();
        let due = pacer.step(clock.now(), Duration::from_secs(interval_secs), &obs, true);
        for pass in due {
            let agent = agents.iter_mut().find(|a| a.view == pass.view).unwrap();
            agent.receive(clock.now(), pass.kind);
            pacer.delivered(pass.view, pass.kind, clock.now(), true);
        }
    }

    #[test]
    fn sends_initial_brief_then_passes_on_interval_only_after_turn_ends() {
        let mut clock = FakeClock::new(1_000);
        let mut pacer = Pacer::new(BTreeMap::new());
        let mut agent = FakeAgent::new(1, Role::ProjectOrchestrator, "lune");

        tick(&mut pacer, &clock, 600, std::slice::from_mut(&mut agent));
        assert_eq!(agent.received, [(clock.now(), PassKind::InitialBrief)]);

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
        assert_eq!(agent.received[1], (clock.now(), PassKind::Pass));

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
        assert_eq!(agent.received[2], (clock.now(), PassKind::Pass));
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
        assert!(pacer.stop(agent.view));
        assert!(!pacer.stop(agent.view));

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
            false,
        );
        tick(&mut pacer, &clock, 600, std::slice::from_mut(&mut agent));
        assert_eq!(agent.received.len(), 2);
        assert_eq!(agent.received[1].1, PassKind::Pass);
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
}

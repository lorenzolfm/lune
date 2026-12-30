pub mod config;
pub mod store;

use std::collections::{BTreeMap, BTreeSet};
use std::time::{Duration, Instant, SystemTime};

use lune_domain::agent::Harness;
use lune_domain::mux::TerminalKey;
use lune_domain::projects::{TerminalViewId, VIEWS_MAX};

use crate::process::AgentPid;
use crate::statuses::{ActiveStatus, Subagent, SubagentPhase};
use crate::transcripts::SessionId;

pub use config::{SleepAfter, SleepConfig};
pub use store::{Asleep, SleepStore};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum SleepBlocker {
    HostTerminal,
    FlowOwned,
    Orchestrator,
    NotResumable,
    NotForeground,
    SiblingAgentActive,
    SubagentsActive,
}

#[derive(Clone, Debug)]
pub struct Observation {
    pub terminal: TerminalViewId,
    pub key: TerminalKey,
    pub harness: Harness,
    pub agent_pid: AgentPid,
    pub status: Option<ActiveStatus>,
    pub blocker: Option<SleepBlocker>,
    pub has_saved_session: bool,
    pub in_view: bool,
    pub last_input_at: Option<SystemTime>,
}

#[must_use]
pub fn is_subagent_active(subagent: &Subagent) -> bool {
    matches!(
        subagent.phase,
        SubagentPhase::Working { .. }
            | SubagentPhase::Blocked { .. }
            | SubagentPhase::Shell
            | SubagentPhase::Other(_)
    )
}

#[must_use]
pub fn is_resting_after_turn(
    status: Option<&ActiveStatus>,
    saw_working: bool,
    has_saved_session: bool,
) -> bool {
    match status {
        Some(ActiveStatus::Done { .. }) => true,
        Some(ActiveStatus::Idle | ActiveStatus::Stopped) => saw_working || has_saved_session,
        Some(
            ActiveStatus::Working
            | ActiveStatus::Blocked { .. }
            | ActiveStatus::Error { .. }
            | ActiveStatus::Shell
            | ActiveStatus::Other(_),
        )
        | None => false,
    }
}

pub fn can_sleep_manually(observation: &Observation, saw_working: bool) -> Result<(), String> {
    match observation.blocker {
        Some(SleepBlocker::HostTerminal) => {
            return Err("cannot put lune's own terminal to sleep".to_owned());
        }
        Some(SleepBlocker::FlowOwned) => {
            return Err("cannot put a flow's active step to sleep".to_owned());
        }
        Some(SleepBlocker::Orchestrator) => {
            return Err("cannot put an active orchestrator to sleep".to_owned());
        }
        Some(SleepBlocker::NotResumable) => {
            return Err(format!(
                "{} cannot resume this session",
                observation.harness.program()
            ));
        }
        Some(SleepBlocker::NotForeground) => {
            return Err("agent is not in the foreground".to_owned());
        }
        Some(SleepBlocker::SiblingAgentActive) => {
            return Err("another agent in this terminal is active".to_owned());
        }
        Some(SleepBlocker::SubagentsActive) => {
            return Err("agent has active subagents".to_owned());
        }
        None => {}
    }
    match observation.status.as_ref() {
        Some(ActiveStatus::Done { .. }) => Ok(()),
        Some(ActiveStatus::Idle | ActiveStatus::Stopped) => {
            if saw_working || observation.has_saved_session {
                Ok(())
            } else {
                Err("agent has no saved session to resume yet".to_owned())
            }
        }
        Some(ActiveStatus::Working) => Err("agent is still working".to_owned()),
        Some(ActiveStatus::Blocked { .. }) => Err("agent is waiting on you".to_owned()),
        Some(ActiveStatus::Shell) => Err("agent is running a shell command".to_owned()),
        Some(ActiveStatus::Error { .. }) => Err("agent ended with an error".to_owned()),
        Some(ActiveStatus::Other(_)) | None => Err("agent status is unknown".to_owned()),
    }
}

pub const NEGATIVE_SESSION_COOLDOWN: Duration = Duration::from_secs(30);

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SessionLookup {
    pub key: TerminalKey,
    pub agent_pid: AgentPid,
    pub session_id: SessionId,
    pub projects_modified_at: Option<SystemTime>,
}

#[derive(Clone)]
struct MissedLookup {
    lookup: SessionLookup,
    missed_at: Instant,
}

#[derive(Clone)]
struct Tracked {
    key: TerminalKey,
    agent_pid: AgentPid,
    saw_working: bool,
    saved_session: bool,
    last_input_at: Option<SystemTime>,
    eligible_since: Option<Instant>,
}

fn missed_lately_in(
    missed_lookups: &BTreeMap<TerminalViewId, MissedLookup>,
    terminal: TerminalViewId,
    lookup: &SessionLookup,
    now: Instant,
) -> bool {
    missed_lookups.get(&terminal).is_some_and(|missed| {
        missed.lookup == *lookup
            && now.saturating_duration_since(missed.missed_at) < NEGATIVE_SESSION_COOLDOWN
    })
}

fn saw_working_in(
    tracked: &BTreeMap<TerminalViewId, Tracked>,
    terminal: TerminalViewId,
    key: TerminalKey,
    pid: AgentPid,
) -> bool {
    tracked
        .get(&terminal)
        .is_some_and(|entry| entry.key == key && entry.agent_pid == pid && entry.saw_working)
}

fn has_saved_session_in(
    tracked: &BTreeMap<TerminalViewId, Tracked>,
    terminal: TerminalViewId,
    key: TerminalKey,
    pid: AgentPid,
) -> bool {
    tracked
        .get(&terminal)
        .is_some_and(|entry| entry.key == key && entry.agent_pid == pid && entry.saved_session)
}

#[derive(Clone, Default)]
pub struct IdleProbeSnapshot {
    tracked: BTreeMap<TerminalViewId, Tracked>,
    missed_lookups: BTreeMap<TerminalViewId, MissedLookup>,
}

impl IdleProbeSnapshot {
    #[must_use]
    pub fn missed_lately(
        &self,
        terminal: TerminalViewId,
        lookup: &SessionLookup,
        now: Instant,
    ) -> bool {
        missed_lately_in(&self.missed_lookups, terminal, lookup, now)
    }

    #[must_use]
    pub fn saw_working(&self, terminal: TerminalViewId, key: TerminalKey, pid: AgentPid) -> bool {
        saw_working_in(&self.tracked, terminal, key, pid)
    }

    #[must_use]
    pub fn has_saved_session(
        &self,
        terminal: TerminalViewId,
        key: TerminalKey,
        pid: AgentPid,
    ) -> bool {
        has_saved_session_in(&self.tracked, terminal, key, pid)
    }
}

#[derive(Default)]
pub struct IdleTracker {
    tracked: BTreeMap<TerminalViewId, Tracked>,
    missed_lookups: BTreeMap<TerminalViewId, MissedLookup>,
}

impl IdleTracker {
    #[must_use]
    pub fn probe_snapshot(&self) -> IdleProbeSnapshot {
        assert!(self.tracked.len() <= VIEWS_MAX);
        assert!(self.missed_lookups.len() <= VIEWS_MAX);
        IdleProbeSnapshot {
            tracked: self.tracked.clone(),
            missed_lookups: self.missed_lookups.clone(),
        }
    }

    pub fn remove(&mut self, terminal: TerminalViewId) {
        self.tracked.remove(&terminal);
        self.missed_lookups.remove(&terminal);
    }

    pub fn retain(&mut self, mut is_known: impl FnMut(TerminalViewId) -> bool) {
        self.tracked.retain(|&terminal, _| is_known(terminal));
        self.missed_lookups
            .retain(|&terminal, _| is_known(terminal));
    }

    #[must_use]
    pub fn missed_lately(
        &self,
        terminal: TerminalViewId,
        lookup: &SessionLookup,
        now: Instant,
    ) -> bool {
        missed_lately_in(&self.missed_lookups, terminal, lookup, now)
    }

    pub fn missed(&mut self, terminal: TerminalViewId, lookup: SessionLookup, now: Instant) {
        self.missed_lookups.insert(
            terminal,
            MissedLookup {
                lookup,
                missed_at: now,
            },
        );
        assert!(self.missed_lookups.len() <= VIEWS_MAX);
    }

    #[must_use]
    pub fn saw_working(&self, terminal: TerminalViewId, key: TerminalKey, pid: AgentPid) -> bool {
        saw_working_in(&self.tracked, terminal, key, pid)
    }

    #[must_use]
    pub fn has_saved_session(
        &self,
        terminal: TerminalViewId,
        key: TerminalKey,
        pid: AgentPid,
    ) -> bool {
        has_saved_session_in(&self.tracked, terminal, key, pid)
    }

    pub fn check<'a>(
        &mut self,
        config: &SleepConfig,
        observations: &'a [Observation],
        now: Instant,
    ) -> Vec<&'a Observation> {
        let empty = BTreeMap::new();
        self.check_probed(config, observations, &empty, now)
    }

    pub fn check_probed<'a>(
        &mut self,
        config: &SleepConfig,
        observations: &'a [Observation],
        unprobed: &BTreeMap<TerminalViewId, TerminalKey>,
        now: Instant,
    ) -> Vec<&'a Observation> {
        assert!(observations.len() <= VIEWS_MAX);
        assert!(unprobed.len() <= VIEWS_MAX);
        let seen: BTreeSet<TerminalViewId> = observations
            .iter()
            .map(|observation| observation.terminal)
            .collect();
        assert_eq!(seen.len(), observations.len());
        assert!(seen.len() + unprobed.len() <= VIEWS_MAX);
        self.tracked.retain(|terminal, entry| {
            if seen.contains(terminal) {
                return true;
            }
            if unprobed.get(terminal) == Some(&entry.key) {
                entry.eligible_since = None;
                return true;
            }
            false
        });
        self.missed_lookups.retain(|terminal, missed| {
            seen.contains(terminal) || unprobed.get(terminal) == Some(&missed.lookup.key)
        });

        let enabled_after = config.enabled_after();
        let mut due = Vec::new();
        for observation in observations {
            let entry = self
                .tracked
                .entry(observation.terminal)
                .or_insert_with(|| Tracked {
                    key: observation.key,
                    agent_pid: observation.agent_pid,
                    saw_working: false,
                    saved_session: false,
                    last_input_at: observation.last_input_at,
                    eligible_since: None,
                });
            if entry.key != observation.key || entry.agent_pid != observation.agent_pid {
                *entry = Tracked {
                    key: observation.key,
                    agent_pid: observation.agent_pid,
                    saw_working: false,
                    saved_session: false,
                    last_input_at: observation.last_input_at,
                    eligible_since: None,
                };
            }
            if matches!(observation.status, Some(ActiveStatus::Working)) {
                entry.saw_working = true;
            }
            if observation.has_saved_session {
                entry.saved_session = true;
                self.missed_lookups.remove(&observation.terminal);
            }
            if observation.last_input_at != entry.last_input_at {
                entry.last_input_at = observation.last_input_at;
                entry.eligible_since = None;
            }
            let eligible = enabled_after.is_some()
                && !observation.in_view
                && observation.blocker.is_none()
                && is_resting_after_turn(
                    observation.status.as_ref(),
                    entry.saw_working,
                    entry.saved_session,
                );
            if let (true, Some(after)) = (eligible, enabled_after) {
                let since = *entry.eligible_since.get_or_insert(now);
                if now.saturating_duration_since(since) >= after.duration() {
                    due.push(observation);
                }
            } else {
                entry.eligible_since = None;
            }
        }
        assert!(self.tracked.len() <= VIEWS_MAX);
        assert!(self.missed_lookups.len() <= VIEWS_MAX);
        due
    }
}

#[cfg(test)]
mod tests {
    use std::num::NonZeroU32;
    use std::time::{Duration, UNIX_EPOCH};

    use lune_domain::mux::OwnMade;
    use lune_domain::projects::{Id, Projects};

    use super::*;
    use crate::statuses::BlockedReason;

    fn terminal_id(raw: u64) -> TerminalViewId {
        let projects = Projects::default();
        projects
            .fresh_terminal(&mut || Ok(Id::of(raw).unwrap()))
            .unwrap()
    }

    fn key(id: u32) -> TerminalKey {
        TerminalKey {
            id: NonZeroU32::new(id).unwrap(),
            made: OwnMade::from_nanos(0),
        }
    }

    fn obs(terminal: TerminalViewId, harness: Harness) -> Observation {
        Observation {
            terminal,
            key: key(1),
            harness,
            agent_pid: AgentPid::new(42).unwrap(),
            status: Some(ActiveStatus::Done { message: None }),
            blocker: None,
            has_saved_session: true,
            in_view: false,
            last_input_at: None,
        }
    }

    fn due_terminals(due: Vec<&Observation>) -> Vec<TerminalViewId> {
        due.into_iter().map(|obs| obs.terminal).collect()
    }

    #[test]
    fn sleeps_every_harness_once_all_conditions_hold_for_after() {
        let cfg = SleepConfig::Enabled {
            after: SleepAfter::from_secs(30 * 60).unwrap(),
        };
        let t0 = Instant::now();
        for (idx, harness) in Harness::ALL.into_iter().enumerate() {
            let mut tracker = IdleTracker::default();
            let tid = terminal_id(idx as u64 + 1);
            let sample = obs(tid, harness);
            assert!(
                tracker
                    .check(&cfg, std::slice::from_ref(&sample), t0)
                    .is_empty()
            );
            assert!(
                tracker
                    .check(
                        &cfg,
                        std::slice::from_ref(&sample),
                        t0 + Duration::from_secs(1799)
                    )
                    .is_empty()
            );
            assert_eq!(
                due_terminals(tracker.check(
                    &cfg,
                    std::slice::from_ref(&sample),
                    t0 + Duration::from_mins(30)
                )),
                vec![tid]
            );
        }
    }

    #[test]
    fn viewing_typing_working_blocked_error_subagent_flow_or_unresumable_resets_timer() {
        let cfg = SleepConfig::Enabled {
            after: SleepAfter::from_secs(60).unwrap(),
        };
        let tid = terminal_id(1);
        let base = obs(tid, Harness::ClaudeCode);
        let t0 = Instant::now();

        let cases: Vec<Observation> = vec![
            Observation {
                in_view: true,
                ..base.clone()
            },
            Observation {
                last_input_at: Some(UNIX_EPOCH + Duration::from_secs(10)),
                ..base.clone()
            },
            Observation {
                status: Some(ActiveStatus::Working),
                ..base.clone()
            },
            Observation {
                status: Some(ActiveStatus::Blocked {
                    reason: BlockedReason::Permission,
                    message: None,
                }),
                ..base.clone()
            },
            Observation {
                status: Some(ActiveStatus::Error { message: None }),
                ..base.clone()
            },
            Observation {
                status: Some(ActiveStatus::Shell),
                ..base.clone()
            },
            Observation {
                blocker: Some(SleepBlocker::SubagentsActive),
                ..base.clone()
            },
            Observation {
                blocker: Some(SleepBlocker::FlowOwned),
                ..base.clone()
            },
            Observation {
                blocker: Some(SleepBlocker::HostTerminal),
                ..base.clone()
            },
            Observation {
                blocker: Some(SleepBlocker::NotResumable),
                ..base.clone()
            },
            Observation {
                blocker: Some(SleepBlocker::NotForeground),
                ..base.clone()
            },
            Observation {
                blocker: Some(SleepBlocker::SiblingAgentActive),
                ..base.clone()
            },
        ];

        for interrupted in cases {
            let mut tracker = IdleTracker::default();
            assert!(
                tracker
                    .check(&cfg, std::slice::from_ref(&base), t0)
                    .is_empty()
            );
            assert!(
                tracker
                    .check(
                        &cfg,
                        std::slice::from_ref(&interrupted),
                        t0 + Duration::from_secs(50)
                    )
                    .is_empty()
            );
            assert!(
                tracker
                    .check(
                        &cfg,
                        std::slice::from_ref(&base),
                        t0 + Duration::from_secs(70)
                    )
                    .is_empty(),
                "timer must restart from when all conditions hold again"
            );
            assert_eq!(
                due_terminals(tracker.check(
                    &cfg,
                    std::slice::from_ref(&base),
                    t0 + Duration::from_secs(130)
                )),
                vec![tid]
            );
        }
    }

    #[test]
    fn brand_new_idle_agent_without_saved_session_or_turn_does_not_sleep() {
        let cfg = SleepConfig::Enabled {
            after: SleepAfter::from_secs(60).unwrap(),
        };
        let tid = terminal_id(1);
        let mut tracker = IdleTracker::default();
        let fresh = Observation {
            status: Some(ActiveStatus::Idle),
            has_saved_session: false,
            ..obs(tid, Harness::ClaudeCode)
        };
        let t0 = Instant::now();
        assert!(
            tracker
                .check(&cfg, std::slice::from_ref(&fresh), t0)
                .is_empty()
        );
        assert!(
            tracker
                .check(
                    &cfg,
                    std::slice::from_ref(&fresh),
                    t0 + Duration::from_mins(2)
                )
                .is_empty()
        );

        let working = Observation {
            status: Some(ActiveStatus::Working),
            ..fresh.clone()
        };
        assert!(
            tracker
                .check(
                    &cfg,
                    std::slice::from_ref(&working),
                    t0 + Duration::from_secs(130)
                )
                .is_empty()
        );
        assert!(
            tracker
                .check(
                    &cfg,
                    std::slice::from_ref(&fresh),
                    t0 + Duration::from_secs(140)
                )
                .is_empty()
        );
        assert_eq!(
            due_terminals(tracker.check(
                &cfg,
                std::slice::from_ref(&fresh),
                t0 + Duration::from_secs(200)
            )),
            vec![tid]
        );
    }

    #[test]
    fn disabled_config_never_sleeps() {
        let cfg = SleepConfig::Disabled;
        let tid = terminal_id(1);
        let mut tracker = IdleTracker::default();
        let sample = obs(tid, Harness::Codex);
        let t0 = Instant::now();
        assert!(
            tracker
                .check(&cfg, std::slice::from_ref(&sample), t0)
                .is_empty()
        );
        assert!(
            tracker
                .check(
                    &cfg,
                    std::slice::from_ref(&sample),
                    t0 + Duration::from_hours(1)
                )
                .is_empty()
        );
    }

    #[test]
    fn tracker_caches_saved_session_per_key_and_pid_until_replaced() {
        let cfg = SleepConfig::Enabled {
            after: SleepAfter::from_secs(60).unwrap(),
        };
        let tid = terminal_id(1);
        let mut tracker = IdleTracker::default();
        let t0 = Instant::now();
        let first = Observation {
            status: Some(ActiveStatus::Idle),
            has_saved_session: true,
            ..obs(tid, Harness::ClaudeCode)
        };
        assert!(
            tracker
                .check(&cfg, std::slice::from_ref(&first), t0)
                .is_empty()
        );
        assert!(tracker.has_saved_session(tid, first.key, first.agent_pid));

        let next_pid = Observation {
            agent_pid: AgentPid::new(99).unwrap(),
            has_saved_session: false,
            ..first.clone()
        };
        assert!(!tracker.has_saved_session(tid, next_pid.key, next_pid.agent_pid));
        assert!(
            tracker
                .check(
                    &cfg,
                    std::slice::from_ref(&next_pid),
                    t0 + Duration::from_mins(2)
                )
                .is_empty()
        );
        assert!(!tracker.has_saved_session(tid, next_pid.key, next_pid.agent_pid));
    }

    #[test]
    fn a_missed_lookup_is_not_repeated_until_it_cools_down_or_changes() {
        let tid = terminal_id(1);
        let lookup = SessionLookup {
            key: key(1),
            agent_pid: AgentPid::new(42).unwrap(),
            session_id: SessionId::parse("11111111-1111-1111-1111-111111111111").unwrap(),
            projects_modified_at: Some(UNIX_EPOCH + Duration::from_secs(100)),
        };
        let t0 = Instant::now();
        let soon = t0 + Duration::from_secs(2);
        let mut tracker = IdleTracker::default();
        assert!(!tracker.missed_lately(tid, &lookup, t0));
        tracker.missed(tid, lookup.clone(), t0);

        assert!(tracker.missed_lately(tid, &lookup, soon));
        let cooled = t0 + NEGATIVE_SESSION_COOLDOWN;
        assert!(tracker.missed_lately(
            tid,
            &lookup,
            cooled.checked_sub(Duration::from_millis(1)).unwrap()
        ));
        assert!(!tracker.missed_lately(tid, &lookup, cooled));

        let changed = [
            SessionLookup {
                key: key(2),
                ..lookup.clone()
            },
            SessionLookup {
                agent_pid: AgentPid::new(43).unwrap(),
                ..lookup.clone()
            },
            SessionLookup {
                session_id: SessionId::parse("22222222-2222-2222-2222-222222222222").unwrap(),
                ..lookup.clone()
            },
            SessionLookup {
                projects_modified_at: Some(UNIX_EPOCH + Duration::from_secs(101)),
                ..lookup.clone()
            },
        ];
        for other in &changed {
            assert!(!tracker.missed_lately(tid, other, soon), "{other:?}");
        }
        assert!(!tracker.missed_lately(terminal_id(2), &lookup, soon));
    }

    #[test]
    fn a_missed_lookup_outlives_the_check_that_first_sees_its_agent() {
        let cfg = SleepConfig::default();
        let tid = terminal_id(1);
        let t0 = Instant::now();
        let mut tracker = IdleTracker::default();
        let before = Observation {
            status: Some(ActiveStatus::Idle),
            has_saved_session: false,
            ..obs(tid, Harness::ClaudeCode)
        };
        let _ = tracker.check(&cfg, std::slice::from_ref(&before), t0);

        let replaced = Observation {
            agent_pid: AgentPid::new(before.agent_pid.get() + 1).unwrap(),
            ..before
        };
        let lookup = SessionLookup {
            key: replaced.key,
            agent_pid: replaced.agent_pid,
            session_id: SessionId::parse("11111111-1111-1111-1111-111111111111").unwrap(),
            projects_modified_at: None,
        };
        tracker.missed(tid, lookup.clone(), t0);
        let _ = tracker.check(&cfg, std::slice::from_ref(&replaced), t0);
        assert!(tracker.missed_lately(tid, &lookup, t0));

        let _ = tracker.check(&cfg, &[], t0);
        assert!(!tracker.missed_lately(tid, &lookup, t0));
    }

    #[test]
    fn check_probed_preserves_history_and_resets_eligibility_for_unprobed_terminals() {
        let cfg = SleepConfig::Enabled {
            after: SleepAfter::from_secs(60).unwrap(),
        };
        let t1 = terminal_id(1);
        let t2 = terminal_id(2);
        let t0 = Instant::now();
        let mut tracker = IdleTracker::default();

        let working1 = Observation {
            status: Some(ActiveStatus::Working),
            has_saved_session: false,
            ..obs(t1, Harness::ClaudeCode)
        };
        let idle1 = Observation {
            status: Some(ActiveStatus::Idle),
            has_saved_session: false,
            ..working1.clone()
        };
        let done2 = obs(t2, Harness::Codex);

        assert!(
            tracker
                .check(&cfg, &[working1.clone(), done2.clone()], t0)
                .is_empty()
        );
        assert!(
            tracker
                .check(
                    &cfg,
                    &[idle1.clone(), done2.clone()],
                    t0 + Duration::from_secs(10)
                )
                .is_empty()
        );
        assert!(tracker.saw_working(t1, idle1.key, idle1.agent_pid));

        let unprobed = BTreeMap::from([(t1, idle1.key)]);
        assert!(
            tracker
                .check_probed(&cfg, &[], &unprobed, t0 + Duration::from_secs(50))
                .is_empty()
        );
        assert!(tracker.saw_working(t1, idle1.key, idle1.agent_pid));
        assert!(!tracker.has_saved_session(t2, done2.key, done2.agent_pid));

        assert!(
            tracker
                .check(
                    &cfg,
                    std::slice::from_ref(&idle1),
                    t0 + Duration::from_secs(80)
                )
                .is_empty()
        );
        assert_eq!(
            due_terminals(tracker.check(
                &cfg,
                std::slice::from_ref(&idle1),
                t0 + Duration::from_secs(140)
            )),
            vec![t1]
        );
    }
}

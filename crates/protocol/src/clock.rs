use std::time::{Duration, SystemTime, UNIX_EPOCH};

use prost_types::Timestamp;

use crate::v1;

const NANOS_PER_SEC: i128 = 1_000_000_000;

pub const JITTER_DEADBAND: Duration = Duration::from_secs(2);

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct ClockOffset {
    nanos: i128,
}

impl ClockOffset {
    pub const ZERO: Self = Self { nanos: 0 };

    #[must_use]
    pub fn between(local_now: SystemTime, server_now: Timestamp) -> Option<Self> {
        let server = SystemTime::try_from(server_now).ok()?;
        let local_ts = Timestamp::from(local_now);
        let server_ts = Timestamp::from(server);
        let local_nanos = i128::from(local_ts.seconds) * NANOS_PER_SEC + i128::from(local_ts.nanos);
        let server_nanos =
            i128::from(server_ts.seconds) * NANOS_PER_SEC + i128::from(server_ts.nanos);
        Some(Self {
            nanos: local_nanos - server_nanos,
        })
    }

    #[must_use]
    pub const fn from_nanos(nanos: i128) -> Self {
        Self { nanos }
    }

    #[must_use]
    pub const fn as_nanos(self) -> i128 {
        self.nanos
    }

    #[must_use]
    pub const fn is_zero(self) -> bool {
        self.nanos == 0
    }

    #[must_use]
    pub fn rebase_system_time(self, at: SystemTime) -> SystemTime {
        if self.nanos == 0 {
            return at;
        }
        let magnitude = self.nanos.unsigned_abs();
        let secs = u64::try_from(magnitude / (NANOS_PER_SEC as u128)).unwrap_or(u64::MAX);
        let subsec_nanos = (magnitude % (NANOS_PER_SEC as u128)) as u32;
        let delta = Duration::new(secs, subsec_nanos);
        if self.nanos > 0 {
            at.checked_add(delta).unwrap_or(at)
        } else {
            at.checked_sub(delta).unwrap_or(UNIX_EPOCH)
        }
    }

    pub fn rebase_timestamp(self, ts: &mut Timestamp) {
        if self.nanos == 0 {
            return;
        }
        let Ok(at) = SystemTime::try_from(*ts) else {
            return;
        };
        *ts = Timestamp::from(self.rebase_system_time(at));
    }

    pub fn rebase_opt_timestamp(self, ts: &mut Option<Timestamp>) {
        if let Some(ts) = ts.as_mut() {
            self.rebase_timestamp(ts);
        }
    }

    #[must_use]
    pub fn rebase_unix_secs(self, secs: u64) -> u64 {
        if self.nanos == 0 {
            return secs;
        }
        let Some(at) = UNIX_EPOCH.checked_add(Duration::from_secs(secs)) else {
            return secs;
        };
        self.rebase_system_time(at)
            .duration_since(UNIX_EPOCH)
            .map_or(0, |since| since.as_secs())
    }

    pub fn rebase_remote_host(self, host: &mut v1::remote::Host) {
        if self.is_zero() {
            return;
        }
        for agent in &mut host.agents {
            self.rebase_opt_timestamp(&mut agent.status_since);
            self.rebase_opt_timestamp(&mut agent.started_at);
            for subagent in &mut agent.subagents {
                self.rebase_opt_timestamp(&mut subagent.status_since);
            }
            if let Some(usage) = agent
                .telemetry
                .as_mut()
                .and_then(|telemetry| telemetry.usage.as_mut())
            {
                for window in &mut usage.windows {
                    self.rebase_opt_timestamp(&mut window.resets_at);
                }
            }
        }
        if let Some(v1::projects::Held::Kept(kept)) = host
            .projects
            .as_mut()
            .and_then(|projects| projects.held.as_mut())
        {
            for project in &mut kept.projects {
                let Some(holds) = project.holds.as_mut() else {
                    continue;
                };
                let worktrees = match holds {
                    v1::project::Holds::Folder(own)
                    | v1::project::Holds::Scratch(own)
                    | v1::project::Holds::Visit(own) => std::slice::from_mut(own),
                    v1::project::Holds::Clone(clone) => clone.worktrees.as_mut_slice(),
                };
                for worktree in worktrees {
                    self.rebase_worktree(worktree);
                }
            }
        }
        for need in &mut host.needs {
            self.rebase_opt_timestamp(&mut need.since);
        }
        for automation in &mut host.automations {
            self.rebase_opt_timestamp(&mut automation.next_run_at);
            self.rebase_opt_timestamp(&mut automation.last_run_at);
        }
    }

    fn rebase_worktree(self, worktree: &mut v1::Worktree) {
        self.rebase_opt_timestamp(&mut worktree.used_at);
        if let Some(flow) = worktree.flow.as_mut() {
            if let Some(since_secs) = flow.since_secs.as_mut() {
                *since_secs = self.rebase_unix_secs(*since_secs);
            }
            if let Some(v1::flow_summary::Status::Paused(paused)) = flow.status.as_mut()
                && let Some(resets) = paused.limit_resets_at_secs.as_mut()
            {
                *resets = self.rebase_unix_secs(*resets);
            }
        }
        for terminal in &mut worktree.terminals {
            #[expect(
                deprecated,
                reason = "rebase legacy shell field if present before or without canonicalization"
            )]
            if let Some(shell) = terminal.shell.as_mut() {
                self.rebase_shell(shell);
            }
            match terminal.state.as_mut() {
                Some(v1::terminal::State::Running(running)) => {
                    if let Some(shell) = running.shell.as_mut() {
                        self.rebase_shell(shell);
                    }
                }
                Some(v1::terminal::State::Sleeping(sleeping)) => {
                    self.rebase_opt_timestamp(&mut sleeping.since);
                }
                Some(
                    v1::terminal::State::Ended(_)
                    | v1::terminal::State::Unlisted(_)
                    | v1::terminal::State::StateLost(())
                    | v1::terminal::State::StateLooking(()),
                )
                | None => {}
            }
            if let Some(orchestrator) = terminal.orchestrator.as_mut() {
                self.rebase_opt_timestamp(&mut orchestrator.last_pass);
                self.rebase_opt_timestamp(&mut orchestrator.end_noted_at);
            }
        }
    }

    fn rebase_shell(self, shell: &mut v1::Shell) {
        match shell.doing.as_mut() {
            Some(v1::shell::Doing::Going(going)) => {
                self.rebase_opt_timestamp(&mut going.since);
            }
            Some(v1::shell::Doing::Ended(ended)) => {
                self.rebase_opt_timestamp(&mut ended.at);
            }
            Some(v1::shell::Doing::Stopped(stopped)) => {
                self.rebase_opt_timestamp(&mut stopped.at);
            }
            Some(v1::shell::Doing::Ready(())) | None => {}
        }
    }
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct ClockSkew {
    offset: Option<ClockOffset>,
}

impl ClockSkew {
    #[must_use]
    pub const fn new() -> Self {
        Self { offset: None }
    }

    #[must_use]
    pub const fn current(&self) -> ClockOffset {
        match self.offset {
            Some(offset) => offset,
            None => ClockOffset::ZERO,
        }
    }

    pub fn observe(&mut self, local_now: SystemTime, server_now: Option<Timestamp>) -> ClockOffset {
        let Some(server_now) = server_now else {
            self.offset = None;
            return ClockOffset::ZERO;
        };
        let Some(sample) = ClockOffset::between(local_now, server_now) else {
            return self.current();
        };
        let deadband = i128::try_from(JITTER_DEADBAND.as_nanos()).unwrap_or(i128::MAX);
        match self.offset {
            Some(kept) if (sample.nanos - kept.nanos).abs() <= deadband => kept,
            _ => {
                self.offset = Some(sample);
                sample
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn at(secs: u64) -> SystemTime {
        UNIX_EPOCH + Duration::from_secs(secs)
    }

    #[test]
    fn clock_offset_rebases_leading_and_lagging_remote_timestamps() {
        let local_now = at(10_000);
        let leading_server = Timestamp::from(local_now + Duration::from_mins(5));
        let leading = ClockOffset::between(local_now, leading_server).unwrap();
        let event_leading = local_now + Duration::from_mins(5) - Duration::from_secs(12);
        assert_eq!(
            leading.rebase_system_time(event_leading),
            local_now - Duration::from_secs(12)
        );

        let lagging_server = Timestamp::from(local_now - Duration::from_mins(5));
        let lagging = ClockOffset::between(local_now, lagging_server).unwrap();
        let event_lagging = local_now - Duration::from_mins(5) - Duration::from_secs(12);
        assert_eq!(
            lagging.rebase_system_time(event_lagging),
            local_now - Duration::from_secs(12)
        );
    }

    #[test]
    fn clock_skew_defaults_to_zero_without_server_now_and_absorbs_small_jitter() {
        let mut skew = ClockSkew::new();
        let local_now = at(10_000);
        assert_eq!(skew.observe(local_now, None), ClockOffset::ZERO);

        let first = skew.observe(
            local_now,
            Some(Timestamp::from(local_now + Duration::from_mins(5))),
        );
        assert_eq!(first.as_nanos(), -300 * NANOS_PER_SEC);

        let jittered = skew.observe(
            local_now + Duration::from_secs(1),
            Some(Timestamp::from(
                local_now + Duration::from_secs(1) + Duration::from_mins(5)
                    - Duration::from_millis(250),
            )),
        );
        assert_eq!(jittered, first);

        let stepped = skew.observe(
            local_now + Duration::from_secs(2),
            Some(Timestamp::from(
                local_now + Duration::from_secs(2) - Duration::from_mins(5),
            )),
        );
        assert_eq!(stepped.as_nanos(), 300 * NANOS_PER_SEC);

        assert_eq!(
            skew.observe(local_now + Duration::from_secs(3), None),
            ClockOffset::ZERO
        );
    }

    #[test]
    fn rebase_remote_host_shifts_all_nested_timestamps() {
        let local_now = at(10_000);
        let server_now = local_now + Duration::from_mins(5);
        let offset = ClockOffset::between(local_now, Timestamp::from(server_now)).unwrap();
        let stamp = |ago: u64| Timestamp::from(server_now - Duration::from_secs(ago));
        let expected = |ago: u64| Timestamp::from(local_now - Duration::from_secs(ago));

        let mut host = v1::remote::Host {
            agents: vec![v1::Agent {
                status_since: Some(stamp(10)),
                started_at: Some(stamp(60)),
                subagents: vec![v1::Subagent {
                    status_since: Some(stamp(5)),
                    ..v1::Subagent::default()
                }],
                telemetry: Some(v1::AgentTelemetry {
                    usage: Some(v1::AgentUsage {
                        windows: vec![v1::UsageWindow {
                            label: "5h".to_owned(),
                            used_permille: 500,
                            resets_at: Some(Timestamp::from(server_now + Duration::from_secs(300))),
                        }],
                        session_cost_micro_usd: None,
                    }),
                    ..v1::AgentTelemetry::default()
                }),
                ..v1::Agent::default()
            }],
            projects: Some(v1::Projects {
                held: Some(v1::projects::Held::Kept(v1::projects::Kept {
                    projects: vec![v1::Project {
                        holds: Some(v1::project::Holds::Folder(v1::Worktree {
                            used_at: Some(stamp(20)),
                            flow: Some(v1::FlowSummary {
                                since_secs: Some(10_280),
                                status: Some(v1::flow_summary::Status::Paused(
                                    v1::FlowPausedStatus {
                                        limit_resets_at_secs: Some(10_600),
                                        ..v1::FlowPausedStatus::default()
                                    },
                                )),
                                ..v1::FlowSummary::default()
                            }),
                            terminals: vec![
                                v1::Terminal {
                                    state: Some(v1::terminal::State::Running(
                                        v1::terminal::Running {
                                            shell: Some(v1::Shell {
                                                doing: Some(v1::shell::Doing::Ended(
                                                    v1::shell::Ended {
                                                        at: Some(stamp(15)),
                                                        ..v1::shell::Ended::default()
                                                    },
                                                )),
                                            }),
                                            ..v1::terminal::Running::default()
                                        },
                                    )),
                                    orchestrator: Some(v1::OrchestratorStatus {
                                        pacing: true,
                                        last_pass: Some(stamp(30)),
                                        state: v1::OrchestratorState::Ended.into(),
                                        end_noted_at: Some(stamp(3)),
                                    }),
                                    ..v1::Terminal::default()
                                },
                                v1::Terminal {
                                    state: Some(v1::terminal::State::Sleeping(
                                        v1::terminal::Sleeping {
                                            since: Some(stamp(40)),
                                            ..v1::terminal::Sleeping::default()
                                        },
                                    )),
                                    ..v1::Terminal::default()
                                },
                            ],
                            ..v1::Worktree::default()
                        })),
                        ..v1::Project::default()
                    }],
                    version: None,
                })),
            }),
            needs: vec![v1::Need {
                since: Some(stamp(25)),
                ..v1::Need::default()
            }],
            automations: vec![v1::AutomationSummary {
                next_run_at: Some(Timestamp::from(server_now + Duration::from_secs(120))),
                last_run_at: Some(stamp(90)),
                ..v1::AutomationSummary::default()
            }],
            ..v1::remote::Host::default()
        };

        offset.rebase_remote_host(&mut host);

        assert_eq!(host.agents[0].status_since, Some(expected(10)));
        assert_eq!(host.agents[0].started_at, Some(expected(60)));
        assert_eq!(host.agents[0].subagents[0].status_since, Some(expected(5)));
        assert_eq!(
            host.agents[0]
                .telemetry
                .as_ref()
                .unwrap()
                .usage
                .as_ref()
                .unwrap()
                .windows[0]
                .resets_at,
            Some(Timestamp::from(local_now + Duration::from_secs(300)))
        );
        let Some(v1::projects::Held::Kept(kept)) = host.projects.as_ref().unwrap().held.as_ref()
        else {
            panic!("kept projects");
        };
        let Some(v1::project::Holds::Folder(worktree)) = kept.projects[0].holds.as_ref() else {
            panic!("folder worktree");
        };
        assert_eq!(worktree.used_at, Some(expected(20)));
        let flow = worktree.flow.as_ref().unwrap();
        assert_eq!(flow.since_secs, Some(9_980));
        let Some(v1::flow_summary::Status::Paused(paused)) = flow.status.as_ref() else {
            panic!("paused flow");
        };
        assert_eq!(paused.limit_resets_at_secs, Some(10_300));
        let Some(v1::terminal::State::Running(running)) = worktree.terminals[0].state.as_ref()
        else {
            panic!("running terminal");
        };
        let Some(v1::shell::Doing::Ended(ended)) = running.shell.as_ref().unwrap().doing.as_ref()
        else {
            panic!("ended shell");
        };
        assert_eq!(ended.at, Some(expected(15)));
        let orch = worktree.terminals[0].orchestrator.as_ref().unwrap();
        assert_eq!(orch.last_pass, Some(expected(30)));
        assert_eq!(orch.end_noted_at, Some(expected(3)));
        let Some(v1::terminal::State::Sleeping(sleeping)) = worktree.terminals[1].state.as_ref()
        else {
            panic!("sleeping terminal");
        };
        assert_eq!(sleeping.since, Some(expected(40)));
        assert_eq!(host.needs[0].since, Some(expected(25)));
        assert_eq!(
            host.automations[0].next_run_at,
            Some(Timestamp::from(local_now + Duration::from_secs(120)))
        );
        assert_eq!(host.automations[0].last_run_at, Some(expected(90)));
    }
}

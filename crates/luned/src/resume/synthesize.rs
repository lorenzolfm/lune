use std::collections::{BTreeMap, BTreeSet, HashMap};
use std::time::{Duration, Instant, SystemTime};

use lune_domain::agent::Harness;
use lune_domain::mux::TerminalKey;
use lune_domain::projects::{TerminalViewId, VIEWS_MAX};
use lune_protocol::program_resume::{
    ProcStart, ProcessArgv, ProcessExe, ProcessName, ProcessPid, ProcessPlacement, ReportedAt,
    ResumeArgv, ResumeCwd, ResumeCwdSource, ResumeRecord,
};

use super::config::{BuiltinRule, ConfigState};
use super::store::OwnedResumeRecord;
use super::trust::{extract_kept_args, process_matches_program};
use crate::agent::Agent;
use crate::process::{self, AgentPid, ProcessMeta};

pub const EXIT_GRACE: Duration = Duration::from_secs(2);

pub struct LiveTerminal {
    pub terminal: TerminalViewId,
    pub key: TerminalKey,
    pub root_pid: u32,
    pub front_pid: Option<u32>,
    pub has_osc_7577: bool,
}

struct CachedAgent {
    proc_start: ProcStart,
    meta: ProcessMeta,
    placement: ProcessPlacement,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum SynthesizedResume<'a> {
    Live(&'a OwnedResumeRecord),
    Grace(&'a OwnedResumeRecord),
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum ActivePhase {
    Live,
    Grace { exited_at: Instant },
}

struct ActiveSynthesized {
    record: OwnedResumeRecord,
    phase: ActivePhase,
}

#[derive(Default)]
pub struct Synthesizer {
    cache: HashMap<AgentPid, CachedAgent>,
    active: BTreeMap<TerminalViewId, ActiveSynthesized>,
}

impl Synthesizer {
    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.active.is_empty()
    }

    #[must_use]
    pub fn get(&self, terminal: TerminalViewId) -> Option<&OwnedResumeRecord> {
        assert!(self.active.len() <= VIEWS_MAX);
        self.active.get(&terminal).map(|entry| &entry.record)
    }

    #[must_use]
    pub fn state(&self, terminal: TerminalViewId) -> Option<SynthesizedResume<'_>> {
        assert!(self.active.len() <= VIEWS_MAX);
        self.active.get(&terminal).map(|entry| match entry.phase {
            ActivePhase::Live => SynthesizedResume::Live(&entry.record),
            ActivePhase::Grace { .. } => SynthesizedResume::Grace(&entry.record),
        })
    }

    pub fn refresh(
        &mut self,
        terminals: &[LiveTerminal],
        agents: &[Agent],
        config: &ConfigState,
        now: Instant,
    ) {
        assert!(terminals.len() <= VIEWS_MAX);
        let mut live_pids = Vec::new();
        let mut seen_terminals = BTreeMap::new();
        let mut parent_cache = HashMap::new();

        for item in terminals {
            if item.has_osc_7577 {
                self.active.remove(&item.terminal);
                continue;
            }
            let mut candidates: Vec<&Agent> = agents
                .iter()
                .filter(|agent| {
                    synthesized_builtin(agent.harness).is_some()
                        && agent.session_id.is_some()
                        && agent.terminal.is_none_or(|key| key == item.key)
                        && (agent.pid.get() == item.root_pid
                            || is_in_terminal(agent.pid.get(), item.root_pid, &mut parent_cache))
                })
                .collect();
            candidates.sort_by_key(|agent| {
                let is_front = item.front_pid == Some(agent.pid.get());
                let is_sdk = agent
                    .entrypoint
                    .as_ref()
                    .is_some_and(|e| e.as_str().to_ascii_lowercase().starts_with("sdk-"));
                (!is_front, is_sdk, agent.pid.get())
            });
            let Some(&agent) = candidates.first() else {
                continue;
            };
            if let Some(record) = self.build_record(agent, item.root_pid, config) {
                live_pids.push(agent.pid);
                seen_terminals.insert(item.terminal, record);
            }
        }

        let refreshed: BTreeSet<TerminalViewId> = seen_terminals.keys().copied().collect();
        for (terminal, record) in seen_terminals {
            self.active.insert(
                terminal,
                ActiveSynthesized {
                    record,
                    phase: ActivePhase::Live,
                },
            );
        }

        let live_terminal_set: BTreeMap<TerminalViewId, bool> = terminals
            .iter()
            .map(|item| (item.terminal, item.has_osc_7577))
            .collect();
        self.active.retain(|terminal, entry| {
            let Some(&has_osc) = live_terminal_set.get(terminal) else {
                return false;
            };
            if has_osc {
                return false;
            }
            if refreshed.contains(terminal) {
                return true;
            }
            match entry.phase {
                ActivePhase::Live => {
                    entry.phase = ActivePhase::Grace { exited_at: now };
                    true
                }
                ActivePhase::Grace { exited_at } => {
                    now.saturating_duration_since(exited_at) < EXIT_GRACE
                }
            }
        });

        self.cache.retain(|pid, _| live_pids.contains(pid));
        assert!(self.active.len() <= VIEWS_MAX);
    }

    pub fn remove(&mut self, terminal: TerminalViewId) {
        self.active.remove(&terminal);
    }

    fn build_record(
        &mut self,
        agent: &Agent,
        root_pid: u32,
        config: &ConfigState,
    ) -> Option<OwnedResumeRecord> {
        let builtin = synthesized_builtin(agent.harness)?;
        let session_id = agent.session_id.as_ref()?.as_str();
        assert_ne!(session_id, "");
        let pid = ProcessPid::new(agent.pid.get())?;
        let proc_start = ProcStart::parse(process::start(pid.get())?.as_str().to_owned()).ok()?;
        let cached = self
            .cache
            .get(&agent.pid)
            .filter(|c| c.proc_start == proc_start);
        let (meta, placement) = if let Some(cached) = cached {
            (cached.meta.clone(), cached.placement)
        } else {
            let meta = process::meta(pid.get())?;
            if meta.uid != rustix::process::getuid().as_raw() {
                return None;
            }
            let placement = process::placement(pid.get(), root_pid);
            self.cache.insert(
                agent.pid,
                CachedAgent {
                    proc_start: proc_start.clone(),
                    meta: meta.clone(),
                    placement,
                },
            );
            (meta, placement)
        };
        let default_rule = builtin.rule();
        let active_rule = config
            .loaded()
            .and_then(|loaded| loaded.rules.get(builtin.name()));
        let rule_program = active_rule.map_or(&default_rule.program, |rule| &rule.program);
        if !process_matches_program(
            &meta.name,
            meta.exe.as_deref(),
            meta.argv.as_ref().map(ProcessArgv::words),
            rule_program,
            true,
        ) {
            return None;
        }
        let mut words = vec![
            rule_program.as_str().to_owned(),
            agent.harness.resumes().to_owned(),
            session_id.to_owned(),
        ];
        let rule_flags =
            active_rule.map_or(default_rule.flags.as_ref(), |rule| rule.flags.as_ref());
        if let Some(flags_spec) = rule_flags
            && let Some(launch_argv) = meta.argv.as_ref()
        {
            let kept = extract_kept_args(launch_argv.words(), rule_program, flags_spec).ok()?;
            words.extend(kept);
        }
        let argv = ResumeArgv::parse(words).ok()?;
        let cwd = ResumeCwd::parse(agent.cwd.as_str())
            .ok()
            .map(ResumeCwdSource::Explicit);
        let reported_at =
            ReportedAt::from_system_time(agent.started_at.unwrap_or_else(SystemTime::now)).ok()?;
        let process_name = ProcessName::from_os(&meta.name);
        let process_exe = meta.exe.and_then(|exe| ProcessExe::parse(exe).ok());
        OwnedResumeRecord::try_for_current_user(ResumeRecord::new(
            pid,
            proc_start,
            meta.uid,
            process_name,
            process_exe,
            meta.argv,
            placement,
            argv,
            cwd,
            reported_at,
        ))
    }
}

fn synthesized_builtin(harness: Harness) -> Option<BuiltinRule> {
    match harness {
        Harness::ClaudeCode => Some(BuiltinRule::Claude),
        Harness::Antigravity => Some(BuiltinRule::Agy),
        Harness::Codex => Some(BuiltinRule::Codex),
        Harness::Pi => None,
    }
}

fn parent_of<S: std::hash::BuildHasher>(
    pid: u32,
    cache: &mut HashMap<u32, Option<u32>, S>,
) -> Option<u32> {
    if let Some(&cached) = cache.get(&pid) {
        return cached;
    }
    let parent = process::parent(pid);
    cache.insert(pid, parent);
    parent
}

pub fn is_agent_in_foreground<S: std::hash::BuildHasher>(
    agent_pid: u32,
    root_pid: u32,
    front_pid: Option<u32>,
    parent_cache: &mut HashMap<u32, Option<u32>, S>,
) -> bool {
    let Some(front) = front_pid else {
        return false;
    };
    if front == agent_pid {
        return true;
    }
    if is_in_terminal(front, agent_pid, parent_cache) {
        return true;
    }
    front != root_pid && is_in_terminal(agent_pid, front, parent_cache)
}

pub fn agent_owns_foreground<S: std::hash::BuildHasher>(
    agent_pid: u32,
    root_pid: u32,
    front_pid: Option<u32>,
    parent_cache: &mut HashMap<u32, Option<u32>, S>,
) -> bool {
    if is_agent_in_foreground(agent_pid, root_pid, front_pid, parent_cache) {
        return true;
    }
    front_pid == Some(root_pid) && crate::process::pgid(agent_pid) == Some(root_pid)
}

pub fn terminal_agents<'a, S: std::hash::BuildHasher>(
    key: TerminalKey,
    root_pid: u32,
    agents: &'a [Agent],
    parent_cache: &mut HashMap<u32, Option<u32>, S>,
) -> Vec<&'a Agent> {
    assert!(agents.len() <= crate::statuses::AGENTS_MAX);
    agents
        .iter()
        .filter(|agent| {
            agent.terminal.is_none_or(|terminal| terminal == key)
                && (agent.pid.get() == root_pid
                    || is_in_terminal(agent.pid.get(), root_pid, parent_cache))
        })
        .collect()
}

pub fn primary_agent_in_terminal<'a, S: std::hash::BuildHasher>(
    key: TerminalKey,
    root_pid: u32,
    front_pid: Option<u32>,
    agents: &'a [Agent],
    parent_cache: &mut HashMap<u32, Option<u32>, S>,
) -> Option<&'a Agent> {
    let candidates = terminal_agents(key, root_pid, agents, parent_cache);
    candidates.into_iter().min_by_key(|agent| {
        let is_front = is_agent_in_foreground(agent.pid.get(), root_pid, front_pid, parent_cache);
        let is_sdk = agent
            .entrypoint
            .as_ref()
            .is_some_and(|e| e.as_str().to_ascii_lowercase().starts_with("sdk-"));
        (!is_front, is_sdk, agent.pid.get())
    })
}

fn is_in_terminal<S: std::hash::BuildHasher>(
    pid: u32,
    root_pid: u32,
    parent_cache: &mut HashMap<u32, Option<u32>, S>,
) -> bool {
    if pid == root_pid {
        return true;
    }
    let mut current = pid;
    let mut visited = vec![pid];
    for _ in 0..process::ANCESTOR_DEPTH_MAX {
        let Some(parent) = parent_of(current, parent_cache) else {
            return false;
        };
        if parent == root_pid {
            return true;
        }
        if parent <= 1 || visited.contains(&parent) {
            return false;
        }
        visited.push(parent);
        current = parent;
    }
    false
}

#[cfg(test)]
mod tests {
    use std::num::NonZeroU32;
    use std::path::Path;

    use lune_domain::mux::OwnMade;
    use lune_domain::projects::{Cwd, Id, Projects};
    use lune_protocol::said::Said;

    use super::super::config::parse_config_toml;
    use super::*;
    use crate::process::AgentId;
    use crate::statuses::Statuses;

    fn sample_record(pid: u32) -> OwnedResumeRecord {
        let uid = rustix::process::getuid().as_raw();
        OwnedResumeRecord::try_for_current_user(ResumeRecord::new(
            ProcessPid::new(pid).unwrap(),
            ProcStart::parse("12345".to_owned()).unwrap(),
            uid,
            ProcessName::parse("claude".to_owned()).unwrap(),
            None,
            None,
            ProcessPlacement::ShellHosted,
            ResumeArgv::parse(vec![
                "claude".to_owned(),
                "--resume".to_owned(),
                "abc".to_owned(),
            ])
            .unwrap(),
            None,
            ReportedAt::from_parts(100, 0).unwrap(),
        ))
        .unwrap()
    }

    #[test]
    fn state_distinguishes_live_from_grace_until_exit_grace_expires() {
        let projects = Projects::default();
        let terminal = projects
            .fresh_terminal(&mut || Ok(Id::of(1).unwrap()))
            .unwrap();
        let record = sample_record(42);
        let mut synth = Synthesizer::default();
        assert!(synth.is_empty());
        synth.active.insert(
            terminal,
            ActiveSynthesized {
                record: record.clone(),
                phase: ActivePhase::Live,
            },
        );
        assert!(!synth.is_empty());
        assert_eq!(
            synth.state(terminal),
            Some(SynthesizedResume::Live(&record))
        );
        assert_eq!(synth.get(terminal), Some(&record));

        let live_terminal = LiveTerminal {
            terminal,
            key: TerminalKey {
                id: NonZeroU32::new(1).unwrap(),
                made: OwnMade::from_nanos(0),
            },
            root_pid: 10,
            front_pid: Some(10),
            has_osc_7577: false,
        };
        let config = parse_config_toml("", None, Some(Path::new("/home/u")));
        let exited_at = Instant::now();
        synth.refresh(
            std::slice::from_ref(&live_terminal),
            &[],
            &config,
            exited_at,
        );
        assert_eq!(
            synth.state(terminal),
            Some(SynthesizedResume::Grace(&record)),
            "missing agent enters grace instead of staying live"
        );
        assert_eq!(synth.get(terminal), Some(&record));

        let still_in_grace = exited_at + EXIT_GRACE.saturating_sub(Duration::from_millis(1));
        synth.refresh(
            std::slice::from_ref(&live_terminal),
            &[],
            &config,
            still_in_grace,
        );
        assert_eq!(
            synth.state(terminal),
            Some(SynthesizedResume::Grace(&record))
        );

        let after_grace = exited_at + EXIT_GRACE;
        synth.refresh(
            std::slice::from_ref(&live_terminal),
            &[],
            &config,
            after_grace,
        );
        assert_eq!(synth.state(terminal), None);
        assert_eq!(synth.get(terminal), None);
        assert!(synth.is_empty());
    }

    #[test]
    fn failed_build_record_with_same_pid_transitions_to_grace_instead_of_staying_live() {
        let projects = Projects::default();
        let terminal = projects
            .fresh_terminal(&mut || Ok(Id::of(1).unwrap()))
            .unwrap();
        let my_pid = std::process::id();
        let record = sample_record(my_pid);
        let mut synth = Synthesizer::default();
        synth.active.insert(
            terminal,
            ActiveSynthesized {
                record: record.clone(),
                phase: ActivePhase::Live,
            },
        );
        let key = TerminalKey {
            id: NonZeroU32::new(1).unwrap(),
            made: OwnMade::from_nanos(0),
        };
        let live_terminal = LiveTerminal {
            terminal,
            key,
            root_pid: my_pid,
            front_pid: Some(my_pid),
            has_osc_7577: false,
        };
        let agent_pid = AgentPid::new(my_pid).unwrap();
        let identity = AgentId::new(agent_pid, process::start(my_pid).unwrap());
        let agent = Agent {
            pid: agent_pid,
            harness: Harness::ClaudeCode,
            session_id: Some(Said::new("015d3962-6f9e-45c3-92bc-c7cef5068215".to_owned()).unwrap()),
            cwd: Cwd::parse("/tmp").unwrap(),
            status: Statuses::default().decide(&identity),
            started_at: None,
            name: None,
            entrypoint: None,
            terminal: Some(key),
            transcript: None,
        };
        let config = parse_config_toml("", None, Some(Path::new("/home/u")));
        let now = Instant::now();
        synth.refresh(
            std::slice::from_ref(&live_terminal),
            std::slice::from_ref(&agent),
            &config,
            now,
        );
        assert_eq!(
            synth.state(terminal),
            Some(SynthesizedResume::Grace(&record)),
            "a candidate whose build_record fails must enter grace, not stay live"
        );
        synth.refresh(
            std::slice::from_ref(&live_terminal),
            std::slice::from_ref(&agent),
            &config,
            now + EXIT_GRACE,
        );
        assert_eq!(synth.state(terminal), None);
    }

    #[test]
    fn is_agent_in_foreground_distinguishes_wrappers_children_and_siblings() {
        let shell = 100;
        let wrapper = 200;
        let agent = 201;
        let child = 202;
        let vim = 300;
        let mut cache = HashMap::from([
            (shell, Some(1)),
            (wrapper, Some(shell)),
            (agent, Some(wrapper)),
            (child, Some(agent)),
            (vim, Some(shell)),
        ]);
        assert!(is_agent_in_foreground(
            agent,
            shell,
            Some(agent),
            &mut cache
        ));
        assert!(
            is_agent_in_foreground(agent, shell, Some(wrapper), &mut cache),
            "non-shell launcher process group leader counts as foreground for its child agent"
        );
        assert!(
            is_agent_in_foreground(agent, shell, Some(child), &mut cache),
            "child of the agent counts as foreground"
        );
        assert!(
            !is_agent_in_foreground(agent, shell, Some(shell), &mut cache),
            "shell root in foreground means the agent is suspended/backgrounded"
        );
        assert!(
            !is_agent_in_foreground(agent, shell, Some(vim), &mut cache),
            "sibling process (e.g. vim) in foreground must block sleep"
        );
        assert!(
            !is_agent_in_foreground(agent, shell, None, &mut cache),
            "unknown foreground fails safe"
        );
        assert!(
            is_agent_in_foreground(shell, shell, Some(shell), &mut cache),
            "direct root agent owns foreground when front == root == agent"
        );
    }
}

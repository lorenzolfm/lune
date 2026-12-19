use std::collections::{BTreeMap, BTreeSet, HashMap};
use std::time::{Duration, Instant, SystemTime};

use lune_domain::agent::Harness;
use lune_domain::mux::TerminalKey;
use lune_domain::projects::{Cwd, TerminalViewId, VIEWS_MAX};
use lune_protocol::program_resume::{
    ProcStart, ProcessArgv, ProcessExe, ProcessName, ProcessPid, ProcessPlacement, ReportedAt,
    ResumeArgv, ResumeCwd, ResumeCwdSource, ResumeRecord,
};
use lune_protocol::said::Said;

use super::config::{BuiltinRule, ConfigState};
use super::store::OwnedResumeRecord;
use super::trust::{extract_kept_args, process_matches_program};
use crate::agent::Agent;
use crate::process::{self, AgentPid, ProcessMeta};

pub const EXIT_GRACE: Duration = Duration::from_secs(2);

#[derive(Clone, Copy)]
pub struct LiveTerminal {
    pub terminal: TerminalViewId,
    pub key: TerminalKey,
    pub root_pid: u32,
    pub front_pid: Option<u32>,
    pub has_osc_7577: bool,
}

pub struct SweepIndex<'a> {
    live_terminals: Vec<LiveTerminal>,
    agents_by_terminal: HashMap<TerminalViewId, Vec<&'a Agent>>,
    parent_cache: HashMap<u32, Option<u32>>,
}

impl<'a> SweepIndex<'a> {
    #[must_use]
    pub fn build(live_terminals: Vec<LiveTerminal>, agents: &'a [Agent]) -> Self {
        Self::build_with_parent(live_terminals, agents, process::parent)
    }

    #[must_use]
    pub fn build_with_parent(
        live_terminals: Vec<LiveTerminal>,
        agents: &'a [Agent],
        mut parent_lookup: impl FnMut(u32) -> Option<u32>,
    ) -> Self {
        assert!(live_terminals.len() <= VIEWS_MAX);
        assert!(agents.len() <= crate::statuses::AGENTS_MAX);
        let mut parent_cache: HashMap<u32, Option<u32>> = HashMap::new();
        let mut agents_by_terminal: HashMap<TerminalViewId, Vec<&'a Agent>> = HashMap::new();
        if live_terminals.is_empty() || agents.is_empty() {
            return Self {
                live_terminals,
                agents_by_terminal,
                parent_cache,
            };
        }
        let mut by_root_pid: HashMap<u32, Vec<(TerminalViewId, TerminalKey)>> =
            HashMap::with_capacity(live_terminals.len());
        for item in &live_terminals {
            by_root_pid
                .entry(item.root_pid)
                .or_default()
                .push((item.terminal, item.key));
        }
        for agent in agents {
            let mut current = agent.pid.get();
            let mut matched_roots = 0usize;
            if let Some(terminals) = by_root_pid.get(&current) {
                matched_roots += 1;
                for &(terminal, key) in terminals {
                    if agent.terminal.is_none_or(|assigned| assigned == key) {
                        agents_by_terminal.entry(terminal).or_default().push(agent);
                    }
                }
            }
            if matched_roots == by_root_pid.len() {
                continue;
            }
            let mut visited = Vec::with_capacity(8);
            visited.push(current);
            for _ in 0..process::ANCESTOR_DEPTH_MAX {
                let parent = if let Some(&cached) = parent_cache.get(&current) {
                    cached
                } else {
                    let found = parent_lookup(current);
                    parent_cache.insert(current, found);
                    found
                };
                let Some(parent) = parent else {
                    break;
                };
                if visited.contains(&parent) {
                    break;
                }
                if let Some(terminals) = by_root_pid.get(&parent) {
                    matched_roots += 1;
                    for &(terminal, key) in terminals {
                        if agent.terminal.is_none_or(|assigned| assigned == key) {
                            agents_by_terminal.entry(terminal).or_default().push(agent);
                        }
                    }
                    if matched_roots == by_root_pid.len() {
                        break;
                    }
                }
                if parent <= 1 {
                    break;
                }
                visited.push(parent);
                current = parent;
            }
        }
        Self {
            live_terminals,
            agents_by_terminal,
            parent_cache,
        }
    }

    #[must_use]
    pub fn live_terminals(&self) -> &[LiveTerminal] {
        &self.live_terminals
    }

    #[must_use]
    pub fn agents_for(&self, terminal: TerminalViewId) -> &[&'a Agent] {
        self.agents_by_terminal
            .get(&terminal)
            .map_or(&[], Vec::as_slice)
    }

    pub fn agents_and_parent_cache(
        &mut self,
        terminal: TerminalViewId,
    ) -> (&[&'a Agent], &mut HashMap<u32, Option<u32>>) {
        let agents = self
            .agents_by_terminal
            .get(&terminal)
            .map_or(&[][..], Vec::as_slice);
        (agents, &mut self.parent_cache)
    }
}

#[derive(Clone, PartialEq, Eq)]
struct RecordKey {
    harness: Harness,
    proc_start: ProcStart,
    root_pid: u32,
    session_id: Said,
    cwd: Cwd,
    started_at: Option<SystemTime>,
    config_generation: u64,
}

impl RecordKey {
    fn matches(
        &self,
        agent: &Agent,
        proc_start: &ProcStart,
        root_pid: u32,
        session_id: &str,
        config_generation: u64,
    ) -> bool {
        self.harness == agent.harness
            && self.proc_start == *proc_start
            && self.root_pid == root_pid
            && self.session_id.as_str() == session_id
            && self.cwd == agent.cwd
            && self.started_at == agent.started_at
            && self.config_generation == config_generation
    }
}

struct CachedAgent {
    proc_start: ProcStart,
    root_pid: u32,
    meta: ProcessMeta,
    placement: ProcessPlacement,
    record_key: RecordKey,
    record: Option<OwnedResumeRecord>,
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
    #[cfg(test)]
    rebuilds: u64,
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
        let index = SweepIndex::build(terminals.to_vec(), agents);
        self.refresh_indexed(&index, config, 0, now);
    }

    pub fn refresh_indexed(
        &mut self,
        index: &SweepIndex<'_>,
        config: &ConfigState,
        config_generation: u64,
        now: Instant,
    ) {
        let terminals = index.live_terminals();
        assert!(terminals.len() <= VIEWS_MAX);
        let mut live_pids = Vec::new();
        let mut refreshed = BTreeSet::new();

        for item in terminals {
            if item.has_osc_7577 {
                self.active.remove(&item.terminal);
                continue;
            }
            let Some(&agent) = index
                .agents_for(item.terminal)
                .iter()
                .filter(|agent| {
                    synthesized_builtin(agent.harness).is_some() && agent.session_id.is_some()
                })
                .min_by_key(|agent| {
                    let is_front = item.front_pid == Some(agent.pid.get());
                    let is_sdk = agent
                        .entrypoint
                        .as_ref()
                        .is_some_and(|e| e.as_str().to_ascii_lowercase().starts_with("sdk-"));
                    (!is_front, is_sdk, agent.pid.get())
                })
            else {
                continue;
            };
            if self.ensure_record(agent, item.root_pid, config, config_generation) {
                let record = self
                    .cache
                    .get(&agent.pid)
                    .and_then(|cached| cached.record.as_ref())
                    .expect("ensure_record returned true only when cached record is Some");
                live_pids.push(agent.pid);
                refreshed.insert(item.terminal);
                match self.active.get_mut(&item.terminal) {
                    Some(entry) if entry.record == *record => {
                        entry.phase = ActivePhase::Live;
                    }
                    _ => {
                        self.active.insert(
                            item.terminal,
                            ActiveSynthesized {
                                record: record.clone(),
                                phase: ActivePhase::Live,
                            },
                        );
                    }
                }
            }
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

    fn ensure_record(
        &mut self,
        agent: &Agent,
        root_pid: u32,
        config: &ConfigState,
        config_generation: u64,
    ) -> bool {
        let Some(builtin) = synthesized_builtin(agent.harness) else {
            return false;
        };
        let Some(session_id) = agent.session_id.as_ref() else {
            return false;
        };
        assert_ne!(session_id.as_str(), "");
        let Some(pid) = ProcessPid::new(agent.pid.get()) else {
            return false;
        };
        let Some(proc_start) = process::start(pid.get())
            .and_then(|start| ProcStart::parse(start.as_str().to_owned()).ok())
        else {
            return false;
        };
        if let Some(cached) = self.cache.get_mut(&agent.pid)
            && cached.proc_start == proc_start
        {
            if cached.record_key.matches(
                agent,
                &proc_start,
                root_pid,
                session_id.as_str(),
                config_generation,
            ) {
                return cached.record.is_some();
            }
            if cached.root_pid != root_pid {
                cached.root_pid = root_pid;
                cached.placement = process::placement(pid.get(), root_pid);
            }
            #[cfg(test)]
            {
                self.rebuilds += 1;
            }
            cached.record = synthesize_record(
                agent,
                builtin,
                session_id.as_str(),
                pid,
                proc_start.clone(),
                &cached.meta,
                cached.placement,
                config,
            );
            cached.record_key = RecordKey {
                harness: agent.harness,
                proc_start,
                root_pid,
                session_id: session_id.clone(),
                cwd: agent.cwd.clone(),
                started_at: agent.started_at,
                config_generation,
            };
            return cached.record.is_some();
        }
        let Some(meta) = process::meta(pid.get()) else {
            return false;
        };
        if meta.uid != rustix::process::getuid().as_raw() {
            return false;
        }
        let placement = process::placement(pid.get(), root_pid);
        #[cfg(test)]
        {
            self.rebuilds += 1;
        }
        let record = synthesize_record(
            agent,
            builtin,
            session_id.as_str(),
            pid,
            proc_start.clone(),
            &meta,
            placement,
            config,
        );
        let has_record = record.is_some();
        self.cache.insert(
            agent.pid,
            CachedAgent {
                proc_start: proc_start.clone(),
                root_pid,
                meta,
                placement,
                record_key: RecordKey {
                    harness: agent.harness,
                    proc_start,
                    root_pid,
                    session_id: session_id.clone(),
                    cwd: agent.cwd.clone(),
                    started_at: agent.started_at,
                    config_generation,
                },
                record,
            },
        );
        has_record
    }
}

#[expect(
    clippy::too_many_arguments,
    reason = "record synthesis combines process identity, placement, agent metadata, and config"
)]
fn synthesize_record(
    agent: &Agent,
    builtin: BuiltinRule,
    session_id: &str,
    pid: ProcessPid,
    proc_start: ProcStart,
    meta: &ProcessMeta,
    placement: ProcessPlacement,
    config: &ConfigState,
) -> Option<OwnedResumeRecord> {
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
    let rule_flags = active_rule.map_or(default_rule.flags.as_ref(), |rule| rule.flags.as_ref());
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
    let process_exe = meta
        .exe
        .as_ref()
        .and_then(|exe| ProcessExe::parse(exe.clone()).ok());
    OwnedResumeRecord::try_for_current_user(ResumeRecord::new(
        pid,
        proc_start,
        meta.uid,
        process_name,
        process_exe,
        meta.argv.clone(),
        placement,
        argv,
        cwd,
        reported_at,
    ))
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

pub fn primary_agent_among<'a, S: std::hash::BuildHasher>(
    root_pid: u32,
    front_pid: Option<u32>,
    candidates: &[&'a Agent],
    parent_cache: &mut HashMap<u32, Option<u32>, S>,
) -> Option<&'a Agent> {
    candidates.iter().copied().min_by_key(|agent| {
        let is_front = is_agent_in_foreground(agent.pid.get(), root_pid, front_pid, parent_cache);
        let is_sdk = agent
            .entrypoint
            .as_ref()
            .is_some_and(|e| e.as_str().to_ascii_lowercase().starts_with("sdk-"));
        (!is_front, is_sdk, agent.pid.get())
    })
}

pub fn primary_agent_in_terminal<'a, S: std::hash::BuildHasher>(
    key: TerminalKey,
    root_pid: u32,
    front_pid: Option<u32>,
    agents: &'a [Agent],
    parent_cache: &mut HashMap<u32, Option<u32>, S>,
) -> Option<&'a Agent> {
    let candidates = terminal_agents(key, root_pid, agents, parent_cache);
    primary_agent_among(root_pid, front_pid, &candidates, parent_cache)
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

    #[test]
    fn cached_record_reuses_unchanged_and_invalidates_on_key_changes() {
        let projects = Projects::default();
        let terminal = projects
            .fresh_terminal(&mut || Ok(Id::of(1).unwrap()))
            .unwrap();
        let my_pid = std::process::id();
        let meta = process::meta(my_pid).unwrap();
        let program = meta
            .exe
            .as_deref()
            .and_then(|exe| Path::new(exe).file_name())
            .and_then(|name| name.to_str())
            .unwrap_or(&meta.name);
        let toml = format!(
            "[resume.trust.claude]\ncommand = [\"{}\", \"--resume\", \"*\"]\n",
            program.replace('\\', "\\\\").replace('"', "\\\"")
        );
        let config = parse_config_toml(&toml, None, Some(Path::new("/home/u")));
        let key = TerminalKey {
            id: NonZeroU32::new(1).unwrap(),
            made: OwnMade::from_nanos(0),
        };
        let agent_pid = AgentPid::new(my_pid).unwrap();
        let identity = AgentId::new(agent_pid, process::start(my_pid).unwrap());
        let mut agent = Agent {
            pid: agent_pid,
            harness: Harness::ClaudeCode,
            session_id: Some(Said::new("session-one".to_owned()).unwrap()),
            cwd: Cwd::parse("/tmp").unwrap(),
            status: Statuses::default().decide(&identity),
            started_at: Some(SystemTime::UNIX_EPOCH + Duration::from_secs(1_700_000_000)),
            name: None,
            entrypoint: None,
            terminal: Some(key),
            transcript: None,
        };
        let mut live_terminal = LiveTerminal {
            terminal,
            key,
            root_pid: my_pid,
            front_pid: Some(my_pid),
            has_osc_7577: false,
        };
        let mut synth = Synthesizer::default();
        let now = Instant::now();

        let index = SweepIndex::build_with_parent(
            vec![live_terminal],
            std::slice::from_ref(&agent),
            |_| None,
        );
        synth.refresh_indexed(&index, &config, 0, now);
        assert_eq!(synth.rebuilds, 1);
        let first = synth.get(terminal).unwrap().clone();
        assert_eq!(first.as_record().argv().words()[2], "session-one");

        synth.refresh_indexed(&index, &config, 0, now + Duration::from_secs(2));
        assert_eq!(synth.rebuilds, 1);
        assert_eq!(synth.get(terminal), Some(&first));

        agent.session_id = Some(Said::new("session-two".to_owned()).unwrap());
        let index = SweepIndex::build_with_parent(
            vec![live_terminal],
            std::slice::from_ref(&agent),
            |_| None,
        );
        synth.refresh_indexed(&index, &config, 0, now + Duration::from_secs(4));
        assert_eq!(synth.rebuilds, 2);
        assert_eq!(
            synth.get(terminal).unwrap().as_record().argv().words()[2],
            "session-two"
        );

        agent.cwd = Cwd::parse("/var/tmp").unwrap();
        let index = SweepIndex::build_with_parent(
            vec![live_terminal],
            std::slice::from_ref(&agent),
            |_| None,
        );
        synth.refresh_indexed(&index, &config, 0, now + Duration::from_secs(6));
        assert_eq!(synth.rebuilds, 3);
        assert_eq!(
            synth.get(terminal).unwrap().as_record().cwd(),
            Some(&ResumeCwdSource::Explicit(
                ResumeCwd::parse("/var/tmp").unwrap()
            ))
        );

        live_terminal.root_pid = my_pid.saturating_add(1);
        let index = SweepIndex::build_with_parent(
            vec![live_terminal],
            std::slice::from_ref(&agent),
            |pid| (pid == my_pid).then_some(live_terminal.root_pid),
        );
        synth.refresh_indexed(&index, &config, 0, now + Duration::from_secs(8));
        assert_eq!(synth.rebuilds, 4);

        synth.refresh_indexed(&index, &config, 1, now + Duration::from_secs(10));
        assert_eq!(synth.rebuilds, 5);

        synth.cache.get_mut(&agent_pid).unwrap().proc_start =
            ProcStart::parse("stale-start".to_owned()).unwrap();
        synth.refresh_indexed(&index, &config, 1, now + Duration::from_secs(12));
        assert_eq!(synth.rebuilds, 6);
    }

    #[test]
    fn sweep_index_walks_each_pid_at_most_once_and_matches_terminal_agents() {
        let mut next = 0u64;
        let mut fresh = || {
            next += 1;
            Ok(Id::of(next).unwrap())
        };
        let projects = Projects::default();
        let t1 = projects.fresh_terminal(&mut fresh).unwrap();
        let t2 = projects.fresh_terminal(&mut fresh).unwrap();
        let t3 = projects.fresh_terminal(&mut fresh).unwrap();
        let key = |id: u32| TerminalKey {
            id: NonZeroU32::new(id).unwrap(),
            made: OwnMade::from_nanos(0),
        };
        let live_terminals = vec![
            LiveTerminal {
                terminal: t1,
                key: key(1),
                root_pid: 100,
                front_pid: Some(201),
                has_osc_7577: false,
            },
            LiveTerminal {
                terminal: t2,
                key: key(2),
                root_pid: 200,
                front_pid: Some(301),
                has_osc_7577: false,
            },
            LiveTerminal {
                terminal: t3,
                key: key(3),
                root_pid: 400,
                front_pid: Some(400),
                has_osc_7577: false,
            },
        ];
        let make_agent = |pid: u32, assigned: Option<TerminalKey>| {
            let agent_pid = AgentPid::new(pid).unwrap();
            let identity =
                AgentId::new(agent_pid, process::Start::spelled("1".to_owned()).unwrap());
            Agent {
                pid: agent_pid,
                harness: Harness::ClaudeCode,
                session_id: Some(Said::new(format!("s-{pid}")).unwrap()),
                cwd: Cwd::parse("/tmp").unwrap(),
                status: Statuses::default().decide(&identity),
                started_at: None,
                name: None,
                entrypoint: None,
                terminal: assigned,
                transcript: None,
            }
        };
        let agents = vec![
            make_agent(201, None),
            make_agent(202, None),
            make_agent(301, None),
            make_agent(400, Some(key(3))),
        ];
        let parents = HashMap::from([
            (201, Some(150)),
            (202, Some(150)),
            (150, Some(100)),
            (100, Some(1)),
            (301, Some(200)),
            (200, Some(100)),
            (400, Some(1)),
        ]);
        let mut counts: HashMap<u32, usize> = HashMap::new();
        let mut index = SweepIndex::build_with_parent(live_terminals.clone(), &agents, |pid| {
            *counts.entry(pid).or_insert(0) += 1;
            parents.get(&pid).copied().flatten()
        });
        assert!(counts.values().all(|&count| count == 1));
        assert_eq!(counts.get(&150), Some(&1));

        let mut legacy_cache = parents.clone();
        for item in &live_terminals {
            let expected: Vec<AgentPid> =
                terminal_agents(item.key, item.root_pid, &agents, &mut legacy_cache)
                    .into_iter()
                    .map(|agent| agent.pid)
                    .collect();
            let actual: Vec<AgentPid> = index
                .agents_for(item.terminal)
                .iter()
                .map(|agent| agent.pid)
                .collect();
            assert_eq!(actual, expected);

            let expected_primary = primary_agent_in_terminal(
                item.key,
                item.root_pid,
                item.front_pid,
                &agents,
                &mut legacy_cache,
            )
            .map(|agent| agent.pid);
            let (candidates, cache) = index.agents_and_parent_cache(item.terminal);
            let actual_primary =
                primary_agent_among(item.root_pid, item.front_pid, candidates, cache)
                    .map(|agent| agent.pid);
            assert_eq!(actual_primary, expected_primary);
        }
    }
}

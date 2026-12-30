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

use super::config::{BuiltinRule, ConfigState, TrustRule};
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
    pub fn build(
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

#[derive(Clone)]
struct CachedRecord {
    meta: ProcessMeta,
    root_pid: u32,
    placement: ProcessPlacement,
    harness: Harness,
    session_id: Said,
    cwd: Cwd,
    started_at: Option<SystemTime>,
    rule: Option<TrustRule>,
    record: OwnedResumeRecord,
}

impl CachedRecord {
    fn is_of_process(&self, proc_start: &ProcStart) -> bool {
        self.record.as_record().proc_start() == proc_start
    }

    fn is_current(
        &self,
        agent: &Agent,
        session_id: &Said,
        proc_start: &ProcStart,
        root_pid: u32,
        rule: Option<&TrustRule>,
    ) -> bool {
        self.is_of_process(proc_start)
            && self.root_pid == root_pid
            && self.harness == agent.harness
            && self.session_id == *session_id
            && self.cwd == agent.cwd
            && self.started_at == agent.started_at
            && self.rule.as_ref() == rule
    }
}

#[derive(Clone, Default)]
struct RecordCache(HashMap<AgentPid, CachedRecord>);

#[derive(Clone, Default)]
pub struct ProbeCache(RecordCache);

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct LiveProbeState {
    pub key: TerminalKey,
    pub has_osc_7577: bool,
    pub probe_fresh: bool,
}

pub struct SynthesizedProbe {
    records: BTreeMap<TerminalViewId, (TerminalKey, OwnedResumeRecord)>,
    probed: BTreeMap<TerminalViewId, TerminalKey>,
    cache: ProbeCache,
}

#[must_use]
pub fn probe_synthesized(
    index: &SweepIndex<'_>,
    config: &ConfigState,
    mut cache: ProbeCache,
) -> SynthesizedProbe {
    let terminals = index.live_terminals();
    assert!(terminals.len() <= VIEWS_MAX);
    let mut live_pids = BTreeSet::new();
    let mut probed = BTreeMap::new();
    let mut records = BTreeMap::new();
    for item in terminals {
        if item.has_osc_7577 {
            continue;
        }
        probed.insert(item.terminal, item.key);
        let Some(agent) = select_synthesized_agent(index, item) else {
            continue;
        };
        let Some(record) = cache.0.record_of(agent, item.root_pid, config) else {
            continue;
        };
        live_pids.insert(agent.pid);
        records.insert(item.terminal, (item.key, record.clone()));
    }
    cache.0.0.retain(|pid, _| live_pids.contains(pid));
    assert!(probed.len() <= VIEWS_MAX);
    assert!(records.len() <= VIEWS_MAX);
    SynthesizedProbe {
        records,
        probed,
        cache,
    }
}

fn select_synthesized_agent<'a>(index: &SweepIndex<'a>, item: &LiveTerminal) -> Option<&'a Agent> {
    index
        .agents_for(item.terminal)
        .iter()
        .copied()
        .filter(|agent| synthesized_builtin(agent.harness).is_some() && agent.session_id.is_some())
        .min_by_key(|agent| {
            let is_front = item.front_pid == Some(agent.pid.get());
            let is_sdk = agent
                .entrypoint
                .as_ref()
                .is_some_and(|e| e.as_str().to_ascii_lowercase().starts_with("sdk-"));
            (!is_front, is_sdk, agent.pid.get())
        })
}

impl RecordCache {
    fn record_of(
        &mut self,
        agent: &Agent,
        root_pid: u32,
        config: &ConfigState,
    ) -> Option<&OwnedResumeRecord> {
        let builtin = synthesized_builtin(agent.harness)?;
        let session_id = agent.session_id.as_ref()?;
        let pid = ProcessPid::new(agent.pid.get())?;
        let proc_start = ProcStart::parse(process::start(pid.get())?.as_str().to_owned()).ok()?;
        let rule = config
            .loaded()
            .and_then(|loaded| loaded.rules.get(builtin.name()));
        let is_current = self.0.get(&agent.pid).is_some_and(|cached| {
            cached.is_current(agent, session_id, &proc_start, root_pid, rule)
        });
        if !is_current {
            let of_process = self
                .0
                .remove(&agent.pid)
                .filter(|cached| cached.is_of_process(&proc_start));
            let (meta, placement) = match of_process {
                Some(cached) if cached.root_pid == root_pid => (cached.meta, cached.placement),
                Some(cached) => (cached.meta, process::placement(pid.get(), root_pid)),
                None => {
                    let meta = process::meta(pid.get())?;
                    if meta.uid != rustix::process::getuid().as_raw() {
                        return None;
                    }
                    (meta, process::placement(pid.get(), root_pid))
                }
            };
            let default_rule = builtin.rule();
            let record = synthesize_record(
                agent,
                session_id,
                pid,
                proc_start,
                &meta,
                placement,
                rule.unwrap_or(&default_rule),
            )?;
            self.0.insert(
                agent.pid,
                CachedRecord {
                    meta,
                    root_pid,
                    placement,
                    harness: agent.harness,
                    session_id: session_id.clone(),
                    cwd: agent.cwd.clone(),
                    started_at: agent.started_at,
                    rule: rule.cloned(),
                    record,
                },
            );
        }
        self.0.get(&agent.pid).map(|cached| &cached.record)
    }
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
    cache: RecordCache,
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

    pub fn refresh(&mut self, index: &SweepIndex<'_>, config: &ConfigState, now: Instant) {
        let terminals = index.live_terminals();
        assert!(terminals.len() <= VIEWS_MAX);
        let mut live_pids = BTreeSet::new();
        let mut refreshed = BTreeSet::new();

        for item in terminals {
            if item.has_osc_7577 {
                self.active.remove(&item.terminal);
                continue;
            }
            let Some(agent) = select_synthesized_agent(index, item) else {
                continue;
            };
            let Some(record) = self.cache.record_of(agent, item.root_pid, config) else {
                continue;
            };
            live_pids.insert(agent.pid);
            refreshed.insert(item.terminal);
            upsert_active(&mut self.active, item.terminal, record.clone());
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
            advance_unmatched_phase(entry, now)
        });

        self.cache.0.retain(|pid, _| live_pids.contains(pid));
        assert!(self.active.len() <= VIEWS_MAX);
    }

    pub fn refresh_scoped(
        &mut self,
        index: &SweepIndex<'_>,
        scope: &BTreeSet<TerminalViewId>,
        config: &ConfigState,
        now: Instant,
    ) {
        let terminals = index.live_terminals();
        assert!(scope.len() <= VIEWS_MAX);
        assert!(terminals.len() <= VIEWS_MAX);
        let mut refreshed = BTreeSet::new();

        for item in terminals {
            assert!(scope.contains(&item.terminal));
            if item.has_osc_7577 {
                self.active.remove(&item.terminal);
                continue;
            }
            let Some(agent) = select_synthesized_agent(index, item) else {
                continue;
            };
            let Some(record) = self.cache.record_of(agent, item.root_pid, config) else {
                continue;
            };
            refreshed.insert(item.terminal);
            upsert_active(&mut self.active, item.terminal, record.clone());
        }

        let scoped_terminals: BTreeMap<TerminalViewId, bool> = terminals
            .iter()
            .map(|item| (item.terminal, item.has_osc_7577))
            .collect();
        self.active.retain(|terminal, entry| {
            if !scope.contains(terminal) {
                return true;
            }
            let Some(&has_osc) = scoped_terminals.get(terminal) else {
                return false;
            };
            if has_osc {
                return false;
            }
            if refreshed.contains(terminal) {
                return true;
            }
            advance_unmatched_phase(entry, now)
        });
        assert!(self.active.len() <= VIEWS_MAX);
    }

    #[must_use]
    pub fn probe_cache(&self) -> ProbeCache {
        assert!(self.active.len() <= VIEWS_MAX);
        ProbeCache(self.cache.clone())
    }

    pub fn apply_probe(
        &mut self,
        live_terminals: &BTreeMap<TerminalViewId, LiveProbeState>,
        probe: SynthesizedProbe,
        now: Instant,
    ) {
        assert!(live_terminals.len() <= VIEWS_MAX);
        assert!(probe.probed.len() <= VIEWS_MAX);
        assert!(probe.records.len() <= VIEWS_MAX);
        let mut refreshed = BTreeSet::new();
        let mut refreshed_pids = BTreeSet::new();
        for (terminal, (probed_key, record)) in probe.records {
            let Some(&state) = live_terminals.get(&terminal) else {
                continue;
            };
            if state.key != probed_key || state.has_osc_7577 || !state.probe_fresh {
                continue;
            }
            if let Some(pid) = AgentPid::new(record.as_record().pid().get()) {
                refreshed_pids.insert(pid);
            }
            refreshed.insert(terminal);
            upsert_active(&mut self.active, terminal, record);
        }
        self.active.retain(|terminal, entry| {
            let Some(&state) = live_terminals.get(terminal) else {
                return false;
            };
            if state.has_osc_7577 {
                return false;
            }
            if refreshed.contains(terminal) {
                return true;
            }
            if !state.probe_fresh || probe.probed.get(terminal) != Some(&state.key) {
                return true;
            }
            advance_unmatched_phase(entry, now)
        });
        let keep_pids: BTreeSet<AgentPid> = self
            .active
            .values()
            .filter_map(|entry| AgentPid::new(entry.record.as_record().pid().get()))
            .collect();
        for (pid, cached) in probe.cache.0.0 {
            if refreshed_pids.contains(&pid) {
                self.cache.0.insert(pid, cached);
            }
        }
        self.cache.0.retain(|pid, _| keep_pids.contains(pid));
        assert!(self.active.len() <= VIEWS_MAX);
        assert!(self.cache.0.len() <= VIEWS_MAX);
    }

    pub fn remove(&mut self, terminal: TerminalViewId) {
        self.active.remove(&terminal);
    }
}

fn upsert_active(
    active: &mut BTreeMap<TerminalViewId, ActiveSynthesized>,
    terminal: TerminalViewId,
    record: OwnedResumeRecord,
) {
    match active.get_mut(&terminal) {
        Some(entry) if entry.record == record => {
            entry.phase = ActivePhase::Live;
        }
        _ => {
            active.insert(
                terminal,
                ActiveSynthesized {
                    record,
                    phase: ActivePhase::Live,
                },
            );
        }
    }
}

fn advance_unmatched_phase(entry: &mut ActiveSynthesized, now: Instant) -> bool {
    match entry.phase {
        ActivePhase::Live => {
            entry.phase = ActivePhase::Grace { exited_at: now };
            true
        }
        ActivePhase::Grace { exited_at } => now.saturating_duration_since(exited_at) < EXIT_GRACE,
    }
}

fn synthesize_record(
    agent: &Agent,
    session_id: &Said,
    pid: ProcessPid,
    proc_start: ProcStart,
    meta: &ProcessMeta,
    placement: ProcessPlacement,
    rule: &TrustRule,
) -> Option<OwnedResumeRecord> {
    if !process_matches_program(
        &meta.name,
        meta.exe.as_deref(),
        meta.argv.as_ref().map(ProcessArgv::words),
        &rule.program,
        true,
    ) {
        return None;
    }
    let mut words = vec![
        rule.program.as_str().to_owned(),
        agent.harness.resumes().to_owned(),
        session_id.as_str().to_owned(),
    ];
    if let Some(flags_spec) = rule.flags.as_ref()
        && let Some(launch_argv) = meta.argv.as_ref()
    {
        let kept = extract_kept_args(launch_argv.words(), &rule.program, flags_spec).ok()?;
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
            &SweepIndex::build(vec![live_terminal], &[], process::parent),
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
            &SweepIndex::build(vec![live_terminal], &[], process::parent),
            &config,
            still_in_grace,
        );
        assert_eq!(
            synth.state(terminal),
            Some(SynthesizedResume::Grace(&record))
        );

        let after_grace = exited_at + EXIT_GRACE;
        synth.refresh(
            &SweepIndex::build(vec![live_terminal], &[], process::parent),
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
            &SweepIndex::build(
                vec![live_terminal],
                std::slice::from_ref(&agent),
                process::parent,
            ),
            &config,
            now,
        );
        assert_eq!(
            synth.state(terminal),
            Some(SynthesizedResume::Grace(&record)),
            "a candidate whose build_record fails must enter grace, not stay live"
        );
        synth.refresh(
            &SweepIndex::build(
                vec![live_terminal],
                std::slice::from_ref(&agent),
                process::parent,
            ),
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
    fn a_cached_record_is_reused_until_what_it_is_made_from_changes() {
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
        let config_of = |program: &str| {
            let toml =
                format!("[resume.trust.claude]\ncommand = [\"{program}\", \"--resume\", \"*\"]\n");
            parse_config_toml(&toml, None, Some(Path::new("/home/u")))
        };
        let config = config_of(program);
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
            started_at: None,
            name: None,
            entrypoint: None,
            terminal: Some(key),
            transcript: None,
        };
        let refreshed =
            |synth: &mut Synthesizer, agent: &Agent, root_pid: u32, config: &ConfigState| {
                let live_terminal = LiveTerminal {
                    terminal,
                    key,
                    root_pid,
                    front_pid: Some(my_pid),
                    has_osc_7577: false,
                };
                let index =
                    SweepIndex::build(vec![live_terminal], std::slice::from_ref(agent), |pid| {
                        (pid == my_pid).then_some(root_pid)
                    });
                synth.refresh(&index, config, Instant::now());
                match synth.state(terminal).unwrap() {
                    SynthesizedResume::Live(record) => Some(record.as_record().clone()),
                    SynthesizedResume::Grace(_) => None,
                }
            };
        let mut synth = Synthesizer::default();

        let first = refreshed(&mut synth, &agent, my_pid, &config).unwrap();
        assert_eq!(first.argv().words()[2], "session-one");
        assert_eq!(first.placement(), ProcessPlacement::Root);
        assert_eq!(
            refreshed(&mut synth, &agent, my_pid, &config),
            Some(first),
            "a rebuilt record would be reported anew, as the agent says no start"
        );

        agent.session_id = Some(Said::new("session-two".to_owned()).unwrap());
        let moved_session = refreshed(&mut synth, &agent, my_pid, &config).unwrap();
        assert_eq!(moved_session.argv().words()[2], "session-two");

        agent.cwd = Cwd::parse("/var/tmp").unwrap();
        let moved_folder = refreshed(&mut synth, &agent, my_pid, &config).unwrap();
        assert_eq!(
            moved_folder.cwd(),
            Some(&ResumeCwdSource::Explicit(
                ResumeCwd::parse("/var/tmp").unwrap()
            ))
        );

        agent.started_at = Some(SystemTime::UNIX_EPOCH + Duration::from_secs(1_700_000_000));
        let started = refreshed(&mut synth, &agent, my_pid, &config).unwrap();
        assert_eq!(
            started.reported_at(),
            ReportedAt::from_parts(1_700_000_000, 0).unwrap()
        );

        let other_root = my_pid.saturating_add(1);
        let rerooted = refreshed(&mut synth, &agent, other_root, &config).unwrap();
        assert_eq!(rerooted.placement(), ProcessPlacement::Wrapped);

        let stale = sample_record(my_pid);
        synth.cache.0.get_mut(&agent_pid).unwrap().record = stale.clone();
        let restarted = refreshed(&mut synth, &agent, other_root, &config).unwrap();
        assert_ne!(restarted.proc_start(), stale.as_record().proc_start());

        assert_eq!(
            refreshed(
                &mut synth,
                &agent,
                other_root,
                &config_of("not-this-program")
            ),
            None,
            "a reloaded rule that no longer matches leaves no live record"
        );
        assert!(synth.cache.0.is_empty());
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
        let mut index = SweepIndex::build(live_terminals.clone(), &agents, |pid| {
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

            let (candidates, cache) = index.agents_and_parent_cache(item.terminal);
            let primary = primary_agent_among(item.root_pid, item.front_pid, candidates, cache);
            assert_eq!(primary.map(|agent| agent.pid.get()), item.front_pid);
        }
    }

    #[test]
    fn apply_probe_preserves_unprobed_and_stale_terminals_and_their_cache() {
        let projects = Projects::default();
        let t_probed = projects
            .fresh_terminal(&mut || Ok(Id::of(1).unwrap()))
            .unwrap();
        let t_new = projects
            .fresh_terminal(&mut || Ok(Id::of(2).unwrap()))
            .unwrap();
        let t_stale = projects
            .fresh_terminal(&mut || Ok(Id::of(3).unwrap()))
            .unwrap();
        let key = |id: u32| TerminalKey {
            id: NonZeroU32::new(id).unwrap(),
            made: OwnMade::from_nanos(0),
        };
        let r_probed = sample_record(101);
        let r_new = sample_record(102);
        let r_stale = sample_record(103);

        let mut synth = Synthesizer::default();
        synth.active.insert(
            t_probed,
            ActiveSynthesized {
                record: r_probed.clone(),
                phase: ActivePhase::Live,
            },
        );
        synth.active.insert(
            t_new,
            ActiveSynthesized {
                record: r_new.clone(),
                phase: ActivePhase::Live,
            },
        );
        synth.active.insert(
            t_stale,
            ActiveSynthesized {
                record: r_stale.clone(),
                phase: ActivePhase::Live,
            },
        );
        let fake_cached = |record: OwnedResumeRecord, root_pid: u32| CachedRecord {
            meta: ProcessMeta {
                pid: record.as_record().pid().get(),
                parent: root_pid,
                uid: rustix::process::getuid().as_raw(),
                euid: rustix::process::getuid().as_raw(),
                name: "claude".to_owned(),
                exe: None,
                argv: None,
            },
            root_pid,
            placement: ProcessPlacement::ShellHosted,
            harness: Harness::ClaudeCode,
            session_id: Said::new("abc".to_owned()).unwrap(),
            cwd: Cwd::parse("/tmp").unwrap(),
            started_at: None,
            rule: None,
            record,
        };
        synth.cache.0.insert(
            AgentPid::new(102).unwrap(),
            fake_cached(r_new.clone(), 2000),
        );

        let probe = SynthesizedProbe {
            records: BTreeMap::new(),
            probed: BTreeMap::from([(t_probed, key(1)), (t_stale, key(3))]),
            cache: ProbeCache::default(),
        };
        let live_terminals = BTreeMap::from([
            (
                t_probed,
                LiveProbeState {
                    key: key(1),
                    has_osc_7577: false,
                    probe_fresh: true,
                },
            ),
            (
                t_new,
                LiveProbeState {
                    key: key(2),
                    has_osc_7577: false,
                    probe_fresh: false,
                },
            ),
            (
                t_stale,
                LiveProbeState {
                    key: key(3),
                    has_osc_7577: false,
                    probe_fresh: false,
                },
            ),
        ]);
        synth.apply_probe(&live_terminals, probe, Instant::now());

        assert_eq!(
            synth.state(t_probed),
            Some(SynthesizedResume::Grace(&r_probed))
        );
        assert_eq!(synth.state(t_new), Some(SynthesizedResume::Live(&r_new)));
        assert_eq!(
            synth.state(t_stale),
            Some(SynthesizedResume::Live(&r_stale))
        );
        assert!(synth.cache.0.contains_key(&AgentPid::new(102).unwrap()));
    }

    #[test]
    fn refresh_scoped_removes_ended_terminal_in_scope_without_touching_others() {
        let projects = Projects::default();
        let t_ended = projects
            .fresh_terminal(&mut || Ok(Id::of(1).unwrap()))
            .unwrap();
        let t_other = projects
            .fresh_terminal(&mut || Ok(Id::of(2).unwrap()))
            .unwrap();
        let r_ended = sample_record(201);
        let r_other = sample_record(202);

        let mut synth = Synthesizer::default();
        synth.active.insert(
            t_ended,
            ActiveSynthesized {
                record: r_ended,
                phase: ActivePhase::Live,
            },
        );
        synth.active.insert(
            t_other,
            ActiveSynthesized {
                record: r_other.clone(),
                phase: ActivePhase::Live,
            },
        );

        let index = SweepIndex::build(Vec::new(), &[], |_| None);
        let scope = BTreeSet::from([t_ended]);
        let config = parse_config_toml("", None, Some(Path::new("/tmp")));
        synth.refresh_scoped(&index, &scope, &config, Instant::now());

        assert_eq!(synth.state(t_ended), None);
        assert_eq!(
            synth.state(t_other),
            Some(SynthesizedResume::Live(&r_other))
        );
    }
}

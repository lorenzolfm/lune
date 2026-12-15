use std::collections::{HashMap, HashSet};
use std::ffi::OsString;
use std::fs::File;
use std::io::{self, ErrorKind, Read as _, Seek as _, SeekFrom};
use std::os::unix::fs::MetadataExt as _;
use std::path::{Path, PathBuf};
use std::sync::mpsc::SyncSender;
use std::thread;
use std::time::{Duration, SystemTime};

use lune_domain::agent::{Declared, Harness, Rung};
use lune_domain::projects::{Cwd, Dir};
use lune_protocol::program_resume::ProcessArgv;
use lune_protocol::said::Said;
use lune_protocol::telemetry::AgentTelemetry;
use serde::Deserialize;

use crate::agent::{Agent, Name, Sighting, Source, terminal_or_trouble};
use crate::codex_rollout::Rollouts;
use crate::core::{self, Command};
use crate::mux;
use crate::process::{self, AgentId, AgentPid};
use crate::resume::trust;
use crate::statuses::{ActiveStatus, Proof, Report, ReportedAgent, RungUpdate, SOURCE_AGENTS_MAX};
use crate::transcripts::{Folder, SessionId};
use crate::watch::Troubles;

pub const READS: Declared = Declared::of(Harness::Codex, Rung::Transcript);

const LOCKS: &str = "thread-writer-locks";

const LOCK: &str = "lock";

const NAMES: &str = "session_index.jsonl";

const NAMES_BYTES_MAX: u64 = 1024 * 1024;

const NAME_LINES_MAX: usize = 16 * 1024;

const WRAPPERS_MAX: usize = 4;

const WRAPPED_MAX: usize = 16;

const _: () = assert!(NAMES_BYTES_MAX > 0);
const _: () = assert!(NAME_LINES_MAX > 0);
const _: () = assert!(WRAPPERS_MAX > 0);
const _: () = assert!(WRAPPERS_MAX <= process::ANCESTOR_DEPTH_MAX);
const _: () = assert!(WRAPPED_MAX > 0);
const _: () = assert!(WRAPPED_MAX <= SOURCE_AGENTS_MAX);

#[must_use]
pub fn folder() -> Option<Folder> {
    let set = |name| std::env::var_os(name).filter(|value: &OsString| !value.is_empty());
    let path = set("CODEX_HOME")
        .map(PathBuf::from)
        .or_else(|| set("HOME").map(|home| PathBuf::from(home).join(".codex")))?;
    Folder::parse(path)
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Thread {
    pub session: Said,
    pub name: Option<Name>,
    pub telemetry: Option<AgentTelemetry>,
    pub status: Option<(ActiveStatus, Option<SystemTime>)>,
}

impl Thread {
    #[must_use]
    pub fn report(&self, id: AgentId) -> Option<Report> {
        let (status, at) = self.status.as_ref()?;
        Some(Report::new(
            READS,
            id,
            RungUpdate::Active {
                status: status.clone(),
                at: *at,
            },
        ))
    }
}

pub type Held = HashMap<AgentId, Thread>;

fn thread_in(locks: &Path, files: &[PathBuf]) -> Option<SessionId> {
    assert!(
        locks.is_absolute(),
        "open files are named from the root, and so is the folder they are sought in"
    );
    let held = files
        .iter()
        .filter(|file| file.parent() == Some(locks))
        .filter(|file| file.extension().is_some_and(|extension| extension == LOCK))
        .filter_map(|file| file.file_stem()?.to_str())
        .filter(|stem| trust::is_uuid(stem));
    SessionId::parse(held.min()?)
}

const CODEX_VALUE_FLAGS: [&str; 21] = [
    "-c",
    "--config",
    "--enable",
    "--disable",
    "--remote",
    "--remote-auth-token-env",
    "--env",
    "-i",
    "--image",
    "-m",
    "--model",
    "--local-provider",
    "-p",
    "--profile",
    "-s",
    "--sandbox",
    "-C",
    "--cd",
    "--add-dir",
    "-a",
    "--ask-for-approval",
];

const CODEX_NON_INTERACTIVE_SUBCOMMANDS: [&str; 23] = [
    "exec",
    "e",
    "review",
    "app-server",
    "exec-server",
    "remote-control",
    "mcp",
    "plugin",
    "login",
    "logout",
    "completion",
    "update",
    "doctor",
    "sandbox",
    "debug",
    "queue",
    "archive",
    "delete",
    "unarchive",
    "migrate-rollouts",
    "migrate-nfs-db",
    "features",
    "help",
];

const TRUST_ARG_PREFIX: &str = "-c=projects={";
const TRUST_ARG_SUFFIX: &str = r#"={trust_level="trusted"}}"#;

pub(crate) fn worktree_trust_arg(
    target: &crate::trust::TrustTarget,
    args: &[String],
) -> Option<String> {
    let root = target.worktree_root()?;
    if is_non_interactive_codex(args) {
        return None;
    }
    let mut directory = target.folder().as_path().to_owned();
    let mut words = args.iter().map(String::as_str);
    while let Some(word) = words.next() {
        let flag = word.split_once('=').map_or(word, |(name, _)| name);
        match flag {
            "--" => break,
            "--cloud" | "--env" | "--remote" | "--worktree" => return None,
            "-C" | "--cd" => {
                let value = word
                    .split_once('=')
                    .map(|(_, value)| value)
                    .or_else(|| words.next())?;
                directory = target.folder().as_path().join(value);
            }
            _ if word.starts_with("-C") => directory = target.folder().as_path().join(&word[2..]),
            _ if CODEX_VALUE_FLAGS.contains(&word) => {
                words.next()?;
            }
            _ => {}
        }
    }
    let cwd = crate::projects::found(directory.to_str()?).ok()?;
    root.below(&cwd)?;
    let key = serde_json::to_string(cwd.as_str()).expect("a path string serializes");
    Some(format!("{TRUST_ARG_PREFIX}{key}{TRUST_ARG_SUFFIX}"))
}

pub(crate) fn is_worktree_trust_arg(arg: &str) -> bool {
    arg.strip_prefix(TRUST_ARG_PREFIX)
        .and_then(|value| value.strip_suffix(TRUST_ARG_SUFFIX))
        .and_then(|key| serde_json::from_str::<String>(key).ok())
        .is_some_and(|path| Dir::parse(&path).is_ok())
}

fn is_non_interactive_codex(args: &[String]) -> bool {
    let mut index = 0;
    while index < args.len() {
        let word = args[index].as_str();
        if word == "--" {
            return false;
        }
        if CODEX_VALUE_FLAGS.contains(&word) {
            index = index.saturating_add(2);
            continue;
        }
        if word.starts_with('-') {
            index += 1;
            continue;
        }
        return CODEX_NON_INTERACTIVE_SUBCOMMANDS.contains(&word);
    }
    false
}

fn resumed_in(argv: &[String]) -> Option<SessionId> {
    let resumes = Harness::Codex.resumes();
    let mut after = argv
        .iter()
        .skip(1)
        .skip_while(|word| word.as_str() != resumes)
        .skip(1);
    let thread = after.find(|word| trust::is_uuid(word))?;
    SessionId::parse(thread)
}

#[derive(Deserialize)]
struct Indexed {
    id: String,
    thread_name: String,
}

fn names_in(index: &[u8]) -> HashMap<String, Said> {
    let mut names = HashMap::new();
    let newest_first = index.rsplit(|byte| *byte == b'\n');
    let newest: Vec<&[u8]> = newest_first.take(NAME_LINES_MAX).collect();
    for line in newest.into_iter().rev() {
        let Ok(Indexed { id, thread_name }) = serde_json::from_slice::<Indexed>(line) else {
            continue;
        };
        match Said::new(thread_name.trim().to_owned()) {
            Some(name) => names.insert(id, name),
            None => names.remove(&id),
        };
    }
    assert!(names.len() <= NAME_LINES_MAX);
    names
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct Stamp {
    inode: u64,
    bytes: u64,
    modified: SystemTime,
}

#[derive(Debug, Default, PartialEq, Eq)]
struct Index {
    stamp: Option<Stamp>,
    names: HashMap<String, Said>,
}

fn index_since(codex: &Path, known: Option<Stamp>) -> io::Result<Option<Index>> {
    let mut file = match File::open(codex.join(NAMES)) {
        Ok(file) => file,
        Err(error) if error.kind() == ErrorKind::NotFound => {
            return Ok(known.map(|_| Index::default()));
        }
        Err(error) => return Err(error),
    };
    let metadata = file.metadata()?;
    let stamp = Stamp {
        inode: metadata.ino(),
        bytes: metadata.len(),
        modified: metadata.modified()?,
    };
    if known == Some(stamp) {
        return Ok(None);
    }
    let end = index_end(&mut file, stamp.bytes)?;
    Ok(Some(Index {
        stamp: Some(stamp),
        names: names_in(&end),
    }))
}

fn index_end(file: &mut File, bytes: u64) -> io::Result<Vec<u8>> {
    let from = bytes.saturating_sub(NAMES_BYTES_MAX);
    file.seek(SeekFrom::Start(from))?;
    let mut end = Vec::new();
    file.take(NAMES_BYTES_MAX).read_to_end(&mut end)?;
    if from > 0 {
        let whole = end.iter().position(|byte| *byte == b'\n');
        end.drain(..whole.map_or(end.len(), |newline| newline + 1));
    }
    assert!(u64::try_from(end.len()).is_ok_and(|read| read <= NAMES_BYTES_MAX));
    Ok(end)
}

fn locks_in(codex: &Path) -> io::Result<Option<PathBuf>> {
    match codex.join(LOCKS).canonicalize() {
        Ok(locks) => Ok(Some(locks)),
        Err(error) if error.kind() == ErrorKind::NotFound => Ok(None),
        Err(error) => Err(error),
    }
}

fn wrappers(pid: u32) -> Vec<u32> {
    let mut wrappers = Vec::with_capacity(WRAPPERS_MAX);
    let mut at = pid;
    for _ in 0..WRAPPERS_MAX {
        match process::parent(at) {
            Some(parent) if parent > 1 => {
                wrappers.push(parent);
                at = parent;
            }
            Some(_) | None => break,
        }
    }
    assert!(wrappers.len() <= WRAPPERS_MAX);
    wrappers
}

type Inside = HashMap<u32, Vec<u32>>;

fn inside_each() -> Inside {
    let program = Harness::Codex.program();
    let process::Mine { found, unreadable } = process::mine(&[((), program)]);
    let found = found.iter().map(|found| found.id.pid);
    let unreadable = unreadable.iter().map(|unreadable| unreadable.id.pid);
    let mut running: Vec<u32> = found.chain(unreadable).collect();
    running.sort_unstable();
    running.truncate(SOURCE_AGENTS_MAX);
    let mut inside = Inside::new();
    for pid in running {
        for wrapper in wrappers(pid) {
            let wrapped = inside.entry(wrapper).or_default();
            if wrapped.len() < WRAPPED_MAX {
                wrapped.push(pid);
            }
        }
    }
    assert!(inside.len() <= SOURCE_AGENTS_MAX * WRAPPERS_MAX);
    inside
}

pub struct Threads {
    locks: Option<PathBuf>,
    rollouts: Rollouts,
    codex: PathBuf,
    index: Index,
    troubles: Troubles,
}

impl Threads {
    #[must_use]
    pub fn new(codex: PathBuf) -> Threads {
        Threads {
            locks: None,
            rollouts: Rollouts::new(&codex),
            codex,
            index: Index::default(),
            troubles: Troubles::default(),
        }
    }

    fn locks(&mut self) -> Option<PathBuf> {
        if self.locks.is_none() {
            match locks_in(&self.codex) {
                Ok(locks) => self.locks = locks,
                Err(error) => {
                    let locks = self.codex.join(LOCKS);
                    self.troubles
                        .say(format!("{} is unread: {error}", locks.display()));
                }
            }
        }
        self.locks.clone()
    }

    fn files(&mut self, pid: u32) -> Vec<PathBuf> {
        match process::open_files(pid, process::OPEN_FILES_MAX) {
            Ok(files) => files,
            Err(process::Unread::Gone) => Vec::new(),
            Err(process::Unread::Failed(why)) => {
                self.troubles.say(format!(
                    "the files Codex {pid} holds open are unread: {why}"
                ));
                Vec::new()
            }
        }
    }

    fn wrapped(&mut self, locks: &Path, inside: &[u32]) -> Option<SessionId> {
        assert!(inside.len() <= WRAPPED_MAX);
        inside
            .iter()
            .find_map(|pid| thread_in(locks, &self.files(*pid)))
    }

    #[cfg(test)]
    pub fn held_by(&mut self, agents: &[Agent]) -> Held {
        let codex: Vec<&Agent> = agents
            .iter()
            .filter(|agent| agent.harness == Harness::Codex)
            .take(SOURCE_AGENTS_MAX)
            .collect();
        let locks = if codex.is_empty() { None } else { self.locks() };
        let sessions = match locks.as_deref() {
            Some(locks) => self.held_sessions(Some(locks), &codex),
            None => Vec::new(),
        };
        let held = if sessions.is_empty() {
            Held::new()
        } else {
            let written: Vec<&str> = sessions
                .iter()
                .map(|(_, session)| session.as_str())
                .collect();
            let observed = self.rollouts.observe(&written);
            let names = self.names().clone();
            build_held(sessions, &observed, &names)
        };
        self.troubles.done();
        assert!(held.len() <= codex.len());
        assert!(held.len() <= SOURCE_AGENTS_MAX);
        held
    }

    fn held_sessions(
        &mut self,
        locks: Option<&Path>,
        codex: &[&Agent],
    ) -> Vec<(AgentId, SessionId)> {
        let mut inside: Option<Inside> = None;
        let mut sessions = Vec::with_capacity(codex.len());
        for agent in codex {
            let pid = agent.pid.get();
            let Some(start) = process::start(pid) else {
                continue;
            };
            let Some(runs) = process::meta(pid) else {
                continue;
            };
            let wrapper = runs.name != Harness::Codex.program();
            let direct = locks.and_then(|locks| thread_in(locks, &self.files(pid)));
            let written = match (direct, locks) {
                (None, Some(locks)) if wrapper => {
                    let inside = inside.get_or_insert_with(inside_each);
                    let inside = inside.get(&pid).map(Vec::as_slice);
                    self.wrapped(locks, inside.unwrap_or_default())
                }
                (direct, _) => direct,
            };
            let argv = runs.argv.as_ref().map(ProcessArgv::words);
            let Some(session) = written.or_else(|| resumed_in(argv?)) else {
                continue;
            };
            sessions.push((AgentId::new(agent.pid, start), session));
        }
        sessions
    }

    pub fn discovered(&mut self, agents: &[Agent]) -> (Held, Vec<ReportedAgent>) {
        let locks = self.locks();
        let process::Mine { found, unreadable } = process::mine(&[((), Harness::Codex.program())]);
        for process::Unreadable { id, why, .. } in unreadable.into_iter().take(SOURCE_AGENTS_MAX) {
            self.troubles
                .say(format!("codex ({}) is unread: {why}", id.pid));
        }
        let mut candidates = Vec::new();
        let mut discovered_pids: HashSet<AgentPid> = HashSet::new();
        for process::Found {
            id, argv, environ, ..
        } in found.into_iter().take(SOURCE_AGENTS_MAX)
        {
            let Some(agent_pid) = AgentPid::new(id.pid) else {
                continue;
            };
            let argv_words: Vec<String> = argv
                .iter()
                .map(|word| word.to_string_lossy().into_owned())
                .collect();
            if is_non_interactive_codex(argv_words.get(1..).unwrap_or_default()) {
                continue;
            }
            let pid = agent_pid.get();
            let direct = locks
                .as_deref()
                .and_then(|locks| thread_in(locks, &self.files(pid)));
            let session = direct.or_else(|| resumed_in(&argv_words));
            let Some(session) = session else {
                continue;
            };
            let Ok(cwd_path) = process::cwd(pid) else {
                continue;
            };
            let Some(cwd_str) = cwd_path.to_str() else {
                continue;
            };
            let Ok(cwd) = Cwd::parse_normalized(cwd_str) else {
                continue;
            };
            let started_at = process::started(pid);
            let terminal = terminal_or_trouble(
                agent_pid,
                mux::own::terminal_in(&environ),
                &mut self.troubles,
            );
            let candidate_id = AgentId::new(agent_pid, id.start);
            if discovered_pids.insert(agent_pid) {
                candidates.push((candidate_id, cwd, started_at, terminal, session));
            }
        }
        let remaining: Vec<&Agent> = agents
            .iter()
            .filter(|agent| {
                agent.harness == Harness::Codex && !discovered_pids.contains(&agent.pid)
            })
            .take(SOURCE_AGENTS_MAX)
            .collect();
        let held_sessions = if remaining.is_empty() {
            Vec::new()
        } else {
            self.held_sessions(locks.as_deref(), &remaining)
        };
        if candidates.is_empty() && held_sessions.is_empty() {
            let _ = self.rollouts.observe(&[]);
            self.troubles.done();
            return (Held::new(), Vec::new());
        }
        let mut all_sessions: Vec<&str> = Vec::new();
        let mut seen_sessions: HashSet<&str> = HashSet::new();
        for (_, _, _, _, session) in &candidates {
            if all_sessions.len() < SOURCE_AGENTS_MAX && seen_sessions.insert(session.as_str()) {
                all_sessions.push(session.as_str());
            }
        }
        for (_, session) in &held_sessions {
            if all_sessions.len() < SOURCE_AGENTS_MAX && seen_sessions.insert(session.as_str()) {
                all_sessions.push(session.as_str());
            }
        }
        let observed = self.rollouts.observe(&all_sessions);
        let names = self.names().clone();
        let held = build_held(held_sessions, &observed, &names);
        let mut reported = Vec::with_capacity(candidates.len());
        for (id, cwd, started_at, terminal, session) in candidates {
            let name = names.get(session.as_str()).map(|text| Name {
                text: text.clone(),
                source: Some(Source::Auto),
            });
            let session_said =
                Said::new(session.as_str().to_owned()).expect("a session id is never empty");
            let state = observed.get(session.as_str());
            let telemetry = state.and_then(|state| state.telemetry.clone());
            let (status, at) = state
                .and_then(|state| state.status.clone())
                .unwrap_or((ActiveStatus::Idle, started_at));
            let sighting = Sighting {
                session_id: Some(session_said),
                cwd,
                started_at,
                name,
                entrypoint: Said::new("tui".to_owned()),
                terminal,
            };
            reported.push(
                ReportedAgent::new(
                    READS,
                    id,
                    sighting,
                    RungUpdate::Active { status, at },
                    Proof::Dated,
                )
                .with_telemetry(telemetry),
            );
        }
        reported.sort_by(|left, right| left.seen().id.cmp(&right.seen().id));
        self.troubles.done();
        assert!(held.len() <= SOURCE_AGENTS_MAX);
        assert!(reported.len() <= SOURCE_AGENTS_MAX);
        (held, reported)
    }

    fn names(&mut self) -> &HashMap<String, Said> {
        match index_since(&self.codex, self.index.stamp) {
            Ok(Some(index)) => self.index = index,
            Ok(None) => {}
            Err(error) => {
                let index = self.codex.join(NAMES);
                self.troubles
                    .say(format!("{} is unread: {error}", index.display()));
                self.index = Index::default();
            }
        }
        &self.index.names
    }
}

fn build_held(
    sessions: Vec<(AgentId, SessionId)>,
    observed: &HashMap<String, crate::codex_rollout::RolloutState>,
    names: &HashMap<String, Said>,
) -> Held {
    let mut held = Held::with_capacity(sessions.len());
    for (agent, session) in sessions {
        let name = names.get(session.as_str()).map(|text| Name {
            text: text.clone(),
            source: Some(Source::Auto),
        });
        let session = Said::new(session.as_str().to_owned()).expect("a session id is never empty");
        let state = observed.get(session.as_str());
        let telemetry = state.and_then(|state| state.telemetry.clone());
        let status = state.and_then(|state| state.status.clone());
        held.insert(
            agent,
            Thread {
                session,
                name,
                telemetry,
                status,
            },
        );
    }
    held
}

pub fn follow(core: SyncSender<Command>, codex: PathBuf, sweep: Duration) -> io::Result<()> {
    assert!(
        !sweep.is_zero(),
        "a sweep that takes no time asks the core without a rest"
    );
    thread::Builder::new()
        .name("codex".to_owned())
        .spawn(move || {
            let mut threads = Threads::new(codex);
            let mut told = Held::new();
            let mut told_agents: Vec<ReportedAgent> = Vec::new();
            loop {
                let Some(agents) = core::ask(&core, Command::AllAgents) else {
                    return;
                };
                let (now, now_agents) = threads.discovered(&agents);
                if now != told {
                    if core.send(Command::CodexThreads(now.clone())).is_err() {
                        return;
                    }
                    told = now;
                }
                if now_agents != told_agents {
                    if core.send(Command::CodexAgents(now_agents.clone())).is_err() {
                        return;
                    }
                    told_agents = now_agents;
                }
                thread::sleep(sweep);
            }
        })?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use std::fs;

    use lune_domain::agent::OscReads;
    use lune_domain::projects::{Cwd, Dir};
    use lune_protocol::said::Said;

    use super::*;
    use crate::process::AgentPid;
    use crate::statuses::ActiveStatus;
    use crate::statuses::tests::decided;

    const OLDER: &str = "01a222f4-cde9-75d3-9267-061cca269c80";

    const NEWER: &str = "01a22300-2f28-7b50-b2bb-9f2fa007c110";

    fn lock(locks: &Path, thread: &str) -> PathBuf {
        locks.join(format!("{thread}.lock"))
    }

    #[test]
    fn a_process_s_thread_is_the_oldest_writer_lock_it_holds_in_codex_s_folder() {
        let locks = Path::new("/home/u/.codex/thread-writer-locks");
        let elsewhere = Path::new("/home/u/other/thread-writer-locks");
        let held =
            |files: &[PathBuf]| thread_in(locks, files).map(|session| session.as_str().to_owned());
        assert_eq!(held(&[]), None);
        assert_eq!(held(&[lock(locks, OLDER)]), Some(OLDER.to_owned()));
        assert_eq!(
            held(&[lock(locks, NEWER), lock(locks, OLDER)]),
            Some(OLDER.to_owned()),
            "a thread Codex spawned later is a subagent's"
        );
        assert_eq!(held(&[lock(elsewhere, OLDER)]), None);
        assert_eq!(held(&[locks.join(".coordination.lock")]), None);
        assert_eq!(held(&[locks.join(format!("{OLDER}.jsonl"))]), None);
        assert_eq!(held(&[locks.join("not a thread.lock")]), None);
        for no_uuid in ["abc", "DEAD-BEEF", "01a222f4cde975d39267061cca269c80"] {
            assert!(SessionId::parse(no_uuid).is_some(), "{no_uuid}");
            let named = locks.join(format!("{no_uuid}.lock"));
            assert_eq!(held(&[named]), None, "{no_uuid} orders no threads by age");
        }
        assert_eq!(
            held(&[PathBuf::from("/dev/pts/8"), lock(locks, NEWER)]),
            Some(NEWER.to_owned())
        );
    }

    #[test]
    fn a_codex_started_to_resume_a_thread_runs_it_before_it_writes_to_it() {
        let resumed = |argv: &[&str]| {
            let argv: Vec<String> = argv.iter().map(|word| (*word).to_owned()).collect();
            resumed_in(&argv).map(|session| session.as_str().to_owned())
        };
        assert_eq!(resumed(&["codex", "resume", OLDER]), Some(OLDER.to_owned()));
        assert_eq!(
            resumed(&[
                "node",
                "/lib/codex.js",
                "-m",
                "gpt",
                "resume",
                "--all",
                OLDER,
                "go on"
            ]),
            Some(OLDER.to_owned())
        );
        assert_eq!(resumed(&["codex", "resume", "lighthouse"]), None);
        assert_eq!(resumed(&["codex", "resume", "--last"]), None);
        assert_eq!(resumed(&["codex", "fork", OLDER]), None);
        assert_eq!(resumed(&["codex", OLDER]), None);
        assert_eq!(
            resumed(&["resume", OLDER]),
            None,
            "the program is no subcommand"
        );
        assert_eq!(resumed(&["codex"]), None);
        assert_eq!(resumed(&[]), None);
    }

    #[test]
    fn a_thread_s_name_is_the_last_one_the_index_gives_it() {
        let index = format!(
            "{{\"id\":\"{OLDER}\",\"thread_name\":\"Reply with hello\",\"updated_at\":\"2026-11-28T16:20:20Z\"}}\n\
             not json\n\
             {{\"id\":\"{NEWER}\",\"thread_name\":\"Guardian review\"}}\n\
             {{\"id\":\"{OLDER}\",\"thread_name\":\"  lighthouse  \"}}\n\
             {{\"id\":\"{NEWER}\",\"thread_name\":\"   \"}}\n\
             {{\"id\":\"{OLDER}\"}}\n"
        );
        let names = names_in(index.as_bytes());
        assert_eq!(names.get(OLDER).map(Said::as_str), Some("lighthouse"));
        assert_eq!(names.get(NEWER), None, "a blank name unnames the thread");
        assert_eq!(names_in(b""), HashMap::new());
    }

    #[test]
    fn an_index_of_more_lines_than_are_read_is_read_from_its_newest() {
        let line = |thread: &str, name: &str| {
            format!("{{\"id\":\"{thread}\",\"thread_name\":\"{name}\"}}\n")
        };
        let index = [
            line(NEWER, "only in the lines left unread"),
            line(OLDER, "an older name"),
            "\n".repeat(NAME_LINES_MAX),
            line(OLDER, "lighthouse"),
        ]
        .concat();
        let names = names_in(index.as_bytes());
        assert_eq!(names.get(OLDER).map(Said::as_str), Some("lighthouse"));
        assert_eq!(names.get(NEWER), None);
    }

    #[test]
    fn the_index_is_read_again_only_once_it_has_changed() {
        let home = tempfile::tempdir().unwrap();
        let codex = home.path();
        let named = |name: &str| format!("{{\"id\":\"{OLDER}\",\"thread_name\":\"{name}\"}}\n");
        assert_eq!(
            index_since(codex, None).unwrap(),
            None,
            "an index Codex has not written names nothing, as before"
        );

        fs::write(codex.join(NAMES), named("lighthouse")).unwrap();
        let first = index_since(codex, None).unwrap().unwrap();
        assert_eq!(first.names.get(OLDER).map(Said::as_str), Some("lighthouse"));
        assert!(first.stamp.is_some());
        assert_eq!(index_since(codex, first.stamp).unwrap(), None);

        let longer = [named("lighthouse"), named("the keeper")].concat();
        fs::write(codex.join(NAMES), longer).unwrap();
        let second = index_since(codex, first.stamp).unwrap().unwrap();
        assert_eq!(
            second.names.get(OLDER).map(Said::as_str),
            Some("the keeper")
        );
        assert_ne!(second.stamp, first.stamp);

        let aside = codex.join("written aside");
        fs::write(&aside, named("LIGHTHOUSE")).unwrap();
        fs::rename(&aside, codex.join(NAMES)).unwrap();
        let replaced = index_since(codex, second.stamp).unwrap().unwrap();
        assert_eq!(
            replaced.names.get(OLDER).map(Said::as_str),
            Some("LIGHTHOUSE")
        );

        fs::remove_file(codex.join(NAMES)).unwrap();
        assert_eq!(
            index_since(codex, replaced.stamp).unwrap(),
            Some(Index::default()),
            "an index that is gone unnames every thread"
        );
        fs::create_dir(codex.join(NAMES)).unwrap();
        assert!(index_since(codex, None).is_err());
    }

    #[test]
    fn a_process_s_wrappers_are_the_processes_above_it_nearest_first() {
        let above = wrappers(std::process::id());
        assert_eq!(above.first(), Some(&std::os::unix::process::parent_id()));
        assert!(above.len() <= WRAPPERS_MAX);
        assert!(!above.contains(&std::process::id()));
        assert_eq!(wrappers(1), Vec::<u32>::new());
    }

    #[test]
    fn a_lock_folder_codex_has_not_made_is_none_and_one_that_does_not_read_says_why() {
        let home = tempfile::tempdir().unwrap();
        let codex = home.path().canonicalize().unwrap();
        assert_eq!(locks_in(&codex).unwrap(), None);
        fs::create_dir(codex.join(LOCKS)).unwrap();
        assert_eq!(locks_in(&codex).unwrap(), Some(codex.join(LOCKS)));

        let file = codex.join("a file, not Codex's folder");
        fs::write(&file, "").unwrap();
        let unread = locks_in(&file).unwrap_err();
        assert_ne!(unread.kind(), ErrorKind::NotFound, "{unread}");
    }

    #[test]
    fn the_index_is_read_from_its_end_and_from_a_whole_line() {
        let home = tempfile::tempdir().unwrap();
        let index_end = |codex: &Path| {
            let mut file = File::open(codex.join(NAMES)).unwrap();
            let bytes = file.metadata().unwrap().len();
            index_end(&mut file, bytes).unwrap()
        };
        let line = format!("{{\"id\":\"{OLDER}\",\"thread_name\":\"lighthouse\"}}\n");
        fs::write(home.path().join(NAMES), &line).unwrap();
        assert_eq!(index_end(home.path()), line.as_bytes());

        let most = usize::try_from(NAMES_BYTES_MAX).unwrap();
        let filler = format!(
            "{{\"id\":\"{NEWER}\",\"thread_name\":\"{}\"}}\n",
            "x".repeat(900)
        );
        let mut long = filler.repeat(most / filler.len() + 2);
        long.push_str(&line);
        fs::write(home.path().join(NAMES), &long).unwrap();
        let end = index_end(home.path());
        assert!(end.len() <= most);
        assert!(
            end.starts_with(b"{\"id\""),
            "the torn first line is dropped"
        );
        assert!(end.ends_with(line.as_bytes()));
        let names = names_in(&end);
        assert_eq!(names.get(OLDER).map(Said::as_str), Some("lighthouse"));
    }

    fn agent(harness: Harness) -> Agent {
        Agent {
            pid: AgentPid::new(std::process::id()).unwrap(),
            harness,
            session_id: None,
            cwd: Cwd::parse("/w").unwrap(),
            status: decided(
                OscReads::of(Harness::Codex).declared(),
                ActiveStatus::Working,
                None,
            ),
            started_at: None,
            name: None,
            entrypoint: None,
            terminal: None,
            transcript: None,
        }
    }

    #[test]
    fn a_codex_that_holds_a_writer_lock_runs_that_thread_under_its_last_name() {
        let home = tempfile::tempdir().unwrap();
        let codex = home.path().canonicalize().unwrap();
        let mut threads = Threads::new(codex.clone());
        let me = agent(Harness::Codex);
        assert_eq!(
            threads.held_by(std::slice::from_ref(&me)),
            Held::new(),
            "Codex has made no lock folder yet"
        );

        let locks = codex.join(LOCKS);
        fs::create_dir(&locks).unwrap();
        assert_eq!(threads.held_by(std::slice::from_ref(&me)), Held::new());

        let held = File::create(lock(&locks, OLDER)).unwrap();
        let id = AgentId::new(me.pid, process::start(me.pid.get()).unwrap());
        let unnamed = Thread {
            session: Said::new(OLDER.to_owned()).unwrap(),
            name: None,
            telemetry: None,
            status: None,
        };
        let now = threads.held_by(std::slice::from_ref(&me));
        assert_eq!(now, Held::from([(id.clone(), unnamed.clone())]));

        let index = format!("{{\"id\":\"{OLDER}\",\"thread_name\":\"lighthouse\"}}\n");
        fs::write(codex.join(NAMES), index).unwrap();
        let named = threads.held_by(std::slice::from_ref(&me));
        let name = named[&id].name.as_ref().unwrap();
        assert_eq!(name.auto(), Some("lighthouse"));
        assert_eq!(name.given(), None, "Codex names its threads itself too");

        assert_eq!(
            threads.held_by(&[agent(Harness::ClaudeCode)]),
            Held::new(),
            "only Codex's agents hold Codex's threads"
        );
        drop(held);
        assert_eq!(threads.held_by(std::slice::from_ref(&me)), Held::new());
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn a_codex_behind_a_wrapper_runs_the_thread_the_codex_it_started_holds() {
        use std::os::unix::fs::PermissionsExt as _;
        use std::process::{Command, Stdio};

        let home = tempfile::tempdir().unwrap();
        let codex = home.path().canonicalize().unwrap();
        let locks = codex.join(LOCKS);
        fs::create_dir(&locks).unwrap();
        let held = lock(&locks, OLDER);
        let inner = codex.join("codex");
        let holds = format!("#!/bin/sh\nexec 9>'{}'\nread -r _\n", held.display());
        fs::write(&inner, holds).unwrap();
        fs::set_permissions(&inner, fs::Permissions::from_mode(0o755)).unwrap();
        let starts = format!("'{}'; :", inner.display());
        let mut shell = Command::new("sh")
            .args(["-c", &starts])
            .stdin(Stdio::piped())
            .spawn()
            .unwrap();
        let wrapped = Agent {
            pid: AgentPid::new(shell.id()).unwrap(),
            ..agent(Harness::Codex)
        };
        let id = AgentId::new(wrapped.pid, process::start(shell.id()).unwrap());
        let mut threads = Threads::new(codex);
        let found = lune_waits::eventually("the wrapped codex holds its lock", || {
            let now = threads.held_by(std::slice::from_ref(&wrapped));
            now.get(&id)
                .map(|thread| thread.session.as_str().to_owned())
        });
        assert_eq!(found, OLDER);
        drop(shell.stdin.take());
        shell.wait().unwrap();
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn discovered_standalone_codex_does_not_flap_when_fed_back_in_all_agents() {
        use std::os::unix::fs::PermissionsExt as _;
        use std::process::{Command, Stdio};

        let home = tempfile::tempdir().unwrap();
        let codex = home.path().canonicalize().unwrap();
        let locks = codex.join(LOCKS);
        fs::create_dir(&locks).unwrap();
        let held = lock(&locks, OLDER);
        let binary = codex.join("codex");
        let script = format!("#!/bin/sh\nexec 9>'{}'\nread -r _\n", held.display());
        fs::write(&binary, script).unwrap();
        fs::set_permissions(&binary, fs::Permissions::from_mode(0o755)).unwrap();
        let mut child = Command::new(&binary).stdin(Stdio::piped()).spawn().unwrap();
        let child_pid = AgentPid::new(child.id()).unwrap();
        let mut threads = Threads::new(codex);
        let first = lune_waits::eventually("standalone codex is discovered", || {
            let (_, reported) = threads.discovered(&[]);
            reported
                .into_iter()
                .find(|entry| entry.seen().id.pid() == child_pid)
        });
        assert_eq!(
            first.seen().session_id.as_ref().map(Said::as_str),
            Some(OLDER)
        );
        let fed_back = Agent {
            pid: child_pid,
            ..agent(Harness::Codex)
        };
        let (held_second, reported_second) = threads.discovered(std::slice::from_ref(&fed_back));
        assert!(
            reported_second
                .iter()
                .any(|entry| entry.seen().id.pid() == child_pid),
            "feeding discovered codex back through AllAgents must not drop it"
        );
        assert!(
            !held_second.keys().any(|id| id.pid() == child_pid),
            "already-discovered codex is not duplicated in Held"
        );
        drop(child.stdin.take());
        child.wait().unwrap();
    }

    #[test]
    fn launch_trust_is_one_toml_key_for_the_local_worktree_directory() {
        let temp = tempfile::tempdir().unwrap();
        let root = fs::canonicalize(temp.path()).unwrap();
        let checkout = root.join("checkout");
        let subdir = checkout.join(r#"lib.v2 = "code" \ files"#);
        fs::create_dir_all(&subdir).unwrap();
        std::os::unix::fs::symlink(&root, checkout.join("outside")).unwrap();
        let dir = Dir::parse(checkout.to_str().unwrap()).unwrap();
        let target = crate::trust::TrustTarget::worktree(dir.clone());
        let trust = |args: &[&str]| {
            let args = args.iter().map(|s| (*s).to_owned()).collect::<Vec<_>>();
            worktree_trust_arg(&target, &args)
        };

        let sub = subdir.file_name().unwrap().to_str().unwrap();
        for (args, expected) in [
            (vec!["--", "--remote"], &checkout),
            (vec!["resume", OLDER, "--cd", sub], &subdir),
        ] {
            let arg = trust(&args).unwrap();
            assert!(is_worktree_trust_arg(&arg));
            let table: toml::Table = arg.strip_prefix("-c=").unwrap().parse().unwrap();
            let projects = table["projects"].as_table().unwrap();
            assert_eq!(projects.len(), 1);
            assert_eq!(
                projects[expected.to_str().unwrap()]["trust_level"].as_str(),
                Some("trusted")
            );
        }
        for args in [
            &["exec", "--json"][..],
            &["--remote=unix:///tmp/remote"],
            &["--worktree"],
            &["-C", ".."],
            &["--cd=outside"],
        ] {
            assert_eq!(trust(args), None, "{args:?}");
        }
        assert_eq!(
            worktree_trust_arg(&crate::trust::TrustTarget::standalone(dir), &[]),
            None
        );
    }

    #[test]
    fn non_interactive_codex_subcommands_are_excluded_from_tui_discovery() {
        let words = |args: &[&str]| args.iter().map(|s| (*s).to_owned()).collect::<Vec<_>>();
        assert!(!is_non_interactive_codex(&words(&[])));
        assert!(!is_non_interactive_codex(&words(&["--", "exec"])));
        assert!(!is_non_interactive_codex(&words(&[
            "-m", "gpt-5", "resume", OLDER,
        ])));
        assert!(is_non_interactive_codex(&words(&[
            "exec", "--json", "--", "review",
        ])));
        assert!(is_non_interactive_codex(&words(&[
            "-c",
            "web_search=\"disabled\"",
            "e",
            "resume",
            OLDER,
        ])));
        assert!(is_non_interactive_codex(&words(&[
            "--sandbox",
            "read-only",
            "review",
        ])));
    }
}

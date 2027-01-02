pub mod apns;
pub mod config;
pub mod push;
pub mod queue;
pub mod schedule;
pub mod store;
pub use crate::tz;

use std::fmt;
use std::fs::{self, File};
use std::io::{self, Read as _};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::{self, Receiver, RecvTimeoutError, SyncSender, TrySendError};
use std::sync::{Arc, Condvar, Mutex, PoisonError};
use std::thread;
use std::time::{Duration, SystemTime};

use lune_domain::agent::Harness;
use lune_domain::mux::TerminalKey;
use lune_domain::projects::{Argv, Dir};
use lune_protocol::agent_status::AgentStatus;
use lune_protocol::machine::MachineId;
use lune_protocol::talk::BriefError;
use lune_protocol::telemetry::parse_rfc3339_utc;
use tokio::sync::oneshot;

use crate::answers;
use crate::asks::{self, AskMode, CommandHarness, SessionModes};
use crate::core;
use crate::journal::{self, Kind, Noted, SubscriberId};
use crate::log;
use crate::program::Wanted;
use crate::state;
use crate::tasks;
use crate::transcripts::{self, SessionId};
use crate::watch::Troubles;

use crate::notifications;
use crate::push_devices::PushDeviceStore;
use crate::stamp::Stamp;
use apns::ApnsTransport;
use config::CachedConfig;
use push::{NoopTransport, PushDeduper, PushTransport};
use schedule::{BriefFinish, BriefTrigger, Now, Scheduler};
use store::{PreparedBrief, ProactiveStore, load_brief, save_brief};

pub use schedule::AWAY;

pub const FOLDER: &str = "Talk";

pub const SKILL: &str = include_str!("../../../../skills/lune-talk/SKILL.md");

pub const BRIEF: &str = "brief me";

const SESSION: &str = "session";
const LAST_TALK: &str = "last-talk";
const SPEAKS: &str = "speaks";
const INTERRUPTS: &str = "interrupt";

const KEPT_BYTES_MAX: u64 = 128;
const PROJECTS_LOOKED_MAX: usize = 4096;
const PI_SESSIONS_LOOKED_MAX: usize = 1 << 16;
const UUID_BYTES: usize = 36;
const DIGITS: &[u8; 16] = b"0123456789abcdef";

const CHANNEL_CAP: usize = 128;
const DRAIN_MAX: usize = 64;
const TICK: Duration = Duration::from_secs(2);
const TRANSCRIPT_FALLBACK_CHARS_MAX: usize = 16_000;

const MEMORY: &str = "\
# Talk

This is lune's Talk: one lasting conversation with the user about the work lune
runs for them. lune made this folder and keeps it: it holds no project.

Follow the lune-talk skill on every turn, and the lune skill for the `lune`
commands. When the user's first words are \"brief me\", give the brief as the
lune-talk skill says.
";

const SETTINGS: &str = r#"{
  "permissions": {
    "allow": [
      "Bash(lune talk)",
      "Bash(lune talk queue)",
      "Bash(lune talk --briefed)",
      "Bash(lune journal:*)",
      "Bash(lune needs)",
      "Bash(lune needs --json)",
      "Bash(lune flow list:*)",
      "Bash(lune flow status:*)",
      "Bash(lune agents:*)",
      "Bash(gh pr list:*)",
      "Bash(gh pr view:*)",
      "Bash(gh pr checks:*)",
      "Bash(gh search prs:*)",
      "Bash(gh search issues:*)",
      "Bash(gh issue view:*)",
      "Bash(gh issue list:*)",
      "Bash(timeout 60 agy usage:*)",
      "Bash(agy usage:*)",
      "Bash(df:*)"
    ]
  },
  "hooks": {
    "UserPromptSubmit": [
      {
        "hooks": [
          {
            "type": "command",
            "command": "lune talk --asked || true"
          }
        ]
      }
    ],
    "Stop": [
      {
        "hooks": [
          {
            "type": "command",
            "command": "lune talk --answered"
          }
        ]
      }
    ]
  }
}
"#;

const _: () = assert!(AWAY.as_secs() > 0);
const _: () = assert!(KEPT_BYTES_MAX as usize > UUID_BYTES);
const _: () = assert!(PROJECTS_LOOKED_MAX > 0);
const _: () = assert!(PI_SESSIONS_LOOKED_MAX >= PROJECTS_LOOKED_MAX);
const _: () = assert!(SKILL.len() > "---\nname: lune-talk\n".len());
const _: () = assert!(CHANNEL_CAP > 0);
const _: () = assert!(DRAIN_MAX > 0);
const _: () = assert!(!TICK.is_zero());

fn marked(path: &Path) -> io::Result<bool> {
    match fs::metadata(path) {
        Ok(_) => Ok(true),
        Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(false),
        Err(error) => Err(error),
    }
}

fn mark(root: &Path, name: &str, marked: bool) -> io::Result<()> {
    let path = root.join(name);
    if marked {
        fs::create_dir_all(root)?;
        return fs::write(path, "");
    }
    match fs::remove_file(path) {
        Ok(()) => Ok(()),
        Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(()),
        Err(error) => Err(error),
    }
}

pub fn folder() -> Result<PathBuf, String> {
    let folder =
        state::path(FOLDER).map_err(|unset| format!("lune has no Talk folder: {unset}"))?;
    Ok(resolved(&folder))
}

#[must_use]
pub fn resolved(folder: &Path) -> PathBuf {
    assert!(folder.is_absolute(), "lune's state folder is absolute");
    for there in folder.ancestors() {
        let Ok(real) = fs::canonicalize(there) else {
            continue;
        };
        let below = folder
            .strip_prefix(there)
            .expect("an ancestor of a path begins it");
        if below.as_os_str().is_empty() {
            return real;
        }
        return real.join(below);
    }
    folder.to_owned()
}

pub fn dir() -> Result<Dir, String> {
    let folder = folder()?;
    let utf8 = folder
        .to_str()
        .ok_or_else(|| format!("the Talk folder {} is not UTF-8", folder.display()))?;
    Dir::parse(utf8)
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Session(String);

impl Session {
    #[must_use]
    pub fn parse(text: &str) -> Option<Session> {
        let bytes = text.as_bytes();
        if bytes.len() != UUID_BYTES {
            return None;
        }
        let dashed = |at: usize| matches!(at, 8 | 13 | 18 | 23);
        let fits = bytes.iter().enumerate().all(|(at, byte)| {
            if dashed(at) {
                *byte == b'-'
            } else {
                byte.is_ascii_digit() || (b'a'..=b'f').contains(byte)
            }
        });
        fits.then(|| Session(text.to_owned()))
    }

    #[must_use]
    pub fn of_bytes(mut bytes: [u8; 16]) -> Session {
        bytes[6] = (bytes[6] & 0x0f) | 0x40;
        bytes[8] = (bytes[8] & 0x3f) | 0x80;
        let hex: String = bytes
            .iter()
            .flat_map(|byte| {
                [
                    DIGITS[usize::from(byte >> 4)],
                    DIGITS[usize::from(byte & 0x0f)],
                ]
            })
            .map(char::from)
            .collect();
        let text = format!(
            "{}-{}-{}-{}-{}",
            &hex[0..8],
            &hex[8..12],
            &hex[12..16],
            &hex[16..20],
            &hex[20..32]
        );
        let session = Session::parse(&text).expect("a v4 uuid spelled in hex parses");
        assert_eq!(session.0.len(), UUID_BYTES);
        session
    }

    fn drawn() -> io::Result<Session> {
        let mut bytes = [0u8; 16];
        File::open("/dev/urandom")?.read_exact(&mut bytes)?;
        Ok(Session::of_bytes(bytes))
    }

    #[must_use]
    pub fn as_str(&self) -> &str {
        &self.0
    }
}

impl fmt::Display for Session {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.as_str())
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Asked {
    Open,
    Fresh,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Starts {
    Resumed(Session),
    Fresh {
        session: Session,
        before: Option<Seed>,
    },
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Seed {
    pub session: Session,
    pub transcript: PathBuf,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Opening {
    pub starts: Starts,
    pub brief: bool,
}

pub fn harness_for(override_runner: Option<Harness>) -> Result<CommandHarness, String> {
    match override_runner {
        None => Ok(CommandHarness::ClaudeCode),
        Some(harness) => CommandHarness::for_talk(harness),
    }
}

impl Opening {
    #[must_use]
    pub fn argv(&self, harness: CommandHarness) -> Argv {
        let mut words = vec![harness.harness().program().to_owned()];
        match (harness, &self.starts) {
            (CommandHarness::ClaudeCode, Starts::Resumed(session)) => {
                words.extend(["--resume".to_owned(), session.to_string()]);
            }
            (CommandHarness::Pi, Starts::Resumed(session)) => {
                words.extend(["--session".to_owned(), session.to_string()]);
            }
            (CommandHarness::ClaudeCode | CommandHarness::Pi, Starts::Fresh { session, .. }) => {
                words.extend(["--session-id".to_owned(), session.to_string()]);
            }
        }
        if let Some(prompt) = self.prompt() {
            words.extend(["--".to_owned(), prompt]);
        }
        assert_eq!(words[0], harness.harness().program());
        assert!(
            words.len() >= 3,
            "Talk command holds program, session flag, and id"
        );
        Argv::parse(words).expect("Talk's command is a command line")
    }

    fn prompt(&self) -> Option<String> {
        let seed = match &self.starts {
            Starts::Fresh {
                before: Some(seed), ..
            } => Some(format!(
                "Talk starts afresh. The last session's transcript is {}: read its last \
                 400 lines, and say in a few lines what was still open there.",
                seed.transcript.display()
            )),
            Starts::Fresh { before: None, .. } | Starts::Resumed(_) => None,
        };
        match (seed, self.brief) {
            (None, false) => None,
            (None, true) => Some(BRIEF.to_owned()),
            (Some(seed), false) => Some(seed),
            (Some(seed), true) => Some(format!("{seed} Then {BRIEF}.")),
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum HeadlessSession {
    Resumed(Session),
    Fresh(Session),
}

impl HeadlessSession {
    #[must_use]
    pub fn session(&self) -> &Session {
        match self {
            HeadlessSession::Resumed(session) | HeadlessSession::Fresh(session) => session,
        }
    }
}

pub struct Folder {
    root: PathBuf,
}

impl Folder {
    #[must_use]
    pub fn at(root: PathBuf) -> Folder {
        Folder { root }
    }

    #[must_use]
    pub fn root(&self) -> &Path {
        &self.root
    }

    pub fn prepare(&self) -> io::Result<()> {
        let claude_skills = self.root.join(".claude").join("skills");
        written(&claude_skills.join("lune-talk").join("SKILL.md"), SKILL)?;
        written(
            &claude_skills.join("lune").join("SKILL.md"),
            crate::asks::SKILL,
        )?;
        written(&self.root.join(".claude").join("settings.json"), SETTINGS)?;
        written(&self.root.join("CLAUDE.md"), MEMORY)?;
        let pi_skills = self.root.join(".pi").join("skills");
        written(&pi_skills.join("lune-talk").join("SKILL.md"), SKILL)?;
        written(&pi_skills.join("lune").join("SKILL.md"), crate::asks::SKILL)?;
        written(&self.root.join("AGENTS.md"), MEMORY)?;
        Ok(())
    }

    pub fn session(&self) -> io::Result<Option<Session>> {
        Ok(kept(&self.root.join(SESSION))?.and_then(|text| Session::parse(&text)))
    }

    pub fn last_talk(&self) -> io::Result<Option<SystemTime>> {
        Ok(kept(&self.root.join(LAST_TALK))?.and_then(|text| {
            let seconds = parse_rfc3339_utc(&text)?;
            let Some((_, fraction)) = text.trim_end_matches(['Z', 'z']).split_once('.') else {
                return Some(seconds);
            };
            let millis = fraction
                .bytes()
                .take(3)
                .zip([100, 10, 1])
                .map(|(digit, weight)| u64::from(digit - b'0') * weight)
                .sum();
            seconds.checked_add(Duration::from_millis(millis))
        }))
    }

    pub fn briefed(&self, at: SystemTime) -> io::Result<String> {
        let stamp = log::utc(at);
        fs::create_dir_all(&self.root)?;
        fs::write(self.root.join(LAST_TALK), format!("{stamp}\n"))?;
        Ok(stamp)
    }

    pub fn speaks(&self) -> io::Result<bool> {
        marked(&self.root.join(SPEAKS))
    }

    pub fn speak(&self, speaks: bool) -> io::Result<()> {
        mark(&self.root, SPEAKS, speaks)
    }

    pub fn speak_otherwise(&self) -> io::Result<bool> {
        let speaks = !self.speaks()?;
        self.speak(speaks)?;
        Ok(speaks)
    }

    pub fn interrupts(&self, default: bool) -> io::Result<bool> {
        match kept(&self.root.join(INTERRUPTS))?.as_deref() {
            Some("yes") => Ok(true),
            Some("no") => Ok(false),
            _ => Ok(default),
        }
    }

    pub fn set_interrupts(&self, interrupts: bool) -> io::Result<()> {
        fs::create_dir_all(&self.root)?;
        let value = if interrupts { "yes\n" } else { "no\n" };
        fs::write(self.root.join(INTERRUPTS), value)
    }

    pub fn interrupt_otherwise(&self, default: bool) -> io::Result<bool> {
        let interrupts = !self.interrupts(default)?;
        self.set_interrupts(interrupts)?;
        Ok(interrupts)
    }

    pub fn away(&self, now: SystemTime) -> io::Result<bool> {
        let last = self.last_talk()?;
        Ok(last.is_none_or(|at| now.duration_since(at).is_ok_and(|away| away >= AWAY)))
    }

    pub fn opening(
        &self,
        asked: Asked,
        now: SystemTime,
        transcript_of: impl Fn(&Session) -> Option<PathBuf>,
    ) -> io::Result<Opening> {
        let brief = self.away(now)?;
        let kept = self.session()?;
        if asked == Asked::Open
            && let Some(session) = kept.as_ref().filter(|it| transcript_of(it).is_some())
        {
            return Ok(Opening {
                starts: Starts::Resumed(session.clone()),
                brief,
            });
        }
        let before = match asked {
            Asked::Fresh => kept.and_then(|session| {
                let transcript = transcript_of(&session)?;
                Some(Seed {
                    session,
                    transcript,
                })
            }),
            Asked::Open => None,
        };
        let session = Session::drawn()?;
        fs::create_dir_all(&self.root)?;
        fs::write(self.root.join(SESSION), format!("{session}\n"))?;
        Ok(Opening {
            starts: Starts::Fresh { session, before },
            brief,
        })
    }

    pub fn resolve_headless_session(
        &self,
        transcript_of: impl Fn(&Session) -> Option<PathBuf>,
    ) -> io::Result<HeadlessSession> {
        if let Some(session) = self.session()? {
            if transcript_of(&session).is_some() {
                return Ok(HeadlessSession::Resumed(session));
            }
            return Ok(HeadlessSession::Fresh(session));
        }
        let session = Session::drawn()?;
        fs::create_dir_all(&self.root)?;
        fs::write(self.root.join(SESSION), format!("{session}\n"))?;
        Ok(HeadlessSession::Fresh(session))
    }
}

fn written(path: &Path, text: &str) -> io::Result<()> {
    match fs::read_to_string(path) {
        Ok(there) if there == text => return Ok(()),
        Ok(_) => {}
        Err(error) if error.kind() == io::ErrorKind::NotFound => {}
        Err(error) => return Err(error),
    }
    if let Some(parent) = path.parent() {
        fs::create_dir_all(parent)?;
    }
    fs::write(path, text)
}

fn kept(path: &Path) -> io::Result<Option<String>> {
    let file = match File::open(path) {
        Ok(file) => file,
        Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(None),
        Err(error) => return Err(error),
    };
    let mut text = String::new();
    file.take(KEPT_BYTES_MAX).read_to_string(&mut text)?;
    Ok(Some(text.trim().to_owned()))
}

#[derive(Clone, Debug, PartialEq, Eq)]
struct TalkTranscript {
    harness: CommandHarness,
    path: PathBuf,
}

fn pick_transcript(claude: Option<PathBuf>, pi: Option<PathBuf>) -> Option<TalkTranscript> {
    match (claude, pi) {
        (Some(path), None) => Some(TalkTranscript {
            harness: CommandHarness::ClaudeCode,
            path,
        }),
        (None, Some(path)) => Some(TalkTranscript {
            harness: CommandHarness::Pi,
            path,
        }),
        (None, None) => None,
        (Some(claude), Some(pi)) => {
            let claude_at = fs::metadata(&claude).and_then(|meta| meta.modified()).ok();
            let pi_at = fs::metadata(&pi).and_then(|meta| meta.modified()).ok();
            if pi_at > claude_at {
                Some(TalkTranscript {
                    harness: CommandHarness::Pi,
                    path: pi,
                })
            } else {
                Some(TalkTranscript {
                    harness: CommandHarness::ClaudeCode,
                    path: claude,
                })
            }
        }
    }
}

fn transcript_with_harness(session: &Session) -> Option<TalkTranscript> {
    pick_transcript(
        transcript_for(CommandHarness::ClaudeCode, session),
        transcript_for(CommandHarness::Pi, session),
    )
}

fn read_transcript_last_said(found: &TalkTranscript) -> Option<String> {
    let read = match found.harness {
        CommandHarness::ClaudeCode => {
            transcripts::last_said(&found.path, TRANSCRIPT_FALLBACK_CHARS_MAX)
        }
        CommandHarness::Pi => transcripts::pi_last_said(&found.path, TRANSCRIPT_FALLBACK_CHARS_MAX),
    };
    read.ok().flatten()
}

#[must_use]
pub fn transcript(session: &Session) -> Option<PathBuf> {
    transcript_with_harness(session).map(|found| found.path)
}

#[must_use]
pub fn transcript_for(harness: CommandHarness, session: &Session) -> Option<PathBuf> {
    match harness {
        CommandHarness::ClaudeCode => {
            let claude = crate::claude::folder()?;
            transcript_in(&claude.as_path().join("projects"), session)
        }
        CommandHarness::Pi => {
            let sessions = crate::pi::sessions_folder()?;
            pi_transcript_in(sessions.as_path(), session)
        }
    }
}

#[must_use]
pub fn transcript_in(projects: &Path, session: &Session) -> Option<PathBuf> {
    let file = format!("{session}.jsonl");
    let entries = fs::read_dir(projects).ok()?;
    entries
        .take(PROJECTS_LOOKED_MAX)
        .filter_map(Result::ok)
        .map(|entry| entry.path().join(&file))
        .find(|path| path.is_file())
}

#[must_use]
pub fn pi_transcript_in(sessions: &Path, session: &Session) -> Option<PathBuf> {
    let entries = fs::read_dir(sessions).ok()?;
    let mut looked = 0usize;
    for entry in entries.filter_map(Result::ok) {
        if looked >= PI_SESSIONS_LOOKED_MAX {
            return None;
        }
        looked += 1;
        let path = entry.path();
        if path.is_file() {
            if is_pi_session_file(&path, session) {
                assert!(looked <= PI_SESSIONS_LOOKED_MAX);
                return Some(path);
            }
            continue;
        }
        if !path.is_dir() {
            continue;
        }
        let Ok(children) = fs::read_dir(&path) else {
            continue;
        };
        for child in children.filter_map(Result::ok) {
            if looked >= PI_SESSIONS_LOOKED_MAX {
                return None;
            }
            looked += 1;
            let file = child.path();
            if file.is_file() && is_pi_session_file(&file, session) {
                assert!(looked <= PI_SESSIONS_LOOKED_MAX);
                return Some(file);
            }
        }
    }
    assert!(looked <= PI_SESSIONS_LOOKED_MAX);
    None
}

fn is_pi_session_file(path: &Path, session: &Session) -> bool {
    let Some(name) = path.file_name().and_then(|name| name.to_str()) else {
        return false;
    };
    let Some(stem) = name.strip_suffix(".jsonl") else {
        return false;
    };
    if stem == session.as_str() {
        return true;
    }
    stem.rsplit_once('_')
        .is_some_and(|(stamp, id)| !stamp.is_empty() && id == session.as_str())
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum TalkViewAgent {
    None,
    Shell,
    Known {
        status: AgentStatus,
        harness: Harness,
    },
    Unknown {
        status: AgentStatus,
    },
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct TalkViewFact {
    pub key: TerminalKey,
    pub agent: TalkViewAgent,
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct BriefSnapshot {
    pub session: Option<String>,
    pub briefed_at: Option<SystemTime>,
    pub brief: Option<String>,
    pub preparing: bool,
    pub error: Option<BriefError>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum BriefOutcome {
    Prepared,
    DeliveredToLiveView,
    Deferred,
}

#[derive(Default)]
pub struct TurnGate {
    busy: Mutex<bool>,
    ready: Condvar,
}

pub struct TurnGateGuard {
    gate: Arc<TurnGate>,
}

impl Drop for TurnGateGuard {
    fn drop(&mut self) {
        let mut busy = self
            .gate
            .busy
            .lock()
            .unwrap_or_else(PoisonError::into_inner);
        assert!(*busy, "TurnGateGuard always releases a busy gate");
        *busy = false;
        self.gate.ready.notify_one();
    }
}

impl TurnGate {
    pub(crate) fn acquire(self: &Arc<Self>, wanted: &Wanted) -> Option<TurnGateGuard> {
        let wake_gate = Arc::clone(self);
        let _watch = wanted.on_give_up(move || {
            let _lock = wake_gate
                .busy
                .lock()
                .unwrap_or_else(PoisonError::into_inner);
            wake_gate.ready.notify_all();
        });
        let mut busy = self.busy.lock().unwrap_or_else(PoisonError::into_inner);
        while *busy {
            if !wanted.still() {
                return None;
            }
            busy = self
                .ready
                .wait(busy)
                .unwrap_or_else(PoisonError::into_inner);
        }
        if !wanted.still() {
            return None;
        }
        *busy = true;
        drop(busy);
        Some(TurnGateGuard {
            gate: Arc::clone(self),
        })
    }

    pub(crate) fn lock(self: &Arc<Self>) -> TurnGateGuard {
        self.acquire(&Wanted::always())
            .expect("Wanted::always never cancels")
    }
}

enum Command {
    PhoneOpened {
        at: SystemTime,
    },
    UserInput {
        at: SystemTime,
    },
    JournalEvent(Box<Noted>),
    BriefFinished {
        trigger: BriefTrigger,
        at: SystemTime,
        result: Result<BriefOutcome, String>,
    },
    GetBrief {
        retry_failed: bool,
        answer: oneshot::Sender<BriefSnapshot>,
    },
    Stop,
}

struct StopGuard {
    stopped: Arc<AtomicBool>,
    tx: SyncSender<Command>,
}

impl Drop for StopGuard {
    fn drop(&mut self) {
        self.stopped.store(true, Ordering::Release);
        let _ = self.tx.try_send(Command::Stop);
    }
}

#[derive(Clone)]
pub struct TalkHandle {
    tx: SyncSender<Command>,
    turn_gate: Arc<TurnGate>,
    preparing: Arc<AtomicBool>,
    talk_root: Option<PathBuf>,
    _stop: Arc<StopGuard>,
}

impl TalkHandle {
    pub fn start(
        core: SyncSender<core::Command>,
        projects_kept: bool,
        ask_sessions: Arc<SessionModes>,
    ) -> io::Result<TalkHandle> {
        Self::start_with_push_devices(
            core,
            projects_kept,
            ask_sessions,
            Arc::new(PushDeviceStore::in_memory()),
            None,
            None,
        )
    }

    pub fn start_with_push_devices(
        core: SyncSender<core::Command>,
        projects_kept: bool,
        ask_sessions: Arc<SessionModes>,
        push_devices: Arc<PushDeviceStore>,
        machine_id: Option<MachineId>,
        devices_file: Option<PathBuf>,
    ) -> io::Result<TalkHandle> {
        let transport = if projects_kept {
            build_push_transport(push_devices, machine_id, devices_file)
        } else {
            Arc::new(NoopTransport)
        };
        Self::start_with_transport(core, projects_kept, ask_sessions, transport)
    }

    pub fn start_with_transport(
        core: SyncSender<core::Command>,
        projects_kept: bool,
        ask_sessions: Arc<SessionModes>,
        transport: Arc<dyn PushTransport>,
    ) -> io::Result<TalkHandle> {
        Self::start_inner(core, projects_kept, ask_sessions, None, true, transport)
    }

    #[cfg(test)]
    fn start_in_dir(
        core: SyncSender<core::Command>,
        talk_root: PathBuf,
        transport: Arc<dyn PushTransport>,
    ) -> io::Result<TalkHandle> {
        Self::start_inner(
            core,
            true,
            Arc::new(SessionModes::in_memory()),
            Some(talk_root),
            false,
            transport,
        )
    }

    fn start_inner(
        core: SyncSender<core::Command>,
        projects_kept: bool,
        ask_sessions: Arc<SessionModes>,
        root_override: Option<PathBuf>,
        subscribe_journal: bool,
        transport: Arc<dyn PushTransport>,
    ) -> io::Result<TalkHandle> {
        let (tx, rx) = mpsc::sync_channel(CHANNEL_CAP);
        let turn_gate = Arc::new(TurnGate::default());
        let preparing = Arc::new(AtomicBool::new(false));
        let stopped = Arc::new(AtomicBool::new(false));

        if subscribe_journal {
            let journal_tx = tx.clone();
            journal::subscribe(SubscriberId::Talk, move |noted, _| {
                if !is_push_journal_kind(noted.kind) {
                    return;
                }
                match journal_tx.try_send(Command::JournalEvent(Box::new(noted.clone()))) {
                    Ok(()) | Err(TrySendError::Disconnected(_)) => {}
                    Err(TrySendError::Full(_)) => {
                        log::say("talk: journal channel full; dropped pause event");
                    }
                }
            });
        }

        let self_tx = tx.clone();
        let actor_gate = Arc::clone(&turn_gate);
        let actor_preparing = Arc::clone(&preparing);
        let actor_stopped = Arc::clone(&stopped);
        let handle_root = root_override.clone();
        thread::Builder::new()
            .name("talk".to_owned())
            .spawn(move || {
                let talk_root = root_override.or_else(|| folder().ok());
                let (store, warning) = ProactiveStore::open(talk_root.as_deref(), projects_kept);
                if let Some(why) = warning {
                    log::say(&format!("talk: {why}"));
                }
                let stored = store.state().clone();
                let mut scheduler = Scheduler::new(stored.scheduler, SystemTime::now());
                let mut last_talk = CachedLastTalk::default();
                if let Some(root) = talk_root.as_deref() {
                    last_talk.renew(root);
                    scheduler.sync_last_brief(last_talk.at);
                }
                let deduper = PushDeduper::from_notified(stored.notified_causes);
                let mut actor = Actor {
                    core,
                    self_tx,
                    turn_gate: actor_gate,
                    preparing: actor_preparing,
                    stopped: actor_stopped,
                    ask_sessions,
                    projects_kept,
                    talk_root,
                    last_talk,
                    store,
                    scheduler,
                    deduper,
                    transport,
                    config: CachedConfig::default(),
                    troubles: Troubles::default(),
                };
                actor.run(&rx);
            })?;

        let stop = Arc::new(StopGuard {
            stopped,
            tx: tx.clone(),
        });
        Ok(TalkHandle {
            tx,
            turn_gate,
            preparing,
            talk_root: handle_root,
            _stop: stop,
        })
    }

    #[cfg(test)]
    #[must_use]
    pub fn disconnected() -> TalkHandle {
        let (tx, _rx) = mpsc::sync_channel(1);
        let stop = Arc::new(StopGuard {
            stopped: Arc::new(AtomicBool::new(true)),
            tx: tx.clone(),
        });
        TalkHandle {
            tx,
            turn_gate: Arc::new(TurnGate::default()),
            preparing: Arc::new(AtomicBool::new(false)),
            talk_root: None,
            _stop: stop,
        }
    }

    #[must_use]
    pub fn turn_gate(&self) -> Arc<TurnGate> {
        Arc::clone(&self.turn_gate)
    }

    pub fn phone_opened(&self, at: SystemTime) {
        match self.tx.try_send(Command::PhoneOpened { at }) {
            Ok(()) | Err(TrySendError::Disconnected(_) | TrySendError::Full(_)) => {}
        }
    }

    pub fn user_input(&self, at: SystemTime) {
        match self.tx.try_send(Command::UserInput { at }) {
            Ok(()) | Err(TrySendError::Disconnected(_) | TrySendError::Full(_)) => {}
        }
    }

    pub async fn brief(&self) -> BriefSnapshot {
        self.get_brief(false).await
    }

    pub(crate) async fn get_brief(&self, retry_failed: bool) -> BriefSnapshot {
        let (tx, rx) = oneshot::channel();
        let fallback = || {
            let preparing = self.preparing.load(Ordering::Relaxed);
            let mut snapshot = match self.talk_root.as_deref() {
                Some(root) => read_brief_snapshot_in(root, preparing),
                None => read_brief_snapshot(preparing),
            };
            if !preparing {
                snapshot.error = Some(BriefError::for_failure(
                    "Talk is unavailable. Try again shortly.",
                ));
            }
            snapshot
        };
        if self
            .tx
            .try_send(Command::GetBrief {
                retry_failed,
                answer: tx,
            })
            .is_err()
        {
            return fallback();
        }
        rx.await.unwrap_or_else(|_| fallback())
    }
}

const fn is_push_journal_kind(kind: Kind) -> bool {
    matches!(
        kind,
        Kind::FlowPaused
            | Kind::FlowStarted
            | Kind::FlowLanded
            | Kind::FlowDone
            | Kind::FlowAborted
            | Kind::StepStarted
            | Kind::AgentWaiting
            | Kind::AgentStoppedWaiting
            | Kind::AgentEnded
    )
}

fn build_push_transport(
    push_devices: Arc<PushDeviceStore>,
    machine_id: Option<MachineId>,
    devices_file: Option<PathBuf>,
) -> Arc<dyn PushTransport> {
    let loaded = notifications::load();
    for warning in &loaded.warnings {
        log::say(&format!("notifications config: {warning}"));
    }
    let Some(apns_config) = loaded.config.apns.as_ref() else {
        return Arc::new(NoopTransport);
    };
    let Some(devices_file) = devices_file else {
        log::say("apns: tailnet devices allowlist unavailable; falling back to NoopTransport");
        return Arc::new(NoopTransport);
    };
    let Ok(runtime) = tokio::runtime::Handle::try_current() else {
        log::say("apns: no tokio runtime available; falling back to NoopTransport");
        return Arc::new(NoopTransport);
    };
    let machine_name = local_machine_name();
    match ApnsTransport::new(
        apns_config,
        push_devices,
        devices_file,
        machine_name,
        machine_id,
        runtime,
    ) {
        Ok(transport) => {
            log::say(&format!(
                "apns: direct push transport enabled (default bundle {})",
                apns_config.bundle_id
            ));
            Arc::new(transport)
        }
        Err(why) => {
            log::say(&format!(
                "apns: not configured ({why}); falling back to NoopTransport"
            ));
            Arc::new(NoopTransport)
        }
    }
}

fn local_machine_name() -> Option<String> {
    let uname = rustix::system::uname();
    let raw = uname.nodename().to_str().ok()?.trim();
    let short = raw.split('.').next()?.trim();
    (!short.is_empty()).then(|| short.to_owned())
}

#[derive(Default)]
struct CachedLastTalk {
    stamp: Stamp,
    at: Option<SystemTime>,
}

impl CachedLastTalk {
    fn renew(&mut self, root: &Path) -> bool {
        if !self.stamp.renew(&root.join(LAST_TALK)) {
            return false;
        }
        match Folder::at(root.to_owned()).last_talk() {
            Ok(at) => self.at = at,
            Err(_) => *self = CachedLastTalk::default(),
        }
        true
    }
}

struct Actor {
    core: SyncSender<core::Command>,
    self_tx: SyncSender<Command>,
    turn_gate: Arc<TurnGate>,
    preparing: Arc<AtomicBool>,
    stopped: Arc<AtomicBool>,
    ask_sessions: Arc<SessionModes>,
    projects_kept: bool,
    talk_root: Option<PathBuf>,
    last_talk: CachedLastTalk,
    store: ProactiveStore,
    scheduler: Scheduler,
    deduper: PushDeduper,
    transport: Arc<dyn PushTransport>,
    config: CachedConfig,
    troubles: Troubles,
}

impl Actor {
    fn run(&mut self, rx: &Receiver<Command>) {
        self.tick();
        while !self.stopped.load(Ordering::Acquire) {
            match rx.recv_timeout(TICK) {
                Ok(command) => {
                    if !self.handle(command) {
                        return;
                    }
                    for _ in 0..DRAIN_MAX {
                        let Ok(next) = rx.try_recv() else {
                            break;
                        };
                        if !self.handle(next) {
                            return;
                        }
                    }
                    self.tick();
                }
                Err(RecvTimeoutError::Timeout) => {
                    if self.stopped.load(Ordering::Acquire) {
                        return;
                    }
                    self.tick();
                }
                Err(RecvTimeoutError::Disconnected) => return,
            }
        }
    }

    fn handle(&mut self, command: Command) -> bool {
        match command {
            Command::Stop => return false,
            Command::PhoneOpened { at } => {
                if !self.projects_kept {
                    return true;
                }
                self.sync_external_last_talk();
                let now = wall_now(at);
                if let Some(trigger) = self.scheduler.on_phone_opened(now) {
                    self.start_brief(trigger);
                }
                self.persist();
            }
            Command::UserInput { at } => {
                if !self.projects_kept {
                    return true;
                }
                self.sync_external_last_talk();
                let now = wall_now(at);
                if let Some(trigger) = self.scheduler.on_user_input(now) {
                    self.start_brief(trigger);
                }
                self.persist();
            }
            Command::JournalEvent(noted) => {
                if !self.projects_kept {
                    return true;
                }
                if let Some(notice) = self.deduper.on_event(&noted)
                    && let Err(why) = self.transport.send(&notice)
                {
                    self.deduper.forget(&notice.cause);
                    self.troubles.say(format!("talk push failed: {why}"));
                }
                self.persist();
            }
            Command::BriefFinished {
                trigger,
                at,
                result,
            } => {
                let finish = match result {
                    Ok(BriefOutcome::Prepared | BriefOutcome::DeliveredToLiveView) => {
                        BriefFinish::Completed
                    }
                    Ok(BriefOutcome::Deferred) => BriefFinish::Deferred,
                    Err(why) => {
                        self.troubles.say(format!(
                            "talk proactive brief ({}) failed: {why}",
                            trigger.label()
                        ));
                        BriefFinish::Failed(BriefError::for_failure(&why))
                    }
                };
                self.scheduler.on_brief_finished(trigger, at, finish);
                self.preparing
                    .store(self.scheduler.is_preparing(), Ordering::Relaxed);
                self.persist();
            }
            Command::GetBrief {
                retry_failed,
                answer,
            } => {
                let preparing = self.scheduler.is_preparing();
                let mut snapshot = match self.talk_root.as_deref() {
                    Some(root) => read_brief_snapshot_in(root, preparing),
                    None => read_brief_snapshot(preparing),
                };
                if self.scheduler.brief_error().is_some() {
                    self.sync_external_last_talk();
                    if retry_failed
                        && self.projects_kept
                        && let Some(trigger) = self.scheduler.retry_failed()
                    {
                        self.start_brief(trigger);
                        snapshot.preparing = true;
                    }
                    snapshot.error = self.scheduler.brief_error().cloned();
                }
                let _ = answer.send(snapshot);
            }
        }
        true
    }

    fn tick(&mut self) {
        if !self.projects_kept {
            return;
        }
        let brief_at = {
            let cfg = self.config.current();
            for warning in cfg.warnings() {
                self.troubles.say(format!("talk config: {warning}"));
            }
            cfg.brief_at
        };
        self.sync_external_last_talk();
        let now = wall_now(SystemTime::now());
        if let Some(trigger) = self.scheduler.tick(now, brief_at) {
            self.start_brief(trigger);
        }
        self.persist();
        self.troubles.done();
    }

    fn sync_external_last_talk(&mut self) -> bool {
        if self.talk_root.is_none() {
            self.talk_root = folder().ok();
        }
        let Some(root) = self.talk_root.as_deref() else {
            return false;
        };
        let reread = self.last_talk.renew(root);
        self.scheduler.sync_last_brief(self.last_talk.at);
        reread
    }

    fn start_brief(&mut self, trigger: BriefTrigger) {
        self.preparing.store(true, Ordering::Relaxed);
        let reply = self.self_tx.clone();
        let core = self.core.clone();
        let turn_gate = Arc::clone(&self.turn_gate);
        let ask_sessions = Arc::clone(&self.ask_sessions);
        let root_override = self.talk_root.clone();
        tasks::shared().spawn_blocking(move || {
            let mut guard = BriefReplyGuard {
                reply: Some(reply),
                trigger,
            };
            let result = prepare_brief(&core, &turn_gate, &ask_sessions, root_override.as_deref());
            guard.finish(result);
        });
    }

    fn persist(&mut self) {
        if let Err(why) = self
            .store
            .save(self.scheduler.state(), self.deduper.notified())
        {
            self.troubles
                .say(format!("talk proactive state not saved: {why}"));
        }
    }
}

struct BriefReplyGuard {
    reply: Option<SyncSender<Command>>,
    trigger: BriefTrigger,
}

impl BriefReplyGuard {
    fn finish(&mut self, result: Result<BriefOutcome, String>) {
        if let Some(reply) = self.reply.take() {
            let _ = reply.send(Command::BriefFinished {
                trigger: self.trigger,
                at: SystemTime::now(),
                result,
            });
        }
    }
}

impl Drop for BriefReplyGuard {
    fn drop(&mut self) {
        if let Some(reply) = self.reply.take() {
            let _ = reply.send(Command::BriefFinished {
                trigger: self.trigger,
                at: SystemTime::now(),
                result: Err("talk brief task exited unexpectedly".to_owned()),
            });
        }
    }
}

fn wall_now(utc: SystemTime) -> Now {
    Now {
        utc,
        local: tz::local_now(utc),
    }
}

fn prepare_brief(
    core: &SyncSender<core::Command>,
    turn_gate: &Arc<TurnGate>,
    ask_sessions: &SessionModes,
    root_override: Option<&Path>,
) -> Result<BriefOutcome, String> {
    let brief_harness = harness_for(crate::agent_defaults::prompt_runner());
    prepare_brief_with(
        core,
        turn_gate,
        ask_sessions,
        root_override,
        brief_harness,
        answers::deliver_prompt,
        asks::run_talk_brief_with,
    )
}

fn prepare_brief_with<D, R>(
    core: &SyncSender<core::Command>,
    turn_gate: &Arc<TurnGate>,
    ask_sessions: &SessionModes,
    root_override: Option<&Path>,
    brief_harness: Result<CommandHarness, String>,
    deliver: D,
    run_brief: R,
) -> Result<BriefOutcome, String>
where
    D: FnOnce(TerminalKey, Harness, &str) -> Result<(), answers::Unanswered>,
    R: FnOnce(&Folder, CommandHarness) -> Result<(Session, String), String>,
{
    let _guard = turn_gate.lock();
    let talk_dir = match root_override {
        Some(root) => {
            let utf8 = root
                .to_str()
                .ok_or_else(|| format!("the Talk folder {} is not UTF-8", root.display()))?;
            Dir::parse(utf8)?
        }
        None => dir()?,
    };
    let root = PathBuf::from(talk_dir.as_str());
    let talk_folder = Folder::at(root.clone());
    talk_folder
        .prepare()
        .map_err(|error| format!("Talk's folder {talk_dir}: {error}"))?;

    if let Some(view) = core::ask(core, |answer| core::Command::TalkView {
        dir: talk_dir.clone(),
        answer,
    })
    .flatten()
    {
        match view.agent {
            TalkViewAgent::Shell => {}
            TalkViewAgent::Known {
                status: AgentStatus::Done { .. } | AgentStatus::Idle | AgentStatus::Stopped,
                harness,
            } => {
                deliver(view.key, harness, BRIEF)
                    .map_err(|why| format!("live Talk view did not accept brief: {why}"))?;
                return Ok(BriefOutcome::DeliveredToLiveView);
            }
            TalkViewAgent::Known {
                status:
                    AgentStatus::Shell
                    | AgentStatus::Working
                    | AgentStatus::Blocked { .. }
                    | AgentStatus::Error { .. }
                    | AgentStatus::Other(_)
                    | AgentStatus::Unreported,
                ..
            }
            | TalkViewAgent::Unknown { .. }
            | TalkViewAgent::None => return Ok(BriefOutcome::Deferred),
        }
    }

    let brief_harness = brief_harness?;
    let (session, text) = run_brief(&talk_folder, brief_harness)?;
    if let Some(session_id) = SessionId::parse(session.as_str()) {
        ask_sessions.record(session_id, AskMode::Talk);
    }
    if text.trim().is_empty() {
        return Err("talk brief returned no text".to_owned());
    }
    let now = SystemTime::now();
    if let Err(error) = talk_folder.briefed(now) {
        log::say(&format!("talk: last-talk not stamped: {error}"));
    }
    let brief = PreparedBrief {
        session,
        at: now,
        text,
    };
    if let Err(why) = save_brief(&root, &brief) {
        log::say(&format!("talk: prepared brief not saved: {why}"));
    }
    Ok(BriefOutcome::Prepared)
}

#[must_use]
pub fn read_brief_snapshot(preparing: bool) -> BriefSnapshot {
    let Ok(root) = folder() else {
        return BriefSnapshot {
            session: None,
            briefed_at: None,
            brief: None,
            preparing,
            error: None,
        };
    };
    read_brief_snapshot_in(&root, preparing)
}

#[must_use]
pub fn read_brief_snapshot_in(root: &Path, preparing: bool) -> BriefSnapshot {
    read_brief_snapshot_with(root, preparing, transcript_with_harness)
}

fn read_brief_snapshot_with(
    root: &Path,
    preparing: bool,
    find_transcript: impl Fn(&Session) -> Option<TalkTranscript>,
) -> BriefSnapshot {
    let talk_folder = Folder::at(root.to_owned());
    let session = talk_folder.session().ok().flatten();
    let last_talk = talk_folder.last_talk().ok().flatten();
    let saved = match load_brief(root) {
        Ok(brief) => brief,
        Err(why) => {
            log::say(&format!("talk: prepared brief unreadable: {why}"));
            None
        }
    };

    let matching_saved = saved.filter(|brief| {
        session
            .as_ref()
            .is_none_or(|current| current == &brief.session)
    });

    let (briefed_at, brief) = match (matching_saved, last_talk) {
        (Some(saved), Some(last)) if last > saved.at => {
            let from_transcript = session
                .as_ref()
                .and_then(&find_transcript)
                .and_then(|found| read_transcript_last_said(&found));
            match from_transcript {
                Some(text) => (Some(last), Some(text)),
                None => (Some(saved.at), Some(saved.text)),
            }
        }
        (Some(saved), _) => (Some(saved.at), Some(saved.text)),
        (None, Some(last)) => {
            let from_transcript = session
                .as_ref()
                .and_then(&find_transcript)
                .and_then(|found| read_transcript_last_said(&found));
            (Some(last), from_transcript)
        }
        (None, None) => (None, None),
    };

    BriefSnapshot {
        session: session.map(|id| id.to_string()),
        briefed_at,
        brief,
        preparing,
        error: None,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn headless_session_reuses_kept_id_and_resumes_once_transcript_exists() {
        let root = tempfile::tempdir().unwrap();
        let folder = Folder::at(root.path().to_owned());

        let first = folder.resolve_headless_session(|_| None).unwrap();
        let HeadlessSession::Fresh(id) = first else {
            panic!("first headless turn starts a fresh session");
        };
        assert_eq!(folder.session().unwrap().as_ref(), Some(&id));

        let before_transcript = folder.resolve_headless_session(|_| None).unwrap();
        assert_eq!(before_transcript, HeadlessSession::Fresh(id.clone()));

        let resumed = folder
            .resolve_headless_session(|_| Some(PathBuf::from("/t.jsonl")))
            .unwrap();
        assert_eq!(resumed, HeadlessSession::Resumed(id));
    }

    #[test]
    fn talk_actor_pushes_once_per_user_clearable_cause_via_transport() {
        use lune_domain::flows::PauseReason;
        use push::{PushNotice, PushOutcome};

        struct Recorder(Mutex<Vec<PushNotice>>);
        impl PushTransport for Recorder {
            fn send(&self, notice: &PushNotice) -> Result<PushOutcome, String> {
                self.0
                    .lock()
                    .unwrap_or_else(PoisonError::into_inner)
                    .push(notice.clone());
                Ok(PushOutcome::Sent)
            }
        }

        let dir = tempfile::tempdir().unwrap();
        let recorder = Arc::new(Recorder(Mutex::new(Vec::new())));
        let (core_tx, _core_rx) = mpsc::sync_channel(4);
        let handle = TalkHandle::start_in_dir(
            core_tx,
            dir.path().to_owned(),
            Arc::clone(&recorder) as Arc<dyn PushTransport>,
        )
        .unwrap();

        let dirty = Noted::of(Kind::FlowPaused)
            .project("lune")
            .worktree("/w/lune/feat")
            .reason(PauseReason::DirtyTree.label())
            .detail("uncommitted edits");
        let rate_limited = Noted::of(Kind::FlowPaused)
            .project("lune")
            .worktree("/w/lune/other")
            .reason(PauseReason::GitHubRateLimited.label())
            .detail("rate limit");

        handle
            .tx
            .send(Command::JournalEvent(Box::new(dirty.clone())))
            .unwrap();
        handle
            .tx
            .send(Command::JournalEvent(Box::new(dirty.clone())))
            .unwrap();
        handle
            .tx
            .send(Command::JournalEvent(Box::new(rate_limited)))
            .unwrap();
        handle
            .tx
            .send(Command::JournalEvent(Box::new(
                Noted::of(Kind::FlowLanded).worktree("/w/lune/feat"),
            )))
            .unwrap();
        handle
            .tx
            .send(Command::JournalEvent(Box::new(dirty)))
            .unwrap();

        let rt = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .unwrap();
        let _ = rt.block_on(handle.brief());

        let sent = recorder.0.lock().unwrap_or_else(PoisonError::into_inner);
        assert_eq!(
            sent.len(),
            2,
            "pushed once before landing and once after: {sent:?}"
        );
        assert_eq!(sent[0].title, "lune: uncommitted changes");
        assert_eq!(sent[1].title, "lune: uncommitted changes");
    }

    #[test]
    fn turn_gate_wakes_immediately_when_waiter_cancels() {
        let gate = Arc::new(TurnGate::default());
        let held = gate.lock();
        let (cancel, wanted) = crate::program::cancel();
        let waiting_gate = Arc::clone(&gate);
        let (entered_tx, entered_rx) = mpsc::channel();
        let (done_tx, done_rx) = mpsc::channel();
        let waiter = thread::spawn(move || {
            let _ = entered_tx.send(());
            let acquired = waiting_gate.acquire(&wanted).is_some();
            let _ = done_tx.send(acquired);
        });
        let () = lune_waits::heard("the waiter thread starts", &entered_rx);
        lune_waits::never("the waiter acquires while held", || done_rx.try_recv().ok());
        cancel.give_up();
        assert!(
            !lune_waits::heard("cancelled waiter wakes up", &done_rx),
            "cancelled waiter must not acquire"
        );
        waiter.join().unwrap();
        drop(held);
        assert!(gate.acquire(&Wanted::always()).is_some());
    }

    #[test]
    fn talk_actor_forgets_cause_when_push_transport_fails() {
        use lune_domain::flows::PauseReason;
        use push::{PushNotice, PushOutcome};

        struct FailOnce(AtomicBool);
        impl PushTransport for FailOnce {
            fn send(&self, _notice: &PushNotice) -> Result<PushOutcome, String> {
                if self.0.swap(true, Ordering::SeqCst) {
                    Ok(PushOutcome::Sent)
                } else {
                    Err("apns timeout".to_owned())
                }
            }
        }

        let dir = tempfile::tempdir().unwrap();
        let transport = Arc::new(FailOnce(AtomicBool::new(false)));
        let (core_tx, _core_rx) = mpsc::sync_channel(4);
        let handle = TalkHandle::start_in_dir(
            core_tx,
            dir.path().to_owned(),
            Arc::clone(&transport) as Arc<dyn PushTransport>,
        )
        .unwrap();

        let dirty = Noted::of(Kind::FlowPaused)
            .project("lune")
            .worktree("/w/lune/feat")
            .reason(PauseReason::DirtyTree.label())
            .detail("uncommitted edits");

        handle
            .tx
            .send(Command::JournalEvent(Box::new(dirty.clone())))
            .unwrap();
        let rt = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .unwrap();
        let _ = rt.block_on(handle.brief());

        handle
            .tx
            .send(Command::JournalEvent(Box::new(dirty)))
            .unwrap();
        let _ = rt.block_on(handle.brief());
        assert!(transport.0.load(Ordering::SeqCst));
        let (reloaded, warning) = ProactiveStore::open(Some(dir.path()), true);
        assert_eq!(warning, None);
        assert_eq!(reloaded.state().notified_causes.len(), 1);
    }

    #[test]
    fn newer_stamp_without_a_transcript_does_not_redate_saved_text() {
        let dir = tempfile::tempdir().unwrap();
        let saved = PreparedBrief {
            session: Session::of_bytes([0; 16]),
            at: SystemTime::UNIX_EPOCH,
            text: "Old brief".to_owned(),
        };
        save_brief(dir.path(), &saved).unwrap();
        let folder = Folder::at(dir.path().to_owned());
        let later = saved.at + Duration::from_millis(125);
        folder.briefed(later).unwrap();
        assert_eq!(folder.last_talk().unwrap(), Some(later));
        let snapshot = read_brief_snapshot_in(dir.path(), false);
        assert_eq!(snapshot.brief, Some(saved.text));
        assert_eq!(snapshot.briefed_at, Some(saved.at));
    }

    type ActorChannels = (Receiver<core::Command>, Receiver<Command>);

    fn actor_in(
        root: &Path,
        started_at: SystemTime,
        deduper: PushDeduper,
    ) -> (Actor, ActorChannels) {
        let (core_tx, core_rx) = mpsc::sync_channel(4);
        let (self_tx, self_rx) = mpsc::sync_channel(4);
        let (store, warning) = ProactiveStore::open(Some(root), true);
        assert_eq!(warning, None);
        let actor = Actor {
            core: core_tx,
            self_tx,
            turn_gate: Arc::new(TurnGate::default()),
            preparing: Arc::new(AtomicBool::new(false)),
            stopped: Arc::new(AtomicBool::new(false)),
            ask_sessions: Arc::new(SessionModes::in_memory()),
            projects_kept: true,
            talk_root: Some(root.to_owned()),
            last_talk: CachedLastTalk::default(),
            store,
            scheduler: Scheduler::new(schedule::SchedulerState::default(), started_at),
            deduper,
            transport: Arc::new(NoopTransport),
            config: CachedConfig::default(),
            troubles: Troubles::default(),
        };
        (actor, (core_rx, self_rx))
    }

    #[test]
    fn sync_external_last_talk_stats_unchanged_file_and_reloads_on_update() {
        let dir = tempfile::tempdir().unwrap();
        let folder = Folder::at(dir.path().to_owned());
        let first_at = SystemTime::UNIX_EPOCH + Duration::from_secs(1_765_000_000);
        folder.briefed(first_at).unwrap();

        let (mut actor, _channels) = actor_in(dir.path(), first_at, PushDeduper::default());

        assert!(actor.sync_external_last_talk());
        assert_eq!(actor.scheduler.state().last_briefed_at, Some(first_at));

        for _ in 0..32 {
            assert!(!actor.sync_external_last_talk());
        }

        let second_at = first_at + Duration::from_secs(90);
        folder.briefed(second_at).unwrap();
        let file = File::options()
            .write(true)
            .open(dir.path().join(LAST_TALK))
            .unwrap();
        file.set_modified(second_at).unwrap();
        drop(file);

        assert!(actor.sync_external_last_talk());
        assert_eq!(actor.scheduler.state().last_briefed_at, Some(second_at));
        assert!(!actor.sync_external_last_talk());
    }

    #[test]
    fn a_failure_handled_after_a_newer_last_talk_was_read_still_clears() {
        let dir = tempfile::tempdir().unwrap();
        let folder = Folder::at(dir.path().to_owned());
        let failed_at = SystemTime::UNIX_EPOCH + Duration::from_secs(1_765_000_000);
        let talked_at = failed_at + Duration::from_secs(1);
        folder.briefed(talked_at).unwrap();

        let (mut actor, _channels) = actor_in(dir.path(), failed_at, PushDeduper::default());
        let trigger = actor
            .scheduler
            .on_phone_opened(wall_now(failed_at))
            .unwrap();
        assert!(actor.sync_external_last_talk());

        assert!(actor.handle(Command::BriefFinished {
            trigger,
            at: failed_at,
            result: Err("no answer".to_owned()),
        }));
        assert!(actor.scheduler.brief_error().is_some());

        assert!(!actor.sync_external_last_talk(), "the file did not change");
        assert_eq!(actor.scheduler.brief_error(), None);
    }

    #[test]
    fn actor_idle_tick_with_512_causes_skips_reloads_and_re_serialization() {
        use std::collections::BTreeSet;
        use std::os::unix::fs::MetadataExt as _;

        let dir = tempfile::tempdir().unwrap();
        let folder = Folder::at(dir.path().to_owned());
        let started_at = SystemTime::now();
        let after_any_slot_today = started_at + Duration::from_hours(48);
        folder.briefed(after_any_slot_today).unwrap();

        let mut causes = BTreeSet::new();
        for i in 0..push::CAUSES_MAX {
            causes.insert(push::CauseKey::Worktree {
                worktree: format!("/w/lune/feat-{i:03}"),
                reason: "uncommitted changes".to_owned(),
            });
        }

        let (mut actor, _channels) =
            actor_in(dir.path(), started_at, PushDeduper::from_notified(causes));

        actor.tick();
        let proactive_path = dir.path().join("proactive.json");
        let initial_meta = fs::metadata(&proactive_path).unwrap();

        for _ in 0..64 {
            assert!(!actor.sync_external_last_talk());
            let saved = actor
                .store
                .save(actor.scheduler.state(), actor.deduper.notified())
                .unwrap();
            assert_eq!(saved, store::Saved::Unchanged);
            actor.tick();
        }

        let final_meta = fs::metadata(&proactive_path).unwrap();
        assert_eq!(final_meta.ino(), initial_meta.ino());
        assert_eq!(actor.deduper.notified().len(), push::CAUSES_MAX);
    }

    #[test]
    fn prepare_brief_passes_active_view_harness_to_deliver_prompt() {
        let dir = tempfile::tempdir().unwrap();
        let (core_tx, core_rx) = mpsc::sync_channel::<core::Command>(4);
        let key = TerminalKey {
            id: std::num::NonZeroU32::new(7).unwrap(),
            made: lune_domain::mux::OwnMade::from_nanos(10),
        };
        let responder = std::thread::spawn(move || {
            if let Ok(core::Command::TalkView { answer, .. }) = core_rx.recv() {
                let _ = answer.send(Some(TalkViewFact {
                    key,
                    agent: TalkViewAgent::Known {
                        status: AgentStatus::Idle,
                        harness: Harness::Codex,
                    },
                }));
            }
        });
        let turn_gate = Arc::new(TurnGate::default());
        let ask_sessions = SessionModes::in_memory();
        let mut delivered = None;
        let outcome = prepare_brief_with(
            &core_tx,
            &turn_gate,
            &ask_sessions,
            Some(dir.path()),
            Err("talk supports claude and pi only, not codex; switch to claude or pi".to_owned()),
            |seen_key, seen_harness, seen_text| {
                delivered = Some((seen_key, seen_harness, seen_text.to_owned()));
                Ok(())
            },
            |_folder, _harness| panic!("live view should not run headless brief"),
        )
        .unwrap();
        responder.join().unwrap();
        assert_eq!(outcome, BriefOutcome::DeliveredToLiveView);
        assert_eq!(delivered, Some((key, Harness::Codex, BRIEF.to_owned())));
    }

    #[test]
    fn prepare_brief_defers_for_unknown_live_view_harness() {
        let dir = tempfile::tempdir().unwrap();
        let (core_tx, core_rx) = mpsc::sync_channel::<core::Command>(4);
        let key = TerminalKey {
            id: std::num::NonZeroU32::new(8).unwrap(),
            made: lune_domain::mux::OwnMade::from_nanos(11),
        };
        let responder = std::thread::spawn(move || {
            if let Ok(core::Command::TalkView { answer, .. }) = core_rx.recv() {
                let _ = answer.send(Some(TalkViewFact {
                    key,
                    agent: TalkViewAgent::Unknown {
                        status: AgentStatus::Idle,
                    },
                }));
            }
        });
        let turn_gate = Arc::new(TurnGate::default());
        let ask_sessions = SessionModes::in_memory();
        let outcome = prepare_brief_with(
            &core_tx,
            &turn_gate,
            &ask_sessions,
            Some(dir.path()),
            Ok(CommandHarness::ClaudeCode),
            |_key, _harness, _text| panic!("unknown harness must not be coerced to Claude"),
            |_folder, _harness| panic!("unknown live view should defer instead of headless brief"),
        )
        .unwrap();
        responder.join().unwrap();
        assert_eq!(outcome, BriefOutcome::Deferred);
    }

    #[test]
    fn prepare_brief_runs_headless_brief_with_configured_harness() {
        assert_eq!(harness_for(None), Ok(CommandHarness::ClaudeCode));
        assert_eq!(
            harness_for(Some(Harness::ClaudeCode)),
            Ok(CommandHarness::ClaudeCode)
        );
        assert_eq!(harness_for(Some(Harness::Pi)), Ok(CommandHarness::Pi));
        for unsupported in [Harness::Codex, Harness::Antigravity] {
            let err = harness_for(Some(unsupported)).unwrap_err();
            assert!(err.contains(unsupported.program()), "{err}");
            assert!(err.contains("claude") && err.contains("pi"), "{err}");
        }

        let dir = tempfile::tempdir().unwrap();
        let (core_tx, core_rx) = mpsc::sync_channel::<core::Command>(4);
        let responder = std::thread::spawn(move || {
            for _ in 0..2 {
                if let Ok(core::Command::TalkView { answer, .. }) = core_rx.recv() {
                    let _ = answer.send(None);
                }
            }
        });
        let turn_gate = Arc::new(TurnGate::default());
        let ask_sessions = SessionModes::in_memory();
        let mut ran_with = None;
        let session = Session::of_bytes([0xab; 16]);
        let expected_session = session.clone();
        let outcome = prepare_brief_with(
            &core_tx,
            &turn_gate,
            &ask_sessions,
            Some(dir.path()),
            Ok(CommandHarness::Pi),
            |_key, _harness, _text| panic!("no live view should not deliver"),
            |_folder, harness| {
                ran_with = Some(harness);
                Ok((session, "Morning brief ready.".to_owned()))
            },
        )
        .unwrap();
        assert_eq!(outcome, BriefOutcome::Prepared);
        assert_eq!(ran_with, Some(CommandHarness::Pi));
        let saved = load_brief(dir.path()).unwrap().unwrap();
        assert_eq!(saved.session, expected_session);
        assert_eq!(saved.text, "Morning brief ready.");

        let unsupported_err = prepare_brief_with(
            &core_tx,
            &turn_gate,
            &ask_sessions,
            Some(dir.path()),
            harness_for(Some(Harness::Codex)),
            |_key, _harness, _text| panic!("no live view should not deliver"),
            |_folder, _harness| panic!("unsupported runner must not invoke headless brief"),
        )
        .unwrap_err();
        responder.join().unwrap();
        assert!(unsupported_err.contains("codex"), "{unsupported_err}");
    }

    #[test]
    fn opening_argv_dispatches_claude_and_pi_sessions() {
        let session = Session::of_bytes([0x42; 16]);
        let resumed = Opening {
            starts: Starts::Resumed(session.clone()),
            brief: false,
        };
        assert_eq!(
            resumed.argv(CommandHarness::ClaudeCode).words(),
            ["claude", "--resume", session.as_str()]
        );
        assert_eq!(
            resumed.argv(CommandHarness::Pi).words(),
            ["pi", "--session", session.as_str()]
        );

        let fresh = Opening {
            starts: Starts::Fresh {
                session: session.clone(),
                before: Some(Seed {
                    session: Session::of_bytes([0x11; 16]),
                    transcript: PathBuf::from("/pi/sessions/talk/20261220_old.jsonl"),
                }),
            },
            brief: true,
        };
        let pi_words = fresh.argv(CommandHarness::Pi);
        let pi_words = pi_words.words();
        assert_eq!(&pi_words[..3], ["pi", "--session-id", session.as_str()]);
        assert_eq!(pi_words[3], "--");
        assert!(pi_words[4].contains("/pi/sessions/talk/20261220_old.jsonl"));
        assert!(pi_words[4].contains(BRIEF));
    }

    #[test]
    fn pi_transcript_lookup_finds_timestamped_and_direct_session_files() {
        let root = tempfile::tempdir().unwrap();
        let sessions = root.path().join("sessions");
        let session = Session::of_bytes([0x77; 16]);
        assert_eq!(pi_transcript_in(&sessions, &session), None);

        let nested = sessions.join("--state-lune-Talk--");
        fs::create_dir_all(&nested).unwrap();
        let stamped = nested.join(format!("20261220_{session}.jsonl"));
        fs::write(&stamped, "{}\n").unwrap();
        assert_eq!(pi_transcript_in(&sessions, &session), Some(stamped));

        let flat_root = tempfile::tempdir().unwrap();
        let direct = flat_root.path().join(format!("{session}.jsonl"));
        fs::write(&direct, "{}\n").unwrap();
        assert_eq!(pi_transcript_in(flat_root.path(), &session), Some(direct));
    }

    #[test]
    fn brief_snapshot_reads_pi_transcript_and_prefers_newer_harness_transcript() {
        let dir = tempfile::tempdir().unwrap();
        let talk_root = dir.path().join("Talk");
        let folder = Folder::at(talk_root.clone());
        let session = Session::of_bytes([0x55; 16]);
        fs::create_dir_all(&talk_root).unwrap();
        fs::write(talk_root.join(SESSION), format!("{session}\n")).unwrap();
        let earlier = SystemTime::UNIX_EPOCH + Duration::from_secs(1_765_000_000);
        let later = earlier + Duration::from_secs(60);
        folder.briefed(later).unwrap();

        let claude_path = dir.path().join(format!("{session}.jsonl"));
        fs::write(
            &claude_path,
            "{\"type\":\"assistant\",\"message\":{\"content\":[{\"type\":\"text\",\"text\":\"Old Claude brief\"}]}}\n",
        )
        .unwrap();
        let claude_file = File::options().write(true).open(&claude_path).unwrap();
        claude_file.set_modified(earlier).unwrap();
        drop(claude_file);

        let pi_path = dir.path().join(format!("20261229_{session}.jsonl"));
        fs::write(
            &pi_path,
            "{\"type\":\"message\",\"id\":\"m1\",\"message\":{\"role\":\"assistant\",\"content\":[{\"type\":\"text\",\"text\":\"Fresh Pi brief\"}]}}\n",
        )
        .unwrap();
        let pi_file = File::options().write(true).open(&pi_path).unwrap();
        pi_file.set_modified(later).unwrap();
        drop(pi_file);

        let picked = pick_transcript(Some(claude_path.clone()), Some(pi_path.clone())).unwrap();
        assert_eq!(picked.harness, CommandHarness::Pi);
        assert_eq!(picked.path, pi_path);

        let snapshot = read_brief_snapshot_with(&talk_root, false, |_| {
            pick_transcript(Some(claude_path.clone()), Some(pi_path.clone()))
        });
        assert_eq!(snapshot.brief.as_deref(), Some("Fresh Pi brief"));
        assert_eq!(snapshot.briefed_at, Some(later));
    }
}

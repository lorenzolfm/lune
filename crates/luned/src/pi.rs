use std::collections::HashMap;
use std::ffi::OsString;
use std::fs::{self, Metadata};
use std::io::{self, ErrorKind, Write as _};
use std::num::NonZeroU64;
use std::os::unix::fs::{FileExt as _, MetadataExt as _, PermissionsExt as _};
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant, SystemTime};

use lune_domain::agent::{Declared, Harness, Rung};
use lune_domain::mux::TerminalKey;
use lune_domain::projects::Cwd;
use lune_protocol::program_status::Message;
use lune_protocol::said::Said;
use lune_protocol::telemetry::{
    AgentTelemetry, AgentUsage, ContextWindow, TelemetryText, UsedPermille, cost_usd_to_micro_usd,
    strip_effort_suffix,
};
use serde::Deserialize;
use serde_json::Value;

use crate::agent::{
    Name, Scan, Sighting, Unread, cwd, moment, named_pid, nonempty, read_file_text,
    terminal_or_trouble,
};
use crate::log;
use crate::mux;
use crate::process::{self, AgentId};
use crate::statuses::{
    ActiveStatus, BlockedReason, Proof, ReportedAgent, RungUpdate, SOURCE_AGENTS_MAX,
};
use crate::transcripts::{Folder, TranscriptFile};
use crate::watch::{self, Troubles};

const EXTENSION: &str = include_str!("pi/lune.ts");

const FOLDER_STRING: &str = "\"LUNE_FOLDER\"";

const EXTENSION_FILE: &str = "lune.ts";

const CTIME_GRANULARITY: Duration = Duration::from_secs(1);

const FOLDER: &str = "pi";

const DATED_LATE: Duration = Duration::from_secs(1);

const NAME_BYTES_MAX: usize = 1024;

pub(crate) const READS: Declared = Declared::of(Harness::Pi, Rung::Extension);

pub(crate) const WATCHED_FILES: &[&str] = &[EXTENSION_FILE];

#[must_use]
pub fn folder() -> Option<Folder> {
    let set = |name| std::env::var_os(name).filter(|value: &OsString| !value.is_empty());
    let path = set("PI_CODING_AGENT_DIR")
        .map(PathBuf::from)
        .or_else(|| set("HOME").map(|home| PathBuf::from(home).join(".pi/agent")))?;
    Folder::parse(path)
}

#[must_use]
pub fn sessions_folder() -> Option<Folder> {
    let set = |name| std::env::var_os(name).filter(|value: &OsString| !value.is_empty());
    if let Some(dir) = set("PI_CODING_AGENT_SESSION_DIR").map(PathBuf::from) {
        return Folder::parse(dir);
    }
    Folder::parse(folder()?.as_path().join("sessions"))
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct RawFile {
    #[serde(deserialize_with = "nonempty")]
    session_id: Said,
    #[serde(deserialize_with = "cwd")]
    cwd: Cwd,
    status: String,
    status_message: Option<String>,
    status_since: u64,
    proc_start: Option<String>,
    mode: Option<String>,
    phase: Option<RawPhase>,
    prompt_open: Option<bool>,
    name: Option<String>,
    telemetry: Option<Value>,
    session_file: Option<String>,
}

fn parse_telemetry(raw: &Value) -> Option<AgentTelemetry> {
    let raw = raw.as_object()?;
    let effort = raw
        .get("effort")
        .and_then(Value::as_str)
        .map(str::to_ascii_lowercase)
        .and_then(|text| TelemetryText::parse(&text));
    let model = raw
        .get("model")
        .and_then(Value::as_str)
        .map(|raw| match effort.as_ref() {
            Some(effort) => strip_effort_suffix(raw.trim(), effort.as_str()),
            None => raw.trim(),
        })
        .and_then(TelemetryText::parse);
    let context = raw.get("context").and_then(parse_context);
    let usage = raw
        .get("costUsd")
        .and_then(Value::as_f64)
        .and_then(cost_usd_to_micro_usd)
        .and_then(|micro_usd| AgentUsage::new(Vec::new(), Some(micro_usd)));
    AgentTelemetry::new(model, effort, context, usage)
}

fn parse_context(raw: &Value) -> Option<ContextWindow> {
    let raw = raw.as_object()?;
    let window_tokens = raw
        .get("windowTokens")
        .and_then(Value::as_u64)
        .and_then(NonZeroU64::new);
    let used_tokens = raw.get("usedTokens").and_then(Value::as_u64);
    let used_permille = raw
        .get("usedPercent")
        .and_then(Value::as_f64)
        .and_then(UsedPermille::of_percent)
        .or_else(|| Some(UsedPermille::of_ratio(used_tokens?, window_tokens?)))?;
    Some(ContextWindow {
        used_permille,
        window_tokens,
        used_tokens,
    })
}

#[derive(Deserialize)]
struct RawResting {
    status: String,
    message: Option<String>,
}

#[derive(Deserialize)]
#[serde(tag = "kind", rename_all = "camelCase")]
enum RawPhase {
    Resting { resting: RawResting },
    Running { outcome: RawResting },
}

#[derive(Clone, Debug, PartialEq, Eq)]
enum PiStatus {
    Stopped,
    Working,
    Waiting,
    Done,
    Error { message: Option<Message> },
}

impl PiStatus {
    fn parse(word: &str, message: Option<&str>) -> Option<Self> {
        match word.trim().to_ascii_lowercase().as_str() {
            "stopped" | "idle" => Some(PiStatus::Stopped),
            "busy" => Some(PiStatus::Working),
            "waiting" => Some(PiStatus::Waiting),
            "done" => Some(PiStatus::Done),
            "error" => Some(PiStatus::Error {
                message: message.and_then(|text| Message::from_raw_bytes(text.as_bytes())),
            }),
            _ => None,
        }
    }

    fn into_active(self) -> ActiveStatus {
        match self {
            PiStatus::Stopped => ActiveStatus::Stopped,
            PiStatus::Working => ActiveStatus::Working,
            PiStatus::Waiting => ActiveStatus::Blocked {
                reason: BlockedReason::Unspecified,
                message: None,
            },
            PiStatus::Done => ActiveStatus::Done { message: None },
            PiStatus::Error { message } => ActiveStatus::Error { message },
        }
    }
}

fn parse_resting(raw: &RawResting) -> io::Result<PiStatus> {
    match raw.status.trim().to_ascii_lowercase().as_str() {
        "stopped" | "idle" => Ok(PiStatus::Stopped),
        "done" => Ok(PiStatus::Done),
        "error" => Ok(PiStatus::Error {
            message: raw
                .message
                .as_deref()
                .and_then(|text| Message::from_raw_bytes(text.as_bytes())),
        }),
        _ => Err(io::Error::new(
            ErrorKind::InvalidData,
            format!("unknown pi resting status {:?}", raw.status),
        )),
    }
}

fn project_phase(phase: &RawPhase, prompt_open: bool) -> io::Result<PiStatus> {
    match phase {
        RawPhase::Resting { resting } => {
            let resting = parse_resting(resting)?;
            Ok(if prompt_open {
                PiStatus::Waiting
            } else {
                resting
            })
        }
        RawPhase::Running { outcome } => {
            let _ = parse_resting(outcome)?;
            Ok(if prompt_open {
                PiStatus::Waiting
            } else {
                PiStatus::Working
            })
        }
    }
}

struct File {
    session_id: Said,
    cwd: Cwd,
    status: PiStatus,
    status_since: SystemTime,
    proc_start: Option<process::Start>,
    entrypoint: Option<Said>,
    name: Option<Said>,
    telemetry: Option<AgentTelemetry>,
    transcript: SessionFile,
}

#[derive(Debug, PartialEq, Eq)]
enum SessionFile {
    Named(TranscriptFile),
    Unnamed,
    Refused(&'static str),
}

impl SessionFile {
    fn parse(raw: Option<&str>) -> Self {
        let Some(raw) = raw else {
            return SessionFile::Unnamed;
        };
        match TranscriptFile::parse(raw) {
            Ok(transcript) => SessionFile::Named(transcript),
            Err(why) => SessionFile::Refused(why),
        }
    }

    fn named(self) -> Option<TranscriptFile> {
        match self {
            SessionFile::Named(transcript) => Some(transcript),
            SessionFile::Unnamed | SessionFile::Refused(_) => None,
        }
    }
}

impl File {
    fn parse(raw: RawFile) -> io::Result<Self> {
        let status =
            PiStatus::parse(&raw.status, raw.status_message.as_deref()).ok_or_else(|| {
                io::Error::new(
                    ErrorKind::InvalidData,
                    format!("unknown pi status {:?}", raw.status),
                )
            })?;
        match (raw.phase.as_ref(), raw.prompt_open) {
            (Some(phase), Some(prompt_open)) => {
                let projected = project_phase(phase, prompt_open)?;
                if projected != status {
                    return Err(io::Error::new(
                        ErrorKind::InvalidData,
                        "pi status disagrees with phase and promptOpen",
                    ));
                }
            }
            (None, None) => {}
            (Some(_), None) | (None, Some(_)) => {
                return Err(io::Error::new(
                    ErrorKind::InvalidData,
                    "phase and promptOpen must appear together",
                ));
            }
        }
        let proc_start = raw
            .proc_start
            .map(|value| {
                process::Start::spelled(value)
                    .ok_or_else(|| io::Error::new(ErrorKind::InvalidData, "procStart is empty"))
            })
            .transpose()?;
        let entrypoint = raw.mode.and_then(|mode| Said::new(mode.trim().to_owned()));
        let name = raw
            .name
            .and_then(|text| Said::new(text.trim().to_owned()))
            .filter(|text| text.len() <= NAME_BYTES_MAX);
        let telemetry = raw.telemetry.as_ref().and_then(parse_telemetry);
        let transcript = SessionFile::parse(raw.session_file.as_deref());
        Ok(File {
            session_id: raw.session_id,
            cwd: raw.cwd,
            status,
            status_since: moment(raw.status_since),
            proc_start,
            entrypoint,
            name,
            telemetry,
            transcript,
        })
    }
}

#[derive(Clone, Copy)]
struct Process {
    started: SystemTime,
    terminal: Option<TerminalKey>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct FileStamp {
    dev: u64,
    ino: u64,
    len: u64,
    mode: u32,
    mtime: (i64, i64),
    ctime: (i64, i64),
}

struct Installed {
    stamp: FileStamp,
    recheck: Option<(Instant, String)>,
}

impl Installed {
    fn matches(&mut self, path: &Path, current: FileStamp) -> bool {
        if self.stamp != current {
            return false;
        }
        let Some((since, expected)) = &self.recheck else {
            return true;
        };
        let settled = since.elapsed() >= CTIME_GRANULARITY;
        if !existing_stamp(path, expected.as_bytes()).is_ok_and(|stamp| stamp == Some(current)) {
            return false;
        }
        if settled {
            self.recheck = None;
        }
        true
    }
}

pub struct AgentFiles {
    lune: PathBuf,
    dir: PathBuf,
    pi: Option<PathBuf>,
    repairs: watch::Repairs,
    installed: Option<Installed>,
    #[cfg(test)]
    install_calls: usize,
    processes: HashMap<AgentId, Process>,
    troubles: Troubles,
}

impl AgentFiles {
    #[must_use]
    pub fn new(lune: &Path, pi: Option<PathBuf>) -> Self {
        let dir = lune.join(FOLDER);
        if let Err(error) = fs::create_dir(&dir)
            && error.kind() != ErrorKind::AlreadyExists
        {
            log::say(&format!("{}: {error}", dir.display()));
        }
        AgentFiles {
            lune: lune.to_owned(),
            dir,
            pi,
            repairs: watch::Repairs::default(),
            installed: None,
            #[cfg(test)]
            install_calls: 0,
            processes: HashMap::new(),
            troubles: Troubles::default(),
        }
    }

    #[must_use]
    pub fn dir(&self) -> &Path {
        &self.dir
    }

    fn ensure_installed(&mut self) -> bool {
        let Some(pi) = self.pi.as_ref().filter(|pi| pi.is_dir()) else {
            self.installed = None;
            return false;
        };
        let file = pi.join("extensions").join(EXTENSION_FILE);
        if let (Some(installed), Some(current)) = (&mut self.installed, file_stamp(&file)) {
            if installed.matches(&file, current) {
                return false;
            }
            if self.repairs.defer(Instant::now()) {
                return true;
            }
        }
        #[cfg(test)]
        {
            self.install_calls += 1;
        }
        match install(pi, &self.lune) {
            Ok(installed) => self.installed = Some(installed),
            Err(error) => {
                self.installed = None;
                self.troubles
                    .say(format!("pi's extension in {}: {error}", pi.display()));
                return error.kind() != ErrorKind::InvalidData;
            }
        }
        false
    }

    pub fn scan(&mut self) -> (Scan, bool) {
        let mut retry = self.ensure_installed();
        let mut paths = match watch::listed(&self.dir) {
            Ok(paths) => paths,
            Err(error) => {
                retry = true;
                self.troubles
                    .say(format!("{}: {error}", self.dir.display()));
                Vec::new()
            }
        };
        if paths.len() > SOURCE_AGENTS_MAX {
            self.troubles.say(format!(
                "{}: {} files exceed the limit of {SOURCE_AGENTS_MAX}",
                self.dir.display(),
                paths.len()
            ));
            paths.sort();
            paths.truncate(SOURCE_AGENTS_MAX);
        }
        let mut processes = HashMap::with_capacity(paths.len());
        let mut agents = Vec::with_capacity(paths.len());
        let mut unread = Vec::new();
        for path in paths {
            let Some(pid) = named_pid(&path) else {
                continue;
            };
            let Some(start) = process::start(pid.get()) else {
                continue;
            };
            let id = AgentId::new(pid, start);
            let cached = self.processes.remove(&id);
            let Some(started) = cached
                .map(|it| it.started)
                .or_else(|| process::started(pid.get()))
            else {
                continue;
            };
            match read(&path, id.start(), started) {
                Found::Read(file, proof) => {
                    if let SessionFile::Refused(why) = &file.transcript {
                        self.troubles
                            .say(format!("{}: sessionFile {why}", path.display()));
                    }
                    let terminal = cached.map_or_else(
                        || {
                            terminal_or_trouble(
                                pid,
                                mux::terminal_of(&id.to_process_id()),
                                &mut self.troubles,
                            )
                        },
                        |it| it.terminal,
                    );
                    let found = Process { started, terminal };
                    let built = reported(id.clone(), file, found, proof);
                    processes.insert(id, found);
                    agents.push(built);
                }
                Found::Stale(unread) => {
                    let why = match unread {
                        None => format!("{}: no process of its pid wrote it", path.display()),
                        Some(error) => format!(
                            "{}: no process of its pid wrote it, and it does not read: {error}",
                            path.display()
                        ),
                    };
                    self.troubles.say(why);
                }
                Found::Gone => {
                    processes.extend(cached.map(|it| (id, it)));
                }
                Found::Unread(error) => {
                    self.troubles.say(format!("{}: {error}", path.display()));
                    let terminal = cached.map_or_else(
                        || {
                            terminal_or_trouble(
                                pid,
                                mux::terminal_of(&id.to_process_id()),
                                &mut self.troubles,
                            )
                        },
                        |it| it.terminal,
                    );
                    processes.insert(id, Process { started, terminal });
                    unread.push(Unread {
                        pid: pid.get(),
                        terminal,
                    });
                }
            }
        }
        self.processes = processes;
        self.troubles.done();
        assert!(agents.len() + unread.len() <= SOURCE_AGENTS_MAX);
        (Scan { agents, unread }, retry)
    }
}

pub fn extension(lune: &Path) -> io::Result<String> {
    let Some(folder) = lune.to_str() else {
        return Err(io::Error::new(
            ErrorKind::InvalidData,
            "the daemon's folder is not UTF-8",
        ));
    };
    Ok(EXTENSION.replacen(FOLDER_STRING, &serde_json::to_string(folder)?, 1))
}

fn file_stamp_of(meta: &Metadata) -> FileStamp {
    FileStamp {
        dev: meta.dev(),
        ino: meta.ino(),
        len: meta.len(),
        mode: meta.permissions().mode() & 0o777,
        mtime: (meta.mtime(), meta.mtime_nsec()),
        ctime: (meta.ctime(), meta.ctime_nsec()),
    }
}

fn file_stamp(path: &Path) -> Option<FileStamp> {
    let meta = fs::metadata(path).ok()?;
    Some(file_stamp_of(&meta))
}

fn verified_stamp(file: &fs::File, expected: &[u8]) -> io::Result<Option<FileStamp>> {
    let meta = file.metadata()?;
    if !meta.is_file() {
        return Err(io::Error::new(
            ErrorKind::InvalidData,
            "expected a regular extension file",
        ));
    }
    let stamp = file_stamp_of(&meta);
    if stamp.len != u64::try_from(expected.len()).expect("extension length fits a u64") {
        return Ok(None);
    }
    let mut bytes = vec![0; expected.len()];
    file.read_exact_at(&mut bytes, 0)?;
    Ok((bytes == expected).then_some(stamp))
}

fn existing_stamp(path: &Path, expected: &[u8]) -> io::Result<Option<FileStamp>> {
    use rustix::fs::{Mode, OFlags, open};

    let handle = open(
        path,
        OFlags::RDONLY | OFlags::NONBLOCK | OFlags::CLOEXEC,
        Mode::empty(),
    )?;
    verified_stamp(&handle.into(), expected)
}

fn install(pi: &Path, lune: &Path) -> io::Result<Installed> {
    let text = extension(lune)?;
    let stamp = install_extension(pi, text.as_bytes())?;
    Ok(Installed {
        stamp,
        recheck: Some((Instant::now(), text)),
    })
}

fn install_extension(pi: &Path, expected: &[u8]) -> io::Result<FileStamp> {
    let extensions = pi.join("extensions");
    let file = extensions.join(EXTENSION_FILE);
    match existing_stamp(&file, expected) {
        Ok(Some(stamp)) => return Ok(stamp),
        Ok(None) => {}
        Err(error) if error.kind() == ErrorKind::NotFound => fs::create_dir_all(&extensions)?,
        Err(error) => return Err(error),
    }
    let mut new = tempfile::Builder::new()
        .permissions(fs::Permissions::from_mode(0o666))
        .tempfile_in(&extensions)?;
    new.write_all(expected)?;
    let installed = new.persist(file)?;
    verified_stamp(&installed, expected)?
        .ok_or_else(|| io::Error::other("extension changed during installation"))
}

#[expect(
    clippy::large_enum_variant,
    reason = "the scan matches it at once; a box would allocate for each file"
)]
enum Found {
    Read(File, Proof),
    Stale(Option<io::Error>),
    Gone,
    Unread(io::Error),
}

fn read(path: &Path, start: &process::Start, started: SystemTime) -> Found {
    let handle = match fs::File::open(path) {
        Ok(handle) => handle,
        Err(error) if error.kind() == ErrorKind::NotFound => return Found::Gone,
        Err(error) => {
            return match fs::metadata(path).and_then(|metadata| metadata.modified()) {
                Err(gone) if gone.kind() == ErrorKind::NotFound => Found::Gone,
                Ok(modified) if !dated_since(modified, started) => Found::Stale(Some(error)),
                Ok(_) | Err(_) => Found::Unread(error),
            };
        }
    };
    let modified = match handle.metadata().and_then(|metadata| metadata.modified()) {
        Ok(modified) => modified,
        Err(error) => return Found::Unread(error),
    };
    let file = match parsed(handle) {
        Ok(file) => file,
        Err(error) if !dated_since(modified, started) => return Found::Stale(Some(error)),
        Err(error) => return Found::Unread(error),
    };
    let proof = match &file.proc_start {
        Some(recorded) => (recorded == start).then_some(Proof::Started { written: modified }),
        None => dated_since(modified, started).then_some(Proof::Dated),
    };
    proof.map_or(Found::Stale(None), |proof| Found::Read(file, proof))
}

fn parsed(handle: fs::File) -> io::Result<File> {
    let bytes = read_file_text(handle)?;
    let raw: RawFile = serde_json::from_slice(&bytes)
        .map_err(|error| io::Error::new(ErrorKind::InvalidData, error))?;
    File::parse(raw)
}

fn dated_since(modified: SystemTime, started: SystemTime) -> bool {
    modified
        .checked_add(DATED_LATE)
        .is_none_or(|late| started <= late)
}

#[cfg(test)]
pub(crate) fn update_of_file(bytes: &[u8]) -> io::Result<RungUpdate> {
    let raw: RawFile = serde_json::from_slice(bytes)
        .map_err(|error| io::Error::new(ErrorKind::InvalidData, error))?;
    Ok(File::parse(raw)?.update())
}

impl File {
    fn update(&self) -> RungUpdate {
        let status = self.status.clone().into_active();
        RungUpdate::Active {
            status,
            at: Some(self.status_since),
        }
    }
}

fn reported(id: AgentId, file: File, process: Process, proof: Proof) -> ReportedAgent {
    let update = file.update();
    let sighting = Sighting {
        session_id: Some(file.session_id),
        cwd: file.cwd,
        started_at: Some(process.started),
        name: file.name.map(|text| Name { text, source: None }),
        entrypoint: file.entrypoint,
        terminal: process.terminal,
    };
    ReportedAgent::new(READS, id, sighting, update, proof)
        .with_telemetry(file.telemetry)
        .with_transcript(file.transcript.named())
}

#[cfg(test)]
mod tests {
    use std::time::{Duration, SystemTime};

    use lune_domain::projects::Cwd;
    use lune_protocol::program_status::Message;
    use lune_protocol::said::Said;
    use lune_protocol::telemetry::TelemetryText;

    use super::{
        DATED_LATE, EXTENSION, File, NAME_BYTES_MAX, PiStatus, RawFile, RawPhase, RawResting,
        dated_since,
    };
    use crate::statuses::ActiveStatus;

    #[test]
    fn a_file_dated_since_its_process_started_stands() {
        let started = SystemTime::UNIX_EPOCH + Duration::from_secs(1_000);
        assert!(dated_since(started, started));
        assert!(
            dated_since(started - DATED_LATE, started),
            "a file dated a little late stands"
        );
        let earlier = started - DATED_LATE - Duration::from_nanos(1);
        assert!(
            !dated_since(earlier, started),
            "a file from an earlier process does not"
        );
    }

    #[test]
    fn a_file_dated_at_the_last_time_there_is_stands() {
        let secs = u64::try_from(i64::MAX).unwrap();
        let last = SystemTime::UNIX_EPOCH
            .checked_add(Duration::new(secs, 999_999_999))
            .unwrap();
        assert_eq!(
            last.checked_add(DATED_LATE),
            None,
            "nothing is later than the last time"
        );
        assert!(dated_since(last, SystemTime::now()));
    }

    #[test]
    fn pi_status_maps_stopped_and_legacy_idle_and_rejects_unknown_words() {
        let parse = |word, message| PiStatus::parse(word, message).map(PiStatus::into_active);
        assert_eq!(parse("stopped", None), Some(ActiveStatus::Stopped));
        assert_eq!(parse("idle", None), Some(ActiveStatus::Stopped));
        assert_eq!(
            parse("done", Some("ignored")),
            Some(ActiveStatus::Done { message: None })
        );
        assert_eq!(parse("busy", Some("ignored")), Some(ActiveStatus::Working));
        assert_eq!(
            parse("error", Some("  \x1b[31mrate\u{200b} limited  ")),
            Some(ActiveStatus::Error {
                message: Message::parse("message", "[31mrate limited").ok(),
            })
        );
        assert_eq!(
            parse("error", Some("   ")),
            Some(ActiveStatus::Error { message: None })
        );
        assert_eq!(parse("working", None), None);
        assert_eq!(parse("blocked", None), None);
        assert_eq!(parse("   ", None), None);
        assert_eq!(parse("unknown", None), None);
    }

    #[test]
    fn the_extension_bounds_a_session_file_as_luned_bounds_a_path() {
        let bound = format!(
            "const PATH_BYTES_MAX = {};",
            lune_domain::projects::PATH_BYTES_MAX
        );
        assert!(
            super::EXTENSION.lines().any(|line| line == bound),
            "{bound}"
        );
    }

    #[test]
    fn pi_file_validates_proc_start_status_and_phase_projection() {
        let base = |status: &str, proc_start: Option<&str>| RawFile {
            session_id: Said::new("s1".to_owned()).unwrap(),
            cwd: Cwd::parse("/w").unwrap(),
            status: status.to_owned(),
            status_message: None,
            status_since: 1_000,
            proc_start: proc_start.map(str::to_owned),
            mode: Some("tui".to_owned()),
            phase: None,
            prompt_open: None,
            name: None,
            telemetry: None,
            session_file: None,
        };
        assert!(File::parse(base("stopped", Some("42"))).is_ok());
        assert!(File::parse(base("stopped", Some(""))).is_err());
        assert!(File::parse(base("stopped", Some("   "))).is_err());
        assert!(File::parse(base("   ", Some("42"))).is_err());

        let mut relative = base("stopped", Some("42"));
        relative.session_file = Some("sessions/a.jsonl".to_owned());
        let relative = File::parse(relative).expect("a refused sessionFile keeps the status");
        assert_eq!(
            relative.transcript,
            super::SessionFile::Refused("is not absolute")
        );

        let mut consistent = base("waiting", Some("42"));
        consistent.phase = Some(RawPhase::Running {
            outcome: RawResting {
                status: "error".to_owned(),
                message: Some("boom".to_owned()),
            },
        });
        consistent.prompt_open = Some(true);
        assert!(File::parse(consistent).is_ok());

        let mut mismatched = base("done", Some("42"));
        mismatched.phase = Some(RawPhase::Running {
            outcome: RawResting {
                status: "done".to_owned(),
                message: None,
            },
        });
        mismatched.prompt_open = Some(true);
        assert!(File::parse(mismatched).is_err());

        let mut half_snapshot = base("done", Some("42"));
        half_snapshot.prompt_open = Some(false);
        assert!(File::parse(half_snapshot).is_err());

        let mut bad_outcome = base("busy", Some("42"));
        bad_outcome.phase = Some(RawPhase::Running {
            outcome: RawResting {
                status: "busy".to_owned(),
                message: None,
            },
        });
        bad_outcome.prompt_open = Some(false);
        assert!(File::parse(bad_outcome).is_err());
    }

    #[test]
    fn pi_file_names_its_agent_only_when_the_session_has_a_name() {
        let recorded: serde_json::Value =
            serde_json::from_str(include_str!("statuses/fixtures/pi/extension.json")).unwrap();
        let name_of = |said: &serde_json::Value| {
            let file = File::parse(serde_json::from_value(said.clone()).unwrap()).unwrap();
            file.name.map(|name| name.as_str().to_owned())
        };
        let steps = &recorded["steps"];
        assert_eq!(
            name_of(&steps["start"]),
            Some("lune recording".to_owned()),
            "pi started with --name"
        );
        assert_eq!(name_of(&steps["error"]), None, "pi started with no name");

        let mut blank = steps["start"].clone();
        blank["name"] = "   ".into();
        assert_eq!(name_of(&blank), None);

        let mut longest = steps["start"].clone();
        longest["name"] = format!(" {} ", "x".repeat(NAME_BYTES_MAX)).into();
        assert_eq!(
            name_of(&longest),
            Some("x".repeat(NAME_BYTES_MAX)),
            "the bound is on the trimmed name"
        );
        assert!(
            EXTENSION.contains(&format!("const NAME_BYTES_MAX = {NAME_BYTES_MAX};")),
            "the extension leaves out what pi.rs leaves out"
        );
        let mut long = steps["start"].clone();
        long["name"] = "x".repeat(NAME_BYTES_MAX + 1).into();
        assert_eq!(name_of(&long), None, "a name over the bound is left out");
    }

    #[test]
    fn pi_file_parses_telemetry_model_effort_context_and_cost() {
        let raw: RawFile = serde_json::from_value(serde_json::json!({
            "sessionId": "s1",
            "cwd": "/w",
            "status": "busy",
            "statusSince": 1000,
            "telemetry": {
                "model": "Opus 4.7 (high)",
                "effort": "HIGH",
                "context": {
                    "usedPercent": 1.9,
                    "windowTokens": 1_000_000,
                    "usedTokens": 19_000
                },
                "costUsd": 0.26
            }
        }))
        .unwrap();
        let file = File::parse(raw).unwrap();
        let telemetry = file.telemetry.expect("telemetry is parsed");
        assert_eq!(
            telemetry.model().map(TelemetryText::as_str),
            Some("Opus 4.7")
        );
        assert_eq!(telemetry.effort().map(TelemetryText::as_str), Some("high"));
        let context = telemetry.context().expect("context is present");
        assert_eq!(context.used_permille.get(), 19);
        assert_eq!(
            context.window_tokens.map(std::num::NonZeroU64::get),
            Some(1_000_000)
        );
        assert_eq!(context.used_tokens, Some(19_000));
        let usage = telemetry.usage().expect("usage is present");
        assert_eq!(usage.windows(), []);
        assert_eq!(usage.session_cost_micro_usd(), Some(260_000));
    }

    #[test]
    fn malformed_telemetry_fields_never_drop_pi_agent_parsing() {
        let raw: RawFile = serde_json::from_value(serde_json::json!({
            "sessionId": "s1",
            "cwd": "/w",
            "status": "busy",
            "statusSince": 1000,
            "telemetry": {
                "model": "Opus 4.7",
                "effort": "high",
                "context": {
                    "usedPercent": 12.5,
                    "windowTokens": 1e25,
                    "usedTokens": -3
                },
                "costUsd": "bad"
            }
        }))
        .unwrap();
        let file = File::parse(raw).unwrap();
        let telemetry = file.telemetry.expect("valid sibling fields remain");
        assert_eq!(
            telemetry.model().map(TelemetryText::as_str),
            Some("Opus 4.7")
        );
        assert_eq!(telemetry.context().unwrap().used_permille.get(), 125);
        assert_eq!(telemetry.context().unwrap().window_tokens, None);
        assert_eq!(telemetry.usage(), None);

        let non_object: RawFile = serde_json::from_value(serde_json::json!({
            "sessionId": "s1",
            "cwd": "/w",
            "status": "busy",
            "statusSince": 1000,
            "telemetry": "unexpected"
        }))
        .unwrap();
        let parsed = File::parse(non_object).unwrap();
        assert_eq!(parsed.telemetry, None);
    }

    #[test]
    fn verifying_an_open_extension_never_stamps_a_replacement() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join(super::EXTENSION_FILE);
        std::fs::write(&path, b"expected").unwrap();
        let open = std::fs::File::open(&path).unwrap();
        std::fs::rename(&path, dir.path().join("old")).unwrap();
        std::fs::write(&path, b"replaced").unwrap();

        let verified = super::verified_stamp(&open, b"expected").unwrap().unwrap();
        assert_ne!(verified, super::file_stamp(&path).unwrap());
        assert_eq!(super::verified_stamp(&open, b"replaced").unwrap(), None);
    }

    #[test]
    fn an_edit_preserving_extension_length_and_mtime_is_repaired() {
        let scratch = tempfile::tempdir().unwrap();
        let pi = scratch.path().join("agent");
        std::fs::create_dir(&pi).unwrap();
        let path = pi.join("extensions").join(super::EXTENSION_FILE);
        let mut files = super::AgentFiles::new(scratch.path(), Some(pi));
        assert!(!files.scan().1);
        let original = std::fs::read(&path).unwrap();
        let modified = path.metadata().unwrap().modified().unwrap();
        let mut edited = original.clone();
        edited[0] ^= 1;
        std::fs::write(&path, edited).unwrap();
        std::fs::File::open(&path)
            .unwrap()
            .set_modified(modified)
            .unwrap();
        let edited = super::file_stamp(&path).unwrap();
        let installed = files.installed.as_mut().unwrap();
        installed.stamp.ctime = edited.ctime;
        assert_eq!(installed.stamp, edited);
        assert!(!files.scan().1);
        assert_eq!(files.install_calls, 2);
        assert_eq!(std::fs::read(&path).unwrap(), original);
    }

    #[test]
    fn agent_files_caches_extension_stamp_and_reinstalls_on_delete_or_edit() {
        let scratch = tempfile::tempdir().unwrap();
        let lune = scratch.path().join("lune");
        let pi = scratch.path().join("pi");
        std::fs::create_dir(&lune).unwrap();
        std::fs::create_dir(&pi).unwrap();
        let expected = super::extension(&lune).unwrap();
        let installed_path = pi.join("extensions").join(super::EXTENSION_FILE);

        let mut files = super::AgentFiles::new(&lune, Some(pi));
        assert!(!files.scan().1);
        assert_eq!(files.install_calls, 1);
        assert_eq!(std::fs::read_to_string(&installed_path).unwrap(), expected);
        let first_stamp = super::file_stamp(&installed_path).unwrap();

        let installed = files.installed.as_mut().unwrap();
        let (since, _) = installed.recheck.as_mut().unwrap();
        *since -= super::CTIME_GRANULARITY;
        assert!(!files.scan().1);
        assert!(files.installed.as_ref().unwrap().recheck.is_none());
        assert!(!files.scan().1);
        assert_eq!(files.install_calls, 1);
        assert_eq!(super::file_stamp(&installed_path), Some(first_stamp));

        std::fs::remove_file(&installed_path).unwrap();
        assert!(!files.scan().1);
        assert_eq!(files.install_calls, 2);
        assert_eq!(std::fs::read_to_string(&installed_path).unwrap(), expected);
        let after_delete_stamp = super::file_stamp(&installed_path).unwrap();

        assert!(!files.scan().1);
        assert_eq!(files.install_calls, 2);
        assert_eq!(super::file_stamp(&installed_path), Some(after_delete_stamp));

        std::fs::write(&installed_path, "tampered").unwrap();
        assert!(!files.scan().1);
        assert_eq!(files.install_calls, 3);
        assert_eq!(std::fs::read_to_string(&installed_path).unwrap(), expected);

        assert!(!files.scan().1);
        assert_eq!(files.install_calls, 3);
    }
}

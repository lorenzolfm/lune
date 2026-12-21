use std::collections::{HashMap, hash_map::Entry};
use std::fs::{self, File, Metadata, OpenOptions, Permissions, TryLockError};
use std::io::{self, ErrorKind, Read as _, Write as _};
use std::num::NonZeroU64;
use std::os::unix::fs::{MetadataExt as _, OpenOptionsExt as _, PermissionsExt as _};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{Duration, Instant, SystemTime};

use lune_protocol::telemetry::{ContextWindow, UsedPermille};
use serde_json::{Map, Value};

use crate::agent::{FILE_BYTES_MAX, named_pid};
use crate::log;
use crate::process::{self, AgentId};
use crate::statuses::SOURCE_AGENTS_MAX;
use crate::watch::{self, Troubles};

const DEPTH_VAR_PLACEHOLDER: &str = "__LUNE_HOOK_DEPTH__";

const SCRIPT_BODY: &str = r#"if [ -n "$__LUNE_HOOK_DEPTH__" ]; then
    exit 0
fi
__LUNE_HOOK_DEPTH__=1
export __LUNE_HOOK_DEPTH__
wrote=0
size=0
buf=""
if [ -d "$dir" ] && [ ! -L "$dir" ] && [ -O "$dir" ]; then
    tmp="$dir/.$$.tmp"
    buf="$dir/.$$.in"
    if if [ -n "$chain" ]; then dd ibs=1 obs=4096 count=65001; else head -c 65001; fi > "$buf" 2>/dev/null; then
        wrote=1
        set -- $(wc -c < "$buf" 2>/dev/null)
        size=$1
        case $size in ''|*[!0-9]*) size=65001 ;; esac
        if [ "$size" -gt 0 ] && [ "$size" -le 65000 ]; then
            start=""
            if [ -r "/proc/$PPID/stat" ] && IFS= read -r line < "/proc/$PPID/stat" 2>/dev/null; then
                rest=${line##*)}
                set -- $rest
                shift 19 2>/dev/null && start=$1
                case $start in ''|*[!0-9]*) start="" ;; esac
            fi
            if [ -n "$start" ]; then
                printf '{"procStart":"%s","state":' "$start" > "$tmp" 2>/dev/null
            else
                printf '{"procStart":null,"state":' > "$tmp" 2>/dev/null
            fi && cat "$buf" >> "$tmp" 2>/dev/null && printf '}\n' >> "$tmp" 2>/dev/null && mv -f "$tmp" "$dir/$PPID.json" 2>/dev/null
            rm -f "$tmp" 2>/dev/null
        fi
    else
        rm -f "$buf" 2>/dev/null
        buf=""
    fi
fi
if [ -n "$chain" ]; then
    if [ "$wrote" = 1 ]; then
        if [ "$size" -gt 65000 ]; then
            { cat "$buf"; cat; } | sh -c "$chain"
        else
            sh -c "$chain" < "$buf"
        fi
        code=$?
        rm -f "$buf" 2>/dev/null
        exit "$code"
    fi
    exec sh -c "$chain"
fi
[ -n "$buf" ] && rm -f "$buf" 2>/dev/null
exit 0
"#;

pub(crate) const CHAIN_PREFIX: &str = "# lune-chain: ";

const DATED_LATE: Duration = Duration::from_secs(1);

const TORN: Duration = Duration::from_secs(1);

const FILES_MAX: usize = SOURCE_AGENTS_MAX;

const SCRIPT_BYTES_MAX: u64 = 64 * 1024;

pub(crate) const SETTINGS_BYTES_MAX: u64 = 1024 * 1024;

static TEMP_SEQ: AtomicU64 = AtomicU64::new(0);

const _: () = assert!(FILES_MAX > 0);
const _: () = assert!(SCRIPT_BYTES_MAX <= SETTINGS_BYTES_MAX);
const _: () = assert!(DATED_LATE.as_secs() > 0);
const _: () = assert!(TORN.as_secs() > 0);

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct FileStamp {
    pub(crate) ino: u64,
    pub(crate) len: u64,
    pub(crate) mode: u32,
    pub(crate) modified: Option<SystemTime>,
}

pub(crate) fn file_stamp_of(meta: &Metadata) -> FileStamp {
    FileStamp {
        ino: meta.ino(),
        len: meta.len(),
        mode: meta.permissions().mode() & 0o777,
        modified: meta.modified().ok(),
    }
}

pub(crate) fn file_stamp(path: &Path) -> Option<FileStamp> {
    let meta = fs::metadata(path).ok()?;
    Some(file_stamp_of(&meta))
}

pub(crate) struct FileLock(File);

impl FileLock {
    pub(crate) fn try_acquire(path: &Path) -> io::Result<Option<Self>> {
        let file = OpenOptions::new()
            .create(true)
            .truncate(false)
            .write(true)
            .open(path)?;
        match file.try_lock() {
            Ok(()) => Ok(Some(FileLock(file))),
            Err(TryLockError::WouldBlock) => Ok(None),
            Err(TryLockError::Error(error)) => Err(error),
        }
    }
}

impl Drop for FileLock {
    fn drop(&mut self) {
        let _ = self.0.unlock();
    }
}

pub(crate) fn temp_file_pid(path: &Path) -> Option<u32> {
    let name = path.file_name()?.to_str()?;
    let rest = name.strip_prefix('.')?;
    let stem = rest
        .strip_suffix(".tmp")
        .or_else(|| rest.strip_suffix(".in"))?;
    let pid = stem.parse::<u32>().ok()?;
    if pid.to_string() != stem {
        return None;
    }
    (pid > 1).then_some(pid)
}

pub(crate) fn read_bounded_file(file: File, bytes_max: u64) -> io::Result<Vec<u8>> {
    assert!(bytes_max > 0);
    let mut bytes = Vec::new();
    file.take(bytes_max + 1).read_to_end(&mut bytes)?;
    let len = u64::try_from(bytes.len()).expect("a length under a u64 limit fits a u64");
    if len <= bytes_max {
        Ok(bytes)
    } else {
        let why = format!("it holds more than {bytes_max} bytes");
        Err(io::Error::new(ErrorKind::FileTooLarge, why))
    }
}

pub(crate) fn read_bounded(path: &Path, bytes_max: u64) -> io::Result<Vec<u8>> {
    read_bounded_file(File::open(path)?, bytes_max)
}

pub(crate) fn dated_since(modified: SystemTime, started: SystemTime) -> bool {
    modified
        .checked_add(DATED_LATE)
        .is_none_or(|late| started <= late)
}

pub(crate) fn atomic_write(path: &Path, bytes: &[u8], mode: u32) -> io::Result<FileStamp> {
    let written = atomic_write_if(path, bytes, mode, || Ok(true))?;
    Ok(written.expect("a write that waits on nothing is made"))
}

pub(crate) fn atomic_write_if(
    path: &Path,
    bytes: &[u8],
    mode: u32,
    holds: impl FnOnce() -> io::Result<bool>,
) -> io::Result<Option<FileStamp>> {
    assert_eq!(mode & !0o777, 0);
    let dir = path
        .parent()
        .expect("atomic write target has a parent directory");
    let file_name = path
        .file_name()
        .and_then(|name| name.to_str())
        .expect("atomic write target has a UTF-8 file name");
    let seq = TEMP_SEQ.fetch_add(1, Ordering::Relaxed);
    let new = dir.join(format!(".{file_name}.{}.{seq}.new", std::process::id()));
    let write_and_rename = || -> io::Result<Option<FileStamp>> {
        let mut file = OpenOptions::new()
            .write(true)
            .create_new(true)
            .mode(mode)
            .open(&new)?;
        file.write_all(bytes)?;
        file.set_permissions(Permissions::from_mode(mode))?;
        let stamp = file_stamp_of(&file.metadata()?);
        drop(file);
        if !holds()? {
            return Ok(None);
        }
        fs::rename(&new, path)?;
        Ok(Some(stamp))
    };
    let written = write_and_rename();
    if !matches!(written, Ok(Some(_)))
        && let Err(error) = fs::remove_file(&new)
        && error.kind() != ErrorKind::NotFound
    {
        log::say(&format!("{}: {error}", new.display()));
    }
    written
}

pub(crate) fn write_script(
    script_path: &Path,
    text: &str,
    existing: Option<&[u8]>,
) -> io::Result<FileStamp> {
    let matches = match existing {
        Some(there) => there == text.as_bytes(),
        None => match read_bounded(script_path, SCRIPT_BYTES_MAX) {
            Ok(there) => there == text.as_bytes(),
            Err(error) if error.kind() == ErrorKind::NotFound => false,
            Err(error) => return Err(error),
        },
    };
    if matches {
        match fs::metadata(script_path) {
            Ok(meta) if meta.permissions().mode() & 0o100 != 0 => {
                return Ok(file_stamp_of(&meta));
            }
            Ok(_) => {}
            Err(error) if error.kind() == ErrorKind::NotFound => {}
            Err(error) => return Err(error),
        }
    }
    atomic_write(script_path, text.as_bytes(), 0o700)
}

pub(crate) fn shell_quote(text: &str) -> String {
    let quoted = format!("'{}'", text.replace('\'', r"'\''"));
    assert!(quoted.starts_with('\''));
    assert!(quoted.ends_with('\''));
    quoted
}

#[derive(Debug, PartialEq, Eq)]
pub(crate) struct ExternalCommand(String);

impl ExternalCommand {
    pub(crate) fn parse(
        raw: &str,
        script_path: &Path,
        script_file: &str,
        ours: &str,
    ) -> io::Result<Option<Self>> {
        let trimmed = raw.trim();
        if trimmed.is_empty() {
            return Ok(None);
        }
        if is_own_command(trimmed, script_path, script_file, ours) {
            return Err(io::Error::new(
                ErrorKind::InvalidData,
                format!("{script_file} chains back into itself"),
            ));
        }
        Ok(Some(Self(trimmed.to_owned())))
    }

    pub(crate) fn as_str(&self) -> &str {
        &self.0
    }
}

pub(crate) fn render_script(
    lune: &Path,
    folder: &str,
    depth_var: &str,
    chain: Option<&ExternalCommand>,
) -> io::Result<String> {
    let dir = lune.join(folder);
    let Some(dir) = dir.to_str() else {
        return Err(io::Error::new(
            ErrorKind::InvalidData,
            "the daemon's folder is not UTF-8",
        ));
    };
    assert_ne!(dir, "");
    assert_ne!(depth_var, "");
    let chain = chain.map(ExternalCommand::as_str);
    let chain_json = serde_json::to_string(&chain)?;
    let dir_sh = shell_quote(dir);
    let chain_sh = shell_quote(chain.unwrap_or(""));
    let body = SCRIPT_BODY.replace(DEPTH_VAR_PLACEHOLDER, depth_var);
    assert!(!body.contains(DEPTH_VAR_PLACEHOLDER));
    let rendered = format!(
        "#!/bin/sh\n{CHAIN_PREFIX}{chain_json}\nset -f\ndir={dir_sh}\nchain={chain_sh}\n{body}"
    );
    assert!(
        rendered
            .lines()
            .nth(1)
            .is_some_and(|line| line.starts_with(CHAIN_PREFIX))
    );
    Ok(rendered)
}

pub(crate) fn parse_chain(
    bytes: &[u8],
    script_path: &Path,
    script_file: &str,
    ours: &str,
) -> io::Result<Option<ExternalCommand>> {
    let text = std::str::from_utf8(bytes)
        .map_err(|error| io::Error::new(ErrorKind::InvalidData, error))?;
    let Some(line) = text
        .lines()
        .take(4)
        .find_map(|line| line.strip_prefix(CHAIN_PREFIX))
    else {
        return Err(io::Error::new(
            ErrorKind::InvalidData,
            format!("{script_file} is missing its {CHAIN_PREFIX}header"),
        ));
    };
    let raw = serde_json::from_str::<Option<String>>(line)
        .map_err(|error| io::Error::new(ErrorKind::InvalidData, error))?;
    match raw {
        Some(command) => ExternalCommand::parse(&command, script_path, script_file, ours),
        None => Ok(None),
    }
}

pub(crate) fn read_script_and_chain(
    script_path: &Path,
    script_file: &str,
    ours: &str,
) -> io::Result<Option<(Vec<u8>, Option<ExternalCommand>)>> {
    let bytes = match read_bounded(script_path, SCRIPT_BYTES_MAX) {
        Ok(bytes) => bytes,
        Err(error) if error.kind() == ErrorKind::NotFound => return Ok(None),
        Err(error) => return Err(error),
    };
    let chain = parse_chain(&bytes, script_path, script_file, ours)?;
    Ok(Some((bytes, chain)))
}

pub(crate) fn is_own_command(
    command: &str,
    script_path: &Path,
    script_file: &str,
    ours: &str,
) -> bool {
    let Some(path) = script_path.to_str() else {
        return false;
    };
    if command == ours
        || command == path
        || command == format!("exec {path}")
        || command.contains(path)
    {
        return true;
    }
    let suffix = format!("/{script_file}");
    command
        .split(|c: char| c.is_whitespace() || matches!(c, '\'' | '"' | ';' | '&' | '|' | '(' | ')'))
        .any(|token| token == script_file || token.ends_with(&suffix))
}

pub(crate) enum SettingsSnapshot {
    Missing,
    Present {
        map: Map<String, Value>,
        text: String,
        stamp: FileStamp,
        mode: u32,
    },
}

impl SettingsSnapshot {
    pub(crate) fn map(&self) -> Option<&Map<String, Value>> {
        match self {
            SettingsSnapshot::Missing => None,
            SettingsSnapshot::Present { map, .. } => Some(map),
        }
    }

    pub(crate) fn into_map(self) -> Map<String, Value> {
        match self {
            SettingsSnapshot::Missing => Map::new(),
            SettingsSnapshot::Present { map, .. } => map,
        }
    }

    pub(crate) fn into_map_and_text(self) -> (Map<String, Value>, Option<String>) {
        match self {
            SettingsSnapshot::Missing => (Map::new(), None),
            SettingsSnapshot::Present { map, text, .. } => (map, Some(text)),
        }
    }

    pub(crate) fn stamp(&self) -> Option<FileStamp> {
        match self {
            SettingsSnapshot::Missing => None,
            SettingsSnapshot::Present { stamp, .. } => Some(*stamp),
        }
    }

    pub(crate) fn mode(&self) -> u32 {
        match self {
            SettingsSnapshot::Missing => 0o600,
            SettingsSnapshot::Present { mode, .. } => *mode,
        }
    }
}

pub(crate) fn read_settings(settings_path: &Path) -> io::Result<SettingsSnapshot> {
    let file = match File::open(settings_path) {
        Ok(file) => file,
        Err(error) if error.kind() == ErrorKind::NotFound => return Ok(SettingsSnapshot::Missing),
        Err(error) => return Err(error),
    };
    let meta = file.metadata()?;
    let stamp = file_stamp_of(&meta);
    let mode = stamp.mode;
    let bytes = read_bounded_file(file, SETTINGS_BYTES_MAX)?;
    let text = std::str::from_utf8(&bytes)
        .map_err(|error| io::Error::new(ErrorKind::InvalidData, error))?;
    let map = if text.trim().is_empty() {
        Map::new()
    } else {
        match serde_json::from_str::<Value>(text) {
            Ok(Value::Object(map)) => map,
            Ok(_) => {
                let why = format!("{} is not a JSON object", settings_path.display());
                return Err(io::Error::new(ErrorKind::InvalidData, why));
            }
            Err(error) => return Err(io::Error::new(ErrorKind::InvalidData, error)),
        }
    };
    let text = text.to_owned();
    Ok(SettingsSnapshot::Present {
        map,
        text,
        stamp,
        mode,
    })
}

#[derive(Debug, PartialEq, Eq)]
pub(crate) enum ChainSource {
    None,
    External(ExternalCommand),
    FromExistingScript,
}

#[derive(Debug, PartialEq, Eq)]
pub(crate) enum HookAction {
    LeaveUntouched,
    RefreshScript,
    Wire(ChainSource),
}

pub(crate) fn decide_hook_action(
    settings: Option<&Map<String, Value>>,
    settings_file: &str,
    settings_key: &str,
    script_path: &Path,
    script_file: &str,
    ours: &str,
    allow_null: bool,
) -> io::Result<HookAction> {
    match settings.and_then(|map| map.get(settings_key)) {
        Some(Value::Bool(false)) => Ok(HookAction::LeaveUntouched),
        Some(Value::Bool(true)) | None => Ok(HookAction::Wire(ChainSource::None)),
        Some(Value::Null) if allow_null => Ok(HookAction::Wire(ChainSource::None)),
        Some(Value::Object(entry)) => {
            match entry.get("enabled") {
                None | Some(Value::Bool(true)) => {}
                Some(Value::Bool(false)) => return Ok(HookAction::LeaveUntouched),
                Some(_) => {
                    return Err(io::Error::new(
                        ErrorKind::InvalidData,
                        format!("{settings_file}: {settings_key}.enabled is not a boolean"),
                    ));
                }
            }
            match entry.get("type") {
                None => {}
                Some(Value::String(kind)) if kind == "command" => {}
                Some(Value::String(_)) => return Ok(HookAction::LeaveUntouched),
                Some(_) => {
                    return Err(io::Error::new(
                        ErrorKind::InvalidData,
                        format!("{settings_file}: {settings_key}.type is not a string"),
                    ));
                }
            }
            match entry.get("command") {
                None => Ok(HookAction::Wire(ChainSource::None)),
                Some(Value::String(raw)) => {
                    let trimmed = raw.trim();
                    if trimmed == ours {
                        Ok(HookAction::RefreshScript)
                    } else if is_own_command(trimmed, script_path, script_file, ours) {
                        Ok(HookAction::Wire(ChainSource::FromExistingScript))
                    } else {
                        match ExternalCommand::parse(trimmed, script_path, script_file, ours)? {
                            Some(cmd) => Ok(HookAction::Wire(ChainSource::External(cmd))),
                            None => Ok(HookAction::Wire(ChainSource::None)),
                        }
                    }
                }
                Some(_) => Err(io::Error::new(
                    ErrorKind::InvalidData,
                    format!("{settings_file}: {settings_key}.command is not a string"),
                )),
            }
        }
        Some(_) => Err(io::Error::new(
            ErrorKind::InvalidData,
            format!("{settings_file}: {settings_key} is neither an object nor a boolean"),
        )),
    }
}

pub(crate) enum ScanRead<T> {
    Live(T),
    Skip,
    Stale,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct StatusStamp {
    file: FileStamp,
    device: u64,
    ctime: (i64, i64),
}

impl StatusStamp {
    fn of(meta: &Metadata) -> Self {
        Self {
            file: file_stamp_of(meta),
            device: meta.dev(),
            ctime: (meta.ctime(), meta.ctime_nsec()),
        }
    }
}

pub(crate) struct StatusFile {
    pub(crate) bytes: Vec<u8>,
    pub(crate) modified: SystemTime,
}

impl StatusFile {
    fn read(path: &Path) -> io::Result<(StatusStamp, Self)> {
        let file = File::open(path)?;
        let meta = file.metadata()?;
        let modified = meta.modified()?;
        let bytes = read_bounded_file(file, FILE_BYTES_MAX)?;
        Ok((StatusStamp::of(&meta), Self { bytes, modified }))
    }
}

struct CachedProcess<T> {
    started: SystemTime,
    read: CachedRead<T>,
}

enum CachedRead<T> {
    Complete {
        stamp: Option<StatusStamp>,
        value: Option<T>,
    },
    Torn {
        since: Instant,
        value: T,
    },
}

impl<T: Clone> CachedRead<T> {
    fn value(&self) -> Option<&T> {
        match self {
            Self::Complete { value, .. } => value.as_ref(),
            Self::Torn { value, .. } => Some(value),
        }
    }

    fn refresh(
        cached: Option<Self>,
        path: &Path,
        troubles: &mut Troubles,
        parse: impl FnOnce(StatusFile, Option<&T>, &mut Troubles) -> io::Result<ScanRead<T>>,
    ) -> Option<Self> {
        if let Some(Self::Complete {
            stamp: Some(expected),
            ..
        }) = &cached
            && fs::metadata(path).is_ok_and(|meta| StatusStamp::of(&meta) == *expected)
        {
            return cached;
        }
        let previous = cached.as_ref().and_then(Self::value);
        let result = StatusFile::read(path).and_then(|(stamp, status)| {
            parse(status, previous, troubles).map(|outcome| (stamp, outcome))
        });
        match result {
            Ok((stamp, ScanRead::Live(value))) => Some(Self::Complete {
                stamp: Some(stamp),
                value: Some(value),
            }),
            Ok((stamp, ScanRead::Skip)) => Some(Self::Complete {
                stamp: Some(stamp),
                value: None,
            }),
            Ok((_, ScanRead::Stale)) => {
                HookScanner::<T>::reap(path, troubles);
                None
            }
            Err(error) if error.kind() == ErrorKind::NotFound => None,
            Err(error) => {
                match cached {
                    Some(Self::Complete {
                        value: Some(value), ..
                    }) => {
                        return Some(Self::Torn {
                            since: Instant::now(),
                            value,
                        });
                    }
                    Some(torn @ Self::Torn { since, .. }) if since.elapsed() < TORN => {
                        return Some(torn);
                    }
                    _ => {}
                }
                troubles.say(format!("{}: {error}", path.display()));
                None
            }
        }
    }
}

pub(crate) struct HookScanner<T> {
    dir: PathBuf,
    processes: HashMap<AgentId, CachedProcess<T>>,
}

impl<T: Clone> HookScanner<T> {
    pub(crate) fn new(dir: PathBuf) -> Self {
        if let Err(error) = fs::create_dir(&dir)
            && error.kind() != ErrorKind::AlreadyExists
        {
            log::say(&format!("{}: {error}", dir.display()));
        }
        Self {
            dir,
            processes: HashMap::new(),
        }
    }

    pub(crate) fn dir(&self) -> &Path {
        &self.dir
    }

    pub(crate) fn invalidate(&mut self) {
        for process in self.processes.values_mut() {
            if let CachedRead::Complete { stamp, .. } = &mut process.read {
                *stamp = None;
            }
        }
    }

    fn reap(path: &Path, troubles: &mut Troubles) {
        if let Err(error) = fs::remove_file(path)
            && error.kind() != ErrorKind::NotFound
        {
            troubles.say(format!("{}: {error}", path.display()));
        }
    }

    pub(crate) fn scan<F>(&mut self, troubles: &mut Troubles, mut parse_entry: F) -> (Vec<T>, bool)
    where
        F: FnMut(
            StatusFile,
            &AgentId,
            SystemTime,
            Option<&T>,
            &mut Troubles,
        ) -> io::Result<ScanRead<T>>,
    {
        let mut retry = false;
        let mut paths = match watch::listed(&self.dir) {
            Ok(paths) => paths,
            Err(error) => {
                retry = true;
                troubles.say(format!("{}: {error}", self.dir.display()));
                Vec::new()
            }
        };
        if paths.len() > FILES_MAX {
            troubles.say(format!(
                "{}: {} files exceed the limit of {FILES_MAX}",
                self.dir.display(),
                paths.len()
            ));
            paths.sort();
            paths.truncate(FILES_MAX);
        }
        assert!(paths.len() <= FILES_MAX);
        let paths_count = paths.len();
        let mut processes = HashMap::with_capacity(paths_count);
        let mut entries = Vec::with_capacity(paths_count);
        for path in paths {
            if let Some(temp_pid) = temp_file_pid(&path) {
                if process::start(temp_pid).is_none() {
                    Self::reap(&path, troubles);
                }
                continue;
            }
            let Some(pid) = named_pid(&path) else {
                continue;
            };
            let Some(start) = process::start(pid.get()) else {
                Self::reap(&path, troubles);
                continue;
            };
            let id = AgentId::new(pid, start);
            let Entry::Vacant(slot) = processes.entry(id) else {
                continue;
            };
            let id = slot.key();
            let cached = self.processes.remove(id);
            let Some(started) = cached
                .as_ref()
                .map(|it| it.started)
                .or_else(|| process::started(pid.get()))
            else {
                continue;
            };
            let Some(read) = CachedRead::refresh(
                cached.map(|process| process.read),
                &path,
                troubles,
                |status, previous, troubles| parse_entry(status, id, started, previous, troubles),
            ) else {
                continue;
            };
            if let Some(value) = read.value() {
                entries.push(value.clone());
            }
            retry |= matches!(read, CachedRead::Torn { .. });
            slot.insert(CachedProcess { started, read });
        }
        assert!(processes.len() <= paths_count);
        assert!(entries.len() <= processes.len());
        self.processes = processes;
        (entries, retry)
    }
}

pub(crate) fn parse_nonneg_secs(value: &Value) -> Option<u64> {
    if let Some(secs) = value.as_u64() {
        return Some(secs);
    }
    let secs = value
        .as_f64()
        .filter(|secs| secs.is_finite() && *secs >= 0.0)?;
    let rounded = secs.round();
    (rounded <= u64::MAX as f64).then_some(rounded as u64)
}

pub(crate) fn parse_context(raw: &Value, null_usage_is_zero: bool) -> Option<ContextWindow> {
    let raw = raw.as_object()?;
    let window_tokens = raw
        .get("context_window_size")
        .and_then(Value::as_u64)
        .and_then(NonZeroU64::new);
    let unused =
        (null_usage_is_zero && raw.get("current_usage").is_some_and(Value::is_null)).then_some(0);
    let used_tokens = raw
        .get("current_usage")
        .and_then(Value::as_object)
        .and_then(|usage| {
            let input = usage.get("input_tokens").and_then(Value::as_u64);
            let cache_creation = usage
                .get("cache_creation_input_tokens")
                .and_then(Value::as_u64);
            let cache_read = usage.get("cache_read_input_tokens").and_then(Value::as_u64);
            if input.is_none() && cache_creation.is_none() && cache_read.is_none() {
                return None;
            }
            Some(
                input
                    .unwrap_or(0)
                    .saturating_add(cache_creation.unwrap_or(0))
                    .saturating_add(cache_read.unwrap_or(0)),
            )
        })
        .or(unused);
    let used_permille = raw
        .get("used_percentage")
        .and_then(Value::as_f64)
        .and_then(UsedPermille::of_percent)
        .or_else(|| Some(UsedPermille::of_ratio(used_tokens?, window_tokens?)))?;
    Some(ContextWindow {
        used_permille,
        window_tokens,
        used_tokens,
    })
}

#[cfg(test)]
mod tests {
    use serde_json::json;

    use super::*;

    #[test]
    fn render_script_substitutes_depth_guard_variable() {
        let scratch = tempfile::tempdir().unwrap();
        let agy_script =
            render_script(scratch.path(), "agy", "LUNE_AGY_TITLE_DEPTH", None).unwrap();
        assert!(agy_script.contains("if [ -n \"$LUNE_AGY_TITLE_DEPTH\" ]; then"));
        assert!(agy_script.contains("LUNE_AGY_TITLE_DEPTH=1\nexport LUNE_AGY_TITLE_DEPTH\n"));
        assert!(!agy_script.contains("LUNE_CLAUDE_STATUS_DEPTH"));
        assert!(!agy_script.contains(DEPTH_VAR_PLACEHOLDER));

        let claude_script =
            render_script(scratch.path(), "claude", "LUNE_CLAUDE_STATUS_DEPTH", None).unwrap();
        assert!(claude_script.contains("if [ -n \"$LUNE_CLAUDE_STATUS_DEPTH\" ]; then"));
        assert!(
            claude_script.contains("LUNE_CLAUDE_STATUS_DEPTH=1\nexport LUNE_CLAUDE_STATUS_DEPTH\n")
        );
        assert!(!claude_script.contains("LUNE_AGY_TITLE_DEPTH"));
        assert!(!claude_script.contains(DEPTH_VAR_PLACEHOLDER));
    }

    #[test]
    fn render_script_keeps_a_chain_that_holds_the_depth_placeholder() {
        let scratch = tempfile::tempdir().unwrap();
        let script_path = Path::new("/tmp/lune-title.sh");
        let script_file = "lune-title.sh";
        let ours = "exec '/tmp/lune-title.sh'";
        let raw = format!("echo {DEPTH_VAR_PLACEHOLDER}");
        let chain = ExternalCommand::parse(&raw, script_path, script_file, ours)
            .unwrap()
            .unwrap();

        let script =
            render_script(scratch.path(), "agy", "LUNE_AGY_TITLE_DEPTH", Some(&chain)).unwrap();

        assert!(script.contains("LUNE_AGY_TITLE_DEPTH=1\n"));
        assert!(script.contains(&format!("\nchain='{raw}'\n")));
        assert_eq!(
            parse_chain(script.as_bytes(), script_path, script_file, ours).unwrap(),
            Some(chain)
        );
    }

    #[test]
    fn decide_hook_action_handles_null_according_to_flag() {
        let settings = json!({ "title": null, "statusLine": null });
        let map = settings.as_object().unwrap();
        let script_path = Path::new("/tmp/lune-hook.sh");
        let ours = "exec '/tmp/lune-hook.sh'";

        let rejected = decide_hook_action(
            Some(map),
            "settings.json",
            "title",
            script_path,
            "lune-title.sh",
            ours,
            false,
        );
        let error = rejected.unwrap_err();
        assert_eq!(error.kind(), ErrorKind::InvalidData);
        assert_eq!(
            error.to_string(),
            "settings.json: title is neither an object nor a boolean"
        );

        let accepted = decide_hook_action(
            Some(map),
            "settings.json",
            "statusLine",
            script_path,
            "lune-statusline.sh",
            ours,
            true,
        )
        .unwrap();
        assert_eq!(accepted, HookAction::Wire(ChainSource::None));
    }

    #[test]
    fn parse_context_toggles_null_current_usage_handling() {
        let fresh = json!({
            "context_window_size": 1_000_000,
            "current_usage": null,
            "used_percentage": null
        });
        assert_eq!(parse_context(&fresh, false), None);

        let zeroed = parse_context(&fresh, true).unwrap();
        assert_eq!(zeroed.used_permille, UsedPermille::ZERO);
        assert_eq!(zeroed.used_tokens, Some(0));
        assert_eq!(zeroed.window_tokens.map(NonZeroU64::get), Some(1_000_000));
    }

    #[test]
    fn hook_scanner_retains_cached_entry_during_torn_read_and_reaps_dead_files() {
        let scratch = tempfile::tempdir().unwrap();
        let dir = scratch.path().join("hook");
        let mut scanner = HookScanner::<String>::new(dir.clone());
        let mut troubles = Troubles::default();

        let dead_json = dir.join("99999999.json");
        let dead_tmp = dir.join(".99999999.tmp");
        fs::write(&dead_json, "dead").unwrap();
        fs::write(&dead_tmp, "dead").unwrap();

        let pid = std::process::id();
        let live_file = dir.join(format!("{pid}.json"));
        fs::write(&live_file, "ok").unwrap();

        let reader = |status: StatusFile,
                      _id: &AgentId,
                      _started: SystemTime,
                      _prev: Option<&String>,
                      _troubles: &mut Troubles|
         -> io::Result<ScanRead<String>> {
            let text = String::from_utf8(status.bytes).unwrap();
            if text == "ok" {
                Ok(ScanRead::Live(text))
            } else {
                Err(io::Error::new(ErrorKind::InvalidData, "torn"))
            }
        };

        let (first, retry) = scanner.scan(&mut troubles, reader);
        troubles.done();
        assert!(!retry);
        assert_eq!(first, vec!["ok".to_owned()]);
        assert!(!dead_json.exists());
        assert!(!dead_tmp.exists());

        fs::write(&live_file, "{truncated").unwrap();
        let (during_torn, retry) = scanner.scan(&mut troubles, reader);
        troubles.done();
        assert!(retry);
        assert_eq!(during_torn, first);

        scanner.invalidate();
        let cached = scanner.processes.values_mut().next().unwrap();
        let CachedRead::Torn { since, .. } = &mut cached.read else {
            panic!("invalidation must preserve the torn read deadline");
        };
        *since -= TORN;
        let (expired, retry) = scanner.scan(&mut troubles, reader);
        assert!(!retry);
        assert_eq!(expired, Vec::<String>::new());
        assert!(scanner.processes.is_empty());
    }

    #[test]
    fn hook_scanner_rereads_when_only_ctime_changes() {
        let scratch = tempfile::tempdir().unwrap();
        let dir = scratch.path().join("hook");
        let mut scanner = HookScanner::new(dir.clone());
        let mut troubles = Troubles::default();
        let path = dir.join(format!("{}.json", std::process::id()));
        fs::write(&path, "old").unwrap();
        let before = fs::metadata(&path).unwrap();
        let parse = |status: StatusFile,
                     _: &AgentId,
                     _: SystemTime,
                     _: Option<&String>,
                     _: &mut Troubles| {
            Ok(ScanRead::Live(String::from_utf8(status.bytes).unwrap()))
        };
        assert_eq!(
            scanner.scan(&mut troubles, parse),
            (vec!["old".to_owned()], false)
        );

        let cached = scanner.processes.values_mut().next().unwrap();
        let CachedRead::Complete {
            stamp: Some(stamp), ..
        } = &mut cached.read
        else {
            panic!("expected a cached status");
        };
        let mut file = File::create(&path).unwrap();
        file.write_all(b"new").unwrap();
        file.set_modified(before.modified().unwrap()).unwrap();
        drop(file);
        let after = StatusStamp::of(&fs::metadata(&path).unwrap());
        assert_eq!(stamp.device, after.device);
        stamp.ctime = (after.ctime.0 - 1, after.ctime.1);
        assert_eq!(file_stamp(&path), Some(file_stamp_of(&before)));
        assert_eq!(
            scanner.scan(&mut troubles, parse),
            (vec!["new".to_owned()], false)
        );
    }

    #[test]
    fn hook_scanner_skips_unchanged_files_and_rereads_on_update_or_invalidation() {
        let scratch = tempfile::tempdir().unwrap();
        let dir = scratch.path().join("hook");
        let mut scanner = HookScanner::<String>::new(dir.clone());
        let mut troubles = Troubles::default();

        let pid = std::process::id();
        let live_file = dir.join(format!("{pid}.json"));
        atomic_write(&live_file, b"v1", 0o600).unwrap();

        let mut reads = 0usize;
        let mut seen_previous = Vec::new();
        let run_scan = |scanner: &mut HookScanner<String>,
                        troubles: &mut Troubles,
                        reads: &mut usize,
                        seen_previous: &mut Vec<Option<String>>| {
            let result = scanner.scan(troubles, |status, _id, _started, prev, _troubles| {
                *reads += 1;
                seen_previous.push(prev.cloned());
                match String::from_utf8(status.bytes).unwrap().as_str() {
                    "skip" => Ok(ScanRead::Skip),
                    "torn" => Err(io::Error::new(ErrorKind::InvalidData, "torn")),
                    text => Ok(ScanRead::Live(text.to_owned())),
                }
            });
            troubles.done();
            result
        };

        let (first, retry) = run_scan(&mut scanner, &mut troubles, &mut reads, &mut seen_previous);
        assert!(!retry);
        assert_eq!(first, vec!["v1".to_owned()]);
        assert_eq!(reads, 1);
        assert_eq!(seen_previous, vec![None]);

        let (second, retry) = run_scan(&mut scanner, &mut troubles, &mut reads, &mut seen_previous);
        assert!(!retry);
        assert_eq!(second, first);
        assert_eq!(reads, 1);

        atomic_write(&live_file, b"v2-updated", 0o600).unwrap();
        let (third, retry) = run_scan(&mut scanner, &mut troubles, &mut reads, &mut seen_previous);
        assert!(!retry);
        assert_eq!(third, vec!["v2-updated".to_owned()]);
        assert_eq!(reads, 2);
        assert_eq!(seen_previous.last(), Some(&Some("v1".to_owned())));

        let (fourth, retry) = run_scan(&mut scanner, &mut troubles, &mut reads, &mut seen_previous);
        assert!(!retry);
        assert_eq!(fourth, third);
        assert_eq!(reads, 2);

        scanner.invalidate();
        let (after_invalidate, retry) =
            run_scan(&mut scanner, &mut troubles, &mut reads, &mut seen_previous);
        assert!(!retry);
        assert_eq!(after_invalidate, vec!["v2-updated".to_owned()]);
        assert_eq!(reads, 3);
        assert_eq!(seen_previous.last(), Some(&Some("v2-updated".to_owned())));

        atomic_write(&live_file, b"skip", 0o600).unwrap();
        let (skipped, retry) =
            run_scan(&mut scanner, &mut troubles, &mut reads, &mut seen_previous);
        assert!(!retry);
        assert_eq!(skipped, Vec::<String>::new());
        assert_eq!(reads, 4);

        let (skipped_again, retry) =
            run_scan(&mut scanner, &mut troubles, &mut reads, &mut seen_previous);
        assert!(!retry);
        assert_eq!(skipped_again, Vec::<String>::new());
        assert_eq!(reads, 4);

        atomic_write(&live_file, b"torn", 0o600).unwrap();
        let (after_skip_torn, retry) =
            run_scan(&mut scanner, &mut troubles, &mut reads, &mut seen_previous);
        assert!(!retry);
        assert_eq!(after_skip_torn, Vec::<String>::new());
        assert_eq!(reads, 5);
    }
}

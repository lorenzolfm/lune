use std::collections::HashMap;
use std::fs::{self, File, OpenOptions};
use std::io::{self, ErrorKind};
use std::ops::Range;
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use lune_protocol::said::Said;
use lune_protocol::telemetry::{
    AgentTelemetry, AgentUsage, ContextWindow, TelemetryText, UsageWindow, UsedPermille,
    cost_usd_to_micro_usd, share_windows, strip_effort_suffix,
};
use serde::Deserialize;
use serde_json::{Map, Value};

use crate::agent::FILE_BYTES_MAX;
use crate::hook::{
    self, ChainSource, ExternalCommand, FileLock, FileStamp, HookAction, HookScanner, ScanRead,
    atomic_write_if, dated_since, decide_hook_action, file_stamp, parse_nonneg_secs,
    read_bounded_file, read_settings, render_script, shell_quote, write_script,
};
use crate::process::AgentId;
use crate::talk::queue::ClaudeUsageCache;
use crate::watch::{self, Troubles};

const DEPTH_VAR: &str = "LUNE_CLAUDE_STATUS_DEPTH";

const SCRIPT_FILE: &str = "lune-statusline.sh";

const SETTINGS_FILE: &str = "settings.json";

pub(crate) const WATCHED_FILES: &[&str] = &[SETTINGS_FILE, SCRIPT_FILE];

const LOCK_FILE: &str = ".lune-statusline.lock";

const FOLDER: &str = "claude";

const MODEL_EFFORTS_MAX: usize = 64;

const _: () = assert!(MODEL_EFFORTS_MAX > 0);

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ClaudeTelemetry {
    pub agent: AgentId,
    pub session_id: Option<Said>,
    pub telemetry: AgentTelemetry,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct Envelope {
    proc_start: Option<String>,
    state: Payload,
}

#[derive(Deserialize)]
struct Payload {
    session_id: Option<Value>,
    model: Option<Value>,
    effort: Option<Value>,
    #[serde(alias = "effortLevel")]
    effort_level: Option<Value>,
    thinking: Option<Value>,
    context_window: Option<Value>,
    rate_limits: Option<Value>,
    cost: Option<Value>,
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
struct EffortSettings {
    default_effort: Option<TelemetryText>,
    by_model: HashMap<String, TelemetryText>,
}

impl EffortSettings {
    fn from_map(map: &Map<String, Value>) -> Self {
        let default_effort = map
            .get("effortLevel")
            .and_then(Value::as_str)
            .map(str::to_ascii_lowercase)
            .and_then(|text| TelemetryText::parse(&text));
        let mut by_model = HashMap::new();
        if let Some(Value::Object(models)) = map.get("modelSettings") {
            for (model_id, entry) in models.iter().take(MODEL_EFFORTS_MAX) {
                let Some(effort) = entry
                    .get("effortLevel")
                    .and_then(Value::as_str)
                    .map(str::to_ascii_lowercase)
                    .and_then(|text| TelemetryText::parse(&text))
                else {
                    continue;
                };
                if !model_id.trim().is_empty() {
                    by_model.insert(model_id.trim().to_owned(), effort);
                }
            }
        }
        assert!(by_model.len() <= MODEL_EFFORTS_MAX);
        Self {
            default_effort,
            by_model,
        }
    }

    fn resolve(&self, model_id: Option<&str>) -> Option<TelemetryText> {
        model_id
            .map(str::trim)
            .and_then(|id| self.by_model.get(id))
            .cloned()
            .or_else(|| self.default_effort.clone())
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct InstalledStamp {
    settings: Option<FileStamp>,
    settings_symlink: bool,
    script: Option<FileStamp>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
enum InstallOutcome {
    Installed {
        stamp: InstalledStamp,
        efforts: EffortSettings,
        note: Option<String>,
    },
    Retry,
    Failed {
        efforts: EffortSettings,
        why: String,
    },
}

pub struct StatusFiles {
    lune: PathBuf,
    claude: Option<PathBuf>,
    repairs: watch::Repairs,
    installed: Option<InstalledStamp>,
    install_note: Option<String>,
    efforts: EffortSettings,
    scanner: HookScanner<ClaudeTelemetry>,
    usage: Option<ClaudeUsageCache>,
    troubles: Troubles,
}

impl StatusFiles {
    #[must_use]
    pub(crate) fn new(
        lune: &Path,
        claude: Option<PathBuf>,
        usage: Option<ClaudeUsageCache>,
    ) -> Self {
        Self {
            lune: lune.to_owned(),
            claude,
            repairs: watch::Repairs::default(),
            installed: None,
            install_note: None,
            efforts: EffortSettings::default(),
            scanner: HookScanner::new(lune.join(FOLDER)),
            usage,
            troubles: Troubles::default(),
        }
    }

    #[must_use]
    pub fn dir(&self) -> &Path {
        self.scanner.dir()
    }

    fn set_efforts(&mut self, efforts: EffortSettings) {
        if self.efforts != efforts {
            self.efforts = efforts;
            self.scanner.invalidate();
        }
    }

    fn ensure_installed(&mut self) -> bool {
        let Some(claude) = self.claude.as_ref().filter(|claude| claude.is_dir()) else {
            self.installed = None;
            self.install_note = None;
            self.set_efforts(EffortSettings::default());
            return false;
        };
        let current = current_install_stamp(claude);
        if self.installed == Some(current) {
            if let Some(note) = &self.install_note {
                self.troubles.say(note.clone());
            }
            return false;
        }
        if self.installed.is_some() && self.repairs.defer(Instant::now()) {
            return true;
        }
        match install(claude, &self.lune) {
            Ok(InstallOutcome::Installed {
                stamp,
                efforts,
                note,
            }) => {
                self.installed = Some(stamp);
                self.set_efforts(efforts);
                if let Some(note) = &note {
                    self.troubles.say(note.clone());
                }
                self.install_note = note;
            }
            Ok(InstallOutcome::Retry) => {
                self.installed = None;
                self.install_note = None;
                return true;
            }
            Ok(InstallOutcome::Failed { efforts, why }) => {
                self.installed = None;
                self.install_note = None;
                self.troubles.say(format!(
                    "claude's statusLine hook in {}: {why}",
                    claude.display()
                ));
                self.set_efforts(efforts);
            }
            Err(error) => {
                self.installed = None;
                self.install_note = None;
                self.troubles.say(format!(
                    "claude's statusLine hook in {}: {error}",
                    claude.display()
                ));
                return error.kind() != ErrorKind::InvalidData;
            }
        }
        false
    }

    pub fn scan(&mut self) -> (Vec<ClaudeTelemetry>, bool) {
        let install_retry = self.ensure_installed();
        let efforts = &self.efforts;
        let (mut entries, scan_retry) =
            self.scanner
                .scan(&mut self.troubles, |path, id, started, _, _| {
                    match read(path, id.start().as_str(), started, efforts)? {
                        ReadOutcome::Live(Some((session_id, telemetry))) => {
                            Ok(ScanRead::Live(ClaudeTelemetry {
                                agent: id.clone(),
                                session_id,
                                telemetry,
                            }))
                        }
                        ReadOutcome::Live(None) => Ok(ScanRead::Skip),
                        ReadOutcome::Stale => Ok(ScanRead::Stale),
                    }
                });
        share_windows(entries.iter_mut().map(|entry| &mut entry.telemetry));
        let live = entries.iter().filter_map(|entry| entry.telemetry.usage());
        if let Some(Err(why)) = self.usage.as_mut().map(|usage| usage.keep(live)) {
            self.troubles
                .say(format!("claude's usage is not kept: {why}"));
        }
        self.troubles.done();
        (entries, install_retry || scan_retry)
    }
}

enum ReadOutcome {
    Stale,
    Live(Option<(Option<Said>, AgentTelemetry)>),
}

fn read(
    path: &Path,
    start: &str,
    started: SystemTime,
    efforts: &EffortSettings,
) -> io::Result<ReadOutcome> {
    assert_ne!(start, "");
    let file = File::open(path)?;
    let modified = file.metadata()?.modified()?;
    let bytes = read_bounded_file(file, FILE_BYTES_MAX)?;
    let envelope: Envelope = serde_json::from_slice(&bytes)
        .map_err(|error| io::Error::new(ErrorKind::InvalidData, error))?;
    let valid = match &envelope.proc_start {
        Some(recorded) => recorded == start,
        None => dated_since(modified, started),
    };
    if !valid {
        return Ok(ReadOutcome::Stale);
    }
    let session_id = envelope
        .state
        .session_id
        .as_ref()
        .and_then(Value::as_str)
        .and_then(|id| Said::new(id.trim().to_owned()));
    let telemetry = envelope.state.telemetry(efforts);
    Ok(ReadOutcome::Live(
        telemetry.map(|telemetry| (session_id, telemetry)),
    ))
}

impl Payload {
    fn telemetry(&self, efforts: &EffortSettings) -> Option<AgentTelemetry> {
        let model_obj = self.model.as_ref().and_then(Value::as_object);
        let model_id = model_obj
            .and_then(|model| model.get("id"))
            .and_then(Value::as_str);
        let tells_effort = self.effort.is_some() || self.thinking.is_some();
        let effort = self
            .effort
            .as_ref()
            .and_then(effort_level)
            .or_else(|| self.effort_level.as_ref().and_then(Value::as_str))
            .or_else(|| {
                model_obj
                    .and_then(|model| model.get("effort"))
                    .and_then(Value::as_str)
            })
            .map(str::to_ascii_lowercase)
            .and_then(|text| TelemetryText::parse(&text))
            .or_else(|| {
                if tells_effort {
                    None
                } else {
                    efforts.resolve(model_id)
                }
            });
        let model = model_obj
            .and_then(|model| {
                model
                    .get("display_name")
                    .and_then(Value::as_str)
                    .filter(|raw| !raw.trim().is_empty())
                    .or_else(|| model.get("id").and_then(Value::as_str))
            })
            .or_else(|| self.model.as_ref().and_then(Value::as_str))
            .map(|raw| clean_claude_model(raw, effort.as_ref().map(TelemetryText::as_str)))
            .and_then(TelemetryText::parse);
        let context = self.context_window.as_ref().and_then(parse_context);
        let usage = parse_usage(self.rate_limits.as_ref(), self.cost.as_ref());
        AgentTelemetry::new(model, effort, context, usage)
    }
}

fn effort_level(effort: &Value) -> Option<&str> {
    effort
        .as_str()
        .or_else(|| effort.get("level").and_then(Value::as_str))
}

fn clean_claude_model<'a>(raw: &'a str, effort: Option<&str>) -> &'a str {
    let trimmed = raw.trim();
    let without_brand = trimmed
        .strip_prefix("Claude ")
        .or_else(|| trimmed.strip_prefix("claude "))
        .filter(|rest| !rest.trim().is_empty())
        .unwrap_or(trimmed);
    let without_context = strip_context_suffix(without_brand);
    match effort {
        Some(effort) => strip_effort_suffix(without_context, effort),
        None => without_context,
    }
}

fn strip_context_suffix(model: &str) -> &str {
    let Some(without_close) = model.strip_suffix(" context)") else {
        return model;
    };
    let Some((prefix, size)) = without_close.rsplit_once('(') else {
        return model;
    };
    let prefix = prefix.trim_end();
    let size = size.trim();
    let valid_size = size.len() >= 2
        && size
            .as_bytes()
            .last()
            .is_some_and(|unit| matches!(unit, b'k' | b'K' | b'm' | b'M'))
        && size[..size.len() - 1]
            .bytes()
            .all(|byte| byte.is_ascii_digit() || byte == b'.');
    if !prefix.is_empty() && valid_size {
        prefix
    } else {
        model
    }
}

fn parse_context(raw: &Value) -> Option<ContextWindow> {
    hook::parse_context(raw, true)
}

fn parse_rate_limit(label: &str, raw: &Value) -> Option<UsageWindow> {
    let raw = raw.as_object()?;
    let used_permille =
        UsedPermille::of_percent(raw.get("used_percentage").and_then(Value::as_f64)?)?;
    let resets_at = raw
        .get("resets_at")
        .and_then(parse_nonneg_secs)
        .filter(|secs| *secs > 0)
        .and_then(|secs| UNIX_EPOCH.checked_add(Duration::from_secs(secs)));
    let label = TelemetryText::parse(label)?;
    Some(UsageWindow {
        label,
        used_permille,
        resets_at,
    })
}

fn parse_usage(limits: Option<&Value>, cost: Option<&Value>) -> Option<AgentUsage> {
    let mut windows = Vec::new();
    if let Some(limits) = limits.and_then(Value::as_object) {
        if let Some(five_hour) = limits
            .get("five_hour")
            .and_then(|raw| parse_rate_limit("5h", raw))
        {
            windows.push(five_hour);
        }
        if let Some(seven_day) = limits
            .get("seven_day")
            .and_then(|raw| parse_rate_limit("7d", raw))
        {
            windows.push(seven_day);
        }
    }
    let session_cost_micro_usd = cost
        .and_then(Value::as_object)
        .and_then(|cost| cost.get("total_cost_usd"))
        .and_then(Value::as_f64)
        .and_then(cost_usd_to_micro_usd);
    AgentUsage::new(windows, session_cost_micro_usd)
}

fn is_symlink(path: &Path) -> bool {
    fs::symlink_metadata(path).is_ok_and(|meta| meta.file_type().is_symlink())
}

fn current_install_stamp(claude: &Path) -> InstalledStamp {
    let settings_path = claude.join(SETTINGS_FILE);
    InstalledStamp {
        settings: file_stamp(&settings_path),
        settings_symlink: is_symlink(&settings_path),
        script: file_stamp(&claude.join(SCRIPT_FILE)),
    }
}

fn script(lune: &Path, chain: Option<&ExternalCommand>) -> io::Result<String> {
    render_script(lune, FOLDER, DEPTH_VAR, chain)
}

fn read_script_and_chain(
    script_path: &Path,
    ours: &str,
) -> io::Result<Option<(Vec<u8>, Option<ExternalCommand>)>> {
    hook::read_script_and_chain(script_path, SCRIPT_FILE, ours)
}

fn home() -> Option<PathBuf> {
    std::env::var_os("HOME")
        .filter(|home| !home.is_empty())
        .map(PathBuf::from)
}

fn own_command(script_path: &Path) -> io::Result<String> {
    own_command_under(script_path, home().as_deref())
}

fn own_command_under(script_path: &Path, home: Option<&Path>) -> io::Result<String> {
    let Some(path) = script_path.to_str() else {
        return Err(io::Error::new(
            ErrorKind::InvalidData,
            "claude's folder is not UTF-8",
        ));
    };
    assert_ne!(path, "");
    let under_home = home
        .filter(|home| home.is_absolute() && home.parent().is_some())
        .and_then(|home| script_path.strip_prefix(home).ok())
        .and_then(Path::to_str)
        .filter(|rest| !rest.is_empty());
    let command = match under_home {
        Some(rest) => format!("exec \"$HOME\"/{}", shell_quote(rest)),
        None => format!("exec {}", shell_quote(path)),
    };
    assert!(command.starts_with("exec "));
    Ok(command)
}

fn settings_target(settings_path: &Path) -> io::Result<Option<PathBuf>> {
    if !is_symlink(settings_path) {
        return Ok(Some(settings_path.to_owned()));
    }
    match fs::canonicalize(settings_path) {
        Ok(target) => Ok(Some(target)),
        Err(error) if error.kind() == ErrorKind::NotFound => Ok(None),
        Err(error) => Err(error),
    }
}

fn refuses_writes(error: &io::Error) -> bool {
    matches!(
        error.kind(),
        ErrorKind::PermissionDenied | ErrorKind::ReadOnlyFilesystem
    )
}

fn takes_writes(target: &Path) -> io::Result<bool> {
    match OpenOptions::new().write(true).open(target) {
        Ok(_) => Ok(true),
        Err(error) if refuses_writes(&error) => Ok(false),
        Err(error) => Err(error),
    }
}

struct Member {
    value: Option<Range<usize>>,
    close: usize,
    indent: String,
}

fn string_end(bytes: &[u8], open: usize) -> Option<usize> {
    assert_eq!(bytes.get(open), Some(&b'"'));
    let mut at = open + 1;
    while at < bytes.len() {
        match bytes[at] {
            b'\\' => at += 2,
            b'"' => return Some(at + 1),
            _ => at += 1,
        }
    }
    None
}

fn value_end(bytes: &[u8], start: usize) -> Option<usize> {
    match *bytes.get(start)? {
        b'"' => string_end(bytes, start),
        b'{' | b'[' => {
            let mut depth = 0usize;
            let mut at = start;
            while at < bytes.len() {
                match bytes[at] {
                    b'"' => {
                        at = string_end(bytes, at)?;
                        continue;
                    }
                    b'{' | b'[' => depth += 1,
                    b'}' | b']' => {
                        assert!(depth > 0);
                        depth -= 1;
                        if depth == 0 {
                            return Some(at + 1);
                        }
                    }
                    _ => {}
                }
                at += 1;
            }
            None
        }
        _ => {
            let ends = |byte: &u8| matches!(byte, b',' | b'}' | b']') || byte.is_ascii_whitespace();
            let length = bytes[start..].iter().position(ends)?;
            (length > 0).then_some(start + length)
        }
    }
}

fn member_of(text: &str, key: &str) -> Option<Member> {
    let bytes = text.as_bytes();
    let blank = |from: usize| {
        let skipped = bytes.get(from..)?.iter();
        let length = skipped
            .take_while(|byte| byte.is_ascii_whitespace())
            .count();
        Some(from + length)
    };
    let open = blank(0)?;
    if bytes.get(open) != Some(&b'{') {
        return None;
    }
    let first = blank(open + 1)?;
    assert!(first > open);
    if bytes.get(first) != Some(&b'"') {
        return None;
    }
    let (_, indent) = text.get(open + 1..first)?.rsplit_once('\n')?;
    let mut value = None;
    let mut at = first;
    loop {
        if bytes.get(at) == Some(&b'}') {
            break;
        }
        if bytes.get(at) != Some(&b'"') {
            return None;
        }
        let named = string_end(bytes, at)?;
        let colon = blank(named)?;
        if bytes.get(colon) != Some(&b':') {
            return None;
        }
        let start = blank(colon + 1)?;
        let end = value_end(bytes, start)?;
        if text.get(at + 1..named - 1) == Some(key) && value.is_none() {
            value = Some(start..end);
        }
        at = blank(end)?;
        match bytes.get(at) {
            Some(b',') => at = blank(at + 1)?,
            Some(b'}') => {}
            Some(_) | None => return None,
        }
    }
    assert_eq!(bytes.get(at), Some(&b'}'));
    assert!(at > first);
    if let Some(span) = &value {
        assert!(span.start < span.end);
        assert!(span.end <= at);
    }
    Some(Member {
        value,
        close: at,
        indent: indent.to_owned(),
    })
}

fn indented(value: &Value, indent: &str) -> io::Result<String> {
    use serde::Serialize as _;
    let mut out = Vec::new();
    let formatter = serde_json::ser::PrettyFormatter::with_indent(indent.as_bytes());
    let mut serializer = serde_json::Serializer::with_formatter(&mut out, formatter);
    value.serialize(&mut serializer)?;
    let text =
        String::from_utf8(out).map_err(|error| io::Error::new(ErrorKind::InvalidData, error))?;
    Ok(text.replace('\n', &format!("\n{indent}")))
}

fn spliced(text: &str, key: &str, value: &Value) -> Option<String> {
    let member = member_of(text, key)?;
    let rendered = indented(value, &member.indent).ok()?;
    let mut out = String::with_capacity(text.len() + rendered.len() + key.len() + 16);
    assert_eq!(text.as_bytes().get(member.close), Some(&b'}'));
    if let Some(span) = member.value {
        assert!(span.end <= member.close);
        out.push_str(&text[..span.start]);
        out.push_str(&rendered);
        out.push_str(&text[span.end..]);
    } else {
        out.push_str(text[..member.close].trim_end());
        out.push_str(",\n");
        out.push_str(&member.indent);
        out.push_str(&serde_json::to_string(key).ok()?);
        out.push_str(": ");
        out.push_str(&rendered);
        out.push('\n');
        out.push_str(&text[member.close..]);
    }
    Some(out)
}

fn settings_text(
    was: Option<&str>,
    mut settings: Map<String, Value>,
    status_line: Map<String, Value>,
) -> io::Result<String> {
    let key = "statusLine";
    let status_line = Value::Object(status_line);
    let kept = was.and_then(|was| spliced(was, key, &status_line));
    settings.insert(key.to_owned(), status_line);
    let wanted = Value::Object(settings);
    if let Some(kept) = kept
        && serde_json::from_str::<Value>(&kept).is_ok_and(|read| read == wanted)
    {
        return Ok(kept);
    }
    let mut text = serde_json::to_string_pretty(&wanted)?;
    text.push('\n');
    Ok(text)
}

fn install(claude: &Path, lune: &Path) -> io::Result<InstallOutcome> {
    let Some(_lock) = FileLock::try_acquire(&claude.join(LOCK_FILE))? else {
        return Ok(InstallOutcome::Retry);
    };

    let script_path = claude.join(SCRIPT_FILE);
    let settings_path = claude.join(SETTINGS_FILE);
    let ours = own_command(&script_path)?;
    assert_ne!(ours, "");

    let settings_symlink = is_symlink(&settings_path);
    let Some(target) = settings_target(&settings_path)? else {
        return Ok(InstallOutcome::Installed {
            stamp: InstalledStamp {
                settings: None,
                settings_symlink: true,
                script: file_stamp(&script_path),
            },
            efforts: EffortSettings::default(),
            note: Some(format!(
                "{} links to a file that is missing; skipping statusLine wiring",
                settings_path.display()
            )),
        });
    };
    let snapshot = read_settings(&target)?;
    let efforts = snapshot
        .map()
        .map(EffortSettings::from_map)
        .unwrap_or_default();
    let action = match decide_hook_action(
        snapshot.map(),
        SETTINGS_FILE,
        "statusLine",
        &script_path,
        SCRIPT_FILE,
        &ours,
        true,
    ) {
        Ok(action) => action,
        Err(error) => {
            return Ok(InstallOutcome::Failed {
                efforts,
                why: error.to_string(),
            });
        }
    };

    match action {
        HookAction::LeaveUntouched => Ok(InstallOutcome::Installed {
            stamp: InstalledStamp {
                settings: snapshot.stamp(),
                settings_symlink,
                script: file_stamp(&script_path),
            },
            efforts,
            note: None,
        }),
        HookAction::RefreshScript => {
            if is_symlink(&script_path) {
                return Ok(InstallOutcome::Failed {
                    efforts,
                    why: format!("{} is a symlink", script_path.display()),
                });
            }
            let script_stamp = match read_script_and_chain(&script_path, &ours).and_then(|loaded| {
                let existing = loaded.as_ref().map(|(bytes, _)| bytes.as_slice());
                let chain = loaded.as_ref().and_then(|(_, chain)| chain.as_ref());
                let text = script(lune, chain)?;
                write_script(&script_path, &text, existing)
            }) {
                Ok(stamp) => stamp,
                Err(error) => {
                    return Ok(InstallOutcome::Failed {
                        efforts,
                        why: error.to_string(),
                    });
                }
            };
            Ok(InstallOutcome::Installed {
                stamp: InstalledStamp {
                    settings: snapshot.stamp(),
                    settings_symlink,
                    script: Some(script_stamp),
                },
                efforts,
                note: None,
            })
        }
        HookAction::Wire(source) => {
            let read_at = snapshot.stamp();
            let unwired = |efforts: EffortSettings| {
                let refused = if settings_symlink {
                    format!(
                        "{} links to {}, which takes no writes",
                        settings_path.display(),
                        target.display()
                    )
                } else {
                    format!("{} takes no writes", settings_path.display())
                };
                InstallOutcome::Installed {
                    stamp: InstalledStamp {
                        settings: read_at,
                        settings_symlink,
                        script: file_stamp(&script_path),
                    },
                    efforts,
                    note: Some(format!("{refused}; skipping statusLine wiring")),
                }
            };
            if read_at.is_some() && !takes_writes(&target)? {
                return Ok(unwired(efforts));
            }
            if is_symlink(&script_path) {
                return Ok(InstallOutcome::Failed {
                    efforts,
                    why: format!("{} is a symlink", script_path.display()),
                });
            }
            let (existing, chain) = match source {
                ChainSource::None => (None, None),
                ChainSource::External(cmd) => (None, Some(cmd)),
                ChainSource::FromExistingScript => match read_script_and_chain(&script_path, &ours)
                {
                    Ok(Some((bytes, chain))) => (Some(bytes), chain),
                    Ok(None) => (None, None),
                    Err(error) => {
                        return Ok(InstallOutcome::Failed {
                            efforts,
                            why: error.to_string(),
                        });
                    }
                },
            };
            let text = script(lune, chain.as_ref())?;
            let script_stamp = write_script(&script_path, &text, existing.as_deref())?;

            let mode = snapshot.mode();
            let (settings, was) = snapshot.into_map_and_text();
            let mut status_line = match settings.get("statusLine") {
                Some(Value::Object(map)) => map.clone(),
                Some(_) | None => Map::new(),
            };
            status_line
                .entry("type".to_owned())
                .or_insert_with(|| Value::String("command".to_owned()));
            status_line.insert("command".to_owned(), Value::String(ours));
            status_line
                .entry("padding".to_owned())
                .or_insert_with(|| Value::Number(0.into()));
            let text = settings_text(was.as_deref(), settings, status_line)?;
            let as_read = || -> io::Result<bool> {
                let linked = settings_target(&settings_path)?;
                Ok(file_stamp(&target) == read_at && linked.as_deref() == Some(target.as_path()))
            };
            let settings_stamp = match atomic_write_if(&target, text.as_bytes(), mode, as_read) {
                Ok(Some(stamp)) => stamp,
                Ok(None) => return Ok(InstallOutcome::Retry),
                Err(error) if refuses_writes(&error) => return Ok(unwired(efforts)),
                Err(error) => return Err(error),
            };
            Ok(InstallOutcome::Installed {
                stamp: InstalledStamp {
                    settings: Some(settings_stamp),
                    settings_symlink,
                    script: Some(script_stamp),
                },
                efforts,
                note: None,
            })
        }
    }
}

#[cfg(test)]
mod tests {
    use std::fs::Permissions;
    use std::io::Write as _;
    use std::num::NonZeroU64;
    use std::os::unix::fs::PermissionsExt as _;
    use std::process::{Command, Stdio};

    use serde_json::json;

    use crate::process;

    use super::*;

    fn chain_of(script_path: &Path) -> Option<String> {
        let ours = own_command(script_path).unwrap();
        read_script_and_chain(script_path, &ours)
            .unwrap()
            .and_then(|(_, chain)| chain.map(|cmd| cmd.as_str().to_owned()))
    }

    #[test]
    fn install_wires_status_line_silently_when_unset_and_chains_existing_command() {
        let scratch = tempfile::tempdir().unwrap();
        let claude = scratch.path().join("claude");
        let lune = scratch.path().join("lune");
        fs::create_dir_all(&claude).unwrap();
        fs::create_dir_all(lune.join(FOLDER)).unwrap();

        let initial = json!({
            "effortLevel": "high",
            "modelSettings": {
                "claude-opus-4-7": { "effortLevel": "max" }
            }
        });
        fs::write(claude.join(SETTINGS_FILE), initial.to_string()).unwrap();

        let InstallOutcome::Installed { efforts, .. } = install(&claude, &lune).unwrap() else {
            panic!("expected installed");
        };
        assert_eq!(
            efforts.resolve(Some("claude-opus-4-7")).unwrap().as_str(),
            "max"
        );
        assert_eq!(
            efforts.resolve(Some("claude-sonnet-4-6")).unwrap().as_str(),
            "high"
        );

        let updated: Value =
            serde_json::from_str(&fs::read_to_string(claude.join(SETTINGS_FILE)).unwrap()).unwrap();
        let cmd = updated["statusLine"]["command"]
            .as_str()
            .unwrap()
            .to_owned();
        assert!(cmd.contains(SCRIPT_FILE), "{cmd}");
        assert_eq!(chain_of(&claude.join(SCRIPT_FILE)), None);

        let payload = json!({
            "session_id": "s1",
            "model": { "id": "claude-opus-4-7", "display_name": "Claude Opus 4.7 (1M context)" },
            "context_window": { "context_window_size": 1_000_000, "used_percentage": 19.4 },
            "rate_limits": {
                "five_hour": { "used_percentage": 35.0, "resets_at": 1_780_000_000_u64 },
                "seven_day": { "used_percentage": 63.0, "resets_at": 1_780_200_000_u64 }
            },
            "cost": { "total_cost_usd": 0.26 }
        });
        let mut child = Command::new("sh")
            .args(["-c", &cmd])
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .spawn()
            .unwrap();
        child
            .stdin
            .take()
            .unwrap()
            .write_all(payload.to_string().as_bytes())
            .unwrap();
        let out = child.wait_with_output().unwrap();
        assert!(out.status.success());
        assert_eq!(
            String::from_utf8(out.stdout).unwrap(),
            "",
            "without a chained command, stdout stays empty"
        );

        let mut files = StatusFiles::new(&lune, Some(claude.clone()), None);
        let entries = files.scan().0;
        assert_eq!(entries.len(), 1);
        let telemetry = &entries[0].telemetry;
        assert_eq!(entries[0].session_id.as_deref(), Some("s1"));
        assert_eq!(
            telemetry.model().map(TelemetryText::as_str),
            Some("Opus 4.7")
        );
        assert_eq!(telemetry.effort().map(TelemetryText::as_str), Some("max"));
        let context = telemetry.context().unwrap();
        assert_eq!(context.used_permille.get(), 194);
        assert_eq!(context.window_tokens.map(NonZeroU64::get), Some(1_000_000));
        let usage = telemetry.usage().unwrap();
        assert_eq!(usage.windows().len(), 2);
        assert_eq!(usage.windows()[0].label.as_str(), "5h");
        assert_eq!(usage.windows()[0].used_permille.get(), 350);
        assert_eq!(usage.windows()[1].label.as_str(), "7d");
        assert_eq!(usage.windows()[1].used_permille.get(), 630);
        assert_eq!(usage.session_cost_micro_usd(), Some(260_000));

        let scratch2 = tempfile::tempdir().unwrap();
        let claude2 = scratch2.path().join("claude");
        let lune2 = scratch2.path().join("lune");
        fs::create_dir_all(&claude2).unwrap();
        fs::create_dir_all(lune2.join(FOLDER)).unwrap();
        let with_user = json!({
            "statusLine": {
                "type": "command",
                "command": "printf 'user-bar'"
            }
        });
        fs::write(claude2.join(SETTINGS_FILE), with_user.to_string()).unwrap();
        install(&claude2, &lune2).unwrap();
        let updated2: Value =
            serde_json::from_str(&fs::read_to_string(claude2.join(SETTINGS_FILE)).unwrap())
                .unwrap();
        let cmd2 = updated2["statusLine"]["command"].as_str().unwrap();
        assert_eq!(
            chain_of(&claude2.join(SCRIPT_FILE)).as_deref(),
            Some("printf 'user-bar'")
        );
        let mut child = Command::new("sh")
            .args(["-c", cmd2])
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .spawn()
            .unwrap();
        child
            .stdin
            .take()
            .unwrap()
            .write_all(payload.to_string().as_bytes())
            .unwrap();
        let out = child.wait_with_output().unwrap();
        assert!(out.status.success());
        assert_eq!(String::from_utf8(out.stdout).unwrap(), "user-bar");
    }

    #[test]
    fn clean_claude_model_strips_brand_context_and_matching_effort() {
        assert_eq!(
            clean_claude_model("Claude Opus 4.7 (1M context)", Some("high")),
            "Opus 4.7"
        );
        assert_eq!(
            clean_claude_model("Claude Sonnet 4.6 (200K context)", None),
            "Sonnet 4.6"
        );
        assert_eq!(
            clean_claude_model("Opus 4.7 (high)", Some("high")),
            "Opus 4.7"
        );
        assert_eq!(clean_claude_model("Claude ", None), "Claude");
    }

    #[test]
    fn install_preserves_settings_symlink_handles_null_and_keeps_efforts_on_invalid_status_line() {
        use std::os::unix::fs::symlink;

        let scratch = tempfile::tempdir().unwrap();
        let claude = scratch.path().join("claude");
        let lune = scratch.path().join("lune");
        let store = scratch.path().join("nix-store-settings.json");
        fs::create_dir_all(&claude).unwrap();
        fs::create_dir_all(lune.join(FOLDER)).unwrap();

        let store_body = json!({
            "effortLevel": "high",
            "modelSettings": {
                "claude-opus-4-7": { "effortLevel": "max" }
            }
        })
        .to_string();
        fs::write(&store, &store_body).unwrap();
        fs::set_permissions(&store, Permissions::from_mode(0o444)).unwrap();
        let settings_path = claude.join(SETTINGS_FILE);
        symlink(&store, &settings_path).unwrap();

        let InstallOutcome::Installed { efforts, note, .. } = install(&claude, &lune).unwrap()
        else {
            panic!("expected symlinked settings to install without mutating symlink");
        };
        assert!(note.is_some());
        assert!(is_symlink(&settings_path));
        assert_eq!(fs::read_to_string(&store).unwrap(), store_body);
        assert_eq!(
            efforts.resolve(Some("claude-opus-4-7")).unwrap().as_str(),
            "max"
        );
        assert_eq!(
            efforts.resolve(Some("claude-sonnet-4-6")).unwrap().as_str(),
            "high"
        );

        let store_wired = scratch.path().join("nix-store-wired.json");
        let ours = own_command(&claude.join(SCRIPT_FILE)).unwrap();
        fs::write(
            &store_wired,
            json!({
                "effortLevel": "medium",
                "statusLine": { "type": "command", "command": ours }
            })
            .to_string(),
        )
        .unwrap();
        fs::remove_file(&settings_path).unwrap();
        symlink(&store_wired, &settings_path).unwrap();
        let InstallOutcome::Installed { efforts, note, .. } = install(&claude, &lune).unwrap()
        else {
            panic!("expected wired symlinked settings to refresh script");
        };
        assert_eq!(note, None);
        assert!(is_symlink(&settings_path));
        assert!(claude.join(SCRIPT_FILE).is_file());
        assert_eq!(efforts.resolve(None).unwrap().as_str(), "medium");

        fs::remove_file(&settings_path).unwrap();
        symlink(scratch.path().join("missing.json"), &settings_path).unwrap();
        let InstallOutcome::Installed { note, .. } = install(&claude, &lune).unwrap() else {
            panic!("expected dangling symlink to stay untouched");
        };
        assert!(note.is_some());
        assert!(is_symlink(&settings_path));

        fs::remove_file(&settings_path).unwrap();
        fs::write(
            &settings_path,
            json!({ "effortLevel": "low", "statusLine": null }).to_string(),
        )
        .unwrap();
        let InstallOutcome::Installed { efforts, note, .. } = install(&claude, &lune).unwrap()
        else {
            panic!("expected null statusLine to wire cleanly");
        };
        assert_eq!(note, None);
        assert_eq!(efforts.resolve(None).unwrap().as_str(), "low");
        let wired: Value =
            serde_json::from_str(&fs::read_to_string(&settings_path).unwrap()).unwrap();
        assert!(wired["statusLine"]["command"].is_string());

        fs::write(
            &settings_path,
            json!({ "effortLevel": "max", "statusLine": "invalid" }).to_string(),
        )
        .unwrap();
        let InstallOutcome::Failed { efforts, .. } = install(&claude, &lune).unwrap() else {
            panic!("expected invalid statusLine to report Failed while preserving efforts");
        };
        assert_eq!(efforts.resolve(None).unwrap().as_str(), "max");
    }

    #[test]
    fn install_writes_through_a_settings_symlink_and_keeps_the_file_as_it_was_written() {
        use std::os::unix::fs::symlink;

        let scratch = tempfile::tempdir().unwrap();
        let claude = scratch.path().join("claude");
        let lune = scratch.path().join("lune");
        let dotfiles = scratch.path().join("dotfiles");
        fs::create_dir_all(&claude).unwrap();
        fs::create_dir_all(lune.join(FOLDER)).unwrap();
        fs::create_dir_all(&dotfiles).unwrap();
        let kept = dotfiles.join("settings.json");
        let settings_path = claude.join(SETTINGS_FILE);
        symlink(&kept, &settings_path).unwrap();
        let ours = own_command(&claude.join(SCRIPT_FILE)).unwrap();
        let quoted = serde_json::to_string(&ours).unwrap();

        let unwired = "{\n    \"model\": \"fable\",\n    \"effortLevel\": \"high\",\n    \"allow\": [\"a}\", \"b\\\"\"]\n}\n";
        fs::write(&kept, unwired).unwrap();
        let InstallOutcome::Installed { efforts, note, .. } = install(&claude, &lune).unwrap()
        else {
            panic!("expected a writable symlinked settings file to be wired");
        };
        assert_eq!(note, None);
        assert_eq!(efforts.resolve(None).unwrap().as_str(), "high");
        assert!(is_symlink(&settings_path));
        assert!(!is_symlink(&kept));
        let wired = format!(
            "{{\n    \"model\": \"fable\",\n    \"effortLevel\": \"high\",\n    \"allow\": [\"a}}\", \"b\\\"\"],\n    \"statusLine\": {{\n        \"command\": {quoted},\n        \"padding\": 0,\n        \"type\": \"command\"\n    }}\n}}\n"
        );
        assert_eq!(fs::read_to_string(&kept).unwrap(), wired);
        let leftovers: Vec<PathBuf> = watch::listed(&dotfiles).unwrap();
        assert_eq!(leftovers, std::slice::from_ref(&kept));

        let mut files = StatusFiles::new(&lune, Some(claude.clone()), None);
        assert_eq!(files.scan().0, Vec::new());
        assert!(files.installed.is_some());
        assert_eq!(fs::read_to_string(&kept).unwrap(), wired);

        let chained = "{\n  \"statusLine\": {\n    \"type\": \"command\",\n    \"command\": \"~/.claude/statusline.sh\",\n    \"refreshInterval\": 5\n  },\n  \"model\": \"opus[1m]\"\n}\n";
        fs::write(&kept, chained).unwrap();
        let InstallOutcome::Installed { note, .. } = install(&claude, &lune).unwrap() else {
            panic!("expected a user's own command to be chained");
        };
        assert_eq!(note, None);
        assert_eq!(
            fs::read_to_string(&kept).unwrap(),
            format!(
                "{{\n  \"statusLine\": {{\n    \"command\": {quoted},\n    \"padding\": 0,\n    \"refreshInterval\": 5,\n    \"type\": \"command\"\n  }},\n  \"model\": \"opus[1m]\"\n}}\n"
            )
        );
        assert_eq!(
            chain_of(&claude.join(SCRIPT_FILE)).as_deref(),
            Some("~/.claude/statusline.sh")
        );

        fs::write(&kept, "{\"model\":\"fable\"}").unwrap();
        install(&claude, &lune).unwrap();
        let rewritten: Value = serde_json::from_str(&fs::read_to_string(&kept).unwrap()).unwrap();
        assert_eq!(
            rewritten,
            json!({
                "model": "fable",
                "statusLine": { "type": "command", "command": ours, "padding": 0 }
            }),
            "a file on one line is written anew"
        );
    }

    #[test]
    fn a_hook_under_home_is_named_from_home_so_every_machine_writes_the_same_command() {
        let scratch = tempfile::tempdir().unwrap();
        let home = scratch.path().join("home");
        let claude = home.join(".claude");
        let lune = scratch.path().join("lune");
        fs::create_dir_all(&claude).unwrap();
        fs::create_dir_all(lune.join(FOLDER)).unwrap();
        let script_path = claude.join(SCRIPT_FILE);

        let ours = own_command_under(&script_path, Some(&home)).unwrap();
        assert_eq!(ours, "exec \"$HOME\"/'.claude/lune-statusline.sh'");
        let elsewhere = scratch.path().join("another");
        let named_whole = own_command_under(&script_path, None).unwrap();
        assert!(named_whole.contains(script_path.to_str().unwrap()));
        assert_eq!(
            own_command_under(&script_path, Some(&elsewhere)).unwrap(),
            named_whole
        );
        assert_eq!(
            own_command_under(&script_path, Some(Path::new("/"))).unwrap(),
            named_whole
        );
        assert!(
            hook::is_own_command(&named_whole, &script_path, SCRIPT_FILE, &ours),
            "a command that names the hook whole is still ours, and is written anew"
        );
        let another_machine = "exec '/Users/someone/.claude/lune-statusline.sh'";
        assert!(hook::is_own_command(
            another_machine,
            &script_path,
            SCRIPT_FILE,
            &ours
        ));

        let text = script(&lune, None).unwrap();
        write_script(&script_path, &text, None).unwrap();
        let mut child = Command::new("sh")
            .args(["-c", &ours])
            .env("HOME", &home)
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .spawn()
            .unwrap();
        let payload = json!({ "session_id": "s1", "model": { "id": "claude-fable-5-2" } });
        child
            .stdin
            .take()
            .unwrap()
            .write_all(payload.to_string().as_bytes())
            .unwrap();
        let out = child.wait_with_output().unwrap();
        assert!(out.status.success());
        let written: Vec<PathBuf> = watch::listed(&lune.join(FOLDER)).unwrap();
        assert_eq!(written.len(), 1, "the hook ran and wrote what claude told");
    }

    #[test]
    fn a_settings_symlink_into_a_folder_that_takes_no_writes_is_left_with_a_note() {
        use std::os::unix::fs::symlink;

        let scratch = tempfile::tempdir().unwrap();
        let claude = scratch.path().join("claude");
        let lune = scratch.path().join("lune");
        let dotfiles = scratch.path().join("dotfiles");
        fs::create_dir_all(&claude).unwrap();
        fs::create_dir_all(lune.join(FOLDER)).unwrap();
        fs::create_dir_all(&dotfiles).unwrap();
        let kept = dotfiles.join("settings.json");
        let body = "{\n  \"model\": \"fable\"\n}\n";
        fs::write(&kept, body).unwrap();
        symlink(&kept, claude.join(SETTINGS_FILE)).unwrap();
        fs::set_permissions(&dotfiles, Permissions::from_mode(0o555)).unwrap();

        let outcome = install(&claude, &lune);
        fs::set_permissions(&dotfiles, Permissions::from_mode(0o755)).unwrap();
        let Ok(InstallOutcome::Installed { stamp, note, .. }) = outcome else {
            panic!("expected a file that opens but cannot be replaced to be left with a note");
        };
        let note = note.unwrap();
        assert!(note.contains("takes no writes"), "{note}");
        assert_eq!(fs::read_to_string(&kept).unwrap(), body);
        assert_eq!(
            stamp,
            current_install_stamp(&claude),
            "the hook is not installed again until the settings change"
        );
        let leftovers: Vec<PathBuf> = watch::listed(&dotfiles).unwrap();
        assert_eq!(leftovers, std::slice::from_ref(&kept));
    }

    #[test]
    fn a_settings_file_that_takes_no_writes_is_left_with_a_note_though_no_link_names_it() {
        let scratch = tempfile::tempdir().unwrap();
        let claude = scratch.path().join("claude");
        let lune = scratch.path().join("lune");
        fs::create_dir_all(&claude).unwrap();
        fs::create_dir_all(lune.join(FOLDER)).unwrap();
        let settings_path = claude.join(SETTINGS_FILE);
        let body = "{\n  \"model\": \"fable\"\n}\n";
        fs::write(&settings_path, body).unwrap();
        fs::set_permissions(&settings_path, Permissions::from_mode(0o444)).unwrap();

        let InstallOutcome::Installed { stamp, note, .. } = install(&claude, &lune).unwrap() else {
            panic!("expected a file that takes no writes to be left with a note");
        };
        let note = note.unwrap();
        assert!(note.contains("takes no writes"), "{note}");
        assert!(!note.contains("links to"), "{note}");
        assert_eq!(fs::read_to_string(&settings_path).unwrap(), body);
        assert_eq!(stamp, current_install_stamp(&claude));
        assert!(!stamp.settings_symlink);
    }

    #[test]
    fn a_file_another_wrote_since_it_was_read_is_not_written_over() {
        let scratch = tempfile::tempdir().unwrap();
        let file = scratch.path().join(SETTINGS_FILE);
        fs::write(&file, "read").unwrap();
        let read_at = file_stamp(&file);

        let as_read = || Ok(file_stamp(&file) == read_at);
        let written = atomic_write_if(&file, b"ours", 0o600, as_read).unwrap();
        assert!(written.is_some());
        assert_eq!(fs::read_to_string(&file).unwrap(), "ours");

        let read_at = file_stamp(&file);
        assert_eq!(read_at, written);
        let another_writes = || {
            fs::write(&file, "another's").unwrap();
            Ok(file_stamp(&file) == read_at)
        };
        let written = atomic_write_if(&file, b"ours again", 0o600, another_writes).unwrap();
        assert_eq!(written, None);
        assert_eq!(fs::read_to_string(&file).unwrap(), "another's");
        let leftovers: Vec<PathBuf> = watch::listed(scratch.path()).unwrap();
        assert_eq!(leftovers, std::slice::from_ref(&file));
    }

    #[test]
    fn claude_tells_its_effort_as_a_level_and_none_for_a_model_that_takes_none() {
        let settings = json!({ "effortLevel": "high" });
        let efforts = EffortSettings::from_map(settings.as_object().unwrap());
        let told = |state: Value| {
            let envelope: Envelope =
                serde_json::from_value(json!({ "procStart": "42", "state": state })).unwrap();
            let telemetry = envelope.state.telemetry(&efforts).unwrap();
            telemetry.effort().map(|effort| effort.as_str().to_owned())
        };
        let model = json!({ "id": "claude-fable-5-2", "display_name": "Fable 5.2" });
        assert_eq!(
            told(json!({
                "model": model,
                "effort": { "level": "xhigh" },
                "thinking": { "enabled": true }
            }))
            .as_deref(),
            Some("xhigh")
        );
        assert_eq!(
            told(json!({ "model": model, "effort": "Max" })).as_deref(),
            Some("max")
        );
        assert_eq!(
            told(json!({ "model": model, "thinking": { "enabled": false } })),
            None,
            "a claude that tells its thinking tells its effort when the model takes one"
        );
        assert_eq!(told(json!({ "model": model })).as_deref(), Some("high"));
    }

    #[test]
    fn a_claude_that_has_asked_nothing_yet_has_used_none_of_its_context() {
        let fresh = json!({
            "total_input_tokens": 0,
            "context_window_size": 1_000_000,
            "current_usage": null,
            "used_percentage": null
        });
        let context = parse_context(&fresh).unwrap();
        assert_eq!(context.used_permille, UsedPermille::ZERO);
        assert_eq!(context.used_tokens, Some(0));
        assert_eq!(context.window_tokens.map(NonZeroU64::get), Some(1_000_000));
        assert_eq!(parse_context(&json!({ "current_usage": null })), None);
    }

    #[test]
    fn claudes_on_one_account_show_its_freshest_windows() {
        let scratch = tempfile::tempdir().unwrap();
        let lune = scratch.path().join("lune");
        fs::create_dir_all(lune.join(FOLDER)).unwrap();
        let state = |used: f64| {
            json!({
                "model": { "id": "claude-fable-5-2", "display_name": "Fable 5.2" },
                "rate_limits": {
                    "seven_day": { "used_percentage": used, "resets_at": 1_900_000_000_u64 }
                },
                "cost": { "total_cost_usd": 0.5 }
            })
        };
        let mut children = Vec::new();
        for used in [12.0, 63.0] {
            let child = Command::new("sleep").arg("60").spawn().unwrap();
            let start = process::start(child.id()).unwrap();
            let envelope = json!({ "procStart": start.as_str(), "state": state(used) });
            let file = lune.join(FOLDER).join(format!("{}.json", child.id()));
            fs::write(file, envelope.to_string()).unwrap();
            children.push(child);
        }
        let mut files = StatusFiles::new(&lune, None, None);
        let entries = files.scan().0;
        for child in &mut children {
            child.kill().unwrap();
            child.wait().unwrap();
        }
        assert_eq!(entries.len(), 2);
        for entry in &entries {
            let usage = entry.telemetry.usage().unwrap();
            assert_eq!(usage.windows().len(), 1);
            assert_eq!(usage.windows()[0].used_permille.get(), 630);
            assert_eq!(usage.session_cost_micro_usd(), Some(500_000));
        }
    }

    #[test]
    fn malformed_claude_telemetry_fields_degrade_per_field() {
        let raw = json!({
            "procStart": "42",
            "state": {
                "session_id": "s1",
                "model": { "display_name": "Claude Opus 4.7 (1M context)", "effort": 99 },
                "context_window": {
                    "context_window_size": -5,
                    "used_percentage": 25.0,
                    "current_usage": "bad"
                },
                "rate_limits": {
                    "five_hour": null,
                    "seven_day": {
                        "used_percentage": 42.5,
                        "resets_at": 1_800_000_007.4
                    }
                },
                "cost": "n/a"
            }
        });
        let envelope: Envelope = serde_json::from_value(raw).unwrap();
        let telemetry = envelope
            .state
            .telemetry(&EffortSettings::default())
            .expect("valid sibling fields remain");
        assert_eq!(
            telemetry.model().map(TelemetryText::as_str),
            Some("Opus 4.7")
        );
        assert_eq!(telemetry.context().unwrap().used_permille.get(), 250);
        assert_eq!(telemetry.context().unwrap().window_tokens, None);
        let usage = telemetry.usage().unwrap();
        assert_eq!(usage.windows().len(), 1);
        assert_eq!(usage.windows()[0].label.as_str(), "7d");
        assert_eq!(usage.windows()[0].used_permille.get(), 425);
        assert_eq!(
            usage.windows()[0].resets_at,
            Some(UNIX_EPOCH + Duration::from_secs(1_800_000_007))
        );
        assert_eq!(usage.session_cost_micro_usd(), None);
    }

    #[test]
    fn scan_recomputes_unchanged_status_files_when_effort_defaults_change() {
        let scratch = tempfile::tempdir().unwrap();
        let claude = scratch.path().join("claude");
        let lune = scratch.path().join("lune");
        fs::create_dir_all(&claude).unwrap();
        fs::create_dir_all(lune.join(FOLDER)).unwrap();

        let settings_path = claude.join(SETTINGS_FILE);
        hook::atomic_write(
            &settings_path,
            json!({ "effortLevel": "high" }).to_string().as_bytes(),
            0o600,
        )
        .unwrap();

        let pid = std::process::id();
        let start = process::start(pid).unwrap();
        let status_file = lune.join(FOLDER).join(format!("{pid}.json"));
        let envelope = json!({
            "procStart": start.as_str(),
            "state": {
                "session_id": "s1",
                "model": { "id": "claude-sonnet-4-6", "display_name": "Claude Sonnet 4.6" }
            }
        });
        hook::atomic_write(&status_file, envelope.to_string().as_bytes(), 0o600).unwrap();

        let mut files = StatusFiles::new(&lune, Some(claude), None);
        let (first, retry) = files.scan();
        assert!(!retry);
        assert_eq!(first.len(), 1);
        assert_eq!(
            first[0].telemetry.effort().map(TelemetryText::as_str),
            Some("high")
        );

        let (cached, retry) = files.scan();
        assert!(!retry);
        assert_eq!(cached, first);

        let mut updated: Value =
            serde_json::from_str(&fs::read_to_string(&settings_path).unwrap()).unwrap();
        updated["effortLevel"] = json!("medium");
        hook::atomic_write(&settings_path, updated.to_string().as_bytes(), 0o600).unwrap();

        let (recomputed, retry) = files.scan();
        assert!(!retry);
        assert_eq!(recomputed.len(), 1);
        assert_eq!(
            recomputed[0].telemetry.effort().map(TelemetryText::as_str),
            Some("medium")
        );
    }
}

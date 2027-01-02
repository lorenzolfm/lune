use std::ffi::OsString;
use std::io::{self, ErrorKind};
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant, SystemTime};

use lune_domain::agent::{Declared, Harness, Rung};
use lune_domain::mux::TerminalKey;
use lune_domain::projects::Cwd;
use lune_protocol::said::Said;
use lune_protocol::telemetry::{
    AgentTelemetry, AgentUsage, TelemetryText, USAGE_WINDOWS_MAX, UsageWindow, UsedPermille,
    cost_usd_to_micro_usd, parse_rfc3339_utc, strip_effort_suffix,
};
use serde::Deserialize;
use serde_json::{Map, Value};

use crate::agent::{Name, Sighting, Source, terminal_or_trouble};
use crate::fs_atomic::{FileLock, FileStamp, atomic_write, file_stamp};
use crate::hook::{
    self, ChainSource, ExternalCommand, HookAction, HookScanner, ScanRead, dated_since,
    decide_hook_action, parse_nonneg_secs, read_settings, render_script, shell_quote, write_script,
};
use crate::mux;
use crate::process::AgentId;
use crate::statuses::{self, ActiveStatus, BlockedReason, Proof, ReportedAgent, RungUpdate};
use crate::transcripts::Folder;
use crate::watch::{self, Troubles};

const DEPTH_VAR: &str = "LUNE_AGY_TITLE_DEPTH";

const SCRIPT_FILE: &str = "lune-title.sh";

pub(crate) const SETTINGS_FILE: &str = "settings.json";

pub(crate) const LOCK_FILE: &str = ".lune-title.lock";

const FOLDER: &str = "agy";

pub(crate) const READS: Declared = Declared::of(Harness::Antigravity, Rung::Hook);

pub(crate) const WATCHED_FILES: &[&str] = &[SETTINGS_FILE, SCRIPT_FILE];

pub(crate) const SETTINGS_BYTES_MAX: u64 = hook::SETTINGS_BYTES_MAX;

#[must_use]
pub fn folder() -> Option<Folder> {
    let home = std::env::var_os("HOME").filter(|value: &OsString| !value.is_empty())?;
    Folder::parse(PathBuf::from(home).join(".gemini/antigravity-cli"))
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct Envelope {
    proc_start: Option<String>,
    state: Payload,
}

#[derive(Deserialize)]
struct Payload {
    cwd: Option<String>,
    workspace: Option<Workspace>,
    conversation_id: Option<String>,
    session_id: Option<String>,
    conversation_title: Option<String>,
    agent_state: Option<String>,
    tool_confirmation_pending: Option<bool>,
    model: Option<Value>,
    context_window: Option<Value>,
    quota: Option<Value>,
    cost: Option<Value>,
}

#[derive(Deserialize)]
struct Workspace {
    current_dir: Option<String>,
}

struct Snapshot {
    cwd: Cwd,
    session_id: Option<Said>,
    name: Option<Name>,
    status: Option<ActiveStatus>,
    telemetry: Option<AgentTelemetry>,
    modified: SystemTime,
    proof: Proof,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct InstalledStamp {
    settings: Option<FileStamp>,
    script: Option<FileStamp>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum InstallOutcome {
    Installed(InstalledStamp),
    Retry,
}

pub struct AgentFiles {
    lune: PathBuf,
    agy: Option<PathBuf>,
    repairs: watch::Repairs,
    installed: Option<InstalledStamp>,
    scanner: HookScanner<ReportedAgent>,
    troubles: Troubles,
}

impl AgentFiles {
    #[must_use]
    pub fn new(lune: &Path, agy: Option<PathBuf>) -> Self {
        AgentFiles {
            lune: lune.to_owned(),
            agy,
            repairs: watch::Repairs::default(),
            installed: None,
            scanner: HookScanner::new(lune.join(FOLDER)),
            troubles: Troubles::default(),
        }
    }

    #[must_use]
    pub fn dir(&self) -> &Path {
        self.scanner.dir()
    }

    fn ensure_installed(&mut self) -> bool {
        let Some(agy) = self.agy.as_ref().filter(|agy| agy.is_dir()) else {
            self.installed = None;
            return false;
        };
        let current = current_install_stamp(agy);
        if self.installed == Some(current) {
            return false;
        }
        if self.installed.is_some() && self.repairs.defer(Instant::now()) {
            return true;
        }
        match install(agy, &self.lune) {
            Ok(InstallOutcome::Installed(stamp)) => self.installed = Some(stamp),
            Ok(InstallOutcome::Retry) => {
                self.installed = None;
                return true;
            }
            Err(error) => {
                self.installed = None;
                self.troubles
                    .say(format!("agy's title hook in {}: {error}", agy.display()));
                return error.kind() != ErrorKind::InvalidData;
            }
        }
        false
    }

    pub fn scan(&mut self) -> (Vec<ReportedAgent>, bool) {
        let install_retry = self.ensure_installed();
        let (agents, scan_retry) = self.scanner.scan(
            &mut self.troubles,
            |status, id, started, previous, troubles| match parse_status(
                status,
                id.start().as_str(),
                started,
            )? {
                Some(snapshot) => {
                    let terminal = previous.map_or_else(
                        || {
                            terminal_or_trouble(
                                id.pid(),
                                mux::terminal_of(&id.to_process_id()),
                                troubles,
                            )
                        },
                        |it| it.seen().terminal,
                    );
                    Ok(ScanRead::Live(reported(
                        id.clone(),
                        snapshot,
                        started,
                        terminal,
                    )))
                }
                None => Ok(ScanRead::Stale),
            },
        );
        self.troubles.done();
        (agents, install_retry || scan_retry)
    }
}

impl Payload {
    fn cwd(&self) -> Result<Cwd, String> {
        let parse = |raw: &str| Cwd::parse_normalized(raw.trim());
        let workspace = || {
            self.workspace
                .as_ref()
                .and_then(|workspace| workspace.current_dir.as_deref())
                .map(str::trim)
                .filter(|dir| !dir.is_empty())
        };
        if let Some(raw) = self
            .cwd
            .as_deref()
            .map(str::trim)
            .filter(|dir| !dir.is_empty())
        {
            match parse(raw) {
                Ok(cwd) => return Ok(cwd),
                Err(why) => {
                    if let Some(fallback) = workspace()
                        && let Ok(cwd) = parse(fallback)
                    {
                        return Ok(cwd);
                    }
                    return Err(format!("cwd is invalid: {why}"));
                }
            }
        }
        match workspace() {
            Some(fallback) => parse(fallback).map_err(|why| format!("cwd is invalid: {why}")),
            None => Err("cwd is missing".to_owned()),
        }
    }

    fn session_id(&self) -> Option<Said> {
        self.conversation_id
            .as_deref()
            .filter(|id| !id.trim().is_empty())
            .or(self.session_id.as_deref())
            .and_then(|id| Said::new(id.trim().to_owned()))
    }

    fn name(&self) -> Option<Name> {
        let text = Said::new(self.conversation_title.as_deref()?.trim().to_owned())?;
        let name = Name {
            text,
            source: Some(Source::Auto),
        };
        assert_eq!(name.given(), None);
        assert!(name.auto().is_some());
        Some(name)
    }

    fn telemetry(&self, modified: SystemTime) -> Option<AgentTelemetry> {
        let model_obj = self.model.as_ref().and_then(Value::as_object);
        let effort = model_obj
            .and_then(|model| model.get("effort"))
            .and_then(Value::as_str)
            .map(str::to_ascii_lowercase)
            .and_then(|text| TelemetryText::parse(&text));
        let model = model_obj
            .and_then(|model| {
                model
                    .get("display_name")
                    .and_then(Value::as_str)
                    .filter(|raw| !raw.trim().is_empty())
                    .or_else(|| model.get("id").and_then(Value::as_str))
            })
            .map(|raw| match &effort {
                Some(effort) => strip_effort_suffix(raw, effort.as_str()),
                None => raw,
            })
            .and_then(TelemetryText::parse);
        let context = self
            .context_window
            .as_ref()
            .and_then(|raw| hook::parse_context(raw, false));
        let usage = parse_usage(self.quota.as_ref(), self.cost.as_ref(), modified);
        AgentTelemetry::new(model, effort, context, usage)
    }
}

fn short_quota_label(bucket: &str) -> Option<TelemetryText> {
    let trimmed = bucket.trim();
    let lowered = trimmed.to_ascii_lowercase();
    let third_party = lowered.starts_with("3p-")
        || lowered.starts_with("3p_")
        || lowered.starts_with("claude-")
        || lowered.starts_with("claude_");
    let short = if third_party {
        if lowered.ends_with("weekly") || lowered.ends_with("7d") {
            "3p-7d"
        } else if lowered.ends_with("daily") || lowered.ends_with("24h") {
            "3p-1d"
        } else if lowered.contains("five_hour")
            || lowered.contains("five-hour")
            || lowered.ends_with("5h")
        {
            "3p-5h"
        } else {
            trimmed
        }
    } else if lowered.ends_with("weekly") || lowered.ends_with("7d") {
        "7d"
    } else if lowered.ends_with("daily") || lowered.ends_with("24h") {
        "1d"
    } else if lowered.contains("five_hour")
        || lowered.contains("five-hour")
        || lowered.ends_with("5h")
    {
        "5h"
    } else {
        trimmed
            .strip_prefix("gemini-")
            .or_else(|| trimmed.strip_prefix("gemini_"))
            .or_else(|| trimmed.strip_prefix("antigravity-"))
            .or_else(|| trimmed.strip_prefix("antigravity_"))
            .unwrap_or(trimmed)
    };
    TelemetryText::parse(short)
}

fn parse_usage(
    quotas: Option<&Value>,
    cost: Option<&Value>,
    modified: SystemTime,
) -> Option<AgentUsage> {
    let mut windows = Vec::new();
    if let Some(quotas) = quotas.and_then(Value::as_object) {
        let mut buckets: Vec<(&str, &Value)> = quotas
            .iter()
            .map(|(bucket, value)| (bucket.as_str(), value))
            .collect();
        buckets.sort_unstable_by_key(|(a, _)| *a);
        for (bucket, entry) in buckets {
            if windows.len() >= USAGE_WINDOWS_MAX {
                break;
            }
            let Some(quota) = entry.as_object() else {
                continue;
            };
            let Some(remaining) = quota.get("remaining_fraction").and_then(Value::as_f64) else {
                continue;
            };
            let Some(used_permille) = UsedPermille::of_remaining_fraction(remaining) else {
                continue;
            };
            let Some(label) = short_quota_label(bucket) else {
                continue;
            };
            let resets_at = quota
                .get("reset_time")
                .and_then(Value::as_str)
                .and_then(parse_rfc3339_utc)
                .or_else(|| {
                    quota
                        .get("reset_in_seconds")
                        .and_then(parse_nonneg_secs)
                        .and_then(|secs| modified.checked_add(Duration::from_secs(secs)))
                });
            windows.push(UsageWindow {
                label,
                used_permille,
                resets_at,
            });
        }
    }
    assert!(windows.len() <= USAGE_WINDOWS_MAX);
    let session_cost_micro_usd = cost
        .and_then(Value::as_object)
        .and_then(|cost| cost.get("total_usd"))
        .and_then(Value::as_f64)
        .and_then(cost_usd_to_micro_usd);
    AgentUsage::new(windows, session_cost_micro_usd)
}

fn state_of(state: &Payload) -> Option<ActiveStatus> {
    if state.tool_confirmation_pending == Some(true) {
        return Some(ActiveStatus::Blocked {
            reason: BlockedReason::Permission,
            message: None,
        });
    }
    let word = state
        .agent_state
        .as_deref()
        .map(str::trim)
        .filter(|word| !word.is_empty())?;
    match word.to_ascii_lowercase().as_str() {
        "idle" => Some(ActiveStatus::Idle),
        "working" | "tool_use" | "initializing" => Some(ActiveStatus::Working),
        "reviewing" => Some(ActiveStatus::Blocked {
            reason: BlockedReason::Question,
            message: None,
        }),
        "authenticating" => Some(ActiveStatus::Blocked {
            reason: BlockedReason::Auth,
            message: None,
        }),
        _ => statuses::parse_word(Some(word), None),
    }
}

fn reported(
    id: AgentId,
    snapshot: Snapshot,
    started: SystemTime,
    terminal: Option<TerminalKey>,
) -> ReportedAgent {
    let update = update_of(snapshot.status, snapshot.modified);
    let sighting = Sighting {
        session_id: snapshot.session_id,
        cwd: snapshot.cwd,
        started_at: Some(started),
        name: snapshot.name,
        entrypoint: Some(Said::new("tui".to_owned()).expect("tui is not empty")),
        terminal,
    };
    ReportedAgent::new(READS, id, sighting, update, snapshot.proof)
        .with_telemetry(snapshot.telemetry)
}

fn update_of(status: Option<ActiveStatus>, modified: SystemTime) -> RungUpdate {
    match status {
        Some(status) => RungUpdate::Active {
            status,
            at: Some(modified),
        },
        None => RungUpdate::Clear,
    }
}

#[cfg(test)]
pub(crate) fn update_of_file(bytes: &[u8], modified: SystemTime) -> io::Result<RungUpdate> {
    let envelope: Envelope = serde_json::from_slice(bytes)
        .map_err(|error| io::Error::new(ErrorKind::InvalidData, error))?;
    Ok(update_of(state_of(&envelope.state), modified))
}

fn parse_status(
    status: hook::StatusFile,
    start: &str,
    started: SystemTime,
) -> io::Result<Option<Snapshot>> {
    assert_ne!(start, "");
    let hook::StatusFile { bytes, modified } = status;
    let envelope: Envelope = serde_json::from_slice(&bytes)
        .map_err(|error| io::Error::new(ErrorKind::InvalidData, error))?;
    let proof = match &envelope.proc_start {
        Some(recorded) => (recorded == start).then_some(Proof::Started { written: modified }),
        None => dated_since(modified, started).then_some(Proof::Dated),
    };
    let Some(proof) = proof else {
        return Ok(None);
    };
    let cwd = envelope
        .state
        .cwd()
        .map_err(|why| io::Error::new(ErrorKind::InvalidData, why))?;
    let status = state_of(&envelope.state);
    let telemetry = envelope.state.telemetry(modified);
    Ok(Some(Snapshot {
        cwd,
        session_id: envelope.state.session_id(),
        name: envelope.state.name(),
        status,
        telemetry,
        modified,
        proof,
    }))
}

fn current_install_stamp(agy: &Path) -> InstalledStamp {
    InstalledStamp {
        settings: file_stamp(&agy.join(SETTINGS_FILE)),
        script: file_stamp(&agy.join(SCRIPT_FILE)),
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

fn own_command(script_path: &Path) -> io::Result<String> {
    let Some(path) = script_path.to_str() else {
        return Err(io::Error::new(
            ErrorKind::InvalidData,
            "agy's folder is not UTF-8",
        ));
    };
    assert_ne!(path, "");
    Ok(format!("exec {}", shell_quote(path)))
}

fn write_settings(
    settings_path: &Path,
    object: &Map<String, Value>,
    mode: u32,
) -> io::Result<FileStamp> {
    let mut text = serde_json::to_string_pretty(object)?;
    text.push('\n');
    atomic_write(settings_path, text.as_bytes(), mode)
}

fn install(agy: &Path, lune: &Path) -> io::Result<InstallOutcome> {
    let Some(_lock) = FileLock::try_acquire(&agy.join(LOCK_FILE))? else {
        return Ok(InstallOutcome::Retry);
    };

    let script_path = agy.join(SCRIPT_FILE);
    let settings_path = agy.join(SETTINGS_FILE);
    let ours = own_command(&script_path)?;
    assert_ne!(ours, "");

    let snapshot = read_settings(&settings_path)?;
    let action = decide_hook_action(
        snapshot.map(),
        SETTINGS_FILE,
        "title",
        &script_path,
        SCRIPT_FILE,
        &ours,
        false,
    )?;

    match action {
        HookAction::LeaveUntouched => Ok(InstallOutcome::Installed(InstalledStamp {
            settings: snapshot.stamp(),
            script: file_stamp(&script_path),
        })),
        HookAction::RefreshScript => {
            let loaded = read_script_and_chain(&script_path, &ours)?;
            let existing = loaded.as_ref().map(|(bytes, _)| bytes.as_slice());
            let chain = loaded.as_ref().and_then(|(_, chain)| chain.as_ref());
            let text = script(lune, chain)?;
            let script_stamp = write_script(&script_path, &text, existing)?;
            Ok(InstallOutcome::Installed(InstalledStamp {
                settings: snapshot.stamp(),
                script: Some(script_stamp),
            }))
        }
        HookAction::Wire(source) => {
            let (existing, chain) = match source {
                ChainSource::None => (None, None),
                ChainSource::External(cmd) => (None, Some(cmd)),
                ChainSource::FromExistingScript => {
                    let loaded = read_script_and_chain(&script_path, &ours)?;
                    match loaded {
                        Some((bytes, chain)) => (Some(bytes), chain),
                        None => (None, None),
                    }
                }
            };
            let text = script(lune, chain.as_ref())?;
            let script_stamp = write_script(&script_path, &text, existing.as_deref())?;

            if file_stamp(&settings_path) != snapshot.stamp() {
                return Ok(InstallOutcome::Retry);
            }
            let mode = snapshot.mode();
            let mut settings = snapshot.into_map();
            let mut title = settings
                .remove("title")
                .and_then(|value| match value {
                    Value::Object(map) => Some(map),
                    _ => None,
                })
                .unwrap_or_default();
            title
                .entry("type".to_owned())
                .or_insert_with(|| Value::String("command".to_owned()));
            title.insert("command".to_owned(), Value::String(ours));
            settings.insert("title".to_owned(), Value::Object(title));
            let settings_stamp = write_settings(&settings_path, &settings, mode)?;
            Ok(InstallOutcome::Installed(InstalledStamp {
                settings: Some(settings_stamp),
                script: Some(script_stamp),
            }))
        }
    }
}

#[cfg(test)]
mod tests {
    use std::fs;
    use std::io::Write as _;
    use std::num::NonZeroU64;
    use std::process::{Command, Stdio};

    use serde_json::json;

    use crate::hook::CHAIN_PREFIX;
    use crate::process;

    use super::*;

    #[test]
    fn agy_states_map_to_lune_statuses_and_wait_reasons() {
        let state = |agent_state: Option<&str>, pending: Option<bool>| Payload {
            cwd: Some("/w".to_owned()),
            workspace: None,
            conversation_id: Some("abc".to_owned()),
            session_id: None,
            conversation_title: None,
            agent_state: agent_state.map(str::to_owned),
            tool_confirmation_pending: pending,
            model: None,
            context_window: None,
            quota: None,
            cost: None,
        };
        assert_eq!(
            state_of(&state(Some("idle"), None)),
            Some(ActiveStatus::Idle)
        );
        assert_eq!(
            state_of(&state(Some("working"), None)),
            Some(ActiveStatus::Working)
        );
        assert_eq!(
            state_of(&state(Some("tool_use"), None)),
            Some(ActiveStatus::Working)
        );
        assert_eq!(
            state_of(&state(Some("initializing"), None)),
            Some(ActiveStatus::Working)
        );
        assert_eq!(
            state_of(&state(Some("working"), Some(true))),
            Some(ActiveStatus::Blocked {
                reason: BlockedReason::Permission,
                message: None
            })
        );
        assert_eq!(
            state_of(&state(Some("reviewing"), None)),
            Some(ActiveStatus::Blocked {
                reason: BlockedReason::Question,
                message: None
            })
        );
        assert_eq!(
            state_of(&state(Some("authenticating"), None)),
            Some(ActiveStatus::Blocked {
                reason: BlockedReason::Auth,
                message: None
            })
        );
        assert_eq!(
            state_of(&state(Some("error"), None)),
            Some(ActiveStatus::Error { message: None })
        );
        assert_eq!(state_of(&state(None, None)), None);
    }

    fn chain_of(script_path: &Path) -> Option<String> {
        let ours = own_command(script_path).unwrap();
        read_script_and_chain(script_path, &ours)
            .unwrap()
            .and_then(|(_, chain)| chain.map(|cmd| cmd.as_str().to_owned()))
    }

    #[test]
    fn install_wires_title_and_chains_an_existing_user_command() {
        let scratch = tempfile::tempdir().unwrap();
        let agy = scratch.path().join("agy");
        let lune = scratch.path().join("lune");
        fs::create_dir_all(&agy).unwrap();
        fs::create_dir_all(lune.join(FOLDER)).unwrap();

        let existing = json!({
            "trustedWorkspaces": ["/w"],
            "title": {
                "type": "command",
                "command": "printf 'custom-title: '; cat | tr -d '\\n'"
            }
        });
        fs::write(agy.join(SETTINGS_FILE), existing.to_string()).unwrap();

        install(&agy, &lune).unwrap();
        let updated: Value =
            serde_json::from_str(&fs::read_to_string(agy.join(SETTINGS_FILE)).unwrap()).unwrap();
        assert_eq!(updated["trustedWorkspaces"], json!(["/w"]));
        let cmd = updated["title"]["command"].as_str().unwrap().to_owned();
        assert!(cmd.contains(SCRIPT_FILE), "{cmd}");
        assert_eq!(
            chain_of(&agy.join(SCRIPT_FILE)).as_deref(),
            Some("printf 'custom-title: '; cat | tr -d '\\n'")
        );

        let payload = json!({"cwd": "/w", "conversation_id": "c1", "agent_state": "idle"});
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
        let stdout = String::from_utf8(out.stdout).unwrap();
        assert!(stdout.starts_with("custom-title: "), "{stdout}");
        assert!(stdout.contains("\"agent_state\":\"idle\""), "{stdout}");

        let mine = lune
            .join(FOLDER)
            .join(format!("{}.json", std::process::id()));
        let wrote: Envelope = serde_json::from_slice(&fs::read(&mine).unwrap()).unwrap();
        assert_eq!(wrote.state.conversation_id.as_deref(), Some("c1"));
        assert_eq!(wrote.state.agent_state.as_deref(), Some("idle"));

        let other = scratch.path().join("other");
        fs::create_dir_all(other.join(FOLDER)).unwrap();
        install(&agy, &other).unwrap();
        assert_eq!(
            chain_of(&agy.join(SCRIPT_FILE)).as_deref(),
            Some("printf 'custom-title: '; cat | tr -d '\\n'")
        );
    }

    #[test]
    fn install_respects_disabled_title_and_invalid_settings() {
        let scratch = tempfile::tempdir().unwrap();
        let agy = scratch.path().join("agy");
        let lune = scratch.path().join("lune");
        fs::create_dir_all(&agy).unwrap();
        fs::create_dir_all(lune.join(FOLDER)).unwrap();

        let disabled =
            json!({"title": {"type": "command", "command": "echo hi", "enabled": false}});
        fs::write(agy.join(SETTINGS_FILE), disabled.to_string()).unwrap();
        install(&agy, &lune).unwrap();
        assert_eq!(
            serde_json::from_str::<Value>(&fs::read_to_string(agy.join(SETTINGS_FILE)).unwrap())
                .unwrap(),
            disabled
        );

        let non_command = json!({"title": {"type": "static", "text": "keep"}});
        fs::write(agy.join(SETTINGS_FILE), non_command.to_string()).unwrap();
        install(&agy, &lune).unwrap();
        assert_eq!(
            serde_json::from_str::<Value>(&fs::read_to_string(agy.join(SETTINGS_FILE)).unwrap())
                .unwrap(),
            non_command
        );

        for invalid in [
            json!({"title": "plain"}),
            json!({"title": {"enabled": "false", "command": "echo keep"}}),
            json!({"title": {"type": 123, "command": "echo keep"}}),
            json!({"title": {"type": "command", "command": ["echo", "keep"]}}),
            json!({"title": {"type": "command", "command": null}}),
        ] {
            let text = invalid.to_string();
            fs::write(agy.join(SETTINGS_FILE), &text).unwrap();
            assert!(install(&agy, &lune).is_err(), "{text}");
            assert_eq!(fs::read_to_string(agy.join(SETTINGS_FILE)).unwrap(), text);
        }

        fs::write(agy.join(SETTINGS_FILE), "not json").unwrap();
        assert!(install(&agy, &lune).is_err());
        assert_eq!(
            fs::read_to_string(agy.join(SETTINGS_FILE)).unwrap(),
            "not json"
        );
    }

    #[test]
    fn install_preserves_chain_across_script_errors_and_upgrades_without_self_chaining() {
        let scratch = tempfile::tempdir().unwrap();
        let agy = scratch.path().join("agy");
        let lune = scratch.path().join("lune");
        fs::create_dir_all(&agy).unwrap();
        fs::create_dir_all(lune.join(FOLDER)).unwrap();

        let existing = json!({"title": {"type": "command", "command": "printf user-title"}});
        fs::write(agy.join(SETTINGS_FILE), existing.to_string()).unwrap();
        install(&agy, &lune).unwrap();
        let script_path = agy.join(SCRIPT_FILE);
        assert_eq!(chain_of(&script_path).as_deref(), Some("printf user-title"));

        let unquoted = json!({
            "title": {
                "type": "command",
                "command": script_path.to_str().unwrap()
            }
        });
        fs::write(agy.join(SETTINGS_FILE), unquoted.to_string()).unwrap();
        install(&agy, &lune).unwrap();
        assert_eq!(chain_of(&script_path).as_deref(), Some("printf user-title"));

        let corrupted = "#!/bin/sh\necho corrupted\n";
        fs::write(&script_path, corrupted).unwrap();
        assert!(install(&agy, &lune).is_err());
        assert_eq!(fs::read_to_string(&script_path).unwrap(), corrupted);

        let self_chain = format!(
            "#!/bin/sh\n{CHAIN_PREFIX}{}\n",
            serde_json::to_string(&script_path.to_str().unwrap()).unwrap()
        );
        fs::write(&script_path, &self_chain).unwrap();
        assert!(install(&agy, &lune).is_err());
    }

    #[test]
    fn install_retries_when_lock_is_held_elsewhere() {
        let scratch = tempfile::tempdir().unwrap();
        let agy = scratch.path().join("agy");
        let lune = scratch.path().join("lune");
        fs::create_dir_all(&agy).unwrap();
        fs::create_dir_all(lune.join(FOLDER)).unwrap();

        let lock = FileLock::try_acquire(&agy.join(LOCK_FILE))
            .unwrap()
            .unwrap();
        assert_eq!(install(&agy, &lune).unwrap(), InstallOutcome::Retry);
        let mut files = AgentFiles::new(&lune, Some(agy.clone()));
        assert!(files.scan().1);
        assert!(!agy.join(SETTINGS_FILE).exists());
        drop(lock);
        assert!(!files.scan().1);
        assert!(agy.join(SETTINGS_FILE).is_file());
        assert!(matches!(
            install(&agy, &lune).unwrap(),
            InstallOutcome::Installed(_)
        ));
    }

    #[test]
    fn oversized_hook_stdin_keeps_existing_state_file_and_forwards_full_stdin_to_chain() {
        let scratch = tempfile::tempdir().unwrap();
        let agy = scratch.path().join("agy");
        let lune = scratch.path().join("lune");
        fs::create_dir_all(&agy).unwrap();
        fs::create_dir_all(lune.join(FOLDER)).unwrap();

        let existing = json!({"title": {"type": "command", "command": "wc -c"}});
        fs::write(agy.join(SETTINGS_FILE), existing.to_string()).unwrap();
        install(&agy, &lune).unwrap();
        let updated: Value =
            serde_json::from_str(&fs::read_to_string(agy.join(SETTINGS_FILE)).unwrap()).unwrap();
        let cmd = updated["title"]["command"].as_str().unwrap().to_owned();

        let valid =
            json!({"cwd": "/w", "conversation_id": "c1", "agent_state": "idle"}).to_string();
        let run = |input: &[u8]| {
            let mut child = Command::new("sh")
                .args(["-c", &cmd])
                .stdin(Stdio::piped())
                .stdout(Stdio::piped())
                .spawn()
                .unwrap();
            child.stdin.take().unwrap().write_all(input).unwrap();
            let out = child.wait_with_output().unwrap();
            assert!(out.status.success());
            String::from_utf8(out.stdout).unwrap().trim().to_owned()
        };

        assert_eq!(run(valid.as_bytes()), valid.len().to_string());
        let mine = lune
            .join(FOLDER)
            .join(format!("{}.json", std::process::id()));
        let before = fs::read_to_string(&mine).unwrap();

        let huge = format!(
            "{{\"cwd\":\"/w\",\"conversation_title\":\"{}\",\"agent_state\":\"working\"}}",
            "x".repeat(70_000)
        );
        assert_eq!(run(huge.as_bytes()), huge.len().to_string());
        assert_eq!(fs::read_to_string(&mine).unwrap(), before);
    }

    #[test]
    fn payload_cwd_trims_and_falls_back_to_workspace_current_dir() {
        let make = |cwd: Option<&str>, current_dir: Option<&str>| Payload {
            cwd: cwd.map(str::to_owned),
            workspace: current_dir.map(|dir| Workspace {
                current_dir: Some(dir.to_owned()),
            }),
            conversation_id: None,
            session_id: None,
            conversation_title: None,
            agent_state: None,
            tool_confirmation_pending: None,
            model: None,
            context_window: None,
            quota: None,
            cost: None,
        };
        assert_eq!(
            make(Some("  /w/one  "), Some("/w/two"))
                .cwd()
                .unwrap()
                .as_str(),
            "/w/one"
        );
        assert_eq!(
            make(Some("relative/path"), Some(" /w/two "))
                .cwd()
                .unwrap()
                .as_str(),
            "/w/two"
        );
        assert_eq!(
            make(Some("  "), Some("/w/two")).cwd().unwrap().as_str(),
            "/w/two"
        );
        assert_eq!(
            make(Some("  /w/one/  "), Some("/w/two"))
                .cwd()
                .unwrap()
                .as_str(),
            "/w/one"
        );
        assert_eq!(make(Some("/"), Some("/w/two")).cwd(), Ok(Cwd::Root));
        assert_eq!(make(Some("/"), None).cwd(), Ok(Cwd::Root));
        assert!(make(Some("relative"), Some("also-relative")).cwd().is_err());
        assert!(make(Some("//"), None).cwd().is_err());
    }

    #[test]
    fn payload_conversation_title_is_tagged_as_auto_not_user_given() {
        let payload = Payload {
            cwd: Some("/w".to_owned()),
            workspace: None,
            conversation_id: Some("9c696c75-660f-4097-934f-e1cc290e4bd1".to_owned()),
            session_id: None,
            conversation_title: Some("  Feature parity  ".to_owned()),
            agent_state: Some("working".to_owned()),
            tool_confirmation_pending: None,
            model: None,
            context_window: None,
            quota: None,
            cost: None,
        };
        let name = payload.name().expect("non-empty title produces a Name");
        assert_eq!(name.source, Some(Source::Auto));
        assert_eq!(name.given(), None);
        assert_eq!(name.auto(), Some("Feature parity"));
    }

    #[test]
    fn scan_reaps_dead_pid_files_and_caches_install_verification() {
        let scratch = tempfile::tempdir().unwrap();
        let agy = scratch.path().join("agy");
        let lune = scratch.path().join("lune");
        fs::create_dir_all(&agy).unwrap();
        fs::create_dir_all(&lune).unwrap();

        let mut files = AgentFiles::new(&lune, Some(agy.clone()));
        let dead_json = files.dir().join("99999999.json");
        let dead_tmp = files.dir().join(".99999999.tmp");
        fs::write(&dead_json, "{}").unwrap();
        fs::write(&dead_tmp, "{}").unwrap();

        assert_eq!(files.scan().0, []);
        assert!(!dead_json.exists());
        assert!(!dead_tmp.exists());
        let first_stamp = files.installed.expect("hook installed and stamped");
        assert_eq!(files.scan().0, []);
        assert_eq!(files.installed, Some(first_stamp));
    }

    #[test]
    fn scan_retains_live_agent_during_torn_read() {
        let scratch = tempfile::tempdir().unwrap();
        let lune = scratch.path().join("lune");
        fs::create_dir_all(&lune).unwrap();

        let mut files = AgentFiles::new(&lune, None);
        let pid = std::process::id();
        let start = process::start(pid).unwrap();
        let state_file = files.dir().join(format!("{pid}.json"));
        let valid = json!({
            "procStart": start.as_str(),
            "state": {
                "cwd": "/w",
                "conversation_id": "",
                "agent_state": "idle"
            }
        });
        fs::write(&state_file, valid.to_string()).unwrap();

        let first = files.scan().0;
        assert_eq!(first.len(), 1);
        assert_eq!(first[0].seen().session_id, None);
        assert!(matches!(
            first[0].report().update(),
            RungUpdate::Active {
                status: ActiveStatus::Idle,
                ..
            }
        ));

        fs::write(&state_file, "{truncated").unwrap();
        let (during_torn, retry) = files.scan();
        assert!(retry);
        assert_eq!(during_torn, first);
    }

    #[test]
    fn payload_parses_telemetry_model_context_quota_and_cost() {
        let now = SystemTime::UNIX_EPOCH + Duration::from_secs(1_777_000_007);
        let raw = json!({
            "cwd": "/w",
            "conversation_id": "c1",
            "agent_state": "working",
            "model": {
                "id": "claude-opus-4-6-high",
                "display_name": "Claude Opus 4.6 (High)",
                "effort": "high"
            },
            "context_window": {
                "context_window_size": 1_000_000,
                "used_percentage": 12.4,
                "current_usage": {
                    "input_tokens": 100_000,
                    "cache_read_input_tokens": 24_000
                }
            },
            "quota": {
                "claude": {
                    "remaining_fraction": 0.65,
                    "reset_time": "2026-05-01T12:00:00Z"
                },
                "gemini_pro": {
                    "remaining_fraction": 0.20,
                    "reset_in_seconds": 3600
                }
            },
            "cost": {
                "total_usd": 0.42
            }
        });
        let payload: Payload = serde_json::from_value(raw).unwrap();
        let telemetry = payload.telemetry(now).expect("telemetry is present");
        assert_eq!(
            telemetry.model().map(TelemetryText::as_str),
            Some("Claude Opus 4.6")
        );
        assert_eq!(telemetry.effort().map(TelemetryText::as_str), Some("high"));
        let context = telemetry.context().expect("context is present");
        assert_eq!(context.used_permille.get(), 124);
        assert_eq!(context.window_tokens.map(NonZeroU64::get), Some(1_000_000));
        assert_eq!(context.used_tokens, Some(124_000));
        let usage = telemetry.usage().expect("usage is present");
        assert_eq!(usage.windows().len(), 2);
        assert_eq!(usage.windows()[0].label.as_str(), "claude");
        assert_eq!(usage.windows()[0].used_permille.get(), 350);
        assert!(usage.windows()[0].resets_at.is_some());
        assert_eq!(usage.windows()[1].label.as_str(), "pro");
        assert_eq!(usage.windows()[1].used_permille.get(), 800);
        assert_eq!(
            usage.windows()[1].resets_at,
            Some(now + Duration::from_hours(1))
        );
        assert_eq!(usage.session_cost_micro_usd(), Some(420_000));
    }

    #[test]
    fn malformed_telemetry_fields_never_drop_agy_agent_parsing() {
        let now = SystemTime::UNIX_EPOCH + Duration::from_secs(1_777_000_007);
        let raw = json!({
            "procStart": "42",
            "state": {
                "cwd": "/w",
                "conversation_id": "c2",
                "agent_state": "working",
                "model": 123,
                "context_window": {
                    "context_window_size": -1,
                    "used_percentage": 42.5,
                    "current_usage": "bad"
                },
                "quota": {
                    "bad_null": null,
                    "claude": {
                        "remaining_fraction": 0.5,
                        "reset_in_seconds": -5
                    },
                    "gemini_flash": {
                        "remaining_fraction": 0.25,
                        "reset_in_seconds": 120.4
                    }
                },
                "cost": "n/a"
            }
        });
        let envelope: Envelope = serde_json::from_value(raw).unwrap();
        assert_eq!(envelope.state.cwd().unwrap().as_str(), "/w");
        assert_eq!(state_of(&envelope.state), Some(ActiveStatus::Working));
        let telemetry = envelope
            .state
            .telemetry(now)
            .expect("valid siblings remain");
        assert_eq!(telemetry.model(), None);
        assert_eq!(telemetry.context().unwrap().used_permille.get(), 425);
        assert_eq!(telemetry.context().unwrap().window_tokens, None);
        let windows = telemetry.usage().unwrap().windows();
        assert_eq!(windows.len(), 2);
        assert_eq!(windows[0].label.as_str(), "claude");
        assert_eq!(windows[0].resets_at, None);
        assert_eq!(windows[1].label.as_str(), "flash");
        assert_eq!(windows[1].resets_at, Some(now + Duration::from_mins(2)));
    }

    #[test]
    fn install_preserves_gemini_api_key_settings_and_parses_api_key_hook_payload() {
        let scratch = tempfile::tempdir().unwrap();
        let agy = scratch.path().join("agy");
        let lune = scratch.path().join("lune");
        fs::create_dir_all(&agy).unwrap();
        fs::create_dir_all(lune.join(FOLDER)).unwrap();

        let existing = json!({
            "modelProvider": "gemini",
            "customModelsConfig": {
                "customModels": [
                    { "modelName": "gemini-api://example.test/models/gemini-3.1-pro" }
                ]
            }
        });
        fs::write(agy.join(SETTINGS_FILE), existing.to_string()).unwrap();

        install(&agy, &lune).unwrap();
        let updated: Value =
            serde_json::from_str(&fs::read_to_string(agy.join(SETTINGS_FILE)).unwrap()).unwrap();
        assert_eq!(updated["modelProvider"], json!("gemini"));
        assert_eq!(
            updated["customModelsConfig"],
            existing["customModelsConfig"]
        );
        assert!(
            updated["title"]["command"]
                .as_str()
                .is_some_and(|cmd| cmd.contains(SCRIPT_FILE))
        );

        let now = SystemTime::UNIX_EPOCH + Duration::from_secs(1_777_000_009);
        let hook_payload = json!({
            "procStart": "99",
            "state": {
                "cwd": "/w",
                "session_id": "conv-api-key",
                "conversation_id": "conv-api-key",
                "model": {
                    "id": "Gemini 3.1 Pro (Low)",
                    "display_name": "Gemini 3.1 Pro (Low)",
                    "effort": "low"
                },
                "context_window": {
                    "context_window_size": 1_048_576,
                    "used_percentage": 1.25,
                    "current_usage": {
                        "input_tokens": 10,
                        "output_tokens": 5,
                        "cache_creation_input_tokens": 0,
                        "cache_read_input_tokens": 0
                    }
                },
                "agent_state": "working"
            }
        });
        let envelope: Envelope = serde_json::from_value(hook_payload).unwrap();
        assert_eq!(envelope.state.cwd().unwrap().as_str(), "/w");
        assert_eq!(
            envelope.state.session_id().as_ref().map(Said::as_str),
            Some("conv-api-key")
        );
        assert_eq!(state_of(&envelope.state), Some(ActiveStatus::Working));
        let telemetry = envelope.state.telemetry(now).unwrap();
        assert_eq!(
            telemetry.model().map(TelemetryText::as_str),
            Some("Gemini 3.1 Pro")
        );
        assert_eq!(telemetry.effort().map(TelemetryText::as_str), Some("low"));
        assert_eq!(telemetry.usage(), None);
    }
}

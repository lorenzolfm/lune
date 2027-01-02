use std::collections::BTreeMap;
use std::env;
use std::fs::{self, File};
use std::io::Read as _;
use std::os::unix::fs::PermissionsExt as _;
use std::path::{Path, PathBuf};

use lune_domain::agent::{FlowHarness, Harness};
use lune_domain::harnesses::{
    AGENT_QUOTA_WAIT_SECS_MAX, HarnessAvailability, HarnessConfig, HarnessQuotaSnapshot,
    HarnessStatus, UsageReading, estimate_refusal_reset_secs, evaluate_harness_quota,
    harness_index,
};
use lune_protocol::telemetry::AgentUsage;
use serde::{Deserialize, Serialize};
use serde_json::Value as JsonValue;

use crate::api;
use crate::log;
use crate::state::{self, PrivateFileSpec, WriteDurability};
use crate::transcripts::Folders;

const REFUSALS_FILE: &str = "harness-refusals.json";

const REFUSALS_BYTES_MAX: usize = 8 * 1024;

const SETTINGS_BYTES_MAX: usize = 64 * 1024;

const PATH_ENTRIES_MAX: usize = 512;

const REFUSALS_SPEC: PrivateFileSpec =
    PrivateFileSpec::new("harness quota refusals", "lune", REFUSALS_BYTES_MAX);

const _: () = assert!(REFUSALS_BYTES_MAX >= 512);
const _: () = assert!(SETTINGS_BYTES_MAX > 0);
const _: () = assert!(PATH_ENTRIES_MAX > 0);

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub(super) struct HarnessRefusals {
    path: Option<PathBuf>,
    until: [Option<u64>; FlowHarness::ALL.len()],
}

#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct RefusalsOnDisk {
    until: BTreeMap<String, u64>,
}

impl HarnessRefusals {
    pub(super) fn open(state_dir: Option<&Path>) -> Self {
        let Some(dir) = state_dir else {
            return Self::default();
        };
        let path = dir.join(REFUSALS_FILE);
        let until = match read_refusals(&path) {
            Ok(until) => until,
            Err(why) => {
                log::say(&format!("harness quota refusals start empty: {why}"));
                [None; FlowHarness::ALL.len()]
            }
        };
        Self {
            path: Some(path),
            until,
        }
    }

    #[must_use]
    pub(super) fn detached(&self) -> Self {
        Self {
            path: None,
            until: self.until,
        }
    }

    #[must_use]
    pub(super) fn until(&self, harness: FlowHarness, now_secs: u64) -> Option<u64> {
        let max_until = now_secs.saturating_add(AGENT_QUOTA_WAIT_SECS_MAX);
        self.until[harness_index(harness)]
            .filter(|&at| at > now_secs)
            .map(|at| at.min(max_until))
    }

    pub(super) fn record(&mut self, harness: FlowHarness, resets_at_secs: u64, now_secs: u64) {
        self.prune_expired(now_secs);
        if resets_at_secs <= now_secs {
            return;
        }
        let bounded = resets_at_secs.min(now_secs.saturating_add(AGENT_QUOTA_WAIT_SECS_MAX));
        assert!(bounded > now_secs);
        let slot = &mut self.until[harness_index(harness)];
        let next = Some(slot.map_or(bounded, |prev| prev.max(bounded)));
        if *slot == next {
            return;
        }
        *slot = next;
        self.save(now_secs);
    }

    pub(super) fn apply_to_snapshot(&self, snapshot: &mut HarnessQuotaSnapshot, now_secs: u64) {
        for harness in FlowHarness::ALL {
            if let Some(at) = self.until(harness, now_secs) {
                snapshot.mark_refused(harness, at);
            }
        }
    }

    fn prune_expired(&mut self, now_secs: u64) {
        for slot in &mut self.until {
            if slot.is_some_and(|at| at <= now_secs) {
                *slot = None;
            }
        }
    }

    fn save(&self, now_secs: u64) {
        let Some(path) = &self.path else {
            return;
        };
        let mut until = BTreeMap::new();
        for harness in FlowHarness::ALL {
            if let Some(at) = self.until(harness, now_secs) {
                until.insert(harness.program().to_owned(), at);
            }
        }
        let bytes = match serde_json::to_vec(&RefusalsOnDisk { until }) {
            Ok(bytes) => bytes,
            Err(error) => {
                log::say(&format!(
                    "harness quota refusals did not serialize: {error}"
                ));
                return;
            }
        };
        assert!(bytes.len() <= REFUSALS_BYTES_MAX);
        if let Err(error) = state::write_private_in_standard_dir(
            path,
            &bytes,
            REFUSALS_SPEC,
            WriteDurability::Durable,
        ) {
            log::say(&format!("{}: {error}", path.display()));
        }
    }
}

fn read_refusals(path: &Path) -> Result<[Option<u64>; FlowHarness::ALL.len()], String> {
    let Some(bytes) = state::read_private_in_standard_dir(path, REFUSALS_SPEC)? else {
        return Ok([None; FlowHarness::ALL.len()]);
    };
    let parsed: RefusalsOnDisk =
        serde_json::from_slice(&bytes).map_err(|error| format!("{}: {error}", path.display()))?;
    if parsed.until.len() > FlowHarness::ALL.len() {
        return Err(format!("{}: too many harness entries", path.display()));
    }
    let mut out = [None; FlowHarness::ALL.len()];
    for (name, at) in parsed.until {
        let Some(harness) = Harness::from_program(&name).and_then(|h| FlowHarness::of(h).ok())
        else {
            return Err(format!("{}: unknown harness {name:?}", path.display()));
        };
        if at == 0 {
            return Err(format!(
                "{}: harness {name:?} has zero reset timestamp",
                path.display()
            ));
        }
        out[harness_index(harness)] = Some(at);
    }
    Ok(out)
}

#[must_use]
pub(super) fn is_installed(harness: FlowHarness) -> bool {
    let Some(paths) = env::var_os("PATH") else {
        return false;
    };
    let program = harness.program();
    for dir in env::split_paths(&paths).take(PATH_ENTRIES_MAX) {
        let candidate = dir.join(program);
        if let Ok(meta) = fs::metadata(&candidate)
            && meta.is_file()
            && meta.permissions().mode() & 0o111 != 0
        {
            return true;
        }
    }
    false
}

fn read_small_text(path: &Path) -> Option<String> {
    let file = File::open(path).ok()?;
    let meta = file.metadata().ok()?;
    let limit = u64::try_from(SETTINGS_BYTES_MAX).expect("settings limit fits u64");
    if !meta.is_file() || meta.len() > limit {
        return None;
    }
    let mut bytes = Vec::new();
    file.take(limit.saturating_add(1))
        .read_to_end(&mut bytes)
        .ok()?;
    if bytes.len() > SETTINGS_BYTES_MAX {
        return None;
    }
    String::from_utf8(bytes).ok()
}

fn read_json_model(path: &Path) -> Option<String> {
    let text = read_small_text(path)?;
    let parsed: JsonValue = serde_json::from_str(&text).ok()?;
    let object = parsed.as_object()?;
    for key in ["model", "defaultModel", "modelName"] {
        if let Some(model) = object.get(key).and_then(JsonValue::as_str) {
            let trimmed = model.trim();
            if !trimmed.is_empty() {
                return Some(trimmed.to_owned());
            }
        }
    }
    None
}

fn read_codex_model(path: &Path) -> Option<String> {
    let text = read_small_text(path)?;
    let parsed: toml::Table = toml::from_str(&text).ok()?;
    let model = parsed.get("model")?.as_str()?.trim();
    (!model.is_empty()).then(|| model.to_owned())
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub(super) struct ShipModels {
    models: [Option<String>; FlowHarness::ALL.len()],
}

impl ShipModels {
    #[must_use]
    pub(super) fn read(folders: &Folders) -> Self {
        let mut models = [const { None }; FlowHarness::ALL.len()];
        let agy_dir = folders
            .agy
            .as_ref()
            .map(crate::transcripts::Folder::as_path)
            .map(Path::to_path_buf)
            .or_else(|| crate::agy::folder().map(|f| f.as_path().to_path_buf()));
        if let Some(dir) = agy_dir {
            models[harness_index(FlowHarness::Antigravity)] =
                read_json_model(&dir.join("settings.json"));
        }
        let codex_dir = folders
            .codex
            .as_ref()
            .map(crate::transcripts::Folder::as_path)
            .map(Path::to_path_buf)
            .or_else(|| crate::codex::folder().map(|f| f.as_path().to_path_buf()));
        if let Some(dir) = codex_dir {
            models[harness_index(FlowHarness::Codex)] = read_codex_model(&dir.join("config.toml"));
        }
        let claude_dir = folders
            .claude
            .as_ref()
            .map(crate::transcripts::Folder::as_path)
            .map(Path::to_path_buf)
            .or_else(|| crate::claude::folder().map(|f| f.as_path().to_path_buf()));
        if let Some(dir) = claude_dir {
            models[harness_index(FlowHarness::ClaudeCode)] =
                read_json_model(&dir.join("settings.json"));
        }
        Self { models }
    }

    #[must_use]
    pub(super) fn get(&self, harness: FlowHarness) -> Option<&str> {
        self.models[harness_index(harness)].as_deref()
    }
}

#[must_use]
pub(super) fn readings_for(
    harness: FlowHarness,
    agents: &[api::Agent],
    cached_claude: Option<&AgentUsage>,
) -> Vec<UsageReading> {
    let want = harness.harness().to_api();
    let mut readings: Vec<UsageReading> = agents
        .iter()
        .filter(|agent| agent.runs_in() == want)
        .filter_map(|agent| {
            let telemetry = agent.telemetry.as_ref()?;
            let usage = AgentUsage::of_api(telemetry.usage.as_ref()?)?;
            Some(UsageReading {
                model: telemetry.model.clone(),
                usage,
            })
        })
        .collect();
    if harness == FlowHarness::ClaudeCode
        && let Some(cached) = cached_claude
    {
        readings.push(UsageReading {
            model: None,
            usage: cached.clone(),
        });
    }
    readings
}

#[must_use]
pub(super) fn agent_quota_resets_at_for_model(
    harness: FlowHarness,
    ship_model: Option<&str>,
    agents: &[api::Agent],
    cached_claude: Option<&AgentUsage>,
    now_secs: u64,
) -> u64 {
    let readings = readings_for(harness, agents, cached_claude);
    estimate_refusal_reset_secs(harness, ship_model, &readings, now_secs)
}

#[must_use]
pub(super) fn build_snapshot(
    config: &HarnessConfig,
    agents: &[api::Agent],
    cached_claude: Option<&AgentUsage>,
    refusals: &HarnessRefusals,
    ship_models: &ShipModels,
    mut installed_check: impl FnMut(FlowHarness) -> bool,
    now_secs: u64,
) -> HarnessQuotaSnapshot {
    let statuses = FlowHarness::ALL.map(|harness| {
        let installed = installed_check(harness);
        let leave_at_percent = config.leave_at(harness);
        let availability = if installed {
            let readings = readings_for(harness, agents, cached_claude);
            let quota = evaluate_harness_quota(
                harness,
                ship_models.get(harness),
                &readings,
                refusals.until(harness, now_secs),
                leave_at_percent,
                now_secs,
            );
            HarnessAvailability::of(true, quota)
        } else {
            HarnessAvailability::NotInstalled
        };
        HarnessStatus {
            harness,
            availability,
            leave_at_percent,
        }
    });
    HarnessQuotaSnapshot::from_statuses(statuses)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn detached_refusals_never_write_disk_and_bounds_apply_on_read() {
        let dir = tempfile::tempdir().unwrap();
        let mut owned = HarnessRefusals::open(Some(dir.path()));
        owned.record(FlowHarness::Antigravity, 1_700_000_600, 1_700_000_000);
        let file = dir.path().join(REFUSALS_FILE);
        assert!(file.exists());
        let before = fs::read(&file).unwrap();

        let mut detached = owned.detached();
        detached.record(FlowHarness::Codex, 1_700_000_900, 1_700_000_000);
        assert_eq!(
            detached.until(FlowHarness::Codex, 1_700_000_000),
            Some(1_700_000_900)
        );
        assert_eq!(fs::read(&file).unwrap(), before);

        let mut snap = HarnessQuotaSnapshot::uniform(
            HarnessAvailability::Available,
            &HarnessConfig::default(),
        );
        detached.apply_to_snapshot(&mut snap, 1_700_000_000);
        assert_eq!(
            snap.status(FlowHarness::Antigravity).availability,
            HarnessAvailability::Out {
                resets_at_secs: Some(1_700_000_600),
            }
        );
        assert_eq!(
            snap.status(FlowHarness::Codex).availability,
            HarnessAvailability::Out {
                resets_at_secs: Some(1_700_000_900),
            }
        );

        let mut unbounded = HarnessRefusals::default();
        unbounded.record(FlowHarness::Pi, u64::MAX, 1_700_000_000);
        assert_eq!(
            unbounded.until(FlowHarness::Pi, 1_700_000_000),
            Some(1_700_000_000 + AGENT_QUOTA_WAIT_SECS_MAX)
        );
    }
}

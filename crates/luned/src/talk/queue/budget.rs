use std::path::{Path, PathBuf};
use std::process::Command;
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use lune_domain::agent::FlowHarness;
use lune_domain::projects::Dir;
use lune_protocol::telemetry::{
    AgentUsage, TelemetryText, USAGE_WINDOWS_MAX, UsageWindow, UsedPermille, freshest_windows,
    parse_rfc3339_utc,
};
use serde::{Deserialize, Serialize};
use serde_json::Value;

use super::QueueLimits;
use crate::state::{self, PrivateFileSpec, WriteDurability};
use crate::{api, log, program};

const GIB: u64 = 1 << 30;
pub(super) const PER_BUILD_GIB: u32 = 20;
const PER_BUILD: u64 = (PER_BUILD_GIB as u64) * GIB;
const CLAUDE_USAGE_FILE: &str = "claude-usage.json";
const CLAUDE_USAGE_BYTES_MAX: usize = 64 * 1024;
const CLAUDE_USAGE_SPEC: PrivateFileSpec =
    PrivateFileSpec::new("claude usage cache", ".talk", CLAUDE_USAGE_BYTES_MAX);

#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct CachedClaudeUsage {
    windows: Vec<CachedUsageWindow>,
}

#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct CachedUsageWindow {
    label: String,
    used_permille: u16,
    resets_at_unix_secs: u64,
}

#[derive(Debug)]
pub(crate) struct ClaudeUsageCache {
    path: PathBuf,
    kept: Vec<UsageWindow>,
}

impl ClaudeUsageCache {
    pub(crate) fn open() -> Result<Self, String> {
        Ok(Self::open_at(
            crate::talk::folder()?.join(CLAUDE_USAGE_FILE),
        ))
    }

    fn open_at(path: PathBuf) -> Self {
        let kept = read_windows(&path).unwrap_or_else(|why| {
            log::say(&format!("Claude Code usage starts empty: {why}"));
            Vec::new()
        });
        Self { path, kept }
    }

    pub(crate) fn read() -> Option<AgentUsage> {
        let path = crate::talk::folder().ok()?.join(CLAUDE_USAGE_FILE);
        AgentUsage::new(read_windows(&path).ok()?, None)
    }

    pub(crate) fn keep<'a>(
        &mut self,
        live: impl IntoIterator<Item = &'a AgentUsage>,
    ) -> Result<(), String> {
        let kept = AgentUsage::new(self.kept.clone(), None);
        let mut usages: Vec<&AgentUsage> = live.into_iter().collect();
        usages.extend(&kept);
        let mut freshest = freshest_windows(usages);
        freshest.retain(|window| window.resets_at.is_some());
        if freshest == self.kept {
            return Ok(());
        }
        write_windows(&self.path, &freshest)?;
        self.kept = freshest;
        Ok(())
    }
}

fn write_windows(path: &Path, windows: &[UsageWindow]) -> Result<(), String> {
    assert!(windows.len() <= USAGE_WINDOWS_MAX);
    let windows = windows
        .iter()
        .map(|window| {
            let resets_at = window.resets_at.expect("only a resetting window is kept");
            let since = resets_at
                .duration_since(UNIX_EPOCH)
                .map_err(|_| format!("the {} window resets before 1970", window.label.as_str()))?;
            Ok(CachedUsageWindow {
                label: window.label.as_str().to_owned(),
                used_permille: window.used_permille.get(),
                resets_at_unix_secs: since.as_secs(),
            })
        })
        .collect::<Result<Vec<_>, String>>()?;
    let bytes =
        serde_json::to_vec(&CachedClaudeUsage { windows }).map_err(|error| error.to_string())?;
    assert!(bytes.len() <= CLAUDE_USAGE_BYTES_MAX);
    state::write_private_in_standard_dir(path, &bytes, CLAUDE_USAGE_SPEC, WriteDurability::Durable)
        .map_err(|error| format!("{}: {error}", path.display()))
}

fn read_windows(path: &Path) -> Result<Vec<UsageWindow>, String> {
    let Some(bytes) = state::read_private_in_standard_dir(path, CLAUDE_USAGE_SPEC)? else {
        return Ok(Vec::new());
    };
    let invalid = |why: &str| format!("{}: {why}", path.display());
    let cached: CachedClaudeUsage =
        serde_json::from_slice(&bytes).map_err(|error| invalid(&error.to_string()))?;
    if cached.windows.len() > USAGE_WINDOWS_MAX {
        return Err(invalid("too many usage windows"));
    }
    cached
        .windows
        .into_iter()
        .map(|window| {
            let resets_at = Duration::from_secs(window.resets_at_unix_secs);
            Ok(UsageWindow {
                label: TelemetryText::parse(&window.label)
                    .ok_or_else(|| invalid("invalid window label"))?,
                used_permille: UsedPermille::try_new(window.used_permille)
                    .ok_or_else(|| invalid("invalid window usage"))?,
                resets_at: Some(
                    UNIX_EPOCH
                        .checked_add(resets_at)
                        .ok_or_else(|| invalid("invalid window reset"))?,
                ),
            })
        })
        .collect()
}

pub(super) fn disk(dir: &Dir) -> Option<u64> {
    let stat = rustix::fs::statvfs(dir.as_path()).ok()?;
    stat.f_bavail.checked_mul(stat.f_frsize)
}

pub(super) fn check_disk(
    free: Option<u64>,
    limits: QueueLimits,
    running: &[FlowHarness],
) -> Result<(), String> {
    let free = free.ok_or_else(|| "free disk space is unknown".to_owned())?;
    assert!(running.len() <= lune_domain::flows::FLOWS_MAX);
    let builds = u64::try_from(running.len()).expect("FLOWS_MAX fits u64") + 1;
    let needed = u64::from(limits.free_gib) * GIB + builds * PER_BUILD;
    if free < needed {
        return Err(format!(
            "disk below {} GiB including build space",
            needed / GIB
        ));
    }
    Ok(())
}

pub(super) fn agy() -> Option<Vec<u8>> {
    program::run_alone_up_to(
        Command::new("agy").args(["usage", "--json"]),
        Duration::from_secs(60),
        256 * 1024,
    )
    .ok()?
    .answer()
    .ok()
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) struct Choice {
    pub harness: FlowHarness,
    pub expires: SystemTime,
}

#[derive(Clone, Copy)]
struct Balance {
    remaining: u16,
    expires: SystemTime,
}

impl Balance {
    fn both(self, other: Self) -> Self {
        Self {
            remaining: self.remaining.min(other.remaining),
            expires: self.expires.min(other.expires),
        }
    }
}

fn gemini(bytes: &[u8], now: SystemTime) -> Option<Balance> {
    let usage: Value = serde_json::from_slice(bytes).ok()?;
    if usage["status"] != "SUCCESS" {
        return None;
    }
    let groups = usage.pointer("/command/data/groups")?.as_array()?;
    let buckets = groups
        .iter()
        .filter_map(|group| group["buckets"].as_array())
        .flatten();
    let read = |id: &str| {
        let mut matching = buckets.clone().filter(|bucket| bucket["id"] == id);
        let bucket = matching.next()?;
        let expires = parse_rfc3339_utc(bucket["reset_time"].as_str()?)?;
        if matching.next().is_some()
            || bucket.get("disabled").is_some_and(|value| value != false)
            || expires <= now
        {
            return None;
        }
        let remaining = bucket["remaining_fraction"].as_f64()?;
        (0.0..=1.0).contains(&remaining).then_some(Balance {
            remaining: (remaining * 1000.0).floor() as u16,
            expires,
        })
    };
    Some(read("gemini-5h")?.both(read("gemini-weekly")?))
}

fn claude(agents: &[api::Agent], cached: Option<&AgentUsage>, now: SystemTime) -> Option<Balance> {
    let mut usage: Vec<_> = agents
        .iter()
        .filter(|agent| agent.runs_in() == api::Harness::ClaudeCode)
        .filter_map(|agent| AgentUsage::of_api(agent.telemetry.as_ref()?.usage.as_ref()?))
        .collect();
    if let Some(cached) = cached {
        usage.push(cached.clone());
    }
    let windows = freshest_windows(&usage);
    let read = |label: &str| {
        let window = windows
            .iter()
            .find(|window| window.label.as_str() == label)?;
        let expires = window.resets_at?;
        (expires > now).then_some(Balance {
            remaining: 1000 - window.used_permille.get(),
            expires,
        })
    };
    Some(read("5h")?.both(read("7d")?))
}

pub(super) fn pick(
    limits: QueueLimits,
    running: &[FlowHarness],
    agy: Option<&[u8]>,
    agents: &[api::Agent],
    cached_claude: Option<&AgentUsage>,
    now: SystemTime,
) -> Result<Choice, String> {
    let gemini = agy.and_then(|bytes| gemini(bytes, now));
    let claude = claude(agents, cached_claude, now);
    let minimum = limits.min_percent * 10;
    let candidates = [
        (FlowHarness::ClaudeCode, claude),
        (FlowHarness::Antigravity, gemini),
    ];
    candidates
        .into_iter()
        .filter_map(|(harness, balance)| Some((harness, balance?)))
        .filter(|(harness, balance)| !running.contains(harness) && balance.remaining >= minimum)
        .max_by_key(|(_, balance)| balance.remaining)
        .map(|(harness, balance)| {
            assert!(balance.expires > now);
            assert!(balance.remaining >= minimum);
            Choice {
                harness,
                expires: balance.expires,
            }
        })
        .ok_or_else(|| {
            let status = |harness, left: Option<Balance>| {
                if running.contains(&harness) {
                    return "already shipping".to_owned();
                }
                left.map_or_else(
                    || "unknown".to_owned(),
                    |left| format!("{}% left", left.remaining / 10),
                )
            };
            format!(
                "need {}% in both windows (overnight harnesses: Gemini, Claude Code): Gemini {}, Claude Code {}",
                limits.min_percent,
                status(FlowHarness::Antigravity, gemini),
                status(FlowHarness::ClaudeCode, claude)
            )
        })
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    const NOW: SystemTime = SystemTime::UNIX_EPOCH;
    const AGY: FlowHarness = FlowHarness::Antigravity;
    const CLAUDE: FlowHarness = FlowHarness::ClaudeCode;

    fn usage(five: f64, week: f64) -> Vec<u8> {
        serde_json::to_vec(&json!({"status":"SUCCESS","command":{"data":{"groups":[
            {"buckets":[{"id":"3p-weekly","remaining_fraction":1,"reset_time":"2026-12-22T00:00:00Z"}]},
            {"buckets":[
                {"id":"gemini-5h","remaining_fraction":five,"reset_time":"2026-12-18T11:34:12Z"},
                {"id":"gemini-weekly","remaining_fraction":week,"reset_time":"2026-12-20T19:47:28Z"}
            ]}
        ]}}})).unwrap()
    }

    fn agent(harness: FlowHarness, five: u32, week: u32) -> api::Agent {
        let window = |label: &str, used_permille| api::UsageWindow {
            label: label.to_owned(),
            used_permille,
            resets_at: Some((NOW + Duration::from_hours(1)).into()),
        };
        api::Agent {
            harness: Some(harness.harness().to_api().into()),
            telemetry: Some(api::AgentTelemetry {
                usage: Some(api::AgentUsage {
                    windows: vec![window("5h", five), window("7d", week)],
                    ..Default::default()
                }),
                ..Default::default()
            }),
            ..Default::default()
        }
    }

    #[test]
    fn both_windows_must_cover_the_minimum_and_each_running_build_reserves_disk() {
        let limits = QueueLimits::default();
        assert!(check_disk(None, limits, &[]).is_err());
        assert!(check_disk(Some(40 * GIB - 1), limits, &[]).is_err());
        assert!(check_disk(Some(40 * GIB), limits, &[]).is_ok());
        assert!(check_disk(Some(60 * GIB - 1), limits, &[AGY]).is_err());
        assert!(check_disk(Some(60 * GIB), limits, &[AGY]).is_ok());
        for (five, week) in [(0.09, 1.0), (1.0, 0.09), (0.0, 0.0)] {
            assert!(
                pick(
                    limits,
                    &[],
                    Some(&usage(five, week)),
                    &[agent(CLAUDE, 901, 10)],
                    None,
                    NOW
                )
                .is_err()
            );
        }
        assert_eq!(
            pick(limits, &[], Some(&usage(0.1, 0.9)), &[], None, NOW)
                .unwrap()
                .harness,
            AGY
        );
        assert_eq!(
            pick(limits, &[], None, &[agent(CLAUDE, 10, 900)], None, NOW)
                .unwrap()
                .harness,
            CLAUDE
        );
    }

    #[test]
    fn chooses_the_larger_minimum_without_spending_a_busy_harness_twice() {
        let limits = QueueLimits::default();
        let agents = [
            agent(CLAUDE, 100, 100),
            agent(CLAUDE, 100, 600),
            agent(AGY, 0, 0),
        ];
        let choose = |busy: &[FlowHarness], five| {
            pick(limits, busy, Some(&usage(five, 0.8)), &agents, None, NOW)
                .map(|choice| choice.harness)
        };
        assert_eq!(choose(&[], 0.5), Ok(AGY));
        assert_eq!(choose(&[], 0.3), Ok(CLAUDE));
        assert_eq!(choose(&[AGY], 0.5), Ok(CLAUDE));
        assert_eq!(choose(&[CLAUDE], 0.3), Ok(AGY));
        assert!(choose(&[CLAUDE, AGY], 0.5).is_err());
        assert!(pick(limits, &[], None, &[agent(AGY, 0, 0)], None, NOW).is_err());
    }

    #[test]
    fn the_first_reset_expires_the_choice_even_if_the_other_window_is_tighter() {
        let mut legacy = agent(CLAUDE, 10, 900);
        legacy.harness = None;
        let soon = NOW + Duration::from_secs(1);
        legacy
            .telemetry
            .as_mut()
            .unwrap()
            .usage
            .as_mut()
            .unwrap()
            .windows[0]
            .resets_at = Some(soon.into());
        let agents = [legacy];
        let limits = QueueLimits::default();
        let choice = pick(limits, &[], None, &agents, None, NOW).unwrap();
        assert_eq!(choice.harness, CLAUDE);
        assert_eq!(choice.expires, soon);
        assert!(pick(limits, &[], None, &agents, None, soon).is_err());
        let choice = pick(limits, &[], Some(&usage(0.8, 0.2)), &[], None, NOW).unwrap();
        assert_eq!(
            choice.expires,
            parse_rfc3339_utc("2026-12-18T11:34:12Z").unwrap()
        );
    }

    #[test]
    fn expired_missing_disabled_and_invalid_windows_are_not_budget() {
        let limits = QueueLimits::default();
        let agents = [agent(CLAUDE, 0, 0)];
        let expired = parse_rfc3339_utc("2026-12-18T11:34:12Z").unwrap();
        assert!(pick(limits, &[], Some(&usage(1.0, 1.0)), &agents, None, expired).is_err());
        for invalid in [b"no JSON".to_vec(), usage(1.1, 1.0), usage(1.0, -0.1)] {
            assert!(pick(limits, &[], Some(&invalid), &[], None, NOW).is_err());
        }
        let mut raw: Value = serde_json::from_slice(&usage(1.0, 1.0)).unwrap();
        let bucket = &mut raw["command"]["data"]["groups"][1]["buckets"][0];
        bucket["disabled"] = json!(true);
        assert!(gemini(&serde_json::to_vec(&raw).unwrap(), NOW).is_none());
        raw["command"]["data"]["groups"][1]["buckets"][0] = Value::Null;
        assert!(gemini(&serde_json::to_vec(&raw).unwrap(), NOW).is_none());
    }

    fn window(label: &str, used: u16, resets_at: SystemTime) -> UsageWindow {
        UsageWindow {
            label: TelemetryText::parse(label).unwrap(),
            used_permille: UsedPermille::try_new(used).unwrap(),
            resets_at: Some(resets_at),
        }
    }

    #[test]
    fn cached_claude_usage_enables_overnight_pick_without_live_agents() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join(CLAUDE_USAGE_FILE);
        let reset = NOW + Duration::from_hours(2);
        let live = AgentUsage::new(
            vec![window("5h", 200, reset), window("7d", 300, reset)],
            None,
        )
        .unwrap();
        ClaudeUsageCache::open_at(path.clone())
            .keep([&live])
            .unwrap();
        let loaded = AgentUsage::new(read_windows(&path).unwrap(), None).unwrap();
        let limits = QueueLimits::default();
        let choice = pick(limits, &[], None, &[], Some(&loaded), NOW).unwrap();
        assert_eq!(choice.harness, CLAUDE);
        assert_eq!(choice.expires, reset);
        let held = pick(limits, &[], None, &[], Some(&loaded), reset).unwrap_err();
        assert!(held.contains("Claude Code unknown"));
        assert!(held.contains("overnight harnesses: Gemini, Claude Code"));
    }

    #[test]
    fn an_idle_agent_s_older_reading_never_replaces_the_fresher_kept_one() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join(CLAUDE_USAGE_FILE);
        let reset = NOW + Duration::from_hours(2);
        let usage =
            |used, resets_at| AgentUsage::new(vec![window("5h", used, resets_at)], None).unwrap();
        let mut cache = ClaudeUsageCache::open_at(path.clone());
        cache.keep([&usage(950, reset)]).unwrap();
        cache.keep([&usage(200, reset)]).unwrap();
        assert_eq!(read_windows(&path).unwrap(), [window("5h", 950, reset)]);

        let mut reopened = ClaudeUsageCache::open_at(path.clone());
        reopened.keep([&usage(200, reset)]).unwrap();
        assert_eq!(read_windows(&path).unwrap(), [window("5h", 950, reset)]);

        let later = reset + Duration::from_hours(5);
        reopened.keep([&usage(10, later)]).unwrap();
        assert_eq!(read_windows(&path).unwrap(), [window("5h", 10, later)]);
    }

    #[test]
    fn an_unreadable_usage_cache_is_refused_and_then_replaced() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join(CLAUDE_USAGE_FILE);
        for invalid in [
            "no JSON",
            r#"{"windows":[{"label":"5h","used_permille":1001,"resets_at_unix_secs":1}]}"#,
            r#"{"windows":[{"label":"","used_permille":1,"resets_at_unix_secs":1}]}"#,
        ] {
            state::write_private_in_standard_dir(
                &path,
                invalid.as_bytes(),
                CLAUDE_USAGE_SPEC,
                WriteDurability::Durable,
            )
            .unwrap();
            assert!(read_windows(&path).is_err(), "{invalid}");
        }
        let reset = NOW + Duration::from_hours(2);
        let live = AgentUsage::new(vec![window("5h", 200, reset)], None).unwrap();
        ClaudeUsageCache::open_at(path.clone())
            .keep([&live])
            .unwrap();
        assert_eq!(read_windows(&path).unwrap(), [window("5h", 200, reset)]);
    }
}

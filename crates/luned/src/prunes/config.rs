use std::path::{Path, PathBuf};
use std::time::Duration;

use lune_protocol::said::Said;
use toml::Value;

use crate::config_file::{self, ConfigStamp, OwnerPolicy, read_config_file_with_stamp};
use crate::prune_config::{self, PruneConfig};

pub const INTERVAL_SECS_DEFAULT: u64 = 3600;
pub const INTERVAL_SECS_MIN: u64 = 60;
pub const INTERVAL_SECS_MAX: u64 = 7 * 24 * 60 * 60;

pub const IDLE_DAYS_DEFAULT: u64 = 7;
pub const IDLE_DAYS_MIN: u64 = 1;
pub const IDLE_DAYS_MAX: u64 = 365;

const SECS_PER_DAY: u64 = 24 * 60 * 60;

const _: () = assert!(INTERVAL_SECS_MIN > 0);
const _: () = assert!(INTERVAL_SECS_DEFAULT >= INTERVAL_SECS_MIN);
const _: () = assert!(INTERVAL_SECS_DEFAULT <= INTERVAL_SECS_MAX);
const _: () = assert!(IDLE_DAYS_MIN > 0);
const _: () = assert!(IDLE_DAYS_DEFAULT >= IDLE_DAYS_MIN);
const _: () = assert!(IDLE_DAYS_DEFAULT <= IDLE_DAYS_MAX);
const _: () = assert!(IDLE_DAYS_MAX.checked_mul(SECS_PER_DAY).is_some());

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct CleanupInterval(Duration);

impl CleanupInterval {
    pub const DEFAULT: Self = Self(Duration::from_secs(INTERVAL_SECS_DEFAULT));
    pub const POLL_MIN: Duration = Duration::from_secs(INTERVAL_SECS_MIN);

    pub fn from_secs(secs: u64) -> Result<Self, String> {
        if (INTERVAL_SECS_MIN..=INTERVAL_SECS_MAX).contains(&secs) {
            let interval = Self(Duration::from_secs(secs));
            assert!(interval.0 >= Duration::from_secs(INTERVAL_SECS_MIN));
            assert!(interval.0 <= Duration::from_secs(INTERVAL_SECS_MAX));
            Ok(interval)
        } else {
            Err(format!(
                "cleanup.interval_secs must be between {INTERVAL_SECS_MIN} and {INTERVAL_SECS_MAX}"
            ))
        }
    }

    #[must_use]
    pub const fn duration(self) -> Duration {
        self.0
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct IdleDays(u64);

impl IdleDays {
    pub const DEFAULT: Self = Self(IDLE_DAYS_DEFAULT);

    pub fn from_days(days: u64) -> Result<Self, String> {
        if (IDLE_DAYS_MIN..=IDLE_DAYS_MAX).contains(&days) {
            assert!(days >= IDLE_DAYS_MIN);
            assert!(days <= IDLE_DAYS_MAX);
            Ok(Self(days))
        } else {
            Err(format!(
                "cleanup.idle_days must be between {IDLE_DAYS_MIN} and {IDLE_DAYS_MAX}"
            ))
        }
    }

    #[must_use]
    pub const fn days(self) -> u64 {
        self.0
    }

    #[must_use]
    pub const fn duration(self) -> Duration {
        Duration::from_secs(self.0 * SECS_PER_DAY)
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum CleanupActions {
    PruneMerged,
    StripCaches { idle_days: IdleDays },
    Both { idle_days: IdleDays },
}

impl CleanupActions {
    #[must_use]
    pub const fn from_flags(
        prune_merged: bool,
        strip_caches: bool,
        idle_days: IdleDays,
    ) -> Option<Self> {
        match (prune_merged, strip_caches) {
            (true, true) => Some(Self::Both { idle_days }),
            (true, false) => Some(Self::PruneMerged),
            (false, true) => Some(Self::StripCaches { idle_days }),
            (false, false) => None,
        }
    }

    #[must_use]
    pub const fn prunes_merged(self) -> bool {
        matches!(self, Self::PruneMerged | Self::Both { .. })
    }

    #[must_use]
    pub const fn strip_caches_idle_days(self) -> Option<IdleDays> {
        match self {
            Self::StripCaches { idle_days } | Self::Both { idle_days } => Some(idle_days),
            Self::PruneMerged => None,
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct CleanupSettings {
    pub period: CleanupInterval,
    pub actions: CleanupActions,
}

impl Default for CleanupSettings {
    fn default() -> Self {
        Self {
            period: CleanupInterval::DEFAULT,
            actions: CleanupActions::Both {
                idle_days: IdleDays::DEFAULT,
            },
        }
    }
}

impl CleanupSettings {
    #[must_use]
    pub const fn prunes_merged(self) -> bool {
        self.actions.prunes_merged()
    }

    #[must_use]
    pub const fn strip_caches_idle_days(self) -> Option<IdleDays> {
        self.actions.strip_caches_idle_days()
    }
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub enum CleanupConfig {
    Enabled(CleanupSettings),
    #[default]
    Disabled,
    Invalid {
        warning: Said,
    },
}

impl CleanupConfig {
    fn invalid(warning: String) -> Self {
        let warning = Said::new(warning).expect("invalid cleanup config explains why");
        Self::Invalid { warning }
    }

    #[must_use]
    pub const fn enabled(&self) -> Option<CleanupSettings> {
        match self {
            Self::Enabled(settings) => Some(*settings),
            Self::Disabled | Self::Invalid { .. } => None,
        }
    }

    #[must_use]
    pub fn warning(&self) -> Option<&str> {
        match self {
            Self::Invalid { warning } => Some(warning.as_str()),
            Self::Enabled(_) | Self::Disabled => None,
        }
    }
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct LoadedCleanupConfig {
    pub cleanup: CleanupConfig,
    pub prune: PruneConfig,
    pub prune_warnings: Vec<String>,
}

#[derive(Debug)]
struct CachedCleanup {
    stamp: Option<ConfigStamp>,
    loaded: LoadedCleanupConfig,
}

#[derive(Debug)]
pub struct CleanupConfigCache {
    path: Option<PathBuf>,
    state: Option<CachedCleanup>,
}

#[derive(Debug)]
pub struct RefreshedCleanup<'a> {
    pub cleanup: &'a CleanupConfig,
    pub prune: &'a PruneConfig,
    pub warnings: Vec<&'a str>,
}

impl CleanupConfigCache {
    #[must_use]
    pub fn new(path: Option<PathBuf>) -> Self {
        Self { path, state: None }
    }

    pub fn refresh(&mut self) -> RefreshedCleanup<'_> {
        let current_stamp = self.path.as_deref().and_then(config_file::stamp_of);
        let is_fresh = self.state.as_ref().is_some_and(|cached| {
            cached.stamp == current_stamp
                && !(cached.stamp.is_none() && cached.loaded.cleanup.warning().is_some())
        });
        if is_fresh {
            let cached = self.state.as_ref().expect("fresh cache holds state");
            return RefreshedCleanup {
                cleanup: &cached.loaded.cleanup,
                prune: &cached.loaded.prune,
                warnings: Vec::new(),
            };
        }
        let (next, stamp) = load_stamped(self.path.as_deref());
        let previous_cleanup_warning = self
            .state
            .as_ref()
            .and_then(|cached| cached.loaded.cleanup.warning())
            .map(str::to_owned);
        let previous_prune_warnings = self
            .state
            .as_ref()
            .map(|cached| cached.loaded.prune_warnings.clone())
            .unwrap_or_default();
        let cleanup_warning_changed = next.cleanup.warning() != previous_cleanup_warning.as_deref();
        let prune_warnings_changed = next.prune_warnings != previous_prune_warnings;
        let cached = self.state.insert(CachedCleanup {
            stamp,
            loaded: next,
        });
        let mut warnings = Vec::new();
        if cleanup_warning_changed && let Some(warning) = cached.loaded.cleanup.warning() {
            warnings.push(warning);
        }
        if prune_warnings_changed && cached.loaded.cleanup.enabled().is_some() {
            warnings.extend(cached.loaded.prune_warnings.iter().map(String::as_str));
        }
        RefreshedCleanup {
            cleanup: &cached.loaded.cleanup,
            prune: &cached.loaded.prune,
            warnings,
        }
    }
}

#[must_use]
pub fn config_path() -> Option<PathBuf> {
    config_file::config_path()
}

#[must_use]
pub fn load_from(path: Option<&Path>) -> CleanupConfig {
    load_stamped(path).0.cleanup
}

fn load_stamped(path: Option<&Path>) -> (LoadedCleanupConfig, Option<ConfigStamp>) {
    let Some(path) = path else {
        return (LoadedCleanupConfig::default(), None);
    };
    match read_config_file_with_stamp(path, OwnerPolicy::CurrentUserOnly) {
        Ok(Some(read)) => (parse_loaded_toml(&read.content), Some(read.stamp)),
        Ok(None) => (LoadedCleanupConfig::default(), None),
        Err(failed) => (
            LoadedCleanupConfig {
                cleanup: CleanupConfig::invalid(failed.error.format_with_path(path)),
                prune: PruneConfig::empty(),
                prune_warnings: Vec::new(),
            },
            failed.stamp,
        ),
    }
}

#[must_use]
pub fn parse_config_toml(text: &str) -> CleanupConfig {
    parse_loaded_toml(text).cleanup
}

fn parse_loaded_toml(text: &str) -> LoadedCleanupConfig {
    let root: Value = match toml::from_str(text) {
        Ok(value) => value,
        Err(error) => {
            return LoadedCleanupConfig {
                cleanup: CleanupConfig::invalid(format!("invalid TOML: {error}")),
                prune: PruneConfig::empty(),
                prune_warnings: Vec::new(),
            };
        }
    };
    let cleanup = parse_cleanup_section(&root);
    let parsed_prune = prune_config::parse_from_table(&root);
    LoadedCleanupConfig {
        cleanup,
        prune: parsed_prune.prune.effective(),
        prune_warnings: parsed_prune.warnings,
    }
}

fn parse_cleanup_section(root: &Value) -> CleanupConfig {
    let Some(cleanup_val) = root.get("cleanup") else {
        return CleanupConfig::Disabled;
    };
    let Some(cleanup) = cleanup_val.as_table() else {
        return CleanupConfig::invalid("[cleanup] must be a table".to_owned());
    };

    let mut enabled = false;
    let mut period = CleanupInterval::DEFAULT;
    let mut idle_days = IdleDays::DEFAULT;
    let mut prune_merged = true;
    let mut strip_caches = true;

    for (key, value) in cleanup {
        match key.as_str() {
            "enabled" => {
                let Some(flag) = value.as_bool() else {
                    return CleanupConfig::invalid("cleanup.enabled must be a boolean".to_owned());
                };
                enabled = flag;
            }
            "interval_secs" => match parse_interval_secs(value) {
                Ok(parsed) => period = parsed,
                Err(why) => return CleanupConfig::invalid(why),
            },
            "idle_days" => match parse_idle_days(value) {
                Ok(parsed) => idle_days = parsed,
                Err(why) => return CleanupConfig::invalid(why),
            },
            "prune_merged" => {
                let Some(flag) = value.as_bool() else {
                    return CleanupConfig::invalid(
                        "cleanup.prune_merged must be a boolean".to_owned(),
                    );
                };
                prune_merged = flag;
            }
            "strip_caches" => {
                let Some(flag) = value.as_bool() else {
                    return CleanupConfig::invalid(
                        "cleanup.strip_caches must be a boolean".to_owned(),
                    );
                };
                strip_caches = flag;
            }
            other => {
                return CleanupConfig::invalid(format!("unknown setting cleanup.{other}"));
            }
        }
    }

    if !enabled {
        return CleanupConfig::Disabled;
    }
    match CleanupActions::from_flags(prune_merged, strip_caches, idle_days) {
        Some(actions) => CleanupConfig::Enabled(CleanupSettings { period, actions }),
        None => CleanupConfig::invalid(
            "cleanup.enabled is true, but both cleanup.prune_merged and cleanup.strip_caches are \
             false"
                .to_owned(),
        ),
    }
}

fn parse_interval_secs(value: &Value) -> Result<CleanupInterval, String> {
    let Some(raw) = value.as_integer() else {
        return Err("cleanup.interval_secs must be an integer".to_owned());
    };
    match u64::try_from(raw) {
        Ok(secs) => CleanupInterval::from_secs(secs),
        Err(_) => Err(format!(
            "cleanup.interval_secs must be between {INTERVAL_SECS_MIN} and {INTERVAL_SECS_MAX}"
        )),
    }
}

fn parse_idle_days(value: &Value) -> Result<IdleDays, String> {
    let Some(raw) = value.as_integer() else {
        return Err("cleanup.idle_days must be an integer".to_owned());
    };
    match u64::try_from(raw) {
        Ok(days) => IdleDays::from_days(days),
        Err(_) => Err(format!(
            "cleanup.idle_days must be between {IDLE_DAYS_MIN} and {IDLE_DAYS_MAX}"
        )),
    }
}

#[cfg(test)]
mod tests {
    use std::fs;
    use std::os::unix::fs::PermissionsExt as _;

    use super::*;

    #[test]
    fn defaults_to_disabled_when_missing_or_empty() {
        assert_eq!(parse_config_toml(""), CleanupConfig::Disabled);
        assert_eq!(parse_config_toml("[cleanup]\n"), CleanupConfig::Disabled);
        assert_eq!(
            parse_config_toml("[cleanup]\nenabled = false\n"),
            CleanupConfig::Disabled
        );
        assert_eq!(
            parse_config_toml(
                "[cleanup]\nenabled = false\nprune_merged = false\nstrip_caches = false\n"
            ),
            CleanupConfig::Disabled
        );
        assert_eq!(load_from(None), CleanupConfig::Disabled);
    }

    #[test]
    fn parses_enabled_with_defaults_and_overrides() {
        let defaults = parse_config_toml("[cleanup]\nenabled = true\n");
        assert_eq!(
            defaults,
            CleanupConfig::Enabled(CleanupSettings {
                period: CleanupInterval::from_secs(3600).unwrap(),
                actions: CleanupActions::Both {
                    idle_days: IdleDays::from_days(7).unwrap(),
                },
            })
        );
        assert_eq!(defaults.warning(), None);

        let strip_only = parse_config_toml(
            "[cleanup]\nenabled = true\ninterval_secs = 120\nidle_days = 14\n\
             prune_merged = false\nstrip_caches = true\n",
        );
        assert_eq!(
            strip_only,
            CleanupConfig::Enabled(CleanupSettings {
                period: CleanupInterval::from_secs(120).unwrap(),
                actions: CleanupActions::StripCaches {
                    idle_days: IdleDays::from_days(14).unwrap(),
                },
            })
        );
        assert_eq!(strip_only.warning(), None);
        assert!(!strip_only.enabled().unwrap().prunes_merged());
        assert_eq!(
            strip_only
                .enabled()
                .unwrap()
                .strip_caches_idle_days()
                .unwrap()
                .duration(),
            Duration::from_hours(14 * 24)
        );

        let prune_only = parse_config_toml(
            "[cleanup]\nenabled = true\nprune_merged = true\nstrip_caches = false\n",
        );
        assert_eq!(
            prune_only,
            CleanupConfig::Enabled(CleanupSettings {
                period: CleanupInterval::DEFAULT,
                actions: CleanupActions::PruneMerged,
            })
        );
        assert!(prune_only.enabled().unwrap().prunes_merged());
        assert_eq!(prune_only.enabled().unwrap().strip_caches_idle_days(), None);
    }

    #[test]
    fn invalid_cleanup_config_fails_safe_to_invalid_with_warning() {
        for bad in [
            "[cleanup\nenabled = true",
            "cleanup = true",
            "[cleanup]\nenabled = \"yes\"\n",
            "[cleanup]\nenabled = true\ninterval_secs = 0\n",
            "[cleanup]\nenabled = true\ninterval_secs = 59\n",
            "[cleanup]\nenabled = true\ninterval_secs = -5\n",
            "[cleanup]\nenabled = true\ninterval_secs = 9999999\n",
            "[cleanup]\nenabled = true\ninterval_secs = \"3600\"\n",
            "[cleanup]\nenabled = true\nidle_days = 0\n",
            "[cleanup]\nenabled = true\nidle_days = -1\n",
            "[cleanup]\nenabled = true\nidle_days = 366\n",
            "[cleanup]\nenabled = true\nidle_days = \"7\"\n",
            "[cleanup]\nenabled = true\nprune_merged = \"yes\"\n",
            "[cleanup]\nenabled = true\nstrip_caches = 1\n",
            "[cleanup]\nenabled = true\nprune_merged = false\nstrip_caches = false\n",
            "[cleanup]\nenabled = false\ninterval_secs = 0\n",
            "[cleanup]\nunknown = 1\n",
        ] {
            let cfg = parse_config_toml(bad);
            assert!(matches!(cfg, CleanupConfig::Invalid { .. }), "{bad}");
            assert!(cfg.enabled().is_none(), "{bad}");
            assert!(cfg.warning().is_some(), "{bad}");
        }
    }

    #[test]
    fn group_writable_config_fails_safe_to_invalid() {
        let dir = tempfile::tempdir().unwrap();
        let file = dir.path().join("config.toml");
        fs::write(&file, "[cleanup]\nenabled = true\ninterval_secs = 300\n").unwrap();
        fs::set_permissions(&file, fs::Permissions::from_mode(0o664)).unwrap();
        let cfg = load_from(Some(file.as_path()));
        assert!(matches!(cfg, CleanupConfig::Invalid { .. }));
        assert!(cfg.warning().is_some());

        fs::set_permissions(&file, fs::Permissions::from_mode(0o600)).unwrap();
        let cfg = load_from(Some(file.as_path()));
        assert_eq!(
            cfg,
            CleanupConfig::Enabled(CleanupSettings {
                period: CleanupInterval::from_secs(300).unwrap(),
                actions: CleanupActions::Both {
                    idle_days: IdleDays::DEFAULT,
                },
            })
        );
        assert_eq!(cfg.warning(), None);
    }

    #[test]
    fn config_cache_reloads_on_stamp_change_and_dedupes_cleanup_and_prune_warnings() {
        let dir = tempfile::tempdir().unwrap();
        let file = dir.path().join("config.toml");
        let mut cache = CleanupConfigCache::new(Some(file.clone()));

        let refreshed = cache.refresh();
        assert_eq!(*refreshed.cleanup, CleanupConfig::Disabled);
        assert_eq!(refreshed.warnings, [] as [&str; 0]);

        fs::write(
            &file,
            "[cleanup]\nenabled = true\ninterval_secs = 600\n\n[prune]\nunknown = true\n",
        )
        .unwrap();
        fs::set_permissions(&file, fs::Permissions::from_mode(0o600)).unwrap();
        let refreshed = cache.refresh();
        assert_eq!(
            refreshed.cleanup.enabled().unwrap().period,
            CleanupInterval::from_secs(600).unwrap()
        );
        assert_eq!(*refreshed.prune, PruneConfig::empty());
        assert_eq!(refreshed.warnings.len(), 1);

        let refreshed = cache.refresh();
        assert_eq!(refreshed.warnings, [] as [&str; 0]);

        fs::write(&file, "[cleanup]\nunknown = true\n").unwrap();
        fs::set_permissions(&file, fs::Permissions::from_mode(0o600)).unwrap();
        let refreshed = cache.refresh();
        assert!(matches!(refreshed.cleanup, CleanupConfig::Invalid { .. }));
        assert_eq!(refreshed.warnings.len(), 1);

        let refreshed = cache.refresh();
        assert!(matches!(refreshed.cleanup, CleanupConfig::Invalid { .. }));
        assert_eq!(refreshed.warnings, [] as [&str; 0]);
    }
}

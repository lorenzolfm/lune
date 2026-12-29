use std::path::{Path, PathBuf};
use std::time::Duration;

use lune_protocol::said::Said;
use toml::Value;

use crate::config_file::{self, ConfigStamp, OwnerPolicy, read_config_file};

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

    pub fn from_secs(secs: u64) -> Result<Self, String> {
        if (INTERVAL_SECS_MIN..=INTERVAL_SECS_MAX).contains(&secs) {
            Ok(Self(Duration::from_secs(secs)))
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
pub struct CleanupSettings {
    pub interval: CleanupInterval,
    pub idle_days: IdleDays,
    pub prune_merged: bool,
    pub strip_caches: bool,
}

impl Default for CleanupSettings {
    fn default() -> Self {
        Self {
            interval: CleanupInterval::DEFAULT,
            idle_days: IdleDays::DEFAULT,
            prune_merged: true,
            strip_caches: true,
        }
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

#[derive(Debug)]
pub struct CleanupConfigCache {
    path: Option<PathBuf>,
    loaded: bool,
    stamp: Option<ConfigStamp>,
    config: CleanupConfig,
}

impl CleanupConfigCache {
    #[must_use]
    pub fn new(path: Option<PathBuf>) -> Self {
        Self {
            path,
            loaded: false,
            stamp: None,
            config: CleanupConfig::Disabled,
        }
    }

    #[must_use]
    pub fn path(&self) -> Option<&Path> {
        self.path.as_deref()
    }

    pub fn refresh(&mut self) -> (&CleanupConfig, Option<&str>) {
        let current_stamp = self.path.as_deref().and_then(config_file::stamp_of);
        if self.loaded && current_stamp == self.stamp {
            return (&self.config, None);
        }
        let next = load_from(self.path.as_deref());
        let new_warning = next.warning() != self.config.warning();
        self.config = next;
        self.stamp = current_stamp;
        self.loaded = true;
        let warning = if new_warning {
            self.config.warning()
        } else {
            None
        };
        (&self.config, warning)
    }
}

#[must_use]
pub fn config_path() -> Option<PathBuf> {
    config_file::config_path()
}

#[must_use]
pub fn load() -> CleanupConfig {
    load_from(config_path().as_deref())
}

#[must_use]
pub fn load_from(path: Option<&Path>) -> CleanupConfig {
    let Some(path) = path else {
        return CleanupConfig::Disabled;
    };
    let text = match read_config_file(path, OwnerPolicy::CurrentUserOrRoot) {
        Ok(Some(text)) => text,
        Ok(None) => return CleanupConfig::Disabled,
        Err(error) => return CleanupConfig::invalid(error.format_with_path(path)),
    };
    parse_config_toml(&text)
}

#[must_use]
pub fn parse_config_toml(text: &str) -> CleanupConfig {
    let root = match text.parse::<toml::Table>() {
        Ok(table) => table,
        Err(error) => return CleanupConfig::invalid(format!("invalid TOML: {error}")),
    };
    let Some(cleanup_val) = root.get("cleanup") else {
        return CleanupConfig::Disabled;
    };
    let Some(cleanup) = cleanup_val.as_table() else {
        return CleanupConfig::invalid("[cleanup] must be a table".to_owned());
    };

    let mut enabled = false;
    let mut settings = CleanupSettings::default();

    for (key, value) in cleanup {
        match key.as_str() {
            "enabled" => {
                let Some(flag) = value.as_bool() else {
                    return CleanupConfig::invalid("cleanup.enabled must be a boolean".to_owned());
                };
                enabled = flag;
            }
            "interval_secs" => match parse_interval_secs(value) {
                Ok(parsed) => settings.interval = parsed,
                Err(why) => return CleanupConfig::invalid(why),
            },
            "idle_days" => match parse_idle_days(value) {
                Ok(parsed) => settings.idle_days = parsed,
                Err(why) => return CleanupConfig::invalid(why),
            },
            "prune_merged" => {
                let Some(flag) = value.as_bool() else {
                    return CleanupConfig::invalid(
                        "cleanup.prune_merged must be a boolean".to_owned(),
                    );
                };
                settings.prune_merged = flag;
            }
            "strip_caches" => {
                let Some(flag) = value.as_bool() else {
                    return CleanupConfig::invalid(
                        "cleanup.strip_caches must be a boolean".to_owned(),
                    );
                };
                settings.strip_caches = flag;
            }
            other => {
                return CleanupConfig::invalid(format!("unknown setting cleanup.{other}"));
            }
        }
    }

    if enabled {
        CleanupConfig::Enabled(settings)
    } else {
        CleanupConfig::Disabled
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
        assert_eq!(load_from(None), CleanupConfig::Disabled);
    }

    #[test]
    fn parses_enabled_with_defaults_and_overrides() {
        let defaults = parse_config_toml("[cleanup]\nenabled = true\n");
        assert_eq!(
            defaults,
            CleanupConfig::Enabled(CleanupSettings {
                interval: CleanupInterval::from_secs(3600).unwrap(),
                idle_days: IdleDays::from_days(7).unwrap(),
                prune_merged: true,
                strip_caches: true,
            })
        );
        assert_eq!(defaults.warning(), None);

        let custom = parse_config_toml(
            "[cleanup]\nenabled = true\ninterval_secs = 120\nidle_days = 14\n\
             prune_merged = false\nstrip_caches = true\n",
        );
        assert_eq!(
            custom,
            CleanupConfig::Enabled(CleanupSettings {
                interval: CleanupInterval::from_secs(120).unwrap(),
                idle_days: IdleDays::from_days(14).unwrap(),
                prune_merged: false,
                strip_caches: true,
            })
        );
        assert_eq!(custom.warning(), None);
        assert_eq!(
            custom.enabled().unwrap().idle_days.duration(),
            Duration::from_hours(14 * 24)
        );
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
                interval: CleanupInterval::from_secs(300).unwrap(),
                idle_days: IdleDays::DEFAULT,
                prune_merged: true,
                strip_caches: true,
            })
        );
        assert_eq!(cfg.warning(), None);
    }

    #[test]
    fn config_cache_reloads_on_stamp_change_and_dedupes_warnings() {
        let dir = tempfile::tempdir().unwrap();
        let file = dir.path().join("config.toml");
        let mut cache = CleanupConfigCache::new(Some(file.clone()));

        let (cfg, warn) = cache.refresh();
        assert_eq!(*cfg, CleanupConfig::Disabled);
        assert_eq!(warn, None);

        fs::write(&file, "[cleanup]\nenabled = true\ninterval_secs = 600\n").unwrap();
        fs::set_permissions(&file, fs::Permissions::from_mode(0o600)).unwrap();
        let (cfg, warn) = cache.refresh();
        assert_eq!(
            cfg.enabled().unwrap().interval,
            CleanupInterval::from_secs(600).unwrap()
        );
        assert_eq!(warn, None);

        fs::write(&file, "[cleanup]\nunknown = true\n").unwrap();
        fs::set_permissions(&file, fs::Permissions::from_mode(0o600)).unwrap();
        let (cfg, warn) = cache.refresh();
        assert!(matches!(cfg, CleanupConfig::Invalid { .. }));
        assert!(warn.is_some());

        let (cfg, warn) = cache.refresh();
        assert!(matches!(cfg, CleanupConfig::Invalid { .. }));
        assert_eq!(warn, None);
    }
}

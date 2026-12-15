use std::env;
use std::fs::File;
use std::io::{ErrorKind, Read as _};
use std::os::unix::fs::MetadataExt as _;
use std::path::{Path, PathBuf};
use std::time::Duration;

use lune_protocol::said::Said;
use toml::Value;

const CONFIG_BYTES_MAX: usize = 1024 * 1024;

pub const AFTER_SECS_DEFAULT: u64 = 30 * 60;

pub const AFTER_SECS_MIN: u64 = 1;

pub const AFTER_SECS_MAX: u64 = 7 * 24 * 60 * 60;

const _: () = assert!(CONFIG_BYTES_MAX > 0);
const _: () = assert!(AFTER_SECS_MIN > 0);
const _: () = assert!(AFTER_SECS_DEFAULT >= AFTER_SECS_MIN);
const _: () = assert!(AFTER_SECS_DEFAULT <= AFTER_SECS_MAX);

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct SleepAfter(Duration);

impl SleepAfter {
    pub const DEFAULT: Self = Self(Duration::from_secs(AFTER_SECS_DEFAULT));

    pub fn from_secs(secs: u64) -> Result<Self, String> {
        if (AFTER_SECS_MIN..=AFTER_SECS_MAX).contains(&secs) {
            Ok(Self(Duration::from_secs(secs)))
        } else {
            Err(format!(
                "sleep.after_secs must be between {AFTER_SECS_MIN} and {AFTER_SECS_MAX}"
            ))
        }
    }

    #[must_use]
    pub const fn duration(self) -> Duration {
        self.0
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum SleepConfig {
    Enabled { after: SleepAfter },
    Disabled,
    Invalid { warning: Said },
}

impl Default for SleepConfig {
    fn default() -> Self {
        Self::Enabled {
            after: SleepAfter::DEFAULT,
        }
    }
}

impl SleepConfig {
    fn invalid(warning: String) -> Self {
        let warning = Said::new(warning).expect("invalid sleep config explains why");
        Self::Invalid { warning }
    }

    #[must_use]
    pub const fn enabled_after(&self) -> Option<SleepAfter> {
        match self {
            Self::Enabled { after } => Some(*after),
            Self::Disabled | Self::Invalid { .. } => None,
        }
    }

    #[must_use]
    pub fn warning(&self) -> Option<&str> {
        match self {
            Self::Invalid { warning } => Some(warning.as_str()),
            Self::Enabled { .. } | Self::Disabled => None,
        }
    }
}

#[must_use]
pub fn config_path() -> Option<PathBuf> {
    let abs = |name: &str| {
        env::var_os(name)
            .map(PathBuf::from)
            .filter(|path| path.is_absolute())
    };
    let dir = abs("XDG_CONFIG_HOME").or_else(|| abs("HOME").map(|home| home.join(".config")))?;
    Some(dir.join("lune").join("config.toml"))
}

#[must_use]
pub fn load() -> SleepConfig {
    load_from(config_path())
}

#[must_use]
pub fn load_from(path: Option<PathBuf>) -> SleepConfig {
    let Some(path) = path else {
        return SleepConfig::default();
    };
    let text = match read_config_file(&path) {
        Ok(Some(text)) => text,
        Ok(None) => return SleepConfig::default(),
        Err(error) => return SleepConfig::invalid(error),
    };
    parse_config_toml(&text)
}

#[must_use]
pub fn parse_config_toml(text: &str) -> SleepConfig {
    let root = match text.parse::<toml::Table>() {
        Ok(table) => table,
        Err(error) => return SleepConfig::invalid(format!("invalid TOML: {error}")),
    };
    let Some(sleep_val) = root.get("sleep") else {
        return SleepConfig::default();
    };
    let Some(sleep) = sleep_val.as_table() else {
        return SleepConfig::invalid("[sleep] must be a table".to_owned());
    };

    let mut enabled = true;
    let mut after = SleepAfter::DEFAULT;

    for (key, value) in sleep {
        match key.as_str() {
            "enabled" => {
                let Some(flag) = value.as_bool() else {
                    return SleepConfig::invalid("sleep.enabled must be a boolean".to_owned());
                };
                enabled = flag;
            }
            "after_secs" => match parse_after_secs(value) {
                Ok(parsed) => after = parsed,
                Err(why) => return SleepConfig::invalid(why),
            },
            other => {
                return SleepConfig::invalid(format!("unknown setting sleep.{other}"));
            }
        }
    }

    if enabled {
        SleepConfig::Enabled { after }
    } else {
        SleepConfig::Disabled
    }
}

fn parse_after_secs(value: &Value) -> Result<SleepAfter, String> {
    let Some(raw) = value.as_integer() else {
        return Err("sleep.after_secs must be an integer".to_owned());
    };
    match u64::try_from(raw) {
        Ok(secs) => SleepAfter::from_secs(secs),
        Err(_) => Err(format!(
            "sleep.after_secs must be between {AFTER_SECS_MIN} and {AFTER_SECS_MAX}"
        )),
    }
}

pub(crate) fn read_config_file(path: &Path) -> Result<Option<String>, String> {
    let file = match File::open(path) {
        Ok(file) => file,
        Err(error) if error.kind() == ErrorKind::NotFound => return Ok(None),
        Err(error) => return Err(format!("{}: {error}", path.display())),
    };
    let meta = file
        .metadata()
        .map_err(|error| format!("{}: {error}", path.display()))?;
    if !meta.is_file() {
        return Err(format!("{} is not a regular file", path.display()));
    }
    let uid = rustix::process::getuid().as_raw();
    let owner = meta.uid();
    if owner != uid && owner != 0 {
        return Err(format!(
            "{} is owned by another user (uid {owner})",
            path.display()
        ));
    }
    if meta.mode() & 0o022 != 0 {
        return Err(format!("{} is writable by group or others", path.display()));
    }
    let limit = u64::try_from(CONFIG_BYTES_MAX).expect("config byte limit fits u64");
    let mut bytes = Vec::new();
    file.take(limit + 1)
        .read_to_end(&mut bytes)
        .map_err(|error| format!("{}: {error}", path.display()))?;
    if bytes.len() > CONFIG_BYTES_MAX {
        return Err(format!(
            "{} exceeds {CONFIG_BYTES_MAX} bytes",
            path.display()
        ));
    }
    assert!(bytes.len() <= CONFIG_BYTES_MAX);
    String::from_utf8(bytes)
        .map(Some)
        .map_err(|_| format!("{} is not valid UTF-8", path.display()))
}

#[cfg(test)]
mod tests {
    use std::fs;
    use std::os::unix::fs::PermissionsExt as _;

    use super::*;

    #[test]
    fn defaults_to_enabled_and_thirty_minutes() {
        let cfg = parse_config_toml("");
        assert_eq!(
            cfg,
            SleepConfig::Enabled {
                after: SleepAfter::from_secs(30 * 60).unwrap(),
            }
        );
        assert_eq!(cfg.warning(), None);
    }

    #[test]
    fn parses_enabled_and_after_secs_overrides() {
        let cfg = parse_config_toml("[sleep]\nenabled = true\nafter_secs = 90\n");
        assert_eq!(
            cfg,
            SleepConfig::Enabled {
                after: SleepAfter::from_secs(90).unwrap(),
            }
        );
        assert_eq!(cfg.warning(), None);

        let off = parse_config_toml("[sleep]\nenabled = false\n");
        assert_eq!(off, SleepConfig::Disabled);
        assert_eq!(off.warning(), None);
    }

    #[test]
    fn invalid_sleep_config_fails_safe_to_invalid_with_warning() {
        for bad in [
            "[sleep\nenabled = true",
            "sleep = true",
            "[sleep]\nenabled = \"yes\"\n",
            "[sleep]\nafter_secs = 0\n",
            "[sleep]\nafter_secs = -5\n",
            "[sleep]\nafter_secs = 9999999\n",
            "[sleep]\nunknown = 1\n",
        ] {
            let cfg = parse_config_toml(bad);
            assert!(matches!(cfg, SleepConfig::Invalid { .. }), "{bad}");
            assert!(cfg.enabled_after().is_none(), "{bad}");
            assert!(cfg.warning().is_some(), "{bad}");
        }
    }

    #[test]
    fn group_writable_config_fails_safe_to_invalid() {
        let dir = tempfile::tempdir().unwrap();
        let file = dir.path().join("config.toml");
        fs::write(&file, "[sleep]\nafter_secs = 10\n").unwrap();
        fs::set_permissions(&file, fs::Permissions::from_mode(0o664)).unwrap();
        let cfg = load_from(Some(file.clone()));
        assert!(matches!(cfg, SleepConfig::Invalid { .. }));
        assert!(cfg.warning().is_some());

        fs::set_permissions(&file, fs::Permissions::from_mode(0o600)).unwrap();
        let cfg = load_from(Some(file));
        assert_eq!(
            cfg,
            SleepConfig::Enabled {
                after: SleepAfter::from_secs(10).unwrap(),
            }
        );
        assert_eq!(cfg.warning(), None);
    }
}

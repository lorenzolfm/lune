use std::env;
use std::fs::File;
use std::io::{ErrorKind, Read as _};
use std::os::unix::fs::MetadataExt as _;
use std::path::{Path, PathBuf};
use std::time::Duration;

use toml::Value;

const CONFIG_BYTES_MAX: usize = 1024 * 1024;

pub const AFTER_SECS_DEFAULT: u64 = 30 * 60;

pub const AFTER_SECS_MIN: u64 = 1;

pub const AFTER_SECS_MAX: u64 = 7 * 24 * 60 * 60;

const _: () = assert!(CONFIG_BYTES_MAX > 0);
const _: () = assert!(AFTER_SECS_MIN > 0);
const _: () = assert!(AFTER_SECS_DEFAULT >= AFTER_SECS_MIN);
const _: () = assert!(AFTER_SECS_DEFAULT <= AFTER_SECS_MAX);

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SleepConfig {
    pub enabled: bool,
    pub after: Duration,
    pub warnings: Vec<String>,
}

impl Default for SleepConfig {
    fn default() -> Self {
        Self {
            enabled: true,
            after: Duration::from_secs(AFTER_SECS_DEFAULT),
            warnings: Vec::new(),
        }
    }
}

impl SleepConfig {
    fn disabled(warning: String) -> Self {
        assert_ne!(warning, "");
        Self {
            enabled: false,
            after: Duration::from_secs(AFTER_SECS_DEFAULT),
            warnings: vec![warning],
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
        Err(error) => return SleepConfig::disabled(error),
    };
    parse_config_toml(&text)
}

#[must_use]
pub fn parse_config_toml(text: &str) -> SleepConfig {
    let root = match text.parse::<toml::Table>() {
        Ok(table) => table,
        Err(error) => return SleepConfig::disabled(format!("invalid TOML: {error}")),
    };
    let Some(sleep_val) = root.get("sleep") else {
        return SleepConfig::default();
    };
    let Some(sleep) = sleep_val.as_table() else {
        return SleepConfig::disabled("[sleep] must be a table".to_owned());
    };

    let mut enabled = true;
    let mut after_secs = AFTER_SECS_DEFAULT;

    for (key, value) in sleep {
        match key.as_str() {
            "enabled" => {
                let Some(flag) = value.as_bool() else {
                    return SleepConfig::disabled("sleep.enabled must be a boolean".to_owned());
                };
                enabled = flag;
            }
            "after_secs" => match parse_after_secs(value) {
                Ok(secs) => after_secs = secs,
                Err(why) => return SleepConfig::disabled(why),
            },
            other => {
                return SleepConfig::disabled(format!("unknown setting sleep.{other}"));
            }
        }
    }

    assert!(after_secs >= AFTER_SECS_MIN);
    assert!(after_secs <= AFTER_SECS_MAX);
    SleepConfig {
        enabled,
        after: Duration::from_secs(after_secs),
        warnings: Vec::new(),
    }
}

fn parse_after_secs(value: &Value) -> Result<u64, String> {
    let Some(raw) = value.as_integer() else {
        return Err("sleep.after_secs must be an integer".to_owned());
    };
    if let Ok(secs) = u64::try_from(raw)
        && (AFTER_SECS_MIN..=AFTER_SECS_MAX).contains(&secs)
    {
        assert!(secs >= AFTER_SECS_MIN);
        assert!(secs <= AFTER_SECS_MAX);
        return Ok(secs);
    }
    Err(format!(
        "sleep.after_secs must be between {AFTER_SECS_MIN} and {AFTER_SECS_MAX}"
    ))
}

fn read_config_file(path: &Path) -> Result<Option<String>, String> {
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
        assert!(cfg.enabled);
        assert_eq!(cfg.after, Duration::from_mins(30));
        assert_eq!(cfg.warnings, Vec::<String>::new());
    }

    #[test]
    fn parses_enabled_and_after_secs_overrides() {
        let cfg = parse_config_toml("[sleep]\nenabled = true\nafter_secs = 90\n");
        assert!(cfg.enabled);
        assert_eq!(cfg.after, Duration::from_secs(90));
        assert_eq!(cfg.warnings, Vec::<String>::new());

        let off = parse_config_toml("[sleep]\nenabled = false\n");
        assert!(!off.enabled);
        assert_eq!(off.after, Duration::from_secs(AFTER_SECS_DEFAULT));
        assert_eq!(off.warnings, Vec::<String>::new());
    }

    #[test]
    fn invalid_sleep_config_fails_safe_to_disabled_with_warning() {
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
            assert!(!cfg.enabled, "{bad}");
            assert_eq!(cfg.warnings.len(), 1, "{bad}");
        }
    }

    #[test]
    fn group_writable_config_fails_safe_to_disabled() {
        let dir = tempfile::tempdir().unwrap();
        let file = dir.path().join("config.toml");
        fs::write(&file, "[sleep]\nafter_secs = 10\n").unwrap();
        fs::set_permissions(&file, fs::Permissions::from_mode(0o664)).unwrap();
        let cfg = load_from(Some(file.clone()));
        assert!(!cfg.enabled);
        assert_eq!(cfg.warnings.len(), 1);

        fs::set_permissions(&file, fs::Permissions::from_mode(0o600)).unwrap();
        let cfg = load_from(Some(file));
        assert!(cfg.enabled);
        assert_eq!(cfg.after, Duration::from_secs(10));
        assert_eq!(cfg.warnings, Vec::<String>::new());
    }
}

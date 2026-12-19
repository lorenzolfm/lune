use std::collections::BTreeMap;
use std::fs::File;
use std::io::{ErrorKind, Read as _};
use std::os::unix::fs::MetadataExt as _;
use std::path::Path;
use std::time::SystemTime;

use lune_domain::agent::{Effort, Harness, LaunchOptions, PermissionMode, validate_model};
use serde::Deserialize;
use toml::Value;

use crate::flows::config::config_path;

pub const CONFIG_BYTES_MAX: usize = 1024 * 1024;

const DEFAULTS_ENTRIES_MAX: usize = 32;

const CONFIG_WARNINGS_MAX: usize = 64;

const _: () = assert!(CONFIG_BYTES_MAX > 0);
const _: () = assert!(DEFAULTS_ENTRIES_MAX >= Harness::ALL.len());
const _: () = assert!(CONFIG_WARNINGS_MAX > 0);

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct AgentDefaults {
    defaults: BTreeMap<u8, LaunchOptions>,
    pub warnings: Vec<String>,
}

impl AgentDefaults {
    #[must_use]
    pub fn for_harness(&self, harness: Harness) -> LaunchOptions {
        self.defaults
            .get(&(harness as u8))
            .cloned()
            .unwrap_or_default()
    }

    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.defaults.is_empty()
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum FileStamp {
    Missing,
    Present {
        dev: u64,
        ino: u64,
        len: u64,
        modified: Option<SystemTime>,
        ctime: i64,
        ctime_nsec: i64,
    },
}

fn stamp_of(path: &Path) -> Option<FileStamp> {
    match std::fs::metadata(path) {
        Ok(meta) => Some(FileStamp::Present {
            dev: meta.dev(),
            ino: meta.ino(),
            len: meta.len(),
            modified: meta.modified().ok(),
            ctime: meta.ctime(),
            ctime_nsec: meta.ctime_nsec(),
        }),
        Err(error) if error.kind() == ErrorKind::NotFound => Some(FileStamp::Missing),
        Err(_) => None,
    }
}

#[derive(Default)]
pub struct CachedAgentDefaults {
    stamp: Option<FileStamp>,
    loaded: AgentDefaults,
}

impl CachedAgentDefaults {
    pub fn current(&mut self) -> &AgentDefaults {
        let Some(path) = config_path() else {
            self.stamp = None;
            self.loaded = AgentDefaults::default();
            return &self.loaded;
        };
        let stamp = stamp_of(&path);
        if stamp.is_some() && stamp == self.stamp {
            return &self.loaded;
        }
        self.loaded = load_from(&path);
        self.stamp = stamp;
        &self.loaded
    }
}

#[must_use]
pub fn load() -> AgentDefaults {
    let Some(path) = config_path() else {
        return AgentDefaults::default();
    };
    load_from(&path)
}

#[must_use]
pub fn load_from(path: &Path) -> AgentDefaults {
    let content = match read_config_file(path) {
        Ok(Some(content)) => content,
        Ok(None) => return AgentDefaults::default(),
        Err(why) => {
            let mut empty = AgentDefaults::default();
            push_warning(&mut empty.warnings, format!("{}: {why}", path.display()));
            return empty;
        }
    };
    parse_agent_defaults_toml(&content)
}

#[must_use]
pub fn parse_agent_defaults_toml(content: &str) -> AgentDefaults {
    let mut loaded = AgentDefaults::default();
    let table: Value = match toml::from_str(content) {
        Ok(value) => value,
        Err(error) => {
            push_warning(
                &mut loaded.warnings,
                format!("config.toml did not parse: {error}"),
            );
            return loaded;
        }
    };
    let Some(agents) = table.get("agents") else {
        return loaded;
    };
    let Some(agents_table) = agents.as_table() else {
        return loaded;
    };
    let Some(defaults) = agents_table.get("defaults") else {
        return loaded;
    };
    let Some(defaults_table) = defaults.as_table() else {
        push_warning(
            &mut loaded.warnings,
            "[agents.defaults] must be a table keyed by harness".to_owned(),
        );
        return loaded;
    };
    for (seen, (key, value)) in defaults_table.iter().enumerate() {
        if seen >= DEFAULTS_ENTRIES_MAX {
            push_warning(
                &mut loaded.warnings,
                format!(
                    "[agents.defaults] has more than {DEFAULTS_ENTRIES_MAX} entries; remaining entries skipped"
                ),
            );
            break;
        }
        let Some(harness) = Harness::from_config_key(key) else {
            push_warning(
                &mut loaded.warnings,
                format!(
                    "agents.defaults.{key}: unknown harness {key:?}; expected claude, pi, agy, or codex"
                ),
            );
            continue;
        };
        match parse_harness_defaults(harness, value) {
            Ok(options) => {
                loaded.defaults.insert(harness as u8, options);
            }
            Err(why) => {
                push_warning(
                    &mut loaded.warnings,
                    format!("agents.defaults.{key}: {why}"),
                );
            }
        }
    }
    assert!(loaded.defaults.len() <= Harness::ALL.len());
    assert!(loaded.warnings.len() <= CONFIG_WARNINGS_MAX);
    loaded
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct RawLaunchDefaults {
    #[serde(default)]
    model: Option<String>,
    #[serde(default)]
    effort: Option<Effort>,
    #[serde(default)]
    permission_mode: Option<PermissionMode>,
}

fn parse_harness_defaults(harness: Harness, value: &Value) -> Result<LaunchOptions, String> {
    let raw: RawLaunchDefaults = value
        .clone()
        .try_into()
        .map_err(|error: toml::de::Error| error.to_string())?;
    let model = raw.model.as_deref().map(validate_model).transpose()?;
    let options = LaunchOptions {
        model,
        effort: raw.effort,
        permission_mode: raw.permission_mode,
    };
    options.validate(harness)?;
    Ok(options)
}

fn read_config_file(path: &Path) -> Result<Option<String>, String> {
    let file = match File::open(path) {
        Ok(file) => file,
        Err(error) if error.kind() == ErrorKind::NotFound => return Ok(None),
        Err(error) => return Err(format!("could not open: {error}")),
    };
    let mut bytes = Vec::new();
    let limit = (CONFIG_BYTES_MAX + 1) as u64;
    file.take(limit)
        .read_to_end(&mut bytes)
        .map_err(|error| format!("could not read: {error}"))?;
    if bytes.len() > CONFIG_BYTES_MAX {
        return Err(format!("config.toml exceeds {CONFIG_BYTES_MAX} bytes"));
    }
    String::from_utf8(bytes)
        .map(Some)
        .map_err(|error| format!("config.toml is not valid UTF-8: {error}"))
}

fn push_warning(warnings: &mut Vec<String>, warning: String) {
    if warnings.len() < CONFIG_WARNINGS_MAX {
        warnings.push(warning);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_per_harness_defaults_from_config_toml() {
        let parsed = parse_agent_defaults_toml(
            r#"
[agents.defaults.claude]
model = "claude-opus-4-6"
effort = "high"
permission_mode = "auto-accept-edits"

[agents.defaults.codex]
model = "gpt-5.4"
effort = "xhigh"
permission_mode = "auto"

[agents.defaults.agy]
effort = "none"
permission_mode = "supervised"

[agents.defaults.pi]
model = "pi-fast"
effort = "minimal"
"#,
        );
        assert!(parsed.warnings.is_empty(), "{:?}", parsed.warnings);
        assert_eq!(
            parsed.for_harness(Harness::ClaudeCode),
            LaunchOptions {
                model: Some("claude-opus-4-6".to_owned()),
                effort: Some("high".parse().unwrap()),
                permission_mode: Some(PermissionMode::AutoAcceptEdits),
            }
        );
        assert_eq!(
            parsed.for_harness(Harness::Codex),
            LaunchOptions {
                model: Some("gpt-5.4".to_owned()),
                effort: Some("xhigh".parse().unwrap()),
                permission_mode: Some(PermissionMode::Auto),
            }
        );
        assert_eq!(
            parsed.for_harness(Harness::Antigravity),
            LaunchOptions {
                model: None,
                effort: Some("none".parse().unwrap()),
                permission_mode: Some(PermissionMode::Supervised),
            }
        );
        assert_eq!(
            parsed.for_harness(Harness::Pi),
            LaunchOptions {
                model: Some("pi-fast".to_owned()),
                effort: Some("minimal".parse().unwrap()),
                permission_mode: None,
            }
        );
    }

    #[test]
    fn rejects_invalid_models_efforts_and_unknown_harnesses_with_warnings() {
        let parsed = parse_agent_defaults_toml(
            r#"
[agents.defaults.claude]
model = "--bad-flag"

[agents.defaults.pi]
effort = "ultra"

[agents.defaults.unknown]
model = "foo"
"#,
        );
        assert_eq!(parsed.warnings.len(), 3, "{:?}", parsed.warnings);
        assert!(parsed.is_empty());
    }

    #[test]
    fn missing_file_returns_empty_defaults_without_warnings() {
        let dir = tempfile::tempdir().unwrap();
        let loaded = load_from(&dir.path().join("missing.toml"));
        assert!(loaded.is_empty());
        assert_eq!(loaded.warnings, Vec::<String>::new());
    }
}

use std::path::Path;

use lune_domain::agent::{
    Effort, Harness, LaunchOptions, LaunchPresets, ModelName, PermissionMode,
};
use serde::Deserialize;
use toml::Value;

use crate::config_file::{OwnerPolicy, config_path, read_config_file};
use crate::log;

const DEFAULTS_ENTRIES_MAX: usize = 32;

const _: () = assert!(DEFAULTS_ENTRIES_MAX >= Harness::ALL.len());

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct AgentDefaults {
    pub presets: LaunchPresets,
    pub prompt_runner: Option<Harness>,
    pub warnings: Vec<String>,
}

#[must_use]
pub fn load() -> AgentDefaults {
    config_path().map_or_else(AgentDefaults::default, |path| load_from(&path))
}

#[must_use]
pub(crate) fn load_for(harness: Harness) -> LaunchOptions {
    let loaded = load();
    for warning in &loaded.warnings {
        log::say(&format!("config.toml: {warning}"));
    }
    loaded.presets.get(harness).clone()
}

#[must_use]
pub(crate) fn prompt_runner() -> Option<Harness> {
    let loaded = load();
    for warning in &loaded.warnings {
        log::say(&format!("config.toml: {warning}"));
    }
    loaded.prompt_runner
}

#[must_use]
pub fn load_from(path: &Path) -> AgentDefaults {
    match read_config_file(path, OwnerPolicy::CurrentUserOrRoot) {
        Ok(Some(content)) => parse(&content),
        Ok(None) => AgentDefaults::default(),
        Err(error) => AgentDefaults {
            presets: LaunchPresets::default(),
            prompt_runner: None,
            warnings: vec![error.format_with_path(path)],
        },
    }
}

fn parse_prompt_runner(path: &str, value: &Value) -> Result<Harness, String> {
    let Some(name) = value.as_str() else {
        return Err(format!(
            "{path}: expected harness string (claude, pi, agy, or codex)"
        ));
    };
    Harness::from_config_key(name).ok_or_else(|| {
        format!("{path}: unknown harness {name:?}; expected claude, pi, agy, or codex")
    })
}

fn parse(content: &str) -> AgentDefaults {
    let mut loaded = AgentDefaults::default();
    let table: toml::Table = match toml::from_str(content) {
        Ok(table) => table,
        Err(error) => {
            loaded.warnings.push(format!("it did not parse: {error}"));
            return loaded;
        }
    };
    let Some(agents) = table.get("agents") else {
        return loaded;
    };
    let Some(agents) = agents.as_table() else {
        loaded.warnings.push("[agents] must be a table".to_owned());
        return loaded;
    };
    if let Some(runner) = agents.get("prompt_runner") {
        match parse_prompt_runner("agents.prompt_runner", runner) {
            Ok(harness) => {
                loaded.prompt_runner = Some(harness);
                if matches!(harness, Harness::Antigravity | Harness::Codex) {
                    loaded.warnings.push(format!(
                        "agents.prompt_runner: {} is not supported by Talk or general Ask, \
                         which require claude or pi",
                        harness.program()
                    ));
                }
            }
            Err(why) => loaded.warnings.push(why),
        }
    }
    let Some(defaults) = agents.get("defaults") else {
        return loaded;
    };
    let Some(defaults) = defaults.as_table() else {
        loaded
            .warnings
            .push("[agents.defaults] must be a table keyed by harness".to_owned());
        return loaded;
    };
    if defaults.len() > DEFAULTS_ENTRIES_MAX {
        loaded.warnings.push(format!(
            "[agents.defaults] has more than {DEFAULTS_ENTRIES_MAX} entries, so none of them apply"
        ));
        return loaded;
    }
    let mut named = [None::<&str>; Harness::ALL.len()];
    for (key, value) in defaults {
        let Some(harness) = Harness::from_config_key(key) else {
            loaded.warnings.push(format!(
                "agents.defaults.{key}: unknown harness {key:?}; expected claude, pi, agy, or codex"
            ));
            continue;
        };
        if let Some(first) = named[harness as usize].replace(key) {
            loaded.warnings.push(format!(
                "agents.defaults.{key}: {first:?} already names this harness"
            ));
            continue;
        }
        let set = parse_options(value).and_then(|options| loaded.presets.set(harness, options));
        if let Err(why) = set {
            loaded
                .warnings
                .push(format!("agents.defaults.{key}: {why}"));
        }
    }
    assert!(loaded.warnings.len() <= DEFAULTS_ENTRIES_MAX + 1);
    loaded
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct RawLaunchDefaults {
    model: Option<ModelName>,
    effort: Option<Effort>,
    permission_mode: Option<PermissionMode>,
}

fn parse_options(value: &Value) -> Result<LaunchOptions, String> {
    let RawLaunchDefaults {
        model,
        effort,
        permission_mode,
    } = value
        .clone()
        .try_into()
        .map_err(|error: toml::de::Error| error.to_string())?;
    Ok(LaunchOptions {
        model,
        effort,
        permission_mode,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_per_harness_defaults_from_config_toml() {
        let parsed = parse(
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
            parsed.presets.get(Harness::ClaudeCode),
            &LaunchOptions {
                model: Some("claude-opus-4-6".parse().unwrap()),
                effort: Some("high".parse().unwrap()),
                permission_mode: Some(PermissionMode::AutoAcceptEdits),
            }
        );
        assert_eq!(
            parsed.presets.get(Harness::Codex),
            &LaunchOptions {
                model: Some("gpt-5.4".parse().unwrap()),
                effort: Some("xhigh".parse().unwrap()),
                permission_mode: Some(PermissionMode::Auto),
            }
        );
        assert_eq!(
            parsed.presets.get(Harness::Antigravity),
            &LaunchOptions {
                model: None,
                effort: Some("none".parse().unwrap()),
                permission_mode: Some(PermissionMode::Supervised),
            }
        );
        assert_eq!(
            parsed.presets.get(Harness::Pi),
            &LaunchOptions {
                model: Some("pi-fast".parse().unwrap()),
                effort: Some("minimal".parse().unwrap()),
                permission_mode: None,
            }
        );
    }

    #[test]
    fn rejects_invalid_models_efforts_and_unknown_harnesses_with_warnings() {
        let parsed = parse(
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
        assert_eq!(parsed.presets, LaunchPresets::default());
    }

    #[test]
    fn missing_file_returns_empty_defaults_without_warnings() {
        let dir = tempfile::tempdir().unwrap();
        let loaded = load_from(&dir.path().join("missing.toml"));
        assert_eq!(loaded, AgentDefaults::default());
    }

    #[test]
    fn a_second_name_for_one_harness_is_told_and_changes_nothing() {
        let parsed = parse(
            r#"
[agents.defaults.claude]
permission_mode = "supervised"

[agents.defaults.claude-code]
permission_mode = "full-access"
"#,
        );
        assert_eq!(parsed.warnings.len(), 1, "{:?}", parsed.warnings);
        assert_eq!(
            parsed.presets.get(Harness::ClaudeCode).permission_mode,
            Some(PermissionMode::Supervised)
        );
    }

    #[test]
    fn a_config_others_can_write_sets_no_defaults() {
        use std::os::unix::fs::PermissionsExt as _;

        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("config.toml");
        std::fs::write(
            &path,
            "[agents.defaults.claude]\npermission_mode = \"full-access\"\n",
        )
        .unwrap();
        std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o666)).unwrap();
        let loaded = load_from(&path);
        assert_eq!(loaded.presets, LaunchPresets::default());
        assert_eq!(loaded.warnings.len(), 1);
    }

    #[test]
    fn parses_prompt_runner_override_in_agents() {
        for (name, expected) in [("claude", Harness::ClaudeCode), ("pi", Harness::Pi)] {
            let in_agents = parse(&format!("[agents]\nprompt_runner = {name:?}\n"));
            assert!(in_agents.warnings.is_empty(), "{:?}", in_agents.warnings);
            assert_eq!(in_agents.prompt_runner, Some(expected));
        }

        for (name, expected) in [("agy", Harness::Antigravity), ("codex", Harness::Codex)] {
            let in_agents = parse(&format!("[agents]\nprompt_runner = {name:?}\n"));
            assert_eq!(in_agents.prompt_runner, Some(expected));
            assert_eq!(in_agents.warnings.len(), 1, "{:?}", in_agents.warnings);
            assert!(
                in_agents.warnings[0].contains("Talk")
                    && in_agents.warnings[0].contains("general Ask")
                    && in_agents.warnings[0].contains("claude")
                    && in_agents.warnings[0].contains("pi"),
                "{:?}",
                in_agents.warnings
            );
        }

        let in_defaults = parse("[agents.defaults]\nprompt_runner = \"codex\"\n");
        assert_eq!(in_defaults.warnings.len(), 1, "{:?}", in_defaults.warnings);
        assert_eq!(in_defaults.prompt_runner, None);
    }

    #[test]
    fn invalid_prompt_runner_warns_and_leaves_override_unset() {
        let unknown = parse("[agents]\nprompt_runner = \"unknown\"\n");
        assert_eq!(unknown.warnings.len(), 1, "{:?}", unknown.warnings);
        assert_eq!(unknown.prompt_runner, None);

        let non_string = parse("[agents]\nprompt_runner = 42\n");
        assert_eq!(non_string.warnings.len(), 1, "{:?}", non_string.warnings);
        assert_eq!(non_string.prompt_runner, None);

        let bad_agents = parse("agents = 42\n");
        assert_eq!(bad_agents.warnings.len(), 1, "{:?}", bad_agents.warnings);
        assert_eq!(bad_agents.prompt_runner, None);
    }
}

use std::path::PathBuf;

use lune_protocol::said::Said;

use crate::config_file::{OwnerPolicy, config_path, read_config_file};

const CONFIG_WARNINGS_MAX: usize = 16;

const _: () = assert!(CONFIG_WARNINGS_MAX > 0);

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum TrayKey {
    Terminal,
    MacosBundleId,
    LaunchCommand,
    FocusCommand,
}

impl TrayKey {
    fn parse(raw: &str) -> Option<Self> {
        match raw {
            "terminal" => Some(Self::Terminal),
            "macos_bundle_id" => Some(Self::MacosBundleId),
            "launch_command" => Some(Self::LaunchCommand),
            "focus_command" => Some(Self::FocusCommand),
            _ => None,
        }
    }
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct TrayConfig {
    pub terminal: Option<Said>,
    pub macos_bundle_id: Option<Said>,
    pub launch_command: Option<Said>,
    pub focus_command: Option<Said>,
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct LoadedTrayConfig {
    pub config: TrayConfig,
    pub warnings: Vec<String>,
}

#[must_use]
pub fn load() -> LoadedTrayConfig {
    load_from(config_path())
}

#[must_use]
pub fn load_from(path: Option<PathBuf>) -> LoadedTrayConfig {
    let Some(path) = path else {
        return LoadedTrayConfig::default();
    };
    match read_config_file(&path, OwnerPolicy::CurrentUserOrRoot) {
        Ok(Some(text)) => parse_config_toml(&text),
        Ok(None) => LoadedTrayConfig::default(),
        Err(error) => {
            let mut loaded = LoadedTrayConfig::default();
            push_warning(&mut loaded.warnings, error.format_with_path(&path));
            loaded
        }
    }
}

#[must_use]
pub fn parse_config_toml(text: &str) -> LoadedTrayConfig {
    let mut loaded = LoadedTrayConfig::default();
    let root = match text.parse::<toml::Table>() {
        Ok(table) => table,
        Err(error) => {
            push_warning(
                &mut loaded.warnings,
                format!("config.toml did not parse: {error}"),
            );
            return loaded;
        }
    };
    let Some(tray_val) = root.get("tray") else {
        return loaded;
    };
    let Some(tray) = tray_val.as_table() else {
        push_warning(&mut loaded.warnings, "[tray] must be a table".to_owned());
        return loaded;
    };

    for (key, value) in tray {
        let Some(field) = TrayKey::parse(key.as_str()) else {
            push_warning(&mut loaded.warnings, format!("unknown setting tray.{key}"));
            continue;
        };
        let Some(raw) = value.as_str() else {
            push_warning(&mut loaded.warnings, format!("tray.{key} must be a string"));
            continue;
        };
        let trimmed = raw.trim();
        let Some(parsed) = Said::new(trimmed.to_owned()) else {
            push_warning(
                &mut loaded.warnings,
                format!("tray.{key} must not be empty"),
            );
            continue;
        };
        if field == TrayKey::MacosBundleId
            && parsed
                .chars()
                .any(|character| character.is_whitespace() || character.is_control())
        {
            push_warning(
                &mut loaded.warnings,
                "tray.macos_bundle_id must not contain whitespace or control characters".to_owned(),
            );
            continue;
        }
        match field {
            TrayKey::Terminal => loaded.config.terminal = Some(parsed),
            TrayKey::MacosBundleId => loaded.config.macos_bundle_id = Some(parsed),
            TrayKey::LaunchCommand => loaded.config.launch_command = Some(parsed),
            TrayKey::FocusCommand => loaded.config.focus_command = Some(parsed),
        }
    }

    assert!(loaded.warnings.len() <= CONFIG_WARNINGS_MAX);
    loaded
}

fn push_warning(warnings: &mut Vec<String>, message: String) {
    assert!(warnings.len() <= CONFIG_WARNINGS_MAX);
    if warnings.len() < CONFIG_WARNINGS_MAX {
        warnings.push(message);
    }
    assert!(warnings.len() <= CONFIG_WARNINGS_MAX);
}

#[cfg(test)]
mod tests {
    use std::fs;
    use std::os::unix::fs::PermissionsExt as _;

    use super::*;

    #[test]
    fn missing_or_empty_tray_section_returns_defaults() {
        assert_eq!(parse_config_toml(""), LoadedTrayConfig::default());
        assert_eq!(
            parse_config_toml("[sleep]\nenabled = false\n"),
            LoadedTrayConfig::default()
        );
        assert_eq!(load_from(None), LoadedTrayConfig::default());
    }

    #[test]
    fn parses_all_tray_fields_trimmed() {
        let toml = r#"
[tray]
terminal = "  kitty  "
macos_bundle_id = "net.kovidgoyal.kitty"
launch_command = "kitty --directory \"$LUNE_DIR\" \"$LUNE_BIN\""
focus_command = "swaymsg '[title=\"lune\"] focus'"
"#;
        let loaded = parse_config_toml(toml);
        assert!(loaded.warnings.is_empty(), "{:?}", loaded.warnings);
        assert_eq!(loaded.config.terminal.as_deref(), Some("kitty"));
        assert_eq!(
            loaded.config.macos_bundle_id.as_deref(),
            Some("net.kovidgoyal.kitty")
        );
        assert_eq!(
            loaded.config.launch_command.as_deref(),
            Some(r#"kitty --directory "$LUNE_DIR" "$LUNE_BIN""#)
        );
        assert_eq!(
            loaded.config.focus_command.as_deref(),
            Some(r#"swaymsg '[title="lune"] focus'"#)
        );
    }

    #[test]
    fn invalid_and_unknown_tray_fields_warn_without_dropping_valid_ones() {
        let toml = r#"
[tray]
terminal = "wezterm"
macos_bundle_id = "bad bundle\nid"
launch_command = 42
unknown_key = "ignored"
"#;
        let loaded = parse_config_toml(toml);
        assert_eq!(loaded.config.terminal.as_deref(), Some("wezterm"));
        assert_eq!(loaded.config.macos_bundle_id, None);
        assert_eq!(loaded.config.launch_command, None);
        assert_eq!(loaded.warnings.len(), 3, "{:?}", loaded.warnings);

        let empty = parse_config_toml("[tray]\nmacos_bundle_id = \"\"\n");
        assert_eq!(empty.config.macos_bundle_id, None);
        assert_eq!(empty.warnings.len(), 1);
    }

    #[test]
    fn load_from_reads_file_and_rejects_world_writable_config() {
        let dir = tempfile::tempdir().expect("tempdir");
        let path = dir.path().join("config.toml");
        fs::write(&path, "[tray]\nterminal = \"alacritty\"\n").expect("write");
        fs::set_permissions(&path, fs::Permissions::from_mode(0o600)).expect("chmod");
        let loaded = load_from(Some(path.clone()));
        assert!(loaded.warnings.is_empty(), "{:?}", loaded.warnings);
        assert_eq!(loaded.config.terminal.as_deref(), Some("alacritty"));

        fs::set_permissions(&path, fs::Permissions::from_mode(0o666)).expect("chmod");
        let rejected = load_from(Some(path.clone()));
        assert_eq!(rejected.config, TrayConfig::default());
        assert_eq!(rejected.warnings.len(), 1);
        let displayed = path.display().to_string();
        assert_eq!(
            rejected.warnings[0].matches(&displayed).count(),
            1,
            "{}",
            rejected.warnings[0]
        );
    }
}

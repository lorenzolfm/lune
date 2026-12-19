use std::path::PathBuf;

use lune_protocol::said::Said;

use crate::config_file::{OwnerPolicy, config_path, read_config_file};

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum SingleKeyShortcuts {
    #[default]
    Enabled,
    Disabled,
    Alt,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Setting {
    Read(SingleKeyShortcuts),
    Invalid { warning: Said },
}

impl Setting {
    fn invalid(warning: String) -> Setting {
        let warning = Said::new(warning).expect("an invalid keys setting says why");
        Setting::Invalid { warning }
    }

    #[must_use]
    pub const fn mode(&self) -> SingleKeyShortcuts {
        match self {
            Setting::Read(mode) => *mode,
            Setting::Invalid { .. } => SingleKeyShortcuts::Enabled,
        }
    }

    #[must_use]
    pub fn warning(&self) -> Option<&str> {
        match self {
            Setting::Invalid { warning } => Some(warning.as_str()),
            Setting::Read(_) => None,
        }
    }
}

const NAMES: [(&str, SingleKeyShortcuts); 3] = [
    ("enabled", SingleKeyShortcuts::Enabled),
    ("disabled", SingleKeyShortcuts::Disabled),
    ("alt", SingleKeyShortcuts::Alt),
];

#[must_use]
pub fn load() -> Setting {
    load_from(config_path())
}

#[must_use]
pub fn load_from(path: Option<PathBuf>) -> Setting {
    let Some(path) = path else {
        return Setting::Read(SingleKeyShortcuts::Enabled);
    };
    match read_config_file(&path, OwnerPolicy::CurrentUserOrRoot) {
        Ok(Some(text)) => parse_config_toml(&text),
        Ok(None) => Setting::Read(SingleKeyShortcuts::Enabled),
        Err(error) => Setting::invalid(format!(
            "lune keeps single-key shortcuts enabled: {}",
            error.format_with_path(&path)
        )),
    }
}

#[must_use]
pub fn parse_config_toml(text: &str) -> Setting {
    let Ok(root) = text.parse::<toml::Table>() else {
        return Setting::invalid(
            "lune keeps single-key shortcuts enabled: config.toml is not valid TOML".to_owned(),
        );
    };
    let Some(keys_val) = root.get("keys") else {
        return Setting::Read(SingleKeyShortcuts::Enabled);
    };
    let Some(keys) = keys_val.as_table() else {
        return Setting::invalid(
            "lune keeps single-key shortcuts enabled: [keys] must be a table".to_owned(),
        );
    };

    if let Some(other) = keys
        .keys()
        .find(|key| key.as_str() != "single_key_shortcuts")
    {
        return Setting::invalid(format!(
            "lune keeps single-key shortcuts enabled: unknown setting keys.{other}"
        ));
    }
    let Some(value) = keys.get("single_key_shortcuts") else {
        return Setting::Read(SingleKeyShortcuts::Enabled);
    };
    for (name, mode) in NAMES {
        if value.as_str() == Some(name) {
            return Setting::Read(mode);
        }
    }
    let known = NAMES.map(|(name, _)| name).join(", ");
    Setting::invalid(format!(
        "lune keeps single-key shortcuts enabled: keys.single_key_shortcuts must be one of {known}"
    ))
}

#[cfg(test)]
mod tests {
    use std::fs;
    use std::os::unix::fs::PermissionsExt as _;

    use super::*;

    #[test]
    fn missing_keys_table_defaults_to_enabled() {
        assert_eq!(
            parse_config_toml(""),
            Setting::Read(SingleKeyShortcuts::Enabled)
        );
        assert_eq!(
            parse_config_toml("[sleep]\nenabled = false\n"),
            Setting::Read(SingleKeyShortcuts::Enabled)
        );
        assert_eq!(
            parse_config_toml("[keys]\n"),
            Setting::Read(SingleKeyShortcuts::Enabled)
        );
        assert_eq!(load_from(None), Setting::Read(SingleKeyShortcuts::Enabled));
    }

    #[test]
    fn each_named_mode_is_read() {
        for (name, expected) in NAMES {
            let setting =
                parse_config_toml(&format!("[keys]\nsingle_key_shortcuts = \"{name}\"\n"));
            assert_eq!(setting, Setting::Read(expected), "{name}");
            assert_eq!(setting.mode(), expected);
            assert_eq!(setting.warning(), None);
        }
    }

    #[test]
    fn invalid_values_and_types_warn_and_fall_back_to_enabled() {
        for text in [
            "[keys]\nsingle_key_shortcuts = \"ctrl\"\n",
            "[keys]\nsingle_key_shortcuts = \"Alt\"\n",
            "[keys]\nsingle_key_shortcuts = 1\n",
            "[keys]\nsingle_key_shortcuts = false\n",
            "[keys]\nsingle_key_shortcuts = []\n",
        ] {
            let setting = parse_config_toml(text);
            assert_eq!(setting.mode(), SingleKeyShortcuts::Enabled, "{text}");
            let warning = setting.warning().expect("invalid value warns");
            assert!(warning.contains("enabled, disabled, alt"), "{warning}");
        }

        let not_a_table = parse_config_toml("keys = \"disabled\"\n");
        assert_eq!(not_a_table.mode(), SingleKeyShortcuts::Enabled);
        assert!(
            not_a_table
                .warning()
                .is_some_and(|why| why.contains("[keys] must be a table"))
        );

        let unknown_key = parse_config_toml("[keys]\nunknown_option = true\n");
        assert_eq!(unknown_key.mode(), SingleKeyShortcuts::Enabled);
        assert!(
            unknown_key
                .warning()
                .is_some_and(|why| why.contains("unknown setting keys.unknown_option"))
        );

        let broken = parse_config_toml("[keys]\nsingle_key_shortcuts = \n");
        assert_eq!(broken.mode(), SingleKeyShortcuts::Enabled);
        assert!(broken.warning().is_some_and(|why| why.contains("TOML")));
    }

    #[test]
    fn warnings_do_not_copy_configuration_values_into_the_log() {
        for text in [
            "[keys]\nsingle_key_shortcuts = { account = 'private' }",
            "[keys]\nsingle_key_shortcuts = 'private",
        ] {
            let setting = parse_config_toml(text);
            let warning = setting.warning().expect("invalid setting warns");
            assert!(!warning.contains("private"));
            assert_eq!(setting.mode(), SingleKeyShortcuts::Enabled);
        }
    }

    #[test]
    fn keys_setting_is_read_from_config_file() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("config.toml");
        assert_eq!(
            load_from(Some(path.clone())),
            Setting::Read(SingleKeyShortcuts::Enabled)
        );
        fs::write(&path, "[keys]\nsingle_key_shortcuts = \"alt\"\n").unwrap();
        fs::set_permissions(&path, fs::Permissions::from_mode(0o600)).unwrap();
        assert_eq!(
            load_from(Some(path)),
            Setting::Read(SingleKeyShortcuts::Alt)
        );
    }
}

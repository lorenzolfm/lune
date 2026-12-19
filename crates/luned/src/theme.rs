use std::path::PathBuf;

use lune_protocol::moonlight::{ColorScheme, Contrast};
use lune_protocol::said::Said;

use crate::config_file::{OwnerPolicy, config_path, read_config_file};

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum Chosen {
    #[default]
    Auto,
    Fixed(ColorScheme, Contrast),
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Setting {
    Read(Chosen),
    Invalid { warning: Said },
}

impl Setting {
    fn invalid(warning: String) -> Setting {
        let warning = Said::new(warning).expect("an invalid theme setting says why");
        Setting::Invalid { warning }
    }

    #[must_use]
    pub const fn chosen(&self) -> Chosen {
        match self {
            Setting::Read(chosen) => *chosen,
            Setting::Invalid { .. } => Chosen::Auto,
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

const NAMES: [(&str, Chosen); 5] = [
    ("auto", Chosen::Auto),
    ("dark", Chosen::Fixed(ColorScheme::Dark, Contrast::Standard)),
    (
        "light",
        Chosen::Fixed(ColorScheme::Light, Contrast::Standard),
    ),
    (
        "high-contrast-dark",
        Chosen::Fixed(ColorScheme::Dark, Contrast::High),
    ),
    (
        "high-contrast-light",
        Chosen::Fixed(ColorScheme::Light, Contrast::High),
    ),
];

#[must_use]
pub fn load() -> Setting {
    load_from(config_path())
}

#[must_use]
pub fn load_from(path: Option<PathBuf>) -> Setting {
    let Some(path) = path else {
        return Setting::Read(Chosen::Auto);
    };
    match read_config_file(&path, OwnerPolicy::CurrentUserOrRoot) {
        Ok(Some(text)) => parse_config_toml(&text),
        Ok(None) => Setting::Read(Chosen::Auto),
        Err(error) => Setting::invalid(format!(
            "lune follows the terminal's colours: {}",
            error.format_with_path(&path)
        )),
    }
}

#[must_use]
pub fn parse_config_toml(text: &str) -> Setting {
    let root = match text.parse::<toml::Table>() {
        Ok(table) => table,
        Err(error) => {
            return Setting::invalid(format!(
                "lune follows the terminal's colours: config.toml is not valid TOML: {error}"
            ));
        }
    };
    let Some(value) = root.get("theme") else {
        return Setting::Read(Chosen::Auto);
    };
    let named = value
        .as_str()
        .and_then(|name| NAMES.iter().find(|(known, _)| *known == name));
    if let Some((_, chosen)) = named {
        return Setting::Read(*chosen);
    }
    let known: Vec<&str> = NAMES.iter().map(|(name, _)| *name).collect();
    Setting::invalid(format!(
        "lune follows the terminal's colours: theme must be one of {}, not {value}",
        known.join(", ")
    ))
}

#[cfg(test)]
mod tests {
    use std::fs;
    use std::os::unix::fs::PermissionsExt as _;

    use super::*;

    #[test]
    fn no_theme_follows_the_terminal() {
        assert_eq!(parse_config_toml(""), Setting::Read(Chosen::Auto));
        assert_eq!(
            parse_config_toml("[sleep]\nenabled = false\n"),
            Setting::Read(Chosen::Auto)
        );
        assert_eq!(load_from(None), Setting::Read(Chosen::Auto));
    }

    #[test]
    fn each_named_theme_is_read() {
        for (name, chosen) in NAMES {
            let setting = parse_config_toml(&format!("theme = \"{name}\"\n"));
            assert_eq!(setting, Setting::Read(chosen), "{name}");
            assert_eq!(setting.chosen(), chosen);
            assert_eq!(setting.warning(), None);
        }
    }

    #[test]
    fn an_unknown_theme_warns_and_follows_the_terminal() {
        for text in [
            "theme = \"solarized\"\n",
            "theme = 1\n",
            "theme = \"Dark\"\n",
        ] {
            let setting = parse_config_toml(text);
            assert_eq!(setting.chosen(), Chosen::Auto, "{text}");
            let warning = setting.warning().expect("an unknown theme warns");
            assert!(warning.contains("auto, dark, light"), "{warning}");
        }
        let broken = parse_config_toml("theme = \n");
        assert_eq!(broken.chosen(), Chosen::Auto);
        assert!(broken.warning().is_some_and(|why| why.contains("TOML")));
    }

    #[test]
    fn the_theme_is_read_from_the_config_file() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("config.toml");
        assert_eq!(load_from(Some(path.clone())), Setting::Read(Chosen::Auto));
        fs::write(&path, "theme = \"high-contrast-light\"\n").unwrap();
        fs::set_permissions(&path, fs::Permissions::from_mode(0o600)).unwrap();
        assert_eq!(
            load_from(Some(path)),
            Setting::Read(Chosen::Fixed(ColorScheme::Light, Contrast::High))
        );
    }
}

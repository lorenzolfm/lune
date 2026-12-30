use std::path::PathBuf;

use lune_protocol::said::Said;
use toml::Value;

use crate::config_file::{OwnerPolicy, config_path, read_config_file};

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum DictationModel {
    #[default]
    Parakeet,
    TinyAsr,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum DictationLanguage {
    #[default]
    En,
    Es,
    It,
    Pt,
}

impl DictationLanguage {
    #[must_use]
    pub const fn code(self) -> &'static str {
        match self {
            Self::En => "en",
            Self::Es => "es",
            Self::It => "it",
            Self::Pt => "pt",
        }
    }
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum DictationConfig {
    #[default]
    Parakeet,
    TinyAsr {
        language: DictationLanguage,
    },
}

impl DictationConfig {
    pub fn new(model: DictationModel, language: DictationLanguage) -> Result<Self, String> {
        match (model, language) {
            (DictationModel::Parakeet, DictationLanguage::En) => Ok(Self::Parakeet),
            (DictationModel::Parakeet, _) => Err(
                "dictation.language must be \"en\" when dictation.model is \"parakeet\": \
                 parakeet only supports English"
                    .to_owned(),
            ),
            (DictationModel::TinyAsr, language) => Ok(Self::TinyAsr { language }),
        }
    }

    #[must_use]
    pub const fn model(self) -> DictationModel {
        match self {
            Self::Parakeet => DictationModel::Parakeet,
            Self::TinyAsr { .. } => DictationModel::TinyAsr,
        }
    }

    #[must_use]
    pub const fn language(self) -> DictationLanguage {
        match self {
            Self::Parakeet => DictationLanguage::En,
            Self::TinyAsr { language } => language,
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Setting {
    Read(DictationConfig),
    Invalid { warning: Said },
}

impl Setting {
    fn invalid(why: &str) -> Self {
        assert!(
            !why.trim().is_empty(),
            "an invalid dictation setting says why"
        );
        let warning = format!("lune uses default dictation settings: {why}");
        let warning = Said::new(warning).expect("an invalid dictation setting says why");
        Self::Invalid { warning }
    }

    #[must_use]
    pub const fn config(&self) -> DictationConfig {
        match self {
            Self::Read(config) => *config,
            Self::Invalid { .. } => DictationConfig::Parakeet,
        }
    }

    #[must_use]
    pub fn warning(&self) -> Option<&str> {
        match self {
            Self::Invalid { warning } => Some(warning.as_str()),
            Self::Read(_) => None,
        }
    }
}

#[must_use]
pub fn load() -> Setting {
    load_from(config_path())
}

#[must_use]
pub fn load_from(path: Option<PathBuf>) -> Setting {
    let Some(path) = path else {
        return Setting::Read(DictationConfig::default());
    };
    match read_config_file(&path, OwnerPolicy::CurrentUserOrRoot) {
        Ok(Some(text)) => parse_config_toml(&text),
        Ok(None) => Setting::Read(DictationConfig::default()),
        Err(error) => Setting::invalid(&error.format_with_path(&path)),
    }
}

#[must_use]
pub fn parse_config_toml(text: &str) -> Setting {
    match read_settings(text) {
        Ok(config) => Setting::Read(config),
        Err(why) => Setting::invalid(&why),
    }
}

fn read_settings(text: &str) -> Result<DictationConfig, String> {
    let Ok(root) = text.parse::<toml::Table>() else {
        return Err("config.toml is not valid TOML".to_owned());
    };
    let Some(value) = root.get("dictation") else {
        return Ok(DictationConfig::default());
    };
    let Some(table) = value.as_table() else {
        return Err("[dictation] must be a table".to_owned());
    };

    let mut model = DictationModel::default();
    let mut language = DictationLanguage::default();

    for (key, value) in table {
        match key.as_str() {
            "model" => model = parse_model(value)?,
            "language" => language = parse_language(value)?,
            other => return Err(format!("unknown setting dictation.{other}")),
        }
    }

    DictationConfig::new(model, language)
}

fn parse_model(value: &Value) -> Result<DictationModel, String> {
    match value.as_str() {
        Some("parakeet") => Ok(DictationModel::Parakeet),
        Some("tinyasr") => Ok(DictationModel::TinyAsr),
        _ => Err("dictation.model must be \"parakeet\" or \"tinyasr\"".to_owned()),
    }
}

fn parse_language(value: &Value) -> Result<DictationLanguage, String> {
    match value.as_str() {
        Some("en") => Ok(DictationLanguage::En),
        Some("es") => Ok(DictationLanguage::Es),
        Some("it") => Ok(DictationLanguage::It),
        Some("pt") => Ok(DictationLanguage::Pt),
        _ => Err("dictation.language must be \"en\", \"es\", \"it\" or \"pt\"".to_owned()),
    }
}

#[cfg(test)]
mod tests {
    use std::fs;
    use std::os::unix::fs::PermissionsExt as _;

    use super::*;

    #[test]
    fn missing_dictation_section_uses_defaults() {
        assert_eq!(
            parse_config_toml(""),
            Setting::Read(DictationConfig::Parakeet)
        );
        assert_eq!(
            parse_config_toml("[accessibility]\nreduced_motion = true\n"),
            Setting::Read(DictationConfig::Parakeet)
        );
        assert_eq!(
            parse_config_toml("[dictation]\n"),
            Setting::Read(DictationConfig::Parakeet)
        );
        assert_eq!(load_from(None), Setting::Read(DictationConfig::Parakeet));
        assert_eq!(DictationConfig::default().model(), DictationModel::Parakeet);
        assert_eq!(DictationConfig::default().language(), DictationLanguage::En);
    }

    #[test]
    fn valid_models_and_languages_parse_cleanly() {
        let parakeet = parse_config_toml("[dictation]\nmodel = \"parakeet\"\nlanguage = \"en\"\n");
        assert_eq!(parakeet.warning(), None);
        assert_eq!(parakeet.config(), DictationConfig::Parakeet);

        let tinyasr_default_lang = parse_config_toml("[dictation]\nmodel = \"tinyasr\"\n");
        assert_eq!(tinyasr_default_lang.warning(), None);
        assert_eq!(
            tinyasr_default_lang.config(),
            DictationConfig::TinyAsr {
                language: DictationLanguage::En,
            }
        );

        for (code, expected) in [
            ("en", DictationLanguage::En),
            ("es", DictationLanguage::Es),
            ("it", DictationLanguage::It),
            ("pt", DictationLanguage::Pt),
        ] {
            let setting = parse_config_toml(&format!(
                "[dictation]\nmodel = \"tinyasr\"\nlanguage = \"{code}\"\n"
            ));
            assert_eq!(setting.warning(), None, "{code}");
            assert_eq!(
                setting.config(),
                DictationConfig::TinyAsr { language: expected },
                "{code}"
            );
            assert_eq!(setting.config().model(), DictationModel::TinyAsr);
            assert_eq!(setting.config().language(), expected);
            assert_eq!(expected.code(), code);
        }
    }

    #[test]
    fn parakeet_rejects_non_english_languages_with_reason() {
        for text in [
            "[dictation]\nmodel = \"parakeet\"\nlanguage = \"pt\"\n",
            "[dictation]\nlanguage = \"pt\"\n",
            "[dictation]\nmodel = \"parakeet\"\nlanguage = \"es\"\n",
            "[dictation]\nmodel = \"parakeet\"\nlanguage = \"it\"\n",
        ] {
            let setting = parse_config_toml(text);
            assert_eq!(setting.config(), DictationConfig::Parakeet, "{text}");
            let warning = setting.warning().expect("parakeet with non-en warns");
            assert!(warning.contains("parakeet"), "{warning}");
            assert!(warning.contains("\"en\""), "{warning}");
        }
    }

    #[test]
    fn invalid_keys_values_and_tables_warn_and_fall_back_to_defaults() {
        for broken in [
            "dictation = true\n",
            "[dictation]\nmodel = \"whisper\"\n",
            "[dictation]\nmodel = 1\n",
            "[dictation]\nlanguage = \"fr\"\n",
            "[dictation]\nlanguage = true\n",
            "[dictation]\nunknown_key = 1\n",
            "[dictation\n",
        ] {
            let setting = parse_config_toml(broken);
            assert_eq!(setting.config(), DictationConfig::Parakeet, "{broken}");
            assert!(setting.warning().is_some(), "{broken}");
        }
    }

    #[test]
    fn warnings_do_not_copy_configuration_values_into_the_log() {
        for text in [
            "[dictation]\nmodel = 'private'",
            "[dictation]\nlanguage = 'private'",
            "[dictation]\nmodel = { secret = 'private' }",
            "[dictation]\nmodel = 'private",
        ] {
            let setting = parse_config_toml(text);
            let warning = setting.warning().expect("an invalid setting warns");
            assert!(!warning.contains("private"), "{warning}");
            assert_eq!(setting.config(), DictationConfig::Parakeet);
        }
    }

    #[test]
    fn dictation_settings_are_read_from_config_file() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("config.toml");
        assert_eq!(
            load_from(Some(path.clone())),
            Setting::Read(DictationConfig::Parakeet)
        );
        fs::write(
            &path,
            "[dictation]\nmodel = \"tinyasr\"\nlanguage = \"pt\"\n",
        )
        .unwrap();
        fs::set_permissions(&path, fs::Permissions::from_mode(0o600)).unwrap();
        let loaded = load_from(Some(path));
        assert_eq!(loaded.warning(), None);
        assert_eq!(
            loaded.config(),
            DictationConfig::TinyAsr {
                language: DictationLanguage::Pt,
            }
        );
    }
}

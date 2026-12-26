use std::collections::BTreeSet;
use std::path::PathBuf;

use lune_protocol::said::Said;
use toml::Value;

use crate::config_file::{OwnerPolicy, config_path, read_config_file};

const CONFIG_WARNINGS_MAX: usize = 16;
const MUTED_MACHINES_MAX: usize = 256;

const VOLUME_THOUSANDTHS_MAX: u16 = 1_000;

const _: () = assert!(CONFIG_WARNINGS_MAX > 0);
const _: () = assert!(MUTED_MACHINES_MAX > 0);
const _: () = assert!(VOLUME_THOUSANDTHS_MAX == 1_000);

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum CategoryMode {
    System,
    Silent,
    Off,
}

impl CategoryMode {
    fn parse(raw: &str) -> Option<Self> {
        match raw {
            "system" => Some(Self::System),
            "silent" => Some(Self::Silent),
            "off" => Some(Self::Off),
            _ => None,
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum NotificationCategory {
    Asked,
    Plan,
    Permission,
    Auth,
    Wants,
    Done,
    Error,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct NotificationVolume {
    thousandths: u16,
}

impl NotificationVolume {
    pub const DEFAULT: Self = Self {
        thousandths: VOLUME_THOUSANDTHS_MAX,
    };
    pub const ZERO: Self = Self { thousandths: 0 };

    pub fn from_f64(value: f64) -> Result<Self, String> {
        if !value.is_finite() || !(0.0..=1.0).contains(&value) {
            return Err("notifications.volume must be between 0.0 and 1.0".to_owned());
        }
        let thousandths = (value * f64::from(VOLUME_THOUSANDTHS_MAX)).round() as u16;
        assert!(thousandths <= VOLUME_THOUSANDTHS_MAX);
        Ok(Self { thousandths })
    }

    #[must_use]
    pub const fn is_zero(self) -> bool {
        self.thousandths == 0
    }

    #[must_use]
    pub const fn is_default(self) -> bool {
        self.thousandths == VOLUME_THOUSANDTHS_MAX
    }

    #[must_use]
    pub fn as_f64(self) -> f64 {
        f64::from(self.thousandths) / f64::from(VOLUME_THOUSANDTHS_MAX)
    }

    #[must_use]
    pub fn as_pulseaudio(self) -> u32 {
        ((u32::from(self.thousandths) * 65_536) + (u32::from(VOLUME_THOUSANDTHS_MAX) / 2))
            / u32::from(VOLUME_THOUSANDTHS_MAX)
    }

    #[must_use]
    pub fn format_decimal(self) -> String {
        if self.thousandths == VOLUME_THOUSANDTHS_MAX {
            return "1.0".to_owned();
        }
        if self.thousandths == 0 {
            return "0.0".to_owned();
        }
        let whole = self.thousandths / VOLUME_THOUSANDTHS_MAX;
        let frac = self.thousandths % VOLUME_THOUSANDTHS_MAX;
        let raw = format!("{whole}.{frac:03}");
        let trimmed = raw.trim_end_matches('0');
        if trimmed.ends_with('.') {
            format!("{trimmed}0")
        } else {
            trimmed.to_owned()
        }
    }
}

impl Default for NotificationVolume {
    fn default() -> Self {
        Self::DEFAULT
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct NotificationsConfig {
    pub enabled: bool,
    pub asked: CategoryMode,
    pub plan: CategoryMode,
    pub permission: CategoryMode,
    pub auth: CategoryMode,
    pub wants: CategoryMode,
    pub done: CategoryMode,
    pub error: CategoryMode,
    pub muted_machines: BTreeSet<String>,
    pub question_sound: Option<Said>,
    pub bell_sound: Option<Said>,
    pub volume: NotificationVolume,
}

impl Default for NotificationsConfig {
    fn default() -> Self {
        Self {
            enabled: true,
            asked: CategoryMode::System,
            plan: CategoryMode::System,
            permission: CategoryMode::System,
            auth: CategoryMode::System,
            wants: CategoryMode::System,
            done: CategoryMode::Silent,
            error: CategoryMode::System,
            muted_machines: BTreeSet::new(),
            question_sound: None,
            bell_sound: None,
            volume: NotificationVolume::DEFAULT,
        }
    }
}

impl NotificationsConfig {
    #[must_use]
    pub const fn mode_for(&self, category: NotificationCategory) -> CategoryMode {
        match category {
            NotificationCategory::Asked => self.asked,
            NotificationCategory::Plan => self.plan,
            NotificationCategory::Permission => self.permission,
            NotificationCategory::Auth => self.auth,
            NotificationCategory::Wants => self.wants,
            NotificationCategory::Done => self.done,
            NotificationCategory::Error => self.error,
        }
    }

    #[must_use]
    pub fn is_machine_muted(&self, machine_name: &str) -> bool {
        self.muted_machines.contains(machine_name)
    }
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct LoadedNotificationsConfig {
    pub config: NotificationsConfig,
    pub warnings: Vec<String>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum NotificationsKey {
    Enabled,
    Asked,
    Plan,
    Permission,
    Auth,
    Wants,
    Done,
    Error,
    MutedMachines,
    QuestionSound,
    BellSound,
    Volume,
}

impl NotificationsKey {
    fn parse(raw: &str) -> Option<Self> {
        match raw {
            "enabled" => Some(Self::Enabled),
            "asked" => Some(Self::Asked),
            "plan" => Some(Self::Plan),
            "permission" => Some(Self::Permission),
            "auth" => Some(Self::Auth),
            "wants" => Some(Self::Wants),
            "done" => Some(Self::Done),
            "error" => Some(Self::Error),
            "muted_machines" => Some(Self::MutedMachines),
            "question_sound" => Some(Self::QuestionSound),
            "bell_sound" => Some(Self::BellSound),
            "volume" => Some(Self::Volume),
            _ => None,
        }
    }
}

#[must_use]
pub fn load() -> LoadedNotificationsConfig {
    load_from(config_path())
}

#[must_use]
pub fn load_from(path: Option<PathBuf>) -> LoadedNotificationsConfig {
    let Some(path) = path else {
        return LoadedNotificationsConfig::default();
    };
    match read_config_file(&path, OwnerPolicy::CurrentUserOrRoot) {
        Ok(Some(text)) => parse_config_toml(&text),
        Ok(None) => LoadedNotificationsConfig::default(),
        Err(error) => {
            let mut loaded = LoadedNotificationsConfig::default();
            push_warning(&mut loaded.warnings, error.format_with_path(&path));
            loaded
        }
    }
}

#[must_use]
pub fn parse_config_toml(text: &str) -> LoadedNotificationsConfig {
    let mut loaded = LoadedNotificationsConfig::default();
    let Ok(root) = text.parse::<toml::Table>() else {
        push_warning(
            &mut loaded.warnings,
            "config.toml is not valid TOML".to_owned(),
        );
        return loaded;
    };
    let Some(section_val) = root.get("notifications") else {
        return loaded;
    };
    let Some(section) = section_val.as_table() else {
        push_warning(
            &mut loaded.warnings,
            "[notifications] must be a table".to_owned(),
        );
        return loaded;
    };

    for (key, value) in section {
        let Some(field) = NotificationsKey::parse(key.as_str()) else {
            push_warning(
                &mut loaded.warnings,
                format!("unknown setting notifications.{key}"),
            );
            continue;
        };
        match field {
            NotificationsKey::Enabled => match value.as_bool() {
                Some(enabled) => loaded.config.enabled = enabled,
                None => push_warning(
                    &mut loaded.warnings,
                    "notifications.enabled must be a boolean".to_owned(),
                ),
            },
            NotificationsKey::Asked => {
                parse_category_into(key, value, &mut loaded.config.asked, &mut loaded.warnings);
            }
            NotificationsKey::Plan => {
                parse_category_into(key, value, &mut loaded.config.plan, &mut loaded.warnings);
            }
            NotificationsKey::Permission => {
                parse_category_into(
                    key,
                    value,
                    &mut loaded.config.permission,
                    &mut loaded.warnings,
                );
            }
            NotificationsKey::Auth => {
                parse_category_into(key, value, &mut loaded.config.auth, &mut loaded.warnings);
            }
            NotificationsKey::Wants => {
                parse_category_into(key, value, &mut loaded.config.wants, &mut loaded.warnings);
            }
            NotificationsKey::Done => {
                parse_category_into(key, value, &mut loaded.config.done, &mut loaded.warnings);
            }
            NotificationsKey::Error => {
                parse_category_into(key, value, &mut loaded.config.error, &mut loaded.warnings);
            }
            NotificationsKey::MutedMachines => {
                parse_muted_machines(
                    value,
                    &mut loaded.config.muted_machines,
                    &mut loaded.warnings,
                );
            }
            NotificationsKey::QuestionSound => {
                parse_sound_into(
                    key,
                    value,
                    &mut loaded.config.question_sound,
                    &mut loaded.warnings,
                );
            }
            NotificationsKey::BellSound => {
                parse_sound_into(
                    key,
                    value,
                    &mut loaded.config.bell_sound,
                    &mut loaded.warnings,
                );
            }
            NotificationsKey::Volume => match parse_volume(value) {
                Ok(volume) => loaded.config.volume = volume,
                Err(why) => push_warning(&mut loaded.warnings, why),
            },
        }
    }

    assert!(loaded.warnings.len() <= CONFIG_WARNINGS_MAX);
    loaded
}

fn parse_category_into(
    key: &str,
    value: &Value,
    target: &mut CategoryMode,
    warnings: &mut Vec<String>,
) {
    match value.as_str().and_then(CategoryMode::parse) {
        Some(mode) => *target = mode,
        None => push_warning(
            warnings,
            format!("notifications.{key} must be \"system\", \"silent\", or \"off\""),
        ),
    }
}

fn parse_muted_machines(value: &Value, target: &mut BTreeSet<String>, warnings: &mut Vec<String>) {
    let Some(items) = value.as_array() else {
        push_warning(
            warnings,
            "notifications.muted_machines must be an array of strings".to_owned(),
        );
        return;
    };
    if items.len() > MUTED_MACHINES_MAX {
        push_warning(
            warnings,
            format!("notifications.muted_machines exceeds {MUTED_MACHINES_MAX} entries"),
        );
    }
    for item in items.iter().take(MUTED_MACHINES_MAX) {
        let Some(raw) = item.as_str() else {
            push_warning(
                warnings,
                "notifications.muted_machines entries must be strings".to_owned(),
            );
            continue;
        };
        let trimmed = raw.trim();
        if trimmed.is_empty() || trimmed.chars().any(char::is_control) {
            push_warning(
                warnings,
                "notifications.muted_machines entries must be non-empty without control characters"
                    .to_owned(),
            );
            continue;
        }
        target.insert(trimmed.to_owned());
    }
}

fn parse_sound_into(
    key: &str,
    value: &Value,
    target: &mut Option<Said>,
    warnings: &mut Vec<String>,
) {
    let Some(raw) = value.as_str() else {
        push_warning(warnings, format!("notifications.{key} must be a string"));
        return;
    };
    let trimmed = raw.trim();
    let Some(parsed) = Said::new(trimmed.to_owned()) else {
        push_warning(warnings, format!("notifications.{key} must not be empty"));
        return;
    };
    if parsed.chars().any(char::is_control) {
        push_warning(
            warnings,
            format!("notifications.{key} must not contain control characters"),
        );
        return;
    }
    *target = Some(parsed);
}

fn parse_volume(value: &Value) -> Result<NotificationVolume, String> {
    let raw = if let Some(number) = value.as_float() {
        number
    } else if let Some(number) = value.as_integer() {
        number as f64
    } else {
        return Err("notifications.volume must be a number between 0.0 and 1.0".to_owned());
    };
    NotificationVolume::from_f64(raw)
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
    fn missing_or_empty_notifications_section_returns_defaults() {
        assert_eq!(parse_config_toml(""), LoadedNotificationsConfig::default());
        assert_eq!(
            parse_config_toml("[sleep]\nenabled = false\n"),
            LoadedNotificationsConfig::default()
        );
        assert_eq!(load_from(None), LoadedNotificationsConfig::default());
        let defaults = NotificationsConfig::default();
        assert!(defaults.enabled);
        assert_eq!(defaults.asked, CategoryMode::System);
        assert_eq!(defaults.plan, CategoryMode::System);
        assert_eq!(defaults.permission, CategoryMode::System);
        assert_eq!(defaults.auth, CategoryMode::System);
        assert_eq!(defaults.wants, CategoryMode::System);
        assert_eq!(defaults.done, CategoryMode::Silent);
        assert_eq!(defaults.error, CategoryMode::System);
        assert!(defaults.muted_machines.is_empty());
        assert_eq!(defaults.question_sound, None);
        assert_eq!(defaults.bell_sound, None);
        assert_eq!(defaults.volume, NotificationVolume::DEFAULT);
    }

    #[test]
    fn parses_all_valid_notifications_fields() {
        let toml = r#"
[notifications]
enabled = false
asked = "silent"
plan = "off"
permission = "system"
auth = "silent"
wants = "off"
done = "system"
error = "off"
muted_machines = ["  nixos  ", "local"]
question_sound = " /usr/share/sounds/custom.ogg "
bell_sound = "Submarine"
volume = 0.5
"#;
        let loaded = parse_config_toml(toml);
        assert!(loaded.warnings.is_empty(), "{:?}", loaded.warnings);
        assert!(!loaded.config.enabled);
        assert_eq!(loaded.config.asked, CategoryMode::Silent);
        assert_eq!(loaded.config.plan, CategoryMode::Off);
        assert_eq!(loaded.config.permission, CategoryMode::System);
        assert_eq!(loaded.config.auth, CategoryMode::Silent);
        assert_eq!(loaded.config.wants, CategoryMode::Off);
        assert_eq!(loaded.config.done, CategoryMode::System);
        assert_eq!(loaded.config.error, CategoryMode::Off);
        assert!(loaded.config.is_machine_muted("nixos"));
        assert!(loaded.config.is_machine_muted("local"));
        assert!(!loaded.config.is_machine_muted("other"));
        assert_eq!(
            loaded.config.question_sound.as_deref(),
            Some("/usr/share/sounds/custom.ogg")
        );
        assert_eq!(loaded.config.bell_sound.as_deref(), Some("Submarine"));
        assert_eq!(loaded.config.volume.format_decimal(), "0.5");
        assert_eq!(loaded.config.volume.as_pulseaudio(), 32_768);
    }

    #[test]
    fn volume_accepts_bounds_and_rejects_out_of_range() {
        let zero = parse_config_toml("[notifications]\nvolume = 0\n");
        assert!(zero.warnings.is_empty(), "{:?}", zero.warnings);
        assert!(zero.config.volume.is_zero());
        assert_eq!(zero.config.volume.format_decimal(), "0.0");
        assert_eq!(zero.config.volume.as_pulseaudio(), 0);

        let full = parse_config_toml("[notifications]\nvolume = 1\n");
        assert!(full.warnings.is_empty(), "{:?}", full.warnings);
        assert!(full.config.volume.is_default());
        assert_eq!(full.config.volume.format_decimal(), "1.0");
        assert_eq!(full.config.volume.as_pulseaudio(), 65_536);

        let quarter = parse_config_toml("[notifications]\nvolume = 0.25\n");
        assert!(quarter.warnings.is_empty(), "{:?}", quarter.warnings);
        assert_eq!(quarter.config.volume.format_decimal(), "0.25");

        for broken in [
            "[notifications]\nvolume = -0.1\n",
            "[notifications]\nvolume = 1.01\n",
            "[notifications]\nvolume = nan\n",
            "[notifications]\nvolume = inf\n",
            "[notifications]\nvolume = \"0.5\"\n",
        ] {
            let loaded = parse_config_toml(broken);
            assert_eq!(
                loaded.config.volume,
                NotificationVolume::DEFAULT,
                "{broken}"
            );
            assert_eq!(loaded.warnings.len(), 1, "{broken}");
        }
    }

    #[test]
    fn invalid_and_unknown_fields_warn_without_dropping_valid_ones() {
        let toml = r#"
[notifications]
enabled = "yes"
asked = "loud"
done = "off"
muted_machines = ["good", "", 42, "bad\nname"]
question_sound = ""
bell_sound = "ok-sound"
unknown_field = true
"#;
        let loaded = parse_config_toml(toml);
        assert!(loaded.config.enabled);
        assert_eq!(loaded.config.asked, CategoryMode::System);
        assert_eq!(loaded.config.done, CategoryMode::Off);
        assert!(loaded.config.is_machine_muted("good"));
        assert_eq!(loaded.config.muted_machines.len(), 1);
        assert_eq!(loaded.config.question_sound, None);
        assert_eq!(loaded.config.bell_sound.as_deref(), Some("ok-sound"));
        assert_eq!(loaded.warnings.len(), 7, "{:?}", loaded.warnings);
    }

    #[test]
    fn warnings_are_bounded_and_do_not_echo_user_values() {
        use std::fmt::Write as _;

        let mut toml = String::from("[notifications]\n");
        for index in 0..(CONFIG_WARNINGS_MAX + 10) {
            let _ = writeln!(toml, "unknown_{index} = \"secret_value_{index}\"");
        }
        let loaded = parse_config_toml(&toml);
        assert_eq!(loaded.warnings.len(), CONFIG_WARNINGS_MAX);
        for warning in &loaded.warnings {
            assert!(!warning.contains("secret_value"), "{warning}");
        }

        for broken in [
            "notifications = true\n",
            "[notifications]\nasked = 'private'\n",
            "[notifications]\nmuted_machines = 'private'\n",
            "[notifications]\nquestion_sound = 'private\nline'\n",
            "[notifications\n",
        ] {
            let parsed = parse_config_toml(broken);
            assert!(!parsed.warnings.is_empty(), "{broken}");
            for warning in &parsed.warnings {
                assert!(!warning.contains("private"), "{warning}");
            }
        }
    }

    #[test]
    fn load_from_reads_file_and_rejects_world_writable_config() {
        let dir = tempfile::tempdir().expect("tempdir");
        let path = dir.path().join("config.toml");
        fs::write(&path, "[notifications]\ndone = \"off\"\nvolume = 0.75\n").expect("write");
        fs::set_permissions(&path, fs::Permissions::from_mode(0o600)).expect("chmod");
        let loaded = load_from(Some(path.clone()));
        assert!(loaded.warnings.is_empty(), "{:?}", loaded.warnings);
        assert_eq!(loaded.config.done, CategoryMode::Off);
        assert_eq!(loaded.config.volume.format_decimal(), "0.75");

        fs::set_permissions(&path, fs::Permissions::from_mode(0o666)).expect("chmod");
        let rejected = load_from(Some(path));
        assert_eq!(rejected.config, NotificationsConfig::default());
        assert_eq!(rejected.warnings.len(), 1);
    }
}

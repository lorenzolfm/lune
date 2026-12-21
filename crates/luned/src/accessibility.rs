use std::path::PathBuf;
use std::time::Duration;

use lune_protocol::said::Said;
use toml::Value;

use crate::config_file::{OwnerPolicy, config_path, read_config_file};

pub const ESC_AGAIN_MS_DEFAULT: u64 = 300;
pub const ESC_AGAIN_MS_MIN: u64 = 1;
pub const ESC_AGAIN_MS_MAX: u64 = 60_000;

pub const TOAST_SCALE_MIN: f64 = 1.0;
pub const TOAST_SCALE_MAX: f64 = 100.0;

pub const SPEECH_PAUSE_MS_DEFAULT: u64 = 1_500;
pub const SPEECH_PAUSE_MS_MIN: u64 = 250;
pub const SPEECH_PAUSE_MS_MAX: u64 = 60_000;

pub const SPEECH_UNSPOKEN_S_DEFAULT: u64 = 30;
pub const SPEECH_UNSPOKEN_S_MIN: u64 = 1;
pub const SPEECH_UNSPOKEN_S_MAX: u64 = 600;

pub const SPEECH_MAX_TURN_S_DEFAULT: u64 = 300;
pub const SPEECH_MAX_TURN_S_MIN: u64 = 10;
pub const SPEECH_MAX_TURN_S_MAX: u64 = 3_600;

const _: () = assert!(ESC_AGAIN_MS_MIN > 0);
const _: () = assert!(ESC_AGAIN_MS_DEFAULT >= ESC_AGAIN_MS_MIN);
const _: () = assert!(ESC_AGAIN_MS_DEFAULT <= ESC_AGAIN_MS_MAX);
const _: () = assert!(ESC_AGAIN_MS_MAX >= 3_000);
const _: () = assert!(TOAST_SCALE_MIN >= 1.0);
const _: () = assert!(TOAST_SCALE_MAX >= 10.0);
const _: () = assert!(SPEECH_PAUSE_MS_MIN > 0);
const _: () = assert!(SPEECH_PAUSE_MS_DEFAULT >= SPEECH_PAUSE_MS_MIN);
const _: () = assert!(SPEECH_PAUSE_MS_DEFAULT <= SPEECH_PAUSE_MS_MAX);
const _: () = assert!(SPEECH_PAUSE_MS_MAX >= SPEECH_PAUSE_MS_DEFAULT * 10);
const _: () = assert!(SPEECH_UNSPOKEN_S_MIN > 0);
const _: () = assert!(SPEECH_UNSPOKEN_S_DEFAULT >= SPEECH_UNSPOKEN_S_MIN);
const _: () = assert!(SPEECH_UNSPOKEN_S_DEFAULT <= SPEECH_UNSPOKEN_S_MAX);
const _: () = assert!(SPEECH_UNSPOKEN_S_MAX >= SPEECH_UNSPOKEN_S_DEFAULT * 10);
const _: () = assert!(SPEECH_MAX_TURN_S_MIN > 0);
const _: () = assert!(SPEECH_MAX_TURN_S_DEFAULT >= SPEECH_MAX_TURN_S_MIN);
const _: () = assert!(SPEECH_MAX_TURN_S_DEFAULT <= SPEECH_MAX_TURN_S_MAX);
const _: () = assert!(SPEECH_MAX_TURN_S_MAX >= SPEECH_MAX_TURN_S_DEFAULT * 10);

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum EscAgainPolicy {
    Window(Duration),
    Unlimited,
}

impl EscAgainPolicy {
    pub const DEFAULT_WINDOW: Duration = Duration::from_millis(ESC_AGAIN_MS_DEFAULT);
    pub const DEFAULT: Self = Self::Window(Self::DEFAULT_WINDOW);

    pub fn from_millis(millis: u64) -> Result<Self, String> {
        if (ESC_AGAIN_MS_MIN..=ESC_AGAIN_MS_MAX).contains(&millis) {
            Ok(Self::Window(Duration::from_millis(millis)))
        } else {
            Err(format!(
                "accessibility.esc_again_ms must be between {ESC_AGAIN_MS_MIN} and {ESC_AGAIN_MS_MAX}, or \"off\""
            ))
        }
    }

    #[must_use]
    pub fn allows(self, elapsed: Duration) -> bool {
        match self {
            Self::Window(limit) => elapsed <= limit,
            Self::Unlimited => true,
        }
    }
}

impl Default for EscAgainPolicy {
    fn default() -> Self {
        Self::DEFAULT
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct ToastScale {
    thousandths: u32,
}

impl ToastScale {
    pub const DEFAULT: Self = Self { thousandths: 1_000 };

    pub fn from_factor(factor: f64) -> Result<Self, String> {
        if !(TOAST_SCALE_MIN..=TOAST_SCALE_MAX).contains(&factor) {
            return Err(format!(
                "accessibility.toast_timeout_scale must be between {TOAST_SCALE_MIN} and {TOAST_SCALE_MAX}"
            ));
        }
        let thousandths = (factor * 1_000.0).round() as u32;
        assert!(
            thousandths >= Self::DEFAULT.thousandths,
            "a toast timeout scale never shortens a toast"
        );
        Ok(Self { thousandths })
    }

    #[must_use]
    pub fn duration(self, base: Duration) -> Duration {
        base * self.thousandths / 1_000
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ToastTiming {
    Auto(ToastScale),
    Off,
}

impl ToastTiming {
    pub const DEFAULT: Self = Self::Auto(ToastScale::DEFAULT);
}

impl Default for ToastTiming {
    fn default() -> Self {
        Self::DEFAULT
    }
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum DictationMode {
    #[default]
    Auto,
    Toggle,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum SpeechLimitUnit {
    Millis,
    Secs,
}

impl SpeechLimitUnit {
    const fn duration(self, amount: u64) -> Duration {
        match self {
            Self::Millis => Duration::from_millis(amount),
            Self::Secs => Duration::from_secs(amount),
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct SpeechLimitSpec {
    key: &'static str,
    min: u64,
    max: u64,
    unit: SpeechLimitUnit,
}

impl SpeechLimitSpec {
    fn validate(self, amount: u64) -> Result<Duration, String> {
        assert!(self.min > 0);
        assert!(self.min <= self.max);
        if (self.min..=self.max).contains(&amount) {
            let duration = self.unit.duration(amount);
            assert!(!duration.is_zero());
            Ok(duration)
        } else {
            Err(format!(
                "accessibility.{} must be between {} and {}, or \"off\"",
                self.key, self.min, self.max
            ))
        }
    }
}

const SPEECH_PAUSE_SPEC: SpeechLimitSpec = SpeechLimitSpec {
    key: "speech_pause_ms",
    min: SPEECH_PAUSE_MS_MIN,
    max: SPEECH_PAUSE_MS_MAX,
    unit: SpeechLimitUnit::Millis,
};

const SPEECH_UNSPOKEN_SPEC: SpeechLimitSpec = SpeechLimitSpec {
    key: "speech_unspoken_s",
    min: SPEECH_UNSPOKEN_S_MIN,
    max: SPEECH_UNSPOKEN_S_MAX,
    unit: SpeechLimitUnit::Secs,
};

const SPEECH_MAX_TURN_SPEC: SpeechLimitSpec = SpeechLimitSpec {
    key: "speech_max_turn_s",
    min: SPEECH_MAX_TURN_S_MIN,
    max: SPEECH_MAX_TURN_S_MAX,
    unit: SpeechLimitUnit::Secs,
};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct SpeechTiming {
    pause: Option<Duration>,
    unspoken: Option<Duration>,
    max_turn: Option<Duration>,
}

impl SpeechTiming {
    pub const DEFAULT: Self = Self {
        pause: Some(Duration::from_millis(SPEECH_PAUSE_MS_DEFAULT)),
        unspoken: Some(Duration::from_secs(SPEECH_UNSPOKEN_S_DEFAULT)),
        max_turn: Some(Duration::from_secs(SPEECH_MAX_TURN_S_DEFAULT)),
    };

    pub const OFF: Self = Self {
        pause: None,
        unspoken: None,
        max_turn: None,
    };

    pub fn with_pause_ms(mut self, pause_ms: Option<u64>) -> Result<Self, String> {
        self.pause = pause_ms
            .map(|amount| SPEECH_PAUSE_SPEC.validate(amount))
            .transpose()?;
        Ok(self)
    }

    pub fn with_unspoken_s(mut self, unspoken_s: Option<u64>) -> Result<Self, String> {
        self.unspoken = unspoken_s
            .map(|amount| SPEECH_UNSPOKEN_SPEC.validate(amount))
            .transpose()?;
        Ok(self)
    }

    pub fn with_max_turn_s(mut self, max_turn_s: Option<u64>) -> Result<Self, String> {
        self.max_turn = max_turn_s
            .map(|amount| SPEECH_MAX_TURN_SPEC.validate(amount))
            .transpose()?;
        Ok(self)
    }

    #[must_use]
    pub const fn pause(self) -> Option<Duration> {
        self.pause
    }

    #[must_use]
    pub const fn unspoken(self) -> Option<Duration> {
        self.unspoken
    }

    #[must_use]
    pub const fn max_turn(self) -> Option<Duration> {
        self.max_turn
    }
}

impl Default for SpeechTiming {
    fn default() -> Self {
        Self::DEFAULT
    }
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct AccessibilityConfig {
    pub esc_again: EscAgainPolicy,
    pub toast_timing: ToastTiming,
    pub reduced_motion: bool,
    pub dictation_mode: DictationMode,
    pub speech_timing: SpeechTiming,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Setting {
    Read(AccessibilityConfig),
    Invalid { warning: Said },
}

impl Setting {
    fn invalid(why: &str) -> Self {
        let warning = format!("lune uses default accessibility settings: {why}");
        let warning = Said::new(warning).expect("an invalid accessibility setting says why");
        Self::Invalid { warning }
    }

    #[must_use]
    pub fn config(&self) -> AccessibilityConfig {
        match self {
            Self::Read(config) => *config,
            Self::Invalid { .. } => AccessibilityConfig::default(),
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
        return Setting::Read(AccessibilityConfig::default());
    };
    match read_config_file(&path, OwnerPolicy::CurrentUserOrRoot) {
        Ok(Some(text)) => parse_config_toml(&text),
        Ok(None) => Setting::Read(AccessibilityConfig::default()),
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

fn read_settings(text: &str) -> Result<AccessibilityConfig, String> {
    let Ok(root) = text.parse::<toml::Table>() else {
        return Err("config.toml is not valid TOML".to_owned());
    };
    let Some(value) = root.get("accessibility") else {
        return Ok(AccessibilityConfig::default());
    };
    let Some(table) = value.as_table() else {
        return Err("[accessibility] must be a table".to_owned());
    };

    let mut esc_again = EscAgainPolicy::DEFAULT;
    let mut toast_scale = ToastScale::DEFAULT;
    let mut toast_auto_fade = true;
    let mut reduced_motion = false;
    let mut dictation_mode = DictationMode::Auto;
    let mut speech_timing = SpeechTiming::DEFAULT;

    for (key, value) in table {
        match key.as_str() {
            "esc_again_ms" => esc_again = parse_esc_again(value)?,
            "toast_timeout_scale" => toast_scale = parse_toast_scale(value)?,
            "toast_auto_fade" => toast_auto_fade = parse_flag(key, value)?,
            "reduced_motion" => reduced_motion = parse_flag(key, value)?,
            "dictation_mode" => dictation_mode = parse_dictation_mode(value)?,
            "speech_pause_ms" => {
                let amount = parse_speech_limit(SPEECH_PAUSE_SPEC, value)?;
                speech_timing = speech_timing.with_pause_ms(amount)?;
            }
            "speech_unspoken_s" => {
                let amount = parse_speech_limit(SPEECH_UNSPOKEN_SPEC, value)?;
                speech_timing = speech_timing.with_unspoken_s(amount)?;
            }
            "speech_max_turn_s" => {
                let amount = parse_speech_limit(SPEECH_MAX_TURN_SPEC, value)?;
                speech_timing = speech_timing.with_max_turn_s(amount)?;
            }
            other => return Err(format!("unknown setting accessibility.{other}")),
        }
    }

    let toast_timing = if toast_auto_fade {
        ToastTiming::Auto(toast_scale)
    } else {
        ToastTiming::Off
    };

    Ok(AccessibilityConfig {
        esc_again,
        toast_timing,
        reduced_motion,
        dictation_mode,
        speech_timing,
    })
}

fn parse_flag(key: &str, value: &Value) -> Result<bool, String> {
    value
        .as_bool()
        .ok_or_else(|| format!("accessibility.{key} must be a boolean"))
}

fn parse_esc_again(value: &Value) -> Result<EscAgainPolicy, String> {
    if let Some(word) = value.as_str() {
        return if word == "off" {
            Ok(EscAgainPolicy::Unlimited)
        } else {
            Err(format!(
                "accessibility.esc_again_ms must be between {ESC_AGAIN_MS_MIN} and {ESC_AGAIN_MS_MAX}, or \"off\""
            ))
        };
    }
    let Some(raw) = value.as_integer() else {
        return Err("accessibility.esc_again_ms must be an integer or \"off\"".to_owned());
    };
    match u64::try_from(raw) {
        Ok(millis) => EscAgainPolicy::from_millis(millis),
        Err(_) => Err(format!(
            "accessibility.esc_again_ms must be between {ESC_AGAIN_MS_MIN} and {ESC_AGAIN_MS_MAX}, or \"off\""
        )),
    }
}

fn parse_toast_scale(value: &Value) -> Result<ToastScale, String> {
    let scale = if let Some(raw) = value.as_float() {
        raw
    } else if let Some(raw) = value.as_integer() {
        raw as f64
    } else {
        return Err("accessibility.toast_timeout_scale must be a number".to_owned());
    };
    ToastScale::from_factor(scale)
}

fn parse_dictation_mode(value: &Value) -> Result<DictationMode, String> {
    match value.as_str() {
        Some("auto") => Ok(DictationMode::Auto),
        Some("toggle") => Ok(DictationMode::Toggle),
        _ => Err("accessibility.dictation_mode must be \"auto\" or \"toggle\"".to_owned()),
    }
}

fn parse_speech_limit(spec: SpeechLimitSpec, value: &Value) -> Result<Option<u64>, String> {
    assert!(spec.min > 0);
    assert!(spec.min <= spec.max);
    if let Some(word) = value.as_str() {
        return if word == "off" {
            Ok(None)
        } else {
            Err(format!(
                "accessibility.{} must be between {} and {}, or \"off\"",
                spec.key, spec.min, spec.max
            ))
        };
    }
    let Some(raw) = value.as_integer() else {
        return Err(format!(
            "accessibility.{} must be an integer or \"off\"",
            spec.key
        ));
    };
    u64::try_from(raw).map(Some).map_err(|_| {
        format!(
            "accessibility.{} must be between {} and {}, or \"off\"",
            spec.key, spec.min, spec.max
        )
    })
}

#[cfg(test)]
mod tests {
    use std::fs;
    use std::os::unix::fs::PermissionsExt as _;

    use super::*;

    #[test]
    fn missing_accessibility_section_uses_defaults() {
        assert_eq!(
            parse_config_toml(""),
            Setting::Read(AccessibilityConfig::default())
        );
        assert_eq!(
            parse_config_toml("[sleep]\nenabled = false\n"),
            Setting::Read(AccessibilityConfig::default())
        );
        assert_eq!(
            load_from(None),
            Setting::Read(AccessibilityConfig::default())
        );
    }

    #[test]
    fn valid_accessibility_settings_parse_cleanly() {
        let setting = parse_config_toml(
            "[accessibility]\nesc_again_ms = 3000\ntoast_timeout_scale = 10\nreduced_motion = true\n",
        );
        assert_eq!(setting.warning(), None);
        assert_eq!(
            setting.config(),
            AccessibilityConfig {
                esc_again: EscAgainPolicy::Window(Duration::from_millis(3_000)),
                toast_timing: ToastTiming::Auto(ToastScale::from_factor(10.0).unwrap()),
                reduced_motion: true,
                dictation_mode: DictationMode::Auto,
                speech_timing: SpeechTiming::DEFAULT,
            }
        );

        let unlimited =
            parse_config_toml("[accessibility]\nesc_again_ms = \"off\"\ntoast_auto_fade = false\n");
        assert_eq!(unlimited.warning(), None);
        assert_eq!(
            unlimited.config(),
            AccessibilityConfig {
                esc_again: EscAgainPolicy::Unlimited,
                toast_timing: ToastTiming::Off,
                reduced_motion: false,
                dictation_mode: DictationMode::Auto,
                speech_timing: SpeechTiming::DEFAULT,
            }
        );

        let speech = parse_config_toml(
            "[accessibility]\ndictation_mode = \"toggle\"\nspeech_pause_ms = 15000\nspeech_unspoken_s = 300\nspeech_max_turn_s = 3000\n",
        );
        assert_eq!(speech.warning(), None);
        assert_eq!(
            speech.config(),
            AccessibilityConfig {
                dictation_mode: DictationMode::Toggle,
                speech_timing: SpeechTiming {
                    pause: Some(Duration::from_secs(15)),
                    unspoken: Some(Duration::from_mins(5)),
                    max_turn: Some(Duration::from_mins(50)),
                },
                ..AccessibilityConfig::default()
            }
        );

        let speech_off = parse_config_toml(
            "[accessibility]\ndictation_mode = \"auto\"\nspeech_pause_ms = \"off\"\nspeech_unspoken_s = \"off\"\nspeech_max_turn_s = \"off\"\n",
        );
        assert_eq!(speech_off.warning(), None);
        assert_eq!(
            speech_off.config(),
            AccessibilityConfig {
                dictation_mode: DictationMode::Auto,
                speech_timing: SpeechTiming {
                    pause: None,
                    unspoken: None,
                    max_turn: None,
                },
                ..AccessibilityConfig::default()
            }
        );
    }

    #[test]
    fn boundary_values_are_accepted_and_out_of_range_values_warn() {
        let min = parse_config_toml(&format!(
            "[accessibility]\nesc_again_ms = {ESC_AGAIN_MS_MIN}\ntoast_timeout_scale = {TOAST_SCALE_MIN}\n"
        ));
        assert_eq!(min.warning(), None);
        assert_eq!(
            min.config().esc_again,
            EscAgainPolicy::Window(Duration::from_millis(ESC_AGAIN_MS_MIN))
        );
        assert_eq!(min.config().toast_timing, ToastTiming::DEFAULT);

        let max = parse_config_toml(&format!(
            "[accessibility]\nesc_again_ms = {ESC_AGAIN_MS_MAX}\ntoast_timeout_scale = {TOAST_SCALE_MAX}\n"
        ));
        assert_eq!(max.warning(), None);
        assert_eq!(
            max.config().esc_again,
            EscAgainPolicy::Window(Duration::from_millis(ESC_AGAIN_MS_MAX))
        );
        assert_eq!(
            max.config().toast_timing,
            ToastTiming::Auto(ToastScale::from_factor(TOAST_SCALE_MAX).unwrap())
        );

        let float_scale = parse_config_toml("[accessibility]\ntoast_timeout_scale = 2.5\n");
        assert_eq!(float_scale.warning(), None);
        let ToastTiming::Auto(scale) = float_scale.config().toast_timing else {
            panic!("a scaled toast still fades");
        };
        assert_eq!(
            scale.duration(Duration::from_secs(3)),
            Duration::from_millis(7_500)
        );

        let speech_min = parse_config_toml(&format!(
            "[accessibility]\nspeech_pause_ms = {SPEECH_PAUSE_MS_MIN}\nspeech_unspoken_s = {SPEECH_UNSPOKEN_S_MIN}\nspeech_max_turn_s = {SPEECH_MAX_TURN_S_MIN}\n"
        ));
        assert_eq!(speech_min.warning(), None);
        assert_eq!(
            speech_min.config().speech_timing,
            SpeechTiming {
                pause: Some(Duration::from_millis(SPEECH_PAUSE_MS_MIN)),
                unspoken: Some(Duration::from_secs(SPEECH_UNSPOKEN_S_MIN)),
                max_turn: Some(Duration::from_secs(SPEECH_MAX_TURN_S_MIN)),
            }
        );

        let speech_max = parse_config_toml(&format!(
            "[accessibility]\nspeech_pause_ms = {SPEECH_PAUSE_MS_MAX}\nspeech_unspoken_s = {SPEECH_UNSPOKEN_S_MAX}\nspeech_max_turn_s = {SPEECH_MAX_TURN_S_MAX}\n"
        ));
        assert_eq!(speech_max.warning(), None);
        assert_eq!(
            speech_max.config().speech_timing,
            SpeechTiming {
                pause: Some(Duration::from_millis(SPEECH_PAUSE_MS_MAX)),
                unspoken: Some(Duration::from_secs(SPEECH_UNSPOKEN_S_MAX)),
                max_turn: Some(Duration::from_secs(SPEECH_MAX_TURN_S_MAX)),
            }
        );

        for broken in [
            "accessibility = true\n",
            "[accessibility]\nesc_again_ms = 0\n",
            "[accessibility]\nesc_again_ms = -10\n",
            "[accessibility]\nesc_again_ms = 60001\n",
            "[accessibility]\nesc_again_ms = \"never\"\n",
            "[accessibility]\nesc_again_ms = true\n",
            "[accessibility]\ntoast_timeout_scale = 0.5\n",
            "[accessibility]\ntoast_timeout_scale = 0\n",
            "[accessibility]\ntoast_timeout_scale = -2.0\n",
            "[accessibility]\ntoast_timeout_scale = 100.1\n",
            "[accessibility]\ntoast_timeout_scale = nan\n",
            "[accessibility]\ntoast_timeout_scale = inf\n",
            "[accessibility]\ntoast_timeout_scale = \"10\"\n",
            "[accessibility]\ntoast_auto_fade = \"false\"\n",
            "[accessibility]\ntoast_timeout = \"off\"\n",
            "[accessibility]\nreduced_motion = \"yes\"\n",
            "[accessibility]\ndictation_mode = \"hold\"\n",
            "[accessibility]\ndictation_mode = true\n",
            "[accessibility]\nspeech_pause_ms = 249\n",
            "[accessibility]\nspeech_pause_ms = 60001\n",
            "[accessibility]\nspeech_pause_ms = -1\n",
            "[accessibility]\nspeech_pause_ms = \"never\"\n",
            "[accessibility]\nspeech_pause_ms = true\n",
            "[accessibility]\nspeech_unspoken_s = 0\n",
            "[accessibility]\nspeech_unspoken_s = 601\n",
            "[accessibility]\nspeech_unspoken_s = -1\n",
            "[accessibility]\nspeech_unspoken_s = \"never\"\n",
            "[accessibility]\nspeech_unspoken_s = true\n",
            "[accessibility]\nspeech_max_turn_s = 9\n",
            "[accessibility]\nspeech_max_turn_s = 3601\n",
            "[accessibility]\nspeech_max_turn_s = -1\n",
            "[accessibility]\nspeech_max_turn_s = \"never\"\n",
            "[accessibility]\nspeech_max_turn_s = true\n",
            "[accessibility]\nunknown_key = 1\n",
            "[accessibility\n",
        ] {
            let setting = parse_config_toml(broken);
            assert_eq!(setting.config(), AccessibilityConfig::default(), "{broken}");
            assert!(setting.warning().is_some(), "{broken}");
        }
    }

    #[test]
    fn warnings_do_not_copy_configuration_values_into_the_log() {
        for text in [
            "[accessibility]\nesc_again_ms = 'private'",
            "[accessibility]\ntoast_timeout_scale = { account = 'private' }",
            "[accessibility]\nreduced_motion = 'private'",
            "[accessibility]\nreduced_motion = 'private",
            "[accessibility]\ndictation_mode = 'private'",
            "[accessibility]\nspeech_pause_ms = 'private'",
            "[accessibility]\nspeech_unspoken_s = 'private'",
            "[accessibility]\nspeech_max_turn_s = 'private'",
        ] {
            let setting = parse_config_toml(text);
            let warning = setting.warning().expect("an invalid setting warns");
            assert!(!warning.contains("private"), "{warning}");
            assert_eq!(setting.config(), AccessibilityConfig::default());
        }
    }

    #[test]
    fn accessibility_settings_are_read_from_config_file() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("config.toml");
        assert_eq!(
            load_from(Some(path.clone())),
            Setting::Read(AccessibilityConfig::default())
        );
        fs::write(
            &path,
            "[accessibility]\nesc_again_ms = 3000\ntoast_timeout_scale = 10.0\nreduced_motion = true\n",
        )
        .unwrap();
        fs::set_permissions(&path, fs::Permissions::from_mode(0o600)).unwrap();
        let loaded = load_from(Some(path));
        assert_eq!(loaded.warning(), None);
        assert_eq!(
            loaded.config(),
            AccessibilityConfig {
                esc_again: EscAgainPolicy::Window(Duration::from_millis(3_000)),
                toast_timing: ToastTiming::Auto(ToastScale::from_factor(10.0).unwrap()),
                reduced_motion: true,
                dictation_mode: DictationMode::Auto,
                speech_timing: SpeechTiming::DEFAULT,
            }
        );
    }

    #[test]
    fn esc_again_policy_checks_elapsed_duration() {
        let window = EscAgainPolicy::Window(Duration::from_millis(3_000));
        assert!(window.allows(Duration::from_millis(300)));
        assert!(window.allows(Duration::from_millis(3_000)));
        assert!(!window.allows(Duration::from_millis(3_001)));

        assert!(EscAgainPolicy::Unlimited.allows(Duration::from_secs(3_600)));
    }

    #[test]
    fn speech_timing_builders_enforce_bounds() {
        assert_eq!(SpeechTiming::OFF.pause(), None);
        assert_eq!(SpeechTiming::OFF.unspoken(), None);
        assert_eq!(SpeechTiming::OFF.max_turn(), None);

        let timing = SpeechTiming::DEFAULT
            .with_pause_ms(Some(SPEECH_PAUSE_MS_MIN))
            .expect("min pause is valid")
            .with_unspoken_s(Some(SPEECH_UNSPOKEN_S_MAX))
            .expect("max unspoken is valid")
            .with_max_turn_s(None)
            .expect("unlimited turn is valid");
        assert_eq!(
            timing.pause(),
            Some(Duration::from_millis(SPEECH_PAUSE_MS_MIN))
        );
        assert_eq!(
            timing.unspoken(),
            Some(Duration::from_secs(SPEECH_UNSPOKEN_S_MAX))
        );
        assert_eq!(timing.max_turn(), None);

        assert!(SpeechTiming::DEFAULT.with_pause_ms(Some(0)).is_err());
        assert!(
            SpeechTiming::DEFAULT
                .with_pause_ms(Some(SPEECH_PAUSE_MS_MIN - 1))
                .is_err()
        );
        assert!(
            SpeechTiming::DEFAULT
                .with_pause_ms(Some(SPEECH_PAUSE_MS_MAX + 1))
                .is_err()
        );
        assert!(SpeechTiming::DEFAULT.with_unspoken_s(Some(0)).is_err());
        assert!(
            SpeechTiming::DEFAULT
                .with_unspoken_s(Some(SPEECH_UNSPOKEN_S_MAX + 1))
                .is_err()
        );
        assert!(
            SpeechTiming::DEFAULT
                .with_max_turn_s(Some(SPEECH_MAX_TURN_S_MIN - 1))
                .is_err()
        );
        assert!(
            SpeechTiming::DEFAULT
                .with_max_turn_s(Some(SPEECH_MAX_TURN_S_MAX + 1))
                .is_err()
        );
    }
}

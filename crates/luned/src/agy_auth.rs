use std::collections::BTreeMap;
use std::env;
use std::fmt;
use std::fs::File;
use std::io::{ErrorKind, Read as _};
use std::path::{Path, PathBuf};
use std::process::{Command, ExitStatus};
use std::time::Duration;

use lune_protocol::env::{MUX_RESERVED_ENV_NAMES, MuxEnv, MuxEnvVar};
use lune_protocol::program_resume::ShellKind;
use lune_protocol::{MUX_ENV_NAME_BYTES_MAX, MUX_ENV_VALUE_BYTES_MAX, MUX_ENV_VARS_MAX};
use serde_json::Value;

use crate::agy::{SETTINGS_BYTES_MAX, SETTINGS_FILE};
use crate::{agy, log, program, shells};

pub const GEMINI_API_KEY: &str = "GEMINI_API_KEY";

pub const GOOGLE_GEMINI_BASE_URL: &str = "GOOGLE_GEMINI_BASE_URL";

pub const AGY_ADC_AUTH: &str = "AGY_ADC_AUTH";

pub const GOOGLE_CLOUD_QUOTA_PROJECT: &str = "GOOGLE_CLOUD_QUOTA_PROJECT";

pub const GOOGLE_CLOUD_LOCATION: &str = "GOOGLE_CLOUD_LOCATION";

pub const GOOGLE_APPLICATION_CREDENTIALS: &str = "GOOGLE_APPLICATION_CREDENTIALS";

#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub enum AuthEnvVar {
    GeminiApiKey,
    GoogleGeminiBaseUrl,
    AgyAdcAuth,
    GoogleCloudQuotaProject,
    GoogleCloudLocation,
    GoogleApplicationCredentials,
}

impl AuthEnvVar {
    pub const ALL: [AuthEnvVar; 6] = [
        AuthEnvVar::GeminiApiKey,
        AuthEnvVar::GoogleGeminiBaseUrl,
        AuthEnvVar::AgyAdcAuth,
        AuthEnvVar::GoogleCloudQuotaProject,
        AuthEnvVar::GoogleCloudLocation,
        AuthEnvVar::GoogleApplicationCredentials,
    ];

    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            AuthEnvVar::GeminiApiKey => GEMINI_API_KEY,
            AuthEnvVar::GoogleGeminiBaseUrl => GOOGLE_GEMINI_BASE_URL,
            AuthEnvVar::AgyAdcAuth => AGY_ADC_AUTH,
            AuthEnvVar::GoogleCloudQuotaProject => GOOGLE_CLOUD_QUOTA_PROJECT,
            AuthEnvVar::GoogleCloudLocation => GOOGLE_CLOUD_LOCATION,
            AuthEnvVar::GoogleApplicationCredentials => GOOGLE_APPLICATION_CREDENTIALS,
        }
    }

    #[must_use]
    pub fn parse_name(name: &str) -> Option<AuthEnvVar> {
        match name {
            GEMINI_API_KEY => Some(AuthEnvVar::GeminiApiKey),
            GOOGLE_GEMINI_BASE_URL => Some(AuthEnvVar::GoogleGeminiBaseUrl),
            AGY_ADC_AUTH => Some(AuthEnvVar::AgyAdcAuth),
            GOOGLE_CLOUD_QUOTA_PROJECT => Some(AuthEnvVar::GoogleCloudQuotaProject),
            GOOGLE_CLOUD_LOCATION => Some(AuthEnvVar::GoogleCloudLocation),
            GOOGLE_APPLICATION_CREDENTIALS => Some(AuthEnvVar::GoogleApplicationCredentials),
            _ => None,
        }
    }
}

#[derive(Clone, PartialEq, Eq)]
pub struct AuthEnvValue(String);

impl AuthEnvValue {
    #[must_use]
    pub fn parse(value: String) -> Option<AuthEnvValue> {
        if value.trim().is_empty() {
            return None;
        }
        if value.len() > MUX_ENV_VALUE_BYTES_MAX {
            return None;
        }
        if value.contains('\0') {
            return None;
        }
        Some(AuthEnvValue(value))
    }

    #[must_use]
    pub fn as_str(&self) -> &str {
        &self.0
    }
}

impl fmt::Debug for AuthEnvValue {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("<redacted>")
    }
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct AuthEnv(BTreeMap<AuthEnvVar, AuthEnvValue>);

impl AuthEnv {
    #[must_use]
    pub fn contains(&self, var: AuthEnvVar) -> bool {
        self.0.contains_key(&var)
    }

    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.0.is_empty()
    }

    pub fn insert_if_absent(&mut self, var: AuthEnvVar, value: AuthEnvValue) {
        self.0.entry(var).or_insert(value);
    }

    fn merge_missing(&mut self, other: AuthEnv) {
        for (var, value) in other.0 {
            self.0.entry(var).or_insert(value);
        }
    }

    #[must_use]
    pub fn into_mux_env(self) -> MuxEnv {
        let mut out = MuxEnv::new();
        for (var, value) in self.0 {
            let entry = MuxEnvVar::parse(var.as_str(), value.0)
                .expect("AuthEnvVar and AuthEnvValue satisfy MuxEnvVar invariants");
            out.try_push(entry)
                .expect("AuthEnv has unique keys within MUX_ENV_VARS_MAX");
        }
        out
    }
}

const SHELL_PROBE_TIMEOUT: Duration = Duration::from_secs(15);

const PROBE_STDOUT_BYTES_MAX: u64 = 256 * 1024;

const PROBE_RECORDS_MAX: usize = 64;

const PROBE_SENTINEL_TEXT: &str = "__LUNE_AGY_ENV_V1__";

const PROBE_SENTINEL: &[u8] = b"__LUNE_AGY_ENV_V1__\0";

const AUTH_ERROR_MARKERS: [&str; 10] = [
    "authentication failed or timed out",
    "gemini_api_key environment variable is not set",
    "api_key_invalid",
    "api key not valid",
    "you are not logged into antigravity",
    "authentication required",
    "authentication timed out",
    "secret keyring is locked",
    "status: unauthenticated",
    "\"status\":\"unauthenticated\"",
];

const fn bytes_eq(left: &[u8], right: &[u8]) -> bool {
    if left.len() != right.len() {
        return false;
    }
    let mut index = 0;
    while index < left.len() {
        if left[index] != right[index] {
            return false;
        }
        index += 1;
    }
    true
}

const _: () = assert!(SETTINGS_BYTES_MAX > 0);
const _: () = assert!(SHELL_PROBE_TIMEOUT.as_secs() > 0);
const _: () = assert!(PROBE_STDOUT_BYTES_MAX > 0);
const _: () = assert!(PROBE_STDOUT_BYTES_MAX <= program::SAID_MAX);
const _: () = assert!(PROBE_RECORDS_MAX >= AuthEnvVar::ALL.len());
const _: () = assert!(AuthEnvVar::ALL.len() <= MUX_ENV_VARS_MAX);
const _: () = assert!(PROBE_SENTINEL.len() == PROBE_SENTINEL_TEXT.len() + 1);
const _: () = assert!(PROBE_SENTINEL[PROBE_SENTINEL_TEXT.len()] == 0);
const _: () = {
    let mut name_index = 0;
    while name_index < AuthEnvVar::ALL.len() {
        let bytes = AuthEnvVar::ALL[name_index].as_str().as_bytes();
        assert!(matches!(bytes, [_, ..]));
        assert!(bytes.len() <= MUX_ENV_NAME_BYTES_MAX);
        let mut byte_index = 0;
        while byte_index < bytes.len() {
            let byte = bytes[byte_index];
            assert!(
                byte.is_ascii_uppercase() || byte.is_ascii_digit() || byte == b'_',
                "shell-interpolated env names must be POSIX identifier bytes"
            );
            byte_index += 1;
        }
        let mut reserved_index = 0;
        while reserved_index < MUX_RESERVED_ENV_NAMES.len() {
            assert!(
                !bytes_eq(bytes, MUX_RESERVED_ENV_NAMES[reserved_index].as_bytes()),
                "auth env names must not collide with lune-mux reserved names"
            );
            reserved_index += 1;
        }
        name_index += 1;
    }
};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ModelProvider {
    Default,
    Gemini,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum SettingsReadError {
    Io { path: PathBuf, message: String },
    TooLarge { path: PathBuf },
    InvalidJson { path: PathBuf, message: String },
    NotObject { path: PathBuf },
    InvalidModelProvider { path: PathBuf },
}

impl fmt::Display for SettingsReadError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            SettingsReadError::Io { path, message } => {
                write!(f, "could not read {}: {message}", path.display())
            }
            SettingsReadError::TooLarge { path } => {
                write!(f, "{} exceeds {SETTINGS_BYTES_MAX} bytes", path.display())
            }
            SettingsReadError::InvalidJson { path, message } => {
                write!(f, "could not parse {}: {message}", path.display())
            }
            SettingsReadError::NotObject { path } => {
                write!(f, "{} root is not a JSON object", path.display())
            }
            SettingsReadError::InvalidModelProvider { path } => {
                write!(f, "{} has a non-string modelProvider", path.display())
            }
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum AuthResolution {
    Ready(AuthEnv),
    MissingGeminiApiKey { partial: AuthEnv, why: String },
    UnreadableSettings { partial: AuthEnv, why: String },
}

impl AuthResolution {
    pub fn into_step_env(self) -> Result<MuxEnv, String> {
        match self {
            AuthResolution::Ready(env) => Ok(env.into_mux_env()),
            AuthResolution::MissingGeminiApiKey { why, .. }
            | AuthResolution::UnreadableSettings { why, .. } => Err(why),
        }
    }

    #[must_use]
    pub fn into_take_over(self) -> (MuxEnv, Option<String>) {
        match self {
            AuthResolution::Ready(env) => (env.into_mux_env(), None),
            AuthResolution::MissingGeminiApiKey { partial, why }
            | AuthResolution::UnreadableSettings { partial, why } => {
                (partial.into_mux_env(), Some(why))
            }
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
enum ProbeOutcome {
    Probed(AuthEnv),
    UnsupportedShell,
    TimedOut { shell: String, secs: u64 },
    Failed { shell: String, why: String },
}

pub fn read_model_provider(agy_dir: &Path) -> Result<ModelProvider, SettingsReadError> {
    assert_ne!(agy_dir.as_os_str(), "");
    let path = agy_dir.join(SETTINGS_FILE);
    let file = match File::open(&path) {
        Ok(file) => file,
        Err(error) if error.kind() == ErrorKind::NotFound => return Ok(ModelProvider::Default),
        Err(error) => {
            return Err(SettingsReadError::Io {
                path,
                message: error.to_string(),
            });
        }
    };
    let mut bytes = Vec::new();
    if let Err(error) = file.take(SETTINGS_BYTES_MAX + 1).read_to_end(&mut bytes) {
        return Err(SettingsReadError::Io {
            path,
            message: error.to_string(),
        });
    }
    if bytes.len() as u64 > SETTINGS_BYTES_MAX {
        return Err(SettingsReadError::TooLarge { path });
    }
    if std::str::from_utf8(&bytes).is_ok_and(|text| text.trim().is_empty()) {
        return Ok(ModelProvider::Default);
    }
    let value = match serde_json::from_slice::<Value>(&bytes) {
        Ok(value) => value,
        Err(error) => {
            return Err(SettingsReadError::InvalidJson {
                path,
                message: error.to_string(),
            });
        }
    };
    let Value::Object(map) = value else {
        return Err(SettingsReadError::NotObject { path });
    };
    match map.get("modelProvider") {
        Some(Value::String(provider)) if provider == "gemini" => Ok(ModelProvider::Gemini),
        None | Some(Value::Null | Value::String(_)) => Ok(ModelProvider::Default),
        Some(_) => Err(SettingsReadError::InvalidModelProvider { path }),
    }
}

pub fn resolve_for_step() -> Result<MuxEnv, String> {
    resolve_for_take_over().into_step_env()
}

#[must_use]
pub fn resolve_for_take_over() -> AuthResolution {
    let agy_dir = agy::folder();
    let shell = shells::your_shell();
    resolve_with_outcome(
        agy_dir.as_ref().map(crate::transcripts::Folder::as_path),
        |var| env::var(var.as_str()).ok(),
        || probe_shell_env(&shell),
    )
}

#[must_use]
pub fn is_auth_error(text: &str) -> bool {
    let lower = text.to_ascii_lowercase();
    AUTH_ERROR_MARKERS
        .iter()
        .any(|marker| lower.contains(marker))
}

fn resolve_with_outcome(
    agy_dir: Option<&Path>,
    get_env: impl Fn(AuthEnvVar) -> Option<String>,
    probe_shell: impl FnOnce() -> ProbeOutcome,
) -> AuthResolution {
    let mut entries = collect_process_env(get_env);
    let provider = match agy_dir {
        Some(dir) => match read_model_provider(dir) {
            Ok(provider) => provider,
            Err(error) => {
                let why = error.to_string();
                log::say(&format!("agy auth: {why}"));
                return AuthResolution::UnreadableSettings {
                    partial: entries,
                    why,
                };
            }
        },
        None => ModelProvider::Default,
    };
    if provider != ModelProvider::Gemini {
        return AuthResolution::Ready(entries);
    }
    if entries.contains(AuthEnvVar::GeminiApiKey) {
        return AuthResolution::Ready(entries);
    }
    let probe = probe_shell();
    if let ProbeOutcome::Probed(probed) = probe {
        entries.merge_missing(probed);
        if entries.contains(AuthEnvVar::GeminiApiKey) {
            return AuthResolution::Ready(entries);
        }
        return AuthResolution::MissingGeminiApiKey {
            partial: entries,
            why: "agy has modelProvider set to \"gemini\" in settings.json, but GEMINI_API_KEY is \
                  not set"
                .to_owned(),
        };
    }
    let why = match probe {
        ProbeOutcome::Probed(_) => unreachable!("handled above"),
        ProbeOutcome::UnsupportedShell => {
            "agy has modelProvider set to \"gemini\" in settings.json, GEMINI_API_KEY is not in \
             luned's environment, and the user's shell does not support env probing"
                .to_owned()
        }
        ProbeOutcome::TimedOut { shell, secs } => format!(
            "agy has modelProvider set to \"gemini\" in settings.json, GEMINI_API_KEY is not in \
             luned's environment, and probing {shell} timed out after {secs}s"
        ),
        ProbeOutcome::Failed { shell, why } => format!(
            "agy has modelProvider set to \"gemini\" in settings.json, GEMINI_API_KEY is not in \
             luned's environment, and probing {shell} failed: {why}"
        ),
    };
    AuthResolution::MissingGeminiApiKey {
        partial: entries,
        why,
    }
}

fn collect_process_env(get_env: impl Fn(AuthEnvVar) -> Option<String>) -> AuthEnv {
    let mut entries = AuthEnv::default();
    for var in AuthEnvVar::ALL {
        let Some(raw) = get_env(var) else {
            continue;
        };
        if let Some(value) = AuthEnvValue::parse(raw) {
            entries.insert_if_absent(var, value);
        }
    }
    entries
}

fn probe_shell_env(shell: &shells::Shell) -> ProbeOutcome {
    let Some(kind) = shell.resume_kind() else {
        return ProbeOutcome::UnsupportedShell;
    };
    let mut command = build_probe_command(shell.as_str(), kind);
    match program::run_alone_up_to(&mut command, SHELL_PROBE_TIMEOUT, PROBE_STDOUT_BYTES_MAX) {
        Ok(program::Ran::Ended {
            status,
            stdout,
            stderr,
        }) => interpret_probe_result(shell.as_str(), status, &stdout, &stderr),
        Ok(program::Ran::Stuck) => {
            log::say(&format!(
                "agy auth: {} did not answer env probe within {}s",
                shell.as_str(),
                SHELL_PROBE_TIMEOUT.as_secs()
            ));
            ProbeOutcome::TimedOut {
                shell: shell.as_str().to_owned(),
                secs: SHELL_PROBE_TIMEOUT.as_secs(),
            }
        }
        Err(error) => {
            log::say(&format!(
                "agy auth: {} env probe could not run: {error}",
                shell.as_str()
            ));
            ProbeOutcome::Failed {
                shell: shell.as_str().to_owned(),
                why: error.to_string(),
            }
        }
    }
}

fn interpret_probe_result(
    shell_path: &str,
    status: ExitStatus,
    stdout: &[u8],
    stderr: &[u8],
) -> ProbeOutcome {
    assert_ne!(shell_path, "");
    let first_stderr = String::from_utf8_lossy(stderr)
        .lines()
        .map(str::trim)
        .find(|line| !line.is_empty())
        .map(str::to_owned);
    if !status.success() {
        match &first_stderr {
            Some(line) => log::say(&format!(
                "agy auth: {shell_path} env probe exited with {status}: {line}"
            )),
            None => log::say(&format!(
                "agy auth: {shell_path} env probe exited with {status}"
            )),
        }
    }
    if let Some(entries) = parse_probe_output(stdout) {
        return ProbeOutcome::Probed(entries);
    }
    let why = match (status.success(), first_stderr) {
        (false, Some(line)) => format!("exited with {status}: {line}"),
        (false, None) => format!("exited with {status}"),
        (true, Some(line)) => {
            let why = format!("exited without printing env probe output: {line}");
            log::say(&format!("agy auth: {shell_path} env probe {why}"));
            why
        }
        (true, None) => {
            let why = "exited without printing env probe output".to_owned();
            log::say(&format!("agy auth: {shell_path} env probe {why}"));
            why
        }
    };
    ProbeOutcome::Failed {
        shell: shell_path.to_owned(),
        why,
    }
}

fn build_probe_command(shell_path: &str, kind: ShellKind) -> Command {
    assert_ne!(shell_path, "");
    let snippet = probe_snippet(kind);
    let mut command = Command::new(shell_path);
    match kind {
        ShellKind::Nushell => {
            command.args(["-l", "-c", &snippet]);
        }
        ShellKind::Bash | ShellKind::Zsh | ShellKind::Posix | ShellKind::Fish => {
            command.args(["-i", "-c", &snippet]);
        }
    }
    command
}

fn probe_snippet(kind: ShellKind) -> String {
    let names = AuthEnvVar::ALL.map(AuthEnvVar::as_str).join(" ");
    match kind {
        ShellKind::Bash | ShellKind::Zsh | ShellKind::Posix => format!(
            "printf '{PROBE_SENTINEL_TEXT}\\0'\n\
             for __lune_k in {names}; do\n\
               eval \"__lune_v=\\${{$__lune_k:-}}\"\n\
               if [ -n \"$__lune_v\" ]; then\n\
                 printf '%s=%s\\0' \"$__lune_k\" \"$__lune_v\"\n\
               fi\n\
             done\n\
             printf '{PROBE_SENTINEL_TEXT}\\0'"
        ),
        ShellKind::Fish => format!(
            "printf '{PROBE_SENTINEL_TEXT}\\0'\n\
             for __lune_k in {names}\n\
               if set -q $__lune_k\n\
                 set -l __lune_v \"$$__lune_k\"\n\
                 if test -n \"$__lune_v\"\n\
                   printf '%s=%s\\0' \"$__lune_k\" \"$__lune_v\"\n\
                 end\n\
               end\n\
             end\n\
             printf '{PROBE_SENTINEL_TEXT}\\0'"
        ),
        ShellKind::Nushell => format!(
            "print -n \"{PROBE_SENTINEL_TEXT}\\u{{0}}\"; \
             for k in [{names}] {{ \
               let v = (try {{ $env | get $k }} catch {{ \"\" }}); \
               if ($v | is-not-empty) {{ print -n $\"($k)=($v)\\u{{0}}\" }} \
             }}; \
             print -n \"{PROBE_SENTINEL_TEXT}\\u{{0}}\""
        ),
    }
}

fn find_subslice(haystack: &[u8], needle: &[u8]) -> Option<usize> {
    assert_ne!(needle, b"");
    assert!(haystack.len() as u64 <= PROBE_STDOUT_BYTES_MAX);
    haystack
        .windows(needle.len())
        .position(|window| window == needle)
}

fn parse_probe_output(stdout: &[u8]) -> Option<AuthEnv> {
    assert!(stdout.len() as u64 <= PROBE_STDOUT_BYTES_MAX);
    let start = find_subslice(stdout, PROBE_SENTINEL)?;
    let rest = &stdout[start + PROBE_SENTINEL.len()..];
    let end = find_subslice(rest, PROBE_SENTINEL)?;
    let body = &rest[..end];
    let mut entries = AuthEnv::default();
    for record in body.split(|&byte| byte == 0).take(PROBE_RECORDS_MAX) {
        let Ok(text) = std::str::from_utf8(record) else {
            continue;
        };
        let Some((name, raw_value)) = text.split_once('=') else {
            continue;
        };
        let Some(var) = AuthEnvVar::parse_name(name) else {
            continue;
        };
        let Some(value) = AuthEnvValue::parse(raw_value.to_owned()) else {
            continue;
        };
        entries.insert_if_absent(var, value);
    }
    Some(entries)
}

#[cfg(test)]
mod tests {
    use std::ffi::OsStr;
    use std::fs;
    use std::os::unix::process::ExitStatusExt as _;
    use std::path::PathBuf;

    use serde_json::json;

    use super::*;

    fn auth_env(pairs: &[(AuthEnvVar, &str)]) -> AuthEnv {
        let mut env = AuthEnv::default();
        for &(var, value) in pairs {
            env.insert_if_absent(var, AuthEnvValue::parse(value.to_owned()).unwrap());
        }
        env
    }

    fn resolve_with(
        agy_dir: Option<&Path>,
        get_env: impl Fn(AuthEnvVar) -> Option<String>,
        probe_shell: impl FnOnce() -> ProbeOutcome,
    ) -> Result<MuxEnv, String> {
        resolve_with_outcome(agy_dir, get_env, probe_shell).into_step_env()
    }

    #[test]
    fn read_model_provider_distinguishes_default_gemini_and_corrupt_settings() {
        let dir = tempfile::tempdir().unwrap();
        assert_eq!(read_model_provider(dir.path()), Ok(ModelProvider::Default));

        fs::write(
            dir.path().join(SETTINGS_FILE),
            json!({ "modelProvider": "gemini" }).to_string(),
        )
        .unwrap();
        assert_eq!(read_model_provider(dir.path()), Ok(ModelProvider::Gemini));

        for other in ["", "GEMINI", "vertex", "oauth"] {
            fs::write(
                dir.path().join(SETTINGS_FILE),
                json!({ "modelProvider": other }).to_string(),
            )
            .unwrap();
            assert_eq!(
                read_model_provider(dir.path()),
                Ok(ModelProvider::Default),
                "provider {other:?}"
            );
        }

        fs::write(
            dir.path().join(SETTINGS_FILE),
            json!({ "modelProvider": null }).to_string(),
        )
        .unwrap();
        assert_eq!(read_model_provider(dir.path()), Ok(ModelProvider::Default));

        fs::write(
            dir.path().join(SETTINGS_FILE),
            json!({ "modelProvider": 42 }).to_string(),
        )
        .unwrap();
        assert!(matches!(
            read_model_provider(dir.path()),
            Err(SettingsReadError::InvalidModelProvider { .. })
        ));

        fs::write(dir.path().join(SETTINGS_FILE), "[]").unwrap();
        assert!(matches!(
            read_model_provider(dir.path()),
            Err(SettingsReadError::NotObject { .. })
        ));

        for empty in ["", "   \n\t  "] {
            fs::write(dir.path().join(SETTINGS_FILE), empty).unwrap();
            assert_eq!(
                read_model_provider(dir.path()),
                Ok(ModelProvider::Default),
                "empty settings {empty:?}"
            );
        }

        fs::write(dir.path().join(SETTINGS_FILE), "not-json").unwrap();
        assert!(matches!(
            read_model_provider(dir.path()),
            Err(SettingsReadError::InvalidJson { .. })
        ));
    }

    #[test]
    fn resolve_uses_process_env_without_probing_shell() {
        let dir = tempfile::tempdir().unwrap();
        fs::write(
            dir.path().join(SETTINGS_FILE),
            json!({ "modelProvider": "gemini" }).to_string(),
        )
        .unwrap();
        let resolved = resolve_with(
            Some(dir.path()),
            |var| match var {
                AuthEnvVar::GeminiApiKey => Some("key-from-env".to_owned()),
                AuthEnvVar::GoogleGeminiBaseUrl => Some("https://example.test".to_owned()),
                _ => None,
            },
            || panic!("shell must not be probed when GEMINI_API_KEY is already in env"),
        )
        .unwrap();
        assert_eq!(
            resolved,
            auth_env(&[
                (AuthEnvVar::GeminiApiKey, "key-from-env"),
                (AuthEnvVar::GoogleGeminiBaseUrl, "https://example.test"),
            ])
            .into_mux_env()
        );
    }

    #[test]
    fn resolve_falls_back_to_shell_probe_and_reports_probe_and_settings_errors_honestly() {
        let dir = tempfile::tempdir().unwrap();
        fs::write(
            dir.path().join(SETTINGS_FILE),
            json!({ "modelProvider": "gemini" }).to_string(),
        )
        .unwrap();
        let from_shell = resolve_with(
            Some(dir.path()),
            |_| None,
            || {
                ProbeOutcome::Probed(auth_env(&[
                    (AuthEnvVar::GeminiApiKey, "key-from-shell"),
                    (AuthEnvVar::GoogleGeminiBaseUrl, "http://127.0.0.1:8080"),
                ]))
            },
        )
        .unwrap();
        assert_eq!(
            from_shell,
            auth_env(&[
                (AuthEnvVar::GeminiApiKey, "key-from-shell"),
                (AuthEnvVar::GoogleGeminiBaseUrl, "http://127.0.0.1:8080"),
            ])
            .into_mux_env()
        );

        let missing = resolve_with(
            Some(dir.path()),
            |_| None,
            || ProbeOutcome::Probed(AuthEnv::default()),
        )
        .unwrap_err();
        assert!(missing.contains("modelProvider"), "{missing}");
        assert!(missing.contains("GEMINI_API_KEY"), "{missing}");

        let timed_out = resolve_with(
            Some(dir.path()),
            |_| None,
            || ProbeOutcome::TimedOut {
                shell: "/bin/zsh".to_owned(),
                secs: 3,
            },
        )
        .unwrap_err();
        assert!(timed_out.contains("timed out after 3s"), "{timed_out}");
        assert!(timed_out.contains("/bin/zsh"), "{timed_out}");

        fs::write(dir.path().join(SETTINGS_FILE), "not-json").unwrap();
        let corrupt = resolve_with_outcome(
            Some(dir.path()),
            |var| match var {
                AuthEnvVar::GoogleGeminiBaseUrl => Some("http://127.0.0.1:8080".to_owned()),
                _ => None,
            },
            || panic!("corrupt settings must not silently probe shell"),
        );
        assert!(matches!(
            corrupt,
            AuthResolution::UnreadableSettings { ref why, .. } if why.contains("could not parse")
        ));
        let (env, warning) = corrupt.into_take_over();
        assert_eq!(
            env,
            auth_env(&[(AuthEnvVar::GoogleGeminiBaseUrl, "http://127.0.0.1:8080")]).into_mux_env()
        );
        assert!(warning.is_some());
    }

    #[test]
    fn resolve_with_outcome_preserves_other_entries_when_key_is_missing() {
        let dir = tempfile::tempdir().unwrap();
        fs::write(
            dir.path().join(SETTINGS_FILE),
            json!({ "modelProvider": "gemini" }).to_string(),
        )
        .unwrap();
        let outcome = resolve_with_outcome(
            Some(dir.path()),
            |var| match var {
                AuthEnvVar::GoogleGeminiBaseUrl => Some("http://127.0.0.1:8080".to_owned()),
                _ => None,
            },
            || ProbeOutcome::Probed(AuthEnv::default()),
        );
        let AuthResolution::MissingGeminiApiKey {
            ref partial,
            ref why,
        } = outcome
        else {
            panic!("expected missing gemini key: {outcome:?}");
        };
        assert!(!partial.contains(AuthEnvVar::GeminiApiKey));
        assert!(why.contains("GEMINI_API_KEY"), "{why}");
        let (env, warning) = outcome.into_take_over();
        assert_eq!(
            env,
            auth_env(&[(AuthEnvVar::GoogleGeminiBaseUrl, "http://127.0.0.1:8080")]).into_mux_env()
        );
        assert!(
            warning
                .as_deref()
                .is_some_and(|w| w.contains("GEMINI_API_KEY"))
        );
    }

    #[test]
    fn resolve_does_not_probe_or_fail_for_default_provider() {
        let dir = tempfile::tempdir().unwrap();
        let resolved = resolve_with(
            Some(dir.path()),
            |_| None,
            || panic!("default provider must not probe shell"),
        )
        .unwrap();
        assert_eq!(resolved, MuxEnv::new());
    }

    #[test]
    fn parse_probe_output_ignores_noise_and_filters_to_allowlist() {
        let mut raw = Vec::new();
        raw.extend_from_slice(b"Welcome to shell\n");
        raw.extend_from_slice(PROBE_SENTINEL);
        raw.extend_from_slice(b"GEMINI_API_KEY=secret-1\0");
        raw.extend_from_slice(b"UNRELATED_VAR=ignored\0");
        raw.extend_from_slice(b"GOOGLE_GEMINI_BASE_URL=http://localhost:1234\0");
        raw.extend_from_slice(b"GEMINI_API_KEY=duplicate-ignored\0");
        raw.extend_from_slice(b"AGY_ADC_AUTH=   \0");
        raw.extend_from_slice(PROBE_SENTINEL);
        raw.extend_from_slice(b"trailing noise\n");

        let parsed = parse_probe_output(&raw).unwrap();
        assert_eq!(
            parsed,
            auth_env(&[
                (AuthEnvVar::GeminiApiKey, "secret-1"),
                (AuthEnvVar::GoogleGeminiBaseUrl, "http://localhost:1234"),
            ])
        );
        assert!(!format!("{parsed:?}").contains("secret-1"));
        assert_eq!(parse_probe_output(b"no sentinel at all"), None);
        assert_eq!(parse_probe_output(PROBE_SENTINEL), None);
    }

    #[test]
    fn parse_probe_output_stops_after_record_bound() {
        let mut raw = Vec::new();
        raw.extend_from_slice(PROBE_SENTINEL);
        for _ in 0..PROBE_RECORDS_MAX {
            raw.extend_from_slice(b"NOISE=1\0");
        }
        raw.extend_from_slice(b"GEMINI_API_KEY=past-bound\0");
        raw.extend_from_slice(PROBE_SENTINEL);

        assert_eq!(parse_probe_output(&raw), Some(AuthEnv::default()));
    }

    #[test]
    fn interpret_probe_result_reports_failed_or_unframed_exits_honestly() {
        let ok = ExitStatus::from_raw(0);
        let err = ExitStatus::from_raw(1 << 8);

        let failed_nonzero =
            interpret_probe_result("/bin/zsh", err, b"", b"  .zshrc:12: parse error  \n");
        assert!(matches!(
            failed_nonzero,
            ProbeOutcome::Failed { ref shell, ref why }
                if shell == "/bin/zsh" && why.contains("parse error")
        ));

        let failed_unframed = interpret_probe_result("/bin/bash", ok, b"banner only\n", b"");
        assert!(matches!(
            failed_unframed,
            ProbeOutcome::Failed { ref shell, ref why }
                if shell == "/bin/bash" && why.contains("without printing env probe output")
        ));

        let mut framed = Vec::new();
        framed.extend_from_slice(PROBE_SENTINEL);
        framed.extend_from_slice(b"GEMINI_API_KEY=framed-key\0");
        framed.extend_from_slice(PROBE_SENTINEL);
        assert_eq!(
            interpret_probe_result("/bin/bash", ok, &framed, b""),
            ProbeOutcome::Probed(auth_env(&[(AuthEnvVar::GeminiApiKey, "framed-key")]))
        );
    }

    #[test]
    fn probe_snippets_cover_every_auth_env_name_and_sentinel() {
        for kind in [
            ShellKind::Bash,
            ShellKind::Zsh,
            ShellKind::Posix,
            ShellKind::Fish,
            ShellKind::Nushell,
        ] {
            let snippet = probe_snippet(kind);
            assert!(snippet.contains(PROBE_SENTINEL_TEXT), "{kind:?}");
            for var in AuthEnvVar::ALL {
                assert!(
                    snippet.contains(var.as_str()),
                    "{kind:?} missing {}",
                    var.as_str()
                );
            }
            let command = build_probe_command("/bin/shell", kind);
            let args: Vec<&OsStr> = command.get_args().collect();
            let expected_flag = match kind {
                ShellKind::Nushell => "-l",
                ShellKind::Bash | ShellKind::Zsh | ShellKind::Posix | ShellKind::Fish => "-i",
            };
            assert_eq!(
                args,
                [
                    OsStr::new(expected_flag),
                    OsStr::new("-c"),
                    OsStr::new(&snippet)
                ],
                "{kind:?}"
            );
        }
    }

    #[test]
    fn probe_reads_key_from_real_bash_profile() {
        let Some(bash) = [
            "/bin/bash",
            "/usr/bin/bash",
            "/run/current-system/sw/bin/bash",
        ]
        .into_iter()
        .map(PathBuf::from)
        .find(|path| path.is_file()) else {
            return;
        };
        let home = tempfile::tempdir().unwrap();
        fs::write(
            home.path().join(".bashrc"),
            "echo noisy-banner\nexport GEMINI_API_KEY='bash-profile-key'\n\
             export GOOGLE_GEMINI_BASE_URL='http://127.0.0.1:7777'\n",
        )
        .unwrap();
        let mut command = build_probe_command(bash.to_str().unwrap(), ShellKind::Bash);
        command
            .env("HOME", home.path())
            .env_remove(GEMINI_API_KEY)
            .env_remove(GOOGLE_GEMINI_BASE_URL);
        let program::Ran::Ended { stdout, .. } =
            program::run_alone_up_to(&mut command, SHELL_PROBE_TIMEOUT, PROBE_STDOUT_BYTES_MAX)
                .unwrap()
        else {
            panic!("bash probe timed out");
        };
        let parsed = parse_probe_output(&stdout).unwrap();
        assert_eq!(
            parsed,
            auth_env(&[
                (AuthEnvVar::GeminiApiKey, "bash-profile-key"),
                (AuthEnvVar::GoogleGeminiBaseUrl, "http://127.0.0.1:7777"),
            ])
        );
    }

    #[test]
    fn is_auth_error_matches_known_agy_auth_failures_only() {
        for auth in [
            "authentication failed or timed out",
            "modelProvider is set to \"gemini\" in settings.json, but the GEMINI_API_KEY environment variable is not set.",
            "agent executor error: Error 400, Message: API key not valid. Please pass a valid API key., reason:API_KEY_INVALID",
            "You are not logged into Antigravity.",
            "Authentication required. Please visit the URL to log in:",
            "Error: failed to retrieve token: secret keyring is locked",
        ] {
            assert!(is_auth_error(auth), "expected auth match: {auth}");
        }
        for other in [
            "cargo test failed with exit status 101",
            "merge conflict in src/main.rs",
            "agy ended without a result record (0 lines did not parse)",
            "git push rejected (non-fast-forward)",
        ] {
            assert!(!is_auth_error(other), "unexpected auth match: {other}");
        }
    }
}

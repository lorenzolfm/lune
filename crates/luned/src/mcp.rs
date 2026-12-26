use std::collections::{BTreeMap, BTreeSet};
use std::ffi::{OsStr, OsString};
use std::fmt;
use std::fs::{self, File, OpenOptions};
use std::io::ErrorKind;
use std::os::unix::fs::OpenOptionsExt as _;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};

use lune_domain::agent::Harness;
use serde::{Deserialize, Serialize, Serializer};
use serde_json::{Map as JsonMap, Value as JsonValue};
use toml::Value;

use crate::config_file::{
    CONFIG_BYTES_MAX, ConfigStamp, OwnerPolicy, config_path, read_config_file,
    read_config_file_with_stamp,
};
use crate::log;
use crate::state::{self, PrivateFileSpec, WriteDurability};

const SERVERS_MAX: usize = 64;
const PROJECTS_MAX: usize = 128;
const ARGS_MAX: usize = 64;
const MAP_ENTRIES_MAX: usize = 64;
const HARNESS_LIST_MAX: usize = 16;
const NAME_BYTES_MAX: usize = 128;
const EXPANDED_VALUE_BYTES_MAX: usize = 16 * 1024;
const EPHEMERAL_CONFIG_BYTES_MAX: usize = 4 * 1024 * 1024;
const MCP_DIR: &str = "mcp";
const PRIVATE_FILE_MODE: u32 = 0o600;
const EPHEMERAL_FILE_SPEC: PrivateFileSpec =
    PrivateFileSpec::new("ephemeral mcp config", ".mcp", EPHEMERAL_CONFIG_BYTES_MAX);
const CONFIG_TOML_SPEC: PrivateFileSpec =
    PrivateFileSpec::new("mcp config", ".config", CONFIG_BYTES_MAX);

const _: () = assert!(SERVERS_MAX > 0);
const _: () = assert!(PROJECTS_MAX > 0);
const _: () = assert!(ARGS_MAX > 0);
const _: () = assert!(MAP_ENTRIES_MAX > 0);
const _: () = assert!(HARNESS_LIST_MAX >= Harness::ALL.len());
const _: () = assert!(NAME_BYTES_MAX > 0);
const _: () = assert!(EXPANDED_VALUE_BYTES_MAX > 0);

static ARTIFACT_SEQ: AtomicU64 = AtomicU64::new(1);

const fn harness_index(harness: Harness) -> usize {
    match harness {
        Harness::ClaudeCode => 0,
        Harness::Pi => 1,
        Harness::Antigravity => 2,
        Harness::Codex => 3,
    }
}

const _: () = {
    let mut index = 0;
    while index < Harness::ALL.len() {
        assert!(harness_index(Harness::ALL[index]) == index);
        index += 1;
    }
};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum LaunchInjection {
    Supported,
    Unsupported { why: &'static str },
}

#[must_use]
pub const fn launch_injection(harness: Harness) -> LaunchInjection {
    match harness {
        Harness::ClaudeCode | Harness::Codex => LaunchInjection::Supported,
        Harness::Antigravity => LaunchInjection::Unsupported {
            why: "agy has no per-launch MCP flag (--settings rejects mcpServers); configure ~/.gemini/config/mcp_config.json instead",
        },
        Harness::Pi => LaunchInjection::Unsupported {
            why: "pi has no per-launch MCP flag; configure ~/.pi/agent/mcp.json or .pi/mcp.json instead",
        },
    }
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct HarnessSet([bool; Harness::ALL.len()]);

impl HarnessSet {
    #[must_use]
    pub const fn new() -> Self {
        Self([false; Harness::ALL.len()])
    }

    pub fn insert(&mut self, harness: Harness) {
        let index = harness_index(harness);
        assert!(index < self.0.len());
        self.0[index] = true;
    }

    #[must_use]
    pub const fn contains(&self, harness: Harness) -> bool {
        self.0[harness_index(harness)]
    }

    #[must_use]
    pub fn is_empty(&self) -> bool {
        !self.0.iter().any(|&set| set)
    }

    #[must_use]
    pub fn to_names(&self) -> Vec<String> {
        let names: Vec<String> = Harness::ALL
            .into_iter()
            .filter(|&harness| self.contains(harness))
            .map(|harness| harness.program().to_owned())
            .collect();
        assert!(names.len() <= Harness::ALL.len());
        names
    }
}

impl Serialize for HarnessSet {
    fn serialize<S: Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        let mut map = BTreeMap::new();
        for harness in Harness::ALL {
            map.insert(harness.program(), self.contains(harness));
        }
        assert_eq!(map.len(), Harness::ALL.len());
        map.serialize(serializer)
    }
}

#[derive(Clone, Debug, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize)]
#[serde(transparent)]
pub struct ServerName(String);

impl ServerName {
    pub fn parse(raw: &str) -> Result<Self, String> {
        if raw.is_empty() {
            return Err("server name must not be empty".to_owned());
        }
        if raw.len() > NAME_BYTES_MAX {
            return Err(format!("server name exceeds {NAME_BYTES_MAX} bytes"));
        }
        if raw.starts_with('-') {
            return Err("server name must not start with '-'".to_owned());
        }
        let allowed = |byte: u8| byte.is_ascii_alphanumeric() || matches!(byte, b'-' | b'_' | b'.');
        if !raw.bytes().all(allowed) {
            return Err(format!(
                "server name {raw:?} contains disallowed characters; use ASCII letters, digits, or -_."
            ));
        }
        let parsed = Self(raw.to_owned());
        assert_ne!(parsed.0, "");
        assert!(parsed.0.len() <= NAME_BYTES_MAX);
        Ok(parsed)
    }

    #[must_use]
    pub fn as_str(&self) -> &str {
        &self.0
    }
}

impl fmt::Display for ServerName {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.0)
    }
}

#[derive(Clone, Debug, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize)]
#[serde(transparent)]
pub struct ProjectName(String);

impl ProjectName {
    pub fn parse(raw: &str) -> Result<Self, String> {
        if raw.trim().is_empty() || raw.trim() != raw {
            return Err(
                "project name must be non-empty without leading or trailing whitespace".to_owned(),
            );
        }
        if raw.len() > NAME_BYTES_MAX {
            return Err(format!("project name exceeds {NAME_BYTES_MAX} bytes"));
        }
        if raw.bytes().any(|byte| byte.is_ascii_control()) {
            return Err("project name must not contain control characters".to_owned());
        }
        let parsed = Self(raw.to_owned());
        assert_ne!(parsed.0, "");
        assert!(parsed.0.len() <= NAME_BYTES_MAX);
        Ok(parsed)
    }

    #[must_use]
    pub fn as_str(&self) -> &str {
        &self.0
    }
}

impl fmt::Display for ProjectName {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.0)
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
#[serde(transparent)]
pub struct ServerCommand(String);

impl ServerCommand {
    pub fn parse(raw: &str) -> Result<Self, String> {
        if raw.trim().is_empty() || raw.trim() != raw {
            return Err(
                "command must be non-empty without leading or trailing whitespace".to_owned(),
            );
        }
        if raw.bytes().any(|byte| byte.is_ascii_control()) {
            return Err("command must not contain control characters".to_owned());
        }
        let parsed = Self(raw.to_owned());
        assert_ne!(parsed.0, "");
        Ok(parsed)
    }

    #[must_use]
    pub fn as_str(&self) -> &str {
        &self.0
    }
}

impl fmt::Display for ServerCommand {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.0)
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
#[serde(transparent)]
pub struct ServerUrl(String);

impl ServerUrl {
    pub fn parse(raw: &str) -> Result<Self, String> {
        if raw.trim() != raw || raw.is_empty() {
            return Err("url must be non-empty without leading or trailing whitespace".to_owned());
        }
        let rest = raw
            .strip_prefix("https://")
            .or_else(|| raw.strip_prefix("http://"))
            .ok_or_else(|| "url must start with http:// or https://".to_owned())?;
        if rest.is_empty() {
            return Err("url must include a host after scheme".to_owned());
        }
        if raw
            .bytes()
            .any(|byte| byte.is_ascii_control() || byte == b' ')
        {
            return Err("url must not contain spaces or control characters".to_owned());
        }
        let parsed = Self(raw.to_owned());
        assert!(parsed.0.starts_with("http://") || parsed.0.starts_with("https://"));
        Ok(parsed)
    }

    #[must_use]
    pub fn as_str(&self) -> &str {
        &self.0
    }
}

impl fmt::Display for ServerUrl {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.0)
    }
}

fn validate_env_map(env: &BTreeMap<String, String>) -> Result<(), String> {
    if env.len() > MAP_ENTRIES_MAX {
        return Err(format!("env exceeds {MAP_ENTRIES_MAX} entries"));
    }
    for (key, value) in env {
        if key.is_empty() || key.trim() != key {
            return Err(format!("env key {key:?} must not be empty or padded"));
        }
        if key
            .bytes()
            .any(|byte| byte == b'=' || byte == 0 || byte.is_ascii_control())
        {
            return Err(format!("env key {key:?} contains disallowed characters"));
        }
        if value.bytes().any(|byte| byte == 0) {
            return Err(format!("env value for {key:?} must not contain NUL bytes"));
        }
    }
    assert!(env.len() <= MAP_ENTRIES_MAX);
    Ok(())
}

fn validate_headers_map(headers: &BTreeMap<String, String>) -> Result<(), String> {
    if headers.len() > MAP_ENTRIES_MAX {
        return Err(format!("headers exceeds {MAP_ENTRIES_MAX} entries"));
    }
    for (key, value) in headers {
        if key.is_empty() || key.trim() != key {
            return Err(format!("header name {key:?} must not be empty or padded"));
        }
        if key
            .bytes()
            .any(|byte| byte == b':' || byte == b' ' || byte.is_ascii_control())
        {
            return Err(format!(
                "header name {key:?} contains disallowed characters"
            ));
        }
        if value.bytes().any(|byte| matches!(byte, b'\r' | b'\n' | 0)) {
            return Err(format!(
                "header value for {key:?} must not contain CR, LF, or NUL"
            ));
        }
    }
    assert!(headers.len() <= MAP_ENTRIES_MAX);
    Ok(())
}

fn validate_args_list(args: &[String]) -> Result<(), String> {
    if args.len() > ARGS_MAX {
        return Err(format!("args exceeds {ARGS_MAX} entries"));
    }
    for arg in args {
        if arg.bytes().any(|byte| byte == 0) {
            return Err("arg must not contain NUL bytes".to_owned());
        }
    }
    assert!(args.len() <= ARGS_MAX);
    Ok(())
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
#[serde(tag = "transport", rename_all = "lowercase")]
pub enum McpTransport {
    Stdio {
        command: ServerCommand,
        #[serde(default, skip_serializing_if = "Vec::is_empty")]
        args: Vec<String>,
        #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
        env: BTreeMap<String, String>,
    },
    Http {
        url: ServerUrl,
        #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
        headers: BTreeMap<String, String>,
    },
}

impl McpTransport {
    pub fn stdio(
        command: ServerCommand,
        args: Vec<String>,
        env: BTreeMap<String, String>,
    ) -> Result<Self, String> {
        validate_args_list(&args)?;
        validate_env_map(&env)?;
        assert!(args.len() <= ARGS_MAX);
        assert!(env.len() <= MAP_ENTRIES_MAX);
        Ok(Self::Stdio { command, args, env })
    }

    pub fn http(url: ServerUrl, headers: BTreeMap<String, String>) -> Result<Self, String> {
        validate_headers_map(&headers)?;
        assert!(headers.len() <= MAP_ENTRIES_MAX);
        Ok(Self::Http { url, headers })
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct McpServerConfig {
    pub transport: McpTransport,
    pub enabled: Option<bool>,
    pub allow: Option<HarnessSet>,
    pub deny: HarnessSet,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct McpDefaults {
    pub enabled: bool,
    pub allow_harnesses: Option<HarnessSet>,
    pub deny_harnesses: HarnessSet,
    pub enable: BTreeSet<ServerName>,
    pub disable: BTreeSet<ServerName>,
}

impl Default for McpDefaults {
    fn default() -> Self {
        Self {
            enabled: true,
            allow_harnesses: None,
            deny_harnesses: HarnessSet::new(),
            enable: BTreeSet::new(),
            disable: BTreeSet::new(),
        }
    }
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub enum TransportOverride {
    #[default]
    None,
    Stdio {
        command: Option<ServerCommand>,
        args: Option<Vec<String>>,
        env: Option<BTreeMap<String, String>>,
    },
    Http {
        url: Option<ServerUrl>,
        headers: Option<BTreeMap<String, String>>,
    },
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct ProjectServerOverride {
    pub enabled: Option<bool>,
    pub transport: TransportOverride,
    pub allow: Option<HarnessSet>,
    pub deny: Option<HarnessSet>,
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct ProjectMcpRules {
    pub enable: BTreeSet<ServerName>,
    pub disable: BTreeSet<ServerName>,
    pub servers: BTreeMap<ServerName, ProjectServerOverride>,
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct McpRegistry {
    pub defaults: McpDefaults,
    pub servers: BTreeMap<ServerName, McpServerConfig>,
    pub projects: BTreeMap<ProjectName, ProjectMcpRules>,
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct LoadedMcp {
    pub registry: McpRegistry,
    pub warnings: Vec<String>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct StampedMcp {
    pub loaded: LoadedMcp,
    pub stamp: Option<ConfigStamp>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum ResolutionSource {
    Global,
    Project(ProjectName),
}

impl fmt::Display for ResolutionSource {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Global => f.write_str("global"),
            Self::Project(project) => write!(f, "project:{project}"),
        }
    }
}

impl Serialize for ResolutionSource {
    fn serialize<S: Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        serializer.serialize_str(&self.to_string())
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
pub struct ResolvedServer {
    pub name: ServerName,
    pub source: ResolutionSource,
    pub enabled: bool,
    pub harnesses: HarnessSet,
    #[serde(flatten)]
    pub transport: McpTransport,
}

#[derive(Debug, PartialEq, Eq)]
pub struct EphemeralFile(PathBuf);

impl EphemeralFile {
    #[must_use]
    pub fn path(&self) -> &Path {
        &self.0
    }
}

impl Drop for EphemeralFile {
    fn drop(&mut self) {
        if let Err(error) = fs::remove_file(&self.0)
            && error.kind() != ErrorKind::NotFound
        {
            log::say(&format!(
                "mcp: could not remove {}: {error}",
                self.0.display()
            ));
        }
    }
}

#[derive(Debug, Default, PartialEq, Eq)]
pub struct PreparedMcp {
    pub args: Vec<String>,
    pub artifact: Option<EphemeralFile>,
    pub skipped: Vec<SkippedServer>,
    pub unsupported: Option<String>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SkippedServer {
    pub name: ServerName,
    pub reason: String,
}

#[derive(Clone, Default, PartialEq, Eq)]
pub struct EnvMap(BTreeMap<String, String>);

pub type EnvLookup<'a> = dyn Fn(&str) -> Option<String> + 'a;

impl fmt::Debug for EnvMap {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("EnvMap")
            .field("len", &self.0.len())
            .finish()
    }
}

impl EnvMap {
    #[must_use]
    pub fn from_entries(entries: &[OsString]) -> Self {
        let mut map = BTreeMap::new();
        for entry in entries {
            let Some(text) = entry.to_str() else {
                continue;
            };
            let Some((key, value)) = text.split_once('=') else {
                continue;
            };
            if !key.is_empty() {
                map.insert(key.to_owned(), value.to_owned());
            }
        }
        Self(map)
    }

    #[must_use]
    pub fn lookup(&self, name: &str) -> Option<String> {
        self.0.get(name).cloned()
    }
}

#[must_use]
pub fn read_process_env(pid: u32) -> Option<EnvMap> {
    let entries = crate::process::environ(pid).ok()?;
    Some(EnvMap::from_entries(&entries))
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum PreflightSeverity {
    Error,
    Warning,
}

#[expect(
    clippy::ref_option,
    clippy::trivially_copy_pass_by_ref,
    reason = "serde hands a serialize_with function a reference to its field"
)]
fn serialize_harness<S: Serializer>(
    harness: &Option<Harness>,
    serializer: S,
) -> Result<S::Ok, S::Error> {
    harness.map(Harness::program).serialize(serializer)
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
pub struct PreflightIssue {
    pub server: ServerName,
    #[serde(
        skip_serializing_if = "Option::is_none",
        serialize_with = "serialize_harness"
    )]
    pub harness: Option<Harness>,
    pub severity: PreflightSeverity,
    pub message: String,
    pub hint: String,
}

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize)]
pub struct PreflightReport {
    pub server_count: usize,
    pub enabled_count: usize,
    pub daemon_env_checked: bool,
    pub issues: Vec<PreflightIssue>,
}

impl PreflightReport {
    #[must_use]
    pub fn has_errors(&self) -> bool {
        self.issues
            .iter()
            .any(|issue| issue.severity == PreflightSeverity::Error)
    }

    #[must_use]
    pub fn error_count(&self) -> usize {
        self.issues
            .iter()
            .filter(|issue| issue.severity == PreflightSeverity::Error)
            .count()
    }

    #[must_use]
    pub fn warning_count(&self) -> usize {
        self.issues
            .iter()
            .filter(|issue| issue.severity == PreflightSeverity::Warning)
            .count()
    }
}

#[must_use]
pub fn skipped_warning(harness: Harness, skipped: &[SkippedServer]) -> Option<String> {
    assert!(skipped.len() <= SERVERS_MAX);
    let opens = format!("{} opens without", harness.program());
    match skipped {
        [] => None,
        [SkippedServer { name, reason }] => Some(format!("{opens} MCP server {name}: {reason}")),
        many => {
            let each: Vec<String> = many
                .iter()
                .map(|SkippedServer { name, reason }| format!("{name} ({reason})"))
                .collect();
            Some(format!(
                "{opens} {} MCP servers: {}",
                many.len(),
                each.join(", ")
            ))
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ToggleMode {
    Enable,
    Disable,
    Flip,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ImportSource {
    Claude,
    Codex,
    All,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ImportOrigin {
    Claude,
    Codex,
}

impl fmt::Display for ImportOrigin {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Claude => f.write_str("claude"),
            Self::Codex => f.write_str("codex"),
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct DiscoveredServer {
    pub name: ServerName,
    pub origin: ImportOrigin,
    pub config: McpServerConfig,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ImportDisposition {
    Imported,
    SkippedExisting,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ImportRecord {
    pub name: ServerName,
    pub origin: ImportOrigin,
    pub disposition: ImportDisposition,
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct ImportSummary {
    pub records: Vec<ImportRecord>,
    pub imported_count: usize,
    pub skipped_count: usize,
}

#[must_use]
pub fn default_config_path() -> Option<PathBuf> {
    config_path()
}

#[must_use]
pub fn load_from(path: &Path) -> LoadedMcp {
    match load_from_with_stamp(path) {
        Ok(stamped) => stamped.loaded,
        Err(why) => LoadedMcp {
            registry: McpRegistry::default(),
            warnings: vec![why],
        },
    }
}

pub fn load_from_with_stamp(path: &Path) -> Result<StampedMcp, String> {
    match read_config_file_with_stamp(path, OwnerPolicy::CurrentUserOrRoot) {
        Ok(Some(read)) => Ok(StampedMcp {
            loaded: parse(&read.content),
            stamp: Some(read.stamp),
        }),
        Ok(None) => Ok(StampedMcp {
            loaded: LoadedMcp::default(),
            stamp: None,
        }),
        Err(failed) => Err(failed.error.format_with_path(path)),
    }
}

fn parse_harness_set(keys: &[String], context: &str) -> Result<HarnessSet, String> {
    if keys.len() > HARNESS_LIST_MAX {
        return Err(format!("{context}: exceeds {HARNESS_LIST_MAX} entries"));
    }
    let mut set = HarnessSet::new();
    for key in keys {
        let Some(harness) = Harness::from_config_key(key) else {
            return Err(format!(
                "{context}: unknown harness {key:?}; expected claude, pi, agy, or codex"
            ));
        };
        set.insert(harness);
    }
    Ok(set)
}

fn parse_server_name_set(
    names: Vec<String>,
    context: &str,
) -> Result<BTreeSet<ServerName>, String> {
    if names.len() > SERVERS_MAX {
        return Err(format!("{context}: exceeds {SERVERS_MAX} entries"));
    }
    let mut set = BTreeSet::new();
    for raw in names {
        let name = ServerName::parse(&raw).map_err(|why| format!("{context}: {why}"))?;
        set.insert(name);
    }
    assert!(set.len() <= SERVERS_MAX);
    Ok(set)
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct RawMcpDefaults {
    enabled: Option<bool>,
    allow_harnesses: Option<Vec<String>>,
    deny_harnesses: Option<Vec<String>>,
    enable: Option<Vec<String>>,
    disable: Option<Vec<String>>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct RawMcpServer {
    command: Option<String>,
    args: Option<Vec<String>>,
    env: Option<BTreeMap<String, String>>,
    url: Option<String>,
    headers: Option<BTreeMap<String, String>>,
    enabled: Option<bool>,
    allow: Option<Vec<String>>,
    deny: Option<Vec<String>>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct RawProjectServerOverride {
    enabled: Option<bool>,
    command: Option<String>,
    args: Option<Vec<String>>,
    env: Option<BTreeMap<String, String>>,
    url: Option<String>,
    headers: Option<BTreeMap<String, String>>,
    allow: Option<Vec<String>>,
    deny: Option<Vec<String>>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct RawProjectMcp {
    enable: Option<Vec<String>>,
    disable: Option<Vec<String>>,
    servers: Option<BTreeMap<String, RawProjectServerOverride>>,
}

#[must_use]
pub fn parse(content: &str) -> LoadedMcp {
    let table: toml::Table = match toml::from_str(content) {
        Ok(table) => table,
        Err(error) => {
            return LoadedMcp {
                registry: McpRegistry::default(),
                warnings: vec![format!("it did not parse: {error}")],
            };
        }
    };
    parse_table(&table)
}

fn parse_table(table: &toml::Table) -> LoadedMcp {
    let mut loaded = LoadedMcp::default();
    let Some(mcp_val) = table.get("mcp") else {
        return loaded;
    };
    let Some(mcp) = mcp_val.as_table() else {
        loaded.warnings.push("[mcp] must be a table".to_owned());
        return loaded;
    };
    for key in mcp.keys() {
        if !matches!(key.as_str(), "defaults" | "servers" | "projects") {
            loaded.warnings.push(format!(
                "mcp.{key}: unknown section; expected defaults, servers, or projects"
            ));
        }
    }
    if let Some(defaults_val) = mcp.get("defaults") {
        match parse_defaults(defaults_val, &mut loaded.warnings) {
            Ok(defaults) => loaded.registry.defaults = defaults,
            Err(why) => loaded.warnings.push(format!("mcp.defaults: {why}")),
        }
    }
    if let Some(servers_val) = mcp.get("servers") {
        parse_servers_table(servers_val, &mut loaded);
    }
    if let Some(projects_val) = mcp.get("projects") {
        parse_projects_table(projects_val, &mut loaded);
    }
    validate_registry_cross_references(&mut loaded);
    assert!(loaded.registry.servers.len() <= SERVERS_MAX);
    assert!(loaded.registry.projects.len() <= PROJECTS_MAX);
    loaded
}

fn parse_defaults(value: &Value, warnings: &mut Vec<String>) -> Result<McpDefaults, String> {
    let raw: RawMcpDefaults = value
        .clone()
        .try_into()
        .map_err(|error: toml::de::Error| error.to_string())?;
    let allow_harnesses = raw
        .allow_harnesses
        .as_deref()
        .map(|keys| parse_harness_set(keys, "allow_harnesses"))
        .transpose()?;
    let deny_harnesses = raw
        .deny_harnesses
        .as_deref()
        .map(|keys| parse_harness_set(keys, "deny_harnesses"))
        .transpose()?
        .unwrap_or_default();
    let enable = parse_server_name_set(raw.enable.unwrap_or_default(), "enable")?;
    let disable = parse_server_name_set(raw.disable.unwrap_or_default(), "disable")?;
    for name in enable.intersection(&disable) {
        warnings.push(format!(
            "mcp.defaults: server {name} appears in both enable and disable; disable wins"
        ));
    }
    Ok(McpDefaults {
        enabled: raw.enabled.unwrap_or(true),
        allow_harnesses,
        deny_harnesses,
        enable,
        disable,
    })
}

fn parse_servers_table(value: &Value, loaded: &mut LoadedMcp) {
    let Some(servers) = value.as_table() else {
        loaded
            .warnings
            .push("[mcp.servers] must be a table keyed by server name".to_owned());
        return;
    };
    if servers.len() > SERVERS_MAX {
        loaded.warnings.push(format!(
            "[mcp.servers] has more than {SERVERS_MAX} entries, so none of them apply"
        ));
        return;
    }
    for (raw_name, server_val) in servers {
        let name = match ServerName::parse(raw_name) {
            Ok(name) => name,
            Err(why) => {
                loaded
                    .warnings
                    .push(format!("mcp.servers.{raw_name}: {why}"));
                continue;
            }
        };
        match parse_server(server_val) {
            Ok(config) => {
                loaded.registry.servers.insert(name, config);
            }
            Err(why) => {
                loaded.warnings.push(format!("mcp.servers.{name}: {why}"));
            }
        }
    }
    assert!(loaded.registry.servers.len() <= SERVERS_MAX);
}

fn parse_server(value: &Value) -> Result<McpServerConfig, String> {
    let raw: RawMcpServer = value
        .clone()
        .try_into()
        .map_err(|error: toml::de::Error| error.to_string())?;
    let has_stdio = raw.command.is_some() || raw.args.is_some() || raw.env.is_some();
    let has_http = raw.url.is_some() || raw.headers.is_some();
    let transport = match (raw.command, raw.url) {
        (Some(command), None) if !has_http => {
            let command = ServerCommand::parse(&command)?;
            let args = raw.args.unwrap_or_default();
            let env = raw.env.unwrap_or_default();
            McpTransport::stdio(command, args, env)?
        }
        (None, Some(url)) if !has_stdio => {
            let url = ServerUrl::parse(&url)?;
            let headers = raw.headers.unwrap_or_default();
            McpTransport::http(url, headers)?
        }
        (Some(_), Some(_)) => {
            return Err("server cannot specify both command and url".to_owned());
        }
        _ if has_stdio && has_http => {
            return Err(
                "server cannot mix stdio (command/args/env) and http (url/headers) fields"
                    .to_owned(),
            );
        }
        _ => {
            return Err("server must specify either command (stdio) or url (http)".to_owned());
        }
    };
    let allow = raw
        .allow
        .as_deref()
        .map(|keys| parse_harness_set(keys, "allow"))
        .transpose()?;
    let deny = raw
        .deny
        .as_deref()
        .map(|keys| parse_harness_set(keys, "deny"))
        .transpose()?
        .unwrap_or_default();
    Ok(McpServerConfig {
        transport,
        enabled: raw.enabled,
        allow,
        deny,
    })
}

fn parse_projects_table(value: &Value, loaded: &mut LoadedMcp) {
    let Some(projects) = value.as_table() else {
        loaded
            .warnings
            .push("[mcp.projects] must be a table keyed by project name".to_owned());
        return;
    };
    if projects.len() > PROJECTS_MAX {
        loaded.warnings.push(format!(
            "[mcp.projects] has more than {PROJECTS_MAX} entries, so none of them apply"
        ));
        return;
    }
    for (raw_project, project_val) in projects {
        let project = match ProjectName::parse(raw_project) {
            Ok(project) => project,
            Err(why) => {
                loaded
                    .warnings
                    .push(format!("mcp.projects.{raw_project:?}: {why}"));
                continue;
            }
        };
        match parse_project_rules(&project, project_val, &mut loaded.warnings) {
            Ok(rules) => {
                loaded.registry.projects.insert(project, rules);
            }
            Err(why) => {
                loaded
                    .warnings
                    .push(format!("mcp.projects.{project}: {why}"));
            }
        }
    }
    assert!(loaded.registry.projects.len() <= PROJECTS_MAX);
}

fn parse_project_rules(
    project: &ProjectName,
    value: &Value,
    warnings: &mut Vec<String>,
) -> Result<ProjectMcpRules, String> {
    let raw: RawProjectMcp = value
        .clone()
        .try_into()
        .map_err(|error: toml::de::Error| error.to_string())?;
    let enable = parse_server_name_set(raw.enable.unwrap_or_default(), "enable")?;
    let disable = parse_server_name_set(raw.disable.unwrap_or_default(), "disable")?;
    for name in enable.intersection(&disable) {
        warnings.push(format!(
            "mcp.projects.{project}: server {name} appears in both enable and disable; disable wins"
        ));
    }
    let raw_servers = raw.servers.unwrap_or_default();
    if raw_servers.len() > SERVERS_MAX {
        return Err(format!("servers exceeds {SERVERS_MAX} entries"));
    }
    let mut servers = BTreeMap::new();
    for (raw_name, server_override) in raw_servers {
        let name = ServerName::parse(&raw_name)?;
        let has_stdio = server_override.command.is_some()
            || server_override.args.is_some()
            || server_override.env.is_some();
        let has_http = server_override.url.is_some() || server_override.headers.is_some();
        if has_stdio && has_http {
            return Err(format!(
                "servers.{name}: cannot mix stdio (command/args/env) and http (url/headers) override fields"
            ));
        }
        let transport = if has_stdio {
            let command = server_override
                .command
                .as_deref()
                .map(ServerCommand::parse)
                .transpose()?;
            if let Some(args) = &server_override.args {
                validate_args_list(args)?;
            }
            if let Some(env) = &server_override.env {
                validate_env_map(env)?;
            }
            TransportOverride::Stdio {
                command,
                args: server_override.args,
                env: server_override.env,
            }
        } else if has_http {
            let url = server_override
                .url
                .as_deref()
                .map(ServerUrl::parse)
                .transpose()?;
            if let Some(headers) = &server_override.headers {
                validate_headers_map(headers)?;
            }
            TransportOverride::Http {
                url,
                headers: server_override.headers,
            }
        } else {
            TransportOverride::None
        };
        let allow = server_override
            .allow
            .as_deref()
            .map(|keys| parse_harness_set(keys, "allow"))
            .transpose()?;
        let deny = server_override
            .deny
            .as_deref()
            .map(|keys| parse_harness_set(keys, "deny"))
            .transpose()?;
        servers.insert(
            name,
            ProjectServerOverride {
                enabled: server_override.enabled,
                transport,
                allow,
                deny,
            },
        );
    }
    assert!(servers.len() <= SERVERS_MAX);
    Ok(ProjectMcpRules {
        enable,
        disable,
        servers,
    })
}

fn validate_registry_cross_references(loaded: &mut LoadedMcp) {
    for name in loaded
        .registry
        .defaults
        .enable
        .iter()
        .chain(loaded.registry.defaults.disable.iter())
    {
        if !loaded.registry.servers.contains_key(name) {
            loaded
                .warnings
                .push(format!("mcp.defaults: references undefined server {name}"));
        }
    }
    for (project, rules) in &mut loaded.registry.projects {
        for name in rules.enable.iter().chain(rules.disable.iter()) {
            if !loaded.registry.servers.contains_key(name) {
                loaded.warnings.push(format!(
                    "mcp.projects.{project}: references undefined server {name}"
                ));
            }
        }
        let mut drop_overrides = Vec::new();
        for (name, server_override) in &rules.servers {
            let Some(base) = loaded.registry.servers.get(name) else {
                loaded.warnings.push(format!(
                    "mcp.projects.{project}.servers.{name}: references undefined server"
                ));
                continue;
            };
            if let Err(why) =
                validate_transport_override(&base.transport, &server_override.transport)
            {
                loaded.warnings.push(format!(
                    "mcp.projects.{project}.servers.{name}: {why}; ignoring transport override"
                ));
                drop_overrides.push(name.clone());
            }
        }
        for name in drop_overrides {
            if let Some(entry) = rules.servers.get_mut(&name) {
                entry.transport = TransportOverride::None;
            }
        }
    }
}

fn validate_transport_override(
    base: &McpTransport,
    override_transport: &TransportOverride,
) -> Result<(), String> {
    match (base, override_transport) {
        (
            McpTransport::Stdio { env, .. },
            TransportOverride::Stdio {
                env: Some(extra), ..
            },
        ) => {
            let merged_count = env
                .keys()
                .chain(extra.keys())
                .collect::<BTreeSet<_>>()
                .len();
            if merged_count > MAP_ENTRIES_MAX {
                return Err(format!("merged env exceeds {MAP_ENTRIES_MAX} entries"));
            }
            Ok(())
        }
        (McpTransport::Http { .. }, TransportOverride::Stdio { command: None, .. }) => Err(
            "cannot apply stdio-only override (args/env) to an http server without also setting command"
                .to_owned(),
        ),
        (
            McpTransport::Http { headers, .. },
            TransportOverride::Http {
                headers: Some(extra),
                ..
            },
        ) => {
            let merged_count = headers
                .keys()
                .chain(extra.keys())
                .collect::<BTreeSet<_>>()
                .len();
            if merged_count > MAP_ENTRIES_MAX {
                return Err(format!("merged headers exceeds {MAP_ENTRIES_MAX} entries"));
            }
            Ok(())
        }
        (McpTransport::Stdio { .. }, TransportOverride::Http { url: None, .. }) => Err(
            "cannot apply http-only override (headers) to a stdio server without also setting url"
                .to_owned(),
        ),
        (_, TransportOverride::None)
        | (McpTransport::Stdio { .. }, TransportOverride::Stdio { .. })
        | (McpTransport::Http { .. }, TransportOverride::Stdio { command: Some(_), .. })
        | (McpTransport::Http { .. }, TransportOverride::Http { .. })
        | (McpTransport::Stdio { .. }, TransportOverride::Http { url: Some(_), .. }) => Ok(()),
    }
}

impl McpRegistry {
    fn base_enabled_for(&self, name: &ServerName, project: Option<&ProjectName>) -> bool {
        let Some(server) = self.servers.get(name) else {
            return false;
        };
        let mut enabled = self.defaults.enabled;
        if self.defaults.enable.contains(name) {
            enabled = true;
        }
        if self.defaults.disable.contains(name) {
            enabled = false;
        }
        if let Some(server_enabled) = server.enabled {
            enabled = server_enabled;
        }
        if let Some(rules) = project.and_then(|project_name| self.projects.get(project_name)) {
            if rules.enable.contains(name) {
                enabled = true;
            }
            if rules.disable.contains(name) {
                enabled = false;
            }
            if let Some(server_override) = rules.servers.get(name)
                && let Some(override_enabled) = server_override.enabled
            {
                enabled = override_enabled;
            }
        }
        enabled
    }

    fn effective_harness_rules(
        server: &McpServerConfig,
        server_override: Option<&ProjectServerOverride>,
    ) -> (Option<HarnessSet>, HarnessSet) {
        let mut allow = server.allow;
        let mut deny = server.deny;
        if let Some(override_entry) = server_override {
            if let Some(override_allow) = override_entry.allow {
                allow = Some(override_allow);
            }
            if let Some(override_deny) = override_entry.deny {
                deny = override_deny;
            }
        }
        (allow, deny)
    }

    fn allows_harness(
        &self,
        harness: Harness,
        allow: Option<HarnessSet>,
        deny: HarnessSet,
    ) -> bool {
        let allowed_globally = self
            .defaults
            .allow_harnesses
            .is_none_or(|set| set.contains(harness))
            && !self.defaults.deny_harnesses.contains(harness);
        let allowed_server =
            allow.is_none_or(|set| set.contains(harness)) && !deny.contains(harness);
        allowed_globally && allowed_server
    }

    fn server_targets_harness(
        &self,
        name: &ServerName,
        harness: Harness,
        project: Option<&ProjectName>,
    ) -> bool {
        let Some(server) = self.servers.get(name) else {
            return false;
        };
        if !self.base_enabled_for(name, project) {
            return false;
        }
        let server_override = project
            .and_then(|project_name| self.projects.get(project_name))
            .and_then(|rules| rules.servers.get(name));
        let (allow, deny) = Self::effective_harness_rules(server, server_override);
        self.allows_harness(harness, allow, deny)
    }

    #[must_use]
    pub fn resolve_all(&self, project: Option<&ProjectName>) -> Vec<ResolvedServer> {
        let project_rules = project.and_then(|name| self.projects.get(name));
        let mut resolved = Vec::with_capacity(self.servers.len());
        for (name, server) in &self.servers {
            let base_enabled = self.base_enabled_for(name, project);
            let mut source = ResolutionSource::Global;
            let mut transport = server.transport.clone();
            let server_override = project_rules.and_then(|rules| rules.servers.get(name));

            if let (Some(project_name), Some(rules)) = (project, project_rules) {
                if rules.enable.contains(name) || rules.disable.contains(name) {
                    source = ResolutionSource::Project(project_name.clone());
                }
                if let Some(override_entry) = server_override {
                    source = ResolutionSource::Project(project_name.clone());
                    transport = apply_transport_override(&transport, &override_entry.transport);
                }
            }
            let (allow, deny) = Self::effective_harness_rules(server, server_override);

            let mut harnesses = HarnessSet::new();
            for harness in Harness::ALL {
                let supported = matches!(launch_injection(harness), LaunchInjection::Supported);
                if supported && base_enabled && self.allows_harness(harness, allow, deny) {
                    harnesses.insert(harness);
                }
            }
            let any_enabled = !harnesses.is_empty();
            resolved.push(ResolvedServer {
                name: name.clone(),
                source,
                enabled: any_enabled,
                harnesses,
                transport,
            });
        }
        assert_eq!(resolved.len(), self.servers.len());
        resolved
    }

    #[must_use]
    pub fn resolve_for_harness(
        &self,
        harness: Harness,
        project: Option<&ProjectName>,
    ) -> Vec<(ServerName, McpTransport)> {
        let resolved: Vec<(ServerName, McpTransport)> = self
            .resolve_all(project)
            .into_iter()
            .filter(|server| server.harnesses.contains(harness))
            .map(|server| (server.name, server.transport))
            .collect();
        assert!(resolved.len() <= self.servers.len());
        resolved
    }

    #[must_use]
    pub fn unsupported_harness_warnings(&self, project: Option<&ProjectName>) -> Vec<String> {
        let mut warnings = Vec::new();
        for harness in Harness::ALL {
            if let LaunchInjection::Unsupported { why } = launch_injection(harness)
                && self
                    .servers
                    .keys()
                    .any(|name| self.server_targets_harness(name, harness, project))
            {
                warnings.push(format!("{}: {why}", harness.program()));
            }
        }
        warnings
    }

    fn explicit_unsupported_harnesses(
        &self,
        name: &ServerName,
        project: Option<&ProjectName>,
    ) -> Vec<(Harness, &'static str)> {
        let allowed_by_server = self
            .servers
            .get(name)
            .is_some_and(|server| server.allow.is_some());
        let allowed_by_project = project
            .and_then(|project_name| self.projects.get(project_name))
            .and_then(|rules| rules.servers.get(name))
            .is_some_and(|server_override| server_override.allow.is_some());
        if self.defaults.allow_harnesses.is_none() && !allowed_by_server && !allowed_by_project {
            return Vec::new();
        }
        Harness::ALL
            .into_iter()
            .filter(|&harness| self.server_targets_harness(name, harness, project))
            .filter_map(|harness| match launch_injection(harness) {
                LaunchInjection::Supported => None,
                LaunchInjection::Unsupported { why } => Some((harness, why)),
            })
            .collect()
    }
}

fn apply_transport_override(
    base: &McpTransport,
    override_transport: &TransportOverride,
) -> McpTransport {
    match override_transport {
        TransportOverride::None => base.clone(),
        TransportOverride::Stdio { command, args, env } => {
            let (base_command, base_args, base_env) = match base {
                McpTransport::Stdio { command, args, env } => {
                    (Some(command.clone()), args.clone(), env.clone())
                }
                McpTransport::Http { .. } => (None, Vec::new(), BTreeMap::new()),
            };
            let Some(final_command) = command.clone().or(base_command) else {
                return base.clone();
            };
            let mut merged_env = base_env;
            if let Some(extra) = env {
                for (key, value) in extra {
                    merged_env.insert(key.clone(), value.clone());
                }
            }
            assert!(merged_env.len() <= MAP_ENTRIES_MAX);
            McpTransport::Stdio {
                command: final_command,
                args: args.clone().unwrap_or(base_args),
                env: merged_env,
            }
        }
        TransportOverride::Http { url, headers } => {
            let (base_url, base_headers) = match base {
                McpTransport::Http { url, headers } => (Some(url.clone()), headers.clone()),
                McpTransport::Stdio { .. } => (None, BTreeMap::new()),
            };
            let Some(final_url) = url.clone().or(base_url) else {
                return base.clone();
            };
            let mut merged_headers = base_headers;
            if let Some(extra) = headers {
                for (key, value) in extra {
                    merged_headers.insert(key.clone(), value.clone());
                }
            }
            assert!(merged_headers.len() <= MAP_ENTRIES_MAX);
            McpTransport::Http {
                url: final_url,
                headers: merged_headers,
            }
        }
    }
}

pub fn expand_env_refs(
    input: &str,
    lookup: &impl Fn(&str) -> Option<String>,
) -> Result<String, String> {
    if input.len() > EXPANDED_VALUE_BYTES_MAX {
        return Err(format!("value exceeds {EXPANDED_VALUE_BYTES_MAX} bytes"));
    }
    let bytes = input.as_bytes();
    let mut out = String::with_capacity(input.len());
    let mut index = 0;
    while index < bytes.len() {
        if bytes[index] == b'$' && index + 1 < bytes.len() && bytes[index + 1] == b'{' {
            let start = index + 2;
            let Some(rel_end) = input[start..].find('}') else {
                return Err("unclosed environment variable reference".to_owned());
            };
            let var_name = &input[start..start + rel_end];
            if !is_valid_env_var_name(var_name) {
                return Err(
                    "a ${...} reference does not hold an environment variable name".to_owned(),
                );
            }
            let Some(value) = lookup(var_name) else {
                return Err(format!("missing environment variable {var_name}"));
            };
            if out.len().saturating_add(value.len()) > EXPANDED_VALUE_BYTES_MAX {
                return Err(format!(
                    "expanded value exceeds {EXPANDED_VALUE_BYTES_MAX} bytes"
                ));
            }
            out.push_str(&value);
            index = start + rel_end + 1;
        } else {
            let ch = input[index..]
                .chars()
                .next()
                .expect("index is on a UTF-8 char boundary");
            if out.len().saturating_add(ch.len_utf8()) > EXPANDED_VALUE_BYTES_MAX {
                return Err(format!(
                    "expanded value exceeds {EXPANDED_VALUE_BYTES_MAX} bytes"
                ));
            }
            out.push(ch);
            index += ch.len_utf8();
        }
    }
    assert!(out.len() <= EXPANDED_VALUE_BYTES_MAX);
    Ok(out)
}

fn is_valid_env_var_name(name: &str) -> bool {
    let mut bytes = name.bytes();
    let Some(first) = bytes.next() else {
        return false;
    };
    if !(first.is_ascii_alphabetic() || first == b'_') {
        return false;
    }
    bytes.all(|byte| byte.is_ascii_alphanumeric() || byte == b'_')
}

fn exact_env_ref(input: &str) -> Option<&str> {
    let inner = input.strip_prefix("${")?.strip_suffix('}')?;
    is_valid_env_var_name(inner).then_some(inner)
}

fn contains_env_ref_syntax(input: &str) -> bool {
    input.contains("${")
}

pub fn expand_transport(
    transport: &McpTransport,
    lookup: &impl Fn(&str) -> Option<String>,
) -> Result<McpTransport, String> {
    match transport {
        McpTransport::Stdio { command, args, env } => {
            let expanded_command = expand_env_refs(command.as_str(), lookup)?;
            let validated_command =
                ServerCommand::parse(&expanded_command).map_err(|why| format!("expanded {why}"))?;
            let mut expanded_args = Vec::with_capacity(args.len());
            for arg in args {
                expanded_args.push(expand_env_refs(arg, lookup)?);
            }
            let mut expanded_env = BTreeMap::new();
            for (key, value) in env {
                expanded_env.insert(key.clone(), expand_env_refs(value, lookup)?);
            }
            McpTransport::stdio(validated_command, expanded_args, expanded_env)
                .map_err(|why| format!("expanded {why}"))
        }
        McpTransport::Http { url, headers } => {
            let expanded_url = expand_env_refs(url.as_str(), lookup)?;
            let validated_url =
                ServerUrl::parse(&expanded_url).map_err(|why| format!("expanded {why}"))?;
            let mut expanded_headers = BTreeMap::new();
            for (key, value) in headers {
                expanded_headers.insert(key.clone(), expand_env_refs(value, lookup)?);
            }
            McpTransport::http(validated_url, expanded_headers)
                .map_err(|why| format!("expanded {why}"))
        }
    }
}

#[must_use]
pub fn should_skip_injection(harness: Harness, args: &[String]) -> bool {
    if let Some(first) = args.first().map(String::as_str)
        && matches!(
            first,
            "mcp"
                | "doctor"
                | "login"
                | "logout"
                | "auth"
                | "update"
                | "install"
                | "uninstall"
                | "config"
                | "setup-token"
                | "migrate-nfs-db"
        )
    {
        return true;
    }
    let mut index = 0;
    while index < args.len() {
        let arg = args[index].as_str();
        if arg == "--" {
            break;
        }
        if matches!(
            arg,
            "--help" | "-h" | "--version" | "-V" | "--strict-mcp-config" | "--no-mcp"
        ) {
            return true;
        }
        match harness {
            Harness::ClaudeCode => {
                if arg == "--mcp-config" || arg.starts_with("--mcp-config=") {
                    return true;
                }
            }
            Harness::Pi => {}
            Harness::Antigravity => {
                if arg == "--settings" || arg.starts_with("--settings=") {
                    return true;
                }
                if matches!(arg, "-i" | "--prompt-interactive" | "-p" | "--print") {
                    index += 2;
                    continue;
                }
            }
            Harness::Codex => {
                if arg == "--ignore-user-config" {
                    return true;
                }
                if arg == "mcp_servers={}"
                    || arg == "--config=mcp_servers={}"
                    || arg == "-c=mcp_servers={}"
                    || arg.starts_with("mcp_servers.")
                    || arg.starts_with("--config=mcp_servers.")
                    || arg.starts_with("-c=mcp_servers.")
                {
                    return true;
                }
            }
        }
        index += 1;
    }
    false
}

#[must_use]
pub fn canonical_mcp_dir(runtime_dir: &Path) -> Option<PathBuf> {
    fs::canonicalize(runtime_dir)
        .ok()
        .map(|root| root.join(MCP_DIR))
}

pub fn strip_ephemeral_mcp_args(
    harness: Harness,
    args: &mut Vec<String>,
    runtime_dir: &Path,
    canonical_mcp_dir: Option<&Path>,
) -> bool {
    if harness != Harness::ClaudeCode {
        return false;
    }
    let mcp_dir = runtime_dir.join(MCP_DIR);
    let is_ephemeral = |candidate: &str| {
        let path = Path::new(candidate);
        let in_mcp_dir = path.starts_with(&mcp_dir)
            || canonical_mcp_dir.is_some_and(|dir| path.starts_with(dir));
        in_mcp_dir
            && path
                .file_name()
                .and_then(OsStr::to_str)
                .is_some_and(|name| name.starts_with("claude-"))
            && path
                .extension()
                .is_some_and(|ext| ext.eq_ignore_ascii_case("json"))
    };
    let mut kept = Vec::with_capacity(args.len());
    let mut removed = false;
    let mut index = 0;
    while index < args.len() {
        let arg = args[index].as_str();
        if arg == "--" {
            kept.extend(args[index..].iter().cloned());
            break;
        }
        if arg == "--mcp-config"
            && let Some(next) = args.get(index + 1)
            && is_ephemeral(next)
        {
            removed = true;
            index += 2;
            continue;
        }
        if let Some(inline) = arg.strip_prefix("--mcp-config=")
            && is_ephemeral(inline)
        {
            removed = true;
            index += 1;
            continue;
        }
        kept.push(args[index].clone());
        index += 1;
    }
    if removed {
        assert!(kept.len() < args.len());
        *args = kept;
    }
    removed
}

#[must_use]
pub fn harness_from_program(program: &str) -> Option<Harness> {
    let base = Path::new(program)
        .file_name()
        .and_then(OsStr::to_str)
        .unwrap_or(program);
    Harness::from_program(base)
}

pub fn prepare_from_registry(
    registry: &McpRegistry,
    harness: Harness,
    project: Option<&ProjectName>,
    runtime_dir: &Path,
    launch_id: u64,
    lookup: &impl Fn(&str) -> Option<String>,
) -> Result<PreparedMcp, String> {
    if let LaunchInjection::Unsupported { why } = launch_injection(harness) {
        let targets_harness = registry
            .servers
            .keys()
            .any(|name| registry.server_targets_harness(name, harness, project));
        let unsupported = targets_harness.then(|| {
            format!(
                "mcp: skipping launch injection for {}: {why}",
                harness.program()
            )
        });
        return Ok(PreparedMcp {
            unsupported,
            ..PreparedMcp::default()
        });
    }
    let selected = registry.resolve_for_harness(harness, project);
    let selected_count = selected.len();
    match harness {
        Harness::ClaudeCode => {
            let (expanded, skipped) = split_prepared(selected, |name, transport| {
                Ok((name.clone(), expand_transport(transport, lookup)?))
            });
            assert_eq!(expanded.len() + skipped.len(), selected_count);
            if expanded.is_empty() {
                return Ok(PreparedMcp {
                    skipped,
                    ..PreparedMcp::default()
                });
            }
            let json = render_mcp_servers_json(&expanded);
            let file = write_ephemeral_file(runtime_dir, "claude", launch_id, &json)?;
            let path_str = path_to_utf8(file.path())?;
            assert!(file.path().is_absolute());
            Ok(PreparedMcp {
                args: vec!["--mcp-config".to_owned(), path_str],
                artifact: Some(file),
                skipped,
                unsupported: None,
            })
        }
        Harness::Codex => {
            let (prepared, skipped) = split_prepared(selected, |name, transport| {
                prepare_codex_server(name, transport, lookup)
            });
            assert_eq!(prepared.len() + skipped.len(), selected_count);
            Ok(PreparedMcp {
                args: prepared.into_iter().flatten().collect(),
                artifact: None,
                skipped,
                unsupported: None,
            })
        }
        Harness::Antigravity | Harness::Pi => {
            unreachable!("unsupported harnesses returned above")
        }
    }
}

fn split_prepared<T>(
    selected: Vec<(ServerName, McpTransport)>,
    prepare: impl Fn(&ServerName, &McpTransport) -> Result<T, String>,
) -> (Vec<T>, Vec<SkippedServer>) {
    let mut prepared = Vec::with_capacity(selected.len());
    let mut skipped = Vec::new();
    for (name, transport) in selected {
        match prepare(&name, &transport) {
            Ok(server) => prepared.push(server),
            Err(reason) => skipped.push(SkippedServer { name, reason }),
        }
    }
    (prepared, skipped)
}

fn prepare_codex_server(
    name: &ServerName,
    transport: &McpTransport,
    lookup: &impl Fn(&str) -> Option<String>,
) -> Result<[String; 2], String> {
    if name.as_str().contains('.') {
        return Err(
            "codex --config does not support '.' in server names; rename it or add \"codex\" to deny"
                .to_owned(),
        );
    }
    let inline = render_codex_inline_table(transport, lookup)?;
    Ok([
        "--config".to_owned(),
        format!("mcp_servers.{}={inline}", name.as_str()),
    ])
}

#[must_use]
pub fn preflight_registry(
    registry: &McpRegistry,
    project: Option<&ProjectName>,
    current_env: &impl Fn(&str) -> Option<String>,
    daemon_env: Option<&EnvLookup<'_>>,
) -> PreflightReport {
    let resolved = registry.resolve_all(project);
    let mut report = PreflightReport {
        server_count: resolved.len(),
        enabled_count: 0,
        daemon_env_checked: daemon_env.is_some(),
        issues: Vec::new(),
    };
    for server in resolved {
        if !registry.base_enabled_for(&server.name, project) {
            continue;
        }
        report.enabled_count += 1;
        for (harness, why) in registry.explicit_unsupported_harnesses(&server.name, project) {
            report.issues.push(PreflightIssue {
                server: server.name.clone(),
                harness: Some(harness),
                severity: PreflightSeverity::Warning,
                message: format!(
                    "{} does not support per-launch MCP injection",
                    harness.program()
                ),
                hint: why.to_owned(),
            });
        }
        if server.harnesses.is_empty() {
            continue;
        }
        let (vars, syntax_errors) = collect_transport_env_refs(&server.transport);
        for syntax_error in &syntax_errors {
            report.issues.push(PreflightIssue {
                server: server.name.clone(),
                harness: None,
                severity: PreflightSeverity::Error,
                message: syntax_error.clone(),
                hint: "fix the ${ENV_VAR} placeholder in config.toml".to_owned(),
            });
        }
        let mut missing_in_shell = false;
        let mut missing_in_daemon = false;
        for var_name in &vars {
            let in_current = current_env(var_name).is_some();
            let in_daemon = daemon_env.map(|lookup| lookup(var_name).is_some());
            match (in_current, in_daemon) {
                (true, None | Some(true)) => {}
                (true, Some(false)) => {
                    missing_in_daemon = true;
                    report.issues.push(PreflightIssue {
                        server: server.name.clone(),
                        harness: None,
                        severity: PreflightSeverity::Error,
                        message: format!(
                            "environment variable {var_name} is set in this shell but missing in running luned"
                        ),
                        hint: format!("restart luned from a shell with {var_name} exported"),
                    });
                }
                (false, Some(true)) => {
                    missing_in_shell = true;
                    report.issues.push(PreflightIssue {
                        server: server.name.clone(),
                        harness: None,
                        severity: PreflightSeverity::Warning,
                        message: format!(
                            "environment variable {var_name} is set in running luned but missing in this shell"
                        ),
                        hint: format!(
                            "export {var_name} in your shell profile so future luned restarts keep it"
                        ),
                    });
                }
                (false, Some(false)) => {
                    missing_in_shell = true;
                    missing_in_daemon = true;
                    report.issues.push(PreflightIssue {
                        server: server.name.clone(),
                        harness: None,
                        severity: PreflightSeverity::Error,
                        message: format!(
                            "missing environment variable {var_name} (unset in this shell and running luned)"
                        ),
                        hint: format!("export {var_name} and restart luned"),
                    });
                }
                (false, None) => {
                    missing_in_shell = true;
                    report.issues.push(PreflightIssue {
                        server: server.name.clone(),
                        harness: None,
                        severity: PreflightSeverity::Error,
                        message: format!("missing environment variable {var_name}"),
                        hint: format!("export {var_name} before starting luned"),
                    });
                }
            }
        }
        for harness in Harness::ALL {
            if !server.harnesses.contains(harness) {
                continue;
            }
            let incompatible = match harness {
                Harness::Codex => codex_compatibility_issues(&server.name, &server.transport),
                Harness::ClaudeCode | Harness::Pi | Harness::Antigravity => Vec::new(),
            };
            let refuses_any_env = !incompatible.is_empty() || !syntax_errors.is_empty();
            for (message, hint) in incompatible {
                report.issues.push(PreflightIssue {
                    server: server.name.clone(),
                    harness: Some(harness),
                    severity: PreflightSeverity::Error,
                    message,
                    hint,
                });
            }
            if refuses_any_env {
                continue;
            }
            let in_shell = if missing_in_shell {
                None
            } else {
                launch_refusal(harness, &server.name, &server.transport, current_env)
            };
            let in_daemon = daemon_env
                .filter(|_| !missing_in_daemon)
                .and_then(|lookup| {
                    launch_refusal(harness, &server.name, &server.transport, &lookup)
                });
            report.issues.extend(
                refusal_issues(in_shell, in_daemon, daemon_env.is_some())
                    .into_iter()
                    .map(|(severity, message, hint)| PreflightIssue {
                        server: server.name.clone(),
                        harness: Some(harness),
                        severity,
                        message,
                        hint: hint.to_owned(),
                    }),
            );
        }
    }
    assert!(report.enabled_count <= report.server_count);
    report
}

fn launch_refusal(
    harness: Harness,
    name: &ServerName,
    transport: &McpTransport,
    lookup: &impl Fn(&str) -> Option<String>,
) -> Option<String> {
    match harness {
        Harness::ClaudeCode => expand_transport(transport, lookup).err(),
        Harness::Codex => prepare_codex_server(name, transport, lookup).err(),
        Harness::Pi | Harness::Antigravity => None,
    }
}

fn refusal_issues(
    in_shell: Option<String>,
    in_daemon: Option<String>,
    daemon_checked: bool,
) -> Vec<(PreflightSeverity, String, &'static str)> {
    assert!(daemon_checked || in_daemon.is_none());
    if let Some(why) = &in_shell
        && (!daemon_checked || in_daemon.as_ref() == Some(why))
    {
        return vec![(
            PreflightSeverity::Error,
            why.clone(),
            "check the server command, URL, and expanded values in config.toml",
        )];
    }
    let shell_alone = in_shell.map(|why| {
        (
            PreflightSeverity::Warning,
            format!("in this shell: {why}"),
            "check the environment variables in this shell before luned restarts from it",
        )
    });
    let running = in_daemon.map(|why| {
        (
            PreflightSeverity::Error,
            format!("in running luned: {why}"),
            "check the environment variables in running luned and restart it",
        )
    });
    shell_alone.into_iter().chain(running).collect()
}

#[must_use]
pub fn preflight_server(
    defaults: &McpDefaults,
    name: &ServerName,
    config: &McpServerConfig,
    current_env: &impl Fn(&str) -> Option<String>,
    daemon_env: Option<&EnvLookup<'_>>,
) -> PreflightReport {
    let registry = McpRegistry {
        defaults: defaults.clone(),
        servers: BTreeMap::from([(name.clone(), config.clone())]),
        projects: BTreeMap::new(),
    };
    preflight_registry(&registry, None, current_env, daemon_env)
}

fn collect_transport_env_refs(transport: &McpTransport) -> (BTreeSet<String>, Vec<String>) {
    let mut vars = BTreeSet::new();
    let mut syntax_errors = Vec::new();
    match transport {
        McpTransport::Stdio { command, args, env } => {
            scan_env_refs(command.as_str(), &mut vars, &mut syntax_errors);
            for arg in args {
                scan_env_refs(arg, &mut vars, &mut syntax_errors);
            }
            for value in env.values() {
                scan_env_refs(value, &mut vars, &mut syntax_errors);
            }
        }
        McpTransport::Http { url, headers } => {
            scan_env_refs(url.as_str(), &mut vars, &mut syntax_errors);
            for value in headers.values() {
                scan_env_refs(value, &mut vars, &mut syntax_errors);
            }
        }
    }
    (vars, syntax_errors)
}

fn scan_env_refs(input: &str, vars: &mut BTreeSet<String>, syntax_errors: &mut Vec<String>) {
    if input.len() > EXPANDED_VALUE_BYTES_MAX {
        let message = format!("value exceeds {EXPANDED_VALUE_BYTES_MAX} bytes");
        if !syntax_errors.contains(&message) {
            syntax_errors.push(message);
        }
        return;
    }
    let bytes = input.as_bytes();
    let mut index = 0;
    while index < bytes.len() {
        if bytes[index] == b'$' && index + 1 < bytes.len() && bytes[index + 1] == b'{' {
            let start = index + 2;
            let Some(rel_end) = input[start..].find('}') else {
                let message = "unclosed environment variable reference".to_owned();
                if !syntax_errors.contains(&message) {
                    syntax_errors.push(message);
                }
                return;
            };
            let var_name = &input[start..start + rel_end];
            if is_valid_env_var_name(var_name) {
                vars.insert(var_name.to_owned());
            } else {
                let message =
                    "a ${...} reference does not hold an environment variable name".to_owned();
                if !syntax_errors.contains(&message) {
                    syntax_errors.push(message);
                }
            }
            index = start + rel_end + 1;
        } else {
            let ch = input[index..]
                .chars()
                .next()
                .expect("index is on a UTF-8 char boundary");
            index += ch.len_utf8();
        }
    }
}

fn codex_compatibility_issues(
    name: &ServerName,
    transport: &McpTransport,
) -> Vec<(String, String)> {
    let mut issues = Vec::new();
    if name.as_str().contains('.') {
        issues.push((
            "server name contains '.' which codex --config does not support".to_owned(),
            "rename the server without '.' or add \"codex\" to deny".to_owned(),
        ));
    }
    match transport {
        McpTransport::Stdio { env, .. } => {
            for (key, value) in env {
                let exact_same = exact_env_ref(value).is_some_and(|var_name| var_name == key);
                if !exact_same && contains_env_ref_syntax(value) {
                    issues.push((
                        format!(
                            "codex cannot inject env var {key:?} with placeholder syntax without exposing secrets in process argv"
                        ),
                        format!("use matching {key} = \"${{{key}}}\" or add \"codex\" to deny"),
                    ));
                }
            }
        }
        McpTransport::Http { headers, .. } => {
            let mut bearer_seen = false;
            for (key, value) in headers {
                if key.eq_ignore_ascii_case("authorization")
                    && let Some(token_expr) = value.strip_prefix("Bearer ")
                    && exact_env_ref(token_expr).is_some()
                {
                    if bearer_seen {
                        issues.push((
                            "duplicate Authorization bearer header".to_owned(),
                            "keep only one Authorization Bearer header".to_owned(),
                        ));
                    }
                    bearer_seen = true;
                } else if exact_env_ref(value).is_none() && contains_env_ref_syntax(value) {
                    issues.push((
                        format!(
                            "codex cannot inject header {key:?} with interpolated placeholder without exposing secrets in process argv"
                        ),
                        "use \"Bearer ${VAR}\" for Authorization, \"${VAR}\" for a header, or add \"codex\" to deny".to_owned(),
                    ));
                }
            }
        }
    }
    issues
}

fn path_to_utf8(path: &Path) -> Result<String, String> {
    path.to_str()
        .map(str::to_owned)
        .ok_or_else(|| format!("ephemeral mcp path {} is not valid UTF-8", path.display()))
}

fn render_mcp_servers_json(servers: &[(ServerName, McpTransport)]) -> String {
    assert_ne!(servers, []);
    let mut entries = JsonMap::new();
    for (name, transport) in servers {
        let mut object = JsonMap::new();
        match transport {
            McpTransport::Stdio { command, args, env } => {
                object.insert(
                    "command".to_owned(),
                    JsonValue::String(command.as_str().to_owned()),
                );
                if !args.is_empty() {
                    object.insert(
                        "args".to_owned(),
                        JsonValue::Array(
                            args.iter()
                                .map(|arg| JsonValue::String(arg.clone()))
                                .collect(),
                        ),
                    );
                }
                if !env.is_empty() {
                    let env_map: JsonMap<String, JsonValue> = env
                        .iter()
                        .map(|(key, value)| (key.clone(), JsonValue::String(value.clone())))
                        .collect();
                    object.insert("env".to_owned(), JsonValue::Object(env_map));
                }
            }
            McpTransport::Http { url, headers } => {
                object.insert("type".to_owned(), JsonValue::String("http".to_owned()));
                object.insert("url".to_owned(), JsonValue::String(url.as_str().to_owned()));
                if !headers.is_empty() {
                    let header_map: JsonMap<String, JsonValue> = headers
                        .iter()
                        .map(|(key, value)| (key.clone(), JsonValue::String(value.clone())))
                        .collect();
                    object.insert("headers".to_owned(), JsonValue::Object(header_map));
                }
            }
        }
        entries.insert(name.as_str().to_owned(), JsonValue::Object(object));
    }
    let mut root = JsonMap::new();
    root.insert("mcpServers".to_owned(), JsonValue::Object(entries));
    serde_json::to_string_pretty(&JsonValue::Object(root))
        .expect("serializing MCP JSON value never fails")
}

fn codex_toml_key(name: &str) -> String {
    let bare = !name.is_empty()
        && name
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || byte == b'-' || byte == b'_');
    if bare {
        name.to_owned()
    } else {
        Value::String(name.to_owned()).to_string()
    }
}

fn render_codex_inline_table(
    transport: &McpTransport,
    lookup: &impl Fn(&str) -> Option<String>,
) -> Result<String, String> {
    let mut parts = Vec::new();
    match transport {
        McpTransport::Stdio { command, args, env } => {
            let expanded_command = expand_env_refs(command.as_str(), lookup)?;
            let validated_command =
                ServerCommand::parse(&expanded_command).map_err(|why| format!("expanded {why}"))?;
            parts.push(format!(
                "command={}",
                Value::String(validated_command.as_str().to_owned())
            ));
            if !args.is_empty() {
                let mut items = Vec::with_capacity(args.len());
                for arg in args {
                    let expanded_arg = expand_env_refs(arg, lookup)?;
                    items.push(Value::String(expanded_arg).to_string());
                }
                parts.push(format!("args=[{}]", items.join(",")));
            }
            let mut literal_env = Vec::new();
            let mut forwarded_env_vars = Vec::new();
            for (key, value) in env {
                if let Some(var_name) = exact_env_ref(value)
                    && var_name == key
                {
                    if lookup(var_name).is_none() {
                        return Err(format!("missing environment variable {var_name}"));
                    }
                    forwarded_env_vars.push(Value::String(var_name.to_owned()).to_string());
                } else if contains_env_ref_syntax(value) {
                    return Err(format!(
                        "codex cannot inject env var {key:?} with placeholder syntax without exposing secrets in process argv; use matching key = \"${{{key}}}\" or add \"codex\" to deny"
                    ));
                } else {
                    literal_env.push(format!(
                        "{}={}",
                        codex_toml_key(key),
                        Value::String(value.clone())
                    ));
                }
            }
            if !literal_env.is_empty() {
                parts.push(format!("env={{{}}}", literal_env.join(",")));
            }
            if !forwarded_env_vars.is_empty() {
                parts.push(format!("env_vars=[{}]", forwarded_env_vars.join(",")));
            }
        }
        McpTransport::Http { url, headers } => {
            let expanded_url = expand_env_refs(url.as_str(), lookup)?;
            let validated_url =
                ServerUrl::parse(&expanded_url).map_err(|why| format!("expanded {why}"))?;
            parts.push(format!(
                "url={}",
                Value::String(validated_url.as_str().to_owned())
            ));
            let mut literal_headers = Vec::new();
            let mut env_headers = Vec::new();
            let mut bearer_var: Option<String> = None;
            for (key, value) in headers {
                if key.eq_ignore_ascii_case("authorization")
                    && let Some(token_expr) = value.strip_prefix("Bearer ")
                    && let Some(var_name) = exact_env_ref(token_expr)
                {
                    if bearer_var.is_some() {
                        return Err("duplicate Authorization bearer header".to_owned());
                    }
                    if lookup(var_name).is_none() {
                        return Err(format!("missing environment variable {var_name}"));
                    }
                    bearer_var = Some(var_name.to_owned());
                } else if let Some(var_name) = exact_env_ref(value) {
                    if lookup(var_name).is_none() {
                        return Err(format!("missing environment variable {var_name}"));
                    }
                    env_headers.push(format!(
                        "{}={}",
                        codex_toml_key(key),
                        Value::String(var_name.to_owned())
                    ));
                } else if contains_env_ref_syntax(value) {
                    return Err(format!(
                        "codex cannot inject header {key:?} with interpolated placeholder without exposing secrets in process argv; use \"Bearer ${{VAR}}\" for Authorization, \"${{VAR}}\" for a header, or add \"codex\" to deny"
                    ));
                } else {
                    literal_headers.push(format!(
                        "{}={}",
                        codex_toml_key(key),
                        Value::String(value.clone())
                    ));
                }
            }
            if let Some(var_name) = bearer_var {
                parts.push(format!("bearer_token_env_var={}", Value::String(var_name)));
            }
            if !literal_headers.is_empty() {
                parts.push(format!("http_headers={{{}}}", literal_headers.join(",")));
            }
            if !env_headers.is_empty() {
                parts.push(format!("env_http_headers={{{}}}", env_headers.join(",")));
            }
        }
    }
    assert_ne!(parts.len(), 0);
    Ok(format!("{{{}}}", parts.join(",")))
}

fn write_ephemeral_file(
    runtime_dir: &Path,
    harness_prefix: &str,
    launch_id: u64,
    content: &str,
) -> Result<EphemeralFile, String> {
    assert_ne!(harness_prefix, "");
    assert_ne!(content, "");
    let checked_root = crate::folder::make(runtime_dir)
        .map_err(|refusal| format!("ephemeral mcp runtime dir: {refusal}"))?;
    let dir = crate::folder::make(&checked_root.path().join(MCP_DIR))
        .map_err(|refusal| format!("ephemeral mcp dir: {refusal}"))?;
    let seq = ARTIFACT_SEQ.fetch_add(1, Ordering::Relaxed);
    let pid = std::process::id();
    let final_path = dir
        .path()
        .join(format!("{harness_prefix}-{launch_id}-{pid}-{seq}.json"));
    state::write_private_in_standard_dir(
        &final_path,
        content.as_bytes(),
        EPHEMERAL_FILE_SPEC,
        WriteDurability::Ephemeral,
    )
    .map_err(|error| {
        format!(
            "could not write ephemeral mcp config {}: {error}",
            final_path.display()
        )
    })?;
    Ok(EphemeralFile(final_path))
}

struct ConfigLock(File);

impl ConfigLock {
    fn acquire(config_path: &Path) -> Result<Self, String> {
        let parent = config_path
            .parent()
            .ok_or_else(|| format!("{} has no parent directory", config_path.display()))?;
        fs::create_dir_all(parent)
            .map_err(|error| format!("could not create {}: {error}", parent.display()))?;
        let file_name = config_path
            .file_name()
            .and_then(OsStr::to_str)
            .unwrap_or("config.toml");
        let lock_path = parent.join(format!(".{file_name}.lock"));
        let file = OpenOptions::new()
            .create(true)
            .truncate(false)
            .write(true)
            .mode(PRIVATE_FILE_MODE)
            .open(&lock_path)
            .map_err(|error| format!("could not open lock {}: {error}", lock_path.display()))?;
        file.lock()
            .map_err(|error| format!("could not lock {}: {error}", lock_path.display()))?;
        Ok(Self(file))
    }
}

impl Drop for ConfigLock {
    fn drop(&mut self) {
        let _ = self.0.unlock();
    }
}

fn load_raw_toml(path: &Path) -> Result<toml::Table, String> {
    match read_config_file(path, OwnerPolicy::CurrentUserOrRoot) {
        Ok(Some(content)) => {
            toml::from_str(&content).map_err(|error| format!("{}: {error}", path.display()))
        }
        Ok(None) => Ok(toml::Table::new()),
        Err(error) => Err(error.format_with_path(path)),
    }
}

fn write_raw_toml(path: &Path, table: &toml::Table) -> Result<(), String> {
    let rendered =
        toml::to_string_pretty(table).map_err(|error| format!("could not format toml: {error}"))?;
    state::write_private_in_standard_dir(
        path,
        rendered.as_bytes(),
        CONFIG_TOML_SPEC,
        WriteDurability::Durable,
    )
    .map_err(|error| format!("could not write {}: {error}", path.display()))
}

fn ensure_subtable<'a>(
    table: &'a mut toml::Table,
    key: &str,
) -> Result<&'a mut toml::Table, String> {
    let entry = table
        .entry(key.to_owned())
        .or_insert_with(|| Value::Table(toml::Table::new()));
    entry
        .as_table_mut()
        .ok_or_else(|| format!("[{key}] in config.toml is not a table"))
}

fn server_to_toml(config: &McpServerConfig) -> Value {
    let mut table = toml::Table::new();
    match &config.transport {
        McpTransport::Stdio { command, args, env } => {
            table.insert(
                "command".to_owned(),
                Value::String(command.as_str().to_owned()),
            );
            if !args.is_empty() {
                table.insert(
                    "args".to_owned(),
                    Value::Array(args.iter().cloned().map(Value::String).collect()),
                );
            }
            if !env.is_empty() {
                let mut env_table = toml::Table::new();
                for (key, value) in env {
                    env_table.insert(key.clone(), Value::String(value.clone()));
                }
                table.insert("env".to_owned(), Value::Table(env_table));
            }
        }
        McpTransport::Http { url, headers } => {
            table.insert("url".to_owned(), Value::String(url.as_str().to_owned()));
            if !headers.is_empty() {
                let mut header_table = toml::Table::new();
                for (key, value) in headers {
                    header_table.insert(key.clone(), Value::String(value.clone()));
                }
                table.insert("headers".to_owned(), Value::Table(header_table));
            }
        }
    }
    if let Some(enabled) = config.enabled {
        table.insert("enabled".to_owned(), Value::Boolean(enabled));
    }
    if let Some(allow) = &config.allow {
        table.insert(
            "allow".to_owned(),
            Value::Array(allow.to_names().into_iter().map(Value::String).collect()),
        );
    }
    if !config.deny.is_empty() {
        table.insert(
            "deny".to_owned(),
            Value::Array(
                config
                    .deny
                    .to_names()
                    .into_iter()
                    .map(Value::String)
                    .collect(),
            ),
        );
    }
    Value::Table(table)
}

pub fn write_server(
    path: &Path,
    name: &ServerName,
    config: &McpServerConfig,
) -> Result<(), String> {
    let _lock = ConfigLock::acquire(path)?;
    let mut root = load_raw_toml(path)?;
    let mcp = ensure_subtable(&mut root, "mcp")?;
    let servers = ensure_subtable(mcp, "servers")?;
    let replacing = servers.contains_key(name.as_str());
    if !replacing && servers.len() >= SERVERS_MAX {
        return Err(format!("[mcp.servers] already holds {SERVERS_MAX} servers"));
    }
    servers.insert(name.as_str().to_owned(), server_to_toml(config));
    assert!(servers.len() <= SERVERS_MAX);
    write_raw_toml(path, &root)
}

pub fn import_servers(
    path: &Path,
    discovered: &[DiscoveredServer],
    overwrite: bool,
    dry_run: bool,
) -> Result<ImportSummary, String> {
    let _lock = if dry_run {
        None
    } else {
        Some(ConfigLock::acquire(path)?)
    };
    let mut root = load_raw_toml(path)?;
    let mut existing_names: BTreeSet<String> = root
        .get("mcp")
        .and_then(Value::as_table)
        .and_then(|mcp| mcp.get("servers"))
        .and_then(Value::as_table)
        .map(|servers| servers.keys().cloned().collect())
        .unwrap_or_default();

    let mut summary = ImportSummary {
        records: Vec::with_capacity(discovered.len()),
        imported_count: 0,
        skipped_count: 0,
    };
    let mut to_write: Vec<&DiscoveredServer> = Vec::new();
    for item in discovered {
        let key = item.name.as_str();
        if existing_names.contains(key) && !overwrite {
            summary.skipped_count += 1;
            summary.records.push(ImportRecord {
                name: item.name.clone(),
                origin: item.origin,
                disposition: ImportDisposition::SkippedExisting,
            });
            continue;
        }
        if !existing_names.contains(key) && existing_names.len() >= SERVERS_MAX {
            return Err(format!(
                "[mcp.servers] cannot exceed {SERVERS_MAX} entries while importing {}",
                item.name
            ));
        }
        existing_names.insert(key.to_owned());
        summary.imported_count += 1;
        summary.records.push(ImportRecord {
            name: item.name.clone(),
            origin: item.origin,
            disposition: ImportDisposition::Imported,
        });
        to_write.push(item);
    }
    assert_eq!(
        summary.imported_count + summary.skipped_count,
        discovered.len()
    );
    if !dry_run && !to_write.is_empty() {
        let mcp = ensure_subtable(&mut root, "mcp")?;
        let servers = ensure_subtable(mcp, "servers")?;
        for item in to_write {
            servers.insert(item.name.as_str().to_owned(), server_to_toml(&item.config));
        }
        assert!(servers.len() <= SERVERS_MAX);
        write_raw_toml(path, &root)?;
    }
    Ok(summary)
}

pub fn remove_server(path: &Path, name: &ServerName) -> Result<bool, String> {
    let _lock = ConfigLock::acquire(path)?;
    let mut root = load_raw_toml(path)?;
    let Some(mcp) = root.get_mut("mcp").and_then(Value::as_table_mut) else {
        return Ok(false);
    };
    let removed = mcp
        .get_mut("servers")
        .and_then(Value::as_table_mut)
        .is_some_and(|servers| servers.remove(name.as_str()).is_some());
    if !removed {
        return Ok(false);
    }
    if let Some(defaults) = mcp.get_mut("defaults").and_then(Value::as_table_mut) {
        remove_from_string_array(defaults, "enable", name.as_str())?;
        remove_from_string_array(defaults, "disable", name.as_str())?;
    }
    if let Some(projects) = mcp.get_mut("projects").and_then(Value::as_table_mut) {
        for (_, project_val) in projects.iter_mut() {
            if let Some(project_table) = project_val.as_table_mut() {
                remove_from_string_array(project_table, "enable", name.as_str())?;
                remove_from_string_array(project_table, "disable", name.as_str())?;
                if let Some(overrides) = project_table
                    .get_mut("servers")
                    .and_then(Value::as_table_mut)
                {
                    overrides.remove(name.as_str());
                }
            }
        }
    }
    write_raw_toml(path, &root)?;
    Ok(true)
}

fn remove_from_string_array(
    table: &mut toml::Table,
    key: &str,
    target: &str,
) -> Result<(), String> {
    let Some(value) = table.get_mut(key) else {
        return Ok(());
    };
    let items = value
        .as_array_mut()
        .ok_or_else(|| format!("{key} in config.toml is not an array"))?;
    items.retain(|item| item.as_str() != Some(target));
    Ok(())
}

fn add_to_string_array(table: &mut toml::Table, key: &str, target: &str) -> Result<(), String> {
    let entry = table
        .entry(key.to_owned())
        .or_insert_with(|| Value::Array(Vec::new()));
    let items = entry
        .as_array_mut()
        .ok_or_else(|| format!("{key} in config.toml is not an array"))?;
    if !items.iter().any(|item| item.as_str() == Some(target)) {
        items.push(Value::String(target.to_owned()));
    }
    Ok(())
}

pub fn toggle_server(
    path: &Path,
    name: &ServerName,
    project: Option<&ProjectName>,
    mode: ToggleMode,
) -> Result<bool, String> {
    let _lock = ConfigLock::acquire(path)?;
    let mut root = load_raw_toml(path)?;
    let parsed = parse_table(&root);
    if !parsed.registry.servers.contains_key(name) {
        return Err(format!(
            "mcp server {name:?} is not defined in {}",
            path.display()
        ));
    }
    let currently_enabled = parsed.registry.base_enabled_for(name, project);
    let next = match mode {
        ToggleMode::Enable => true,
        ToggleMode::Disable => false,
        ToggleMode::Flip => !currently_enabled,
    };

    let mcp = ensure_subtable(&mut root, "mcp")?;
    if let Some(project_name) = project {
        let projects = ensure_subtable(mcp, "projects")?;
        let project_table = ensure_subtable(projects, project_name.as_str())?;
        if next {
            remove_from_string_array(project_table, "disable", name.as_str())?;
            add_to_string_array(project_table, "enable", name.as_str())?;
        } else {
            remove_from_string_array(project_table, "enable", name.as_str())?;
            add_to_string_array(project_table, "disable", name.as_str())?;
        }
        if let Some(override_servers) = project_table
            .get_mut("servers")
            .and_then(Value::as_table_mut)
            && let Some(override_table) = override_servers
                .get_mut(name.as_str())
                .and_then(Value::as_table_mut)
        {
            override_table.remove("enabled");
        }
    } else {
        if let Some(defaults) = mcp.get_mut("defaults").and_then(Value::as_table_mut) {
            remove_from_string_array(defaults, "enable", name.as_str())?;
            remove_from_string_array(defaults, "disable", name.as_str())?;
        }
        let servers = ensure_subtable(mcp, "servers")?;
        let server_table = ensure_subtable(servers, name.as_str())?;
        server_table.insert("enabled".to_owned(), Value::Boolean(next));
    }
    let verify = parse_table(&root);
    assert_eq!(verify.registry.base_enabled_for(name, project), next);
    write_raw_toml(path, &root)?;
    Ok(next)
}

#[must_use]
pub fn default_claude_json_path() -> Option<PathBuf> {
    let home = std::env::var_os("HOME").filter(|value| !value.is_empty())?;
    let path = PathBuf::from(home).join(".claude.json");
    path.is_absolute().then_some(path)
}

#[must_use]
pub fn default_codex_config_path() -> Option<PathBuf> {
    let codex_dir = crate::codex::folder()?.into_path_buf();
    Some(codex_dir.join("config.toml"))
}

pub fn discover_native(
    source: ImportSource,
    claude_json: Option<&Path>,
    codex_toml: Option<&Path>,
) -> Result<Vec<DiscoveredServer>, String> {
    let mut found = Vec::new();
    if matches!(source, ImportSource::Claude | ImportSource::All)
        && let Some(path) = claude_json
    {
        found.extend(discover_claude_json(path)?);
    }
    if matches!(source, ImportSource::Codex | ImportSource::All)
        && let Some(path) = codex_toml
    {
        found.extend(discover_codex_toml(path)?);
    }
    assert!(found.len() <= SERVERS_MAX * 2);
    Ok(found)
}

fn read_non_empty_config(path: &Path) -> Result<Option<String>, String> {
    let content = match read_config_file(path, OwnerPolicy::CurrentUserOrRoot) {
        Ok(Some(content)) => content,
        Ok(None) => return Ok(None),
        Err(error) => return Err(error.format_with_path(path)),
    };
    if content.trim().is_empty() {
        return Ok(None);
    }
    Ok(Some(content))
}

fn collect_discovered_servers<'a, V: 'a>(
    entries: impl IntoIterator<Item = (&'a String, &'a V)>,
    origin: ImportOrigin,
    mut parse_entry: impl FnMut(&'a V) -> Option<(McpTransport, Option<bool>)>,
) -> Vec<DiscoveredServer> {
    let mut discovered = Vec::new();
    for (raw_name, value) in entries {
        if discovered.len() >= SERVERS_MAX {
            break;
        }
        let Ok(name) = ServerName::parse(raw_name) else {
            continue;
        };
        let Some((transport, enabled)) = parse_entry(value) else {
            continue;
        };
        discovered.push(DiscoveredServer {
            name,
            origin,
            config: McpServerConfig {
                transport,
                enabled,
                allow: None,
                deny: HarnessSet::new(),
            },
        });
    }
    assert!(discovered.len() <= SERVERS_MAX);
    discovered
}

fn parse_string_array<V>(
    value: Option<&V>,
    as_array: impl FnOnce(&V) -> Option<&Vec<V>>,
    as_str: impl Fn(&V) -> Option<&str>,
) -> Option<Vec<String>> {
    let Some(value) = value else {
        return Some(Vec::new());
    };
    let items = as_array(value)?;
    let mut parsed = Vec::with_capacity(items.len());
    for item in items {
        parsed.push(as_str(item)?.to_owned());
    }
    Some(parsed)
}

fn extend_string_map<'a, V: 'a, I>(
    target: &mut BTreeMap<String, String>,
    value: Option<&'a V>,
    as_map: impl FnOnce(&'a V) -> Option<I>,
    as_str: impl Fn(&'a V) -> Option<&'a str>,
) -> Option<()>
where
    I: IntoIterator<Item = (&'a String, &'a V)>,
{
    let Some(value) = value else {
        return Some(());
    };
    for (key, entry) in as_map(value)? {
        target.insert(key.clone(), as_str(entry)?.to_owned());
    }
    Some(())
}

fn parse_string_map<'a, V: 'a, I>(
    value: Option<&'a V>,
    as_map: impl FnOnce(&'a V) -> Option<I>,
    as_str: impl Fn(&'a V) -> Option<&'a str>,
) -> Option<BTreeMap<String, String>>
where
    I: IntoIterator<Item = (&'a String, &'a V)>,
{
    let mut parsed = BTreeMap::new();
    extend_string_map(&mut parsed, value, as_map, as_str)?;
    Some(parsed)
}

fn discover_claude_json(path: &Path) -> Result<Vec<DiscoveredServer>, String> {
    let Some(content) = read_non_empty_config(path)? else {
        return Ok(Vec::new());
    };
    let root: JsonValue =
        serde_json::from_str(&content).map_err(|error| format!("{}: {error}", path.display()))?;
    let Some(servers) = root.get("mcpServers").and_then(JsonValue::as_object) else {
        return Ok(Vec::new());
    };
    Ok(collect_discovered_servers(
        servers,
        ImportOrigin::Claude,
        |value| {
            let object = value.as_object()?;
            let transport = parse_json_transport(object)?;
            Some((transport, Some(true)))
        },
    ))
}

fn parse_json_transport(object: &JsonMap<String, JsonValue>) -> Option<McpTransport> {
    if let Some(raw_command) = object.get("command").and_then(JsonValue::as_str) {
        let command = ServerCommand::parse(raw_command).ok()?;
        let args = parse_string_array(object.get("args"), JsonValue::as_array, JsonValue::as_str)?;
        let env = parse_string_map(object.get("env"), JsonValue::as_object, JsonValue::as_str)?;
        return McpTransport::stdio(command, args, env).ok();
    }
    if let Some(raw_url) = object.get("url").and_then(JsonValue::as_str) {
        let url = ServerUrl::parse(raw_url).ok()?;
        let headers = parse_string_map(
            object.get("headers"),
            JsonValue::as_object,
            JsonValue::as_str,
        )?;
        return McpTransport::http(url, headers).ok();
    }
    None
}

fn discover_codex_toml(path: &Path) -> Result<Vec<DiscoveredServer>, String> {
    let Some(content) = read_non_empty_config(path)? else {
        return Ok(Vec::new());
    };
    let root: toml::Table =
        toml::from_str(&content).map_err(|error| format!("{}: {error}", path.display()))?;
    let Some(servers) = root.get("mcp_servers").and_then(Value::as_table) else {
        return Ok(Vec::new());
    };
    Ok(collect_discovered_servers(
        servers,
        ImportOrigin::Codex,
        |value| {
            let table = value.as_table()?;
            let transport = parse_codex_transport(table)?;
            let enabled = table.get("enabled").and_then(Value::as_bool);
            Some((transport, enabled))
        },
    ))
}

fn parse_codex_transport(table: &toml::Table) -> Option<McpTransport> {
    if let Some(raw_command) = table.get("command").and_then(Value::as_str) {
        let command = ServerCommand::parse(raw_command).ok()?;
        let args = parse_string_array(table.get("args"), Value::as_array, Value::as_str)?;
        let mut env = parse_string_map(table.get("env"), Value::as_table, Value::as_str)?;
        if let Some(env_vars) = table.get("env_vars") {
            let items = env_vars.as_array()?;
            for item in items {
                let var = item.as_str()?;
                if !is_valid_env_var_name(var) {
                    return None;
                }
                env.entry(var.to_owned())
                    .or_insert_with(|| format!("${{{var}}}"));
            }
        }
        return McpTransport::stdio(command, args, env).ok();
    }
    if let Some(raw_url) = table.get("url").and_then(Value::as_str) {
        let url = ServerUrl::parse(raw_url).ok()?;
        let mut headers = BTreeMap::new();
        for key in ["http_headers", "headers"] {
            extend_string_map(&mut headers, table.get(key), Value::as_table, Value::as_str)?;
        }
        if let Some(value) = table.get("env_http_headers") {
            let map = value.as_table()?;
            for (header_key, entry) in map {
                let var = entry.as_str()?;
                if !is_valid_env_var_name(var) {
                    return None;
                }
                headers.insert(header_key.clone(), format!("${{{var}}}"));
            }
        }
        if let Some(value) = table.get("bearer_token_env_var") {
            let var = value.as_str()?;
            if !is_valid_env_var_name(var) {
                return None;
            }
            headers.insert("Authorization".to_owned(), format!("Bearer ${{{var}}}"));
        }
        return McpTransport::http(url, headers).ok();
    }
    None
}

#[cfg(test)]
mod tests {
    use std::os::unix::fs::PermissionsExt as _;

    use super::*;

    fn server_name(raw: &str) -> ServerName {
        ServerName::parse(raw).unwrap()
    }

    fn project_name(raw: &str) -> ProjectName {
        ProjectName::parse(raw).unwrap()
    }

    #[test]
    fn parses_stdio_and_http_servers_with_defaults_and_projects() {
        let parsed = parse(
            r#"
[mcp.defaults]
enabled = true
deny_harnesses = ["codex"]

[mcp.servers.github]
command = "npx"
args = ["-y", "@modelcontextprotocol/server-github"]
env = { GITHUB_TOKEN = "${GITHUB_TOKEN}" }
allow = ["claude", "codex"]

[mcp.servers.linear]
url = "https://mcp.linear.app/mcp"
headers = { Authorization = "Bearer ${LINEAR_TOKEN}" }

[mcp.servers.postgres]
command = "pg-mcp"
enabled = false

[mcp.projects.lune]
enable = ["postgres"]
disable = ["linear"]

[mcp.projects.lune.servers.github]
env = { GITHUB_ORG = "lorenzolfm" }
"#,
        );
        assert_eq!(parsed.warnings, Vec::<String>::new());
        assert_eq!(parsed.registry.servers.len(), 3);

        let global_claude = parsed
            .registry
            .resolve_for_harness(Harness::ClaudeCode, None);
        let global_names: Vec<&str> = global_claude.iter().map(|(n, _)| n.as_str()).collect();
        assert_eq!(global_names, vec!["github", "linear"]);

        let global_codex = parsed.registry.resolve_for_harness(Harness::Codex, None);
        assert_eq!(global_codex, Vec::new());

        let global_pi = parsed.registry.resolve_for_harness(Harness::Pi, None);
        assert_eq!(global_pi, Vec::new());

        let lune = project_name("lune");
        let lune_claude = parsed
            .registry
            .resolve_for_harness(Harness::ClaudeCode, Some(&lune));
        let lune_names: Vec<&str> = lune_claude.iter().map(|(n, _)| n.as_str()).collect();
        assert_eq!(lune_names, vec!["github", "postgres"]);
        match &lune_claude[0].1 {
            McpTransport::Stdio { env, .. } => {
                assert_eq!(
                    env.get("GITHUB_TOKEN").map(String::as_str),
                    Some("${GITHUB_TOKEN}")
                );
                assert_eq!(
                    env.get("GITHUB_ORG").map(String::as_str),
                    Some("lorenzolfm")
                );
            }
            McpTransport::Http { .. } => panic!("expected stdio"),
        }

        let lune_agy = parsed
            .registry
            .resolve_for_harness(Harness::Antigravity, Some(&lune));
        assert_eq!(lune_agy, Vec::new());
    }

    #[test]
    fn explicit_server_enabled_overrides_defaults_disable() {
        let parsed = parse(
            r#"
[mcp.defaults]
disable = ["github"]

[mcp.servers.github]
command = "gh-mcp"
enabled = true
"#,
        );
        assert_eq!(parsed.warnings, Vec::<String>::new());
        let resolved = parsed
            .registry
            .resolve_for_harness(Harness::ClaudeCode, None);
        assert_eq!(resolved.len(), 1);
        assert_eq!(resolved[0].0.as_str(), "github");
    }

    #[test]
    fn rejects_unknown_fields_mixed_overrides_and_invalid_transports_with_warnings() {
        let parsed = parse(
            r#"
[mcp.servers.unknown_field]
command = "foo"
bogus = true

[mcp.servers.both]
command = "foo"
url = "https://example.com"

[mcp.servers.bad_harness]
command = "foo"
allow = ["vim"]

[mcp.servers.good]
command = "ok-mcp"

[mcp.projects.lune.servers.good]
headers = { Authorization = "Bearer x" }

[mcp.projects.other.servers.good]
command = "a"
url = "https://example.com"
"#,
        );
        assert_eq!(parsed.warnings.len(), 5, "{:?}", parsed.warnings);
        assert_eq!(parsed.registry.servers.len(), 1);
        assert!(parsed.registry.servers.contains_key(&server_name("good")));
    }

    #[test]
    fn env_expansion_replaces_vars_and_revalidates_without_leaking_values() {
        let lookup = |var: &str| match var {
            "SECRET_A" => Some("super-secret-value".to_owned()),
            "BAD_HOST" => Some("evil.com\r\nX-Injected: 1".to_owned()),
            _ => None,
        };
        let expanded = expand_env_refs("Bearer ${SECRET_A}", &lookup).unwrap();
        assert_eq!(expanded, "Bearer super-secret-value");

        let err = expand_env_refs("Bearer ${MISSING_TOKEN}", &lookup).unwrap_err();
        assert_eq!(err, "missing environment variable MISSING_TOKEN");

        let err = expand_env_refs("${TOKEN:-super-secret-default}", &lookup).unwrap_err();
        assert!(!err.contains("super-secret-default"), "{err}");

        let http = McpTransport::http(
            ServerUrl::parse("https://${BAD_HOST}/mcp").unwrap(),
            BTreeMap::new(),
        )
        .unwrap();
        assert!(expand_transport(&http, &lookup).is_err());
    }

    #[test]
    fn prepare_from_registry_uses_0600_files_for_claude_and_secret_free_env_refs_for_codex() {
        let parsed = parse(
            r#"
[mcp.servers.github]
command = "gh-mcp"
args = ["--repo", "${REPO}"]
env = { GH_TOKEN = "${GH_TOKEN}", STATIC = "ok" }

[mcp.servers.linear]
url = "https://mcp.linear.app/mcp"
headers = { Authorization = "Bearer ${LIN_TOKEN}", X-Key = "${API_KEY}", X-Static = "v1" }
"#,
        );
        assert_eq!(parsed.warnings, Vec::<String>::new());
        let dir = tempfile::tempdir().unwrap();
        fs::set_permissions(dir.path(), fs::Permissions::from_mode(0o700)).unwrap();
        let lookup = |name: &str| match name {
            "REPO" => Some("lorenzolfm/lune".to_owned()),
            "GH_TOKEN" => Some("ghp_123".to_owned()),
            "LIN_TOKEN" => Some("lin_456".to_owned()),
            "API_KEY" => Some("key_789".to_owned()),
            _ => None,
        };

        let claude = prepare_from_registry(
            &parsed.registry,
            Harness::ClaudeCode,
            None,
            dir.path(),
            1,
            &lookup,
        )
        .unwrap();
        assert_eq!(claude.args.len(), 2);
        assert_eq!(claude.args[0], "--mcp-config");
        let claude_file = claude.artifact.as_ref().unwrap().path().to_path_buf();
        assert_eq!(
            fs::metadata(&claude_file).unwrap().permissions().mode() & 0o777,
            0o600
        );
        let claude_json: JsonValue =
            serde_json::from_str(&fs::read_to_string(&claude_file).unwrap()).unwrap();
        assert_eq!(claude_json["mcpServers"]["github"]["command"], "gh-mcp");
        assert_eq!(
            claude_json["mcpServers"]["github"]["env"]["GH_TOKEN"],
            "ghp_123"
        );
        assert_eq!(claude_json["mcpServers"]["linear"]["type"], "http");
        assert_eq!(
            claude_json["mcpServers"]["linear"]["headers"]["Authorization"],
            "Bearer lin_456"
        );
        drop(claude);
        assert!(!claude_file.exists());

        let agy = prepare_from_registry(
            &parsed.registry,
            Harness::Antigravity,
            None,
            dir.path(),
            2,
            &lookup,
        )
        .unwrap();
        assert_eq!(agy.args, Vec::<String>::new());
        assert!(agy.artifact.is_none());
        assert!(agy.unsupported.is_some());

        let pi = prepare_from_registry(&parsed.registry, Harness::Pi, None, dir.path(), 3, &lookup)
            .unwrap();
        assert_eq!(pi.args, Vec::<String>::new());
        assert!(pi.artifact.is_none());
        assert!(pi.unsupported.is_some());

        let codex = prepare_from_registry(
            &parsed.registry,
            Harness::Codex,
            None,
            dir.path(),
            4,
            &lookup,
        )
        .unwrap();
        assert!(codex.artifact.is_none());
        assert_eq!(codex.args.len(), 4);
        assert_eq!(codex.args[0], "--config");
        assert!(codex.args[1].starts_with("mcp_servers.github={"));
        assert!(codex.args[1].contains("command=\"gh-mcp\""));
        assert!(codex.args[1].contains("env_vars=[\"GH_TOKEN\"]"));
        assert!(codex.args[1].contains("env={STATIC=\"ok\"}"));
        assert!(!codex.args[1].contains("ghp_123"));
        assert!(codex.args[3].starts_with("mcp_servers.linear={"));
        assert!(codex.args[3].contains("bearer_token_env_var=\"LIN_TOKEN\""));
        assert!(codex.args[3].contains("env_http_headers={X-Key=\"API_KEY\"}"));
        assert!(codex.args[3].contains("http_headers={X-Static=\"v1\"}"));
        assert!(!codex.args[3].contains("lin_456"));
        assert!(!codex.args[3].contains("key_789"));
    }

    #[test]
    fn codex_skips_dotted_server_names_and_secret_leaking_placeholders() {
        let dir = tempfile::tempdir().unwrap();
        let lookup = |_: &str| Some("super-secret".to_owned());
        let parsed = parse(
            r#"
[mcp.servers.api]
url = "https://example.com/mcp"
headers = { X-Auth = "Token ${TOK}" }

[mcp.servers.gh]
command = "echo"
env = { TOKEN = "${GH_TOKEN}" }

[mcp.servers.good]
command = "echo"

[mcp.servers."my.srv"]
command = "echo"
"#,
        );
        assert_eq!(parsed.warnings, Vec::<String>::new());
        let codex = prepare_from_registry(
            &parsed.registry,
            Harness::Codex,
            None,
            dir.path(),
            1,
            &lookup,
        )
        .unwrap();
        assert_eq!(
            codex.args,
            ["--config", "mcp_servers.good={command=\"echo\"}"]
        );
        let names: Vec<&str> = codex.skipped.iter().map(|it| it.name.as_str()).collect();
        assert_eq!(names, ["api", "gh", "my.srv"]);
        let warning = skipped_warning(Harness::Codex, &codex.skipped).unwrap();
        assert!(!warning.contains("super-secret"), "{warning}");
    }

    const GOOD_AND_BROKEN: &str = r#"
[mcp.servers.broken]
command = "broken-mcp"
args = ["${SET}", "${UNSET}"]

[mcp.servers.first]
command = "first-mcp"

[mcp.servers.last]
url = "https://example.com/mcp"
"#;

    const ALL_BROKEN: &str = r#"
[mcp.servers.one]
command = "one-mcp"
args = ["${UNSET}"]

[mcp.servers.two]
url = "https://${SET}/mcp"
"#;

    fn prepared(config: &str, harness: Harness, runtime_dir: &Path) -> PreparedMcp {
        let parsed = parse(config);
        assert_eq!(parsed.warnings, Vec::<String>::new());
        let lookup = |name: &str| (name == "SET").then(|| "super secret".to_owned());
        prepare_from_registry(&parsed.registry, harness, None, runtime_dir, 1, &lookup).unwrap()
    }

    #[test]
    fn one_broken_server_is_skipped_and_the_others_are_injected() {
        let dir = tempfile::tempdir().unwrap();
        fs::set_permissions(dir.path(), fs::Permissions::from_mode(0o700)).unwrap();

        let claude = prepared(GOOD_AND_BROKEN, Harness::ClaudeCode, dir.path());
        let file = claude.artifact.as_ref().unwrap().path();
        let json: JsonValue = serde_json::from_str(&fs::read_to_string(file).unwrap()).unwrap();
        let servers: Vec<&String> = json["mcpServers"].as_object().unwrap().keys().collect();
        assert_eq!(servers, ["first", "last"]);
        assert_eq!(
            skipped_warning(Harness::ClaudeCode, &claude.skipped).unwrap(),
            "claude opens without MCP server broken: missing environment variable UNSET"
        );

        let codex = prepared(GOOD_AND_BROKEN, Harness::Codex, dir.path());
        assert_eq!(
            codex.args,
            [
                "--config",
                "mcp_servers.first={command=\"first-mcp\"}",
                "--config",
                "mcp_servers.last={url=\"https://example.com/mcp\"}",
            ]
        );
        assert_eq!(
            skipped_warning(Harness::Codex, &codex.skipped).unwrap(),
            "codex opens without MCP server broken: missing environment variable UNSET"
        );
    }

    #[test]
    fn when_every_server_is_broken_nothing_is_injected_and_each_is_named() {
        for harness in [Harness::ClaudeCode, Harness::Codex] {
            let dir = tempfile::tempdir().unwrap();
            let all = prepared(ALL_BROKEN, harness, dir.path());
            assert_eq!(all.args, Vec::<String>::new());
            assert_eq!(all.artifact, None);
            assert_eq!(fs::read_dir(dir.path()).unwrap().count(), 0);
            assert_eq!(
                skipped_warning(harness, &all.skipped).unwrap(),
                format!(
                    "{} opens without 2 MCP servers: one (missing environment variable UNSET), \
                     two (expanded url must not contain spaces or control characters)",
                    harness.program()
                )
            );
        }
    }

    #[test]
    fn strip_ephemeral_mcp_args_removes_only_lune_managed_files() {
        let runtime = Path::new("/tmp/lune-1000");
        let mut args = vec![
            "--resume".to_owned(),
            "abc".to_owned(),
            "--mcp-config".to_owned(),
            "/tmp/lune-1000/mcp/claude-1-99-1.json".to_owned(),
            "--model".to_owned(),
            "sonnet".to_owned(),
        ];
        assert!(strip_ephemeral_mcp_args(
            Harness::ClaudeCode,
            &mut args,
            runtime,
            None
        ));
        assert_eq!(args, vec!["--resume", "abc", "--model", "sonnet"]);

        let mut custom = vec![
            "--resume".to_owned(),
            "abc".to_owned(),
            "--mcp-config".to_owned(),
            "/home/user/my-mcp.json".to_owned(),
        ];
        assert!(!strip_ephemeral_mcp_args(
            Harness::ClaudeCode,
            &mut custom,
            runtime,
            None
        ));
        assert_eq!(custom.len(), 4);
    }

    #[test]
    fn write_toggle_and_remove_preserve_unrelated_config_sections() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("config.toml");
        fs::write(&path, "theme = \"dark\"\n").unwrap();
        fs::set_permissions(&path, fs::Permissions::from_mode(0o600)).unwrap();

        let demo = server_name("demo");
        let lune = project_name("lune");
        let server = McpServerConfig {
            transport: McpTransport::stdio(
                ServerCommand::parse("npx").unwrap(),
                vec!["-y".to_owned(), "mcp-server".to_owned()],
                BTreeMap::from([("TOKEN".to_owned(), "${TOKEN}".to_owned())]),
            )
            .unwrap(),
            enabled: Some(true),
            allow: None,
            deny: HarnessSet::new(),
        };
        write_server(&path, &demo, &server).unwrap();
        let saved = fs::read_to_string(&path).unwrap();
        assert!(saved.contains("theme = \"dark\""));
        assert!(saved.contains("${TOKEN}"));

        let disabled = toggle_server(&path, &demo, Some(&lune), ToggleMode::Disable).unwrap();
        assert!(!disabled);
        let loaded = load_from(&path);
        assert_eq!(
            loaded
                .registry
                .resolve_for_harness(Harness::ClaudeCode, Some(&lune)),
            Vec::new()
        );
        assert_eq!(
            loaded
                .registry
                .resolve_for_harness(Harness::ClaudeCode, None)
                .len(),
            1
        );

        let reenabled = toggle_server(&path, &demo, Some(&lune), ToggleMode::Flip).unwrap();
        assert!(reenabled);

        assert!(remove_server(&path, &demo).unwrap());
        let after = load_from(&path);
        assert!(after.registry.servers.is_empty());
        assert!(
            fs::read_to_string(&path)
                .unwrap()
                .contains("theme = \"dark\"")
        );
    }

    #[test]
    fn discover_and_batched_import_handle_duplicate_names_without_clobbering() {
        let dir = tempfile::tempdir().unwrap();
        let config_path = dir.path().join("config.toml");
        let claude_path = dir.path().join(".claude.json");
        let claude_raw = r#"{
  "mcpServers": {
    "github": { "command": "npx", "args": ["-y", "gh-mcp"], "env": { "TOK": "${TOK}" } },
    "remote": { "url": "https://example.com/mcp", "headers": { "X-Key": "abc" } }
  }
}"#;
        fs::write(&claude_path, claude_raw).unwrap();
        fs::set_permissions(&claude_path, fs::Permissions::from_mode(0o600)).unwrap();

        let codex_path = dir.path().join("codex.toml");
        let codex_raw = r#"
[mcp_servers.github]
command = "codex-gh-mcp"

[mcp_servers.postgres]
command = "pg-mcp"
args = ["--readonly"]
env_vars = ["PGPASSWORD"]

[mcp_servers.linear]
url = "https://mcp.linear.app/mcp"
bearer_token_env_var = "LIN"
"#;
        fs::write(&codex_path, codex_raw).unwrap();
        fs::set_permissions(&codex_path, fs::Permissions::from_mode(0o600)).unwrap();

        let found =
            discover_native(ImportSource::All, Some(&claude_path), Some(&codex_path)).unwrap();
        let summary = import_servers(&config_path, &found, false, false).unwrap();
        assert_eq!(summary.imported_count, 4);
        assert_eq!(summary.skipped_count, 1);

        let loaded = load_from(&config_path);
        match &loaded.registry.servers[&server_name("github")].transport {
            McpTransport::Stdio { command, .. } => assert_eq!(command.as_str(), "npx"),
            McpTransport::Http { .. } => panic!("expected stdio"),
        }
        assert_eq!(fs::read_to_string(&claude_path).unwrap(), claude_raw);
        assert_eq!(fs::read_to_string(&codex_path).unwrap(), codex_raw);
    }

    #[test]
    fn should_skip_injection_respects_headless_review_and_management_subcommands() {
        assert!(should_skip_injection(
            Harness::ClaudeCode,
            &["--strict-mcp-config".to_owned()]
        ));
        assert!(should_skip_injection(
            Harness::ClaudeCode,
            &["mcp".to_owned(), "list".to_owned()]
        ));
        assert!(should_skip_injection(
            Harness::ClaudeCode,
            &["--version".to_owned()]
        ));
        assert!(should_skip_injection(Harness::Pi, &["--no-mcp".to_owned()]));
        assert!(should_skip_injection(
            Harness::Codex,
            &["--config".to_owned(), "mcp_servers={}".to_owned()]
        ));
        assert!(should_skip_injection(
            Harness::Codex,
            &["--config=mcp_servers={}".to_owned()]
        ));
        assert!(should_skip_injection(Harness::Codex, &["login".to_owned()]));
        assert!(should_skip_injection(
            Harness::Antigravity,
            &[
                "--settings".to_owned(),
                "{\"toolPermission\":\"strict\"}".to_owned()
            ]
        ));
        assert!(!should_skip_injection(
            Harness::Antigravity,
            &["-i".to_owned(), "--no-mcp".to_owned()]
        ));
        assert!(!should_skip_injection(
            Harness::ClaudeCode,
            &["--model".to_owned(), "sonnet".to_owned()]
        ));
    }

    #[test]
    fn preflight_detects_missing_vars_daemon_drift_and_codex_issues_without_leaking_values() {
        let raw = r#"
[mcp.servers.healthy]
command = "npx"
env = { OK_TOKEN = "${OK_TOKEN}" }

[mcp.servers."my.dotted"]
command = "npx"
env = { API_KEY = "${OTHER_TOKEN}" }

[mcp.servers.remote]
url = "https://example.com/mcp"
headers = { X-Custom = "prefix-${REMOTE_SECRET}" }

[mcp.servers.pi_only]
command = "pi-mcp"
allow = ["pi"]
"#;
        let loaded = parse(raw);
        assert!(loaded.warnings.is_empty(), "{:?}", loaded.warnings);

        let current_env = |name: &str| match name {
            "OK_TOKEN" => Some("super-secret-ok-value".to_owned()),
            "REMOTE_SECRET" => Some("super-secret-remote-value".to_owned()),
            _ => None,
        };
        let daemon_env = |name: &str| match name {
            "OK_TOKEN" => Some("super-secret-ok-value".to_owned()),
            _ => None,
        };

        let report = preflight_registry(&loaded.registry, None, &current_env, Some(&daemon_env));
        assert_eq!(report.server_count, 4);
        assert_eq!(report.enabled_count, 4);
        assert!(report.daemon_env_checked);
        assert!(report.has_errors());

        let joined = format!("{report:?}");
        assert!(!joined.contains("super-secret-ok-value"));
        assert!(!joined.contains("super-secret-remote-value"));

        assert!(report.issues.iter().any(|issue| {
            issue.server == server_name("my.dotted")
                && issue.severity == PreflightSeverity::Error
                && issue.message.contains("OTHER_TOKEN")
        }));
        assert!(report.issues.iter().any(|issue| {
            issue.server == server_name("my.dotted")
                && issue.harness == Some(Harness::Codex)
                && issue.message.contains("'.'")
        }));
        assert!(report.issues.iter().any(|issue| {
            issue.server == server_name("my.dotted")
                && issue.harness == Some(Harness::Codex)
                && issue.message.contains("API_KEY")
        }));
        assert!(report.issues.iter().any(|issue| {
            issue.server == server_name("remote")
                && issue.severity == PreflightSeverity::Error
                && issue.message.contains("REMOTE_SECRET")
                && issue.message.contains("missing in running luned")
        }));
        assert!(report.issues.iter().any(|issue| {
            issue.server == server_name("remote")
                && issue.harness == Some(Harness::Codex)
                && issue.message.contains("X-Custom")
        }));
        assert!(report.issues.iter().any(|issue| {
            issue.server == server_name("pi_only")
                && issue.severity == PreflightSeverity::Warning
                && issue.harness == Some(Harness::Pi)
        }));
        assert!(
            !report
                .issues
                .iter()
                .any(|issue| issue.server == server_name("healthy"))
        );

        let env_map = EnvMap::from_entries(&[OsString::from("SECRET_KEY=do-not-leak-me")]);
        assert!(!format!("{env_map:?}").contains("do-not-leak-me"));
        assert_eq!(
            env_map.lookup("SECRET_KEY").as_deref(),
            Some("do-not-leak-me")
        );
    }

    #[test]
    fn preflight_refuses_what_a_launch_refuses_and_only_warns_of_this_shell_alone() {
        let loaded = parse(
            r#"
[mcp.servers.tool]
command = "${TOOL}"
allow = ["codex"]
"#,
        );
        let set = |_: &str| Some("tool-mcp".to_owned());
        let blank = |_: &str| Some(String::new());
        let severities = |shell: &EnvLookup<'_>, daemon: Option<&EnvLookup<'_>>| {
            let report = preflight_registry(&loaded.registry, None, &shell, daemon);
            report
                .issues
                .into_iter()
                .map(|issue| (issue.harness, issue.severity))
                .collect::<Vec<_>>()
        };
        let codex = Some(Harness::Codex);
        let refused = [(codex, PreflightSeverity::Error)];
        assert_eq!(severities(&set, Some(&set)), []);
        assert_eq!(severities(&blank, None), refused);
        assert_eq!(severities(&blank, Some(&blank)), refused);
        assert_eq!(severities(&set, Some(&blank)), refused);
        assert_eq!(
            severities(&blank, Some(&set)),
            [(codex, PreflightSeverity::Warning)]
        );
    }

    #[test]
    fn preflight_names_an_unsupported_harness_only_where_a_server_is_sent_to_it() {
        let loaded = parse(
            r#"
[mcp.defaults]
allow_harnesses = ["claude", "pi"]

[mcp.servers.claude_only]
command = "npx"
allow = ["claude"]

[mcp.servers.both]
command = "npx"
"#,
        );
        let report = preflight_registry(&loaded.registry, None, &|_: &str| None, None);
        let named: Vec<_> = report
            .issues
            .iter()
            .map(|issue| (issue.server.as_str(), issue.harness))
            .collect();
        assert_eq!(named, [("both", Some(Harness::Pi))]);
    }

    #[test]
    fn unsupported_harness_warnings_notes_pi_and_agy_when_targeted() {
        let loaded = parse(
            r#"
[mcp.servers.github]
command = "npx"
"#,
        );
        let warnings = loaded.registry.unsupported_harness_warnings(None);
        assert!(warnings.iter().any(|w| w.contains("pi:")));
        assert!(warnings.iter().any(|w| w.contains("agy:")));
    }

    #[test]
    fn project_allow_and_deny_overrides_control_unsupported_harness_warnings() {
        let parsed = parse(
            r#"
[mcp.servers.github]
command = "gh-mcp"
allow = ["claude"]

[mcp.servers.linear]
url = "https://mcp.linear.app/mcp"

[mcp.projects.allow_pi]
disable = ["linear"]

[mcp.projects.allow_pi.servers.github]
allow = ["claude", "pi"]

[mcp.projects.deny_pi.servers.linear]
deny = ["pi"]
"#,
        );
        assert_eq!(parsed.warnings, Vec::<String>::new());
        let dir = tempfile::tempdir().unwrap();
        let lookup = |_: &str| None;

        let global_pi =
            prepare_from_registry(&parsed.registry, Harness::Pi, None, dir.path(), 1, &lookup)
                .unwrap();
        assert!(global_pi.unsupported.is_some());

        let deny_pi = project_name("deny_pi");
        let denied = prepare_from_registry(
            &parsed.registry,
            Harness::Pi,
            Some(&deny_pi),
            dir.path(),
            2,
            &lookup,
        )
        .unwrap();
        assert_eq!(denied.unsupported, None);

        let allow_pi = project_name("allow_pi");
        let allowed = prepare_from_registry(
            &parsed.registry,
            Harness::Pi,
            Some(&allow_pi),
            dir.path(),
            3,
            &lookup,
        )
        .unwrap();
        assert!(allowed.unsupported.is_some());
        assert_eq!(
            parsed
                .registry
                .resolve_for_harness(Harness::Pi, Some(&allow_pi)),
            Vec::new()
        );
    }

    #[test]
    fn discover_native_handles_empty_missing_malformed_and_non_string_configs() {
        let dir = tempfile::tempdir().unwrap();
        let missing_claude = dir.path().join("missing.json");
        let missing_codex = dir.path().join("missing.toml");
        assert_eq!(
            discover_native(
                ImportSource::All,
                Some(&missing_claude),
                Some(&missing_codex)
            )
            .unwrap(),
            Vec::new()
        );

        let empty_claude = dir.path().join("empty.json");
        let empty_codex = dir.path().join("empty.toml");
        fs::write(&empty_claude, "   \n\t ").unwrap();
        fs::set_permissions(&empty_claude, fs::Permissions::from_mode(0o600)).unwrap();
        fs::write(&empty_codex, "\n  ").unwrap();
        fs::set_permissions(&empty_codex, fs::Permissions::from_mode(0o600)).unwrap();
        assert_eq!(
            discover_native(ImportSource::All, Some(&empty_claude), Some(&empty_codex)).unwrap(),
            Vec::new()
        );

        let bad_claude = dir.path().join("bad.json");
        fs::write(&bad_claude, "{not json").unwrap();
        fs::set_permissions(&bad_claude, fs::Permissions::from_mode(0o600)).unwrap();
        let claude_err =
            discover_native(ImportSource::Claude, Some(&bad_claude), None).unwrap_err();
        assert!(claude_err.contains(&bad_claude.display().to_string()));

        let bad_codex = dir.path().join("bad.toml");
        fs::write(&bad_codex, "[mcp_servers\n").unwrap();
        fs::set_permissions(&bad_codex, fs::Permissions::from_mode(0o600)).unwrap();
        let codex_err = discover_native(ImportSource::Codex, None, Some(&bad_codex)).unwrap_err();
        assert!(codex_err.contains(&bad_codex.display().to_string()));

        let mixed_claude = dir.path().join("mixed.json");
        fs::write(
            &mixed_claude,
            r#"{
  "mcpServers": {
    "bad_args": { "command": "npx", "args": [123] },
    "bad_env": { "command": "npx", "env": { "A": 1 } },
    "bad_headers": { "url": "https://example.com/mcp", "headers": { "X": false } },
    "good": { "command": "npx", "args": ["-y"] }
  }
}"#,
        )
        .unwrap();
        fs::set_permissions(&mixed_claude, fs::Permissions::from_mode(0o600)).unwrap();
        let claude_found =
            discover_native(ImportSource::Claude, Some(&mixed_claude), None).unwrap();
        assert_eq!(claude_found.len(), 1);
        assert_eq!(claude_found[0].name.as_str(), "good");
        assert_eq!(claude_found[0].config.enabled, Some(true));

        let mixed_codex = dir.path().join("mixed.toml");
        fs::write(
            &mixed_codex,
            r#"
[mcp_servers.bad_args]
command = "pg-mcp"
args = [1]

[mcp_servers.bad_env]
command = "pg-mcp"
env = { A = 2 }

[mcp_servers.bad_headers]
url = "https://example.com/mcp"
http_headers = { X = 3 }

[mcp_servers.precedence]
url = "https://example.com/mcp"
enabled = false
http_headers = { X-Order = "first", Authorization = "Basic a" }
headers = { X-Order = "second" }
env_http_headers = { X-Order = "ENV_VAL" }
bearer_token_env_var = "BEARER_TOK"
"#,
        )
        .unwrap();
        fs::set_permissions(&mixed_codex, fs::Permissions::from_mode(0o600)).unwrap();
        let codex_found = discover_native(ImportSource::Codex, None, Some(&mixed_codex)).unwrap();
        assert_eq!(codex_found.len(), 1);
        assert_eq!(codex_found[0].name.as_str(), "precedence");
        assert_eq!(codex_found[0].config.enabled, Some(false));
        match &codex_found[0].config.transport {
            McpTransport::Http { headers, .. } => {
                assert_eq!(
                    headers.get("X-Order").map(String::as_str),
                    Some("${ENV_VAL}")
                );
                assert_eq!(
                    headers.get("Authorization").map(String::as_str),
                    Some("Bearer ${BEARER_TOK}")
                );
            }
            McpTransport::Stdio { .. } => panic!("expected http"),
        }
    }
}

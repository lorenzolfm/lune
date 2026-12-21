use std::collections::{BTreeMap, BTreeSet};
use std::ffi::OsStr;
use std::fs::{self, OpenOptions};
use std::io::{ErrorKind, Write as _};
use std::os::unix::fs::{OpenOptionsExt as _, PermissionsExt as _};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};

use lune_domain::agent::Harness;
use serde::{Deserialize, Serialize};
use serde_json::{Map as JsonMap, Value as JsonValue};
use toml::Value;

use crate::config_file::{OwnerPolicy, config_path, read_config_file};
use crate::log;

const SERVERS_MAX: usize = 64;
const PROJECTS_MAX: usize = 128;
const ARGS_MAX: usize = 64;
const MAP_ENTRIES_MAX: usize = 64;
const NAME_BYTES_MAX: usize = 128;
const MCP_DIR: &str = "mcp";
const PRIVATE_DIR_MODE: u32 = 0o700;
const PRIVATE_FILE_MODE: u32 = 0o600;

const _: () = assert!(SERVERS_MAX > 0);
const _: () = assert!(PROJECTS_MAX > 0);
const _: () = assert!(ARGS_MAX > 0);
const _: () = assert!(MAP_ENTRIES_MAX > 0);
const _: () = assert!(NAME_BYTES_MAX > 0);

static ARTIFACT_SEQ: AtomicU64 = AtomicU64::new(1);

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct HarnessSet([bool; Harness::ALL.len()]);

impl HarnessSet {
    #[must_use]
    pub const fn new() -> Self {
        Self([false; Harness::ALL.len()])
    }

    pub fn insert(&mut self, harness: Harness) {
        self.0[harness as usize] = true;
    }

    #[must_use]
    pub const fn contains(&self, harness: Harness) -> bool {
        self.0[harness as usize]
    }

    #[must_use]
    pub fn is_empty(&self) -> bool {
        !self.0.iter().any(|&set| set)
    }

    #[must_use]
    pub fn to_names(&self) -> Vec<String> {
        Harness::ALL
            .into_iter()
            .filter(|&harness| self.contains(harness))
            .map(|harness| harness.program().to_owned())
            .collect()
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
#[serde(tag = "transport", rename_all = "lowercase")]
pub enum McpTransport {
    Stdio {
        command: String,
        #[serde(default, skip_serializing_if = "Vec::is_empty")]
        args: Vec<String>,
        #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
        env: BTreeMap<String, String>,
    },
    Http {
        url: String,
        #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
        headers: BTreeMap<String, String>,
    },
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
    pub enable: BTreeSet<String>,
    pub disable: BTreeSet<String>,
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
pub struct ProjectServerOverride {
    pub enabled: Option<bool>,
    pub command: Option<String>,
    pub args: Option<Vec<String>>,
    pub env: Option<BTreeMap<String, String>>,
    pub url: Option<String>,
    pub headers: Option<BTreeMap<String, String>>,
    pub allow: Option<HarnessSet>,
    pub deny: Option<HarnessSet>,
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct ProjectMcpRules {
    pub enable: BTreeSet<String>,
    pub disable: BTreeSet<String>,
    pub servers: BTreeMap<String, ProjectServerOverride>,
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct McpRegistry {
    pub defaults: McpDefaults,
    pub servers: BTreeMap<String, McpServerConfig>,
    pub projects: BTreeMap<String, ProjectMcpRules>,
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct LoadedMcp {
    pub registry: McpRegistry,
    pub warnings: Vec<String>,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
pub struct ResolvedServer {
    pub name: String,
    pub source: String,
    pub enabled: bool,
    pub harnesses: BTreeMap<String, bool>,
    #[serde(flatten)]
    pub transport: McpTransport,
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct PreparedMcp {
    pub args: Vec<String>,
    pub artifact: Option<PathBuf>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ImportSource {
    Claude,
    Codex,
    All,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct DiscoveredServer {
    pub name: String,
    pub origin: String,
    pub config: McpServerConfig,
}

#[must_use]
pub fn default_config_path() -> Option<PathBuf> {
    config_path()
}

#[must_use]
pub fn load() -> LoadedMcp {
    config_path().map_or_else(LoadedMcp::default, |path| load_from(&path))
}

#[must_use]
pub fn load_from(path: &Path) -> LoadedMcp {
    match read_config_file(path, OwnerPolicy::CurrentUserOrRoot) {
        Ok(Some(content)) => parse(&content),
        Ok(None) => LoadedMcp::default(),
        Err(error) => LoadedMcp {
            registry: McpRegistry::default(),
            warnings: vec![error.format_with_path(path)],
        },
    }
}

pub fn validate_server_name(name: &str) -> Result<(), String> {
    if name.is_empty() {
        return Err("server name must not be empty".to_owned());
    }
    if name.len() > NAME_BYTES_MAX {
        return Err(format!("server name exceeds {NAME_BYTES_MAX} bytes"));
    }
    if name.starts_with('-') {
        return Err("server name must not start with '-'".to_owned());
    }
    let allowed = |byte: u8| byte.is_ascii_alphanumeric() || matches!(byte, b'-' | b'_' | b'.');
    if !name.bytes().all(allowed) {
        return Err(format!(
            "server name {name:?} contains disallowed characters; use ASCII letters, digits, or -_."
        ));
    }
    Ok(())
}

fn validate_url(url: &str) -> Result<(), String> {
    if url.trim() != url || url.is_empty() {
        return Err("url must be non-empty without leading or trailing whitespace".to_owned());
    }
    if !(url.starts_with("http://") || url.starts_with("https://")) {
        return Err("url must start with http:// or https://".to_owned());
    }
    if url
        .bytes()
        .any(|byte| byte.is_ascii_control() || byte == b' ')
    {
        return Err("url must not contain spaces or control characters".to_owned());
    }
    Ok(())
}

fn validate_command(command: &str) -> Result<(), String> {
    if command.trim().is_empty() || command.trim() != command {
        return Err("command must be non-empty without leading or trailing whitespace".to_owned());
    }
    if command.bytes().any(|byte| byte.is_ascii_control()) {
        return Err("command must not contain control characters".to_owned());
    }
    Ok(())
}

fn parse_harness_set(keys: &[String], context: &str) -> Result<HarnessSet, String> {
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
    let mut loaded = LoadedMcp::default();
    let table: toml::Table = match toml::from_str(content) {
        Ok(table) => table,
        Err(error) => {
            loaded.warnings.push(format!("it did not parse: {error}"));
            return loaded;
        }
    };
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
        match parse_defaults(defaults_val) {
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
    loaded
}

fn parse_defaults(value: &Value) -> Result<McpDefaults, String> {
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
    let enable = raw.enable.unwrap_or_default().into_iter().collect();
    let disable = raw.disable.unwrap_or_default().into_iter().collect();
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
    for (name, server_val) in servers {
        if let Err(why) = validate_server_name(name) {
            loaded.warnings.push(format!("mcp.servers.{name}: {why}"));
            continue;
        }
        match parse_server(server_val) {
            Ok(config) => {
                loaded.registry.servers.insert(name.clone(), config);
            }
            Err(why) => {
                loaded.warnings.push(format!("mcp.servers.{name}: {why}"));
            }
        }
    }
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
            validate_command(&command)?;
            let args = raw.args.unwrap_or_default();
            if args.len() > ARGS_MAX {
                return Err(format!("args exceeds {ARGS_MAX} entries"));
            }
            let env = raw.env.unwrap_or_default();
            if env.len() > MAP_ENTRIES_MAX {
                return Err(format!("env exceeds {MAP_ENTRIES_MAX} entries"));
            }
            McpTransport::Stdio { command, args, env }
        }
        (None, Some(url)) if !has_stdio => {
            validate_url(&url)?;
            let headers = raw.headers.unwrap_or_default();
            if headers.len() > MAP_ENTRIES_MAX {
                return Err(format!("headers exceeds {MAP_ENTRIES_MAX} entries"));
            }
            McpTransport::Http { url, headers }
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
    for (project, project_val) in projects {
        if project.trim().is_empty() {
            loaded
                .warnings
                .push("mcp.projects: project name must not be empty".to_owned());
            continue;
        }
        match parse_project_rules(project_val) {
            Ok(rules) => {
                loaded.registry.projects.insert(project.clone(), rules);
            }
            Err(why) => {
                loaded
                    .warnings
                    .push(format!("mcp.projects.{project}: {why}"));
            }
        }
    }
}

fn parse_project_rules(value: &Value) -> Result<ProjectMcpRules, String> {
    let raw: RawProjectMcp = value
        .clone()
        .try_into()
        .map_err(|error: toml::de::Error| error.to_string())?;
    let mut servers = BTreeMap::new();
    for (name, ov) in raw.servers.unwrap_or_default() {
        validate_server_name(&name)?;
        if let Some(command) = &ov.command {
            validate_command(command)?;
        }
        if let Some(url) = &ov.url {
            validate_url(url)?;
        }
        if let Some(args) = &ov.args
            && args.len() > ARGS_MAX
        {
            return Err(format!("servers.{name}.args exceeds {ARGS_MAX} entries"));
        }
        if let Some(env) = &ov.env
            && env.len() > MAP_ENTRIES_MAX
        {
            return Err(format!(
                "servers.{name}.env exceeds {MAP_ENTRIES_MAX} entries"
            ));
        }
        if let Some(headers) = &ov.headers
            && headers.len() > MAP_ENTRIES_MAX
        {
            return Err(format!(
                "servers.{name}.headers exceeds {MAP_ENTRIES_MAX} entries"
            ));
        }
        let allow = ov
            .allow
            .as_deref()
            .map(|keys| parse_harness_set(keys, "allow"))
            .transpose()?;
        let deny = ov
            .deny
            .as_deref()
            .map(|keys| parse_harness_set(keys, "deny"))
            .transpose()?;
        servers.insert(
            name,
            ProjectServerOverride {
                enabled: ov.enabled,
                command: ov.command,
                args: ov.args,
                env: ov.env,
                url: ov.url,
                headers: ov.headers,
                allow,
                deny,
            },
        );
    }
    Ok(ProjectMcpRules {
        enable: raw.enable.unwrap_or_default().into_iter().collect(),
        disable: raw.disable.unwrap_or_default().into_iter().collect(),
        servers,
    })
}

impl McpRegistry {
    #[must_use]
    pub fn resolve_all(&self, project: Option<&str>) -> Vec<ResolvedServer> {
        let project_rules = project.and_then(|name| self.projects.get(name));
        let mut resolved = Vec::with_capacity(self.servers.len());
        for (name, server) in &self.servers {
            let mut base_enabled = server.enabled.unwrap_or(self.defaults.enabled);
            if self.defaults.disable.contains(name) {
                base_enabled = false;
            }
            if self.defaults.enable.contains(name) {
                base_enabled = true;
            }
            let mut source = "global".to_owned();
            let mut transport = server.transport.clone();
            let mut allow = server.allow;
            let mut deny = server.deny;

            if let (Some(project_name), Some(rules)) = (project, project_rules) {
                if rules.enable.contains(name) {
                    base_enabled = true;
                    source = format!("project:{project_name}");
                }
                if rules.disable.contains(name) {
                    base_enabled = false;
                    source = format!("project:{project_name}");
                }
                if let Some(ov) = rules.servers.get(name) {
                    source = format!("project:{project_name}");
                    if let Some(enabled) = ov.enabled {
                        base_enabled = enabled;
                    }
                    if let Some(ov_allow) = ov.allow {
                        allow = Some(ov_allow);
                    }
                    if let Some(ov_deny) = ov.deny {
                        deny = ov_deny;
                    }
                    transport = apply_transport_override(&transport, ov);
                }
            }

            let mut harnesses = BTreeMap::new();
            for harness in Harness::ALL {
                let allowed_globally = self
                    .defaults
                    .allow_harnesses
                    .is_none_or(|set| set.contains(harness))
                    && !self.defaults.deny_harnesses.contains(harness);
                let allowed_server =
                    allow.is_none_or(|set| set.contains(harness)) && !deny.contains(harness);
                let enabled_for_harness = base_enabled && allowed_globally && allowed_server;
                harnesses.insert(harness.program().to_owned(), enabled_for_harness);
            }
            let any_enabled = harnesses.values().any(|&on| on);
            resolved.push(ResolvedServer {
                name: name.clone(),
                source,
                enabled: any_enabled,
                harnesses,
                transport,
            });
        }
        resolved
    }

    #[must_use]
    pub fn resolve_for_harness(
        &self,
        harness: Harness,
        project: Option<&str>,
    ) -> Vec<(String, McpTransport)> {
        let key = harness.program();
        self.resolve_all(project)
            .into_iter()
            .filter(|server| server.harnesses.get(key).copied().unwrap_or(false))
            .map(|server| (server.name, server.transport))
            .collect()
    }
}

fn apply_transport_override(base: &McpTransport, ov: &ProjectServerOverride) -> McpTransport {
    if let Some(url) = &ov.url {
        let mut headers = match base {
            McpTransport::Http { headers, .. } => headers.clone(),
            McpTransport::Stdio { .. } => BTreeMap::new(),
        };
        if let Some(extra) = &ov.headers {
            for (key, value) in extra {
                headers.insert(key.clone(), value.clone());
            }
        }
        return McpTransport::Http {
            url: url.clone(),
            headers,
        };
    }
    if let Some(command) = &ov.command {
        let (base_args, mut env) = match base {
            McpTransport::Stdio { args, env, .. } => (args.clone(), env.clone()),
            McpTransport::Http { .. } => (Vec::new(), BTreeMap::new()),
        };
        if let Some(extra) = &ov.env {
            for (key, value) in extra {
                env.insert(key.clone(), value.clone());
            }
        }
        return McpTransport::Stdio {
            command: command.clone(),
            args: ov.args.clone().unwrap_or(base_args),
            env,
        };
    }
    match base {
        McpTransport::Stdio { command, args, env } => {
            let mut merged_env = env.clone();
            if let Some(extra) = &ov.env {
                for (key, value) in extra {
                    merged_env.insert(key.clone(), value.clone());
                }
            }
            McpTransport::Stdio {
                command: command.clone(),
                args: ov.args.clone().unwrap_or_else(|| args.clone()),
                env: merged_env,
            }
        }
        McpTransport::Http { url, headers } => {
            let mut merged_headers = headers.clone();
            if let Some(extra) = &ov.headers {
                for (key, value) in extra {
                    merged_headers.insert(key.clone(), value.clone());
                }
            }
            McpTransport::Http {
                url: url.clone(),
                headers: merged_headers,
            }
        }
    }
}

pub fn expand_env_refs(
    server_name: &str,
    input: &str,
    lookup: &impl Fn(&str) -> Option<String>,
) -> Result<String, String> {
    let bytes = input.as_bytes();
    let mut out = String::with_capacity(input.len());
    let mut index = 0;
    while index < bytes.len() {
        if bytes[index] == b'$' && index + 1 < bytes.len() && bytes[index + 1] == b'{' {
            let start = index + 2;
            let Some(rel_end) = input[start..].find('}') else {
                return Err(format!(
                    "mcp server {server_name:?}: unclosed environment variable reference"
                ));
            };
            let var_name = &input[start..start + rel_end];
            if !is_valid_env_var_name(var_name) {
                return Err(format!(
                    "mcp server {server_name:?}: invalid environment variable name {var_name:?}"
                ));
            }
            let Some(value) = lookup(var_name) else {
                return Err(format!(
                    "mcp server {server_name:?}: missing environment variable {var_name}"
                ));
            };
            out.push_str(&value);
            index = start + rel_end + 1;
        } else {
            let ch = input[index..]
                .chars()
                .next()
                .expect("index is on a UTF-8 char boundary");
            out.push(ch);
            index += ch.len_utf8();
        }
    }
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

pub fn expand_transport(
    server_name: &str,
    transport: &McpTransport,
    lookup: &impl Fn(&str) -> Option<String>,
) -> Result<McpTransport, String> {
    match transport {
        McpTransport::Stdio { command, args, env } => {
            let command = expand_env_refs(server_name, command, lookup)?;
            let mut expanded_args = Vec::with_capacity(args.len());
            for arg in args {
                expanded_args.push(expand_env_refs(server_name, arg, lookup)?);
            }
            let mut expanded_env = BTreeMap::new();
            for (key, value) in env {
                expanded_env.insert(key.clone(), expand_env_refs(server_name, value, lookup)?);
            }
            Ok(McpTransport::Stdio {
                command,
                args: expanded_args,
                env: expanded_env,
            })
        }
        McpTransport::Http { url, headers } => {
            let url = expand_env_refs(server_name, url, lookup)?;
            let mut expanded_headers = BTreeMap::new();
            for (key, value) in headers {
                expanded_headers.insert(key.clone(), expand_env_refs(server_name, value, lookup)?);
            }
            Ok(McpTransport::Http {
                url,
                headers: expanded_headers,
            })
        }
    }
}

#[must_use]
pub fn should_skip_injection(harness: Harness, args: &[String]) -> bool {
    let mut index = 0;
    while index < args.len() {
        let arg = args[index].as_str();
        if arg == "--" {
            break;
        }
        if matches!(arg, "--strict-mcp-config" | "--no-mcp" | "mcp_servers={}") {
            return true;
        }
        match harness {
            Harness::ClaudeCode | Harness::Pi => {
                if arg == "--mcp-config" || arg.starts_with("--mcp-config=") {
                    return true;
                }
            }
            Harness::Antigravity => {
                if arg == "--settings" || arg.starts_with("--settings=") {
                    return true;
                }
            }
            Harness::Codex => {
                if arg == "--ignore-user-config" {
                    return true;
                }
            }
        }
        index += 1;
    }
    false
}

#[must_use]
pub fn harness_from_program(program: &str) -> Option<Harness> {
    let base = Path::new(program)
        .file_name()
        .and_then(OsStr::to_str)
        .unwrap_or(program);
    Harness::from_program(base)
}

pub fn prepare_for_launch(
    harness: Harness,
    project: Option<&str>,
    runtime_dir: &Path,
    launch_id: u64,
) -> Result<PreparedMcp, String> {
    let loaded = load();
    for warning in &loaded.warnings {
        log::say(&format!("config.toml: {warning}"));
    }
    let lookup = |name: &str| std::env::var(name).ok();
    prepare_from_registry(
        &loaded.registry,
        harness,
        project,
        runtime_dir,
        launch_id,
        &lookup,
    )
}

pub fn prepare_from_registry(
    registry: &McpRegistry,
    harness: Harness,
    project: Option<&str>,
    runtime_dir: &Path,
    launch_id: u64,
    lookup: &impl Fn(&str) -> Option<String>,
) -> Result<PreparedMcp, String> {
    let selected = registry.resolve_for_harness(harness, project);
    if selected.is_empty() {
        return Ok(PreparedMcp::default());
    }
    let mut expanded = Vec::with_capacity(selected.len());
    for (name, transport) in &selected {
        expanded.push((name.clone(), expand_transport(name, transport, lookup)?));
    }
    match harness {
        Harness::ClaudeCode => {
            let json = render_mcp_servers_json(&expanded, true);
            let path = write_ephemeral_file(runtime_dir, "claude", launch_id, &json)?;
            let path_str = path_to_utf8(&path)?;
            Ok(PreparedMcp {
                args: vec!["--mcp-config".to_owned(), path_str],
                artifact: Some(path),
            })
        }
        Harness::Antigravity => {
            let json = render_mcp_servers_json(&expanded, false);
            let path = write_ephemeral_file(runtime_dir, "agy", launch_id, &json)?;
            let path_str = path_to_utf8(&path)?;
            Ok(PreparedMcp {
                args: vec!["--settings".to_owned(), path_str],
                artifact: Some(path),
            })
        }
        Harness::Pi => {
            let json = render_mcp_servers_json(&expanded, true);
            let path = write_ephemeral_file(runtime_dir, "pi", launch_id, &json)?;
            let path_str = path_to_utf8(&path)?;
            Ok(PreparedMcp {
                args: vec!["--mcp-config".to_owned(), path_str],
                artifact: Some(path),
            })
        }
        Harness::Codex => {
            let mut args = Vec::with_capacity(expanded.len() * 2);
            for (name, transport) in &expanded {
                let key = codex_toml_key(name);
                let inline = render_codex_inline_table(transport);
                args.push("--config".to_owned());
                args.push(format!("mcp_servers.{key}={inline}"));
            }
            Ok(PreparedMcp {
                args,
                artifact: None,
            })
        }
    }
}

fn path_to_utf8(path: &Path) -> Result<String, String> {
    path.to_str()
        .map(str::to_owned)
        .ok_or_else(|| format!("ephemeral mcp path {} is not valid UTF-8", path.display()))
}

fn render_mcp_servers_json(servers: &[(String, McpTransport)], include_http_type: bool) -> String {
    let mut entries = JsonMap::new();
    for (name, transport) in servers {
        let mut obj = JsonMap::new();
        match transport {
            McpTransport::Stdio { command, args, env } => {
                obj.insert("command".to_owned(), JsonValue::String(command.clone()));
                if !args.is_empty() {
                    obj.insert(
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
                        .map(|(k, v)| (k.clone(), JsonValue::String(v.clone())))
                        .collect();
                    obj.insert("env".to_owned(), JsonValue::Object(env_map));
                }
            }
            McpTransport::Http { url, headers } => {
                if include_http_type {
                    obj.insert("type".to_owned(), JsonValue::String("http".to_owned()));
                }
                obj.insert("url".to_owned(), JsonValue::String(url.clone()));
                if !headers.is_empty() {
                    let header_map: JsonMap<String, JsonValue> = headers
                        .iter()
                        .map(|(k, v)| (k.clone(), JsonValue::String(v.clone())))
                        .collect();
                    obj.insert("headers".to_owned(), JsonValue::Object(header_map));
                }
            }
        }
        entries.insert(name.clone(), JsonValue::Object(obj));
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

fn render_codex_inline_table(transport: &McpTransport) -> String {
    let mut parts = Vec::new();
    match transport {
        McpTransport::Stdio { command, args, env } => {
            parts.push(format!("command={}", Value::String(command.clone())));
            if !args.is_empty() {
                let items: Vec<String> = args
                    .iter()
                    .map(|arg| Value::String(arg.clone()).to_string())
                    .collect();
                parts.push(format!("args=[{}]", items.join(",")));
            }
            if !env.is_empty() {
                let pairs: Vec<String> = env
                    .iter()
                    .map(|(k, v)| format!("{}={}", codex_toml_key(k), Value::String(v.clone())))
                    .collect();
                parts.push(format!("env={{{}}}", pairs.join(",")));
            }
        }
        McpTransport::Http { url, headers } => {
            parts.push(format!("url={}", Value::String(url.clone())));
            if !headers.is_empty() {
                let pairs: Vec<String> = headers
                    .iter()
                    .map(|(k, v)| format!("{}={}", codex_toml_key(k), Value::String(v.clone())))
                    .collect();
                parts.push(format!("http_headers={{{}}}", pairs.join(",")));
            }
        }
    }
    format!("{{{}}}", parts.join(","))
}

fn write_ephemeral_file(
    runtime_dir: &Path,
    harness_prefix: &str,
    launch_id: u64,
    content: &str,
) -> Result<PathBuf, String> {
    let dir = runtime_dir.join(MCP_DIR);
    fs::create_dir_all(&dir)
        .map_err(|error| format!("could not create {}: {error}", dir.display()))?;
    fs::set_permissions(&dir, fs::Permissions::from_mode(PRIVATE_DIR_MODE))
        .map_err(|error| format!("could not set permissions on {}: {error}", dir.display()))?;
    let seq = ARTIFACT_SEQ.fetch_add(1, Ordering::Relaxed);
    let pid = std::process::id();
    let final_path = dir.join(format!("{harness_prefix}-{launch_id}-{pid}-{seq}.json"));
    let tmp_path = dir.join(format!(".{harness_prefix}-{launch_id}-{pid}-{seq}.tmp"));
    let write_res = (|| -> std::io::Result<()> {
        let mut file = OpenOptions::new()
            .write(true)
            .create_new(true)
            .mode(PRIVATE_FILE_MODE)
            .open(&tmp_path)?;
        file.write_all(content.as_bytes())?;
        file.flush()?;
        fs::set_permissions(&tmp_path, fs::Permissions::from_mode(PRIVATE_FILE_MODE))?;
        fs::rename(&tmp_path, &final_path)?;
        Ok(())
    })();
    if let Err(error) = write_res {
        let _ = fs::remove_file(&tmp_path);
        return Err(format!(
            "could not write ephemeral mcp config {}: {error}",
            final_path.display()
        ));
    }
    Ok(final_path)
}

pub fn remove_ephemeral_file(path: &Path) {
    if let Err(error) = fs::remove_file(path)
        && error.kind() != ErrorKind::NotFound
    {
        log::say(&format!(
            "mcp: could not remove {}: {error}",
            path.display()
        ));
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
    if let Some(parent) = path.parent() {
        fs::create_dir_all(parent)
            .map_err(|error| format!("could not create {}: {error}", parent.display()))?;
    }
    let rendered =
        toml::to_string_pretty(table).map_err(|error| format!("could not format toml: {error}"))?;
    let seq = ARTIFACT_SEQ.fetch_add(1, Ordering::Relaxed);
    let tmp = path.with_extension(format!("toml.tmp.{}.{seq}", std::process::id()));
    let write_res = (|| -> std::io::Result<()> {
        let mut file = OpenOptions::new()
            .write(true)
            .create_new(true)
            .mode(PRIVATE_FILE_MODE)
            .open(&tmp)?;
        file.write_all(rendered.as_bytes())?;
        file.flush()?;
        fs::set_permissions(&tmp, fs::Permissions::from_mode(PRIVATE_FILE_MODE))?;
        fs::rename(&tmp, path)?;
        Ok(())
    })();
    if let Err(error) = write_res {
        let _ = fs::remove_file(&tmp);
        return Err(format!("could not write {}: {error}", path.display()));
    }
    Ok(())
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
            table.insert("command".to_owned(), Value::String(command.clone()));
            if !args.is_empty() {
                table.insert(
                    "args".to_owned(),
                    Value::Array(args.iter().cloned().map(Value::String).collect()),
                );
            }
            if !env.is_empty() {
                let mut env_table = toml::Table::new();
                for (k, v) in env {
                    env_table.insert(k.clone(), Value::String(v.clone()));
                }
                table.insert("env".to_owned(), Value::Table(env_table));
            }
        }
        McpTransport::Http { url, headers } => {
            table.insert("url".to_owned(), Value::String(url.clone()));
            if !headers.is_empty() {
                let mut header_table = toml::Table::new();
                for (k, v) in headers {
                    header_table.insert(k.clone(), Value::String(v.clone()));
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

pub fn write_server(path: &Path, name: &str, config: &McpServerConfig) -> Result<(), String> {
    validate_server_name(name)?;
    match &config.transport {
        McpTransport::Stdio { command, args, env } => {
            validate_command(command)?;
            if args.len() > ARGS_MAX {
                return Err(format!("args exceeds {ARGS_MAX} entries"));
            }
            if env.len() > MAP_ENTRIES_MAX {
                return Err(format!("env exceeds {MAP_ENTRIES_MAX} entries"));
            }
        }
        McpTransport::Http { url, headers } => {
            validate_url(url)?;
            if headers.len() > MAP_ENTRIES_MAX {
                return Err(format!("headers exceeds {MAP_ENTRIES_MAX} entries"));
            }
        }
    }
    let mut root = load_raw_toml(path)?;
    let mcp = ensure_subtable(&mut root, "mcp")?;
    let servers = ensure_subtable(mcp, "servers")?;
    servers.insert(name.to_owned(), server_to_toml(config));
    write_raw_toml(path, &root)
}

pub fn remove_server(path: &Path, name: &str) -> Result<bool, String> {
    validate_server_name(name)?;
    let mut root = load_raw_toml(path)?;
    let Some(mcp) = root.get_mut("mcp").and_then(Value::as_table_mut) else {
        return Ok(false);
    };
    let removed = mcp
        .get_mut("servers")
        .and_then(Value::as_table_mut)
        .is_some_and(|servers| servers.remove(name).is_some());
    if !removed {
        return Ok(false);
    }
    if let Some(projects) = mcp.get_mut("projects").and_then(Value::as_table_mut) {
        for (_, project_val) in projects.iter_mut() {
            if let Some(project_table) = project_val.as_table_mut() {
                remove_from_string_array(project_table, "enable", name);
                remove_from_string_array(project_table, "disable", name);
                if let Some(ov) = project_table
                    .get_mut("servers")
                    .and_then(Value::as_table_mut)
                {
                    ov.remove(name);
                }
            }
        }
    }
    write_raw_toml(path, &root)?;
    Ok(true)
}

fn remove_from_string_array(table: &mut toml::Table, key: &str, target: &str) {
    if let Some(Value::Array(items)) = table.get_mut(key) {
        items.retain(|item| item.as_str() != Some(target));
    }
}

fn add_to_string_array(table: &mut toml::Table, key: &str, target: &str) {
    let entry = table
        .entry(key.to_owned())
        .or_insert_with(|| Value::Array(Vec::new()));
    if let Value::Array(items) = entry
        && !items.iter().any(|item| item.as_str() == Some(target))
    {
        items.push(Value::String(target.to_owned()));
    }
}

pub fn toggle_server(
    path: &Path,
    name: &str,
    project: Option<&str>,
    desired: Option<bool>,
) -> Result<bool, String> {
    validate_server_name(name)?;
    let loaded = load_from(path);
    if !loaded.registry.servers.contains_key(name) {
        return Err(format!(
            "mcp server {name:?} is not defined in {}",
            path.display()
        ));
    }
    let currently_enabled = loaded
        .registry
        .resolve_all(project)
        .into_iter()
        .find(|server| server.name == name)
        .is_some_and(|server| server.enabled);
    let next = desired.unwrap_or(!currently_enabled);

    let mut root = load_raw_toml(path)?;
    let mcp = ensure_subtable(&mut root, "mcp")?;
    if let Some(project_name) = project {
        let projects = ensure_subtable(mcp, "projects")?;
        let project_table = ensure_subtable(projects, project_name)?;
        if next {
            remove_from_string_array(project_table, "disable", name);
            add_to_string_array(project_table, "enable", name);
        } else {
            remove_from_string_array(project_table, "enable", name);
            add_to_string_array(project_table, "disable", name);
        }
        if let Some(ov_servers) = project_table
            .get_mut("servers")
            .and_then(Value::as_table_mut)
            && let Some(ov_table) = ov_servers.get_mut(name).and_then(Value::as_table_mut)
        {
            ov_table.remove("enabled");
        }
    } else {
        let servers = ensure_subtable(mcp, "servers")?;
        let server_table = ensure_subtable(servers, name)?;
        server_table.insert("enabled".to_owned(), Value::Boolean(next));
    }
    write_raw_toml(path, &root)?;
    Ok(next)
}

#[must_use]
pub fn default_claude_json_path() -> Option<PathBuf> {
    let home = std::env::var_os("HOME").filter(|v| !v.is_empty())?;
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
    Ok(found)
}

fn discover_claude_json(path: &Path) -> Result<Vec<DiscoveredServer>, String> {
    let content = match fs::read_to_string(path) {
        Ok(content) => content,
        Err(error) if error.kind() == ErrorKind::NotFound => return Ok(Vec::new()),
        Err(error) => return Err(format!("{}: {error}", path.display())),
    };
    if content.trim().is_empty() {
        return Ok(Vec::new());
    }
    let root: JsonValue =
        serde_json::from_str(&content).map_err(|error| format!("{}: {error}", path.display()))?;
    let Some(servers) = root.get("mcpServers").and_then(JsonValue::as_object) else {
        return Ok(Vec::new());
    };
    let mut discovered = Vec::new();
    for (name, val) in servers {
        if validate_server_name(name).is_err() {
            continue;
        }
        let Some(obj) = val.as_object() else {
            continue;
        };
        let Some(transport) = parse_json_transport(obj) else {
            continue;
        };
        discovered.push(DiscoveredServer {
            name: name.clone(),
            origin: "claude".to_owned(),
            config: McpServerConfig {
                transport,
                enabled: Some(true),
                allow: None,
                deny: HarnessSet::new(),
            },
        });
    }
    Ok(discovered)
}

fn parse_json_transport(obj: &JsonMap<String, JsonValue>) -> Option<McpTransport> {
    if let Some(command) = obj.get("command").and_then(JsonValue::as_str) {
        validate_command(command).ok()?;
        let args = obj
            .get("args")
            .and_then(JsonValue::as_array)
            .map(|items| {
                items
                    .iter()
                    .filter_map(|v| v.as_str().map(str::to_owned))
                    .collect()
            })
            .unwrap_or_default();
        let env = obj
            .get("env")
            .and_then(JsonValue::as_object)
            .map(|map| {
                map.iter()
                    .filter_map(|(k, v)| v.as_str().map(|s| (k.clone(), s.to_owned())))
                    .collect()
            })
            .unwrap_or_default();
        return Some(McpTransport::Stdio {
            command: command.to_owned(),
            args,
            env,
        });
    }
    if let Some(url) = obj.get("url").and_then(JsonValue::as_str) {
        validate_url(url).ok()?;
        let headers = obj
            .get("headers")
            .and_then(JsonValue::as_object)
            .map(|map| {
                map.iter()
                    .filter_map(|(k, v)| v.as_str().map(|s| (k.clone(), s.to_owned())))
                    .collect()
            })
            .unwrap_or_default();
        return Some(McpTransport::Http {
            url: url.to_owned(),
            headers,
        });
    }
    None
}

fn discover_codex_toml(path: &Path) -> Result<Vec<DiscoveredServer>, String> {
    let content = match fs::read_to_string(path) {
        Ok(content) => content,
        Err(error) if error.kind() == ErrorKind::NotFound => return Ok(Vec::new()),
        Err(error) => return Err(format!("{}: {error}", path.display())),
    };
    if content.trim().is_empty() {
        return Ok(Vec::new());
    }
    let root: toml::Table =
        toml::from_str(&content).map_err(|error| format!("{}: {error}", path.display()))?;
    let Some(servers) = root.get("mcp_servers").and_then(Value::as_table) else {
        return Ok(Vec::new());
    };
    let mut discovered = Vec::new();
    for (name, val) in servers {
        if validate_server_name(name).is_err() {
            continue;
        }
        let Some(table) = val.as_table() else {
            continue;
        };
        let Some(transport) = parse_codex_transport(table) else {
            continue;
        };
        let enabled = table.get("enabled").and_then(Value::as_bool);
        discovered.push(DiscoveredServer {
            name: name.clone(),
            origin: "codex".to_owned(),
            config: McpServerConfig {
                transport,
                enabled,
                allow: None,
                deny: HarnessSet::new(),
            },
        });
    }
    Ok(discovered)
}

fn parse_codex_transport(table: &toml::Table) -> Option<McpTransport> {
    if let Some(command) = table.get("command").and_then(Value::as_str) {
        validate_command(command).ok()?;
        let args = table
            .get("args")
            .and_then(Value::as_array)
            .map(|items| {
                items
                    .iter()
                    .filter_map(|v| v.as_str().map(str::to_owned))
                    .collect()
            })
            .unwrap_or_default();
        let env = table
            .get("env")
            .and_then(Value::as_table)
            .map(|map| {
                map.iter()
                    .filter_map(|(k, v)| v.as_str().map(|s| (k.clone(), s.to_owned())))
                    .collect()
            })
            .unwrap_or_default();
        return Some(McpTransport::Stdio {
            command: command.to_owned(),
            args,
            env,
        });
    }
    if let Some(url) = table.get("url").and_then(Value::as_str) {
        validate_url(url).ok()?;
        let mut headers = BTreeMap::new();
        for key in ["http_headers", "headers"] {
            if let Some(map) = table.get(key).and_then(Value::as_table) {
                for (k, v) in map {
                    if let Some(s) = v.as_str() {
                        headers.insert(k.clone(), s.to_owned());
                    }
                }
            }
        }
        return Some(McpTransport::Http {
            url: url.to_owned(),
            headers,
        });
    }
    None
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_stdio_and_http_servers_with_defaults_and_projects() {
        let parsed = parse(
            r#"
[mcp.defaults]
enabled = true
deny_harnesses = ["pi"]

[mcp.servers.github]
command = "npx"
args = ["-y", "@modelcontextprotocol/server-github"]
env = { GITHUB_TOKEN = "${GITHUB_TOKEN}" }
allow = ["claude", "codex"]

[mcp.servers.linear]
url = "https://mcp.linear.app/sse"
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
        assert!(parsed.warnings.is_empty(), "{:?}", parsed.warnings);
        assert_eq!(parsed.registry.servers.len(), 3);

        let global_claude = parsed
            .registry
            .resolve_for_harness(Harness::ClaudeCode, None);
        let global_names: Vec<&str> = global_claude.iter().map(|(n, _)| n.as_str()).collect();
        assert_eq!(global_names, vec!["github", "linear"]);

        let global_pi = parsed.registry.resolve_for_harness(Harness::Pi, None);
        assert_eq!(global_pi, Vec::new());

        let lune_claude = parsed
            .registry
            .resolve_for_harness(Harness::ClaudeCode, Some("lune"));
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
            .resolve_for_harness(Harness::Antigravity, Some("lune"));
        let agy_names: Vec<&str> = lune_agy.iter().map(|(n, _)| n.as_str()).collect();
        assert_eq!(agy_names, vec!["postgres"]);
    }

    #[test]
    fn rejects_unknown_fields_and_invalid_transports_with_warnings() {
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
"#,
        );
        assert_eq!(parsed.warnings.len(), 3, "{:?}", parsed.warnings);
        assert_eq!(parsed.registry.servers.len(), 1);
        assert!(parsed.registry.servers.contains_key("good"));
    }

    #[test]
    fn env_expansion_replaces_vars_and_reports_missing_without_leaking_values() {
        let lookup = |name: &str| match name {
            "SECRET_A" => Some("super-secret-value".to_owned()),
            _ => None,
        };
        let expanded = expand_env_refs("github", "Bearer ${SECRET_A}", &lookup).unwrap();
        assert_eq!(expanded, "Bearer super-secret-value");

        let err = expand_env_refs("github", "Bearer ${MISSING_TOKEN}", &lookup).unwrap_err();
        assert!(err.contains("github"), "{err}");
        assert!(err.contains("MISSING_TOKEN"), "{err}");
        assert!(!err.contains("super-secret-value"), "{err}");
    }

    #[test]
    fn prepare_from_registry_writes_0600_ephemeral_configs_for_all_harnesses() {
        let parsed = parse(
            r#"
[mcp.servers.github]
command = "gh-mcp"
args = ["--repo", "${REPO}"]
env = { TOKEN = "${GH_TOKEN}" }

[mcp.servers.linear]
url = "https://mcp.linear.app/mcp"
headers = { Authorization = "Bearer ${LIN_TOKEN}" }
"#,
        );
        assert_eq!(parsed.warnings, Vec::<String>::new());
        let dir = tempfile::tempdir().unwrap();
        let lookup = |name: &str| match name {
            "REPO" => Some("lorenzolfm/lune".to_owned()),
            "GH_TOKEN" => Some("ghp_123".to_owned()),
            "LIN_TOKEN" => Some("lin_456".to_owned()),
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
        let claude_file = claude.artifact.as_ref().unwrap();
        assert_eq!(
            fs::metadata(claude_file).unwrap().permissions().mode() & 0o777,
            0o600
        );
        let claude_json: JsonValue =
            serde_json::from_str(&fs::read_to_string(claude_file).unwrap()).unwrap();
        assert_eq!(claude_json["mcpServers"]["github"]["command"], "gh-mcp");
        assert_eq!(
            claude_json["mcpServers"]["github"]["env"]["TOKEN"],
            "ghp_123"
        );
        assert_eq!(claude_json["mcpServers"]["linear"]["type"], "http");
        assert_eq!(
            claude_json["mcpServers"]["linear"]["headers"]["Authorization"],
            "Bearer lin_456"
        );
        remove_ephemeral_file(claude_file);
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
        assert_eq!(agy.args[0], "--settings");
        assert_eq!(
            fs::metadata(agy.artifact.as_ref().unwrap())
                .unwrap()
                .permissions()
                .mode()
                & 0o777,
            0o600
        );

        let pi = prepare_from_registry(&parsed.registry, Harness::Pi, None, dir.path(), 3, &lookup)
            .unwrap();
        assert_eq!(pi.args[0], "--mcp-config");
        assert_eq!(
            fs::metadata(pi.artifact.as_ref().unwrap())
                .unwrap()
                .permissions()
                .mode()
                & 0o777,
            0o600
        );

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
        assert!(codex.args[3].starts_with("mcp_servers.linear={"));
        assert!(codex.args[3].contains("http_headers={Authorization=\"Bearer lin_456\"}"));
    }

    #[test]
    fn write_toggle_and_remove_preserve_unrelated_config_sections() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("config.toml");
        fs::write(&path, "theme = \"dark\"\n").unwrap();
        fs::set_permissions(&path, fs::Permissions::from_mode(0o600)).unwrap();

        let server = McpServerConfig {
            transport: McpTransport::Stdio {
                command: "npx".to_owned(),
                args: vec!["-y".to_owned(), "mcp-server".to_owned()],
                env: BTreeMap::from([("TOKEN".to_owned(), "${TOKEN}".to_owned())]),
            },
            enabled: Some(true),
            allow: None,
            deny: HarnessSet::new(),
        };
        write_server(&path, "demo", &server).unwrap();
        let saved = fs::read_to_string(&path).unwrap();
        assert!(saved.contains("theme = \"dark\""));
        assert!(saved.contains("${TOKEN}"));

        let disabled = toggle_server(&path, "demo", Some("lune"), Some(false)).unwrap();
        assert!(!disabled);
        let loaded = load_from(&path);
        assert_eq!(
            loaded
                .registry
                .resolve_for_harness(Harness::ClaudeCode, Some("lune")),
            Vec::new()
        );
        assert_eq!(
            loaded
                .registry
                .resolve_for_harness(Harness::ClaudeCode, None)
                .len(),
            1
        );

        assert!(remove_server(&path, "demo").unwrap());
        let after = load_from(&path);
        assert!(after.registry.servers.is_empty());
        assert!(
            fs::read_to_string(&path)
                .unwrap()
                .contains("theme = \"dark\"")
        );
    }

    #[test]
    fn discover_native_reads_claude_and_codex_without_modifying_them() {
        let dir = tempfile::tempdir().unwrap();
        let claude_path = dir.path().join(".claude.json");
        let claude_raw = r#"{
  "mcpServers": {
    "github": { "command": "npx", "args": ["-y", "gh-mcp"], "env": { "TOK": "${TOK}" } },
    "remote": { "url": "https://example.com/mcp", "headers": { "X-Key": "abc" } }
  }
}"#;
        fs::write(&claude_path, claude_raw).unwrap();

        let codex_path = dir.path().join("config.toml");
        let codex_raw = r#"
[mcp_servers.postgres]
command = "pg-mcp"
args = ["--readonly"]

[mcp_servers.linear]
url = "https://mcp.linear.app/mcp"
http_headers = { Authorization = "Bearer ${LIN}" }
"#;
        fs::write(&codex_path, codex_raw).unwrap();

        let found =
            discover_native(ImportSource::All, Some(&claude_path), Some(&codex_path)).unwrap();
        let names: Vec<&str> = found.iter().map(|s| s.name.as_str()).collect();
        assert_eq!(names, vec!["github", "remote", "linear", "postgres"]);
        assert_eq!(fs::read_to_string(&claude_path).unwrap(), claude_raw);
        assert_eq!(fs::read_to_string(&codex_path).unwrap(), codex_raw);
    }

    #[test]
    fn should_skip_injection_respects_headless_and_review_flags() {
        assert!(should_skip_injection(
            Harness::ClaudeCode,
            &["--strict-mcp-config".to_owned()]
        ));
        assert!(should_skip_injection(Harness::Pi, &["--no-mcp".to_owned()]));
        assert!(should_skip_injection(
            Harness::Codex,
            &["--config".to_owned(), "mcp_servers={}".to_owned()]
        ));
        assert!(should_skip_injection(
            Harness::Antigravity,
            &[
                "--settings".to_owned(),
                "{\"toolPermission\":\"strict\"}".to_owned()
            ]
        ));
        assert!(!should_skip_injection(
            Harness::ClaudeCode,
            &["--model".to_owned(), "sonnet".to_owned()]
        ));
    }
}

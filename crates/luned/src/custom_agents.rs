use std::collections::{BTreeMap, HashSet};
use std::fs::File;
use std::io::{ErrorKind, Read as _};
use std::os::unix::fs::MetadataExt as _;
use std::path::Path;
use std::sync::Arc;
use std::sync::mpsc::SyncSender;
use std::thread;
use std::time::{Duration, SystemTime};

use lune_domain::agent::Harness;
use lune_domain::mux::TerminalKey;
use lune_domain::projects::Cwd;
use serde::Deserialize;
use toml::Value;

use crate::agent::terminal_or_trouble;
use crate::core::Command;
use crate::flows::config::config_path;
use crate::mux;
use crate::process::{self, AgentId, AgentPid};
use crate::statuses::SOURCE_AGENTS_MAX;
use crate::watch::Troubles;

pub const CONFIG_BYTES_MAX: usize = 1024 * 1024;

pub const CUSTOM_AGENTS_MAX: usize = 32;

const AGENTS_TABLE_ENTRIES_MAX: usize = 128;

pub const AGENT_ID_BYTES_MAX: usize = 64;

pub const PROGRAM_BYTES_MAX: usize = 128;

pub const OSC_APP_BYTES_MAX: usize = 64;

pub const ARGS_MAX: usize = 16;

pub const ARG_BYTES_MAX: usize = 256;

const CONFIG_WARNINGS_MAX: usize = 64;

const RESERVED_IDS: [&str; 6] = ["claude", "claude-code", "pi", "agy", "antigravity", "codex"];

const _: () = assert!(CONFIG_BYTES_MAX > 0);
const _: () = assert!(CUSTOM_AGENTS_MAX > 0);
const _: () = assert!(AGENTS_TABLE_ENTRIES_MAX >= CUSTOM_AGENTS_MAX);
const _: () = assert!(AGENT_ID_BYTES_MAX > 0);
const _: () = assert!(PROGRAM_BYTES_MAX > 0);
const _: () = assert!(OSC_APP_BYTES_MAX > 0);
const _: () = assert!(ARGS_MAX > 0);
const _: () = assert!(ARG_BYTES_MAX > 0);
const _: () = assert!(CONFIG_WARNINGS_MAX > 0);

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct CustomAgentSpec {
    id: String,
    program: String,
    osc_7501_app: Option<String>,
    resume_args: Vec<String>,
    skip_permissions_args: Vec<String>,
}

impl CustomAgentSpec {
    #[must_use]
    pub fn id(&self) -> &str {
        &self.id
    }

    #[must_use]
    pub fn program(&self) -> &str {
        &self.program
    }

    #[must_use]
    pub fn osc_7501_app(&self) -> Option<&str> {
        self.osc_7501_app.as_deref()
    }

    #[must_use]
    pub fn resume_args(&self) -> &[String] {
        &self.resume_args
    }

    #[must_use]
    pub fn skip_permissions_args(&self) -> &[String] {
        &self.skip_permissions_args
    }
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct CustomAgentRegistry {
    agents: BTreeMap<String, CustomAgentSpec>,
    pub warnings: Vec<String>,
}

impl CustomAgentRegistry {
    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.agents.is_empty()
    }

    #[must_use]
    pub fn len(&self) -> usize {
        self.agents.len()
    }

    #[must_use]
    pub fn by_id(&self, id: &str) -> Option<&CustomAgentSpec> {
        self.agents.get(id)
    }

    #[must_use]
    pub fn by_program(&self, program: &str) -> Option<&CustomAgentSpec> {
        self.agents.values().find(|spec| spec.program == program)
    }

    #[must_use]
    pub fn by_osc_7501_app(&self, app: &str) -> Option<&CustomAgentSpec> {
        self.agents
            .values()
            .find(|spec| spec.osc_7501_app.as_deref() == Some(app))
    }

    pub fn iter(&self) -> impl Iterator<Item = &CustomAgentSpec> {
        self.agents.values()
    }

    #[must_use]
    pub fn scan(&self, troubles: &mut Troubles) -> Vec<CustomSeenAgent> {
        if self.agents.is_empty() {
            return Vec::new();
        }
        let targets: Vec<(&str, &str)> = self
            .agents
            .values()
            .map(|spec| (spec.id.as_str(), spec.program.as_str()))
            .collect();
        let process::Mine { found, unreadable } = process::mine(&targets);
        for process::Unreadable {
            id,
            program: custom_id,
            why,
        } in unreadable.into_iter().take(SOURCE_AGENTS_MAX)
        {
            troubles.say(format!(
                "custom agent {custom_id} ({}) is unread: {why}",
                id.pid
            ));
        }
        let mut seen = Vec::new();
        let mut seen_pids: HashSet<AgentPid> = HashSet::new();
        for process::Found {
            id,
            program: custom_id,
            environ,
            ..
        } in found.into_iter().take(SOURCE_AGENTS_MAX)
        {
            let Some(agent_pid) = AgentPid::new(id.pid) else {
                continue;
            };
            if seen_pids.contains(&agent_pid) {
                continue;
            }
            let Ok(cwd_path) = process::cwd(id.pid) else {
                continue;
            };
            let Some(cwd_str) = cwd_path.to_str() else {
                troubles.say(format!(
                    "custom agent {custom_id} ({agent_pid}) cwd {} is not UTF-8",
                    cwd_path.display()
                ));
                continue;
            };
            let Ok(cwd) = Cwd::parse_normalized(cwd_str) else {
                continue;
            };
            let started_at = process::started(id.pid);
            let terminal =
                terminal_or_trouble(agent_pid, mux::own::terminal_in(&environ), troubles);
            let seen_id = AgentId::new(agent_pid, id.start);
            if seen_pids.insert(agent_pid) {
                seen.push(CustomSeenAgent {
                    id: seen_id,
                    custom_id: custom_id.to_owned(),
                    cwd,
                    started_at,
                    terminal,
                });
            }
        }
        seen.sort_by(|left, right| left.id.cmp(&right.id));
        assert!(seen.len() <= SOURCE_AGENTS_MAX);
        assert_eq!(seen.len(), seen_pids.len());
        seen
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct CustomSeenAgent {
    pub id: AgentId,
    pub custom_id: String,
    pub cwd: Cwd,
    pub started_at: Option<SystemTime>,
    pub terminal: Option<TerminalKey>,
}

impl CustomSeenAgent {
    #[must_use]
    pub fn pid(&self) -> AgentPid {
        self.id.pid()
    }
}

#[must_use]
pub fn load() -> CustomAgentRegistry {
    let Some(path) = config_path() else {
        return CustomAgentRegistry::default();
    };
    load_from(&path)
}

#[must_use]
pub fn load_from(path: &Path) -> CustomAgentRegistry {
    let content = match read_config_file(path) {
        Ok(Some(content)) => content,
        Ok(None) => return CustomAgentRegistry::default(),
        Err(why) => {
            let mut empty = CustomAgentRegistry::default();
            push_warning(&mut empty.warnings, format!("{}: {why}", path.display()));
            return empty;
        }
    };
    parse_agents_toml(&content)
}

#[must_use]
pub fn parse_agents_toml(content: &str) -> CustomAgentRegistry {
    let mut registry = CustomAgentRegistry::default();
    let table: Value = match toml::from_str(content) {
        Ok(value) => value,
        Err(error) => {
            push_warning(
                &mut registry.warnings,
                format!("config.toml did not parse: {error}"),
            );
            return registry;
        }
    };
    let Some(agents) = table.get("agents") else {
        return registry;
    };
    let Some(agents_table) = agents.as_table() else {
        push_warning(
            &mut registry.warnings,
            "[agents] must be a table of named agents".to_owned(),
        );
        return registry;
    };
    let mut used_programs: HashSet<String> = HashSet::new();
    let mut used_apps: HashSet<String> = HashSet::new();
    for (seen, (id, value)) in agents_table.iter().enumerate() {
        if seen >= AGENTS_TABLE_ENTRIES_MAX {
            push_warning(
                &mut registry.warnings,
                format!(
                    "[agents] has more than {AGENTS_TABLE_ENTRIES_MAX} entries; remaining entries skipped"
                ),
            );
            break;
        }
        if registry.agents.len() >= CUSTOM_AGENTS_MAX {
            push_warning(
                &mut registry.warnings,
                format!("agent {id:?} skipped: exceeds limit of {CUSTOM_AGENTS_MAX} custom agents"),
            );
            break;
        }
        match parse_agent_spec(id, value) {
            Ok(spec) => {
                let program_key = spec.program.to_ascii_lowercase();
                if !used_programs.insert(program_key.clone()) {
                    push_warning(
                        &mut registry.warnings,
                        format!(
                            "agent {id:?} skipped: program {:?} is already registered",
                            spec.program
                        ),
                    );
                    continue;
                }
                if let Some(app) = &spec.osc_7501_app
                    && !used_apps.insert(app.clone())
                {
                    used_programs.remove(&program_key);
                    push_warning(
                        &mut registry.warnings,
                        format!("agent {id:?} skipped: osc_7501_app {app:?} is already registered"),
                    );
                    continue;
                }
                registry.agents.insert(spec.id.clone(), spec);
            }
            Err(why) => {
                push_warning(&mut registry.warnings, format!("agent {id:?}: {why}"));
            }
        }
    }
    assert!(registry.agents.len() <= CUSTOM_AGENTS_MAX);
    assert!(registry.warnings.len() <= CONFIG_WARNINGS_MAX);
    registry
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct RawAgentSpec {
    program: String,
    #[serde(default)]
    osc_7501_app: Option<String>,
    #[serde(default)]
    resume_args: Vec<String>,
    #[serde(default)]
    skip_permissions_args: Vec<String>,
}

fn parse_agent_spec(id: &str, value: &Value) -> Result<CustomAgentSpec, String> {
    let id = parse_id(id)?;
    let raw: RawAgentSpec = value
        .clone()
        .try_into()
        .map_err(|error: toml::de::Error| error.to_string())?;
    let program = validate_program(&raw.program)?;
    let osc_7501_app = match raw.osc_7501_app {
        Some(app) => Some(validate_osc_app(&app)?),
        None => None,
    };
    let resume_args = validate_args("resume_args", raw.resume_args)?;
    let skip_permissions_args = validate_args("skip_permissions_args", raw.skip_permissions_args)?;
    Ok(CustomAgentSpec {
        id,
        program,
        osc_7501_app,
        resume_args,
        skip_permissions_args,
    })
}

fn parse_id(id: &str) -> Result<String, String> {
    if id.is_empty() || id.len() > AGENT_ID_BYTES_MAX {
        return Err(format!("id must be 1..={AGENT_ID_BYTES_MAX} bytes"));
    }
    if !id
        .bytes()
        .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'-' || b == b'_')
    {
        return Err("id must contain only ASCII lowercase letters, digits, '-' or '_'".to_owned());
    }
    if RESERVED_IDS.contains(&id)
        || Harness::ALL
            .iter()
            .any(|harness| harness.program() == id || harness.osc_7501_app() == Some(id))
    {
        return Err(format!("cannot shadow built-in harness {id:?}"));
    }
    Ok(id.to_owned())
}

fn validate_program(program: &str) -> Result<String, String> {
    if program.is_empty() || program.len() > PROGRAM_BYTES_MAX {
        return Err(format!("program must be 1..={PROGRAM_BYTES_MAX} bytes"));
    }
    if !program
        .bytes()
        .all(|b| b.is_ascii_graphic() && b != b'/' && b != b'\\')
    {
        return Err("program must be a single executable name without path separators".to_owned());
    }
    if Harness::from_program(program).is_some()
        || RESERVED_IDS.contains(&program.to_ascii_lowercase().as_str())
    {
        return Err(format!(
            "cannot shadow built-in harness program {program:?}"
        ));
    }
    Ok(program.to_owned())
}

fn validate_osc_app(app: &str) -> Result<String, String> {
    if app.is_empty() || app.len() > OSC_APP_BYTES_MAX {
        return Err(format!(
            "osc_7501_app must be 1..={OSC_APP_BYTES_MAX} bytes"
        ));
    }
    if !app.bytes().all(|b| b.is_ascii_graphic()) {
        return Err("osc_7501_app must contain only printable ASCII without spaces".to_owned());
    }
    if Harness::from_osc_7501_app(app).is_some()
        || RESERVED_IDS.contains(&app.to_ascii_lowercase().as_str())
    {
        return Err(format!("cannot shadow built-in OSC 7501 app {app:?}"));
    }
    Ok(app.to_owned())
}

fn validate_args(field: &str, args: Vec<String>) -> Result<Vec<String>, String> {
    if args.len() > ARGS_MAX {
        return Err(format!("{field} exceeds limit of {ARGS_MAX} arguments"));
    }
    for arg in &args {
        if arg.is_empty() || arg.len() > ARG_BYTES_MAX {
            return Err(format!("{field} entries must be 1..={ARG_BYTES_MAX} bytes"));
        }
        if arg.as_bytes().contains(&0) {
            return Err(format!("{field} entries must not contain NUL bytes"));
        }
    }
    Ok(args)
}

fn push_warning(warnings: &mut Vec<String>, message: String) {
    if warnings.len() < CONFIG_WARNINGS_MAX {
        warnings.push(message);
    }
}

fn read_config_file(path: &Path) -> Result<Option<String>, String> {
    let file = match File::open(path) {
        Ok(file) => file,
        Err(error) if error.kind() == ErrorKind::NotFound => return Ok(None),
        Err(error) => return Err(format!("could not open: {error}")),
    };
    let metadata = file
        .metadata()
        .map_err(|error| format!("could not stat: {error}"))?;
    if !metadata.is_file() {
        return Err("not a regular file".to_owned());
    }
    if metadata.size() > CONFIG_BYTES_MAX as u64 {
        return Err(format!("exceeds {CONFIG_BYTES_MAX} byte limit"));
    }
    let mut bytes = Vec::new();
    file.take((CONFIG_BYTES_MAX + 1) as u64)
        .read_to_end(&mut bytes)
        .map_err(|error| format!("could not read: {error}"))?;
    if bytes.len() > CONFIG_BYTES_MAX {
        return Err(format!("exceeds {CONFIG_BYTES_MAX} byte limit"));
    }
    assert!(bytes.len() <= CONFIG_BYTES_MAX);
    String::from_utf8(bytes)
        .map(Some)
        .map_err(|error| format!("is not valid UTF-8: {error}"))
}

pub fn follow(
    core: SyncSender<Command>,
    registry: Arc<CustomAgentRegistry>,
    sweep: Duration,
) -> std::io::Result<()> {
    assert!(
        !sweep.is_zero(),
        "a sweep that takes no time asks the core without a rest"
    );
    if registry.is_empty() {
        return Ok(());
    }
    thread::Builder::new()
        .name("custom-agents".to_owned())
        .spawn(move || {
            let mut troubles = Troubles::default();
            let mut told: Vec<CustomSeenAgent> = Vec::new();
            loop {
                let now = registry.scan(&mut troubles);
                troubles.done();
                if now != told {
                    if core.send(Command::CustomAgents(now.clone())).is_err() {
                        return;
                    }
                    told = now;
                }
                thread::sleep(sweep);
            }
        })?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_custom_agents_and_rejects_builtin_shadowing() {
        let toml = r#"
[agents.opencode]
program = "opencode"
osc_7501_app = "opencode"
resume_args = ["--continue"]
skip_permissions_args = ["--yolo"]

[agents.aider]
program = "aider"

[agents.claude]
program = "my-claude"

[agents.shadow-prog]
program = "codex"

[agents.shadow-app]
program = "custom-bin"
osc_7501_app = "claude-code"

[agents.z-dup-prog]
program = "OpenCode"
"#;
        let registry = parse_agents_toml(toml);
        assert_eq!(registry.len(), 2);
        let opencode = registry.by_id("opencode").unwrap();
        assert_eq!(opencode.id(), "opencode");
        assert_eq!(opencode.program(), "opencode");
        assert_eq!(opencode.osc_7501_app(), Some("opencode"));
        assert_eq!(opencode.resume_args(), ["--continue"]);
        assert_eq!(opencode.skip_permissions_args(), ["--yolo"]);
        assert_eq!(registry.by_program("opencode"), Some(opencode));
        assert_eq!(registry.by_osc_7501_app("opencode"), Some(opencode));
        let aider = registry.by_id("aider").unwrap();
        assert_eq!(aider.program(), "aider");
        assert_eq!(aider.osc_7501_app(), None);
        assert!(registry.by_id("claude").is_none());
        assert!(registry.by_id("shadow-prog").is_none());
        assert!(registry.by_id("shadow-app").is_none());
        assert!(registry.by_id("z-dup-prog").is_none());
        assert_eq!(registry.warnings.len(), 4);
    }

    #[test]
    fn enforces_static_bounds_on_count_and_arguments() {
        use std::fmt::Write as _;

        let mut content = String::new();
        for index in 0..=CUSTOM_AGENTS_MAX {
            let _ = writeln!(
                content,
                "[agents.agent-{index}]\nprogram = \"prog-{index}\"\n"
            );
        }
        let registry = parse_agents_toml(&content);
        assert_eq!(registry.len(), CUSTOM_AGENTS_MAX);
        assert_ne!(registry.warnings.len(), 0);

        let too_many_args: Vec<String> = (0..=ARGS_MAX).map(|i| format!("\"--f{i}\"")).collect();
        let bad = format!(
            "[agents.many]\nprogram = \"many\"\nresume_args = [{}]\n",
            too_many_args.join(", ")
        );
        let registry = parse_agents_toml(&bad);
        assert!(registry.is_empty());
        assert_eq!(registry.warnings.len(), 1);
    }
}

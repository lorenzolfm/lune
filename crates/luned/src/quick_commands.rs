use std::collections::{BTreeMap, HashSet};
use std::fs::DirBuilder;
use std::os::unix::fs::DirBuilderExt as _;
use std::path::{Path, PathBuf};
use std::sync::{Mutex, PoisonError};

use lune_domain::agent::Harness;
use lune_domain::projects::{Argv, Dir};
use lune_protocol::sha256::{digest_to_hex, sha256};
use serde::{Deserialize, Serialize};
use toml::Value;

use crate::api;
use crate::config_file::{
    ConfigStamp, OwnerPolicy, config_path, read_bounded_file, read_config_file_with_stamp, stamp_of,
};
use crate::fs_atomic::atomic_write;
use crate::{git, state};

pub const QUICK_COMMANDS_SCOPE_MAX: usize = 50;

const QUICK_COMMANDS_RAW_ENTRIES_MAX: usize = 256;

pub const QUICK_COMMAND_ID_BYTES_MAX: usize = 64;

pub const QUICK_COMMAND_LABEL_BYTES_MAX: usize = 128;

pub const QUICK_COMMAND_SCOPE_TAG_BYTES_MAX: usize = 64;

pub const QUICK_COMMAND_ARGS_MAX: usize = 64;

pub const QUICK_COMMAND_ARG_BYTES_MAX: usize = 4096;

pub const QUICK_COMMAND_SHELL_BYTES_MAX: usize = 16 * 1024;

pub const QUICK_COMMAND_PROMPT_BYTES_MAX: usize = 32 * 1024;

const QUICK_COMMAND_WARNINGS_MAX: usize = 64;

const TRUST_STORE_FILE: &str = "quick-command-trust.json";

const TRUST_STORE_BYTES_MAX: usize = 256 * 1024;

const TRUST_ENTRIES_MAX: usize = 2048;

const REPO_CONFIG_FILE: &str = "lune.toml";

const LOCAL_CONFIG_FILE: &str = ".lune.local.toml";

const ALLOWED_KEYS: [&str; 9] = [
    "id", "label", "kind", "argv", "shell", "command", "prompt", "harness", "mode",
];

const ALLOWED_EXTRA_KEYS: [&str; 2] = ["scope", "scope_tag"];

const _: () = assert!(QUICK_COMMANDS_SCOPE_MAX > 0);
const _: () = assert!(QUICK_COMMANDS_RAW_ENTRIES_MAX >= QUICK_COMMANDS_SCOPE_MAX);
const _: () = assert!(QUICK_COMMAND_ID_BYTES_MAX > 0);
const _: () = assert!(QUICK_COMMAND_LABEL_BYTES_MAX > 0);
const _: () = assert!(QUICK_COMMAND_SCOPE_TAG_BYTES_MAX > 0);
const _: () = assert!(QUICK_COMMAND_ARGS_MAX > 0);
const _: () = assert!(QUICK_COMMAND_ARG_BYTES_MAX > 0);
const _: () = assert!(QUICK_COMMAND_SHELL_BYTES_MAX > 0);
const _: () = assert!(QUICK_COMMAND_PROMPT_BYTES_MAX > 0);
const _: () = assert!(QUICK_COMMAND_WARNINGS_MAX > 0);
const _: () = assert!(TRUST_STORE_BYTES_MAX > 0);
const _: () = assert!(TRUST_ENTRIES_MAX > 0);

static GLOBAL_CACHE: Mutex<Option<CachedGlobal>> = Mutex::new(None);

#[derive(Clone, Debug)]
struct CachedGlobal {
    path: PathBuf,
    stamp: Option<ConfigStamp>,
    parsed: ParsedScope,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum QuickCommandSource {
    Global,
    Repository,
    Local,
}

impl QuickCommandSource {
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            QuickCommandSource::Global => "global",
            QuickCommandSource::Repository => "repo",
            QuickCommandSource::Local => "local",
        }
    }

    #[must_use]
    pub const fn to_api(self) -> api::QuickCommandSource {
        match self {
            QuickCommandSource::Global => api::QuickCommandSource::Global,
            QuickCommandSource::Repository => api::QuickCommandSource::Repository,
            QuickCommandSource::Local => api::QuickCommandSource::Local,
        }
    }

    #[must_use]
    pub fn of_api(value: i32) -> Option<Self> {
        match api::QuickCommandSource::try_from(value).ok()? {
            api::QuickCommandSource::Global => Some(QuickCommandSource::Global),
            api::QuickCommandSource::Repository => Some(QuickCommandSource::Repository),
            api::QuickCommandSource::Local => Some(QuickCommandSource::Local),
            api::QuickCommandSource::Unspecified => None,
        }
    }
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
pub enum QuickCommandMode {
    #[default]
    Tab,
    SplitRight,
    SplitDown,
    Insert,
}

impl QuickCommandMode {
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            QuickCommandMode::Tab => "tab",
            QuickCommandMode::SplitRight => "split_right",
            QuickCommandMode::SplitDown => "split_down",
            QuickCommandMode::Insert => "insert",
        }
    }

    pub fn parse_str(value: &str) -> Result<Self, String> {
        match value.trim() {
            "tab" => Ok(QuickCommandMode::Tab),
            "split_right" | "split-right" => Ok(QuickCommandMode::SplitRight),
            "split_down" | "split-down" => Ok(QuickCommandMode::SplitDown),
            "insert" => Ok(QuickCommandMode::Insert),
            other => Err(format!(
                "unknown mode {other:?} (expected tab, split_right, split_down, or insert)"
            )),
        }
    }

    #[must_use]
    pub const fn to_api(self) -> api::QuickCommandMode {
        match self {
            QuickCommandMode::Tab => api::QuickCommandMode::Tab,
            QuickCommandMode::SplitRight => api::QuickCommandMode::SplitRight,
            QuickCommandMode::SplitDown => api::QuickCommandMode::SplitDown,
            QuickCommandMode::Insert => api::QuickCommandMode::Insert,
        }
    }

    #[must_use]
    pub fn of_api(value: i32) -> Option<Self> {
        match api::QuickCommandMode::try_from(value).ok()? {
            api::QuickCommandMode::Tab => Some(QuickCommandMode::Tab),
            api::QuickCommandMode::SplitRight => Some(QuickCommandMode::SplitRight),
            api::QuickCommandMode::SplitDown => Some(QuickCommandMode::SplitDown),
            api::QuickCommandMode::Insert => Some(QuickCommandMode::Insert),
            api::QuickCommandMode::Unspecified => None,
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum ShellCommand {
    Argv(Vec<String>),
    Shell(String),
}

impl ShellCommand {
    pub fn to_argv(&self) -> Result<Argv, String> {
        match self {
            ShellCommand::Argv(words) => Argv::parse(words.clone()),
            ShellCommand::Shell(script) => {
                Argv::parse(vec!["sh".to_owned(), "-lc".to_owned(), script.clone()])
            }
        }
    }

    #[must_use]
    pub fn as_insert_text(&self) -> String {
        match self {
            ShellCommand::Shell(script) => script.clone(),
            ShellCommand::Argv(words) => words
                .iter()
                .map(|word| shell_quote(word))
                .collect::<Vec<_>>()
                .join(" "),
        }
    }

    #[must_use]
    pub fn to_api(&self) -> api::QuickShellCommand {
        match self {
            ShellCommand::Argv(words) => api::QuickShellCommand {
                argv: words.clone(),
                command: None,
            },
            ShellCommand::Shell(script) => api::QuickShellCommand {
                argv: Vec::new(),
                command: Some(script.clone()),
            },
        }
    }

    pub fn of_api(value: api::QuickShellCommand) -> Result<Self, String> {
        match (value.argv.is_empty(), value.command) {
            (false, None) => Ok(ShellCommand::Argv(value.argv)),
            (true, Some(script)) if !script.trim().is_empty() => Ok(ShellCommand::Shell(script)),
            (false, Some(_)) => {
                Err("shell quick command cannot set both argv and command".to_owned())
            }
            (true, _) => Err("shell quick command has neither argv nor command".to_owned()),
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct PromptCommand {
    pub prompt: String,
    pub harness: Option<Harness>,
}

impl PromptCommand {
    #[must_use]
    pub fn to_api(&self) -> api::QuickPromptCommand {
        api::QuickPromptCommand {
            prompt: self.prompt.clone(),
            harness: self.harness.map(Harness::to_api).map(i32::from),
        }
    }

    pub fn of_api(value: api::QuickPromptCommand) -> Result<Self, String> {
        if value.prompt.trim().is_empty() {
            return Err("prompt quick command has empty prompt".to_owned());
        }
        let harness = value
            .harness
            .map(|raw| Harness::said(Some(raw)))
            .transpose()?;
        Ok(PromptCommand {
            prompt: value.prompt,
            harness,
        })
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum QuickCommandKind {
    Shell(ShellCommand),
    Prompt(PromptCommand),
}

impl QuickCommandKind {
    #[must_use]
    pub const fn as_str(&self) -> &'static str {
        match self {
            QuickCommandKind::Shell(_) => "shell",
            QuickCommandKind::Prompt(_) => "prompt",
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct QuickCommand {
    pub id: String,
    pub label: String,
    pub source: QuickCommandSource,
    pub mode: QuickCommandMode,
    pub scope_tag: Option<String>,
    pub kind: QuickCommandKind,
}

impl QuickCommand {
    #[must_use]
    pub fn insert_text(&self) -> String {
        match &self.kind {
            QuickCommandKind::Shell(shell) => shell.as_insert_text(),
            QuickCommandKind::Prompt(prompt) => prompt.prompt.clone(),
        }
    }

    #[must_use]
    pub fn to_api(&self) -> api::QuickCommand {
        let kind = match &self.kind {
            QuickCommandKind::Shell(shell) => api::quick_command::Kind::Shell(shell.to_api()),
            QuickCommandKind::Prompt(prompt) => api::quick_command::Kind::Prompt(prompt.to_api()),
        };
        api::QuickCommand {
            id: self.id.clone(),
            label: self.label.clone(),
            source: self.source.to_api().into(),
            mode: self.mode.to_api().into(),
            scope_tag: self.scope_tag.clone(),
            kind: Some(kind),
        }
    }

    pub fn of_api(value: api::QuickCommand) -> Result<Self, String> {
        let source = QuickCommandSource::of_api(value.source)
            .ok_or_else(|| "quick command has unknown source".to_owned())?;
        let mode = QuickCommandMode::of_api(value.mode)
            .ok_or_else(|| "quick command has unknown mode".to_owned())?;
        let kind = match value.kind {
            Some(api::quick_command::Kind::Shell(shell)) => {
                QuickCommandKind::Shell(ShellCommand::of_api(shell)?)
            }
            Some(api::quick_command::Kind::Prompt(prompt)) => {
                QuickCommandKind::Prompt(PromptCommand::of_api(prompt)?)
            }
            None => return Err("quick command has no kind".to_owned()),
        };
        if value.id.is_empty() {
            return Err("quick command has empty id".to_owned());
        }
        let label = if value.label.is_empty() {
            value.id.clone()
        } else {
            value.label
        };
        Ok(QuickCommand {
            id: value.id,
            label,
            source,
            mode,
            scope_tag: value.scope_tag,
            kind,
        })
    }
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct LoadedQuickCommands {
    pub commands: Vec<QuickCommand>,
    pub warnings: Vec<String>,
    pub repo_root: Option<String>,
    pub repo_config_sha256: Option<String>,
}

impl LoadedQuickCommands {
    #[must_use]
    pub fn to_api(&self) -> api::ListQuickCommandsResponse {
        api::ListQuickCommandsResponse {
            commands: self.commands.iter().map(QuickCommand::to_api).collect(),
            warnings: self.warnings.clone(),
            repo_root: self.repo_root.clone(),
            repo_config_sha256: self.repo_config_sha256.clone(),
        }
    }

    pub fn of_api(value: api::ListQuickCommandsResponse) -> Result<Self, String> {
        let mut commands = Vec::with_capacity(value.commands.len());
        for command in value.commands {
            commands.push(QuickCommand::of_api(command)?);
        }
        Ok(LoadedQuickCommands {
            commands,
            warnings: value.warnings,
            repo_root: value.repo_root,
            repo_config_sha256: value.repo_config_sha256,
        })
    }
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
struct ParsedScope {
    commands: Vec<QuickCommand>,
    warnings: Vec<String>,
}

#[must_use]
pub fn load_for_dir(dir: Option<&Dir>) -> LoadedQuickCommands {
    let global = load_global_cached();
    let repo_root = dir.and_then(resolve_repo_root);
    load_with_scopes(global, repo_root.as_deref())
}

#[must_use]
pub fn load_from_paths(
    global_path: Option<&Path>,
    repo_root: Option<&Path>,
) -> LoadedQuickCommands {
    let global = global_path.map_or_else(ParsedScope::default, |path| {
        load_scope_file(path, QuickCommandSource::Global).0
    });
    load_with_scopes(global, repo_root)
}

fn load_with_scopes(global: ParsedScope, repo_root: Option<&Path>) -> LoadedQuickCommands {
    let (repo, repo_sha256) = match repo_root {
        Some(root) => {
            let repo_path = root.join(REPO_CONFIG_FILE);
            load_scope_file(&repo_path, QuickCommandSource::Repository)
        }
        None => (ParsedScope::default(), None),
    };
    let local = match repo_root {
        Some(root) => {
            let local_path = root.join(LOCAL_CONFIG_FILE);
            load_scope_file(&local_path, QuickCommandSource::Local).0
        }
        None => ParsedScope::default(),
    };
    let mut warnings = Vec::new();
    for warning in global
        .warnings
        .into_iter()
        .chain(repo.warnings)
        .chain(local.warnings)
    {
        push_warning(&mut warnings, warning);
    }
    let commands = merge_scopes(global.commands, repo.commands, local.commands);
    LoadedQuickCommands {
        commands,
        warnings,
        repo_root: repo_root.map(|root| root.to_string_lossy().into_owned()),
        repo_config_sha256: repo_sha256,
    }
}

fn load_global_cached() -> ParsedScope {
    let Some(path) = config_path() else {
        return ParsedScope::default();
    };
    load_global_cached_at(&path)
}

fn load_global_cached_at(path: &Path) -> ParsedScope {
    let current_stamp = stamp_of(path);
    let mut guard = GLOBAL_CACHE.lock().unwrap_or_else(PoisonError::into_inner);
    if let Some(cached) = guard.as_ref()
        && cached.path == path
        && cached.stamp == current_stamp
    {
        return cached.parsed.clone();
    }
    let (parsed, read_stamp) = load_scope_file_with_stamp(path, QuickCommandSource::Global);
    *guard = Some(CachedGlobal {
        path: path.to_path_buf(),
        stamp: read_stamp,
        parsed: parsed.clone(),
    });
    parsed
}

fn load_scope_file(path: &Path, source: QuickCommandSource) -> (ParsedScope, Option<String>) {
    match read_config_file_with_stamp(path, OwnerPolicy::CurrentUserOrRoot) {
        Ok(Some(read)) => {
            let digest = if source == QuickCommandSource::Repository {
                Some(sha256_hex(read.content.as_bytes()))
            } else {
                None
            };
            (
                parse_quick_commands_toml(&read.content, source, path),
                digest,
            )
        }
        Ok(None) => (ParsedScope::default(), None),
        Err(failed) => (
            ParsedScope {
                commands: Vec::new(),
                warnings: vec![format!(
                    "{}: {}",
                    path.display(),
                    failed.error.format_reason()
                )],
            },
            None,
        ),
    }
}

fn load_scope_file_with_stamp(
    path: &Path,
    source: QuickCommandSource,
) -> (ParsedScope, Option<ConfigStamp>) {
    match read_config_file_with_stamp(path, OwnerPolicy::CurrentUserOrRoot) {
        Ok(Some(read)) => (
            parse_quick_commands_toml(&read.content, source, path),
            Some(read.stamp),
        ),
        Ok(None) => (ParsedScope::default(), None),
        Err(failed) => (
            ParsedScope {
                commands: Vec::new(),
                warnings: vec![format!(
                    "{}: {}",
                    path.display(),
                    failed.error.format_reason()
                )],
            },
            failed.stamp,
        ),
    }
}

fn resolve_repo_root(dir: &Dir) -> Option<PathBuf> {
    let top = git::says(dir, "rev-parse", &["--show-toplevel"], &[] as &[&str]).ok()?;
    let trimmed = top.trim_end_matches(['\r', '\n']);
    if trimmed.is_empty() {
        return None;
    }
    Some(PathBuf::from(trimmed))
}

fn merge_scopes(
    global: Vec<QuickCommand>,
    repo: Vec<QuickCommand>,
    local: Vec<QuickCommand>,
) -> Vec<QuickCommand> {
    let mut seen: HashSet<String> = HashSet::new();
    let mut merged = Vec::with_capacity(local.len() + repo.len() + global.len());
    for command in local.into_iter().chain(repo).chain(global) {
        if seen.insert(command.id.clone()) {
            merged.push(command);
        }
    }
    merged
}

#[must_use]
fn parse_quick_commands_toml(
    content: &str,
    source: QuickCommandSource,
    path: &Path,
) -> ParsedScope {
    let mut parsed = ParsedScope::default();
    let table: Value = match toml::from_str(content) {
        Ok(value) => value,
        Err(error) => {
            push_warning(
                &mut parsed.warnings,
                format!("{} did not parse: {error}", path.display()),
            );
            return parsed;
        }
    };
    let Some(entries) = table.get("quick_commands") else {
        return parsed;
    };
    let Some(list) = entries.as_array() else {
        push_warning(
            &mut parsed.warnings,
            format!(
                "{}: [[quick_commands]] must be an array of tables",
                path.display()
            ),
        );
        return parsed;
    };
    let mut seen_ids: HashSet<String> = HashSet::new();
    for (index, item) in list.iter().take(QUICK_COMMANDS_RAW_ENTRIES_MAX).enumerate() {
        if parsed.commands.len() >= QUICK_COMMANDS_SCOPE_MAX {
            push_warning(
                &mut parsed.warnings,
                format!(
                    "{}: more than {QUICK_COMMANDS_SCOPE_MAX} quick_commands entries; ignoring extras",
                    path.display()
                ),
            );
            break;
        }
        match parse_entry(item, source, index) {
            Ok(command) => {
                if !seen_ids.insert(command.id.clone()) {
                    push_warning(
                        &mut parsed.warnings,
                        format!(
                            "{}: duplicate quick command id {:?}; keeping first definition",
                            path.display(),
                            command.id
                        ),
                    );
                    continue;
                }
                parsed.commands.push(command);
            }
            Err(why) => {
                push_warning(
                    &mut parsed.warnings,
                    format!("{}: quick_commands[{}]: {why}", path.display(), index + 1),
                );
            }
        }
    }
    if list.len() > QUICK_COMMANDS_RAW_ENTRIES_MAX {
        push_warning(
            &mut parsed.warnings,
            format!(
                "{}: quick_commands exceeds {QUICK_COMMANDS_RAW_ENTRIES_MAX} raw entries",
                path.display()
            ),
        );
    }
    parsed
}

fn parse_entry(
    value: &Value,
    source: QuickCommandSource,
    _index: usize,
) -> Result<QuickCommand, String> {
    let table = value
        .as_table()
        .ok_or_else(|| "entry must be a table".to_owned())?;
    for key in table.keys() {
        if !ALLOWED_KEYS.contains(&key.as_str()) && !ALLOWED_EXTRA_KEYS.contains(&key.as_str()) {
            return Err(format!("unknown field {key:?}"));
        }
    }
    let raw_label = optional_bounded_string(table, "label", QUICK_COMMAND_LABEL_BYTES_MAX)?;
    let raw_id = optional_bounded_string(table, "id", QUICK_COMMAND_ID_BYTES_MAX)?;
    let id = match (raw_id, raw_label.as_deref()) {
        (Some(id), _) => validate_id(&id)?,
        (None, Some(label)) => slugify_id(label)?,
        (None, None) => return Err("must set `id` or `label`".to_owned()),
    };
    let label = raw_label.unwrap_or_else(|| id.clone());
    let mode = match optional_bounded_string(table, "mode", 32)? {
        Some(mode) => QuickCommandMode::parse_str(&mode)?,
        None => QuickCommandMode::default(),
    };
    let scope_tag = match (
        optional_bounded_string(table, "scope_tag", QUICK_COMMAND_SCOPE_TAG_BYTES_MAX)?,
        optional_bounded_string(table, "scope", QUICK_COMMAND_SCOPE_TAG_BYTES_MAX)?,
    ) {
        (Some(tag), None) | (None, Some(tag)) => Some(tag),
        (Some(_), Some(_)) => return Err("cannot set both `scope` and `scope_tag`".to_owned()),
        (None, None) => None,
    };
    let kind = parse_kind(table)?;
    Ok(QuickCommand {
        id,
        label,
        source,
        mode,
        scope_tag,
        kind,
    })
}

fn parse_kind(table: &toml::map::Map<String, Value>) -> Result<QuickCommandKind, String> {
    let explicit_kind = optional_bounded_string(table, "kind", 16)?;
    let has_shell_fields =
        table.contains_key("argv") || table.contains_key("shell") || table.contains_key("command");
    let has_prompt_fields = table.contains_key("prompt") || table.contains_key("harness");

    let resolved_kind = match explicit_kind.as_deref() {
        Some("shell") => "shell",
        Some("prompt") => "prompt",
        Some(other) => {
            return Err(format!(
                "unknown kind {other:?} (expected \"shell\" or \"prompt\")"
            ));
        }
        None => match (has_shell_fields, has_prompt_fields) {
            (true, false) => "shell",
            (false, true) => "prompt",
            (true, true) => {
                return Err(
                    "entry mixes shell and prompt fields; specify `kind` cleanly".to_owned(),
                );
            }
            (false, false) => {
                return Err("must specify shell (`argv`/`shell`/`command`) or `prompt`".to_owned());
            }
        },
    };

    match resolved_kind {
        "shell" => {
            if has_prompt_fields {
                return Err("shell quick command cannot set `prompt` or `harness`".to_owned());
            }
            Ok(QuickCommandKind::Shell(parse_shell_command(table)?))
        }
        "prompt" => {
            if has_shell_fields {
                return Err(
                    "prompt quick command cannot set `argv`, `shell`, or `command`".to_owned(),
                );
            }
            Ok(QuickCommandKind::Prompt(parse_prompt_command(table)?))
        }
        _ => unreachable!("resolved_kind is shell or prompt"),
    }
}

fn parse_shell_command(table: &toml::map::Map<String, Value>) -> Result<ShellCommand, String> {
    let present = ["argv", "shell", "command"]
        .into_iter()
        .filter(|key| table.contains_key(*key))
        .count();
    if present == 0 {
        return Err("shell quick command must set `argv`, `shell`, or `command`".to_owned());
    }
    if present > 1 {
        return Err(
            "shell quick command must set only one of `argv`, `shell`, or `command`".to_owned(),
        );
    }
    if let Some(value) = table.get("argv") {
        return parse_argv_value(value, "argv");
    }
    if let Some(value) = table.get("shell") {
        let script = parse_bounded_non_empty_str(value, "shell", QUICK_COMMAND_SHELL_BYTES_MAX)?;
        return Ok(ShellCommand::Shell(script));
    }
    if let Some(value) = table.get("command") {
        return match value {
            Value::Array(_) => parse_argv_value(value, "command"),
            Value::String(_) => {
                let script =
                    parse_bounded_non_empty_str(value, "command", QUICK_COMMAND_SHELL_BYTES_MAX)?;
                Ok(ShellCommand::Shell(script))
            }
            _ => Err("`command` must be a string or array of strings".to_owned()),
        };
    }
    unreachable!("present == 1 checked above")
}

fn parse_argv_value(value: &Value, field: &str) -> Result<ShellCommand, String> {
    let items = value
        .as_array()
        .ok_or_else(|| format!("`{field}` must be an array of strings"))?;
    if items.is_empty() {
        return Err(format!("`{field}` must not be empty"));
    }
    if items.len() > QUICK_COMMAND_ARGS_MAX {
        return Err(format!(
            "`{field}` exceeds {QUICK_COMMAND_ARGS_MAX} arguments"
        ));
    }
    let mut words = Vec::with_capacity(items.len());
    for (index, item) in items.iter().enumerate() {
        let word = item
            .as_str()
            .ok_or_else(|| format!("`{field}[{index}]` must be a string"))?;
        if index == 0 && word.trim().is_empty() {
            return Err(format!("`{field}[0]` must not be empty"));
        }
        if word.len() > QUICK_COMMAND_ARG_BYTES_MAX {
            return Err(format!(
                "`{field}[{index}]` exceeds {QUICK_COMMAND_ARG_BYTES_MAX} bytes"
            ));
        }
        if word.contains('\0') {
            return Err(format!("`{field}[{index}]` contains a NUL byte"));
        }
        words.push(word.to_owned());
    }
    Ok(ShellCommand::Argv(words))
}

fn parse_prompt_command(table: &toml::map::Map<String, Value>) -> Result<PromptCommand, String> {
    let prompt_val = table
        .get("prompt")
        .ok_or_else(|| "prompt quick command must set `prompt`".to_owned())?;
    let prompt = parse_bounded_non_empty_str(prompt_val, "prompt", QUICK_COMMAND_PROMPT_BYTES_MAX)?;
    let harness = match optional_bounded_string(table, "harness", 32)? {
        Some(raw) => Some(parse_harness(&raw)?),
        None => None,
    };
    Ok(PromptCommand { prompt, harness })
}

fn parse_harness(raw: &str) -> Result<Harness, String> {
    match raw.trim().to_ascii_lowercase().as_str() {
        "claude" | "claude-code" => Ok(Harness::ClaudeCode),
        "codex" => Ok(Harness::Codex),
        "pi" => Ok(Harness::Pi),
        "agy" | "antigravity" => Ok(Harness::Antigravity),
        other => Err(format!(
            "unknown harness {other:?} (expected claude, codex, pi, or agy)"
        )),
    }
}

fn optional_bounded_string(
    table: &toml::map::Map<String, Value>,
    field: &str,
    max_bytes: usize,
) -> Result<Option<String>, String> {
    let Some(value) = table.get(field) else {
        return Ok(None);
    };
    parse_bounded_non_empty_str(value, field, max_bytes).map(Some)
}

fn parse_bounded_non_empty_str(
    value: &Value,
    field: &str,
    max_bytes: usize,
) -> Result<String, String> {
    let text = value
        .as_str()
        .ok_or_else(|| format!("`{field}` must be a string"))?;
    let trimmed = text.trim();
    if trimmed.is_empty() {
        return Err(format!("`{field}` must not be empty"));
    }
    if text.len() > max_bytes {
        return Err(format!("`{field}` exceeds {max_bytes} bytes"));
    }
    if text.contains('\0') {
        return Err(format!("`{field}` contains a NUL byte"));
    }
    Ok(trimmed.to_owned())
}

fn validate_id(raw: &str) -> Result<String, String> {
    if raw.is_empty() || raw.len() > QUICK_COMMAND_ID_BYTES_MAX {
        return Err(format!(
            "`id` must be 1..={QUICK_COMMAND_ID_BYTES_MAX} bytes"
        ));
    }
    if !raw
        .bytes()
        .all(|byte| byte.is_ascii_alphanumeric() || matches!(byte, b'-' | b'_' | b'.' | b':'))
    {
        return Err(format!(
            "`id` {raw:?} may contain only ASCII letters, digits, `-`, `_`, `.`, or `:`"
        ));
    }
    Ok(raw.to_owned())
}

fn slugify_id(label: &str) -> Result<String, String> {
    let mut slug = String::new();
    let mut prev_dash = false;
    for ch in label.chars() {
        if ch.is_ascii_alphanumeric() {
            slug.push(ch.to_ascii_lowercase());
            prev_dash = false;
        } else if !slug.is_empty() && !prev_dash {
            slug.push('-');
            prev_dash = true;
        }
        if slug.len() >= QUICK_COMMAND_ID_BYTES_MAX {
            break;
        }
    }
    while slug.ends_with('-') {
        slug.pop();
    }
    if slug.is_empty() {
        return Err("could not derive a valid `id` from `label`; set `id` explicitly".to_owned());
    }
    Ok(slug)
}

fn push_warning(warnings: &mut Vec<String>, message: String) {
    if warnings.len() < QUICK_COMMAND_WARNINGS_MAX {
        warnings.push(message);
    }
}

#[must_use]
pub fn sha256_hex(bytes: &[u8]) -> String {
    let digest = sha256(bytes);
    let hex = digest_to_hex(&digest);
    String::from_utf8(hex.to_vec()).expect("sha256 hex digest is valid UTF-8")
}

#[must_use]
pub fn shell_quote(word: &str) -> String {
    if !word.is_empty()
        && word.bytes().all(|byte| {
            byte.is_ascii_alphanumeric()
                || matches!(byte, b'-' | b'_' | b'.' | b'/' | b':' | b'@' | b'+' | b'=')
        })
    {
        return word.to_owned();
    }
    let mut quoted = String::with_capacity(word.len() + 2);
    quoted.push('\'');
    for ch in word.chars() {
        if ch == '\'' {
            quoted.push_str("'\\''");
        } else {
            quoted.push(ch);
        }
    }
    quoted.push('\'');
    quoted
}

#[derive(Clone, Debug, Default, Serialize, Deserialize, PartialEq, Eq)]
struct TrustFile {
    #[serde(default)]
    hosts: BTreeMap<String, BTreeMap<String, String>>,
}

#[derive(Clone, Debug)]
pub struct QuickCommandTrustStore {
    path: Option<PathBuf>,
    data: TrustFile,
}

impl QuickCommandTrustStore {
    #[must_use]
    pub fn load() -> Self {
        match state::path(TRUST_STORE_FILE) {
            Ok(path) => Self::load_from(path),
            Err(_) => Self {
                path: None,
                data: TrustFile::default(),
            },
        }
    }

    #[must_use]
    pub fn load_from(path: PathBuf) -> Self {
        let data =
            match read_bounded_file(&path, OwnerPolicy::CurrentUserOrRoot, TRUST_STORE_BYTES_MAX) {
                Ok(Some(text)) => serde_json::from_str(&text).unwrap_or_default(),
                Ok(None) | Err(_) => TrustFile::default(),
            };
        Self {
            path: Some(path),
            data,
        }
    }

    #[must_use]
    pub fn is_trusted(&self, host_key: &str, repo_root: &str, sha256_digest: &str) -> bool {
        self.data
            .hosts
            .get(host_key)
            .and_then(|repos| repos.get(repo_root))
            .is_some_and(|trusted| trusted == sha256_digest)
    }

    pub fn trust(
        &mut self,
        host_key: &str,
        repo_root: &str,
        sha256_digest: &str,
    ) -> Result<(), String> {
        let total: usize = self.data.hosts.values().map(BTreeMap::len).sum();
        let already_present = self
            .data
            .hosts
            .get(host_key)
            .is_some_and(|repos| repos.contains_key(repo_root));
        if !already_present && total >= TRUST_ENTRIES_MAX {
            return Err(format!(
                "quick command trust store reached {TRUST_ENTRIES_MAX} entries"
            ));
        }
        self.data
            .hosts
            .entry(host_key.to_owned())
            .or_default()
            .insert(repo_root.to_owned(), sha256_digest.to_owned());
        let Some(path) = &self.path else {
            return Ok(());
        };
        if let Some(parent) = path.parent() {
            DirBuilder::new()
                .recursive(true)
                .mode(0o700)
                .create(parent)
                .map_err(|error| format!("creating {}: {error}", parent.display()))?;
        }
        let encoded = serde_json::to_vec_pretty(&self.data)
            .map_err(|error| format!("serializing quick command trust store: {error}"))?;
        atomic_write(path, &encoded, 0o600)
            .map(|_| ())
            .map_err(|error| format!("writing {}: {error}", path.display()))
    }
}

#[cfg(test)]
mod tests {
    use std::fmt::Write as _;
    use std::fs;
    use std::os::unix::fs::PermissionsExt as _;

    use super::*;

    fn write_private(path: &Path, content: &str) {
        fs::write(path, content).expect("write file");
        fs::set_permissions(path, fs::Permissions::from_mode(0o600)).expect("chmod 0600");
    }

    #[test]
    fn parses_shell_and_prompt_entries_with_modes_and_tags() {
        let dir = tempfile::tempdir().expect("tempdir");
        let path = dir.path().join("config.toml");
        write_private(
            &path,
            r#"
[[quick_commands]]
id = "test"
label = "Run Tests"
argv = ["cargo", "test", "--workspace"]
mode = "split_right"
scope = "rust"

[[quick_commands]]
id = "dev"
shell = "npm run dev"
mode = "tab"

[[quick_commands]]
id = "review"
label = "Code Review"
prompt = "Review the current diff for bugs"
harness = "codex"
mode = "insert"
scope_tag = "ai"
"#,
        );
        let loaded = load_from_paths(Some(&path), None);
        assert!(loaded.warnings.is_empty(), "{:?}", loaded.warnings);
        assert_eq!(loaded.commands.len(), 3);

        assert_eq!(loaded.commands[0].id, "test");
        assert_eq!(loaded.commands[0].label, "Run Tests");
        assert_eq!(loaded.commands[0].source, QuickCommandSource::Global);
        assert_eq!(loaded.commands[0].mode, QuickCommandMode::SplitRight);
        assert_eq!(loaded.commands[0].scope_tag.as_deref(), Some("rust"));
        assert_eq!(
            loaded.commands[0].kind,
            QuickCommandKind::Shell(ShellCommand::Argv(vec![
                "cargo".to_owned(),
                "test".to_owned(),
                "--workspace".to_owned(),
            ]))
        );
        assert_eq!(loaded.commands[0].insert_text(), "cargo test --workspace");

        assert_eq!(loaded.commands[1].id, "dev");
        assert_eq!(loaded.commands[1].label, "dev");
        assert_eq!(
            loaded.commands[1].kind,
            QuickCommandKind::Shell(ShellCommand::Shell("npm run dev".to_owned()))
        );

        assert_eq!(loaded.commands[2].id, "review");
        assert_eq!(loaded.commands[2].mode, QuickCommandMode::Insert);
        assert_eq!(loaded.commands[2].scope_tag.as_deref(), Some("ai"));
        assert_eq!(
            loaded.commands[2].kind,
            QuickCommandKind::Prompt(PromptCommand {
                prompt: "Review the current diff for bugs".to_owned(),
                harness: Some(Harness::Codex),
            })
        );
    }

    #[test]
    fn merges_global_repo_and_local_in_deterministic_precedence_order() {
        let dir = tempfile::tempdir().expect("tempdir");
        let global_path = dir.path().join("config.toml");
        let repo_dir = dir.path().join("repo");
        fs::create_dir(&repo_dir).expect("mkdir repo");

        write_private(
            &global_path,
            r#"
[[quick_commands]]
id = "build"
command = "global build"

[[quick_commands]]
id = "lint"
command = "global lint"
"#,
        );
        write_private(
            &repo_dir.join("lune.toml"),
            r#"
[[quick_commands]]
id = "build"
command = "repo build"

[[quick_commands]]
id = "test"
command = "repo test"
"#,
        );
        write_private(
            &repo_dir.join(".lune.local.toml"),
            r#"
[[quick_commands]]
id = "test"
command = "local test"
"#,
        );

        let loaded = load_from_paths(Some(&global_path), Some(&repo_dir));
        assert!(loaded.warnings.is_empty(), "{:?}", loaded.warnings);
        assert!(loaded.repo_config_sha256.is_some());
        assert_eq!(
            loaded.repo_root.as_deref(),
            Some(repo_dir.to_string_lossy().as_ref())
        );

        let summary: Vec<(&str, QuickCommandSource, String)> = loaded
            .commands
            .iter()
            .map(|cmd| (cmd.id.as_str(), cmd.source, cmd.insert_text()))
            .collect();
        assert_eq!(
            summary,
            vec![
                ("test", QuickCommandSource::Local, "local test".to_owned()),
                (
                    "build",
                    QuickCommandSource::Repository,
                    "repo build".to_owned()
                ),
                ("lint", QuickCommandSource::Global, "global lint".to_owned()),
            ]
        );
    }

    #[test]
    fn enforces_fifty_entry_cap_per_scope_with_non_fatal_warning() {
        let dir = tempfile::tempdir().expect("tempdir");
        let repo_dir = dir.path().join("repo");
        fs::create_dir(&repo_dir).expect("mkdir repo");
        let mut content = String::new();
        for index in 0..55 {
            let _ = writeln!(
                content,
                "[[quick_commands]]\nid = \"cmd-{index}\"\ncommand = \"echo {index}\""
            );
        }
        write_private(&repo_dir.join("lune.toml"), &content);

        let loaded = load_from_paths(None, Some(&repo_dir));
        assert_eq!(loaded.commands.len(), QUICK_COMMANDS_SCOPE_MAX);
        assert!(
            loaded
                .warnings
                .iter()
                .any(|warning| warning.contains("more than 50 quick_commands")),
            "{:?}",
            loaded.warnings
        );
    }

    #[test]
    fn trust_store_tracks_repo_hash_and_invalidates_on_change() {
        let dir = tempfile::tempdir().expect("tempdir");
        let store_path = dir.path().join("quick-command-trust.json");
        let mut store = QuickCommandTrustStore::load_from(store_path.clone());

        let hash_v1 = sha256_hex(b"[[quick_commands]]\nid = \"a\"\ncommand = \"echo 1\"\n");
        let hash_v2 = sha256_hex(b"[[quick_commands]]\nid = \"a\"\ncommand = \"echo 2\"\n");

        assert!(!store.is_trusted("local", "/repo", &hash_v1));
        store.trust("local", "/repo", &hash_v1).expect("trust v1");
        assert!(store.is_trusted("local", "/repo", &hash_v1));
        assert!(!store.is_trusted("local", "/repo", &hash_v2));
        assert!(!store.is_trusted("remote-box", "/repo", &hash_v1));

        let reloaded = QuickCommandTrustStore::load_from(store_path);
        assert!(reloaded.is_trusted("local", "/repo", &hash_v1));
        assert!(!reloaded.is_trusted("local", "/repo", &hash_v2));
    }

    #[test]
    fn rejects_group_writable_repo_config_with_non_fatal_warning() {
        let dir = tempfile::tempdir().expect("tempdir");
        let repo_dir = dir.path().join("repo");
        fs::create_dir(&repo_dir).expect("mkdir repo");
        let path = repo_dir.join("lune.toml");
        fs::write(
            &path,
            "[[quick_commands]]\nid = \"a\"\ncommand = \"echo 1\"\n",
        )
        .expect("write");
        fs::set_permissions(&path, fs::Permissions::from_mode(0o664)).expect("chmod 0664");

        let loaded = load_from_paths(None, Some(&repo_dir));
        assert_eq!(loaded.commands, Vec::<QuickCommand>::new());
        assert!(loaded.repo_config_sha256.is_none());
        assert_eq!(loaded.warnings.len(), 1);
    }

    #[test]
    fn round_trips_quick_commands_through_proto_api() {
        let loaded = LoadedQuickCommands {
            commands: vec![
                QuickCommand {
                    id: "test".to_owned(),
                    label: "Run Tests".to_owned(),
                    source: QuickCommandSource::Repository,
                    mode: QuickCommandMode::SplitDown,
                    scope_tag: Some("ci".to_owned()),
                    kind: QuickCommandKind::Shell(ShellCommand::Argv(vec![
                        "cargo".to_owned(),
                        "test".to_owned(),
                    ])),
                },
                QuickCommand {
                    id: "ask".to_owned(),
                    label: "Ask Claude".to_owned(),
                    source: QuickCommandSource::Global,
                    mode: QuickCommandMode::Tab,
                    scope_tag: None,
                    kind: QuickCommandKind::Prompt(PromptCommand {
                        prompt: "Explain this crate".to_owned(),
                        harness: Some(Harness::ClaudeCode),
                    }),
                },
            ],
            warnings: vec!["one warning".to_owned()],
            repo_root: Some("/tmp/repo".to_owned()),
            repo_config_sha256: Some("abc123".to_owned()),
        };
        let wire = loaded.to_api();
        let decoded = LoadedQuickCommands::of_api(wire).expect("decode");
        assert_eq!(decoded, loaded);
    }

    #[test]
    fn global_config_reloads_when_config_stamp_changes() {
        let dir = tempfile::tempdir().expect("tempdir");
        let path = dir.path().join("config.toml");
        write_private(
            &path,
            "[[quick_commands]]\nid = \"first\"\ncommand = \"echo first\"\n",
        );
        let first = load_global_cached_at(&path);
        assert_eq!(first.commands.len(), 1);
        assert_eq!(first.commands[0].id, "first");

        write_private(
            &path,
            "[[quick_commands]]\nid = \"second\"\ncommand = \"echo second-updated\"\n",
        );
        let second = load_global_cached_at(&path);
        assert_eq!(second.commands.len(), 1);
        assert_eq!(second.commands[0].id, "second");
        assert_eq!(second.commands[0].insert_text(), "echo second-updated");
    }
}

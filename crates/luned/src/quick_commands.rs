use std::collections::HashSet;
use std::fmt;
use std::path::{Path, PathBuf};
use std::sync::{Mutex, PoisonError};

use lune_domain::agent::Harness;
use lune_domain::projects::{Argv, Dir, Name, Opens, Prompted, quoted};
use lune_protocol::program_resume::escape_for_display;
use lune_protocol::sha256::{digest_to_hex, sha256};
use toml::Value;
use toml::map::Map;

use crate::api;
use crate::config_file::{
    ConfigStamp, OwnerPolicy, config_path, read_config_file_with_stamp, stamp_of,
};
use crate::git;

mod trust;

pub use trust::QuickCommandTrustStore;

pub const QUICK_COMMANDS_SCOPE_MAX: usize = 50;

const QUICK_COMMANDS_RAW_ENTRIES_MAX: usize = 256;

pub const QUICK_COMMAND_ID_BYTES_MAX: usize = 64;

pub const QUICK_COMMAND_PROMPT_BYTES_MAX: usize = 32 * 1024;

const QUICK_COMMAND_WARNINGS_MAX: usize = 64;

const SHORT_DIGEST_CHARS: usize = 12;

const SHELL_KEYS: [&str; 3] = ["argv", "shell", "command"];

const PROMPT_KEYS: [&str; 2] = ["prompt", "harness"];

const COMMON_KEYS: [&str; 6] = ["id", "label", "kind", "mode", "scope", "scope_tag"];

const _: () = assert!(QUICK_COMMANDS_SCOPE_MAX > 0);
const _: () = assert!(QUICK_COMMANDS_RAW_ENTRIES_MAX >= QUICK_COMMANDS_SCOPE_MAX);
const _: () = assert!(QUICK_COMMAND_ID_BYTES_MAX > 0);
const _: () = assert!(QUICK_COMMAND_ID_BYTES_MAX <= lune_domain::projects::NAME_CHARS_MAX);
const _: () = assert!(QUICK_COMMAND_PROMPT_BYTES_MAX > 0);
const _: () = assert!(QUICK_COMMAND_WARNINGS_MAX > 0);
const _: () = assert!(SHORT_DIGEST_CHARS <= 64);

static GLOBAL_CACHE: Mutex<Option<CachedGlobal>> = Mutex::new(None);

#[derive(Clone, Debug)]
struct CachedGlobal {
    path: PathBuf,
    stamp: Option<ConfigStamp>,
    loaded: LoadedQuickCommands,
}

#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub struct QuickCommandId(String);

impl QuickCommandId {
    pub fn parse(raw: &str) -> Result<QuickCommandId, String> {
        if raw.is_empty() || raw.len() > QUICK_COMMAND_ID_BYTES_MAX {
            return Err(format!(
                "`id` must be 1..={QUICK_COMMAND_ID_BYTES_MAX} bytes"
            ));
        }
        if !raw
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || b"-_.:".contains(&byte))
        {
            return Err(format!(
                "`id` {raw:?} may contain only ASCII letters, digits, `-`, `_`, `.`, or `:`"
            ));
        }
        Ok(QuickCommandId(raw.to_owned()))
    }

    fn of_label(label: &Name) -> Result<QuickCommandId, String> {
        let words = label
            .as_str()
            .split(|ch: char| !ch.is_ascii_alphanumeric())
            .filter(|word| !word.is_empty())
            .map(str::to_ascii_lowercase)
            .collect::<Vec<_>>();
        if words.is_empty() {
            return Err(
                "could not derive a valid `id` from `label`; set `id` explicitly".to_owned(),
            );
        }
        QuickCommandId::parse(&words.join("-"))
    }

    #[must_use]
    pub fn as_str(&self) -> &str {
        &self.0
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum CheckoutFile {
    Repository,
    Local,
}

impl CheckoutFile {
    #[must_use]
    pub const fn name(self) -> &'static str {
        match self {
            CheckoutFile::Repository => "lune.toml",
            CheckoutFile::Local => ".lune.local.toml",
        }
    }

    const fn to_api(self) -> api::QuickCommandFile {
        match self {
            CheckoutFile::Repository => api::QuickCommandFile::Repository,
            CheckoutFile::Local => api::QuickCommandFile::Local,
        }
    }

    fn of_api(value: i32) -> Result<Self, String> {
        match api::QuickCommandFile::try_from(value) {
            Ok(api::QuickCommandFile::Repository) => Ok(CheckoutFile::Repository),
            Ok(api::QuickCommandFile::Local) => Ok(CheckoutFile::Local),
            Ok(api::QuickCommandFile::Unspecified) | Err(_) => {
                Err("quick command comes from an unknown file".to_owned())
            }
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub struct ConfigDigest([u8; 32]);

impl ConfigDigest {
    #[must_use]
    pub fn of(content: &str) -> ConfigDigest {
        ConfigDigest(sha256(content.as_bytes()))
    }

    #[must_use]
    pub fn short(&self) -> String {
        let mut hex = self.to_string();
        hex.truncate(SHORT_DIGEST_CHARS);
        hex
    }
}

impl fmt::Display for ConfigDigest {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        digest_to_hex(&self.0)
            .iter()
            .try_for_each(|digit| write!(f, "{}", char::from(*digit)))
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub struct CheckoutConfig {
    pub root: Dir,
    pub file: CheckoutFile,
    pub digest: ConfigDigest,
}

impl CheckoutConfig {
    fn to_api(&self) -> api::QuickCommandCheckout {
        api::QuickCommandCheckout {
            root: self.root.as_str().to_owned(),
            file: self.file.to_api().into(),
            sha256: self.digest.0.to_vec(),
        }
    }

    fn of_api(value: api::QuickCommandCheckout) -> Result<Self, String> {
        Ok(CheckoutConfig {
            root: Dir::parse(&value.root)?,
            file: CheckoutFile::of_api(value.file)?,
            digest: <[u8; 32]>::try_from(value.sha256)
                .map(ConfigDigest)
                .map_err(|wrong| format!("a SHA-256 digest is 32 bytes, not {}", wrong.len()))?,
        })
    }
}

impl fmt::Display for CheckoutConfig {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{}/{}", self.root, self.file.name())
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum QuickCommandSource {
    Global,
    Checkout(CheckoutConfig),
}

impl QuickCommandSource {
    #[must_use]
    pub const fn as_str(&self) -> &'static str {
        match self {
            QuickCommandSource::Global => "global",
            QuickCommandSource::Checkout(config) => match config.file {
                CheckoutFile::Repository => "repo",
                CheckoutFile::Local => "local",
            },
        }
    }

    #[must_use]
    pub const fn checkout(&self) -> Option<&CheckoutConfig> {
        match self {
            QuickCommandSource::Global => None,
            QuickCommandSource::Checkout(config) => Some(config),
        }
    }

    fn to_api(&self) -> api::quick_command::Source {
        match self {
            QuickCommandSource::Global => api::quick_command::Source::Global(()),
            QuickCommandSource::Checkout(config) => {
                api::quick_command::Source::Checkout(config.to_api())
            }
        }
    }

    fn of_api(value: api::quick_command::Source) -> Result<Self, String> {
        match value {
            api::quick_command::Source::Global(()) => Ok(QuickCommandSource::Global),
            api::quick_command::Source::Checkout(config) => {
                CheckoutConfig::of_api(config).map(QuickCommandSource::Checkout)
            }
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum QuickCommandPlace {
    Tab,
    SplitRight,
    SplitDown,
}

impl QuickCommandPlace {
    #[must_use]
    pub const fn placement(self) -> api::open_terminal_request::Placement {
        match self {
            QuickCommandPlace::Tab => api::open_terminal_request::Placement::Tab,
            QuickCommandPlace::SplitRight => api::open_terminal_request::Placement::SplitRight,
            QuickCommandPlace::SplitDown => api::open_terminal_request::Placement::SplitDown,
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum QuickCommandMode {
    Open(QuickCommandPlace),
    Insert,
}

impl QuickCommandMode {
    pub const TAB: QuickCommandMode = QuickCommandMode::Open(QuickCommandPlace::Tab);
    pub const SPLIT_RIGHT: QuickCommandMode = QuickCommandMode::Open(QuickCommandPlace::SplitRight);
    pub const SPLIT_DOWN: QuickCommandMode = QuickCommandMode::Open(QuickCommandPlace::SplitDown);

    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            QuickCommandMode::TAB => "tab",
            QuickCommandMode::SPLIT_RIGHT => "split_right",
            QuickCommandMode::SPLIT_DOWN => "split_down",
            QuickCommandMode::Insert => "insert",
        }
    }

    fn parse(value: &str) -> Result<Self, String> {
        match value {
            "tab" => Ok(QuickCommandMode::TAB),
            "split_right" | "split-right" => Ok(QuickCommandMode::SPLIT_RIGHT),
            "split_down" | "split-down" => Ok(QuickCommandMode::SPLIT_DOWN),
            "insert" => Ok(QuickCommandMode::Insert),
            other => Err(format!(
                "unknown mode {other:?} (expected tab, split_right, split_down, or insert)"
            )),
        }
    }

    const fn to_api(self) -> api::QuickCommandMode {
        match self {
            QuickCommandMode::TAB => api::QuickCommandMode::Tab,
            QuickCommandMode::SPLIT_RIGHT => api::QuickCommandMode::SplitRight,
            QuickCommandMode::SPLIT_DOWN => api::QuickCommandMode::SplitDown,
            QuickCommandMode::Insert => api::QuickCommandMode::Insert,
        }
    }

    fn of_api(value: i32) -> Result<Self, String> {
        match api::QuickCommandMode::try_from(value) {
            Ok(api::QuickCommandMode::Tab) => Ok(QuickCommandMode::TAB),
            Ok(api::QuickCommandMode::SplitRight) => Ok(QuickCommandMode::SPLIT_RIGHT),
            Ok(api::QuickCommandMode::SplitDown) => Ok(QuickCommandMode::SPLIT_DOWN),
            Ok(api::QuickCommandMode::Insert) => Ok(QuickCommandMode::Insert),
            Ok(api::QuickCommandMode::Unspecified) | Err(_) => {
                Err("quick command has unknown mode".to_owned())
            }
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ShellScript {
    text: String,
    argv: Argv,
}

impl ShellScript {
    pub fn parse(text: &str) -> Result<ShellScript, String> {
        let text = text.trim();
        if text.is_empty() {
            return Err("a shell command must not be empty".to_owned());
        }
        let argv = Argv::parse(vec!["sh".to_owned(), "-lc".to_owned(), text.to_owned()])?;
        Ok(ShellScript {
            text: text.to_owned(),
            argv,
        })
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum ShellCommand {
    Argv(Argv),
    Script(ShellScript),
}

impl ShellCommand {
    #[must_use]
    pub const fn argv(&self) -> &Argv {
        match self {
            ShellCommand::Argv(argv) => argv,
            ShellCommand::Script(script) => &script.argv,
        }
    }

    fn insert_text(&self) -> String {
        match self {
            ShellCommand::Argv(argv) => quoted(argv.words()),
            ShellCommand::Script(script) => script.text.clone(),
        }
    }

    fn to_api(&self) -> api::QuickShellCommand {
        let runs = match self {
            ShellCommand::Argv(argv) => api::quick_shell_command::Runs::Argv(argv.to_api()),
            ShellCommand::Script(script) => {
                api::quick_shell_command::Runs::Script(script.text.clone())
            }
        };
        api::QuickShellCommand { runs: Some(runs) }
    }

    fn of_api(value: api::QuickShellCommand) -> Result<Self, String> {
        match value.runs {
            Some(api::quick_shell_command::Runs::Argv(argv)) => {
                Argv::of_api(argv).map(ShellCommand::Argv)
            }
            Some(api::quick_shell_command::Runs::Script(script)) => {
                ShellScript::parse(&script).map(ShellCommand::Script)
            }
            None => Err("shell quick command says nothing to run".to_owned()),
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct PromptText(String);

impl PromptText {
    pub fn parse(text: &str) -> Result<PromptText, String> {
        let text = text.trim();
        if text.is_empty() {
            return Err("`prompt` must not be empty".to_owned());
        }
        if text.len() > QUICK_COMMAND_PROMPT_BYTES_MAX {
            return Err(format!(
                "`prompt` exceeds {QUICK_COMMAND_PROMPT_BYTES_MAX} bytes"
            ));
        }
        if text
            .chars()
            .any(|ch| ch.is_control() && !matches!(ch, '\n' | '\t'))
        {
            return Err("`prompt` holds a control character".to_owned());
        }
        Ok(PromptText(text.to_owned()))
    }

    #[must_use]
    pub fn as_str(&self) -> &str {
        &self.0
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct PromptCommand {
    pub prompt: PromptText,
    pub harness: Option<Harness>,
}

impl PromptCommand {
    pub fn prompted_in(&self, harness: Harness) -> Result<Prompted, String> {
        Prompted::of_api(api::Prompted {
            harness: harness.to_api().into(),
            words: self.prompt.as_str().to_owned(),
            launch_options: None,
        })
        .map_err(|why| format!("`prompt` cannot start {}: {why}", harness.program()))
    }

    pub fn opens_in(&self, harness: Harness) -> Result<Opens, String> {
        self.prompted_in(harness).map(Opens::Agent)
    }

    fn opens_everywhere(&self) -> Result<(), String> {
        let all = Harness::ALL;
        let harnesses = self.harness.as_ref().map_or(&all[..], std::slice::from_ref);
        harnesses
            .iter()
            .try_for_each(|harness| self.opens_in(*harness).map(drop))
    }

    fn to_api(&self) -> api::QuickPromptCommand {
        api::QuickPromptCommand {
            prompt: self.prompt.as_str().to_owned(),
            harness: self.harness.map(Harness::to_api).map(i32::from),
        }
    }

    fn of_api(value: &api::QuickPromptCommand) -> Result<Self, String> {
        Ok(PromptCommand {
            prompt: PromptText::parse(&value.prompt)?,
            harness: value
                .harness
                .map(|raw| Harness::said(Some(raw)))
                .transpose()?,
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
    pub id: QuickCommandId,
    pub label: Name,
    pub source: QuickCommandSource,
    pub mode: QuickCommandMode,
    pub scope_tag: Option<Name>,
    pub kind: QuickCommandKind,
}

impl QuickCommand {
    #[must_use]
    pub fn insert_text(&self) -> String {
        match &self.kind {
            QuickCommandKind::Shell(shell) => shell.insert_text(),
            QuickCommandKind::Prompt(prompt) => prompt.prompt.as_str().to_owned(),
        }
    }

    #[must_use]
    pub fn preview_lines(&self) -> Vec<String> {
        self.insert_text().lines().map(escape_for_display).collect()
    }

    fn to_api(&self) -> api::QuickCommand {
        let kind = match &self.kind {
            QuickCommandKind::Shell(shell) => api::quick_command::Kind::Shell(shell.to_api()),
            QuickCommandKind::Prompt(prompt) => api::quick_command::Kind::Prompt(prompt.to_api()),
        };
        api::QuickCommand {
            id: self.id.as_str().to_owned(),
            label: self.label.as_str().to_owned(),
            mode: self.mode.to_api().into(),
            scope_tag: self.scope_tag.as_ref().map(|tag| tag.as_str().to_owned()),
            source: Some(self.source.to_api()),
            kind: Some(kind),
        }
    }

    fn of_api(value: api::QuickCommand) -> Result<Self, String> {
        let kind = match value.kind {
            Some(api::quick_command::Kind::Shell(shell)) => {
                QuickCommandKind::Shell(ShellCommand::of_api(shell)?)
            }
            Some(api::quick_command::Kind::Prompt(prompt)) => {
                QuickCommandKind::Prompt(PromptCommand::of_api(&prompt)?)
            }
            None => return Err("quick command has no kind".to_owned()),
        };
        Ok(QuickCommand {
            id: QuickCommandId::parse(&value.id)?,
            label: Name::parse(&value.label)?,
            source: value
                .source
                .ok_or_else(|| "quick command has no source".to_owned())
                .and_then(QuickCommandSource::of_api)?,
            mode: QuickCommandMode::of_api(value.mode)?,
            scope_tag: value.scope_tag.as_deref().map(Name::parse).transpose()?,
            kind,
        })
    }
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct LoadedQuickCommands {
    pub commands: Vec<QuickCommand>,
    pub warnings: Vec<String>,
}

impl LoadedQuickCommands {
    #[must_use]
    pub fn to_api(&self) -> api::ListQuickCommandsResponse {
        api::ListQuickCommandsResponse {
            commands: self.commands.iter().map(QuickCommand::to_api).collect(),
            warnings: self.warnings.clone(),
        }
    }

    pub fn of_api(value: api::ListQuickCommandsResponse) -> Result<Self, String> {
        let commands = value.commands.into_iter().map(QuickCommand::of_api);
        Ok(LoadedQuickCommands {
            commands: commands.collect::<Result<_, _>>()?,
            warnings: value.warnings,
        })
    }

    fn warn(&mut self, message: String) {
        if self.warnings.len() < QUICK_COMMAND_WARNINGS_MAX {
            self.warnings.push(message);
        }
    }
}

#[must_use]
pub fn load_for_dir(dir: Option<&Dir>) -> LoadedQuickCommands {
    let global = config_path().map_or_else(LoadedQuickCommands::default, |path| {
        load_global_cached_at(&path)
    });
    let root = dir.and_then(repository_root);
    with_checkout(global, root.as_ref())
}

fn with_checkout(global: LoadedQuickCommands, root: Option<&Dir>) -> LoadedQuickCommands {
    let checkout = |file: CheckoutFile| {
        root.map_or_else(LoadedQuickCommands::default, |root| {
            load_checkout(root, file)
        })
    };
    let repository = checkout(CheckoutFile::Repository);
    let local = checkout(CheckoutFile::Local);
    let mut merged = LoadedQuickCommands::default();
    let mut seen = HashSet::new();
    merged.commands = local
        .commands
        .into_iter()
        .chain(repository.commands)
        .chain(global.commands)
        .filter(|command| seen.insert(command.id.clone()))
        .collect();
    for warning in global
        .warnings
        .into_iter()
        .chain(repository.warnings)
        .chain(local.warnings)
    {
        merged.warn(warning);
    }
    merged
}

fn load_checkout(root: &Dir, file: CheckoutFile) -> LoadedQuickCommands {
    let path = root.as_path().join(file.name());
    let source = |content: &str| {
        QuickCommandSource::Checkout(CheckoutConfig {
            root: root.clone(),
            file,
            digest: ConfigDigest::of(content),
        })
    };
    load_scope(&path, source).0
}

fn load_global_cached_at(path: &Path) -> LoadedQuickCommands {
    let current_stamp = stamp_of(path);
    let mut guard = GLOBAL_CACHE.lock().unwrap_or_else(PoisonError::into_inner);
    if let Some(cached) = guard.as_ref()
        && cached.path == path
        && cached.stamp == current_stamp
    {
        return cached.loaded.clone();
    }
    let (loaded, stamp) = load_scope(path, |_| QuickCommandSource::Global);
    *guard = Some(CachedGlobal {
        path: path.to_path_buf(),
        stamp,
        loaded: loaded.clone(),
    });
    loaded
}

fn load_scope(
    path: &Path,
    source: impl FnOnce(&str) -> QuickCommandSource,
) -> (LoadedQuickCommands, Option<ConfigStamp>) {
    match read_config_file_with_stamp(path, OwnerPolicy::CurrentUserOrRoot) {
        Ok(Some(read)) => (
            parse_quick_commands(&read.content, &source(&read.content), path),
            Some(read.stamp),
        ),
        Ok(None) => (LoadedQuickCommands::default(), None),
        Err(failed) => {
            let mut loaded = LoadedQuickCommands::default();
            loaded.warn(failed.error.format_with_path(path));
            (loaded, failed.stamp)
        }
    }
}

fn repository_root(dir: &Dir) -> Option<Dir> {
    let top = git::says(dir, "rev-parse", &["--show-toplevel"], &[] as &[&str]).ok()?;
    Dir::parse(&top).ok()
}

fn parse_quick_commands(
    content: &str,
    source: &QuickCommandSource,
    path: &Path,
) -> LoadedQuickCommands {
    let mut loaded = LoadedQuickCommands::default();
    let path = path.display();
    let table: Map<String, Value> = match toml::from_str(content) {
        Ok(table) => table,
        Err(error) => {
            let read = error.span().map_or(0, |span| span.start);
            let lines = content.bytes().take(read).filter(|byte| *byte == b'\n');
            let line = lines.count() + 1;
            loaded.warn(format!("{path}:{line}: {}", error.message()));
            return loaded;
        }
    };
    let Some(entries) = table.get("quick_commands") else {
        return loaded;
    };
    let Some(entries) = entries.as_array() else {
        loaded.warn(format!(
            "{path}: [[quick_commands]] must be an array of tables"
        ));
        return loaded;
    };
    if entries.len() > QUICK_COMMANDS_RAW_ENTRIES_MAX {
        loaded.warn(format!(
            "{path}: quick_commands exceeds {QUICK_COMMANDS_RAW_ENTRIES_MAX} raw entries"
        ));
    }
    let mut seen = HashSet::new();
    for (index, entry) in entries
        .iter()
        .take(QUICK_COMMANDS_RAW_ENTRIES_MAX)
        .enumerate()
    {
        if loaded.commands.len() >= QUICK_COMMANDS_SCOPE_MAX {
            loaded.warn(format!(
                "{path}: more than {QUICK_COMMANDS_SCOPE_MAX} quick_commands entries; ignoring extras"
            ));
            break;
        }
        match parse_entry(entry, source) {
            Ok(command) if seen.insert(command.id.clone()) => loaded.commands.push(command),
            Ok(command) => loaded.warn(format!(
                "{path}: duplicate quick command id {:?}; keeping first definition",
                command.id.as_str()
            )),
            Err(why) => loaded.warn(format!("{path}: quick_commands[{}]: {why}", index + 1)),
        }
    }
    loaded
}

fn parse_entry(value: &Value, source: &QuickCommandSource) -> Result<QuickCommand, String> {
    let table = value
        .as_table()
        .ok_or_else(|| "entry must be a table".to_owned())?;
    let known = |key: &&String| {
        [&COMMON_KEYS[..], &SHELL_KEYS, &PROMPT_KEYS]
            .iter()
            .any(|keys| keys.contains(&key.as_str()))
    };
    if let Some(unknown) = table.keys().find(|key| !known(key)) {
        return Err(format!("unknown field {unknown:?}"));
    }
    let named = |field: &str| {
        optional_text(table, field)?
            .map(|text| Name::parse(text).map_err(|why| format!("`{field}`: {why}")))
            .transpose()
    };
    let (id, label) = match (optional_text(table, "id")?, named("label")?) {
        (Some(id), Some(label)) => (QuickCommandId::parse(id)?, label),
        (Some(id), None) => (QuickCommandId::parse(id)?, Name::parse(id)?),
        (None, Some(label)) => (QuickCommandId::of_label(&label)?, label),
        (None, None) => return Err("must set `id` or `label`".to_owned()),
    };
    let mode =
        optional_text(table, "mode")?.map_or(Ok(QuickCommandMode::TAB), QuickCommandMode::parse)?;
    let scope_tag = match (named("scope_tag")?, named("scope")?) {
        (Some(_), Some(_)) => return Err("cannot set both `scope` and `scope_tag`".to_owned()),
        (tag, None) | (None, tag) => tag,
    };
    let kind = parse_kind(table)?;
    if let QuickCommandKind::Prompt(prompt) = &kind
        && mode != QuickCommandMode::Insert
    {
        prompt.opens_everywhere()?;
    }
    Ok(QuickCommand {
        id,
        label,
        source: source.clone(),
        mode,
        scope_tag,
        kind,
    })
}

fn parse_kind(table: &Map<String, Value>) -> Result<QuickCommandKind, String> {
    let sets = |keys: &[&str]| keys.iter().any(|key| table.contains_key(*key));
    let named = optional_text(table, "kind")?;
    match (named, sets(&SHELL_KEYS), sets(&PROMPT_KEYS)) {
        (Some("shell"), _, false) | (None, true, false) => {
            parse_shell(table).map(QuickCommandKind::Shell)
        }
        (Some("prompt"), false, _) | (None, false, true) => {
            parse_prompt(table).map(QuickCommandKind::Prompt)
        }
        (Some("shell"), _, true) => {
            Err("shell quick command cannot set `prompt` or `harness`".to_owned())
        }
        (Some("prompt"), true, _) => {
            Err("prompt quick command cannot set `argv`, `shell`, or `command`".to_owned())
        }
        (Some(other), _, _) => Err(format!(
            "unknown kind {other:?} (expected \"shell\" or \"prompt\")"
        )),
        (None, true, true) => {
            Err("entry mixes shell (`argv`/`shell`/`command`) and prompt fields".to_owned())
        }
        (None, false, false) => {
            Err("must specify shell (`argv`/`shell`/`command`) or `prompt`".to_owned())
        }
    }
}

fn parse_shell(table: &Map<String, Value>) -> Result<ShellCommand, String> {
    let set: Vec<(&str, &Value)> = SHELL_KEYS
        .iter()
        .filter_map(|key| Some((*key, table.get(*key)?)))
        .collect();
    let (field, parsed) = match set.as_slice() {
        [(field @ ("argv" | "command"), Value::Array(words))] => (field, parse_argv(words)),
        [(field @ ("shell" | "command"), Value::String(script))] => {
            (field, ShellScript::parse(script).map(ShellCommand::Script))
        }
        [("argv", _)] => return Err("`argv` must be an array of strings".to_owned()),
        [("shell", _)] => return Err("`shell` must be a string".to_owned()),
        [_] => return Err("`command` must be a string or array of strings".to_owned()),
        [] => {
            return Err("shell quick command must set `argv`, `shell`, or `command`".to_owned());
        }
        _ => {
            return Err(
                "shell quick command must set only one of `argv`, `shell`, or `command`".to_owned(),
            );
        }
    };
    parsed.map_err(|why| format!("`{field}`: {why}"))
}

fn parse_argv(words: &[Value]) -> Result<ShellCommand, String> {
    let words = words
        .iter()
        .map(|word| word.as_str().map(str::to_owned))
        .collect::<Option<Vec<String>>>()
        .ok_or_else(|| "it holds something other than strings".to_owned())?;
    Argv::parse(words).map(ShellCommand::Argv)
}

fn parse_prompt(table: &Map<String, Value>) -> Result<PromptCommand, String> {
    let prompt = optional_text(table, "prompt")?
        .ok_or_else(|| "prompt quick command must set `prompt`".to_owned())?;
    Ok(PromptCommand {
        prompt: PromptText::parse(prompt)?,
        harness: optional_text(table, "harness")?
            .map(parse_harness)
            .transpose()?,
    })
}

fn parse_harness(raw: &str) -> Result<Harness, String> {
    match raw.to_ascii_lowercase().as_str() {
        "claude" | "claude-code" => Ok(Harness::ClaudeCode),
        "codex" => Ok(Harness::Codex),
        "pi" => Ok(Harness::Pi),
        "agy" | "antigravity" => Ok(Harness::Antigravity),
        other => Err(format!(
            "unknown harness {other:?} (expected claude, codex, pi, or agy)"
        )),
    }
}

fn optional_text<'t>(
    table: &'t Map<String, Value>,
    field: &str,
) -> Result<Option<&'t str>, String> {
    let Some(value) = table.get(field) else {
        return Ok(None);
    };
    let text = value
        .as_str()
        .ok_or_else(|| format!("`{field}` must be a string"))?
        .trim();
    if text.is_empty() {
        return Err(format!("`{field}` must not be empty"));
    }
    Ok(Some(text))
}

#[cfg(test)]
mod tests {
    use std::fmt::Write as _;
    use std::fs;
    use std::os::unix::fs::PermissionsExt as _;

    use lune_domain::projects::{LINE_BYTES_MAX, NAME_CHARS_MAX};

    use super::*;

    fn write_private(path: &Path, content: &str) {
        fs::write(path, content).expect("write file");
        fs::set_permissions(path, fs::Permissions::from_mode(0o600)).expect("chmod 0600");
    }

    fn global(content: &str) -> LoadedQuickCommands {
        parse_quick_commands(
            content,
            &QuickCommandSource::Global,
            Path::new("/config.toml"),
        )
    }

    fn one(entry: &str) -> Result<QuickCommand, String> {
        let mut loaded = global(&format!("[[quick_commands]]\n{entry}\n"));
        assert_eq!(loaded.commands.len() + loaded.warnings.len(), 1);
        loaded
            .commands
            .pop()
            .ok_or_else(|| loaded.warnings.remove(0))
    }

    fn argv(words: &[&str]) -> QuickCommandKind {
        let words = words.iter().map(|word| (*word).to_owned()).collect();
        QuickCommandKind::Shell(ShellCommand::Argv(Argv::parse(words).unwrap()))
    }

    fn script(text: &str) -> QuickCommandKind {
        QuickCommandKind::Shell(ShellCommand::Script(ShellScript::parse(text).unwrap()))
    }

    fn repository(folder: &tempfile::TempDir) -> Dir {
        Dir::parse(folder.path().join("repo").to_str().unwrap()).unwrap()
    }

    #[test]
    fn parses_shell_and_prompt_entries_with_modes_and_tags() {
        let loaded = global(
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
label = "Code Review"
prompt = "Review the current diff for bugs"
harness = "codex"
mode = "insert"
scope_tag = "ai"
"#,
        );
        assert_eq!(loaded.warnings, Vec::<String>::new());
        let expected = [
            QuickCommand {
                id: QuickCommandId::parse("test").unwrap(),
                label: Name::parse("Run Tests").unwrap(),
                source: QuickCommandSource::Global,
                mode: QuickCommandMode::SPLIT_RIGHT,
                scope_tag: Some(Name::parse("rust").unwrap()),
                kind: argv(&["cargo", "test", "--workspace"]),
            },
            QuickCommand {
                id: QuickCommandId::parse("dev").unwrap(),
                label: Name::parse("dev").unwrap(),
                source: QuickCommandSource::Global,
                mode: QuickCommandMode::TAB,
                scope_tag: None,
                kind: script("npm run dev"),
            },
            QuickCommand {
                id: QuickCommandId::parse("code-review").unwrap(),
                label: Name::parse("Code Review").unwrap(),
                source: QuickCommandSource::Global,
                mode: QuickCommandMode::Insert,
                scope_tag: Some(Name::parse("ai").unwrap()),
                kind: QuickCommandKind::Prompt(PromptCommand {
                    prompt: PromptText::parse("Review the current diff for bugs").unwrap(),
                    harness: Some(Harness::Codex),
                }),
            },
        ];
        assert_eq!(loaded.commands, expected);
        assert_eq!(loaded.commands[0].insert_text(), "cargo test --workspace");
    }

    #[test]
    fn a_label_no_terminal_can_be_named_is_refused_where_it_is_written() {
        let longest = "x".repeat(NAME_CHARS_MAX);
        let entry = |label: &str| format!("id = \"a\"\nlabel = \"{label}\"\nshell = \"ls\"");
        assert_eq!(one(&entry(&longest)).unwrap().label.as_str(), longest);
        for label in [format!("{longest}x"), r"two\nlines".to_owned()] {
            let why = one(&entry(&label)).unwrap_err();
            assert!(why.contains("`label`: the name"), "{why}");
        }
    }

    #[test]
    fn a_command_too_long_to_open_is_refused_where_it_is_written() {
        let long = "x".repeat(LINE_BYTES_MAX);
        for entry in [
            format!("argv = [\"echo\", \"{long}\"]"),
            format!("shell = \"echo {long}\""),
            format!("prompt = \"{long}\""),
            format!("prompt = \"{long}\"\nharness = \"pi\"\nmode = \"split_down\""),
        ] {
            let why = one(&format!("id = \"a\"\n{entry}")).unwrap_err();
            assert!(why.contains("a command line is longer than"), "{why}");
        }
    }

    #[test]
    fn a_prompt_too_long_to_open_can_still_be_inserted() {
        let long = "x".repeat(LINE_BYTES_MAX);
        let inserted = one(&format!(
            "id = \"a\"\nprompt = \"{long}\"\nmode = \"insert\""
        ));
        let inserted = inserted.unwrap();
        assert_eq!(inserted.insert_text(), long);
        let QuickCommandKind::Prompt(prompt) = &inserted.kind else {
            panic!("a prompt is a prompt");
        };
        let why = prompt.opens_in(Harness::Pi).unwrap_err();
        assert!(why.starts_with("`prompt` cannot start pi"), "{why}");
    }

    #[test]
    fn each_malformed_entry_says_what_is_wrong_with_it() {
        for (entry, says) in [
            ("shell = \"ls\"", "must set `id` or `label`"),
            ("id = \"a b\"\nshell = \"ls\"", "may contain only ASCII"),
            ("id = \"a\"", "must specify shell"),
            ("id = \"a\"\nshell = \"ls\"\nprompt = \"x\"", "entry mixes"),
            ("id = \"a\"\nharness = \"pi\"", "must set `prompt`"),
            (
                "id = \"a\"\nshell = \"ls\"\nargv = [\"ls\"]",
                "only one of `argv`",
            ),
            ("id = \"a\"\nargv = []", "`argv`: an argv names no program"),
            ("id = \"a\"\nargv = \"ls\"", "`argv` must be an array"),
            ("id = \"a\"\nargv = [1]", "other than strings"),
            ("id = \"a\"\nshell = [\"ls\"]", "`shell` must be a string"),
            ("id = \"a\"\ncommand = 1", "a string or array of strings"),
            (
                "id = \"a\"\nkind = \"prompt\"\nshell = \"ls\"",
                "prompt quick command cannot set",
            ),
            (
                "id = \"a\"\nkind = \"shell\"\nshell = \"ls\"\nharness = \"pi\"",
                "shell quick command cannot set",
            ),
            ("id = \"a\"\nkind = \"x\"\nshell = \"ls\"", "unknown kind"),
            ("id = \"a\"\nmode = \"x\"\nshell = \"ls\"", "unknown mode"),
            (
                "id = \"a\"\nprompt = \"x\"\nharness = \"y\"",
                "unknown harness",
            ),
            ("id = \"a\"\nshel = \"ls\"", "unknown field \"shel\""),
            (
                "id = \"a\"\nshell = \"ls\"\nscope = \"b\"\nscope_tag = \"c\"",
                "both `scope` and `scope_tag`",
            ),
            ("id = \"a\"\nshell = \"\\u001b[2J\"", "a control character"),
            ("id = \"a\"\nprompt = \"\\u001b[2J\"", "a control character"),
        ] {
            let why = one(entry).unwrap_err();
            assert!(why.contains(says), "{entry}: {why}");
        }
    }

    #[test]
    fn a_file_that_does_not_parse_names_its_line_and_echoes_none_of_it() {
        let loaded = global("ok = 1\n\nbroken = \"\u{1b}[2J\"\n");
        assert_eq!(loaded.commands, Vec::<QuickCommand>::new());
        let [warning] = loaded.warnings.as_slice() else {
            panic!("one warning, not {:?}", loaded.warnings);
        };
        assert!(warning.starts_with("/config.toml:3: "), "{warning}");
        assert!(!warning.contains('\u{1b}'), "{warning}");
    }

    #[test]
    fn merges_global_repo_and_local_in_deterministic_precedence_order() {
        let folder = tempfile::tempdir().expect("tempdir");
        let root = repository(&folder);
        fs::create_dir(root.as_path()).expect("mkdir repo");
        let repository = "[[quick_commands]]\nid = \"build\"\ncommand = \"repo build\"\n\
                          [[quick_commands]]\nid = \"test\"\ncommand = \"repo test\"\n";
        let local = "[[quick_commands]]\nid = \"test\"\ncommand = \"local test\"\n";
        write_private(&root.as_path().join("lune.toml"), repository);
        write_private(&root.as_path().join(".lune.local.toml"), local);
        let global = global(
            "[[quick_commands]]\nid = \"build\"\ncommand = \"global build\"\n\
             [[quick_commands]]\nid = \"lint\"\ncommand = \"global lint\"\n",
        );

        let loaded = with_checkout(global, Some(&root));

        assert_eq!(loaded.warnings, Vec::<String>::new());
        let from = |file: CheckoutFile, content: &str| {
            QuickCommandSource::Checkout(CheckoutConfig {
                root: root.clone(),
                file,
                digest: ConfigDigest::of(content),
            })
        };
        let summary: Vec<_> = loaded
            .commands
            .iter()
            .map(|command| {
                (
                    command.id.as_str(),
                    command.source.clone(),
                    command.insert_text(),
                )
            })
            .collect();
        assert_eq!(
            summary,
            [
                (
                    "test",
                    from(CheckoutFile::Local, local),
                    "local test".to_owned()
                ),
                (
                    "build",
                    from(CheckoutFile::Repository, repository),
                    "repo build".to_owned()
                ),
                ("lint", QuickCommandSource::Global, "global lint".to_owned()),
            ]
        );
    }

    #[test]
    fn enforces_fifty_entry_cap_per_scope_with_non_fatal_warning() {
        let mut content = String::new();
        for index in 0..55 {
            let _ = writeln!(
                content,
                "[[quick_commands]]\nid = \"cmd-{index}\"\ncommand = \"echo {index}\""
            );
        }
        let loaded = global(&content);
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
    fn rejects_group_writable_repo_config_with_non_fatal_warning() {
        let folder = tempfile::tempdir().expect("tempdir");
        let root = repository(&folder);
        fs::create_dir(root.as_path()).expect("mkdir repo");
        let path = root.as_path().join("lune.toml");
        write_private(
            &path,
            "[[quick_commands]]\nid = \"a\"\ncommand = \"echo 1\"\n",
        );
        fs::set_permissions(&path, fs::Permissions::from_mode(0o664)).expect("chmod 0664");

        let loaded = with_checkout(LoadedQuickCommands::default(), Some(&root));
        assert_eq!(loaded.commands, Vec::<QuickCommand>::new());
        assert_eq!(
            loaded.warnings,
            [format!("{} is writable by group or others", path.display())]
        );
    }

    #[test]
    fn round_trips_quick_commands_through_proto_api() {
        let mut loaded = global(
            "[[quick_commands]]\nid = \"test\"\nlabel = \"Run Tests\"\nmode = \"split_down\"\n\
             scope = \"ci\"\nargv = [\"cargo\", \"test\"]\n\
             [[quick_commands]]\nid = \"dev\"\nshell = \"npm run dev\"\nmode = \"insert\"\n\
             [[quick_commands]]\nid = \"ask\"\nprompt = \"Explain\"\nharness = \"claude\"\n",
        );
        assert_eq!(loaded.commands.len(), 3);
        for (command, file) in loaded
            .commands
            .iter_mut()
            .zip([CheckoutFile::Repository, CheckoutFile::Local])
        {
            command.source = QuickCommandSource::Checkout(CheckoutConfig {
                root: Dir::parse("/tmp/repo").unwrap(),
                file,
                digest: ConfigDigest::of("lune"),
            });
        }
        loaded.warnings.push("one warning".to_owned());
        let decoded = LoadedQuickCommands::of_api(loaded.to_api()).expect("decode");
        assert_eq!(decoded, loaded);
    }

    #[test]
    fn a_command_from_the_wire_is_held_to_the_same_rules() {
        let sound = global("[[quick_commands]]\nid = \"a\"\nshell = \"ls\"\n").to_api();
        assert!(LoadedQuickCommands::of_api(sound.clone()).is_ok());
        let checkout = |sha256: Vec<u8>| {
            Some(api::quick_command::Source::Checkout(
                api::QuickCommandCheckout {
                    root: "/repo".to_owned(),
                    file: api::QuickCommandFile::Repository.into(),
                    sha256,
                },
            ))
        };
        let broken: [fn(&mut api::QuickCommand); 5] = [
            |command| command.id = "\u{1b}[2J".to_owned(),
            |command| command.label = String::new(),
            |command| command.mode = 0,
            |command| command.source = None,
            |command| command.kind = None,
        ];
        for breaks in broken {
            let mut listed = sound.clone();
            breaks(&mut listed.commands[0]);
            assert!(
                LoadedQuickCommands::of_api(listed.clone()).is_err(),
                "{listed:?}"
            );
        }
        let mut listed = sound;
        listed.commands[0].source = checkout(vec![0; 32]);
        assert!(LoadedQuickCommands::of_api(listed.clone()).is_ok());
        listed.commands[0].source = checkout(vec![0; 31]);
        assert!(LoadedQuickCommands::of_api(listed).is_err());
    }

    #[test]
    fn global_config_reloads_when_config_stamp_changes() {
        let dir = tempfile::tempdir().expect("tempdir");
        let path = dir.path().join("config.toml");
        let ids = |loaded: &LoadedQuickCommands| {
            let ids = loaded.commands.iter().map(|it| it.id.as_str().to_owned());
            ids.collect::<Vec<_>>()
        };
        write_private(&path, "[[quick_commands]]\nid = \"first\"\nshell = \"a\"\n");
        assert_eq!(ids(&load_global_cached_at(&path)), ["first"]);
        write_private(
            &path,
            "[[quick_commands]]\nid = \"second\"\nshell = \"echo updated\"\n",
        );
        assert_eq!(ids(&load_global_cached_at(&path)), ["second"]);
    }
}

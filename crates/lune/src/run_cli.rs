use std::env;
use std::fmt::Display;
use std::io::{self, BufRead as _, IsTerminal as _, Write as _};
use std::path::{Path, PathBuf};
use std::process::ExitCode;

use clap::{Args as ClapArgs, ValueEnum};
use lune_domain::agent::Harness;
use lune_domain::mux::TerminalKey;
use lune_domain::projects::{Dir, Opens, WorktreeId};
use lune_domain::rows::Project;
use lune_protocol::program_resume::escape_for_display;
use luned::api::{ListQuickCommandsRequest, OpenTerminalRequest, SendInputRequest};
use luned::quick_commands::{
    CheckoutConfig, LoadedQuickCommands, QuickCommand, QuickCommandKind, QuickCommandMode,
    QuickCommandPlace, QuickCommandTrustStore,
};
use luned::{Destination, Shared};

use crate::agents;
use crate::daemon;
use crate::handoff::Named;
use crate::start::StartHarness;
use crate::state;
use crate::term_cli;

#[derive(Clone, Copy, Debug, PartialEq, Eq, ValueEnum)]
pub enum RunModeArg {
    Tab,
    SplitRight,
    SplitDown,
    Insert,
}

impl From<RunModeArg> for QuickCommandMode {
    fn from(value: RunModeArg) -> Self {
        match value {
            RunModeArg::Tab => QuickCommandMode::TAB,
            RunModeArg::SplitRight => QuickCommandMode::SPLIT_RIGHT,
            RunModeArg::SplitDown => QuickCommandMode::SPLIT_DOWN,
            RunModeArg::Insert => QuickCommandMode::Insert,
        }
    }
}

#[expect(
    clippy::struct_excessive_bools,
    reason = "clap flag struct maps directly to CLI boolean flags"
)]
#[derive(ClapArgs, Debug)]
pub struct RunArgs {
    #[arg(
        value_name = "ID",
        required_unless_present = "list",
        conflicts_with = "list",
        help = "Saved quick command id to run"
    )]
    pub id: Option<String>,
    #[arg(
        long,
        help = "List merged global, repository, and local quick commands"
    )]
    pub list: bool,
    #[arg(
        long,
        value_enum,
        value_name = "MODE",
        conflicts_with_all = ["tab", "split_right", "split_down", "insert"],
        help = "Override execution mode (`tab`, `split-right`, `split-down`, or `insert`)"
    )]
    pub mode: Option<RunModeArg>,
    #[arg(
        long,
        conflicts_with_all = ["split_right", "split_down", "insert"],
        help = "Run in a new terminal tab"
    )]
    pub tab: bool,
    #[arg(
        long,
        conflicts_with_all = ["tab", "split_down", "insert"],
        help = "Run in a split to the right of the target terminal"
    )]
    pub split_right: bool,
    #[arg(
        long,
        conflicts_with_all = ["tab", "split_right", "insert"],
        help = "Run in a split below the target terminal"
    )]
    pub split_down: bool,
    #[arg(
        long,
        conflicts_with_all = ["tab", "split_right", "split_down"],
        help = "Insert command text into the focused or `--to` terminal without pressing Enter"
    )]
    pub insert: bool,
    #[arg(
        long,
        value_enum,
        help = "Override the agent harness for a prompt quick command"
    )]
    pub harness: Option<StartHarness>,
    #[arg(
        long,
        value_name = "TERMINAL",
        help = "Target terminal as `<id>` or `<id>@<made_at>` for split or insert (defaults to `$LUNE_MUX_TERMINAL`)"
    )]
    pub to: Option<Named>,
    #[arg(
        long,
        value_name = "DIR",
        help = "Folder whose quick commands to use (defaults to the worktree of `--to`, else the current directory)"
    )]
    pub dir: Option<PathBuf>,
    #[arg(
        long,
        value_name = "MACHINE",
        help = "Resolve and run quick commands on this remote machine of the hosts file"
    )]
    pub on: Option<Destination>,
    #[arg(
        short = 'y',
        long,
        help = "Trust a new or changed lune.toml or .lune.local.toml without prompting"
    )]
    pub yes: bool,
}

impl RunArgs {
    #[must_use]
    pub fn mode_override(&self) -> Option<QuickCommandMode> {
        if let Some(mode) = self.mode {
            return Some(mode.into());
        }
        if self.tab {
            return Some(QuickCommandMode::TAB);
        }
        if self.split_right {
            return Some(QuickCommandMode::SPLIT_RIGHT);
        }
        if self.split_down {
            return Some(QuickCommandMode::SPLIT_DOWN);
        }
        if self.insert {
            return Some(QuickCommandMode::Insert);
        }
        None
    }
}

pub fn run(args: &RunArgs, folder: &Path) -> ExitCode {
    let tasks = luned::tasks::shared();
    let daemon = match tasks.block_on(daemon::running(folder)) {
        Ok(daemon) => daemon,
        Err(unreached) => {
            eprintln!("lune: {unreached}");
            return unreached.exit_code();
        }
    };
    let result = tasks.block_on(execute(&daemon, args));
    match result {
        Ok(()) => ExitCode::SUCCESS,
        Err(why) => {
            eprintln!("lune: {why}");
            ExitCode::FAILURE
        }
    }
}

async fn execute(daemon: &Shared, args: &RunArgs) -> Result<(), String> {
    let on = args.on.as_ref();
    let request = ListQuickCommandsRequest {
        on: term_cli::on_api(on),
        dir: commands_dir(daemon, args).await?,
    };
    let response = daemon
        .list_quick_commands(luned::ANSWER, request)
        .await
        .map_err(|error| error.said(None))?;
    let loaded = LoadedQuickCommands::of_api(response)?;
    for warning in &loaded.warnings {
        eprintln!("lune: warning: {}", escape_for_display(warning));
    }
    let Some(id) = args.id.as_deref() else {
        let mut stdout = io::stdout().lock();
        for line in format_list_rows(&loaded.commands) {
            writeln!(stdout, "{line}")
                .map_err(|error| format!("writing output failed: {error}"))?;
        }
        return Ok(());
    };
    let command = loaded
        .commands
        .iter()
        .find(|entry| entry.id.as_str() == id)
        .ok_or_else(|| format!("unknown quick command {id:?}; run `lune run --list`"))?;
    if let Some(config) = command.source.checkout() {
        let store = QuickCommandTrustStore::of_user()?;
        ensure_trusted(command, config, on, args.yes, &store)?;
    }
    match args.mode_override().unwrap_or(command.mode) {
        QuickCommandMode::Insert => run_insert(daemon, command, args.to, on).await,
        QuickCommandMode::Open(place) => run_open(daemon, command, place, args).await,
    }
}

async fn commands_dir(daemon: &Shared, args: &RunArgs) -> Result<Option<String>, String> {
    let on = args.on.as_ref();
    match (args.dir.as_deref(), args.to) {
        (Some(dir), _) if on.is_some() => {
            let dir = dir.to_str().ok_or("remote directory is not valid UTF-8")?;
            Ok(Some(dir.to_owned()))
        }
        (Some(dir), _) => {
            let dir = dir
                .canonicalize()
                .map_err(|error| format!("{}: {error}", dir.display()))?;
            Ok(Some(dir.to_string_lossy().into_owned()))
        }
        (None, Some(to)) => {
            let snapshot = term_cli::snapshot_for(daemon, on).await?;
            let resolved = term_cli::resolve_terminal(&snapshot.projects, to)?;
            Ok(worktree_folder(&snapshot.projects, resolved.worktree)
                .map(|folder| folder.as_str().to_owned()))
        }
        (None, None) if on.is_some() => Ok(None),
        (None, None) => {
            let cwd = env::current_dir().map_err(|error| format!("current directory: {error}"))?;
            Ok(Some(cwd.to_string_lossy().into_owned()))
        }
    }
}

fn worktree_folder(projects: &[Project], id: WorktreeId) -> Option<&Dir> {
    projects
        .iter()
        .flat_map(Project::worktrees)
        .find(|worktree| worktree.id == id)
        .map(|worktree| &worktree.folder)
}

#[must_use]
pub fn trust_question(command: &QuickCommand, config: &CheckoutConfig) -> String {
    let does = match &command.kind {
        QuickCommandKind::Shell(_) => "run",
        QuickCommandKind::Prompt(prompt) => {
            prompt
                .harness
                .map_or("ask an agent", |harness| match harness {
                    Harness::ClaudeCode => "ask claude",
                    Harness::Pi => "ask pi",
                    Harness::Antigravity => "ask agy",
                    Harness::Codex => "ask codex",
                })
        }
    };
    format!(
        "Trust every command in {} (sha256 {}) until it changes, and {does} {:?}?",
        escape_for_display(&config.to_string()),
        config.digest.short(),
        escape_for_display(command.label.as_str()),
    )
}

fn ensure_trusted(
    command: &QuickCommand,
    config: &CheckoutConfig,
    on: Option<&Destination>,
    auto_yes: bool,
    store: &QuickCommandTrustStore,
) -> Result<(), String> {
    if store.trusts(on, config) {
        return Ok(());
    }
    if !auto_yes {
        if !io::stdin().is_terminal() {
            return Err(format!(
                "refusing to run untrusted command {:?} of {}; \
                 run interactively to confirm or pass `--yes`",
                command.id.as_str(),
                escape_for_display(&config.to_string()),
            ));
        }
        for line in command.preview_lines() {
            eprintln!("  {line}");
        }
        eprint!("{} [y/N] ", trust_question(command, config));
        let _ = io::stderr().flush();
        let mut answer = String::new();
        io::stdin()
            .lock()
            .read_line(&mut answer)
            .map_err(|error| format!("reading trust confirmation: {error}"))?;
        if !matches!(answer.trim().to_ascii_lowercase().as_str(), "y" | "yes") {
            return Err(format!(
                "cancelled untrusted quick command {:?}",
                command.id.as_str()
            ));
        }
    }
    store.trust(on, config)
}

pub fn insert_request(
    command: &QuickCommand,
    terminal: TerminalKey,
) -> Result<SendInputRequest, String> {
    Ok(SendInputRequest {
        on: None,
        terminal: Some(terminal.into()),
        pressed: term_cli::build_pressed(Some(&command.insert_text()), &[], false)?,
    })
}

#[must_use]
pub fn open_request(
    command: &QuickCommand,
    opens: &Opens,
    place: QuickCommandPlace,
    worktree: WorktreeId,
    beside: Option<TerminalKey>,
) -> OpenTerminalRequest {
    OpenTerminalRequest {
        on: None,
        worktree: worktree.get(),
        placement: place.placement().into(),
        beside_terminal: match place {
            QuickCommandPlace::Tab => None,
            QuickCommandPlace::SplitRight | QuickCommandPlace::SplitDown => beside.map(Into::into),
        },
        opens: Some(opens.to_api()),
        name: Some(command.label.as_str().to_owned()),
        ask: None,
    }
}

async fn run_insert(
    daemon: &Shared,
    command: &QuickCommand,
    to: Option<Named>,
    on: Option<&Destination>,
) -> Result<(), String> {
    let named = term_cli::default_target(to, on)?;
    let snapshot = term_cli::snapshot_for(daemon, on).await?;
    let resolved = term_cli::resolve_terminal(&snapshot.projects, named)?;
    let mut request = insert_request(command, resolved.key)?;
    request.on = term_cli::on_api(on);
    daemon
        .send_input(luned::ANSWER, request)
        .await
        .map_err(|error| error.said(None))
}

async fn run_open(
    daemon: &Shared,
    command: &QuickCommand,
    place: QuickCommandPlace,
    args: &RunArgs,
) -> Result<(), String> {
    let on = args.on.as_ref();
    let harness = args.harness.map(StartHarness::into_harness);
    let opens = opens(command, harness, || {
        agents::read_kept(&state::Folder::of_user())
    })?;
    let snapshot = term_cli::snapshot_for(daemon, on).await?;
    let target =
        term_cli::resolve_open_target(&snapshot.projects, args.to, args.dir.as_deref(), on)?;
    let (worktree, beside) = match command.source.checkout() {
        None => target,
        Some(config) => {
            let holding = term_cli::resolve_worktree_by_dir(
                &snapshot.projects,
                config.root.as_path(),
                on.is_some(),
            )?;
            in_own_worktree(target, holding, args.to, config)?
        }
    };
    let mut request = open_request(command, &opens, place, worktree, beside);
    request.on = term_cli::on_api(on);
    let response = daemon
        .open_terminal(luned::ANSWER, request)
        .await
        .map_err(|error| error.said(None))?;
    let terminal = response
        .terminal
        .as_ref()
        .ok_or_else(|| "luned returned no terminal key".to_owned())?;
    let key = TerminalKey::of(terminal)?;
    writeln!(io::stdout().lock(), "{}", term_cli::format_key(key))
        .map_err(|error| format!("terminal opened, writing its key failed: {error}"))
}

fn in_own_worktree(
    (worktree, beside): (WorktreeId, Option<TerminalKey>),
    holding: WorktreeId,
    to: Option<Named>,
    config: &impl Display,
) -> Result<(WorktreeId, Option<TerminalKey>), String> {
    if worktree == holding {
        return Ok((worktree, beside));
    }
    match to {
        Some(to) => Err(format!(
            "terminal {} is not in the worktree of {}",
            to.id(),
            escape_for_display(&config.to_string())
        )),
        None => Ok((holding, None)),
    }
}

fn opens(
    command: &QuickCommand,
    harness: Option<Harness>,
    kept: impl FnOnce() -> Result<Harness, String>,
) -> Result<Opens, String> {
    match &command.kind {
        QuickCommandKind::Shell(_) if harness.is_some() => Err(format!(
            "`--harness` is for a prompt, and {:?} runs a shell command",
            command.id.as_str()
        )),
        QuickCommandKind::Shell(shell) => Ok(Opens::Command(shell.argv().clone())),
        QuickCommandKind::Prompt(prompt) => {
            prompt.opens_in(harness.or(prompt.harness).map_or_else(kept, Ok)?)
        }
    }
}

#[must_use]
fn format_list_rows(commands: &[QuickCommand]) -> Vec<String> {
    let entries: Vec<(&str, &str, &str, &str, String)> = commands
        .iter()
        .map(|command| {
            let label = escape_for_display(command.label.as_str());
            let label = match &command.scope_tag {
                Some(tag) => format!("{label} [{}]", escape_for_display(tag.as_str())),
                None => label,
            };
            (
                command.id.as_str(),
                command.source.as_str(),
                command.kind.as_str(),
                command.mode.as_str(),
                label,
            )
        })
        .collect();
    let id_width = entries.iter().map(|(id, ..)| id.len()).max().unwrap_or(0);
    let src_width = entries.iter().map(|(_, s, ..)| s.len()).max().unwrap_or(0);
    let kind_width = entries
        .iter()
        .map(|(_, _, k, ..)| k.len())
        .max()
        .unwrap_or(0);
    let mode_width = entries
        .iter()
        .map(|(_, _, _, m, _)| m.len())
        .max()
        .unwrap_or(0);
    entries
        .into_iter()
        .map(|(id, src, kind, mode, label)| {
            format!(
                "{id:<id_width$}  {src:<src_width$}  {kind:<kind_width$}  {mode:<mode_width$}  {label}"
            )
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use luned::api;
    use luned::quick_commands::{CheckoutFile, ConfigDigest};

    use super::*;

    fn listed(source: api::quick_command::Source, kind: api::quick_command::Kind) -> QuickCommand {
        let command = api::QuickCommand {
            id: "it".to_owned(),
            label: "It\u{202e}".to_owned(),
            mode: api::QuickCommandMode::Tab.into(),
            scope_tag: Some("ci".to_owned()),
            source: Some(source),
            kind: Some(kind),
        };
        let listed = api::ListQuickCommandsResponse {
            commands: vec![command],
            warnings: Vec::new(),
        };
        LoadedQuickCommands::of_api(listed)
            .unwrap()
            .commands
            .remove(0)
    }

    fn global(kind: api::quick_command::Kind) -> QuickCommand {
        listed(api::quick_command::Source::Global(()), kind)
    }

    fn shell(script: &str) -> api::quick_command::Kind {
        api::quick_command::Kind::Shell(api::QuickShellCommand {
            runs: Some(api::quick_shell_command::Runs::Script(script.to_owned())),
        })
    }

    fn prompt(harness: Option<Harness>) -> api::quick_command::Kind {
        api::quick_command::Kind::Prompt(api::QuickPromptCommand {
            prompt: "Review this branch".to_owned(),
            harness: harness.map(|harness| harness.to_api().into()),
        })
    }

    fn config(file: CheckoutFile) -> CheckoutConfig {
        CheckoutConfig {
            root: Dir::parse("/repo").unwrap(),
            file,
            digest: ConfigDigest::of("one"),
        }
    }

    #[test]
    fn a_prompt_opens_in_the_harness_asked_for_then_its_own_then_the_one_kept() {
        let harness = |command: &QuickCommand, asked: Option<Harness>| {
            let Opens::Agent(prompted) = opens(command, asked, || Ok(Harness::Pi)).unwrap() else {
                panic!("a prompt opens an agent");
            };
            prompted.harness()
        };
        let own = global(prompt(Some(Harness::Codex)));
        assert_eq!(
            harness(&own, Some(Harness::ClaudeCode)),
            Harness::ClaudeCode
        );
        assert_eq!(harness(&own, None), Harness::Codex);
        assert_eq!(harness(&global(prompt(None)), None), Harness::Pi);
    }

    #[test]
    fn a_shell_command_opens_as_it_is_and_takes_no_harness() {
        let command = global(shell("npm run dev"));
        let kept = || panic!("a shell command needs no harness");
        let Opens::Command(argv) = opens(&command, None, kept).unwrap() else {
            panic!("a shell command opens a command");
        };
        assert_eq!(argv.words(), ["sh", "-lc", "npm run dev"]);
        let why = opens(&command, Some(Harness::Pi), kept).unwrap_err();
        assert!(why.starts_with("`--harness` is for a prompt"), "{why}");
    }

    fn terminal_key() -> TerminalKey {
        TerminalKey::of(&api::TerminalKey {
            id: 3,
            made_at: Some(prost_types::Timestamp::default()),
        })
        .unwrap()
    }

    #[test]
    fn only_a_split_is_placed_beside_a_terminal() {
        let command = global(shell("npm run dev"));
        let opens = opens(&command, None, || Ok(Harness::Pi)).unwrap();
        let worktree = WorktreeId::of(7).unwrap();
        let beside = terminal_key();
        let request = |place| open_request(&command, &opens, place, worktree, Some(beside));
        assert_eq!(request(QuickCommandPlace::Tab).beside_terminal, None);
        assert_eq!(
            request(QuickCommandPlace::SplitDown).beside_terminal,
            Some(beside.into())
        );
    }

    #[test]
    fn a_checkouts_command_opens_in_the_worktree_that_holds_its_file() {
        let (here, holding) = (WorktreeId::of(1).unwrap(), WorktreeId::of(2).unwrap());
        let beside = terminal_key();
        let config = config(CheckoutFile::Repository);
        assert_eq!(
            in_own_worktree((holding, Some(beside)), holding, None, &config),
            Ok((holding, Some(beside)))
        );
        assert_eq!(
            in_own_worktree((here, Some(beside)), holding, None, &config),
            Ok((holding, None))
        );
        let named = Some(Named::Key(beside));
        let why = in_own_worktree((here, Some(beside)), holding, named, &config).unwrap_err();
        assert_eq!(why, "terminal 3 is not in the worktree of /repo/lune.toml");
    }

    #[test]
    fn both_files_of_a_checkout_are_trusted_only_once_someone_says_so() {
        let folder = tempfile::tempdir().unwrap();
        let store = QuickCommandTrustStore::at(folder.path().join("trust.json"));
        for file in [CheckoutFile::Repository, CheckoutFile::Local] {
            let config = config(file);
            let command = global(shell("echo hi"));
            assert!(!store.trusts(None, &config));
            ensure_trusted(&command, &config, None, true, &store).unwrap();
            assert!(store.trusts(None, &config));
            ensure_trusted(&command, &config, None, false, &store).unwrap();
        }
    }

    #[test]
    fn the_trust_question_names_the_file_and_what_runs_and_hides_nothing() {
        let config = config(CheckoutFile::Local);
        let question = trust_question(&global(prompt(Some(Harness::Codex))), &config);
        assert_eq!(
            question,
            format!(
                "Trust every command in /repo/.lune.local.toml (sha256 {}) until it changes, and \
                 ask codex {:?}?",
                config.digest.short(),
                "It\\u{202e}"
            )
        );
        assert_eq!(config.digest.short().len(), 12);
    }

    #[test]
    fn the_list_lines_its_columns_up_and_shows_hidden_characters() {
        let commands = [global(shell("ls")), global(prompt(None))];
        assert_eq!(
            format_list_rows(&commands),
            [
                "it  global  shell   tab  It\\u{202e} [ci]",
                "it  global  prompt  tab  It\\u{202e} [ci]",
            ]
        );
    }
}

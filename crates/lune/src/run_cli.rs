use std::env;
use std::io::{self, BufRead as _, IsTerminal as _, Write as _};
use std::path::{Path, PathBuf};
use std::process::ExitCode;

use clap::{Args as ClapArgs, ValueEnum};
use lune_domain::agent::Harness;
use lune_domain::mux::TerminalKey;
use lune_domain::projects::{Opens, Prompted};
use lune_protocol::program_resume::escape_for_display;
use luned::api::open_terminal_request::Placement;
use luned::api::{ListQuickCommandsRequest, OpenTerminalRequest, SendInputRequest};
use luned::quick_commands::{
    LoadedQuickCommands, QuickCommand, QuickCommandKind, QuickCommandMode, QuickCommandSource,
    QuickCommandTrustStore,
};
use luned::{Destination, Shared};

use crate::daemon;
use crate::handoff::Named;
use crate::start::StartHarness;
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
            RunModeArg::Tab => QuickCommandMode::Tab,
            RunModeArg::SplitRight => QuickCommandMode::SplitRight,
            RunModeArg::SplitDown => QuickCommandMode::SplitDown,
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
        help = "Directory inside the target worktree (defaults to the current directory)"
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
        help = "Trust an untrusted or modified repository lune.toml without prompting"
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
            return Some(QuickCommandMode::Tab);
        }
        if self.split_right {
            return Some(QuickCommandMode::SplitRight);
        }
        if self.split_down {
            return Some(QuickCommandMode::SplitDown);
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
    let dir = resolve_query_dir(args.dir.as_deref(), args.on.as_ref())?;
    let request = ListQuickCommandsRequest {
        on: term_cli::on_api(args.on.as_ref()),
        dir,
    };
    let response = daemon
        .list_quick_commands(luned::ANSWER, request)
        .await
        .map_err(|error| error.said(None))?;
    let loaded = LoadedQuickCommands::of_api(response)?;
    for warning in &loaded.warnings {
        eprintln!("lune: warning: {warning}");
    }
    if args.list {
        let mut stdout = io::stdout().lock();
        for line in format_list_rows(&loaded.commands) {
            writeln!(stdout, "{line}")
                .map_err(|error| format!("writing output failed: {error}"))?;
        }
        return Ok(());
    }
    let id = args
        .id
        .as_deref()
        .ok_or_else(|| "pass a quick command id or `--list`".to_owned())?;
    let command = loaded
        .commands
        .iter()
        .find(|entry| entry.id == id)
        .ok_or_else(|| format!("unknown quick command {id:?}; run `lune run --list`"))?;
    ensure_trusted(
        command,
        &loaded,
        args.on.as_ref(),
        args.yes,
        &mut QuickCommandTrustStore::load(),
    )?;
    let mode = args.mode_override().unwrap_or(command.mode);
    match mode {
        QuickCommandMode::Insert => run_insert(daemon, command, args.to, args.on.as_ref()).await,
        QuickCommandMode::Tab | QuickCommandMode::SplitRight | QuickCommandMode::SplitDown => {
            run_open(daemon, command, mode, args).await
        }
    }
}

fn resolve_query_dir(
    dir: Option<&Path>,
    on: Option<&Destination>,
) -> Result<Option<String>, String> {
    if let Some(dir) = dir {
        if on.is_some() {
            let text = dir
                .to_str()
                .ok_or_else(|| "remote directory is not valid UTF-8".to_owned())?;
            return Ok(Some(text.to_owned()));
        }
        let canonical = dir
            .canonicalize()
            .map_err(|error| format!("{}: {error}", dir.display()))?;
        return Ok(Some(canonical.to_string_lossy().into_owned()));
    }
    if on.is_some() {
        return Ok(None);
    }
    let cwd = env::current_dir().map_err(|error| format!("current directory: {error}"))?;
    Ok(Some(cwd.to_string_lossy().into_owned()))
}

#[must_use]
pub fn host_key_for(on: Option<&Destination>) -> &str {
    on.map_or("local", Destination::as_str)
}

fn ensure_trusted(
    command: &QuickCommand,
    loaded: &LoadedQuickCommands,
    on: Option<&Destination>,
    auto_yes: bool,
    store: &mut QuickCommandTrustStore,
) -> Result<(), String> {
    if command.source != QuickCommandSource::Repository {
        return Ok(());
    }
    let repo_root = loaded
        .repo_root
        .as_deref()
        .ok_or_else(|| "repository quick command has no repo_root metadata".to_owned())?;
    let sha256 = loaded
        .repo_config_sha256
        .as_deref()
        .ok_or_else(|| "repository quick command has no lune.toml digest".to_owned())?;
    let host_key = host_key_for(on);
    if store.is_trusted(host_key, repo_root, sha256) {
        return Ok(());
    }
    if !auto_yes {
        if !io::stdin().is_terminal() {
            return Err(format!(
                "refusing to run untrusted repository command {:?} from {repo_root}/lune.toml; \
                 run interactively to confirm or pass `--yes`",
                command.id
            ));
        }
        let short_hash = &sha256[..sha256.len().min(12)];
        let preview = escape_for_display(&command.insert_text());
        eprint!(
            "Trust {repo_root}/lune.toml (sha256 {short_hash}) and run {:?} ({preview})? [y/N] ",
            command.id
        );
        let _ = io::stderr().flush();
        let mut answer = String::new();
        io::stdin()
            .lock()
            .read_line(&mut answer)
            .map_err(|error| format!("reading trust confirmation: {error}"))?;
        let confirmed = matches!(answer.trim().to_ascii_lowercase().as_str(), "y" | "yes");
        if !confirmed {
            return Err(format!(
                "cancelled untrusted quick command {:?}",
                command.id
            ));
        }
    }
    store.trust(host_key, repo_root, sha256)
}

async fn run_insert(
    daemon: &Shared,
    command: &QuickCommand,
    to: Option<Named>,
    on: Option<&Destination>,
) -> Result<(), String> {
    let named = term_cli::default_target(to, on)?;
    let text = command.insert_text();
    let pressed = term_cli::build_pressed(Some(&text), &[], false)?;
    let snapshot = term_cli::snapshot_for(daemon, on).await?;
    let resolved = term_cli::resolve_terminal(&snapshot.projects, named)?;
    let request = SendInputRequest {
        on: term_cli::on_api(on),
        terminal: Some(resolved.key.into()),
        pressed,
    };
    daemon
        .send_input(luned::ANSWER, request)
        .await
        .map_err(|error| error.said(None))?;
    Ok(())
}

async fn run_open(
    daemon: &Shared,
    command: &QuickCommand,
    mode: QuickCommandMode,
    args: &RunArgs,
) -> Result<(), String> {
    let placement = match mode {
        QuickCommandMode::Tab => Placement::Tab,
        QuickCommandMode::SplitRight => Placement::SplitRight,
        QuickCommandMode::SplitDown => Placement::SplitDown,
        QuickCommandMode::Insert => unreachable!("insert handled separately"),
    };
    let snapshot = term_cli::snapshot_for(daemon, args.on.as_ref()).await?;
    let (worktree, beside_terminal) = term_cli::resolve_open_target(
        &snapshot.projects,
        args.to,
        args.dir.as_deref(),
        args.on.as_ref(),
    )?;
    let harness_override = args.harness.map(StartHarness::into_harness);
    let opens = quick_command_opens(command, harness_override, Harness::ClaudeCode)?;
    let request = OpenTerminalRequest {
        on: term_cli::on_api(args.on.as_ref()),
        worktree: worktree.get(),
        placement: placement.into(),
        beside_terminal: if placement == Placement::Tab {
            None
        } else {
            beside_terminal.map(Into::into)
        },
        opens: Some(opens.to_api()),
        name: Some(command.label.clone()),
        ask: None,
    };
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

pub fn quick_command_opens(
    command: &QuickCommand,
    harness_override: Option<Harness>,
    default_harness: Harness,
) -> Result<Opens, String> {
    match &command.kind {
        QuickCommandKind::Shell(shell) => Ok(Opens::Command(shell.to_argv()?)),
        QuickCommandKind::Prompt(prompt) => {
            let harness = harness_override
                .or(prompt.harness)
                .unwrap_or(default_harness);
            let prompted = Prompted::of_api(luned::api::Prompted {
                harness: harness.to_api().into(),
                words: prompt.prompt.clone(),
                launch_options: None,
            })?;
            Ok(Opens::Agent(prompted))
        }
    }
}

#[must_use]
fn format_list_rows(commands: &[QuickCommand]) -> Vec<String> {
    let entries: Vec<(String, &'static str, &'static str, &'static str, String)> = commands
        .iter()
        .map(|cmd| {
            let label = match &cmd.scope_tag {
                Some(tag) => format!("{} [{tag}]", escape_for_display(&cmd.label)),
                None => escape_for_display(&cmd.label),
            };
            (
                cmd.id.clone(),
                cmd.source.as_str(),
                cmd.kind.as_str(),
                cmd.mode.as_str(),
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
    use luned::quick_commands::{PromptCommand, ShellCommand};

    use super::*;

    #[test]
    fn opens_builds_command_for_shell_and_agent_for_prompt() {
        let shell_cmd = QuickCommand {
            id: "test".to_owned(),
            label: "Run Tests".to_owned(),
            source: QuickCommandSource::Global,
            mode: QuickCommandMode::Tab,
            scope_tag: None,
            kind: QuickCommandKind::Shell(ShellCommand::Argv(vec![
                "cargo".to_owned(),
                "test".to_owned(),
            ])),
        };
        let opens = quick_command_opens(&shell_cmd, None, Harness::ClaudeCode).expect("shell");
        assert!(matches!(opens, Opens::Command(_)));

        let prompt_cmd = QuickCommand {
            id: "review".to_owned(),
            label: "Review".to_owned(),
            source: QuickCommandSource::Repository,
            mode: QuickCommandMode::SplitRight,
            scope_tag: Some("ai".to_owned()),
            kind: QuickCommandKind::Prompt(PromptCommand {
                prompt: "Review this branch".to_owned(),
                harness: Some(Harness::Codex),
            }),
        };
        let opens = quick_command_opens(&prompt_cmd, None, Harness::ClaudeCode).expect("prompt");
        let Opens::Agent(prompted) = opens else {
            panic!("expected Opens::Agent");
        };
        assert_eq!(prompted.harness(), Harness::Codex);
    }

    #[test]
    fn ensure_trusted_auto_approves_global_and_local_and_gates_repository() {
        let dir = tempfile::tempdir().expect("tempdir");
        let mut store = QuickCommandTrustStore::load_from(dir.path().join("trust.json"));
        let loaded = LoadedQuickCommands {
            commands: Vec::new(),
            warnings: Vec::new(),
            repo_root: Some("/tmp/repo".to_owned()),
            repo_config_sha256: Some("deadbeef12345678".to_owned()),
        };

        let global_cmd = QuickCommand {
            id: "g".to_owned(),
            label: "G".to_owned(),
            source: QuickCommandSource::Global,
            mode: QuickCommandMode::Tab,
            scope_tag: None,
            kind: QuickCommandKind::Shell(ShellCommand::Shell("echo hi".to_owned())),
        };
        ensure_trusted(&global_cmd, &loaded, None, false, &mut store).expect("global allowed");

        let repo_cmd = QuickCommand {
            id: "r".to_owned(),
            label: "R".to_owned(),
            source: QuickCommandSource::Repository,
            mode: QuickCommandMode::Tab,
            scope_tag: None,
            kind: QuickCommandKind::Shell(ShellCommand::Shell("echo hi".to_owned())),
        };
        ensure_trusted(&repo_cmd, &loaded, None, true, &mut store).expect("auto_yes trusts");
        assert!(store.is_trusted("local", "/tmp/repo", "deadbeef12345678"));
        ensure_trusted(&repo_cmd, &loaded, None, false, &mut store)
            .expect("now trusted without prompt");
    }
}

use std::env;
use std::fmt::Display;
use std::io::{self, BufRead as _, IsTerminal as _, Write as _};
use std::path::{Path, PathBuf};
use std::process::ExitCode;

use clap::{Args as ClapArgs, ValueEnum};
use lune_domain::agent::Harness;
use lune_domain::mux::TerminalKey;
use lune_domain::projects::{Name, Opens, WorktreeId};
use lune_domain::rows::{Project, Worktree};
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
        help = "List merged global, repository, and local quick commands (cannot be combined with execution flags)"
    )]
    pub list: bool,
    #[arg(
        long,
        value_enum,
        value_name = "MODE",
        conflicts_with_all = ["list", "tab", "split_right", "split_down", "insert"],
        help = "Override execution mode (`tab`, `split-right`, `split-down`, or `insert`)"
    )]
    pub mode: Option<RunModeArg>,
    #[arg(
        long,
        conflicts_with_all = ["list", "split_right", "split_down", "insert"],
        help = "Run in a new terminal tab"
    )]
    pub tab: bool,
    #[arg(
        long,
        conflicts_with_all = ["list", "tab", "split_down", "insert"],
        help = "Run in a split to the right of the target terminal"
    )]
    pub split_right: bool,
    #[arg(
        long,
        conflicts_with_all = ["list", "tab", "split_right", "insert"],
        help = "Run in a split below the target terminal"
    )]
    pub split_down: bool,
    #[arg(
        long,
        conflicts_with_all = ["list", "tab", "split_right", "split_down", "harness"],
        help = "Insert command text into the focused or `--to` terminal without pressing Enter"
    )]
    pub insert: bool,
    #[arg(
        long,
        value_enum,
        conflicts_with_all = ["list", "insert"],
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
        conflicts_with = "list",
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

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum TrustAction {
    Insert,
    RunShell,
    AskAgent(Harness),
}

impl TrustAction {
    const fn verb(self) -> &'static str {
        match self {
            TrustAction::Insert => "insert",
            TrustAction::RunShell => "run",
            TrustAction::AskAgent(Harness::ClaudeCode) => "ask claude",
            TrustAction::AskAgent(Harness::Pi) => "ask pi",
            TrustAction::AskAgent(Harness::Antigravity) => "ask agy",
            TrustAction::AskAgent(Harness::Codex) => "ask codex",
        }
    }
}

struct TargetScope<'a> {
    to: Option<Named>,
    dir: Option<&'a Path>,
    on: Option<&'a Destination>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum ModeOverride {
    Default {
        harness: Option<Harness>,
    },
    Open {
        place: QuickCommandPlace,
        harness: Option<Harness>,
    },
    Insert,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum ResolvedMode {
    Insert,
    Open {
        place: QuickCommandPlace,
        harness: Option<Harness>,
    },
}

impl ResolvedMode {
    fn resolve(
        override_mode: ModeOverride,
        default_mode: QuickCommandMode,
    ) -> Result<ResolvedMode, String> {
        match (override_mode, default_mode) {
            (ModeOverride::Insert, _)
            | (ModeOverride::Default { harness: None }, QuickCommandMode::Insert) => {
                Ok(ResolvedMode::Insert)
            }
            (ModeOverride::Default { harness: Some(_) }, QuickCommandMode::Insert) => {
                Err("`--harness` cannot be used with insert mode".to_owned())
            }
            (ModeOverride::Open { place, harness }, _)
            | (ModeOverride::Default { harness }, QuickCommandMode::Open(place)) => {
                Ok(ResolvedMode::Open { place, harness })
            }
        }
    }
}

enum RunAction<'a> {
    List,
    Execute {
        id: &'a str,
        mode: ModeOverride,
        yes: bool,
    },
}

struct RunRequest<'a> {
    scope: TargetScope<'a>,
    action: RunAction<'a>,
}

impl<'a> RunRequest<'a> {
    fn parse(args: &'a RunArgs) -> Result<Self, String> {
        let scope = TargetScope {
            to: args.to,
            dir: args.dir.as_deref(),
            on: args.on.as_ref(),
        };
        let mode_override = args.mode_override();
        let harness = args.harness.map(StartHarness::into_harness);
        if args.list {
            if args.id.is_some() || mode_override.is_some() || harness.is_some() || args.yes {
                return Err("`--list` cannot be combined with execution flags".to_owned());
            }
            return Ok(RunRequest {
                scope,
                action: RunAction::List,
            });
        }
        let id = args
            .id
            .as_deref()
            .ok_or_else(|| "a quick command id is required unless `--list` is set".to_owned())?;
        let mode = match (mode_override, harness) {
            (Some(QuickCommandMode::Insert), Some(_)) => {
                return Err("`--harness` cannot be used with insert mode".to_owned());
            }
            (Some(QuickCommandMode::Insert), None) => ModeOverride::Insert,
            (Some(QuickCommandMode::Open(place)), harness) => ModeOverride::Open { place, harness },
            (None, harness) => ModeOverride::Default { harness },
        };
        Ok(RunRequest {
            scope,
            action: RunAction::Execute {
                id,
                mode,
                yes: args.yes,
            },
        })
    }
}

pub fn run(args: &RunArgs, folder: &Path) -> ExitCode {
    let request = match RunRequest::parse(args) {
        Ok(request) => request,
        Err(why) => {
            eprintln!("lune: {why}");
            return ExitCode::FAILURE;
        }
    };
    let tasks = luned::tasks::shared();
    let daemon = match tasks.block_on(daemon::running(folder)) {
        Ok(daemon) => daemon,
        Err(unreached) => {
            eprintln!("lune: {unreached}");
            return unreached.exit_code();
        }
    };
    let result = tasks.block_on(execute(&daemon, request));
    match result {
        Ok(()) => ExitCode::SUCCESS,
        Err(why) => {
            eprintln!("lune: {why}");
            ExitCode::FAILURE
        }
    }
}

async fn execute(daemon: &Shared, request: RunRequest<'_>) -> Result<(), String> {
    let list_request = ListQuickCommandsRequest {
        on: term_cli::on_api(request.scope.on),
        dir: commands_dir(daemon, &request.scope).await?,
    };
    let response = daemon
        .list_quick_commands(luned::ANSWER, list_request)
        .await
        .map_err(|error| error.said(None))?;
    let loaded = LoadedQuickCommands::of_api(response)?;
    for warning in &loaded.warnings {
        eprintln!("lune: warning: {}", escape_for_display(warning));
    }
    let RunAction::Execute { id, mode, yes } = request.action else {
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
    let resolved = ResolvedMode::resolve(mode, command.mode)?;
    let plan = plan_run(daemon, command, resolved, &request.scope).await?;
    trust_plan(
        command,
        &plan,
        request.scope.on,
        yes,
        QuickCommandTrustStore::of_user,
    )?;
    run_planned(daemon, plan).await
}

async fn commands_dir(daemon: &Shared, scope: &TargetScope<'_>) -> Result<Option<String>, String> {
    match (scope.dir, scope.to) {
        (Some(dir), _) if scope.on.is_some() => {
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
            let snapshot = term_cli::snapshot_for(daemon, scope.on).await?;
            let resolved = term_cli::resolve_terminal(snapshot.projects.projects(), to)?;
            Ok(
                worktree_by_id(snapshot.projects.projects(), resolved.worktree)
                    .map(|worktree| worktree.folder().as_str().to_owned()),
            )
        }
        (None, None) if scope.on.is_some() => Ok(None),
        (None, None) => {
            let cwd = env::current_dir().map_err(|error| format!("current directory: {error}"))?;
            Ok(Some(cwd.to_string_lossy().into_owned()))
        }
    }
}

fn worktree_by_id(projects: &[Project], id: WorktreeId) -> Option<&Worktree> {
    projects
        .iter()
        .flat_map(Project::worktrees)
        .find(|worktree| worktree.id() == id)
}

#[must_use]
pub fn trust_question(
    command: &QuickCommand,
    config: &CheckoutConfig,
    action: TrustAction,
) -> String {
    format!(
        "Trust every command in {} (sha256 {}) until it changes, and {} {:?}?",
        escape_for_display(&config.to_string()),
        config.digest.short(),
        action.verb(),
        escape_for_display(command.label.as_str()),
    )
}

fn ensure_trusted(
    command: &QuickCommand,
    config: &CheckoutConfig,
    action: TrustAction,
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
        eprint!("{} [y/N] ", trust_question(command, config, action));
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

pub fn insert_request(text: &str, terminal: TerminalKey) -> Result<SendInputRequest, String> {
    Ok(SendInputRequest {
        on: None,
        terminal: Some(terminal.into()),
        pressed: term_cli::build_pressed(Some(text), &[], false)?,
    })
}

#[must_use]
pub fn open_request(
    label: &Name,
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
        name: Some(label.as_str().to_owned()),
        ask: None,
    }
}

#[derive(Debug)]
enum OpenedCommand {
    Shell(Opens),
    Prompt { opens: Opens, harness: Harness },
}

impl OpenedCommand {
    const fn opens(&self) -> &Opens {
        match self {
            OpenedCommand::Shell(opens) | OpenedCommand::Prompt { opens, .. } => opens,
        }
    }
}

#[derive(Debug)]
enum PlannedRun {
    Insert(SendInputRequest),
    OpenShell(OpenTerminalRequest),
    OpenPrompt {
        request: OpenTerminalRequest,
        harness: Harness,
    },
}

impl PlannedRun {
    const fn trust_action(&self) -> TrustAction {
        match self {
            PlannedRun::Insert(_) => TrustAction::Insert,
            PlannedRun::OpenShell(_) => TrustAction::RunShell,
            PlannedRun::OpenPrompt { harness, .. } => TrustAction::AskAgent(*harness),
        }
    }
}

fn plan_insert_in(
    command: &QuickCommand,
    projects: &[Project],
    named: Named,
    on: Option<&Destination>,
) -> Result<PlannedRun, String> {
    let resolved = term_cli::resolve_terminal(projects, named)?;
    let mut request = insert_request(&command.insert_text(), resolved.key)?;
    request.on = term_cli::on_api(on);
    Ok(PlannedRun::Insert(request))
}

fn plan_open_in(
    command: &QuickCommand,
    place: QuickCommandPlace,
    opened: &OpenedCommand,
    projects: &[Project],
    to: Option<Named>,
    dir: Option<&Path>,
    on: Option<&Destination>,
) -> Result<PlannedRun, String> {
    let target = term_cli::resolve_open_target(projects, to, dir, on)?;
    let (worktree, beside) = match command.source.checkout() {
        None => target,
        Some(config) => {
            let holding =
                term_cli::resolve_worktree_by_dir(projects, config.root.as_path(), on.is_some())?;
            in_own_worktree(target, holding, to, config)?
        }
    };
    if matches!(
        place,
        QuickCommandPlace::SplitRight | QuickCommandPlace::SplitDown
    ) && beside.is_none()
        && worktree_by_id(projects, worktree).is_some_and(|it| it.views().is_empty())
    {
        return Err("the worktree has no view to split".to_owned());
    }
    let mut request = open_request(&command.label, opened.opens(), place, worktree, beside);
    request.on = term_cli::on_api(on);
    Ok(match opened {
        OpenedCommand::Shell(_) => PlannedRun::OpenShell(request),
        OpenedCommand::Prompt { harness, .. } => PlannedRun::OpenPrompt {
            request,
            harness: *harness,
        },
    })
}

async fn plan_run(
    daemon: &Shared,
    command: &QuickCommand,
    resolved: ResolvedMode,
    scope: &TargetScope<'_>,
) -> Result<PlannedRun, String> {
    match resolved {
        ResolvedMode::Insert => {
            let named = term_cli::default_target(scope.to, scope.on)?;
            let snapshot = term_cli::snapshot_for(daemon, scope.on).await?;
            plan_insert_in(command, &snapshot.projects, named, scope.on)
        }
        ResolvedMode::Open { place, harness } => {
            let opened = opens(command, harness, || {
                agents::read_kept(&state::Folder::of_user())
            })?;
            let snapshot = term_cli::snapshot_for(daemon, scope.on).await?;
            plan_open_in(
                command,
                place,
                &opened,
                &snapshot.projects,
                scope.to,
                scope.dir,
                scope.on,
            )
        }
    }
}

fn trust_plan(
    command: &QuickCommand,
    plan: &PlannedRun,
    on: Option<&Destination>,
    auto_yes: bool,
    store: impl FnOnce() -> Result<QuickCommandTrustStore, String>,
) -> Result<(), String> {
    if let Some(config) = command.source.checkout() {
        let store = store()?;
        ensure_trusted(command, config, plan.trust_action(), on, auto_yes, &store)?;
    }
    Ok(())
}

async fn run_planned(daemon: &Shared, plan: PlannedRun) -> Result<(), String> {
    match plan {
        PlannedRun::Insert(request) => daemon
            .send_input(luned::ANSWER, request)
            .await
            .map_err(|error| error.said(None)),
        PlannedRun::OpenShell(request) | PlannedRun::OpenPrompt { request, .. } => {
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
    }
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
) -> Result<OpenedCommand, String> {
    match &command.kind {
        QuickCommandKind::Shell(_) if harness.is_some() => Err(format!(
            "`--harness` is for a prompt, and {:?} runs a shell command",
            command.id.as_str()
        )),
        QuickCommandKind::Shell(shell) => {
            Ok(OpenedCommand::Shell(Opens::Command(shell.argv().clone())))
        }
        QuickCommandKind::Prompt(prompt) => {
            let resolved = harness.or(prompt.harness).map_or_else(kept, Ok)?;
            let opens = prompt.opens_in(resolved)?;
            Ok(OpenedCommand::Prompt {
                opens,
                harness: resolved,
            })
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
    use clap::Parser as _;
    use lune_domain::projects::{Dir, Name};
    use luned::api;
    use luned::quick_commands::{
        CheckoutFile, ConfigDigest, PromptCommand, PromptText, QuickCommandId, QuickCommandSource,
    };

    use super::*;

    #[derive(Debug, clap::Parser)]
    struct TestRunCli {
        #[command(flatten)]
        run: RunArgs,
    }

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

    fn checkout_command(
        config: &CheckoutConfig,
        mode: QuickCommandMode,
        kind: QuickCommandKind,
    ) -> QuickCommand {
        QuickCommand {
            id: QuickCommandId::parse("it").unwrap(),
            label: Name::parse("It").unwrap(),
            source: QuickCommandSource::Checkout(config.clone()),
            mode,
            scope_tag: None,
            kind,
        }
    }

    fn project_with_views(
        project_id: u64,
        worktree_id: u64,
        dir: &str,
        terminals: Vec<api::Terminal>,
    ) -> Project {
        let project = api::Project {
            id: project_id,
            name: "demo".to_owned(),
            dir: dir.to_owned(),
            holds: Some(api::project::Holds::Folder(api::Worktree {
                id: worktree_id,
                name: "main".to_owned(),
                folder: dir.to_owned(),
                terminals,
                seen: Some(api::worktree::Seen::Missing(())),
                ..api::Worktree::default()
            })),
            ..api::Project::default()
        };
        lune_domain::rows::listed(&[project])
            .unwrap()
            .projects()
            .first()
            .unwrap()
            .clone()
    }

    fn project_with_terminal(
        project_id: u64,
        worktree_id: u64,
        dir: &str,
        key: TerminalKey,
    ) -> Project {
        let terminal = api::Terminal {
            id: 20,
            folder: dir.to_owned(),
            state: Some(api::terminal::State::Running(api::terminal::Running {
                key: Some(api::TerminalKey {
                    id: key.id.get(),
                    made_at: Some(key.made.into()),
                }),
                command: Some("fish".to_owned()),
                titled: None,
                shell: None,
            })),
            ..api::Terminal::default()
        };
        project_with_views(project_id, worktree_id, dir, vec![terminal])
    }

    #[test]
    fn a_prompt_opens_in_the_harness_asked_for_then_its_own_then_the_one_kept() {
        let harness = |command: &QuickCommand, asked: Option<Harness>| {
            let OpenedCommand::Prompt {
                opens: Opens::Agent(prompted),
                harness,
            } = opens(command, asked, || Ok(Harness::Pi)).unwrap()
            else {
                panic!("a prompt opens an agent");
            };
            assert_eq!(prompted.harness(), harness);
            harness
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
        let OpenedCommand::Shell(Opens::Command(argv)) = opens(&command, None, kept).unwrap()
        else {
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
        let opened = opens(&command, None, || Ok(Harness::Pi)).unwrap();
        let worktree = WorktreeId::of(7).unwrap();
        let beside = terminal_key();
        let request = |place| {
            open_request(
                &command.label,
                opened.opens(),
                place,
                worktree,
                Some(beside),
            )
        };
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
            ensure_trusted(&command, &config, TrustAction::RunShell, None, true, &store).unwrap();
            assert!(store.trusts(None, &config));
            ensure_trusted(
                &command,
                &config,
                TrustAction::RunShell,
                None,
                false,
                &store,
            )
            .unwrap();
        }
    }

    #[test]
    fn the_trust_question_names_the_file_and_what_runs_and_hides_nothing() {
        let config = config(CheckoutFile::Local);
        let question = trust_question(
            &global(prompt(Some(Harness::Codex))),
            &config,
            TrustAction::AskAgent(Harness::Codex),
        );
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
    fn trust_question_reflects_each_trust_action() {
        let config = config(CheckoutFile::Repository);
        let command = global(shell("cargo test"));

        for (action, expected) in [
            (TrustAction::RunShell, ", and run "),
            (TrustAction::Insert, ", and insert "),
            (
                TrustAction::AskAgent(Harness::ClaudeCode),
                ", and ask claude ",
            ),
            (TrustAction::AskAgent(Harness::Codex), ", and ask codex "),
            (TrustAction::AskAgent(Harness::Pi), ", and ask pi "),
            (
                TrustAction::AskAgent(Harness::Antigravity),
                ", and ask agy ",
            ),
        ] {
            let question = trust_question(&command, &config, action);
            assert!(question.contains(expected), "{question}");
        }
    }

    #[test]
    fn cli_flags_reject_conflicting_list_and_insert_harness_combinations() {
        for valid in [
            vec!["run", "--list"],
            vec!["run", "--list", "--dir", "/repo"],
            vec!["run", "--list", "--to", "3"],
            vec!["run", "--list", "--on", "far"],
            vec!["run", "it", "--tab", "--harness", "codex"],
            vec!["run", "it", "--mode", "split-right", "--harness", "pi"],
            vec!["run", "it", "--insert"],
        ] {
            let parsed = TestRunCli::try_parse_from(&valid)
                .unwrap_or_else(|error| panic!("expected valid {valid:?}: {error}"));
            assert!(
                RunRequest::parse(&parsed.run).is_ok(),
                "expected valid request: {valid:?}"
            );
        }

        for conflicting in [
            vec!["run", "--list", "--mode", "tab"],
            vec!["run", "--list", "--tab"],
            vec!["run", "--list", "--split-right"],
            vec!["run", "--list", "--split-down"],
            vec!["run", "--list", "--insert"],
            vec!["run", "--list", "--harness", "codex"],
            vec!["run", "--list", "--yes"],
            vec!["run", "--list", "-y"],
            vec!["run", "it", "--insert", "--harness", "codex"],
        ] {
            let error = TestRunCli::try_parse_from(&conflicting).unwrap_err();
            assert_eq!(
                error.kind(),
                clap::error::ErrorKind::ArgumentConflict,
                "expected conflict for {conflicting:?}, got {error}"
            );
        }

        let mode_insert_harness =
            TestRunCli::try_parse_from(["run", "it", "--mode", "insert", "--harness", "codex"])
                .unwrap();
        let error = RunRequest::parse(&mode_insert_harness.run)
            .err()
            .expect("--mode insert with --harness must fail at the CLI boundary");
        assert!(error.contains("--harness"), "{error}");
        assert!(error.contains("insert"), "{error}");
    }

    #[test]
    fn insert_mode_rejects_harness_override() {
        let error = ResolvedMode::resolve(
            ModeOverride::Default {
                harness: Some(Harness::Codex),
            },
            QuickCommandMode::Insert,
        )
        .unwrap_err();
        assert!(error.contains("--harness"), "{error}");
        assert!(error.contains("insert"), "{error}");
    }

    #[test]
    fn pre_trust_failures_never_persist_trust() {
        let folder = tempfile::tempdir().unwrap();
        let repo_dir = folder.path().join("repo");
        let other_dir = folder.path().join("other");
        let empty_dir = folder.path().join("empty");
        std::fs::create_dir(&repo_dir).unwrap();
        std::fs::create_dir(&other_dir).unwrap();
        std::fs::create_dir(&empty_dir).unwrap();
        let repo_dir = repo_dir.canonicalize().unwrap();
        let other_dir = other_dir.canonicalize().unwrap();
        let empty_dir = empty_dir.canonicalize().unwrap();
        let repo_str = repo_dir.to_str().unwrap();
        let other_str = other_dir.to_str().unwrap();
        let empty_str = empty_dir.to_str().unwrap();
        let trust_path = folder.path().join("quick-command-trust.json");
        let store = QuickCommandTrustStore::at(trust_path.clone());
        let config = CheckoutConfig {
            root: Dir::parse(repo_str).unwrap(),
            file: CheckoutFile::Repository,
            digest: ConfigDigest::of("one"),
        };
        let empty_config = CheckoutConfig {
            root: Dir::parse(empty_str).unwrap(),
            file: CheckoutFile::Repository,
            digest: ConfigDigest::of("empty"),
        };
        let key = terminal_key();
        let other_key = TerminalKey::of(&api::TerminalKey {
            id: 9,
            made_at: Some(prost_types::Timestamp::default()),
        })
        .unwrap();
        let projects = vec![
            project_with_terminal(1, 10, repo_str, key),
            project_with_terminal(2, 11, other_str, other_key),
            project_with_views(3, 12, empty_str, Vec::new()),
        ];

        let plan_then_trust = |command: &QuickCommand, planned: Result<PlannedRun, String>| {
            let plan = planned?;
            trust_plan(command, &plan, None, true, || Ok(store.clone()))?;
            Ok::<PlannedRun, String>(plan)
        };

        let shell_cmd = checkout_command(
            &config,
            QuickCommandMode::TAB,
            global(shell("echo hi")).kind,
        );
        let bad_shell_harness = opens(&shell_cmd, Some(Harness::Codex), || Ok(Harness::Pi))
            .and_then(|opened| {
                plan_open_in(
                    &shell_cmd,
                    QuickCommandPlace::Tab,
                    &opened,
                    &projects,
                    Some(Named::Key(key)),
                    None,
                    None,
                )
            });
        assert!(plan_then_trust(&shell_cmd, bad_shell_harness).is_err());
        assert!(!store.trusts(None, &config));
        assert!(!trust_path.exists());

        let bad_insert_harness = ResolvedMode::resolve(
            ModeOverride::Default {
                harness: Some(Harness::Codex),
            },
            QuickCommandMode::Insert,
        )
        .and_then(|_| plan_insert_in(&shell_cmd, &projects, Named::Key(key), None));
        assert!(plan_then_trust(&shell_cmd, bad_insert_harness).is_err());
        assert!(!store.trusts(None, &config));
        assert!(!trust_path.exists());

        let oversized_prompt = checkout_command(
            &config,
            QuickCommandMode::TAB,
            QuickCommandKind::Prompt(PromptCommand {
                prompt: PromptText::parse(&"x".repeat(20 * 1024)).unwrap(),
                harness: None,
            }),
        );
        let bad_prompt = opens(&oversized_prompt, Some(Harness::ClaudeCode), || {
            Ok(Harness::Pi)
        })
        .and_then(|opened| {
            plan_open_in(
                &oversized_prompt,
                QuickCommandPlace::Tab,
                &opened,
                &projects,
                Some(Named::Key(key)),
                None,
                None,
            )
        });
        assert!(plan_then_trust(&oversized_prompt, bad_prompt).is_err());
        assert!(!store.trusts(None, &config));
        assert!(!trust_path.exists());

        let missing_terminal = plan_insert_in(&shell_cmd, &[], Named::Key(key), None);
        assert!(plan_then_trust(&shell_cmd, missing_terminal).is_err());
        assert!(!store.trusts(None, &config));
        assert!(!trust_path.exists());

        let wrong_worktree = opens(&shell_cmd, None, || Ok(Harness::Pi)).and_then(|opened| {
            plan_open_in(
                &shell_cmd,
                QuickCommandPlace::Tab,
                &opened,
                &projects,
                Some(Named::Key(other_key)),
                None,
                None,
            )
        });
        assert!(plan_then_trust(&shell_cmd, wrong_worktree).is_err());
        assert!(!store.trusts(None, &config));
        assert!(!trust_path.exists());

        let empty_split_cmd = checkout_command(
            &empty_config,
            QuickCommandMode::SPLIT_RIGHT,
            global(shell("echo hi")).kind,
        );
        let empty_split = opens(&empty_split_cmd, None, || Ok(Harness::Pi)).and_then(|opened| {
            plan_open_in(
                &empty_split_cmd,
                QuickCommandPlace::SplitRight,
                &opened,
                &projects,
                None,
                Some(empty_dir.as_path()),
                None,
            )
        });
        let split_err = plan_then_trust(&empty_split_cmd, empty_split).unwrap_err();
        assert!(split_err.contains("no view to split"), "{split_err}");
        assert!(!store.trusts(None, &empty_config));
        assert!(!trust_path.exists());

        let valid_plan = opens(&shell_cmd, None, || Ok(Harness::Pi)).and_then(|opened| {
            plan_open_in(
                &shell_cmd,
                QuickCommandPlace::Tab,
                &opened,
                &projects,
                Some(Named::Key(key)),
                None,
                None,
            )
        });
        let planned = plan_then_trust(&shell_cmd, valid_plan).unwrap();
        assert_eq!(planned.trust_action(), TrustAction::RunShell);
        assert!(store.trusts(None, &config));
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

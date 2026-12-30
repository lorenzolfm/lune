use std::collections::HashMap;
use std::env;
use std::io::{self, IsTerminal as _, Read as _, Write as _};
use std::path::{Path, PathBuf};
use std::process::ExitCode;

use clap::{Args, Subcommand};
use lune_domain::mux::TerminalKey;
use lune_domain::projects::{Argv, Dir, Opens, ViewId, WorktreeId};
use lune_domain::rows::{self, Found, Project, Terminal};
use lune_protocol::MUX_PRESSED_MAX as SEND_PRESSES_MAX;
use lune_protocol::mux::v1 as mux;
use lune_protocol::program_resume::escape_for_display;
use luned::api::change_projects_request::{Change, CloseView, RenameByKey};
use luned::api::open_terminal_request::Placement;
use luned::api::projects::Held;
use luned::api::remote::Reached;
use luned::api::{
    self, ChangeProjectsRequest, DumpTerminalRequest, FocusViewRequest, On, OpenTerminalRequest,
    SendInputRequest,
};
use luned::mux::own::terminal_here;
use luned::{Destination, LocalWatch, Shared};

use crate::daemon;
use crate::handoff::Named;

const CHORD_BYTES_MAX: usize = 64;

#[derive(Args)]
pub struct RemoteArg {
    #[arg(
        long,
        value_name = "MACHINE",
        help = "Run on this remote machine of the hosts file"
    )]
    on: Option<Destination>,
}

#[derive(Args)]
pub struct TargetArgs {
    #[arg(
        value_name = "TERMINAL",
        conflicts_with = "to",
        help = "Target terminal as `<id>` or `<id>@<made_at>` (defaults to `$LUNE_MUX_TERMINAL`)"
    )]
    target: Option<Named>,
    #[arg(
        long,
        value_name = "TERMINAL",
        conflicts_with = "target",
        help = "Target terminal as `<id>` or `<id>@<made_at>` (defaults to `$LUNE_MUX_TERMINAL`)"
    )]
    to: Option<Named>,
}

impl TargetArgs {
    #[must_use]
    const fn resolved(&self) -> Option<Named> {
        if self.target.is_some() {
            assert!(self.to.is_none());
        }
        match self.to {
            Some(named) => Some(named),
            None => self.target,
        }
    }
}

#[derive(Subcommand)]
pub enum Action {
    #[command(
        about = "List terminals across projects and worktrees with their `<id>@<made_at>` keys"
    )]
    List {
        #[command(flatten)]
        remote: RemoteArg,
    },
    #[command(about = "Open a new terminal tab in a worktree and print its `<id>@<made_at>` key")]
    New {
        #[arg(
            long,
            value_name = "NAME",
            help = "Name to give the new terminal in the sidebar"
        )]
        name: Option<String>,
        #[arg(
            long,
            value_name = "DIR",
            help = "Directory inside the target worktree (defaults to the current terminal's worktree or current directory)"
        )]
        dir: Option<PathBuf>,
        #[command(flatten)]
        remote: RemoteArg,
        #[arg(
            last = true,
            value_name = "COMMAND",
            help = "Command and arguments to run instead of the default shell (after `--`)"
        )]
        command: Vec<String>,
    },
    #[command(
        about = "Split a pane beside the target terminal and print the new `<id>@<made_at>` key"
    )]
    Split {
        #[arg(
            long,
            conflicts_with = "down",
            help = "Split to the right of the target pane (default)"
        )]
        right: bool,
        #[arg(long, conflicts_with = "right", help = "Split below the target pane")]
        down: bool,
        #[arg(
            long,
            value_name = "TERMINAL",
            help = "Terminal to split beside, as `<id>` or `<id>@<made_at>` (defaults to `$LUNE_MUX_TERMINAL`)"
        )]
        to: Option<Named>,
        #[arg(
            long,
            value_name = "NAME",
            help = "Name to give the new terminal in the sidebar"
        )]
        name: Option<String>,
        #[arg(
            long,
            value_name = "DIR",
            conflicts_with = "to",
            help = "Directory inside the target worktree when `--to` is omitted outside a lune terminal"
        )]
        dir: Option<PathBuf>,
        #[command(flatten)]
        remote: RemoteArg,
        #[arg(
            last = true,
            value_name = "COMMAND",
            help = "Command and arguments to run instead of the default shell (after `--`)"
        )]
        command: Vec<String>,
    },
    #[command(about = "Close a terminal view")]
    Close {
        #[command(flatten)]
        target: TargetArgs,
        #[command(flatten)]
        remote: RemoteArg,
    },
    #[command(about = "Rename a terminal view in the sidebar")]
    Rename {
        #[arg(value_name = "NAME", help = "New name for the terminal")]
        name: String,
        #[arg(
            long,
            value_name = "TERMINAL",
            help = "Target terminal as `<id>` or `<id>@<made_at>` (defaults to `$LUNE_MUX_TERMINAL`)"
        )]
        to: Option<Named>,
        #[command(flatten)]
        remote: RemoteArg,
    },
    #[command(about = "Focus a terminal view in the active TUI layout")]
    Focus {
        #[command(flatten)]
        target: TargetArgs,
        #[command(flatten)]
        remote: RemoteArg,
    },
    #[command(about = "Send literal text and/or named control keys to any running terminal")]
    Send {
        #[arg(
            value_name = "TEXT",
            help = "Literal text to paste into the terminal (reads stdin if piped and no `--key`/`--enter` is given)"
        )]
        text: Option<String>,
        #[arg(
            long,
            value_name = "TERMINAL",
            help = "Target terminal as `<id>` or `<id>@<made_at>` (defaults to `$LUNE_MUX_TERMINAL`)"
        )]
        to: Option<Named>,
        #[arg(long, help = "Press Enter after sending text and keys")]
        enter: bool,
        #[arg(
            long = "key",
            value_name = "KEY",
            help = "Named key or chord to send, such as `Enter`, `Escape`, `Ctrl+C`, `Tab`, `Up`; repeatable"
        )]
        keys: Vec<String>,
        #[command(flatten)]
        remote: RemoteArg,
    },
    #[command(about = "Read the current screen (or full scrollback with `--full`) of a terminal")]
    Read {
        #[command(flatten)]
        target: TargetArgs,
        #[arg(
            long,
            help = "Dump full scrollback text instead of only the visible screen"
        )]
        full: bool,
        #[command(flatten)]
        remote: RemoteArg,
    },
}

pub(crate) struct ResolvedTerminal {
    pub(crate) worktree: WorktreeId,
    pub(crate) key: TerminalKey,
}

pub(crate) struct Snapshot {
    pub(crate) projects: Vec<Project>,
    pub(crate) names: HashMap<ViewId, String>,
}

pub fn run(action: &Action, folder: &Path) -> ExitCode {
    let tasks = luned::tasks::shared();
    let daemon = match tasks.block_on(daemon::running(folder)) {
        Ok(daemon) => daemon,
        Err(unreached) => {
            eprintln!("lune: {unreached}");
            return unreached.exit_code();
        }
    };
    let result = tasks.block_on(execute(&daemon, action));
    match result {
        Ok(()) => ExitCode::SUCCESS,
        Err(why) => {
            eprintln!("lune: {why}");
            ExitCode::FAILURE
        }
    }
}

async fn execute(daemon: &Shared, action: &Action) -> Result<(), String> {
    match action {
        Action::List { remote } => run_list(daemon, remote.on.as_ref()).await,
        Action::New {
            name,
            dir,
            remote,
            command,
        } => {
            run_open(
                daemon,
                Placement::Tab,
                None,
                name.as_deref(),
                dir.as_deref(),
                remote.on.as_ref(),
                command,
            )
            .await
        }
        Action::Split {
            right: _,
            down,
            to,
            name,
            dir,
            remote,
            command,
        } => {
            let placement = if *down {
                Placement::SplitDown
            } else {
                Placement::SplitRight
            };
            run_open(
                daemon,
                placement,
                *to,
                name.as_deref(),
                dir.as_deref(),
                remote.on.as_ref(),
                command,
            )
            .await
        }
        Action::Close { target, remote } => {
            run_close(daemon, target.resolved(), remote.on.as_ref()).await
        }
        Action::Rename { name, to, remote } => {
            run_rename(daemon, name, *to, remote.on.as_ref()).await
        }
        Action::Focus { target, remote } => {
            run_focus(daemon, target.resolved(), remote.on.as_ref()).await
        }
        Action::Send {
            text,
            to,
            enter,
            keys,
            remote,
        } => {
            run_send(
                daemon,
                text.as_deref(),
                *to,
                *enter,
                keys,
                remote.on.as_ref(),
            )
            .await
        }
        Action::Read {
            target,
            full,
            remote,
        } => run_read(daemon, target.resolved(), *full, remote.on.as_ref()).await,
    }
}

pub(crate) async fn snapshot_for(
    daemon: &Shared,
    on: Option<&Destination>,
) -> Result<Snapshot, String> {
    let host = daemon
        .snapshot(daemon::ASKING, LocalWatch::Client)
        .await
        .map_err(|error| error.said(None))?
        .into_host();
    snapshot_from_host(&host, on)
}

fn snapshot_from_host(host: &api::Host, on: Option<&Destination>) -> Result<Snapshot, String> {
    let projects_api = match on {
        None => host
            .projects
            .as_ref()
            .and_then(|projects| projects.held.as_ref()),
        Some(destination) => {
            let remote = host
                .remotes
                .iter()
                .find(|remote| remote.destination == destination.as_str())
                .ok_or_else(|| format!("no remote machine named {destination} is watched"))?;
            match remote.reached.as_ref() {
                Some(Reached::Host(remote_host)) => remote_host
                    .projects
                    .as_ref()
                    .and_then(|projects| projects.held.as_ref()),
                Some(Reached::Reaching(())) => {
                    return Err(format!("machine {destination} is still connecting"));
                }
                Some(Reached::Unreached(unreached)) => {
                    return Err(format!(
                        "machine {destination} is not reached: {}",
                        unreached.why
                    ));
                }
                Some(Reached::Here(())) => host
                    .projects
                    .as_ref()
                    .and_then(|projects| projects.held.as_ref()),
                None => return Err(format!("machine {destination} is not reached")),
            }
        }
    };
    let Some(Held::Kept(kept)) = projects_api else {
        return Err("luned keeps no projects".to_owned());
    };
    let projects = rows::listed(&kept.projects)?;
    let names = terminal_names(&kept.projects);
    Ok(Snapshot { projects, names })
}

fn terminal_names(projects: &[api::Project]) -> HashMap<ViewId, String> {
    let mut names = HashMap::new();
    for project in projects {
        let Some(worktrees) = project.worktrees() else {
            continue;
        };
        for worktree in worktrees {
            for terminal in &worktree.terminals {
                if let Some(id) = ViewId::of(terminal.id)
                    && let Some(name) = &terminal.name
                {
                    names.insert(id, name.clone());
                }
            }
        }
    }
    names
}

pub(crate) fn on_api(on: Option<&Destination>) -> Option<On> {
    on.map(|destination| On {
        destination: destination.as_str().to_owned(),
    })
}

pub(crate) fn format_key(key: TerminalKey) -> String {
    format!("{}@{}", key.id, key.made.nanos())
}

pub(crate) fn default_target(to: Option<Named>, on: Option<&Destination>) -> Result<Named, String> {
    if let Some(named) = to {
        return Ok(named);
    }
    if on.is_some() {
        return Err(
            "pass `--to <id>` or `<id>@<made_at>` when targeting a remote machine".to_owned(),
        );
    }
    let here = terminal_here()?.ok_or_else(|| {
        "no target terminal given: pass `--to <id>` or run inside a lune terminal".to_owned()
    })?;
    Ok(Named::Key(here))
}

pub(crate) fn resolve_terminal(
    projects: &[Project],
    target: Named,
) -> Result<ResolvedTerminal, String> {
    let mut same_id = false;
    for project in projects {
        for worktree in project.worktrees() {
            for terminal in worktree.terminals() {
                let Some(key) = terminal.key() else {
                    continue;
                };
                if target.names(key) {
                    return Ok(ResolvedTerminal {
                        worktree: worktree.id,
                        key,
                    });
                }
                if key.id == target.id() {
                    same_id = true;
                }
            }
        }
    }
    let id = target.id();
    if same_id {
        Err(format!(
            "terminal {id} was recreated since that key was issued (stale `<id>@<made_at>`): refusing to target it"
        ))
    } else {
        Err(format!("no terminal with id {id} is open"))
    }
}

pub(crate) fn resolve_worktree_by_dir(
    projects: &[Project],
    dir: &Path,
    remote: bool,
) -> Result<WorktreeId, String> {
    let target = if remote {
        Dir::parse_normalized(dir.to_str().ok_or("remote directory is not UTF-8")?)?
            .as_path()
            .to_owned()
    } else {
        let path = dir
            .canonicalize()
            .map_err(|error| format!("{}: {error}", dir.display()))?;
        if !path.is_dir() {
            return Err(format!("{} is not a directory", dir.display()));
        }
        path
    };
    let mut best = None;
    for worktree in projects.iter().flat_map(Project::worktrees) {
        let folder = worktree.folder.as_path();
        let canonical;
        let root = if remote {
            folder
        } else {
            let Ok(path) = folder.canonicalize() else {
                continue;
            };
            canonical = path;
            &canonical
        };
        if target.starts_with(root) {
            let depth = root.as_os_str().len();
            if best.is_none_or(|(length, _)| depth > length) {
                best = Some((depth, worktree.id));
            }
        }
    }
    best.map(|(_, id)| id)
        .ok_or_else(|| format!("no open worktree matches directory {}", dir.display()))
}

pub(crate) fn resolve_open_target(
    projects: &[Project],
    to: Option<Named>,
    dir: Option<&Path>,
    on: Option<&Destination>,
) -> Result<(WorktreeId, Option<TerminalKey>), String> {
    if let Some(target) = to {
        let resolved = resolve_terminal(projects, target)?;
        return Ok((resolved.worktree, Some(resolved.key)));
    }
    if let Some(dir) = dir {
        let worktree = resolve_worktree_by_dir(projects, dir, on.is_some())?;
        return Ok((worktree, None));
    }
    if on.is_none() {
        if let Some(here) = terminal_here()? {
            let resolved = resolve_terminal(projects, Named::Key(here))?;
            return Ok((resolved.worktree, Some(resolved.key)));
        }
        let cwd = env::current_dir().map_err(|error| format!("current directory: {error}"))?;
        return resolve_worktree_by_dir(projects, &cwd, false).map(|id| (id, None));
    }
    let mut worktrees = projects.iter().flat_map(Project::worktrees);
    if let (Some(only), None) = (worktrees.next(), worktrees.next()) {
        return Ok((only.id, None));
    }
    Err("cannot determine remote worktree: pass `--dir <absolute path>`".to_owned())
}

fn list_rows(snapshot: &Snapshot) -> Vec<String> {
    let mut entries: Vec<(String, String, String, String)> = Vec::new();
    for project in &snapshot.projects {
        for worktree in project.worktrees() {
            let where_label = escape_for_display(&format!(
                "{}/{}",
                project.name.as_str(),
                worktree.name.as_str()
            ));
            for terminal in worktree.terminals() {
                let Some(key) = terminal.key() else {
                    continue;
                };
                let key_str = format_key(key);
                let status = terminal_status(terminal);
                let label = terminal_label(terminal, snapshot.names.get(&terminal.id));
                entries.push((
                    key_str,
                    status.to_owned(),
                    where_label.clone(),
                    escape_for_display(&label),
                ));
            }
        }
    }
    let key_width = entries.iter().map(|(k, ..)| k.len()).max().unwrap_or(0);
    let status_width = entries.iter().map(|(_, s, ..)| s.len()).max().unwrap_or(0);
    let where_width = entries
        .iter()
        .map(|(_, _, w, _)| w.len())
        .max()
        .unwrap_or(0);
    entries
        .into_iter()
        .map(|(key, status, where_label, label)| {
            format!(
                "{key:<key_width$}  {status:<status_width$}  {where_label:<where_width$}  {label}"
            )
        })
        .collect()
}

fn terminal_status(terminal: &Terminal) -> &'static str {
    match &terminal.found {
        Found::Running { .. } => "running",
        Found::Ended { .. } => "ended",
        Found::Unlisted(_) => "unlisted",
        Found::Sleeping { .. } => "sleeping",
        Found::Lost => "lost",
        Found::Looking => "looking",
    }
}

fn terminal_label(terminal: &Terminal, name: Option<&String>) -> String {
    if let Some(name) = name {
        return name.clone();
    }
    match &terminal.found {
        Found::Running {
            command: Some(command),
            ..
        } => command.as_str().to_owned(),
        Found::Running {
            titled: Some(titled),
            ..
        }
        | Found::Ended {
            titled: Some(titled),
            ..
        } => titled.topic.as_ref().map_or_else(
            || terminal.cwd.as_str().to_owned(),
            |t| t.as_str().to_owned(),
        ),
        _ => terminal.cwd.as_str().to_owned(),
    }
}

async fn run_list(daemon: &Shared, on: Option<&Destination>) -> Result<(), String> {
    let snapshot = snapshot_for(daemon, on).await?;
    let mut stdout = io::stdout().lock();
    for line in list_rows(&snapshot) {
        writeln!(stdout, "{line}").map_err(|error| format!("writing output failed: {error}"))?;
    }
    Ok(())
}

async fn run_open(
    daemon: &Shared,
    placement: Placement,
    to: Option<Named>,
    name: Option<&str>,
    dir: Option<&Path>,
    on: Option<&Destination>,
    command: &[String],
) -> Result<(), String> {
    let snapshot = snapshot_for(daemon, on).await?;
    let (worktree, beside_terminal) = resolve_open_target(&snapshot.projects, to, dir, on)?;
    let opens = if command.is_empty() {
        Opens::Shell
    } else {
        Opens::Command(Argv::parse(command.to_vec())?)
    };
    let request = OpenTerminalRequest {
        on: on_api(on),
        worktree: worktree.get(),
        placement: placement.into(),
        beside_terminal: if placement == Placement::Tab {
            None
        } else {
            beside_terminal.map(Into::into)
        },
        opens: Some(opens.to_api()),
        name: name.map(str::to_owned),
        ask: None,
    };
    let response = daemon
        .open_terminal(daemon::ASKING, request)
        .await
        .map_err(|error| error.said(None))?;
    let terminal = response
        .terminal
        .as_ref()
        .ok_or_else(|| "luned returned no terminal key".to_owned())?;
    let key = TerminalKey::of(terminal)?;
    writeln!(io::stdout().lock(), "{}", format_key(key))
        .map_err(|error| format!("terminal opened, writing its key failed: {error}"))
}

async fn resolve_target_key(
    daemon: &Shared,
    named: Named,
    on: Option<&Destination>,
) -> Result<TerminalKey, String> {
    let snapshot = snapshot_for(daemon, on).await?;
    let resolved = resolve_terminal(&snapshot.projects, named)?;
    assert!(named.names(resolved.key));
    Ok(resolved.key)
}

async fn resolve_default_target_key(
    daemon: &Shared,
    target: Option<Named>,
    on: Option<&Destination>,
) -> Result<TerminalKey, String> {
    let named = default_target(target, on)?;
    if on.is_some() {
        assert!(target.is_some());
    }
    if let Some(explicit) = target {
        assert_eq!(named, explicit);
    }
    resolve_target_key(daemon, named, on).await
}

async fn run_close(
    daemon: &Shared,
    target: Option<Named>,
    on: Option<&Destination>,
) -> Result<(), String> {
    let key = resolve_default_target_key(daemon, target, on).await?;
    let request = ChangeProjectsRequest {
        on: on_api(on),
        change: Some(Change::CloseView(CloseView {
            terminal: Some(key.into()),
            view: None,
        })),
    };
    daemon
        .change_projects(daemon::ASKING, request)
        .await
        .map_err(|error| error.said(None))?;
    Ok(())
}

async fn run_rename(
    daemon: &Shared,
    name: &str,
    target: Option<Named>,
    on: Option<&Destination>,
) -> Result<(), String> {
    let key = resolve_default_target_key(daemon, target, on).await?;
    let to_name = if name.trim().is_empty() {
        None
    } else {
        Some(name.to_owned())
    };
    let request = ChangeProjectsRequest {
        on: on_api(on),
        change: Some(Change::RenameByKey(RenameByKey {
            terminal: Some(key.into()),
            to: to_name,
        })),
    };
    daemon
        .change_projects(daemon::ASKING, request)
        .await
        .map_err(|error| error.said(None))?;
    Ok(())
}

async fn run_focus(
    daemon: &Shared,
    target: Option<Named>,
    on: Option<&Destination>,
) -> Result<(), String> {
    let key = resolve_default_target_key(daemon, target, on).await?;
    let request = FocusViewRequest {
        on: on_api(on),
        terminal: Some(key.into()),
    };
    daemon
        .focus_view(daemon::ASKING, request)
        .await
        .map_err(|error| error.said(None))?;
    Ok(())
}

async fn run_send(
    daemon: &Shared,
    text: Option<&str>,
    target: Option<Named>,
    enter: bool,
    keys: &[String],
    on: Option<&Destination>,
) -> Result<(), String> {
    let named = default_target(target, on)?;
    let stdin_text = if text.is_none() && keys.is_empty() && !enter && !io::stdin().is_terminal() {
        Some(read_input(io::stdin().lock())?)
    } else {
        None
    };
    let pressed = build_pressed(text.or(stdin_text.as_deref()), keys, enter)?;
    let key = resolve_target_key(daemon, named, on).await?;
    let request = SendInputRequest {
        on: on_api(on),
        terminal: Some(key.into()),
        pressed,
    };
    daemon
        .send_input(daemon::ASKING, request)
        .await
        .map_err(|error| error.said(None))?;
    Ok(())
}

async fn run_read(
    daemon: &Shared,
    target: Option<Named>,
    full: bool,
    on: Option<&Destination>,
) -> Result<(), String> {
    let key = resolve_default_target_key(daemon, target, on).await?;
    let dumped = if full {
        mux::Dumped::Text
    } else {
        mux::Dumped::Screen
    };
    let request = DumpTerminalRequest {
        on: on_api(on),
        terminal: Some(key.into()),
        dumped: dumped.into(),
    };
    let response = daemon
        .dump_terminal(daemon::ASKING, request)
        .await
        .map_err(|error| error.said(None))?;
    let mut stdout = io::stdout().lock();
    stdout
        .write_all(response.text.as_bytes())
        .map_err(|error| format!("writing output failed: {error}"))?;
    if !response.text.ends_with('\n') {
        stdout
            .write_all(b"\n")
            .map_err(|error| format!("writing output failed: {error}"))?;
    }
    stdout
        .flush()
        .map_err(|error| format!("flushing output failed: {error}"))?;
    Ok(())
}

fn read_input(input: impl io::Read) -> Result<String, String> {
    let mut bytes = Vec::new();
    input
        .take(luned::ANSWER_BYTES_MAX as u64 + 1)
        .read_to_end(&mut bytes)
        .map_err(|error| format!("reading stdin failed: {error}"))?;
    if bytes.len() > luned::ANSWER_BYTES_MAX {
        return Err(format!(
            "input payload is over {} bytes",
            luned::ANSWER_BYTES_MAX
        ));
    }
    String::from_utf8(bytes).map_err(|error| format!("stdin is not UTF-8: {error}"))
}

pub(crate) fn build_pressed(
    text: Option<&str>,
    keys: &[String],
    enter: bool,
) -> Result<Vec<mux::Pressed>, String> {
    let text = text.filter(|text| !text.is_empty());
    let count = keys.len() + usize::from(text.is_some()) + usize::from(enter);
    if count == 0 {
        return Err("nothing to send: pass text, `--key <KEY>`, or `--enter`".to_owned());
    }
    if count > SEND_PRESSES_MAX {
        return Err(format!(
            "too many input events ({count}): maximum is {SEND_PRESSES_MAX}"
        ));
    }
    let mut pressed = Vec::with_capacity(count);
    let mut payload_bytes = text.map_or(0, str::len);
    if let Some(text) = text {
        pressed.push(mux::Pressed {
            event: Some(mux::pressed::Event::Paste(mux::Paste {
                text: text.to_owned(),
            })),
        });
    }
    for key_spec in keys {
        let key = parse_key(key_spec)?;
        payload_bytes += key.text.len();
        pressed.push(mux::Pressed {
            event: Some(mux::pressed::Event::Key(key)),
        });
    }
    if enter {
        pressed.push(mux::Pressed {
            event: Some(mux::pressed::Event::Key(named_key(
                mux::Named::Enter,
                mux::Modifiers::default(),
            ))),
        });
    }
    if payload_bytes > luned::ANSWER_BYTES_MAX {
        return Err(format!(
            "input payload is {payload_bytes} bytes, over the {} byte limit",
            luned::ANSWER_BYTES_MAX
        ));
    }
    assert_eq!(pressed.len(), count);
    Ok(pressed)
}

fn named_key(named: mux::Named, modifiers: mux::Modifiers) -> mux::Key {
    mux::Key {
        press: mux::Press::Down.into(),
        modifiers: Some(modifiers),
        key: Some(mux::key::Key::Named(named.into())),
        text: String::new(),
    }
}

fn parse_key(spec: &str) -> Result<mux::Key, String> {
    let trimmed = spec.trim();
    if trimmed.is_empty() {
        return Err("key name is empty".to_owned());
    }
    if trimmed.len() > CHORD_BYTES_MAX {
        return Err(format!("a key chord exceeds {CHORD_BYTES_MAX} bytes"));
    }
    let parts: Vec<&str> = if trimmed.contains('+') {
        trimmed.split('+').collect()
    } else if trimmed.contains('-') && trimmed.len() > 1 {
        trimmed.split('-').collect()
    } else {
        vec![trimmed]
    };
    let (base_raw, mod_parts) = parts
        .split_last()
        .ok_or_else(|| format!("unknown key {spec:?}"))?;
    let mut modifiers = mux::Modifiers::default();
    for modifier in mod_parts {
        match modifier.trim().to_ascii_lowercase().as_str() {
            "ctrl" | "control" | "c" => modifiers.ctrl = true,
            "alt" | "meta" | "opt" | "option" | "m" => modifiers.alt = true,
            "shift" | "s" => modifiers.shift = true,
            "super" | "cmd" | "command" | "win" => modifiers.super_key = true,
            other => {
                return Err(format!("unknown key modifier {other:?} in {spec:?}"));
            }
        }
    }
    let base = base_raw.trim();
    if let Some(named) = parse_named_key(base) {
        return Ok(named_key(named, modifiers));
    }
    if base.eq_ignore_ascii_case("space") {
        let text = if modifiers.ctrl || modifiers.alt || modifiers.super_key {
            String::new()
        } else {
            " ".to_owned()
        };
        return Ok(mux::Key {
            press: mux::Press::Down.into(),
            modifiers: Some(modifiers),
            key: Some(mux::key::Key::Character(' ' as u32)),
            text,
        });
    }
    let mut chars = base.chars();
    if let (Some(ch), None) = (chars.next(), chars.next())
        && !ch.is_control()
    {
        let lowered = if modifiers.ctrl || modifiers.alt || modifiers.super_key {
            ch.to_ascii_lowercase()
        } else {
            ch
        };
        let text = if modifiers.ctrl || modifiers.alt || modifiers.super_key {
            String::new()
        } else if modifiers.shift {
            lowered.to_ascii_uppercase().to_string()
        } else {
            lowered.to_string()
        };
        return Ok(mux::Key {
            press: mux::Press::Down.into(),
            modifiers: Some(modifiers),
            key: Some(mux::key::Key::Character(lowered as u32)),
            text,
        });
    }
    Err(format!("unknown key {spec:?}"))
}

fn parse_named_key(name: &str) -> Option<mux::Named> {
    match name.to_ascii_lowercase().as_str() {
        "enter" | "return" | "cr" => Some(mux::Named::Enter),
        "tab" => Some(mux::Named::Tab),
        "backspace" | "bs" => Some(mux::Named::Backspace),
        "escape" | "esc" => Some(mux::Named::Escape),
        "insert" | "ins" => Some(mux::Named::Insert),
        "delete" | "del" => Some(mux::Named::Delete),
        "home" => Some(mux::Named::Home),
        "end" => Some(mux::Named::End),
        "pageup" | "pgup" | "page_up" => Some(mux::Named::PageUp),
        "pagedown" | "pgdn" | "page_down" => Some(mux::Named::PageDown),
        "up" | "arrowup" => Some(mux::Named::Up),
        "down" | "arrowdown" => Some(mux::Named::Down),
        "left" | "arrowleft" => Some(mux::Named::Left),
        "right" | "arrowright" => Some(mux::Named::Right),
        "f1" => Some(mux::Named::F1),
        "f2" => Some(mux::Named::F2),
        "f3" => Some(mux::Named::F3),
        "f4" => Some(mux::Named::F4),
        "f5" => Some(mux::Named::F5),
        "f6" => Some(mux::Named::F6),
        "f7" => Some(mux::Named::F7),
        "f8" => Some(mux::Named::F8),
        "f9" => Some(mux::Named::F9),
        "f10" => Some(mux::Named::F10),
        "f11" => Some(mux::Named::F11),
        "f12" => Some(mux::Named::F12),
        _ => None,
    }
}

#[cfg(test)]
mod tests {
    use std::num::NonZeroU32;

    use clap::{CommandFactory as _, Parser as _, error::ErrorKind};
    use lune_domain::mux::OwnMade;
    use lune_domain::projects::{ProjectId, ProjectName, Seen};
    use lune_domain::rows::{Holds, Told, Worktree};
    use lune_protocol::said::Said;

    use super::*;

    #[derive(clap::Parser)]
    struct TestTermCli {
        #[command(subcommand)]
        action: Action,
    }

    fn sample_projects(key: TerminalKey) -> Vec<Project> {
        let dir = Dir::parse("/tmp/demo").expect("valid dir");
        let worktree = Worktree {
            id: WorktreeId::of(10).expect("non-zero worktree"),
            name: Said::new("main".to_owned()).expect("valid name"),
            folder: dir.clone(),
            tab: 0,
            views: vec![rows::View::Terminal(Box::new(Terminal {
                ship_log: false,
                id: ViewId::of(20).expect("non-zero view"),
                name: None,
                cwd: dir.clone(),
                found: Found::Running {
                    key,
                    command: Some(Said::new("fish".to_owned()).expect("valid command")),
                    titled: None,
                    told: Told::Unhooked,
                },
                orchestrator: None,
                ask: None,
            }))],
            used: None,
            seen: Seen::Missing,
            arranged: None,
            flow: None,
        };
        vec![Project {
            id: ProjectId::of(1).expect("non-zero project"),
            name: ProjectName::parse("demo").expect("valid project name"),
            dir,
            holds: Holds::Folder(worktree),
        }]
    }

    #[test]
    fn parses_named_and_modified_keys() {
        let enter = parse_key("Enter").expect("Enter parses");
        assert_eq!(
            enter.key,
            Some(mux::key::Key::Named(mux::Named::Enter.into()))
        );
        assert_eq!(enter.modifiers, Some(mux::Modifiers::default()));

        let esc = parse_key("esc").expect("esc parses");
        assert_eq!(
            esc.key,
            Some(mux::key::Key::Named(mux::Named::Escape.into()))
        );

        let ctrl_c = parse_key("Ctrl+C").expect("Ctrl+C parses");
        assert_eq!(ctrl_c.key, Some(mux::key::Key::Character('c' as u32)));
        assert_eq!(
            ctrl_c.modifiers,
            Some(mux::Modifiers {
                ctrl: true,
                ..mux::Modifiers::default()
            })
        );
        assert_eq!(ctrl_c.text, "");

        let shift_tab = parse_key("Shift+Tab").expect("Shift+Tab parses");
        assert_eq!(
            shift_tab.key,
            Some(mux::key::Key::Named(mux::Named::Tab.into()))
        );
        assert_eq!(
            shift_tab.modifiers,
            Some(mux::Modifiers {
                shift: true,
                ..mux::Modifiers::default()
            })
        );

        let up = parse_key("Up").expect("Up parses");
        assert_eq!(up.key, Some(mux::key::Key::Named(mux::Named::Up.into())));

        assert!(parse_key("NotAKey").is_err());
        assert!(parse_key("Bogus+C").is_err());
    }

    #[test]
    fn build_pressed_enforces_non_empty_and_payload_limit() {
        assert!(build_pressed(None, &[], false).is_err());

        let events = build_pressed(Some("SELECT 1;"), &[], true).expect("valid send");
        assert_eq!(events.len(), 2);
        assert!(matches!(
            events[0].event,
            Some(mux::pressed::Event::Paste(mux::Paste { ref text })) if text == "SELECT 1;"
        ));
        assert!(matches!(
            events[1].event,
            Some(mux::pressed::Event::Key(mux::Key {
                key: Some(mux::key::Key::Named(n)),
                ..
            })) if n == i32::from(mux::Named::Enter)
        ));

        let oversized = "x".repeat(luned::ANSWER_BYTES_MAX + 1);
        assert!(build_pressed(Some(&oversized), &[], false).is_err());
    }

    #[test]
    fn input_limits_include_key_text_and_stop_reading_at_the_first_excess_byte() {
        let full = "a".repeat(luned::ANSWER_BYTES_MAX);
        assert_eq!(read_input(full.as_bytes()).unwrap(), full);
        let mut excess = io::Cursor::new(vec![b'a'; luned::ANSWER_BYTES_MAX + 10]);
        assert!(read_input(&mut excess).is_err());
        assert_eq!(excess.position(), luned::ANSWER_BYTES_MAX as u64 + 1);
        assert!(build_pressed(Some(&full), &["x".to_owned()], false).is_err());
        assert!(build_pressed(Some(&full), &[], true).is_ok());
        let keys = vec!["Tab".to_owned(); SEND_PRESSES_MAX];
        assert!(build_pressed(None, &keys, false).is_ok());
        assert!(build_pressed(None, &keys, true).is_err());
    }

    #[test]
    fn remote_directories_are_absolute_and_cannot_escape_a_worktree() {
        let key = TerminalKey {
            id: NonZeroU32::MIN,
            made: OwnMade::from_nanos(42),
        };
        let projects = sample_projects(key);
        let remote = |path: &str| resolve_worktree_by_dir(&projects, Path::new(path), true);
        assert_eq!(remote("/tmp/demo/src").unwrap().get(), 10);
        assert!(remote("/tmp/demo/../other").is_err());
        assert!(remote("src").is_err());
        assert!(remote("/tmp/demolition").is_err());
    }

    #[test]
    fn resolve_terminal_matches_id_or_exact_key_and_rejects_stale_key() {
        let key = TerminalKey {
            id: NonZeroU32::new(7).expect("non-zero"),
            made: OwnMade::from_nanos(1_765_000_000),
        };
        let projects = sample_projects(key);

        let by_id = resolve_terminal(&projects, Named::Id(key.id)).expect("resolves by id");
        assert_eq!(by_id.key, key);
        assert_eq!(by_id.worktree, WorktreeId::of(10).expect("non-zero"));

        let by_key = resolve_terminal(&projects, Named::Key(key)).expect("resolves by exact key");
        assert_eq!(by_key.key, key);

        let stale = TerminalKey {
            id: key.id,
            made: OwnMade::from_nanos(999),
        };
        let err = resolve_terminal(&projects, Named::Key(stale))
            .err()
            .expect("stale key must fail");
        assert!(err.contains("stale"), "{err}");

        let unknown = Named::Id(NonZeroU32::new(99).expect("non-zero"));
        let err = resolve_terminal(&projects, unknown)
            .err()
            .expect("unknown id must fail");
        assert!(err.contains("99"), "{err}");
    }

    #[test]
    fn list_rows_formats_key_status_worktree_and_name() {
        let key = TerminalKey {
            id: NonZeroU32::new(3).expect("non-zero"),
            made: OwnMade::from_nanos(42),
        };
        let projects = sample_projects(key);
        let mut names = HashMap::new();
        names.insert(ViewId::of(20).expect("non-zero"), "tests".to_owned());
        let mut snapshot = Snapshot { projects, names };
        let rows = list_rows(&snapshot);
        assert_eq!(rows, vec!["3@42  running  demo/main  tests"]);
        snapshot
            .names
            .insert(ViewId::of(20).unwrap(), "a\n\x1b[31m".to_owned());
        assert_eq!(
            list_rows(&snapshot),
            vec![r"3@42  running  demo/main  a\x0a\x1b[31m"]
        );
    }

    #[test]
    fn cli_parses_remote_flag_and_validates_command_definition() {
        TestTermCli::command().debug_assert();

        let cases: &[&[&str]] = &[
            &["term", "list", "--on", "box"],
            &["term", "new", "--on", "box"],
            &["term", "split", "--on", "box"],
            &["term", "close", "1", "--on", "box"],
            &["term", "rename", "dev", "--to", "1", "--on", "box"],
            &["term", "focus", "1", "--on", "box"],
            &["term", "send", "hi", "--to", "1", "--on", "box"],
            &["term", "read", "1", "--on", "box"],
        ];

        for args in cases {
            let parsed = TestTermCli::try_parse_from(*args)
                .unwrap_or_else(|error| panic!("failed to parse {args:?}: {error}"));
            let on = match &parsed.action {
                Action::List { remote }
                | Action::New { remote, .. }
                | Action::Split { remote, .. }
                | Action::Close { remote, .. }
                | Action::Rename { remote, .. }
                | Action::Focus { remote, .. }
                | Action::Send { remote, .. }
                | Action::Read { remote, .. } => remote.on.as_ref().map(Destination::as_str),
            };
            assert_eq!(on, Some("box"), "args: {args:?}");
        }
    }

    #[test]
    fn cli_parses_positional_target_and_to_flag_and_rejects_conflicts() {
        let id_7 = Named::Id(NonZeroU32::new(7).expect("non-zero"));
        let key_9 = Named::Key(TerminalKey {
            id: NonZeroU32::new(9).expect("non-zero"),
            made: OwnMade::from_nanos(42),
        });

        let check_resolved = |args: &[&str], expected: Option<Named>| {
            let parsed = TestTermCli::try_parse_from(args)
                .unwrap_or_else(|error| panic!("failed to parse {args:?}: {error}"));
            let resolved = match &parsed.action {
                Action::Close { target, .. }
                | Action::Focus { target, .. }
                | Action::Read { target, .. } => target.resolved(),
                _ => panic!("unexpected action for {args:?}"),
            };
            assert_eq!(resolved, expected, "args: {args:?}");
        };

        for subcommand in ["close", "focus", "read"] {
            check_resolved(&["term", subcommand], None);
            check_resolved(&["term", subcommand, "7"], Some(id_7));
            check_resolved(&["term", subcommand, "--to", "9@42"], Some(key_9));

            for conflicting in [
                ["term", subcommand, "7", "--to", "9@42"],
                ["term", subcommand, "--to", "9@42", "7"],
            ] {
                let Err(error) = TestTermCli::try_parse_from(conflicting) else {
                    panic!("{subcommand} should reject conflicting args {conflicting:?}");
                };
                assert_eq!(error.kind(), ErrorKind::ArgumentConflict);
            }
        }
    }

    #[test]
    #[should_panic(expected = "assertion failed")]
    fn target_args_resolved_panics_when_both_target_and_to_are_set() {
        let target = TargetArgs {
            target: Some(Named::Id(NonZeroU32::new(7).expect("non-zero"))),
            to: Some(Named::Id(NonZeroU32::new(9).expect("non-zero"))),
        };
        let _ = target.resolved();
    }

    #[test]
    fn cli_enforces_split_dir_and_to_conflict() {
        let parsed_dir = TestTermCli::try_parse_from(["term", "split", "--dir", "/tmp/demo"])
            .expect("split --dir parses");
        assert!(matches!(
            parsed_dir.action,
            Action::Split {
                dir: Some(ref dir),
                to: None,
                ..
            } if dir == Path::new("/tmp/demo")
        ));

        let parsed_to = TestTermCli::try_parse_from(["term", "split", "--to", "3", "--down"])
            .expect("split --to parses");
        assert!(matches!(
            parsed_to.action,
            Action::Split {
                down: true,
                to: Some(Named::Id(id)),
                dir: None,
                ..
            } if id.get() == 3
        ));

        let Err(error) =
            TestTermCli::try_parse_from(["term", "split", "--dir", "/tmp/demo", "--to", "3"])
        else {
            panic!("split should reject both --dir and --to");
        };
        assert_eq!(error.kind(), ErrorKind::ArgumentConflict);
    }
}

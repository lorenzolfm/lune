use std::borrow::Cow;
use std::cell::Cell;
use std::cmp::Reverse;
use std::collections::{HashMap, HashSet};
use std::fmt;
use std::path::Path;
use std::sync::Arc;
use std::time::{Duration, Instant, SystemTime};

use crossterm::event::{KeyCode, KeyEvent, KeyEventKind, KeyModifiers};
use lune_domain::agent::FlowHarness;
use lune_domain::flows::{
    self, FlowMode, FlowSpec, FlowTitle, ReviewSkills, ShipReviewSkills, SkillName,
};
use lune_domain::mux::TerminalKey;
use lune_domain::names::SessionName;
use lune_domain::projects::{
    self, Argv, Dir, Name, Opens, OwnedFolder, ProjectId, ProjectName, Used, WorktreeId,
};
use lune_domain::rows::Unopened;
use lune_protocol::diff::RelativePath;
use lune_protocol::github::NameWithOwner;
use lune_protocol::program_resume::escape_for_display;
use lune_protocol::said::Said;
use ratatui::buffer::Buffer;
use ratatui::layout::{Margin, Rect};
use ratatui::style::{Modifier, Style};
use ratatui::text::{Line, Span};
use unicode_width::UnicodeWidthStr;

use luned::Destination;
use luned::files::{
    FILE_PREVIEW_BYTES_MAX, FileBody, ListedWorktreeFiles, ReadFileContent, WORKTREE_FILES_MAX,
};
use luned::keys::SingleKeyShortcuts;
use luned::links::{self, Branch, Work, WorkFrom};
use luned::mux::own::frames::{SIDE_MAX, Side, Size};
use luned::program::{self, Cancel, Wanted};
use luned::prunes;
use luned::quick_commands::{
    CheckoutConfig, CheckoutFile, LoadedQuickCommands, PromptCommand, QuickCommand,
    QuickCommandKind, QuickCommandMode, QuickCommandPlace, QuickCommandTrustStore,
};
use luned::rebases::{Rebased, Unrebased};
use luned::repositories::{self, GitHubRepository, NewFolder, Repository};
use luned::screens::{self, ScreenDump};
use luned::sessions::{SessionMatch, SessionScope, SessionSummary, SessionsPage};
use luned::source_control::FileState;
use luned::transcripts::SessionId;

use crate::actions::{self, Action, Domain, Pasted, Shortcut, Spec};
use crate::agents;
use crate::alerts::Doing;
use crate::attached;
use crate::cadence::Cadence;
use crate::checks;
use crate::close::{self, Act, Plan};
use crate::file_view;
use crate::flow::FlowStart;
use crate::fuzzy::{Fuzzy, Score, SingleLine, Typos};
use crate::host::{Event, Events, no_service};
use crate::issue;
use crate::machines::Machine;
use crate::menu::{
    self, Chain, ChainOffer, ChainTarget, Context, Done, Focus, Hint, MenuId, Origin, PanelSize,
    ProjectPurpose, ProjectQuery, Prompt, Prompted, Pull, PullTarget, Pulls, QueryKey, Ran,
    SkillKeyed, SkillsChain, StartWait, Swept, TYPED_BYTES_MAX, Wait, WaitPruned, WaitingMenu,
    WaitingWants, WorktreeTarget,
};
use crate::moonlight;
use crate::pairing::{DEVICES_MAX, DeviceId, DeviceRevokeState, ListedDevice};
use crate::printed::Printed;
use crate::projected::{self, Projected};
use crate::reach::{self, Luned};
use crate::run_cli;
use crate::screen;
use crate::sidebar::{
    self, ACCENT, ERROR, Finder, Fit, Keep, Listed, Mark, NAME, Place, ProjectRow, SpinnerFrame,
    TerminalPlace, ViewKey, ViewPlace, WaitFull, WaitSlot, WorktreePlace,
};
use crate::skills;
use crate::spots::{Drawn, Spots};
use crate::worktrees::Folder;

const TITLE: &str = "lune";

const HISTORY_LIMIT: u32 = 100;

const HISTORY_PREVIEW_SCROLL_STEP: usize = 4;

const SESSIONS_DEBOUNCE: Duration = Duration::from_millis(150);

const PREVIEW_DELAY: Duration = Duration::from_millis(200);

const PEEKS_MAX: usize = 32;

const PEEK_LINES_MAX: usize = 200;

const _: () = assert!(PEEK_LINES_MAX <= SIDE_MAX as usize);

const INPUT_HEIGHT: u16 = 3;

const MIN_RESULTS: u16 = 3;

const MIN_HALF: u16 = 26;

const MIN_ACTION: usize = 12;

const UNOPENED: &str = "not open";

const HERE: &str = " here";

const NO_PROJECTS: &str = "no project, and no clone wt made: type a folder's path to make one";

const BORDER_LINES: u16 = 2;

const HELP_LINES: u16 = 1;

const PALETTE_ROWS: u16 = 16;

const PALETTE_HEIGHT: u16 = BORDER_LINES + PALETTE_ROWS + BORDER_LINES + INPUT_HEIGHT + HELP_LINES;

const PICKER_WIDTH_MIN: u16 = 64;

const PALETTE_WIDTH_MIN: u16 = 64;

const PALETTE_WIDTH_MAX: u16 = 108;

const _: () = assert!(PICKER_WIDTH_MIN >= MIN_HALF * 2 + BORDER_LINES);

const _: () = assert!(PALETTE_WIDTH_MIN <= PALETTE_WIDTH_MAX);

const _: () = assert!(PALETTE_ROWS + BORDER_LINES >= MIN_RESULTS);

#[derive(Debug, Default)]
pub struct Listing {
    pub here: Option<Here>,
    pub shown: Option<(Machine, WorktreePlace)>,
    pub local: Runs,
    pub remotes: Vec<(Destination, Runs)>,
    pub shelves: Vec<Shelved>,
    pub away: Option<String>,
    pub this: String,
}

impl Listing {
    fn shelved(&self, on: &Machine) -> Option<&Shelved> {
        self.shelves.iter().find(|shelved| shelved.on == *on)
    }

    fn housed(&self, on: &Machine, project: ProjectId) -> Option<&Housed> {
        let projects = &self.shelved(on)?.projects;
        projects
            .iter()
            .find(|housed| housed.project.id() == project)
    }

    fn sessions_on<'a>(&'a self, aim: &'a Machine) -> &'a Machine {
        self.shown.as_ref().map_or(aim, |(on, _)| on)
    }

    fn machines(&self) -> Vec<Machine> {
        let remotes = self.remotes.iter();
        let remotes = remotes.map(|(destination, _)| Machine::Remote(destination.clone()));
        std::iter::once(Machine::Local).chain(remotes).collect()
    }

    fn machine_after(&self, on: &Machine) -> Option<Machine> {
        let machines = self.machines();
        let at = machines.iter().position(|machine| machine == on);
        let next = at.map_or(0, |at| (at + 1) % machines.len());
        machines.into_iter().nth(next).filter(|next| next != on)
    }

    fn session_scopes_on(&self, on: &Machine) -> Vec<SessionScope> {
        let shown = self.shown.as_ref().filter(|(at, _)| at == on);
        let housed = shown.and_then(|(at, place)| self.housed(at, place.project.id()));
        let worktree = shown.zip(housed).and_then(|((_, place), housed)| {
            let mut worktrees = housed.worktrees().iter();
            worktrees.find(|worktree| worktree.id == place.worktree)
        });
        let workspace = worktree.map(|worktree| SessionScope::Workspace(worktree.folder.clone()));
        let project = housed.map(|housed| SessionScope::Project(housed.dir.clone()));
        let scopes: Vec<SessionScope> = workspace
            .into_iter()
            .chain(project)
            .chain([SessionScope::All])
            .collect();
        assert!((1..=3).contains(&scopes.len()));
        scopes
    }
}

const UNREACHED_DETAIL_CHARS_MAX: usize = 512;
const _: () = assert!(UNREACHED_DETAIL_CHARS_MAX > 1);

fn sanitize_unreached_text(raw: &str) -> Option<String> {
    let mut cleaned = String::new();
    let mut pending_space = false;
    let mut count = 0usize;
    let mut truncated = false;
    for ch in raw.chars() {
        if ch.is_control() || ch.is_whitespace() {
            if count > 0 {
                pending_space = true;
            }
            continue;
        }
        if pending_space {
            if count == UNREACHED_DETAIL_CHARS_MAX {
                truncated = true;
                break;
            }
            cleaned.push(' ');
            count += 1;
            pending_space = false;
        }
        if count == UNREACHED_DETAIL_CHARS_MAX {
            truncated = true;
            break;
        }
        cleaned.push(ch);
        count += 1;
    }
    if truncated {
        let popped = cleaned.pop();
        assert!(popped.is_some());
        cleaned.push('…');
    }
    if cleaned.is_empty() {
        return None;
    }
    assert!(!cleaned.chars().any(char::is_control));
    assert!(cleaned.chars().count() <= UNREACHED_DETAIL_CHARS_MAX);
    Some(cleaned)
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum UnreachedReason {
    LocalDaemon,
    Unreachable,
    NoLuneThere,
    LuneFailed,
    SshEnded,
    SshUnstarted,
    LoginPrints,
    Silent,
    Lost,
    Unwatched,
    Incompatible,
    Other,
}

impl UnreachedReason {
    #[must_use]
    pub const fn word(self) -> &'static str {
        match self {
            UnreachedReason::LocalDaemon | UnreachedReason::Unreachable => "unreachable",
            UnreachedReason::NoLuneThere => "no lune there",
            UnreachedReason::LuneFailed => "lune there failed",
            UnreachedReason::SshEnded => "ssh ended",
            UnreachedReason::SshUnstarted => "ssh did not start",
            UnreachedReason::LoginPrints => "its login prints",
            UnreachedReason::Silent => "no answer",
            UnreachedReason::Lost => "lost",
            UnreachedReason::Unwatched => "not watched",
            UnreachedReason::Incompatible => "incompatible",
            UnreachedReason::Other => "unreached",
        }
    }

    #[must_use]
    pub const fn recovery_hint(self) -> &'static str {
        match self {
            UnreachedReason::LocalDaemon => {
                "Check that the local luned daemon is running and reachable, then press Ctrl+r to retry."
            }
            UnreachedReason::Unreachable => {
                "Check network connectivity, SSH config, and authentication, then press Ctrl+r to retry."
            }
            UnreachedReason::NoLuneThere => {
                "Install lune on the remote host and ensure it is on PATH for non-interactive SSH."
            }
            UnreachedReason::LuneFailed => {
                "Inspect the remote lune daemon log and verify lune starts cleanly over SSH."
            }
            UnreachedReason::SshEnded => {
                "Test connecting with ssh directly to inspect the exit error, then press Ctrl+r to retry."
            }
            UnreachedReason::SshUnstarted => {
                "Ensure the ssh binary is installed and available on PATH on this machine."
            }
            UnreachedReason::LoginPrints => {
                "Silence shell startup output for non-interactive SSH logins (.bashrc, .zshrc, or .profile)."
            }
            UnreachedReason::Silent => {
                "Verify the remote host responds to SSH and that luned is not blocked or hanging."
            }
            UnreachedReason::Lost => {
                "Connection dropped; check the network or remote host and press Ctrl+r to reconnect."
            }
            UnreachedReason::Unwatched => {
                "The remote daemon is not reporting snapshots; restart luned on the remote host or press Ctrl+r."
            }
            UnreachedReason::Incompatible => {
                "Update lune on this machine or the remote host so both run compatible versions."
            }
            UnreachedReason::Other => {
                "Check the remote host status and press Ctrl+r to retry connecting."
            }
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct UnreachedDetail {
    reason: UnreachedReason,
    why: Option<String>,
    ssh_said: Option<String>,
}

impl UnreachedDetail {
    #[must_use]
    pub fn new(reason: UnreachedReason, why: &str, ssh_said: Option<&str>) -> Self {
        Self {
            reason,
            why: sanitize_unreached_text(why),
            ssh_said: ssh_said.and_then(sanitize_unreached_text),
        }
    }

    #[must_use]
    pub const fn reason(&self) -> UnreachedReason {
        self.reason
    }

    #[must_use]
    pub fn why(&self) -> Option<&str> {
        self.why.as_deref()
    }

    #[must_use]
    pub fn ssh_said(&self) -> Option<&str> {
        self.ssh_said.as_deref()
    }
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub enum MachineReach {
    #[default]
    Reachable,
    Reaching,
    Reconnecting,
    Here,
    Unreached(Box<UnreachedDetail>),
}

const _: () = assert!(std::mem::size_of::<MachineReach>() <= 16);

impl MachineReach {
    #[must_use]
    pub fn unreached(reason: UnreachedReason, why: &str, ssh_said: Option<&str>) -> Self {
        Self::Unreached(Box::new(UnreachedDetail::new(reason, why, ssh_said)))
    }

    #[must_use]
    pub fn away_word(&self) -> Option<&'static str> {
        match self {
            MachineReach::Reachable => None,
            MachineReach::Reaching => Some("reaching…"),
            MachineReach::Reconnecting => Some("reconnecting…"),
            MachineReach::Here => Some("this machine"),
            MachineReach::Unreached(detail) => Some(detail.reason().word()),
        }
    }

    #[must_use]
    pub fn is_away(&self) -> bool {
        self.away_word().is_some()
    }

    #[must_use]
    pub fn can_reconnect(&self) -> bool {
        matches!(self, MachineReach::Unreached(_))
    }

    #[must_use]
    pub fn is_reconnecting(&self) -> bool {
        matches!(self, MachineReach::Reconnecting)
    }

    fn badge(&self) -> (&'static str, Style) {
        match self {
            MachineReach::Reachable => ("reachable", Style::new().fg(moonlight::GREEN)),
            MachineReach::Reaching => ("reaching…", Style::new().fg(moonlight::YELLOW)),
            MachineReach::Reconnecting => ("reconnecting…", Style::new().fg(moonlight::YELLOW)),
            MachineReach::Here => ("this machine", Style::new().fg(moonlight::MUTE)),
            MachineReach::Unreached(detail) => (detail.reason().word(), Style::new().fg(ERROR)),
        }
    }
}

#[derive(Clone, Debug)]
pub struct Shelved {
    pub on: Machine,
    pub reach: MachineReach,
    pub projects: Vec<Housed>,
}

#[derive(Clone, Debug)]
pub struct Housed {
    pub project: ProjectRow,
    pub dir: projects::Dir,
    pub holds: Holds,
}

#[derive(Clone, Debug)]
pub enum Holds {
    Folder(Worktree),
    Scratch(Worktree),
    Visit(Worktree),
    Clone {
        worktrees: Vec<Worktree>,
        unopened: Unopened,
    },
}

impl Housed {
    fn place(&self, worktree: WorktreeId) -> WorktreePlace {
        WorktreePlace {
            project: self.project.clone(),
            worktree,
        }
    }

    fn worktrees(&self) -> &[Worktree] {
        match &self.holds {
            Holds::Folder(own) | Holds::Scratch(own) | Holds::Visit(own) => {
                std::slice::from_ref(own)
            }
            Holds::Clone { worktrees, .. } => worktrees,
        }
    }

    fn unopened_folders(&self) -> &[projects::Dir] {
        match &self.holds {
            Holds::Clone {
                unopened: Unopened::Listed(folders),
                ..
            } => folders,
            Holds::Folder(_)
            | Holds::Scratch(_)
            | Holds::Visit(_)
            | Holds::Clone {
                unopened: Unopened::Unlisted(_),
                ..
            } => &[],
        }
    }

    fn refuses_new_worktree(&self) -> Option<String> {
        match &self.holds {
            Holds::Folder(_) | Holds::Scratch(_) | Holds::Visit(_) => Some(
                projects::folder_has_one_worktree(self.project.listed().name()),
            ),
            Holds::Clone { .. } => None,
        }
    }
}

#[derive(Clone, Debug)]
pub struct Worktree {
    pub id: WorktreeId,
    pub named: sidebar::Named<Said>,
    pub folder: projects::Dir,
    pub used: Option<Used>,
    pub flow_title: Option<FlowTitle>,
    pub terminals: Vec<TerminalKey>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Here {
    Session { on: Machine, session: String },
    View { on: Machine, place: ViewPlace },
}

impl Here {
    pub fn on(&self) -> &Machine {
        match self {
            Here::Session { on, .. } | Here::View { on, .. } => on,
        }
    }

    pub fn session(&self) -> &str {
        match self {
            Here::Session { session, .. } => session,
            Here::View { place, .. } => place.listed().name().as_str(),
        }
    }

    pub fn view(&self) -> Option<&ViewPlace> {
        match self {
            Here::Session { .. } => None,
            Here::View { place, .. } => Some(place),
        }
    }
}

#[derive(Debug, Default)]
pub struct Runs {
    pub agents: Vec<Seated>,
}

#[derive(Clone, Debug)]
pub struct Seated {
    pub place: TerminalPlace,
    pub label: String,
    pub mark: Mark,
    pub status: String,
    pub since: Option<SystemTime>,
    pub dir: String,
    pub pid: u32,
    pub transcript: Option<SessionId>,
    pub doing: Doing,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Palette {
    pub context: Context,
    pub agent: agents::Picked,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum List {
    Actions,
    Worktrees,
    Agents,
    Projects,
    History,
    Machines,
    Files,
    Devices,
}

impl List {
    #[must_use]
    pub fn opened_by(chord: actions::Chord) -> Option<List> {
        match chord {
            actions::PALETTE => Some(List::Actions),
            actions::WORKTREES => Some(List::Worktrees),
            actions::PROJECTS => Some(List::Projects),
            actions::QUICK_OPEN => Some(List::Files),
            _ => None,
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum BrowseKind {
    Worktrees,
    Agents,
    Projects,
    History,
    Machines,
    Files,
    Devices,
}

impl BrowseKind {
    fn next(self) -> BrowseKind {
        match self {
            BrowseKind::Worktrees => BrowseKind::Agents,
            BrowseKind::Agents => BrowseKind::Projects,
            BrowseKind::Projects => BrowseKind::History,
            BrowseKind::History => BrowseKind::Machines,
            BrowseKind::Machines => BrowseKind::Worktrees,
            BrowseKind::Files => BrowseKind::Files,
            BrowseKind::Devices => BrowseKind::Devices,
        }
    }

    fn back(self) -> BrowseKind {
        match self {
            BrowseKind::Worktrees => BrowseKind::Machines,
            BrowseKind::Agents => BrowseKind::Worktrees,
            BrowseKind::Projects => BrowseKind::Agents,
            BrowseKind::History => BrowseKind::Projects,
            BrowseKind::Machines => BrowseKind::History,
            BrowseKind::Files => BrowseKind::Files,
            BrowseKind::Devices => BrowseKind::Devices,
        }
    }

    fn title(self) -> &'static str {
        match self {
            BrowseKind::Worktrees => "Worktrees",
            BrowseKind::Agents => "Agents",
            BrowseKind::Projects => "Projects",
            BrowseKind::History => "History",
            BrowseKind::Machines => "Machines",
            BrowseKind::Files => "Files",
            BrowseKind::Devices => "Paired Devices",
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
struct FileTarget {
    on: Machine,
    worktree: WorktreeId,
}

#[derive(Debug)]
enum Browse {
    Worktrees {
        scope: Option<Scope>,
    },
    Agents,
    Projects,
    History {
        on: Machine,
        scope: SessionScope,
        harness: Option<agents::Harness>,
    },
    Machines,
    Files(Option<FileTarget>),
    Devices,
}

impl Browse {
    fn of(kind: BrowseKind, listing: &Listing, aim: &Machine) -> Browse {
        match kind {
            BrowseKind::Worktrees => Browse::Worktrees { scope: None },
            BrowseKind::Agents => Browse::Agents,
            BrowseKind::Projects => Browse::Projects,
            BrowseKind::History => Browse::history(listing, aim),
            BrowseKind::Machines => Browse::Machines,
            BrowseKind::Files => Browse::files(listing),
            BrowseKind::Devices => Browse::Devices,
        }
    }

    fn files(listing: &Listing) -> Browse {
        Browse::Files(listing.shown.as_ref().map(|(on, place)| FileTarget {
            on: on.clone(),
            worktree: place.worktree,
        }))
    }

    fn history(listing: &Listing, aim: &Machine) -> Browse {
        let on = listing.sessions_on(aim).clone();
        let [scope, ..] = &listing.session_scopes_on(&on)[..] else {
            unreachable!("every listing has a scope of all its sessions");
        };
        Browse::History {
            on,
            scope: scope.clone(),
            harness: None,
        }
    }

    fn kind(&self) -> BrowseKind {
        match self {
            Browse::Worktrees { .. } => BrowseKind::Worktrees,
            Browse::Agents => BrowseKind::Agents,
            Browse::Projects => BrowseKind::Projects,
            Browse::History { .. } => BrowseKind::History,
            Browse::Machines => BrowseKind::Machines,
            Browse::Files(_) => BrowseKind::Files,
            Browse::Devices => BrowseKind::Devices,
        }
    }
}

#[derive(Debug)]
enum Mode {
    Commands {
        domain: Option<Domain>,
        stage: CommandStage,
    },
    Browse {
        browse: Browse,
        stage: BrowseStage,
    },
}

impl Mode {
    fn of(list: List, listing: &Listing, aim: &Machine) -> Mode {
        match list {
            List::Actions => Mode::Commands {
                domain: None,
                stage: CommandStage::search(),
            },
            List::Worktrees => Mode::Browse {
                browse: Browse::Worktrees { scope: None },
                stage: BrowseStage::search(),
            },
            List::Agents => Mode::Browse {
                browse: Browse::Agents,
                stage: BrowseStage::search(),
            },
            List::Projects => Mode::Browse {
                browse: Browse::Projects,
                stage: BrowseStage::search(),
            },
            List::History => Mode::Browse {
                browse: Browse::history(listing, aim),
                stage: BrowseStage::search(),
            },
            List::Machines => Mode::Browse {
                browse: Browse::Machines,
                stage: BrowseStage::search(),
            },
            List::Files => Mode::Browse {
                browse: Browse::files(listing),
                stage: BrowseStage::search(),
            },
            List::Devices => Mode::Browse {
                browse: Browse::Devices,
                stage: BrowseStage::search(),
            },
        }
    }

    fn title(&self) -> &'static str {
        match self {
            Mode::Commands { .. } => "Commands",
            Mode::Browse { browse, .. } => browse.kind().title(),
        }
    }

    fn previews(&self) -> bool {
        matches!(self, Mode::Browse { .. })
    }

    fn list(&self) -> List {
        match self {
            Mode::Commands { .. } => List::Actions,
            Mode::Browse {
                browse: Browse::Worktrees { .. },
                ..
            } => List::Worktrees,
            Mode::Browse {
                browse: Browse::Agents,
                ..
            } => List::Agents,
            Mode::Browse {
                browse: Browse::Projects,
                ..
            } => List::Projects,
            Mode::Browse {
                browse: Browse::History { .. },
                ..
            } => List::History,
            Mode::Browse {
                browse: Browse::Machines,
                ..
            } => List::Machines,
            Mode::Browse {
                browse: Browse::Files(_),
                ..
            } => List::Files,
            Mode::Browse {
                browse: Browse::Devices,
                ..
            } => List::Devices,
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum QuickCommandAction {
    Run(QuickCommandMode),
    Copy,
}

impl QuickCommandAction {
    const fn of_control_key(key: KeyCode) -> Option<Self> {
        match key {
            KeyCode::Char('t') => Some(QuickCommandAction::Run(QuickCommandMode::TAB)),
            KeyCode::Char('r') => Some(QuickCommandAction::Run(QuickCommandMode::SPLIT_RIGHT)),
            KeyCode::Char('d') => Some(QuickCommandAction::Run(QuickCommandMode::SPLIT_DOWN)),
            KeyCode::Char('e') => Some(QuickCommandAction::Run(QuickCommandMode::Insert)),
            KeyCode::Char('y') => Some(QuickCommandAction::Copy),
            _ => None,
        }
    }
}

#[derive(Debug)]
pub enum QuickCommandCall {
    Open(luned::api::OpenTerminalRequest),
    Insert(luned::api::SendInputRequest),
}

fn prompt_harness(
    prompt: &PromptCommand,
    override_harness: Option<agents::Harness>,
    fallback: agents::Harness,
) -> agents::Harness {
    override_harness.or(prompt.harness).unwrap_or(fallback)
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum QuickCommandExecution {
    Insert {
        text: String,
    },
    OpenShell {
        place: QuickCommandPlace,
        argv: Argv,
    },
    OpenPrompt {
        place: QuickCommandPlace,
        prompted: projects::Prompted,
    },
}

impl QuickCommandExecution {
    pub fn resolve(
        command: &QuickCommand,
        mode: QuickCommandMode,
        override_harness: Option<agents::Harness>,
        fallback_agent: agents::Harness,
    ) -> Result<QuickCommandExecution, String> {
        match mode {
            QuickCommandMode::Insert => Ok(QuickCommandExecution::Insert {
                text: command.insert_text(),
            }),
            QuickCommandMode::Open(place) => match &command.kind {
                QuickCommandKind::Shell(_) if override_harness.is_some() => {
                    Err("harness override applies only to prompt quick commands".to_owned())
                }
                QuickCommandKind::Shell(shell) => Ok(QuickCommandExecution::OpenShell {
                    place,
                    argv: shell.argv().clone(),
                }),
                QuickCommandKind::Prompt(prompt) => {
                    let harness = prompt_harness(prompt, override_harness, fallback_agent);
                    let prompted = prompt.prompted_in(harness)?;
                    Ok(QuickCommandExecution::OpenPrompt { place, prompted })
                }
            },
        }
    }

    pub fn trust_action(&self) -> run_cli::TrustAction {
        match self {
            QuickCommandExecution::Insert { .. } => run_cli::TrustAction::Insert,
            QuickCommandExecution::OpenShell { .. } => run_cli::TrustAction::RunShell,
            QuickCommandExecution::OpenPrompt { prompted, .. } => {
                run_cli::TrustAction::AskAgent(prompted.harness())
            }
        }
    }
}

pub fn plan_quick_command(
    context: &Context,
    label: &Name,
    execution: &QuickCommandExecution,
) -> Result<QuickCommandCall, String> {
    let view = context.view_row().map(|view| view.key);
    match execution {
        QuickCommandExecution::Insert { text } => {
            let view = view.ok_or("focus a terminal to insert a quick command")?;
            run_cli::insert_request(text, view).map(QuickCommandCall::Insert)
        }
        QuickCommandExecution::OpenShell { place, argv } => {
            let worktree = context
                .worktree_id()
                .ok_or("focus a worktree to run a quick command")?;
            let opens = Opens::Command(argv.clone());
            Ok(QuickCommandCall::Open(run_cli::open_request(
                label, &opens, *place, worktree, view,
            )))
        }
        QuickCommandExecution::OpenPrompt { place, prompted } => {
            let worktree = context
                .worktree_id()
                .ok_or("focus a worktree to run a quick command")?;
            let opens = Opens::Agent(prompted.clone());
            Ok(QuickCommandCall::Open(run_cli::open_request(
                label, &opens, *place, worktree, view,
            )))
        }
    }
}

#[derive(Debug, PartialEq, Eq)]
pub struct QuickCommandRun {
    pub context: Context,
    pub label: Name,
    pub execution: QuickCommandExecution,
    pub trusts: Option<CheckoutConfig>,
}

#[derive(Debug, PartialEq, Eq)]
pub enum QuickCommandPick {
    Copy { text: String },
    Run(Box<QuickCommandRun>),
}

#[derive(Debug, PartialEq, Eq)]
pub struct QuickCommandsFound {
    loaded: LoadedQuickCommands,
    untrusted: Vec<CheckoutConfig>,
}

impl QuickCommandsFound {
    fn of(
        loaded: LoadedQuickCommands,
        on: &Machine,
        store: &QuickCommandTrustStore,
    ) -> QuickCommandsFound {
        let mut untrusted: Vec<CheckoutConfig> = Vec::new();
        for command in &loaded.commands {
            if let Some(config) = command.source.checkout()
                && !untrusted.contains(config)
            {
                untrusted.push(config.clone());
            }
        }
        untrusted.retain(|config| !store.trusts(on.destination(), config));
        QuickCommandsFound { loaded, untrusted }
    }
}

#[derive(Debug, PartialEq, Eq)]
pub enum Picked {
    Nothing,
    FilterProject {
        on: Machine,
        project: ProjectId,
    },
    Close,
    KeepAgent(agents::Harness),
    Go {
        on: Machine,
        place: Place,
    },
    Add {
        on: Machine,
        project: ProjectRow,
        folder: Dir,
    },
    Make {
        on: Machine,
        folder: Folder,
    },
    Visit {
        on: Machine,
        folder: Folder,
    },
    Clone {
        on: Machine,
        repository: GitHubRepository,
    },
    New {
        on: Machine,
        folder: NewFolder,
    },
    Plan {
        on: Machine,
        session: Listed,
        scope: close::Scope,
    },
    StartWait(Box<StartWait>),
    ReleaseWait(WaitSlot),
    KeepWaiting {
        slot: WaitSlot,
        context: Context,
        agent: agents::Picked,
        wait: Box<Wait>,
    },
    Act {
        on: Machine,
        act: Act,
    },
    Shortcut(Shortcut),
    Menu {
        context: Context,
        action: Action,
        agent: agents::Picked,
    },
    Pull {
        context: Context,
        work: Work,
        pulls: Pulls,
    },
    Done {
        done: Done,
        origin: Origin,
    },
    Issue(issue::Repository),
    ResumeSession {
        on: Machine,
        folder: projects::Dir,
        worktree: Option<WorktreeId>,
        argv: Argv,
    },
    QuickCommand(QuickCommandPick),
    OpenFile {
        on: Machine,
        worktree: WorktreeId,
        path: RelativePath,
    },
    FocusMachine(Machine),
    ReconnectMachine(Machine),
    RevokeDevice {
        id: DeviceId,
        label: String,
    },
}

pub enum Heard {
    Peek {
        on: Machine,
        project: ProjectId,
        asked: Option<TerminalKey>,
        peek: Result<(u32, ScreenDump), String>,
    },
    Repositories {
        on: Machine,
        ask: u64,
        found: Result<repositories::Found, String>,
    },
    GitHubRepositories {
        on: Machine,
        ask: u64,
        found: Result<repositories::FoundGitHub, String>,
    },
    Sessions {
        ask: u64,
        found: Result<SessionsPage, String>,
    },
    Listed {
        on: Machine,
        path: Dir,
        listed: Result<String, String>,
    },
    Skills {
        agent: agents::Harness,
        ask: skills::AskId,
        skills: Result<Vec<skills::Skill>, String>,
    },
    FlowSkills {
        agent: agents::Harness,
        ask: skills::AskId,
        skills: Result<Vec<skills::Skill>, String>,
        default_skills: Result<Option<Vec<SkillName>>, String>,
    },
    QuickCommands {
        ask: u64,
        found: Result<QuickCommandsFound, String>,
    },
    WorktreeFiles {
        on: Machine,
        worktree: WorktreeId,
        ask: u64,
        found: Result<ListedWorktreeFiles, String>,
    },
    FilePreview {
        on: Machine,
        worktree: WorktreeId,
        path: RelativePath,
        read: Result<ReadFileContent, String>,
    },
    Devices {
        ask: u64,
        found: Result<Vec<ListedDevice>, String>,
    },
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Ask {
    Peek {
        on: Machine,
        project: ProjectId,
        asked: Option<TerminalKey>,
    },
    Repositories {
        on: Machine,
        ask: u64,
    },
    GitHubRepositories {
        on: Machine,
        ask: u64,
    },
    List {
        on: Machine,
        path: Dir,
    },
    Skills {
        on: Machine,
        dir: Dir,
        agent: agents::Harness,
        ask: skills::AskId,
    },
    FlowSkills {
        on: Machine,
        dir: Dir,
        agent: agents::Harness,
        ask: skills::AskId,
        kind: FlowSkillsKind,
    },
    Sessions {
        ask: u64,
        about: SessionsAsk,
    },
    QuickCommands {
        on: Machine,
        dir: Option<Dir>,
        ask: u64,
    },
    WorktreeFiles {
        on: Machine,
        worktree: WorktreeId,
        ask: u64,
    },
    FilePreview {
        on: Machine,
        worktree: WorktreeId,
        path: RelativePath,
    },
    Devices {
        ask: u64,
    },
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SessionsAsk {
    pub on: Machine,
    pub scope: SessionScope,
    pub harness: Option<agents::Harness>,
    pub query: String,
}

pub(crate) fn refused_heard(ask: Ask, why: String) -> Heard {
    match ask {
        Ask::Peek { on, project, asked } => Heard::Peek {
            on,
            project,
            asked,
            peek: Err(why),
        },
        Ask::Repositories { on, ask } => Heard::Repositories {
            on,
            ask,
            found: Err(why),
        },
        Ask::GitHubRepositories { on, ask } => Heard::GitHubRepositories {
            on,
            ask,
            found: Err(why),
        },
        Ask::List { on, path } => Heard::Listed {
            on,
            path,
            listed: Err(why),
        },
        Ask::Skills { agent, ask, .. } => Heard::Skills {
            agent,
            ask,
            skills: Err(why),
        },
        Ask::FlowSkills { agent, ask, .. } => Heard::FlowSkills {
            agent,
            ask,
            skills: Err(why),
            default_skills: Ok(None),
        },
        Ask::Sessions { ask, .. } => Heard::Sessions {
            ask,
            found: Err(why),
        },
        Ask::QuickCommands { ask, .. } => Heard::QuickCommands {
            ask,
            found: Err(why),
        },
        Ask::WorktreeFiles { on, worktree, ask } => Heard::WorktreeFiles {
            on,
            worktree,
            ask,
            found: Err(why),
        },
        Ask::FilePreview { on, worktree, path } => Heard::FilePreview {
            on,
            worktree,
            path,
            read: Err(why),
        },
        Ask::Devices { ask } => Heard::Devices {
            ask,
            found: Err(why),
        },
    }
}

pub struct SessionsJob {
    number: u64,
    ask: u64,
    _cancel: Cancel,
}

impl SessionsJob {
    pub fn number(&self) -> u64 {
        self.number
    }

    pub fn answered_by(&self, number: u64, heard: &Heard) -> bool {
        self.number == number && matches!(heard, Heard::Sessions { ask, .. } if *ask == self.ask)
    }
}

pub enum Asked {
    Immediate(Heard),
    Background,
    Sessions(SessionsJob),
}

pub fn ask(
    number: u64,
    ask: Ask,
    projected: &Projected,
    luned: Option<&Path>,
    events: &Events,
) -> Asked {
    if matches!(
        ask,
        Ask::Repositories { .. }
            | Ask::GitHubRepositories { .. }
            | Ask::List { .. }
            | Ask::Skills { .. }
            | Ask::FlowSkills { .. }
            | Ask::Sessions { .. }
            | Ask::QuickCommands { .. }
            | Ask::WorktreeFiles { .. }
            | Ask::FilePreview { .. }
            | Ask::Devices { .. }
    ) && luned.is_none()
    {
        return Asked::Immediate(refused_heard(ask, no_service()));
    }
    let slot = match crate::jobs::try_slot() {
        Ok(slot) => slot,
        Err(busy) => return Asked::Immediate(refused_heard(ask, busy.to_string())),
    };
    let fallback = ask.clone();
    let answer = move |heard: Result<Heard, String>| {
        let heard = heard.unwrap_or_else(|why| refused_heard(fallback, why));
        Event::Picker { number, heard }
    };
    let hear: Box<dyn FnOnce() -> Heard + Send> = match ask {
        Ask::Peek { on, project, asked } => {
            let terminal = match asked {
                Some(terminal) => projected::route_terminal(&on, terminal),
                None => projected.whole(&on, project),
            };
            Box::new(move || {
                let peek = terminal
                    .and_then(|key| screens::terminal(key).map(|screen| (key.id.get(), screen)));
                Heard::Peek {
                    on,
                    project,
                    asked,
                    peek,
                }
            })
        }
        Ask::Repositories { on, ask } => {
            let luned = luned
                .expect("repositories ask requires a luned folder")
                .to_owned();
            Box::new(move || {
                let found = Luned::at(&luned, &on, reach::ANSWER)
                    .and_then(|mut luned| luned.repositories());
                Heard::Repositories { on, ask, found }
            })
        }
        Ask::GitHubRepositories { on, ask } => {
            let luned = luned
                .expect("GitHub repositories ask requires a luned folder")
                .to_owned();
            Box::new(move || {
                let found = Luned::at(&luned, &on, reach::ANSWER)
                    .and_then(|mut luned| luned.github_repositories());
                Heard::GitHubRepositories { on, ask, found }
            })
        }
        Ask::List { on, path } => {
            let luned = luned.expect("list ask requires a luned folder").to_owned();
            Box::new(move || {
                let listed = Luned::at(&luned, &on, reach::ANSWER)
                    .and_then(|mut luned| luned.contents(&path));
                Heard::Listed { on, path, listed }
            })
        }
        Ask::Skills {
            on,
            dir,
            agent,
            ask: ask_id,
        } => {
            let luned = luned
                .expect("skills ask requires a luned folder")
                .to_owned();
            Box::new(move || {
                let skills = skills::read(&luned, &on, &dir, agent);
                Heard::Skills {
                    agent,
                    ask: ask_id,
                    skills,
                }
            })
        }
        Ask::FlowSkills {
            on,
            dir,
            agent,
            ask: ask_id,
            kind,
        } => {
            let luned = luned
                .expect("flow skills ask requires a luned folder")
                .to_owned();
            Box::new(move || {
                let mut default_skills = Ok(None);
                let skills = match Luned::at(&luned, &on, reach::ANSWER) {
                    Ok(mut client) => {
                        default_skills = client.list_flows().and_then(|listed| {
                            listed
                                .flow_defaults
                                .map_or(Ok(None), |defaults| kind.defaults(defaults))
                        });
                        client.skills(&dir, agent)
                    }
                    Err(why) => Err(why),
                };
                Heard::FlowSkills {
                    agent,
                    ask: ask_id,
                    skills,
                    default_skills,
                }
            })
        }
        Ask::Sessions { ask, about } => {
            let luned = luned
                .expect("sessions ask requires a luned folder")
                .to_owned();
            let (cancel, wanted) = program::cancel();
            slot.run_due(events, answer, move |due| {
                match sessions_found(&luned, about, &wanted) {
                    Some(found) => due.pay(Ok(Heard::Sessions { ask, found })),
                    None => due.forgone(),
                }
            });
            return Asked::Sessions(SessionsJob {
                number,
                ask,
                _cancel: cancel,
            });
        }
        Ask::QuickCommands { on, dir, ask } => {
            let luned = luned
                .expect("quick commands ask requires a luned folder")
                .to_owned();
            Box::new(move || {
                let found = Luned::at(&luned, &on, reach::ANSWER)
                    .and_then(|mut client| client.quick_commands(dir.as_ref()))
                    .and_then(|loaded| {
                        let store = QuickCommandTrustStore::of_user()?;
                        Ok(QuickCommandsFound::of(loaded, &on, &store))
                    });
                Heard::QuickCommands { ask, found }
            })
        }
        Ask::WorktreeFiles { on, worktree, ask } => {
            let luned = luned
                .expect("worktree files ask requires a luned folder")
                .to_owned();
            Box::new(move || {
                let found = Luned::at(&luned, &on, reach::ANSWER)
                    .and_then(|mut client| client.list_worktree_files(worktree));
                Heard::WorktreeFiles {
                    on,
                    worktree,
                    ask,
                    found,
                }
            })
        }
        Ask::FilePreview { on, worktree, path } => {
            let luned = luned
                .expect("file preview ask requires a luned folder")
                .to_owned();
            Box::new(move || {
                let read = Luned::at(&luned, &on, reach::ANSWER).and_then(|mut client| {
                    client.read_worktree_file(worktree, &path, Some(FILE_PREVIEW_BYTES_MAX))
                });
                Heard::FilePreview {
                    on,
                    worktree,
                    path,
                    read,
                }
            })
        }
        Ask::Devices { ask } => {
            let luned = luned
                .expect("devices ask requires a luned folder")
                .to_owned();
            Box::new(move || {
                let found = Luned::at(&luned, &Machine::Local, reach::ANSWER)
                    .and_then(|mut client| client.list_devices());
                Heard::Devices { ask, found }
            })
        }
    };
    slot.run_due(events, answer, move |due| {
        due.pay(Ok(hear()));
    });
    Asked::Background
}

fn sessions_found(
    luned: &Path,
    about: SessionsAsk,
    wanted: &Wanted,
) -> Option<Result<SessionsPage, String>> {
    let SessionsAsk {
        on,
        scope,
        harness,
        query,
    } = about;
    match Luned::at_wanted(luned, &on, reach::ANSWER, wanted)? {
        Ok(mut client) => client.sessions(query, &scope, harness, HISTORY_LIMIT, wanted),
        Err(why) => Some(Err(why)),
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Pick {
    Key(KeyEvent),
    Row(Key),
    ProjectRow(ProjectKey),
    HistoryRow(HistoryKey),
    MachineRow(MachineKey),
    FileRow(FileKey),
    DeviceRow(DeviceKey),
    Skill(skills::Name),
    Flow(WorktreeId),
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum MachineKey {
    Machine {
        on: Machine,
        reach: MachineReach,
        projects: usize,
    },
    Add,
}

impl MachineKey {
    fn same(&self, other: &MachineKey) -> bool {
        match (self, other) {
            (MachineKey::Machine { on, .. }, MachineKey::Machine { on: other_on, .. }) => {
                on == other_on
            }
            (MachineKey::Add, MachineKey::Add) => true,
            (MachineKey::Machine { .. }, MachineKey::Add)
            | (MachineKey::Add, MachineKey::Machine { .. }) => false,
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct FileKey {
    pub on: Machine,
    pub worktree: WorktreeId,
    pub path: RelativePath,
    pub status: Option<FileState>,
}

impl FileKey {
    fn same(&self, other: &FileKey) -> bool {
        self.on == other.on && self.worktree == other.worktree && self.path == other.path
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct DeviceKey {
    pub id: DeviceId,
    pub label: String,
}

impl DeviceKey {
    fn same(&self, other: &DeviceKey) -> bool {
        self.id == other.id
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct HistoryKey {
    pub on: Machine,
    pub session: SessionSummary,
}

impl HistoryKey {
    fn same(&self, other: &HistoryKey) -> bool {
        self.on == other.on
            && self.session.harness == other.session.harness
            && self.session.session_id == other.session.session_id
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Key {
    Worktree {
        on: Machine,
        place: WorktreePlace,
    },
    Project {
        on: Machine,
        project: ProjectRow,
        lone: Lone,
    },
    Unopened {
        on: Machine,
        project: ProjectRow,
        folder: Dir,
    },
    Machine {
        on: Machine,
    },
    Agent {
        on: Machine,
        place: TerminalPlace,
    },
    New {
        on: Machine,
        project: ProjectRow,
        branch: Branch,
    },
    Domain(Domain),
    Action(Action),
    Pasted {
        work: Work,
        pull: Pull,
    },
    QuickCommand(Arc<QuickCommand>),
}

impl Key {
    fn same(&self, other: &Key) -> bool {
        match self {
            Key::Worktree { on, place } => matches!(
                other,
                Key::Worktree {
                    on: other_on,
                    place: other_place,
                } if on == other_on && place.same(other_place)
            ),
            Key::Project { on, project, .. } => matches!(
                other,
                Key::Project {
                    on: other_on,
                    project: other_project,
                    ..
                } if on == other_on && project.id() == other_project.id()
            ),
            Key::Unopened {
                on,
                project,
                folder,
            } => matches!(
                other,
                Key::Unopened {
                    on: other_on,
                    project: other_project,
                    folder: other_folder,
                } if on == other_on
                    && project.id() == other_project.id()
                    && folder == other_folder
            ),
            Key::Agent { on, place } => matches!(
                other,
                Key::Agent {
                    on: other_on,
                    place: other_place,
                } if on == other_on && place.same(other_place)
            ),
            Key::New {
                on,
                project,
                branch,
            } => matches!(
                other,
                Key::New {
                    on: other_on,
                    project: other_project,
                    branch: other_branch,
                } if on == other_on
                    && project.id() == other_project.id()
                    && branch == other_branch
            ),
            Key::Machine { .. }
            | Key::Domain(_)
            | Key::Action(_)
            | Key::Pasted { .. }
            | Key::QuickCommand(_) => self == other,
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Goes {
    Home(ProjectRow),
    Last(WorktreePlace),
}

impl Goes {
    fn project(&self) -> &ProjectRow {
        match self {
            Goes::Home(project) => project,
            Goes::Last(place) => &place.project,
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Lone {
    Clone,
    NoneOpen,
    Unlisted(String),
}

impl Lone {
    fn of(unopened: &Unopened) -> Lone {
        match unopened {
            Unopened::Listed(folders) if folders.is_empty() => Lone::Clone,
            Unopened::Listed(_) => Lone::NoneOpen,
            Unopened::Unlisted(why) => Lone::Unlisted(why.clone()),
        }
    }

    fn tag(&self) -> &'static str {
        match self {
            Lone::Clone => "no worktree",
            Lone::NoneOpen => "none open",
            Lone::Unlisted(_) => "not listed",
        }
    }
}

mod label {
    #[derive(Clone, Debug)]
    pub(super) struct Named {
        text: String,
        own_start: usize,
        machined: bool,
    }

    impl Named {
        pub(super) fn whole(text: String) -> Self {
            Self {
                text,
                own_start: 0,
                machined: false,
            }
        }

        pub(super) fn placed(project: &str, own: &str) -> Self {
            let mut text = String::with_capacity(project.len() + " › ".len() + own.len());
            text.push_str(project);
            text.push_str(" › ");
            let own_start = text.len();
            text.push_str(own);
            Self {
                text,
                own_start,
                machined: false,
            }
        }

        pub(super) fn prefix_machine(&mut self, machine: &str) {
            assert!(!self.machined, "a row's machine is named at most once");
            assert!(!machine.is_empty(), "a machine name is non-empty");
            let mut text = String::with_capacity(machine.len() + " › ".len() + self.text.len());
            text.push_str(machine);
            text.push_str(" › ");
            let offset = text.len();
            text.push_str(&self.text);
            self.text = text;
            self.own_start += offset;
            self.machined = true;
            assert!(
                self.own_start >= offset,
                "own name follows the machine prefix"
            );
            assert!(
                self.text.is_char_boundary(self.own_start),
                "own name stays on a UTF-8 boundary"
            );
        }

        pub(super) fn is_machined(&self) -> bool {
            self.machined
        }

        pub(super) fn shown(&self) -> &str {
            &self.text
        }

        pub(super) fn own(&self) -> &str {
            &self.text[self.own_start..]
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
enum IssueProjectKey {
    Housed {
        on: Machine,
        dir: projects::Dir,
        goes: Goes,
    },
    Repository {
        on: Machine,
        repository: Repository,
        name: ProjectName,
    },
    Absolute {
        on: Machine,
        dir: projects::Dir,
    },
}

impl IssueProjectKey {
    fn same(&self, other: &Self) -> bool {
        match (self, other) {
            (
                IssueProjectKey::Housed { on, goes, .. },
                IssueProjectKey::Housed {
                    on: other_on,
                    goes: other_goes,
                    ..
                },
            ) => on == other_on && goes.project().id() == other_goes.project().id(),
            (
                IssueProjectKey::Repository { on, repository, .. },
                IssueProjectKey::Repository {
                    on: other_on,
                    repository: other_repository,
                    ..
                },
            ) => on == other_on && repository == other_repository,
            (IssueProjectKey::Absolute { .. }, IssueProjectKey::Absolute { .. }) => self == other,
            _ => false,
        }
    }

    fn to_project_key(&self) -> ProjectKey {
        match self {
            IssueProjectKey::Housed { on, dir, goes } => ProjectKey::Housed {
                on: on.clone(),
                dir: dir.clone(),
                goes: goes.clone(),
            },
            IssueProjectKey::Repository {
                on,
                repository,
                name,
            } => ProjectKey::Repository {
                on: on.clone(),
                repository: repository.clone(),
                name: name.clone(),
            },
            IssueProjectKey::Absolute { on, dir } => ProjectKey::Folder {
                on: on.clone(),
                folder: Folder::At(dir.clone()),
            },
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
enum WorktreeProjectKey {
    Existing(IssueProjectKey),
    Home { on: Machine, below: projects::Below },
}

impl WorktreeProjectKey {
    fn same(&self, other: &Self) -> bool {
        match (self, other) {
            (WorktreeProjectKey::Existing(left), WorktreeProjectKey::Existing(right)) => {
                left.same(right)
            }
            (WorktreeProjectKey::Home { .. }, WorktreeProjectKey::Home { .. }) => self == other,
            _ => false,
        }
    }

    fn to_project_key(&self) -> ProjectKey {
        match self {
            WorktreeProjectKey::Existing(existing) => existing.to_project_key(),
            WorktreeProjectKey::Home { on, below } => ProjectKey::Folder {
                on: on.clone(),
                folder: Folder::Home(below.clone()),
            },
        }
    }
}

impl RowKey for IssueProjectKey {
    fn same(&self, other: &Self) -> bool {
        IssueProjectKey::same(self, other)
    }
}

impl RowKey for WorktreeProjectKey {
    fn same(&self, other: &Self) -> bool {
        WorktreeProjectKey::same(self, other)
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum ProjectKey {
    Housed {
        on: Machine,
        dir: projects::Dir,
        goes: Goes,
    },
    Repository {
        on: Machine,
        repository: Repository,
        name: ProjectName,
    },
    Folder {
        on: Machine,
        folder: Folder,
    },
    GitHub {
        on: Machine,
        repository: GitHubRepository,
    },
    New {
        on: Machine,
        folder: NewFolder,
    },
}

enum TypedProject {
    Clone(NameWithOwner),
    New(NewFolder),
}

impl TypedProject {
    fn parse(term: &str) -> Option<Self> {
        if term.contains('/') {
            return links::repository_typed(term).map(Self::Clone);
        }
        NewFolder::parse(term).ok().map(Self::New)
    }
}

impl ProjectKey {
    fn same(&self, other: &ProjectKey) -> bool {
        match self {
            ProjectKey::Housed { on, goes, .. } => matches!(
                other,
                ProjectKey::Housed {
                    on: other_on,
                    goes: other_goes,
                    ..
                } if on == other_on && goes.project().id() == other_goes.project().id()
            ),
            ProjectKey::Repository { on, repository, .. } => matches!(
                other,
                ProjectKey::Repository {
                    on: other_on,
                    repository: other_repository,
                    ..
                } if on == other_on && repository == other_repository
            ),
            ProjectKey::Folder { .. } | ProjectKey::New { .. } => self == other,
            ProjectKey::GitHub { on, repository } => matches!(
                other,
                ProjectKey::GitHub {
                    on: other_on,
                    repository: other_repository,
                } if on == other_on
                    && repository.name_with_owner() == other_repository.name_with_owner()
            ),
        }
    }
}

trait RowKey {
    fn same(&self, other: &Self) -> bool;

    fn is_new(&self) -> bool {
        false
    }
}

impl RowKey for Key {
    fn same(&self, other: &Self) -> bool {
        Key::same(self, other)
    }

    fn is_new(&self) -> bool {
        matches!(self, Key::New { .. })
    }
}

impl RowKey for ProjectKey {
    fn same(&self, other: &Self) -> bool {
        ProjectKey::same(self, other)
    }
}

impl RowKey for HistoryKey {
    fn same(&self, other: &Self) -> bool {
        HistoryKey::same(self, other)
    }
}

impl RowKey for FileKey {
    fn same(&self, other: &Self) -> bool {
        FileKey::same(self, other)
    }
}

impl RowKey for MachineKey {
    fn same(&self, other: &Self) -> bool {
        MachineKey::same(self, other)
    }
}

impl RowKey for DeviceKey {
    fn same(&self, other: &Self) -> bool {
        DeviceKey::same(self, other)
    }
}

#[derive(Clone, Debug)]
struct Row<K = Key> {
    key: K,
    name: label::Named,
    hits: Vec<usize>,
    rules: Rules,
}

impl<K> Row<K> {
    fn plain(key: K, name: String) -> Row<K> {
        Row::named(key, label::Named::whole(name), Vec::new())
    }

    fn named(key: K, name: label::Named, hits: Vec<usize>) -> Row<K> {
        Row {
            key,
            name,
            hits,
            rules: Rules::default(),
        }
    }

    fn shown(&self) -> &str {
        self.name.shown()
    }
}

#[derive(Clone, Debug, Default)]
struct Rules {
    machine: Option<String>,
}

enum Item<'a> {
    Machine(&'a str),
    Row(usize),
}

#[derive(Debug)]
struct Rows<K = Key> {
    rows: Vec<Row<K>>,
    at: Option<usize>,
}

impl<K> Default for Rows<K> {
    fn default() -> Self {
        Self {
            rows: Vec::new(),
            at: None,
        }
    }
}

impl<K: RowKey> Rows<K> {
    fn replace(&mut self, rows: Vec<Row<K>>, held: Option<&K>, start: usize) {
        let at = held.and_then(|held| rows.iter().position(|row| row.key.same(held)));
        let over = |rows: &[Row<K>]| usize::from(rows.first().is_some_and(|row| row.key.is_new()));
        let was = self.at.filter(|_| held.is_some());
        let was = was.map_or(start, |was| {
            (was + over(&rows)).saturating_sub(over(&self.rows))
        });
        let last = rows.len().checked_sub(1);
        self.at = at.or_else(|| last.map(|last| was.min(last)));
        self.rows = rows;
        assert_eq!(
            self.at.is_some(),
            !self.rows.is_empty(),
            "a row is lit while there is one"
        );
        if let Some(at) = self.at {
            assert!(
                at < self.rows.len(),
                "the lit row {at} is one of {}",
                self.rows.len()
            );
        }
    }

    fn selected(&self) -> Option<&Row<K>> {
        self.rows.get(self.at?)
    }

    fn light(&mut self, fits: impl Fn(&K) -> bool) {
        if let Some(at) = self.rows.iter().position(|row| fits(&row.key)) {
            self.at = Some(at);
        }
        assert_eq!(
            self.at.is_some(),
            !self.rows.is_empty(),
            "a row is lit while there is one"
        );
    }

    fn step(&mut self, by: isize) {
        let Some(at) = self.at else {
            return;
        };
        let last = self.rows.len().saturating_sub(1);
        let to = if by < 0 {
            at.saturating_sub(by.unsigned_abs())
        } else {
            at + by.unsigned_abs()
        };
        self.at = Some(to.min(last));
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum ChainBack {
    Search,
    Close,
}

#[derive(Debug)]
enum PromptBack {
    Search,
    PickProject {
        query: ProjectQuery,
        back: ChainBack,
        selected: WorktreeProjectKey,
    },
}

#[derive(Debug)]
enum PickProjectKind {
    NewWorktree {
        error: Option<String>,
        rows: Rows<WorktreeProjectKey>,
    },
    FileIssue {
        rows: Rows<IssueProjectKey>,
    },
}

impl PickProjectKind {
    fn of(purpose: ProjectPurpose) -> Self {
        match purpose {
            ProjectPurpose::NewWorktree => PickProjectKind::NewWorktree {
                error: None,
                rows: Rows::default(),
            },
            ProjectPurpose::FileIssue => PickProjectKind::FileIssue {
                rows: Rows::default(),
            },
        }
    }

    fn clear_error(&mut self) {
        if let PickProjectKind::NewWorktree { error, .. } = self {
            *error = None;
        }
    }

    fn step(&mut self, by: isize) {
        match self {
            PickProjectKind::NewWorktree { rows, .. } => rows.step(by),
            PickProjectKind::FileIssue { rows } => rows.step(by),
        }
    }
}

#[derive(Debug)]
enum BrowseStage {
    Search {
        error: Option<String>,
    },
    Planning {
        on: Machine,
        session: Listed,
        scope: close::Scope,
        agreed: Option<Plan>,
    },
    Asking {
        on: Machine,
        session: Listed,
        scope: close::Scope,
        plan: Plan,
        asks: String,
    },
    Prompt {
        prompt: Prompt,
        on: Machine,
        aimed: ChainTarget,
    },
}

impl BrowseStage {
    fn search() -> BrowseStage {
        BrowseStage::Search { error: None }
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
struct PromptHarnessOverride {
    command: Arc<QuickCommand>,
    harness: agents::Harness,
}

impl PromptHarnessOverride {
    fn cycle(
        current: Option<&PromptHarnessOverride>,
        command: Arc<QuickCommand>,
    ) -> Option<PromptHarnessOverride> {
        let QuickCommandKind::Prompt(prompt) = &command.kind else {
            return None;
        };
        let pinned = prompt.harness?;
        let now = current
            .and_then(|active| active.for_command(&command))
            .unwrap_or(pinned);
        let next = agents::next(now);
        (next != pinned).then_some(PromptHarnessOverride {
            command,
            harness: next,
        })
    }

    fn for_command(&self, command: &QuickCommand) -> Option<agents::Harness> {
        (self.command.as_ref() == command).then_some(self.harness)
    }

    fn matches(&self, command: &QuickCommand) -> bool {
        self.command.as_ref() == command
    }
}

#[derive(Debug)]
enum CommandStage {
    Search {
        error: Option<String>,
        harness_override: Option<PromptHarnessOverride>,
    },
    Planning {
        on: Machine,
        session: Listed,
        scope: close::Scope,
        agreed: Option<Plan>,
    },
    Asking {
        on: Machine,
        session: Listed,
        scope: close::Scope,
        plan: Plan,
        asks: String,
    },
    Swept(Swept),
    Waiting {
        slot: WaitSlot,
        wait: Wait,
    },
    PickProject {
        kind: PickProjectKind,
        query: ProjectQuery,
        back: ChainBack,
    },
    Prompt {
        prompt: Prompt,
        on: Machine,
        aimed: ChainTarget,
        back: PromptBack,
    },
    Skills {
        skills: SkillsChain,
        on: Machine,
    },
    FlowSkills(Box<FlowSkillsState>),
    TrustQuickCommand {
        command: Arc<QuickCommand>,
        execution: QuickCommandExecution,
        config: CheckoutConfig,
        previous_override: Option<PromptHarnessOverride>,
    },
}

enum ClosePlanOutcome {
    Failed(String),
    Ask { plan: Plan, asks: String },
    Act(Act),
}

fn resolve_close_plan(agreed: Option<&Plan>, plan: Result<Plan, String>) -> ClosePlanOutcome {
    let plan = match plan {
        Ok(plan) => plan,
        Err(why) => return ClosePlanOutcome::Failed(why),
    };
    let asks = if agreed == Some(&plan) {
        None
    } else {
        plan.question()
    };
    if let Some(asks) = asks {
        ClosePlanOutcome::Ask { plan, asks }
    } else {
        ClosePlanOutcome::Act(plan.into_act())
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum FlowSkillsKind {
    Ship,
    Review,
}

impl FlowSkillsKind {
    fn defaults(
        self,
        defaults: luned::api::FlowDefaults,
    ) -> Result<Option<Vec<SkillName>>, String> {
        match self {
            Self::Ship => flows::parse_skill_selection(&defaults.ship_review_skills).map(Some),
            Self::Review => defaults
                .review_skills
                .map(|selection| {
                    ReviewSkills::parse_selection(&selection.skills)
                        .map(|skills| skills.iter().cloned().collect())
                })
                .transpose(),
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
enum FlowSkillsTarget {
    StartFlow {
        on: Machine,
        worktree: WorktreeId,
        mode: FlowMode,
        prompt: Option<String>,
    },
    PullLink {
        on: Machine,
        project: Option<ProjectId>,
        target: PullTarget,
        kind: FlowSkillsKind,
    },
    PastedWork {
        context: Box<Context>,
        work: Work,
        kind: FlowSkillsKind,
    },
}

impl FlowSkillsTarget {
    fn kind(&self) -> FlowSkillsKind {
        match self {
            FlowSkillsTarget::StartFlow { .. } => FlowSkillsKind::Ship,
            FlowSkillsTarget::PullLink { kind, .. } | FlowSkillsTarget::PastedWork { kind, .. } => {
                *kind
            }
        }
    }

    fn machine(&self) -> &Machine {
        match self {
            FlowSkillsTarget::StartFlow { on, .. } | FlowSkillsTarget::PullLink { on, .. } => on,
            FlowSkillsTarget::PastedWork { context, .. } => context.machine(),
        }
    }
}

#[derive(Debug)]
struct FlowSkillsPromptBack {
    prompt: Prompt,
    on: Machine,
    aimed: ChainTarget,
    back: PromptBack,
}

#[derive(Debug)]
enum FlowSkillsBack {
    Search,
    Prompt(Box<FlowSkillsPromptBack>),
}

#[derive(Debug)]
struct FlowSkillsState {
    target: FlowSkillsTarget,
    search: skills::Search,
    defaults: Vec<SkillName>,
    checked: Vec<SkillName>,
    touched: bool,
    error: Option<String>,
    back: FlowSkillsBack,
}

impl FlowSkillsState {
    fn new(
        target: FlowSkillsTarget,
        dir: Dir,
        ask: skills::AskId,
        agent: agents::Harness,
        back: FlowSkillsBack,
    ) -> FlowSkillsState {
        let defaults = match target.kind() {
            FlowSkillsKind::Ship => FlowSpec::default_spec().default_review_skills(),
            FlowSkillsKind::Review => flows::default_review_skills().iter().cloned().collect(),
        };
        FlowSkillsState {
            target,
            search: skills::Search::new(dir, ask, agent),
            checked: defaults.clone(),
            defaults,
            touched: false,
            error: None,
            back,
        }
    }

    fn kind(&self) -> FlowSkillsKind {
        self.target.kind()
    }

    fn title(&self) -> &'static str {
        match self.kind() {
            FlowSkillsKind::Ship => "Ship skills",
            FlowSkillsKind::Review => "Review skills",
        }
    }

    fn enter_label(&self) -> &'static str {
        match self.kind() {
            FlowSkillsKind::Ship => {
                if self.checked.is_empty() {
                    "Skip review"
                } else {
                    "Ship"
                }
            }
            FlowSkillsKind::Review => "Review",
        }
    }

    fn found(
        &mut self,
        ask: skills::AskId,
        agent: agents::Harness,
        skills: Result<Vec<skills::Skill>, String>,
        default_skills: Result<Option<Vec<SkillName>>, String>,
    ) {
        if !self.search.expects(ask, agent) {
            return;
        }
        match default_skills {
            Ok(Some(configured)) => {
                assert!(configured.len() <= flows::STAGE_SKILLS_MAX);
                self.defaults = configured;
                if !self.touched {
                    self.checked = self.defaults.clone();
                }
            }
            Ok(None) => {}
            Err(why) => {
                if skills.is_ok() {
                    self.error = Some(format!("using built-in defaults: {why}"));
                }
            }
        }
        assert!(self.defaults.len() <= flows::STAGE_SKILLS_MAX);
        assert!(self.checked.len() <= flows::STAGE_SKILLS_MAX);
        let ordered = skills.map(|listed| {
            let mut valid: Vec<skills::Skill> = listed
                .into_iter()
                .filter(|skill| SkillName::parse(skill.name.as_str()).is_ok())
                .filter(|skill| flows::builtin_review_prompt(skill.name.as_str()).is_none())
                .collect();
            for builtin in flows::default_review_skills().iter() {
                valid.push(skills::Skill {
                    name: skills::Name::new(builtin.as_str().to_owned())
                        .expect("valid built-in skill name"),
                    description: flows::builtin_review_prompt(builtin.as_str())
                        .expect("built-in review has a prompt")
                        .description
                        .to_owned(),
                    runs: skills::Runs::ForAnyone,
                });
            }
            let mut out = Vec::with_capacity(valid.len() + self.checked.len());
            for picked in &self.checked {
                if let Some(found) = valid
                    .iter()
                    .find(|skill| skill.name.as_str() == picked.as_str())
                {
                    out.push(found.clone());
                } else if let Some(name) = skills::Name::new(picked.as_str().to_owned()) {
                    let description = if self.defaults.contains(picked) {
                        "(configured default)"
                    } else {
                        "(not found for this harness)"
                    };
                    out.push(skills::Skill {
                        name,
                        description: description.to_owned(),
                        runs: skills::Runs::ForAnyone,
                    });
                }
            }
            for skill in valid {
                if !self
                    .checked
                    .iter()
                    .any(|picked| picked.as_str() == skill.name.as_str())
                {
                    out.push(skill);
                }
            }
            out
        });
        let filled = self.search.fill(ask, agent, ordered);
        assert!(
            filled,
            "search.expects(ask, agent) guaranteed fill succeeds"
        );
    }

    fn toggle_skill_name(&mut self, raw: &str) {
        assert!(self.checked.len() <= flows::STAGE_SKILLS_MAX);
        self.error = None;
        let Ok(skill) = SkillName::parse(raw) else {
            return;
        };
        self.touched = true;
        if let Some(pos) = self.checked.iter().position(|existing| existing == &skill) {
            self.checked.remove(pos);
        } else if self.checked.len() >= flows::STAGE_SKILLS_MAX {
            self.error = Some(format!(
                "at most {} skills can be picked",
                flows::STAGE_SKILLS_MAX
            ));
        } else {
            self.checked.push(skill);
        }
        assert!(self.checked.len() <= flows::STAGE_SKILLS_MAX);
    }

    fn toggle_selected(&mut self) {
        let Some(chosen) = self.search.chosen() else {
            return;
        };
        let name = chosen.name.as_str().to_owned();
        self.toggle_skill_name(&name);
    }

    fn click_skill(&mut self, name: &skills::Name) {
        if self.search.select(name).is_some() {
            self.toggle_skill_name(name.as_str());
        }
    }

    fn clear_all(&mut self) {
        self.touched = true;
        self.error = None;
        self.checked.clear();
    }

    fn confirm(
        mut self,
        agent: agents::Harness,
        use_defaults: bool,
        origin: Origin,
    ) -> Result<Picked, Box<FlowSkillsState>> {
        let harness = match FlowHarness::of(agent) {
            Ok(harness) => harness,
            Err(why) => {
                self.error = Some(why);
                return Err(Box::new(self));
            }
        };
        if self.kind() == FlowSkillsKind::Review
            && !use_defaults
            && self.touched
            && self.checked.is_empty()
        {
            self.error = Some("pick at least one skill to review".to_owned());
            return Err(Box::new(self));
        }
        let to_ship = |checked: Vec<SkillName>, touched: bool| -> ShipReviewSkills {
            if use_defaults || !touched {
                ShipReviewSkills::Default
            } else {
                ShipReviewSkills::from_list(checked)
                    .expect("FlowSkillsState keeps checked skills unique and bounded")
            }
        };
        let to_review = |checked: Vec<SkillName>, touched: bool| -> Option<ReviewSkills> {
            if use_defaults || !touched {
                None
            } else {
                Some(
                    ReviewSkills::from_list(checked)
                        .expect("FlowSkillsState keeps checked skills unique and bounded"),
                )
            }
        };
        let picked = match self.target {
            FlowSkillsTarget::StartFlow {
                on,
                worktree,
                mode,
                prompt,
            } => Picked::Done {
                done: Done::StartFlow {
                    on,
                    worktree,
                    harness,
                    start: FlowStart::Ship {
                        mode,
                        prompt,
                        skills: to_ship(self.checked, self.touched),
                        terms: Box::default(),
                    },
                    go: None,
                },
                origin,
            },
            FlowSkillsTarget::PullLink {
                on,
                project,
                target,
                kind,
            } => {
                let pulls = match kind {
                    FlowSkillsKind::Ship => {
                        Pulls::ship(harness, to_ship(self.checked, self.touched))
                    }
                    FlowSkillsKind::Review => {
                        Pulls::review(harness, to_review(self.checked, self.touched))
                    }
                };
                Picked::Done {
                    done: Done::Pull {
                        on,
                        project,
                        target,
                        pulls,
                    },
                    origin,
                }
            }
            FlowSkillsTarget::PastedWork {
                context,
                work,
                kind,
            } => {
                let pulls = match kind {
                    FlowSkillsKind::Ship => {
                        Pulls::ship(harness, to_ship(self.checked, self.touched))
                    }
                    FlowSkillsKind::Review => {
                        Pulls::review(harness, to_review(self.checked, self.touched))
                    }
                };
                Picked::Pull {
                    context: *context,
                    work,
                    pulls,
                }
            }
        };
        Ok(picked)
    }
}

impl CommandStage {
    fn search() -> CommandStage {
        CommandStage::Search {
            error: None,
            harness_override: None,
        }
    }

    fn search_error(error: String) -> CommandStage {
        CommandStage::Search {
            error: Some(error),
            harness_override: None,
        }
    }
}

#[derive(Clone, Copy)]
enum ActiveList<'a> {
    PickWorktreeProject {
        rows: &'a Rows<WorktreeProjectKey>,
        query: &'a ProjectQuery,
    },
    PickIssueProject {
        rows: &'a Rows<IssueProjectKey>,
        query: &'a ProjectQuery,
    },
    Projects(&'a str),
    Commands {
        domain: Option<Domain>,
        term: &'a str,
    },
    Worktrees {
        scope: Option<&'a Scope>,
        term: &'a str,
    },
    Agents(&'a str),
    History {
        on: &'a Machine,
        scope: &'a SessionScope,
        harness: Option<agents::Harness>,
        term: &'a str,
    },
    Machines(&'a str),
    Files(&'a str),
    Devices(&'a str),
}

impl<'a> ActiveList<'a> {
    fn term(self) -> &'a str {
        match self {
            ActiveList::PickWorktreeProject { query, .. }
            | ActiveList::PickIssueProject { query, .. } => query.as_str(),
            ActiveList::Projects(term)
            | ActiveList::Commands { term, .. }
            | ActiveList::Worktrees { term, .. }
            | ActiveList::Agents(term)
            | ActiveList::History { term, .. }
            | ActiveList::Machines(term)
            | ActiveList::Files(term)
            | ActiveList::Devices(term) => term,
        }
    }
}

enum DrawStage<'a> {
    Prompt {
        prompt: &'a Prompt,
        on: &'a Machine,
        aimed: &'a ChainTarget,
    },
    Skills {
        skills: &'a SkillsChain,
    },
    FlowSkills {
        skills: &'a FlowSkillsState,
    },
    CloseAsk {
        scope: close::Scope,
        asks: &'a str,
    },
    TrustQuickCommand {
        command: &'a QuickCommand,
        action: run_cli::TrustAction,
        config: &'a CheckoutConfig,
    },
    Swept {
        swept: &'a Swept,
    },
    Waiting {
        wait: &'a Wait,
    },
    List {
        active: ActiveList<'a>,
        error: Option<&'a str>,
    },
}

enum RenameRow<'a> {
    Worktree(&'a Machine, &'a WorktreePlace),
    Project(&'a Machine, &'a ProjectRow),
}

struct Shot {
    rows: Vec<attached::Row>,
}

impl fmt::Debug for Shot {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "Shot {{ rows: {} }}", self.rows.len())
    }
}

impl Shot {
    fn of(bytes: &[u8], size: Size) -> Result<Option<Shot>, String> {
        let lines = screen::read(bytes, size)?;
        let used: Vec<bool> = lines.iter().map(screen::used).collect();
        let Some(first) = used.iter().position(|used| *used) else {
            return Ok(None);
        };
        let last = used
            .iter()
            .rposition(|used| *used)
            .expect("a screen with a used line has a last used line");
        assert!(first <= last, "lines {first}..={last}");
        assert!(last < lines.len(), "line {last} of {}", lines.len());
        let end = last + 1;
        let first = first.max(end.saturating_sub(PEEK_LINES_MAX));
        let rows: Vec<attached::Row> = lines
            .into_iter()
            .take(end)
            .skip(first)
            .map(attached::Row::from)
            .collect();
        assert_eq!(rows.len(), end - first);
        assert!(!rows.is_empty(), "a shot has a row");
        assert!(rows.len() <= PEEK_LINES_MAX, "{} rows", rows.len());
        Ok(Some(Shot { rows }))
    }

    fn show_top(&self, buffer: &mut Buffer, area: Rect) {
        screen::show(&self.rows, buffer, area);
    }

    fn show_bottom(&self, buffer: &mut Buffer, area: Rect) {
        let top = self.rows.len().saturating_sub(usize::from(area.height));
        screen::show(&self.rows[top..], buffer, area);
    }
}

#[derive(Debug)]
enum Peek {
    Reading,
    Ready { shot: Shot },
    Blank,
    Failed(String),
}

impl Peek {
    fn of(dump: &ScreenDump) -> Peek {
        match Shot::of(dump.vt().as_bytes(), dump.size()) {
            Ok(Some(shot)) => Peek::Ready { shot },
            Ok(None) => Peek::Blank,
            Err(why) => Peek::Failed(why),
        }
    }
}

#[derive(Debug)]
enum Contents {
    Reading,
    Ready { total: usize, shot: Shot },
    Empty,
    Failed(String),
}

impl Contents {
    fn of(listed: &str) -> Contents {
        let entries: Vec<&str> = listed
            .lines()
            .filter(|line| !line.trim().is_empty())
            .collect();
        let shown = &entries[..entries.len().min(PEEK_LINES_MAX)];
        let line_bytes_max = shown.iter().map(|line| line.len()).max().unwrap_or(0);
        let within = |cells: usize| {
            let cells = cells.clamp(1, usize::from(SIDE_MAX));
            u16::try_from(cells)
                .ok()
                .and_then(Side::new)
                .expect("a side clamped to 1..=SIDE_MAX")
        };
        let listing = Size {
            columns: within(line_bytes_max),
            rows: within(shown.len()),
        };
        match Shot::of(shown.join("\r\n").as_bytes(), listing) {
            Ok(Some(shot)) => Contents::Ready {
                total: entries.len(),
                shot,
            },
            Ok(None) => Contents::Empty,
            Err(why) => Contents::Failed(why),
        }
    }
}

type Looked = (Machine, ProjectId, Option<TerminalKey>);

type Located = (Machine, Dir);

type PreviewedFile = (Machine, WorktreeId, RelativePath);

type Found = (Option<Used>, label::Named, Vec<String>, Key);

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Fill {
    Blank,
    Rule,
}

impl Fill {
    fn least(self) -> usize {
        match self {
            Fill::Blank => 1,
            Fill::Rule => 1 + "─".width() + HERE.width() + 1,
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
enum Preview {
    Screen(Looked),
    Dir(Located),
    File(PreviewedFile),
}

#[derive(Debug)]
enum FilePreview {
    Reading,
    Text {
        lines: Vec<Line<'static>>,
        truncated: bool,
        total_bytes: u64,
    },
    Binary {
        total_bytes: u64,
    },
    Failed(String),
}

impl FilePreview {
    fn of(path: &RelativePath, read: Result<ReadFileContent, String>) -> Self {
        match read {
            Ok(ReadFileContent {
                total_bytes,
                body: FileBody::Text { content, truncated },
            }) => FilePreview::Text {
                lines: file_view::highlight_snippet(path, &content, PEEK_LINES_MAX),
                truncated,
                total_bytes,
            },
            Ok(ReadFileContent {
                total_bytes,
                body: FileBody::Binary,
            }) => FilePreview::Binary { total_bytes },
            Err(why) => FilePreview::Failed(why),
        }
    }
}

#[derive(Debug, Default)]
enum FilesLookup {
    #[default]
    Idle,
    Asking {
        number: u64,
        target: FileTarget,
    },
    Listed {
        target: FileTarget,
        files: ListedWorktreeFiles,
    },
    Failed {
        target: FileTarget,
        why: String,
    },
}

#[derive(Debug, Default)]
enum DevicesLookup {
    #[default]
    Idle,
    Asking {
        number: u64,
    },
    Listed(Vec<ListedDevice>),
    Failed(String),
}

#[derive(Debug)]
enum Lookup {
    Asking(u64),
    Listed(repositories::Found),
    Failed(String),
}

#[derive(Debug)]
enum GitHubLookup {
    Asking(u64),
    Listed(repositories::FoundGitHub),
    Failed(String),
}

#[derive(Debug, Default)]
enum HistoryLookup {
    #[default]
    Idle,
    Debouncing {
        due: Instant,
        shown: Option<ListedSessions>,
    },
    Asking {
        number: u64,
        about: SessionsAsk,
        shown: Option<ListedSessions>,
    },
    Listed(ListedSessions),
    Failed(String),
}

#[derive(Debug)]
struct ListedSessions {
    about: SessionsAsk,
    page: SessionsPage,
}

impl HistoryLookup {
    fn shown(&self) -> Option<&ListedSessions> {
        match self {
            HistoryLookup::Listed(shown) => Some(shown),
            HistoryLookup::Debouncing { shown, .. } | HistoryLookup::Asking { shown, .. } => {
                shown.as_ref()
            }
            HistoryLookup::Idle | HistoryLookup::Failed(_) => None,
        }
    }

    fn into_shown(self) -> Option<ListedSessions> {
        match self {
            HistoryLookup::Listed(shown) => Some(shown),
            HistoryLookup::Debouncing { shown, .. } | HistoryLookup::Asking { shown, .. } => shown,
            HistoryLookup::Idle | HistoryLookup::Failed(_) => None,
        }
    }
}

enum Resumes {
    Focus(ViewPlace),
    In {
        folder: projects::Dir,
        worktree: Option<WorktreeId>,
    },
    Refused(&'static str),
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
struct Dirty {
    worktrees: Option<bool>,
    agents: Option<bool>,
    projects: Option<bool>,
    actions: Option<bool>,
    history: Option<bool>,
    machines: Option<bool>,
    files: Option<bool>,
    devices: Option<bool>,
}

impl Dirty {
    fn mark(slot: &mut Option<bool>, snap: bool) {
        *slot = Some(slot.unwrap_or(false) || snap);
    }

    fn mark_all(&mut self, snap: bool) {
        Self::mark(&mut self.worktrees, snap);
        Self::mark(&mut self.agents, snap);
        Self::mark(&mut self.projects, snap);
        Self::mark(&mut self.actions, snap);
        Self::mark(&mut self.history, snap);
        Self::mark(&mut self.machines, snap);
        Self::mark(&mut self.files, snap);
        Self::mark(&mut self.devices, snap);
    }

    fn mark_worktrees(&mut self, snap: bool) {
        Self::mark(&mut self.worktrees, snap);
    }

    fn mark_projects(&mut self, snap: bool) {
        Self::mark(&mut self.projects, snap);
    }

    fn mark_actions(&mut self, snap: bool) {
        Self::mark(&mut self.actions, snap);
    }

    fn mark_history(&mut self, snap: bool) {
        Self::mark(&mut self.history, snap);
    }

    fn mark_files(&mut self, snap: bool) {
        Self::mark(&mut self.files, snap);
    }

    fn mark_devices(&mut self, snap: bool) {
        Self::mark(&mut self.devices, snap);
    }
}

#[cfg(test)]
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
struct RebuildCounts {
    worktrees: usize,
    agents: usize,
    projects: usize,
    actions: usize,
    history: usize,
    machines: usize,
    files: usize,
    devices: usize,
    pick_project: usize,
}

#[derive(Debug)]
pub struct Picker {
    number: u64,
    mode: Mode,
    term: SingleLine<TYPED_BYTES_MAX>,
    listing: Listing,
    lookups: HashMap<Machine, Lookup>,
    lookups_sent: u64,
    skills_asked: Option<skills::AskId>,
    github_lookups: HashMap<Machine, GitHubLookup>,
    github_lookups_sent: u64,
    history_lookup: HistoryLookup,
    history_asks_sent: u64,
    history_preview_scroll: Cell<usize>,
    files_lookup: FilesLookup,
    files_asks_sent: u64,
    devices_lookup: DevicesLookup,
    devices_asks_sent: u64,
    revoking_devices: HashSet<DeviceId>,
    worktrees: Rows,
    agents: Rows,
    projects: Rows<ProjectKey>,
    history: Rows<HistoryKey>,
    machines: Rows<MachineKey>,
    files: Rows<FileKey>,
    devices: Rows<DeviceKey>,
    dirty: Dirty,
    #[cfg(test)]
    rebuild_counts: RebuildCounts,
    peeks: HashMap<Looked, Peek>,
    contents: HashMap<Located, Contents>,
    file_previews: HashMap<PreviewedFile, FilePreview>,
    wanted: Option<(Preview, Instant)>,
    asking: Vec<Ask>,
    aim: Machine,
    aiming: bool,
    palette: Palette,
    actions: Rows,
    quick_commands: Vec<Arc<QuickCommand>>,
    untrusted_configs: Vec<CheckoutConfig>,
    quick_commands_asks_sent: u64,
}

#[derive(Debug)]
struct Scope {
    on: Machine,
    project: ProjectId,
    back: Back,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Back {
    Close,
    To(BrowseKind),
}

impl Picker {
    pub fn opening(
        number: u64,
        listing: Listing,
        (on, project): (Machine, ProjectId),
        palette: Palette,
    ) -> Picker {
        let aim = on.clone();
        let mode = Mode::Browse {
            browse: Browse::Worktrees {
                scope: Some(Scope {
                    on,
                    project,
                    back: Back::Close,
                }),
            },
            stage: BrowseStage::search(),
        };
        Picker::open_with(number, mode, listing, aim, palette)
    }

    pub fn new_worktree_in(
        number: u64,
        listing: Listing,
        aim: Machine,
        palette: Palette,
    ) -> Picker {
        let mode = Mode::Commands {
            domain: None,
            stage: CommandStage::PickProject {
                kind: PickProjectKind::of(ProjectPurpose::NewWorktree),
                query: ProjectQuery::default(),
                back: ChainBack::Close,
            },
        };
        Picker::open_with(number, mode, listing, aim, palette)
    }

    pub fn file_issue(number: u64, listing: Listing, aim: Machine, palette: Palette) -> Picker {
        let mode = Mode::Commands {
            domain: None,
            stage: CommandStage::PickProject {
                kind: PickProjectKind::of(ProjectPurpose::FileIssue),
                query: ProjectQuery::default(),
                back: ChainBack::Close,
            },
        };
        Picker::open_with(number, mode, listing, aim, palette)
    }

    pub fn open(
        number: u64,
        list: List,
        listing: Listing,
        aim: Machine,
        palette: Palette,
    ) -> Picker {
        let mode = Mode::of(list, &listing, &aim);
        Picker::open_with(number, mode, listing, aim, palette)
    }

    fn open_with(
        number: u64,
        mode: Mode,
        listing: Listing,
        aim: Machine,
        palette: Palette,
    ) -> Picker {
        let mut picker = Picker {
            number,
            mode,
            term: SingleLine::new(),
            listing,
            lookups: HashMap::new(),
            lookups_sent: 0,
            skills_asked: None,
            github_lookups: HashMap::new(),
            github_lookups_sent: 0,
            history_lookup: HistoryLookup::Idle,
            history_asks_sent: 0,
            history_preview_scroll: Cell::new(0),
            files_lookup: FilesLookup::Idle,
            files_asks_sent: 0,
            devices_lookup: DevicesLookup::Idle,
            devices_asks_sent: 0,
            revoking_devices: HashSet::new(),
            worktrees: Rows::default(),
            agents: Rows::default(),
            projects: Rows::default(),
            history: Rows::default(),
            machines: Rows::default(),
            files: Rows::default(),
            devices: Rows::default(),
            dirty: Dirty::default(),
            #[cfg(test)]
            rebuild_counts: RebuildCounts::default(),
            peeks: HashMap::new(),
            contents: HashMap::new(),
            file_previews: HashMap::new(),
            wanted: None,
            asking: Vec::new(),
            aim,
            aiming: true,
            palette,
            actions: Rows::default(),
            quick_commands: Vec::new(),
            untrusted_configs: Vec::new(),
            quick_commands_asks_sent: 0,
        };
        picker.ask_repositories();
        if matches!(
            picker.mode,
            Mode::Browse {
                browse: Browse::Projects,
                ..
            }
        ) {
            picker.ask_github_repositories();
        }
        picker.ask_sessions();
        picker.ask_quick_commands();
        picker.ask_worktree_files();
        picker.ask_devices();
        picker.rebuild(true);
        picker
    }

    pub fn number(&self) -> u64 {
        self.number
    }

    pub fn asks(&mut self) -> Vec<Ask> {
        std::mem::take(&mut self.asking)
    }

    pub fn listed(&mut self, listing: Listing) {
        self.listing = listing;
        let machines = self.machines();
        self.lookups.retain(|on, _| machines.contains(on));
        self.github_lookups.retain(|on, _| machines.contains(on));
        self.ask_repositories();
        if matches!(
            self.mode,
            Mode::Browse {
                browse: Browse::Projects,
                ..
            }
        ) {
            self.ask_github_repositories();
        }
        self.rebuild(false);
    }

    fn machines(&self) -> Vec<Machine> {
        self.listing.machines()
    }

    fn each(&self) -> impl Iterator<Item = (Machine, &Runs)> {
        let others = self.listing.remotes.iter();
        let others = others.map(|(destination, runs)| (Machine::Remote(destination.clone()), runs));
        std::iter::once((Machine::Local, &self.listing.local)).chain(others)
    }

    fn runs(&self, on: &Machine) -> Option<&Runs> {
        match on {
            Machine::Local => Some(&self.listing.local),
            Machine::Remote(destination) => {
                let mut remotes = self.listing.remotes.iter();
                remotes
                    .find(|(at, _)| at == destination)
                    .map(|(_, runs)| runs)
            }
        }
    }

    fn shelved(&self, on: &Machine) -> Option<&Shelved> {
        self.listing.shelved(on)
    }

    fn projects_on(&self, on: &Machine) -> &[Housed] {
        self.shelved(on)
            .map_or(&[][..], |shelved| &shelved.projects)
    }

    pub(crate) fn found_on(&self, on: &Machine) -> &[Repository] {
        match self.lookups.get(on) {
            Some(Lookup::Listed(found)) => &found.repositories,
            Some(Lookup::Asking(_) | Lookup::Failed(_)) | None => &[],
        }
    }

    fn github_found_on(&self, on: &Machine) -> Option<&repositories::FoundGitHub> {
        match self.github_lookups.get(on) {
            Some(GitHubLookup::Listed(found)) => Some(found),
            Some(GitHubLookup::Asking(_) | GitHubLookup::Failed(_)) | None => None,
        }
    }

    fn owned_on(&self, on: &Machine) -> Option<&OwnedFolder> {
        match self.lookups.get(on) {
            Some(Lookup::Listed(found)) => found.owned.as_ref(),
            Some(Lookup::Asking(_) | Lookup::Failed(_)) | None => None,
        }
    }

    fn housed(&self, on: &Machine, project: &ProjectRow) -> Option<&Housed> {
        self.listing.housed(on, project.id())
    }

    fn worktree(&self, on: &Machine, place: &WorktreePlace) -> Option<&Worktree> {
        let worktrees = self.housed(on, &place.project)?.worktrees();
        worktrees
            .iter()
            .find(|worktree| worktree.id == place.worktree)
    }

    fn row_housed(&self, on: &Machine, project: &ProjectRow) -> &Housed {
        self.housed(on, project)
            .expect("a housed project row is rebuilt with the listing that holds it")
    }

    fn row_worktree(&self, on: &Machine, place: &WorktreePlace) -> &Worktree {
        let worktree = self.worktree(on, place);
        worktree.expect("a worktree's row is rebuilt with the listing that holds it")
    }

    fn out_of_reach(&self, on: &Machine) -> Option<String> {
        self.shelved(on)?.reach.away_word()?;
        Some(format!(
            "luned does not reach {} now",
            self.machine_name(on)
        ))
    }

    fn is_shown(&self, on: &Machine, place: &WorktreePlace) -> bool {
        self.listing
            .shown
            .as_ref()
            .is_some_and(|(at, shown)| at == on && shown.same(place))
    }

    fn focus(&self, on: &Machine, worktree: &Worktree) -> Option<TerminalKey> {
        let here = self.here_view(on).map(|place| place.view().key());
        let focused = here.filter(|terminal| worktree.terminals.contains(terminal));
        focused.or_else(|| worktree.terminals.first().copied())
    }

    fn seated(&self, on: &Machine, place: &TerminalPlace) -> Option<&Seated> {
        self.runs(on)?
            .agents
            .iter()
            .find(|seated| seated.place.same(place))
    }

    fn ask_repositories(&mut self) {
        for on in self.machines() {
            if !self.lookups.contains_key(&on) {
                self.lookups_sent += 1;
                let ask = self.lookups_sent;
                self.lookups.insert(on.clone(), Lookup::Asking(ask));
                self.asking.push(Ask::Repositories { on, ask });
            }
        }
    }

    fn ask_github_repositories(&mut self) {
        for on in self.machines() {
            if !self.github_lookups.contains_key(&on) {
                self.github_lookups_sent += 1;
                let ask = self.github_lookups_sent;
                self.github_lookups
                    .insert(on.clone(), GitHubLookup::Asking(ask));
                self.asking.push(Ask::GitHubRepositories { on, ask });
            }
        }
    }

    fn sessions_wanted(&self) -> Option<SessionsAsk> {
        let Mode::Browse {
            browse: Browse::History { on, scope, harness },
            ..
        } = &self.mode
        else {
            return None;
        };
        Some(SessionsAsk {
            on: on.clone(),
            scope: scope.clone(),
            harness: *harness,
            query: self.term.as_str().trim().to_owned(),
        })
    }

    fn ask_sessions(&mut self) {
        let Some(wanted) = self.sessions_wanted() else {
            return;
        };
        self.history_lookup = match std::mem::take(&mut self.history_lookup) {
            HistoryLookup::Asking {
                number,
                about,
                shown,
            } if about == wanted => HistoryLookup::Asking {
                number,
                about,
                shown,
            },
            before => match before.into_shown() {
                Some(shown) if shown.about == wanted => HistoryLookup::Listed(shown),
                shown => self.search_sessions(wanted, shown),
            },
        };
    }

    fn search_sessions(
        &mut self,
        about: SessionsAsk,
        shown: Option<ListedSessions>,
    ) -> HistoryLookup {
        self.history_asks_sent += 1;
        let number = self.history_asks_sent;
        self.dirty.mark_history(true);
        self.asking.push(Ask::Sessions {
            ask: number,
            about: about.clone(),
        });
        HistoryLookup::Asking {
            number,
            about,
            shown,
        }
    }

    fn debounce_sessions(&mut self) {
        let Some(wanted) = self.sessions_wanted() else {
            return;
        };
        let shown = std::mem::take(&mut self.history_lookup).into_shown();
        let listed = shown.as_ref().is_some_and(|shown| shown.about == wanted);
        self.history_lookup = HistoryLookup::Debouncing {
            due: Instant::now() + SESSIONS_DEBOUNCE,
            shown,
        };
        if listed || wanted.query.is_empty() {
            self.ask_sessions();
        }
    }

    fn search_now(&mut self) {
        self.ask_sessions();
        self.rebuild_active_if_dirty();
        self.follow();
    }

    fn heard_sessions(&mut self, ask: u64, found: Result<SessionsPage, String>) {
        let about = match &self.history_lookup {
            HistoryLookup::Asking { number, about, .. } if *number == ask => about.clone(),
            _ => return,
        };
        self.history_lookup = match found {
            Ok(page) => HistoryLookup::Listed(ListedSessions { about, page }),
            Err(why) => HistoryLookup::Failed(why),
        };
        self.dirty.mark_history(true);
        self.rebuild_active_if_dirty();
        self.follow();
    }

    fn ask_worktree_files(&mut self) {
        let Mode::Browse {
            browse: Browse::Files(target),
            ..
        } = &self.mode
        else {
            return;
        };
        let Some(target) = target.clone() else {
            if !matches!(self.files_lookup, FilesLookup::Idle) {
                self.files_lookup = FilesLookup::Idle;
                self.dirty.mark_files(true);
            }
            return;
        };
        match &self.files_lookup {
            FilesLookup::Asking { target: asked, .. }
            | FilesLookup::Listed { target: asked, .. }
                if *asked == target =>
            {
                return;
            }
            FilesLookup::Asking { .. }
            | FilesLookup::Listed { .. }
            | FilesLookup::Failed { .. }
            | FilesLookup::Idle => {}
        }
        self.files_asks_sent += 1;
        let ask = self.files_asks_sent;
        self.files_lookup = FilesLookup::Asking {
            number: ask,
            target: target.clone(),
        };
        self.dirty.mark_files(true);
        self.asking.push(Ask::WorktreeFiles {
            on: target.on,
            worktree: target.worktree,
            ask,
        });
    }

    fn retry_files(&mut self) {
        self.ask_worktree_files();
        self.rebuild_active_if_dirty();
        self.follow();
    }

    fn heard_worktree_files(
        &mut self,
        on: Machine,
        worktree: WorktreeId,
        ask: u64,
        found: Result<ListedWorktreeFiles, String>,
    ) {
        let target = FileTarget { on, worktree };
        let matches_ask = matches!(
            &self.files_lookup,
            FilesLookup::Asking {
                number,
                target: asked,
            } if *number == ask && *asked == target
        );
        if !matches_ask {
            return;
        }
        self.files_lookup = match found {
            Ok(files) => FilesLookup::Listed { target, files },
            Err(why) => FilesLookup::Failed { target, why },
        };
        self.dirty.mark_files(true);
        self.rebuild_active_if_dirty();
        self.follow();
    }

    fn ask_devices(&mut self) {
        if !matches!(
            self.mode,
            Mode::Browse {
                browse: Browse::Devices,
                ..
            }
        ) {
            return;
        }
        match self.devices_lookup {
            DevicesLookup::Asking { .. } | DevicesLookup::Listed(_) => return,
            DevicesLookup::Idle | DevicesLookup::Failed(_) => {}
        }
        self.force_ask_devices();
    }

    fn force_ask_devices(&mut self) {
        if !matches!(
            self.mode,
            Mode::Browse {
                browse: Browse::Devices,
                ..
            }
        ) {
            return;
        }
        self.devices_asks_sent = self
            .devices_asks_sent
            .checked_add(1)
            .expect("devices ask counter never overflows u64");
        let ask = self.devices_asks_sent;
        self.devices_lookup = DevicesLookup::Asking { number: ask };
        self.dirty.mark_devices(true);
        self.asking.push(Ask::Devices { ask });
    }

    fn retry_devices(&mut self) {
        self.force_ask_devices();
        self.rebuild_active_if_dirty();
        self.follow();
    }

    fn heard_devices(&mut self, ask: u64, found: Result<Vec<ListedDevice>, String>) {
        if !matches!(self.devices_lookup, DevicesLookup::Asking { number } if number == ask) {
            return;
        }
        self.devices_lookup = match found {
            Ok(devices) => {
                assert!(devices.len() <= DEVICES_MAX);
                DevicesLookup::Listed(devices)
            }
            Err(why) => DevicesLookup::Failed(why),
        };
        self.dirty.mark_devices(true);
        self.rebuild_active_if_dirty();
        self.follow();
    }

    pub fn heard_device_revoked(&mut self, id: &DeviceId, state: DeviceRevokeState) {
        self.revoking_devices.remove(id);
        assert!(self.revoking_devices.len() <= DEVICES_MAX);
        if state == DeviceRevokeState::Removed
            && let DevicesLookup::Listed(devices) = &mut self.devices_lookup
        {
            devices.retain(|device| &device.id != id);
            self.dirty.mark_devices(false);
            self.rebuild_active_if_dirty();
            self.follow();
        }
    }

    pub fn heard(&mut self, heard: Heard) -> Picked {
        match heard {
            Heard::Peek {
                on,
                project,
                asked,
                peek,
            } => {
                let peek = match peek {
                    Ok((_, dump)) => Peek::of(&dump),
                    Err(why) => Peek::Failed(why),
                };
                self.peeks.insert((on, project, asked), peek);
            }
            Heard::Repositories { on, ask, found } => {
                if !matches!(self.lookups.get(&on), Some(Lookup::Asking(asked)) if *asked == ask) {
                    return Picked::Nothing;
                }
                let lookup = match found {
                    Ok(found) => Lookup::Listed(found),
                    Err(why) => Lookup::Failed(why),
                };
                self.lookups.insert(on, lookup);
                self.refresh_projects_after_lookup();
            }
            Heard::GitHubRepositories { on, ask, found } => {
                if !matches!(
                    self.github_lookups.get(&on),
                    Some(GitHubLookup::Asking(asked)) if *asked == ask
                ) {
                    return Picked::Nothing;
                }
                let lookup = match found {
                    Ok(found) => GitHubLookup::Listed(found),
                    Err(why) => GitHubLookup::Failed(why),
                };
                self.github_lookups.insert(on, lookup);
                self.refresh_projects_after_lookup();
            }
            Heard::Sessions { ask, found } => self.heard_sessions(ask, found),
            Heard::WorktreeFiles {
                on,
                worktree,
                ask,
                found,
            } => self.heard_worktree_files(on, worktree, ask, found),
            Heard::Devices { ask, found } => self.heard_devices(ask, found),
            Heard::FilePreview {
                on,
                worktree,
                path,
                read,
            } => {
                let preview = FilePreview::of(&path, read);
                self.file_previews.insert((on, worktree, path), preview);
            }
            Heard::Listed { on, path, listed } => {
                let contents = match listed {
                    Ok(listed) => Contents::of(&listed),
                    Err(why) => Contents::Failed(why),
                };
                self.contents.insert((on, path), contents);
            }
            Heard::Skills { agent, ask, skills } => {
                assert!(
                    self.skills_asked.is_some_and(|last| ask <= last),
                    "a skills reply ({ask}) arrived ahead of skills_asked ({:?})",
                    self.skills_asked
                );
                if self.skills_asked != Some(ask) {
                    return Picked::Nothing;
                }
                if let Mode::Commands {
                    stage: CommandStage::Skills { skills: chain, .. },
                    ..
                } = &mut self.mode
                {
                    chain.found(ask, agent, skills);
                }
            }
            Heard::FlowSkills {
                agent,
                ask,
                skills,
                default_skills,
            } => {
                assert!(
                    self.skills_asked.is_some_and(|last| ask <= last),
                    "a skills reply ({ask}) arrived ahead of skills_asked ({:?})",
                    self.skills_asked
                );
                if self.skills_asked != Some(ask) {
                    return Picked::Nothing;
                }
                if let Mode::Commands {
                    stage: CommandStage::FlowSkills(state),
                    ..
                } = &mut self.mode
                {
                    state.found(ask, agent, skills, default_skills);
                }
            }
            Heard::QuickCommands { ask, found } => {
                if ask != self.quick_commands_asks_sent {
                    return Picked::Nothing;
                }
                self.heard_quick_commands(found);
            }
        }
        Picked::Nothing
    }

    fn heard_quick_commands(&mut self, found: Result<QuickCommandsFound, String>) {
        let trouble = match found {
            Ok(QuickCommandsFound { loaded, untrusted }) => {
                self.quick_commands = loaded.commands.into_iter().map(Arc::new).collect();
                self.untrusted_configs = untrusted;
                self.dirty.mark_actions(false);
                self.rebuild_active_if_dirty();
                match loaded.warnings.as_slice() {
                    [] => None,
                    [only] => Some(only.clone()),
                    [first, rest @ ..] => Some(format!(
                        "{first} (and {} more: `lune run --list` says each)",
                        rest.len()
                    )),
                }
            }
            Err(why) => Some(why),
        };
        if let Some(trouble) = trouble
            && let Mode::Commands {
                stage:
                    CommandStage::Search {
                        error: error @ None,
                        ..
                    },
                ..
            } = &mut self.mode
        {
            *error = Some(format!("quick commands: {}", escape_for_display(&trouble)));
        }
    }

    fn ask_quick_commands(&mut self) {
        if !matches!(self.mode, Mode::Commands { .. }) {
            return;
        }
        self.quick_commands_asks_sent = self.quick_commands_asks_sent.saturating_add(1);
        self.asking.push(Ask::QuickCommands {
            on: self.palette.context.machine().clone(),
            dir: self
                .palette
                .context
                .worktree_row()
                .map(|worktree| worktree.folder.clone()),
            ask: self.quick_commands_asks_sent,
        });
    }

    fn trigger_quick_command(
        &mut self,
        command: Arc<QuickCommand>,
        action: QuickCommandAction,
    ) -> Picked {
        let QuickCommandAction::Run(mode) = action else {
            return Picked::QuickCommand(QuickCommandPick::Copy {
                text: command.insert_text(),
            });
        };
        let execution = match QuickCommandExecution::resolve(
            &command,
            mode,
            self.quick_command_override_for(&command),
            self.palette.agent.harness(),
        ) {
            Ok(execution) => execution,
            Err(why) => {
                self.set_search_error(why);
                return Picked::Nothing;
            }
        };
        if let Some(config) = command.source.checkout()
            && self.untrusted_configs.contains(config)
        {
            if let Err(why) = plan_quick_command(&self.palette.context, &command.label, &execution)
            {
                self.set_search_error(why);
                return Picked::Nothing;
            }
            let previous_override = self.take_search_harness_override();
            let config = config.clone();
            self.set_command_stage(CommandStage::TrustQuickCommand {
                command,
                execution,
                config,
                previous_override,
            });
            return Picked::Nothing;
        }
        Picked::QuickCommand(QuickCommandPick::Run(Box::new(QuickCommandRun {
            context: self.palette.context.clone(),
            label: command.label.clone(),
            execution,
            trusts: None,
        })))
    }

    fn trust_quick_command_key(
        &mut self,
        key: &KeyEvent,
        command: Arc<QuickCommand>,
        execution: QuickCommandExecution,
        config: CheckoutConfig,
        previous_override: Option<PromptHarnessOverride>,
        shortcuts: SingleKeyShortcuts,
    ) -> Picked {
        if key.kind == KeyEventKind::Press {
            match menu::PaneKey::of(key, shortcuts) {
                menu::PaneKey::Shortcut('y' | 'Y') | menu::PaneKey::Ctrl('y') => {
                    return Picked::QuickCommand(QuickCommandPick::Run(Box::new(
                        QuickCommandRun {
                            context: self.palette.context.clone(),
                            label: command.label.clone(),
                            execution,
                            trusts: Some(config),
                        },
                    )));
                }
                menu::PaneKey::Bare(KeyCode::Esc | KeyCode::Backspace)
                | menu::PaneKey::Shortcut('n' | 'N') => {
                    self.set_search_harness_override(previous_override);
                    self.sync_quick_command_harness_override();
                    return Picked::Nothing;
                }
                _ => {}
            }
        }
        self.set_command_stage(CommandStage::TrustQuickCommand {
            command,
            execution,
            config,
            previous_override,
        });
        Picked::Nothing
    }

    fn set_command_stage(&mut self, next: CommandStage) {
        let Mode::Commands { stage, .. } = &mut self.mode else {
            unreachable!("command stage updated only in command mode");
        };
        *stage = next;
    }

    fn set_search_error(&mut self, error: String) {
        let harness_override = self.take_search_harness_override();
        self.set_command_stage(CommandStage::Search {
            error: Some(error),
            harness_override,
        });
    }

    fn set_browse_stage(&mut self, next: BrowseStage) {
        let Mode::Browse { stage, .. } = &mut self.mode else {
            unreachable!("browse stage updated only in browse mode");
        };
        *stage = next;
    }

    pub fn key(&mut self, key: &KeyEvent, shortcuts: SingleKeyShortcuts) -> Picked {
        let control = key.modifiers == KeyModifiers::CONTROL;
        if control && key.code == KeyCode::Char('c') {
            self.cancel_skills_ask();
            return Picked::Close;
        }
        self.aiming = false;
        let picked = match &mut self.mode {
            Mode::Commands { stage, .. } => {
                let stage = std::mem::replace(stage, CommandStage::search());
                self.command_key(key, stage, shortcuts)
            }
            Mode::Browse { stage, .. } => {
                let stage = std::mem::replace(stage, BrowseStage::search());
                self.browse_key(key, stage, shortcuts)
            }
        };
        self.rebuild_active_if_dirty();
        self.follow();
        picked
    }

    fn browse_key(
        &mut self,
        key: &KeyEvent,
        stage: BrowseStage,
        shortcuts: SingleKeyShortcuts,
    ) -> Picked {
        match stage {
            BrowseStage::Search { error: _ } => self.search_key(key),
            BrowseStage::Planning {
                on,
                session,
                scope,
                agreed,
            } => {
                if key.code != KeyCode::Esc {
                    self.set_browse_stage(BrowseStage::Planning {
                        on,
                        session,
                        scope,
                        agreed,
                    });
                }
                Picked::Nothing
            }
            BrowseStage::Asking {
                on,
                session,
                scope,
                plan,
                asks,
            } => {
                if key.kind == KeyEventKind::Press {
                    match menu::PaneKey::of(key, shortcuts) {
                        menu::PaneKey::Shortcut('y') | menu::PaneKey::Ctrl('y') => {
                            return self.plan_browse(on, session, scope, Some(plan));
                        }
                        menu::PaneKey::Bare(KeyCode::Esc | KeyCode::Backspace)
                        | menu::PaneKey::Shortcut('n') => {
                            return Picked::Nothing;
                        }
                        _ => {}
                    }
                }
                self.set_browse_stage(BrowseStage::Asking {
                    on,
                    session,
                    scope,
                    plan,
                    asks,
                });
                Picked::Nothing
            }
            BrowseStage::Prompt { .. } if (key.code, key.modifiers) == actions::PALETTE => {
                Picked::Close
            }
            BrowseStage::Prompt { prompt, on, aimed } => {
                match prompt.key(key, &on, &mut self.palette.agent) {
                    Prompted::Typing(prompt) => {
                        self.set_browse_stage(BrowseStage::Prompt { prompt, on, aimed });
                        Picked::Nothing
                    }
                    Prompted::Switched(prompt, harness) => {
                        self.set_browse_stage(BrowseStage::Prompt { prompt, on, aimed });
                        Picked::KeepAgent(harness)
                    }
                    Prompted::Back => Picked::Nothing,
                    Prompted::Close => Picked::Close,
                    Prompted::Done(done) => Picked::Done {
                        done,
                        origin: self.palette.context.origin(),
                    },
                }
            }
        }
    }

    fn command_key(
        &mut self,
        key: &KeyEvent,
        stage: CommandStage,
        shortcuts: SingleKeyShortcuts,
    ) -> Picked {
        match stage {
            CommandStage::Search {
                error: _,
                harness_override,
            } => {
                self.set_search_harness_override(harness_override);
                self.search_key(key)
            }
            CommandStage::Planning { .. }
            | CommandStage::Asking { .. }
            | CommandStage::Swept(_)
            | CommandStage::PickProject { .. }
            | CommandStage::Prompt { .. }
            | CommandStage::Skills { .. }
            | CommandStage::FlowSkills(_)
            | CommandStage::TrustQuickCommand { .. }
                if (key.code, key.modifiers) == actions::PALETTE =>
            {
                self.cancel_skills_ask();
                Picked::Close
            }
            CommandStage::Planning {
                on,
                session,
                scope,
                agreed,
            } => {
                let back = bare_press(key) && matches!(key.code, KeyCode::Esc | KeyCode::Backspace);
                if !back {
                    self.set_command_stage(CommandStage::Planning {
                        on,
                        session,
                        scope,
                        agreed,
                    });
                }
                Picked::Nothing
            }
            CommandStage::Asking {
                on,
                session,
                scope,
                plan,
                asks,
            } => self.palette_asking_key(key, on, session, scope, plan, asks, shortcuts),
            CommandStage::TrustQuickCommand {
                command,
                execution,
                config,
                previous_override,
            } => self.trust_quick_command_key(
                key,
                command,
                execution,
                config,
                previous_override,
                shortcuts,
            ),
            CommandStage::Swept(swept) => {
                let (stage, picked) = Picker::swept_key(key, swept, shortcuts);
                self.set_command_stage(stage);
                picked
            }
            CommandStage::Waiting { slot, wait } => {
                let (stage, picked) = self.waiting_key(key, slot, wait);
                self.set_command_stage(stage);
                picked
            }
            CommandStage::Skills { mut skills, on } if key.code == KeyCode::Tab && plain(key) => {
                self.palette.agent = self.palette.agent.next();
                let harness = self.palette.agent.harness();
                let (dir, ask) = skills.refind(|| self.next_skills_ask(), harness);
                let dir = dir.clone();
                self.enqueue_skills(on.clone(), dir, harness, ask);
                self.set_command_stage(CommandStage::Skills { skills, on });
                Picked::KeepAgent(harness)
            }
            CommandStage::PickProject {
                mut kind,
                query,
                back,
            } => {
                kind.clear_error();
                self.pick_project_key(key, kind, query, back)
            }
            CommandStage::Prompt {
                prompt,
                on,
                aimed,
                back,
            } => {
                let saved_prompt = prompt.clone();
                match prompt.key(key, &on, &mut self.palette.agent) {
                    Prompted::Typing(prompt) => {
                        self.set_command_stage(CommandStage::Prompt {
                            prompt,
                            on,
                            aimed,
                            back,
                        });
                        Picked::Nothing
                    }
                    Prompted::Switched(prompt, harness) => {
                        self.set_command_stage(CommandStage::Prompt {
                            prompt,
                            on,
                            aimed,
                            back,
                        });
                        Picked::KeepAgent(harness)
                    }
                    Prompted::Back => {
                        match back {
                            PromptBack::Search => {}
                            PromptBack::PickProject {
                                query,
                                back,
                                selected,
                            } => {
                                let (built, aimed) = self.worktree_project_rows(query.as_str());
                                let mut rows = Rows::default();
                                rows.replace(built, Some(&selected), aimed.unwrap_or(0));
                                self.set_command_stage(CommandStage::PickProject {
                                    kind: PickProjectKind::NewWorktree { error: None, rows },
                                    query,
                                    back,
                                });
                            }
                        }
                        Picked::Nothing
                    }
                    Prompted::Close => Picked::Close,
                    Prompted::Done(done) => match done {
                        Done::StartFlow {
                            on: target_on,
                            worktree,
                            start: FlowStart::Ship { mode, prompt, .. },
                            ..
                        } => {
                            self.open_flow_skills(
                                FlowSkillsTarget::StartFlow {
                                    on: target_on,
                                    worktree,
                                    mode,
                                    prompt,
                                },
                                FlowSkillsBack::Prompt(Box::new(FlowSkillsPromptBack {
                                    prompt: saved_prompt,
                                    on,
                                    aimed,
                                    back,
                                })),
                            );
                            Picked::Nothing
                        }
                        Done::Pull {
                            on: target_on,
                            project,
                            target,
                            pulls: Pulls::Ship { .. },
                        } => {
                            self.open_flow_skills(
                                FlowSkillsTarget::PullLink {
                                    on: target_on,
                                    project,
                                    target,
                                    kind: FlowSkillsKind::Ship,
                                },
                                FlowSkillsBack::Prompt(Box::new(FlowSkillsPromptBack {
                                    prompt: saved_prompt,
                                    on,
                                    aimed,
                                    back,
                                })),
                            );
                            Picked::Nothing
                        }
                        Done::Pull {
                            on: target_on,
                            project,
                            target,
                            pulls: Pulls::Review { .. },
                        } => {
                            self.open_flow_skills(
                                FlowSkillsTarget::PullLink {
                                    on: target_on,
                                    project,
                                    target,
                                    kind: FlowSkillsKind::Review,
                                },
                                FlowSkillsBack::Prompt(Box::new(FlowSkillsPromptBack {
                                    prompt: saved_prompt,
                                    on,
                                    aimed,
                                    back,
                                })),
                            );
                            Picked::Nothing
                        }
                        other => Picked::Done {
                            done: other,
                            origin: self.palette.context.origin(),
                        },
                    },
                }
            }
            CommandStage::FlowSkills(skills) => self.flow_skills_key(key, skills),
            CommandStage::Skills { skills, on } => {
                let harness = self.palette.agent.harness();
                match skills.key(key, &on, harness) {
                    SkillKeyed::Stays(skills) => {
                        self.set_command_stage(CommandStage::Skills { skills, on });
                        Picked::Nothing
                    }
                    SkillKeyed::Back => {
                        self.cancel_skills_ask();
                        Picked::Nothing
                    }
                    SkillKeyed::Close => {
                        self.cancel_skills_ask();
                        Picked::Close
                    }
                    SkillKeyed::Done(done) => {
                        self.cancel_skills_ask();
                        Picked::Done {
                            done,
                            origin: self.palette.context.origin(),
                        }
                    }
                }
            }
        }
    }

    fn pick_project_key(
        &mut self,
        key: &KeyEvent,
        mut kind: PickProjectKind,
        mut query: ProjectQuery,
        back: ChainBack,
    ) -> Picked {
        let (stage, rebuild) = match key.code {
            KeyCode::Down => {
                kind.step(1);
                (CommandStage::PickProject { kind, query, back }, false)
            }
            KeyCode::Up => {
                kind.step(-1);
                (CommandStage::PickProject { kind, query, back }, false)
            }
            KeyCode::Enter if plain(key) => {
                let (stage, picked) = self.pick_project_enter(kind, query, back);
                self.set_command_stage(stage);
                return picked;
            }
            _ => match query.edit(key) {
                QueryKey::Changed => (CommandStage::PickProject { kind, query, back }, true),
                QueryKey::Unchanged => (CommandStage::PickProject { kind, query, back }, false),
                QueryKey::Back => {
                    return match back {
                        ChainBack::Search => {
                            assert!(
                                matches!(
                                    self.mode,
                                    Mode::Commands {
                                        stage: CommandStage::Search { .. },
                                        ..
                                    }
                                ),
                                "backing out of project picking returns to search"
                            );
                            Picked::Nothing
                        }
                        ChainBack::Close => Picked::Close,
                    };
                }
                QueryKey::Close => return Picked::Close,
            },
        };
        self.set_command_stage(stage);
        if rebuild {
            self.rebuild_pick_project(true);
        }
        Picked::Nothing
    }

    fn pick_project_enter(
        &mut self,
        kind: PickProjectKind,
        query: ProjectQuery,
        back: ChainBack,
    ) -> (CommandStage, Picked) {
        match kind {
            PickProjectKind::FileIssue { rows } => {
                let picked = match rows.selected().map(|row| row.key.clone()) {
                    Some(key) => Picked::Issue(self.issue_repository_for(key)),
                    None => Picked::Nothing,
                };
                (
                    CommandStage::PickProject {
                        kind: PickProjectKind::FileIssue { rows },
                        query,
                        back,
                    },
                    picked,
                )
            }
            PickProjectKind::NewWorktree { rows, .. } => {
                let Some(key) = rows.selected().map(|row| row.key.clone()) else {
                    return (
                        CommandStage::PickProject {
                            kind: PickProjectKind::NewWorktree { error: None, rows },
                            query,
                            back,
                        },
                        Picked::Nothing,
                    );
                };
                let selected = key.clone();
                let (on, target) = match key {
                    WorktreeProjectKey::Existing(IssueProjectKey::Housed { on, goes, .. }) => {
                        let project = goes.project().clone();
                        if let Some(why) = self.row_housed(&on, &project).refuses_new_worktree() {
                            return (
                                CommandStage::PickProject {
                                    kind: PickProjectKind::NewWorktree {
                                        error: Some(why),
                                        rows,
                                    },
                                    query,
                                    back,
                                },
                                Picked::Nothing,
                            );
                        }
                        (on, WorktreeTarget::Project(project))
                    }
                    WorktreeProjectKey::Existing(IssueProjectKey::Repository {
                        on,
                        repository,
                        name,
                    }) => (
                        on,
                        WorktreeTarget::Folder {
                            folder: Folder::from(repository.path()),
                            label: name.to_string(),
                        },
                    ),
                    WorktreeProjectKey::Existing(IssueProjectKey::Absolute { on, dir }) => {
                        let folder = Folder::At(dir);
                        let label = folder.to_string();
                        (on, WorktreeTarget::Folder { folder, label })
                    }
                    WorktreeProjectKey::Home { on, below } => {
                        let folder = Folder::Home(below);
                        let label = folder.to_string();
                        (on, WorktreeTarget::Folder { folder, label })
                    }
                };
                let aimed = target.aimed();
                (
                    CommandStage::Prompt {
                        prompt: Prompt::branch_in(target),
                        on,
                        aimed,
                        back: PromptBack::PickProject {
                            query,
                            back,
                            selected,
                        },
                    },
                    Picked::Nothing,
                )
            }
        }
    }

    fn issue_repository_for(&self, key: IssueProjectKey) -> issue::Repository {
        match key {
            IssueProjectKey::Housed { on, dir, goes } => {
                let housed = self.row_housed(&on, goes.project());
                let focused_project = self.palette.context.machine() == &on
                    && self
                        .palette
                        .context
                        .project()
                        .is_some_and(|project| project.id() == housed.project.id());
                let worktree_dir = if focused_project {
                    self.palette
                        .context
                        .repository()
                        .filter(|repo| {
                            repo.home == housed.dir.as_str()
                                || repo.dir.as_path().starts_with(housed.dir.as_path())
                        })
                        .map(|repo| repo.dir)
                        .or_else(|| {
                            let worktree = self.palette.context.worktree_id()?;
                            housed
                                .worktrees()
                                .iter()
                                .find(|it| it.id == worktree)
                                .map(|it| it.folder.clone())
                        })
                } else {
                    None
                };
                let dir = worktree_dir.unwrap_or_else(|| match &goes {
                    Goes::Last(place) => self.row_worktree(&on, place).folder.clone(),
                    Goes::Home(_) => housed
                        .unopened_folders()
                        .first()
                        .cloned()
                        .unwrap_or_else(|| dir.clone()),
                });
                issue::Repository {
                    on,
                    dir,
                    home: housed.dir.to_string(),
                    name: housed.project.listed().name().to_string(),
                }
            }
            IssueProjectKey::Repository {
                on,
                repository,
                name,
            } => {
                let dir = repository.path().clone();
                issue::Repository {
                    on,
                    home: dir.to_string(),
                    dir,
                    name: name.to_string(),
                }
            }
            IssueProjectKey::Absolute { on, dir } => {
                let home = dir.to_string();
                let name = luned::prunes::name_of(&home).to_owned();
                issue::Repository {
                    on,
                    dir,
                    home,
                    name,
                }
            }
        }
    }

    pub fn paste(&mut self, text: &str) {
        self.aiming = false;
        match &mut self.mode {
            Mode::Commands {
                stage: CommandStage::Search { error, .. },
                ..
            }
            | Mode::Browse {
                stage: BrowseStage::Search { error },
                ..
            } => {
                *error = None;
                self.edit_term(|term| term.push_str(text));
            }
            Mode::Commands {
                stage: CommandStage::PickProject { kind, query, .. },
                ..
            } => {
                kind.clear_error();
                query.paste(text);
                self.rebuild_pick_project(true);
            }
            Mode::Commands {
                stage: CommandStage::Prompt { prompt, .. },
                ..
            }
            | Mode::Browse {
                stage: BrowseStage::Prompt { prompt, .. },
                ..
            } => prompt.paste(text),
            Mode::Commands {
                stage: CommandStage::Skills { skills, .. },
                ..
            } => skills.paste(text),
            Mode::Commands {
                stage: CommandStage::FlowSkills(skills),
                ..
            } => {
                skills.error = None;
                skills.search.push_str(text);
            }
            Mode::Commands {
                stage:
                    CommandStage::Planning { .. }
                    | CommandStage::Asking { .. }
                    | CommandStage::TrustQuickCommand { .. }
                    | CommandStage::Swept(_)
                    | CommandStage::Waiting { .. },
                ..
            }
            | Mode::Browse {
                stage: BrowseStage::Planning { .. } | BrowseStage::Asking { .. },
                ..
            } => {}
        }
    }

    pub fn scroll(&mut self, by: isize) {
        self.aiming = false;
        match &mut self.mode {
            Mode::Commands {
                stage: CommandStage::Search { .. } | CommandStage::PickProject { .. },
                ..
            }
            | Mode::Browse {
                stage: BrowseStage::Search { .. },
                ..
            } => {
                self.step_rows(by);
                self.follow();
            }
            Mode::Commands {
                stage: CommandStage::Skills { skills, .. },
                ..
            } => skills.scroll(by),
            Mode::Commands {
                stage: CommandStage::FlowSkills(skills),
                ..
            } => skills.search.move_by(by),
            Mode::Commands {
                stage:
                    CommandStage::Planning { .. }
                    | CommandStage::Asking { .. }
                    | CommandStage::TrustQuickCommand { .. }
                    | CommandStage::Swept(_)
                    | CommandStage::Waiting { .. }
                    | CommandStage::Prompt { .. },
                ..
            }
            | Mode::Browse {
                stage:
                    BrowseStage::Planning { .. }
                    | BrowseStage::Asking { .. }
                    | BrowseStage::Prompt { .. },
                ..
            } => {}
        }
    }

    pub fn click(&mut self, pick: Pick, shortcuts: SingleKeyShortcuts) -> Picked {
        let pick = match pick {
            Pick::Key(key) => return self.key(&key, shortcuts),
            Pick::Skill(name) => return self.pick_skill(&name),
            Pick::Flow(worktree) => return self.pick_flow(worktree, shortcuts),
            other => other,
        };
        match &mut self.mode {
            Mode::Commands { stage, .. } => {
                match std::mem::replace(stage, CommandStage::search()) {
                    CommandStage::PickProject {
                        mut kind,
                        query,
                        back,
                    } => {
                        let Pick::ProjectRow(row) = pick else {
                            self.set_command_stage(CommandStage::PickProject { kind, query, back });
                            return Picked::Nothing;
                        };
                        let matched = match &mut kind {
                            PickProjectKind::NewWorktree { rows, .. } => {
                                if let Some(at) = rows
                                    .rows
                                    .iter()
                                    .position(|it| it.key.to_project_key().same(&row))
                                {
                                    rows.at = Some(at);
                                    true
                                } else {
                                    false
                                }
                            }
                            PickProjectKind::FileIssue { rows } => {
                                if let Some(at) = rows
                                    .rows
                                    .iter()
                                    .position(|it| it.key.to_project_key().same(&row))
                                {
                                    rows.at = Some(at);
                                    true
                                } else {
                                    false
                                }
                            }
                        };
                        if !matched {
                            self.set_command_stage(CommandStage::PickProject { kind, query, back });
                            return Picked::Nothing;
                        }
                        self.aiming = false;
                        self.follow();
                        let (next, picked) = self.pick_project_enter(kind, query, back);
                        self.set_command_stage(next);
                        picked
                    }
                    CommandStage::Search {
                        error,
                        harness_override,
                    } => {
                        let Pick::Row(row) = pick else {
                            self.set_command_stage(CommandStage::Search {
                                error,
                                harness_override,
                            });
                            return Picked::Nothing;
                        };
                        let Some(at) = self.actions.rows.iter().position(|it| it.key.same(&row))
                        else {
                            self.set_command_stage(CommandStage::Search {
                                error,
                                harness_override,
                            });
                            return Picked::Nothing;
                        };
                        self.set_search_harness_override(harness_override);
                        self.actions.at = Some(at);
                        self.sync_quick_command_harness_override();
                        self.aiming = false;
                        self.follow();
                        self.enter()
                    }
                    other @ (CommandStage::Planning { .. }
                    | CommandStage::Asking { .. }
                    | CommandStage::TrustQuickCommand { .. }
                    | CommandStage::Swept(_)
                    | CommandStage::Waiting { .. }
                    | CommandStage::Prompt { .. }
                    | CommandStage::Skills { .. }
                    | CommandStage::FlowSkills(_)) => {
                        self.set_command_stage(other);
                        Picked::Nothing
                    }
                }
            }
            Mode::Browse { browse, stage } => {
                match std::mem::replace(stage, BrowseStage::search()) {
                    BrowseStage::Search { error } => {
                        match (browse, pick) {
                            (Browse::Projects, Pick::ProjectRow(row)) => {
                                let Some(at) =
                                    self.projects.rows.iter().position(|it| it.key.same(&row))
                                else {
                                    self.set_browse_stage(BrowseStage::Search { error });
                                    return Picked::Nothing;
                                };
                                self.projects.at = Some(at);
                            }
                            (Browse::Worktrees { .. }, Pick::Row(row)) => {
                                let Some(at) =
                                    self.worktrees.rows.iter().position(|it| it.key.same(&row))
                                else {
                                    self.set_browse_stage(BrowseStage::Search { error });
                                    return Picked::Nothing;
                                };
                                self.worktrees.at = Some(at);
                            }
                            (Browse::Agents, Pick::Row(row)) => {
                                let Some(at) =
                                    self.agents.rows.iter().position(|it| it.key.same(&row))
                                else {
                                    self.set_browse_stage(BrowseStage::Search { error });
                                    return Picked::Nothing;
                                };
                                self.agents.at = Some(at);
                            }
                            (Browse::History { .. }, Pick::HistoryRow(row)) => {
                                let Some(at) =
                                    self.history.rows.iter().position(|it| it.key.same(&row))
                                else {
                                    self.set_browse_stage(BrowseStage::Search { error });
                                    return Picked::Nothing;
                                };
                                self.history.at = Some(at);
                                self.history_preview_scroll.set(0);
                            }
                            (Browse::Machines, Pick::MachineRow(row)) => {
                                let Some(at) =
                                    self.machines.rows.iter().position(|it| it.key.same(&row))
                                else {
                                    self.set_browse_stage(BrowseStage::Search { error });
                                    return Picked::Nothing;
                                };
                                self.machines.at = Some(at);
                            }
                            (Browse::Files(_), Pick::FileRow(row)) => {
                                let Some(at) =
                                    self.files.rows.iter().position(|it| it.key.same(&row))
                                else {
                                    self.set_browse_stage(BrowseStage::Search { error });
                                    return Picked::Nothing;
                                };
                                self.files.at = Some(at);
                            }
                            (Browse::Devices, Pick::DeviceRow(row)) => {
                                let Some(at) =
                                    self.devices.rows.iter().position(|it| it.key.same(&row))
                                else {
                                    self.set_browse_stage(BrowseStage::Search { error });
                                    return Picked::Nothing;
                                };
                                self.devices.at = Some(at);
                            }
                            _ => {
                                self.set_browse_stage(BrowseStage::Search { error });
                                return Picked::Nothing;
                            }
                        }
                        self.aiming = false;
                        self.follow();
                        self.enter()
                    }
                    other @ (BrowseStage::Planning { .. }
                    | BrowseStage::Asking { .. }
                    | BrowseStage::Prompt { .. }) => {
                        self.set_browse_stage(other);
                        Picked::Nothing
                    }
                }
            }
        }
    }

    fn pick_flow(&mut self, worktree: WorktreeId, shortcuts: SingleKeyShortcuts) -> Picked {
        let Mode::Commands {
            stage: CommandStage::Prompt { prompt, .. },
            ..
        } = &mut self.mode
        else {
            return Picked::Nothing;
        };
        if prompt.light_flow(worktree) {
            self.key(&KeyEvent::from(KeyCode::Enter), shortcuts)
        } else {
            Picked::Nothing
        }
    }

    fn pick_skill(&mut self, name: &skills::Name) -> Picked {
        let Mode::Commands { stage, .. } = &mut self.mode else {
            return Picked::Nothing;
        };
        match stage {
            CommandStage::Skills { skills, on } => {
                self.aiming = false;
                let harness = self.palette.agent.harness();
                let Some(done) = skills.pick(name, on, harness) else {
                    return Picked::Nothing;
                };
                self.cancel_skills_ask();
                self.set_command_stage(CommandStage::search());
                self.follow();
                Picked::Done {
                    done,
                    origin: self.palette.context.origin(),
                }
            }
            CommandStage::FlowSkills(skills) => {
                self.aiming = false;
                skills.click_skill(name);
                Picked::Nothing
            }
            _ => Picked::Nothing,
        }
    }

    fn open_flow_skills(&mut self, target: FlowSkillsTarget, back: FlowSkillsBack) {
        let dir = self
            .palette
            .context
            .link_dir()
            .unwrap_or_else(|| Dir::parse("/").expect("root dir is valid"));
        let harness = self.palette.agent.harness();
        let on = target.machine().clone();
        let kind = target.kind();
        let ask = self.next_skills_ask();
        self.enqueue_flow_skills(on, dir.clone(), harness, ask, kind);
        let state = FlowSkillsState::new(target, dir, ask, harness, back);
        self.set_command_stage(CommandStage::FlowSkills(Box::new(state)));
    }

    fn flow_skills_key(&mut self, key: &KeyEvent, mut skills: Box<FlowSkillsState>) -> Picked {
        let control = key.modifiers == KeyModifiers::CONTROL;
        if key.code == KeyCode::Tab && plain(key) {
            self.palette.agent = self.palette.agent.next();
            let harness = self.palette.agent.harness();
            skills.error = None;
            let ask = self.next_skills_ask();
            skills.search.refind(ask, harness);
            let on = skills.target.machine().clone();
            let dir = skills.search.dir().clone();
            let kind = skills.kind();
            self.enqueue_flow_skills(on, dir, harness, ask, kind);
            self.set_command_stage(CommandStage::FlowSkills(skills));
            return Picked::KeepAgent(harness);
        }
        if control && key.code == KeyCode::Char('d') {
            return self.confirm_flow_skills(skills, true);
        }
        if control && key.code == KeyCode::Char('x') {
            skills.clear_all();
            self.set_command_stage(CommandStage::FlowSkills(skills));
            return Picked::Nothing;
        }
        if control && key.code == KeyCode::Char('n') {
            skills.search.move_by(1);
            self.set_command_stage(CommandStage::FlowSkills(skills));
            return Picked::Nothing;
        }
        if control && key.code == KeyCode::Char('p') {
            skills.search.move_by(-1);
            self.set_command_stage(CommandStage::FlowSkills(skills));
            return Picked::Nothing;
        }
        if !plain(key) {
            self.set_command_stage(CommandStage::FlowSkills(skills));
            return Picked::Nothing;
        }
        match key.code {
            KeyCode::Esc => {
                self.cancel_skills_ask();
                self.restore_flow_skills_back(skills.back);
                Picked::Nothing
            }
            KeyCode::Backspace => {
                skills.error = None;
                if skills.search.pop() {
                    self.set_command_stage(CommandStage::FlowSkills(skills));
                } else {
                    self.cancel_skills_ask();
                    self.restore_flow_skills_back(skills.back);
                }
                Picked::Nothing
            }
            KeyCode::Down => {
                skills.search.move_by(1);
                self.set_command_stage(CommandStage::FlowSkills(skills));
                Picked::Nothing
            }
            KeyCode::Up => {
                skills.search.move_by(-1);
                self.set_command_stage(CommandStage::FlowSkills(skills));
                Picked::Nothing
            }
            KeyCode::Char(' ') => {
                skills.toggle_selected();
                self.set_command_stage(CommandStage::FlowSkills(skills));
                Picked::Nothing
            }
            KeyCode::Enter => self.confirm_flow_skills(skills, false),
            KeyCode::Char(c) => {
                skills.error = None;
                skills.search.push(c);
                self.set_command_stage(CommandStage::FlowSkills(skills));
                Picked::Nothing
            }
            _ => {
                self.set_command_stage(CommandStage::FlowSkills(skills));
                Picked::Nothing
            }
        }
    }

    fn confirm_flow_skills(&mut self, skills: Box<FlowSkillsState>, use_defaults: bool) -> Picked {
        let harness = self.palette.agent.harness();
        let origin = self.palette.context.origin();
        match skills.confirm(harness, use_defaults, origin) {
            Ok(picked) => {
                self.cancel_skills_ask();
                picked
            }
            Err(skills) => {
                self.set_command_stage(CommandStage::FlowSkills(skills));
                Picked::Nothing
            }
        }
    }

    fn restore_flow_skills_back(&mut self, back: FlowSkillsBack) {
        match back {
            FlowSkillsBack::Search => {}
            FlowSkillsBack::Prompt(saved) => {
                let FlowSkillsPromptBack {
                    prompt,
                    on,
                    aimed,
                    back,
                } = *saved;
                self.set_command_stage(CommandStage::Prompt {
                    prompt,
                    on,
                    aimed,
                    back,
                });
            }
        }
    }

    fn next_skills_ask(&mut self) -> skills::AskId {
        let next = self
            .skills_asked
            .map_or_else(skills::AskId::first, skills::AskId::next);
        self.skills_asked = Some(next);
        next
    }

    fn enqueue_skills(
        &mut self,
        on: Machine,
        dir: Dir,
        agent: agents::Harness,
        ask: skills::AskId,
    ) {
        assert_eq!(self.skills_asked, Some(ask));
        self.cancel_skills_ask();
        self.asking.push(Ask::Skills {
            on,
            dir,
            agent,
            ask,
        });
        let queued = self
            .asking
            .iter()
            .filter(|ask| matches!(ask, Ask::Skills { .. } | Ask::FlowSkills { .. }))
            .count();
        assert_eq!(queued, 1);
    }

    fn enqueue_flow_skills(
        &mut self,
        on: Machine,
        dir: Dir,
        agent: agents::Harness,
        ask: skills::AskId,
        kind: FlowSkillsKind,
    ) {
        assert_eq!(self.skills_asked, Some(ask));
        self.cancel_skills_ask();
        self.asking.push(Ask::FlowSkills {
            on,
            dir,
            agent,
            ask,
            kind,
        });
        let queued = self
            .asking
            .iter()
            .filter(|ask| matches!(ask, Ask::Skills { .. } | Ask::FlowSkills { .. }))
            .count();
        assert_eq!(queued, 1);
    }

    fn cancel_skills_ask(&mut self) {
        self.asking
            .retain(|ask| !matches!(ask, Ask::Skills { .. } | Ask::FlowSkills { .. }));
    }

    fn palette_asking_key(
        &mut self,
        key: &KeyEvent,
        on: Machine,
        session: Listed,
        scope: close::Scope,
        plan: Plan,
        asks: String,
        shortcuts: SingleKeyShortcuts,
    ) -> Picked {
        if key.kind == KeyEventKind::Press {
            match menu::PaneKey::of(key, shortcuts) {
                menu::PaneKey::Shortcut('y') | menu::PaneKey::Ctrl('y') => {
                    return self.plan_palette(on, session, scope, Some(plan));
                }
                menu::PaneKey::Shortcut('n')
                | menu::PaneKey::Bare(KeyCode::Backspace | KeyCode::Esc) => {
                    return Picked::Nothing;
                }
                _ => {}
            }
        }
        self.set_command_stage(CommandStage::Asking {
            on,
            session,
            scope,
            plan,
            asks,
        });
        Picked::Nothing
    }

    fn swept_key(
        key: &KeyEvent,
        swept: Swept,
        shortcuts: SingleKeyShortcuts,
    ) -> (CommandStage, Picked) {
        if key.kind == KeyEventKind::Press {
            match menu::PaneKey::of(key, shortcuts) {
                menu::PaneKey::Shortcut('y') | menu::PaneKey::Ctrl('y') => match swept {
                    Swept::Confirmable(sweep) => {
                        return (
                            CommandStage::search(),
                            Picked::StartWait(Box::new(sweep.confirm())),
                        );
                    }
                    Swept::Empty(plan) => {
                        return (CommandStage::Swept(Swept::Empty(plan)), Picked::Nothing);
                    }
                },
                menu::PaneKey::Shortcut('n')
                | menu::PaneKey::Bare(KeyCode::Backspace | KeyCode::Esc) => {
                    return (CommandStage::search(), Picked::Nothing);
                }
                _ => {}
            }
        }
        (CommandStage::Swept(swept), Picked::Nothing)
    }

    fn waiting_key(&self, key: &KeyEvent, slot: WaitSlot, wait: Wait) -> (CommandStage, Picked) {
        if (key.code, key.modifiers) == actions::PALETTE {
            return (CommandStage::Waiting { slot, wait }, Picked::Close);
        }
        if bare_press(key) && matches!(key.code, KeyCode::Backspace | KeyCode::Esc) {
            if wait.is_mutating() {
                let picked = Picked::KeepWaiting {
                    slot,
                    context: self.palette.context.clone(),
                    agent: self.palette.agent,
                    wait: Box::new(wait),
                };
                return (CommandStage::search(), picked);
            }
            return (CommandStage::search(), Picked::ReleaseWait(slot));
        }
        (CommandStage::Waiting { slot, wait }, Picked::Nothing)
    }

    pub fn refresh_ran(&mut self, lookup: impl FnOnce(&Machine, &Listed, TerminalKey) -> Ran) {
        self.palette.context.refresh_ran(lookup);
    }

    pub fn admit_wait(
        &mut self,
        start: StartWait,
        reserve: impl FnOnce() -> Result<WaitSlot, WaitFull>,
    ) -> Option<(MenuId, Machine, WaitingWants)> {
        let Mode::Commands { stage, .. } = &mut self.mode else {
            unreachable!("only the command palette waits on actions");
        };
        assert!(
            !matches!(stage, CommandStage::Waiting { .. }),
            "a palette admits one wait at a time"
        );
        match reserve() {
            Ok(slot) => {
                let menu = slot.menu();
                let (wait, wants) = start.into_parts();
                *stage = CommandStage::Waiting { slot, wait };
                self.follow();
                Some((menu, self.palette.context.machine().clone(), wants))
            }
            Err(full) => {
                *stage = CommandStage::search_error(full.message());
                None
            }
        }
    }

    #[must_use]
    pub fn awaits(&self, menu: MenuId) -> bool {
        matches!(
            &self.mode,
            Mode::Commands {
                stage: CommandStage::Waiting { slot, .. },
                ..
            } if slot.menu() == menu
        )
    }

    #[must_use]
    pub fn into_waiting(self) -> Option<(WaitSlot, WaitingMenu)> {
        let Mode::Commands {
            stage: CommandStage::Waiting { slot, wait },
            ..
        } = self.mode
        else {
            return None;
        };
        let waiting = wait.into_waiting_menu(slot.menu(), self.palette.context, self.palette.agent);
        Some((slot, waiting))
    }

    fn take_wait(&mut self, menu: MenuId) -> Option<(WaitSlot, Wait)> {
        let Mode::Commands { stage, .. } = &mut self.mode else {
            return None;
        };
        if !matches!(stage, CommandStage::Waiting { slot, .. } if slot.menu() == menu) {
            return None;
        }
        let CommandStage::Waiting { slot, wait } = std::mem::replace(stage, CommandStage::search())
        else {
            unreachable!("matched a waiting stage with the requested menu id");
        };
        Some((slot, wait))
    }

    fn finish_wait(&mut self, done: Done) -> Picked {
        match done {
            Done::Wrong(why) => {
                self.set_command_stage(CommandStage::search_error(why));
                Picked::Nothing
            }
            done => Picked::Done {
                done,
                origin: self.palette.context.origin(),
            },
        }
    }

    pub fn prunes(
        &mut self,
        menu: MenuId,
        plan: Result<prunes::Plan, String>,
    ) -> Result<(WaitSlot, Picked), Result<prunes::Plan, String>> {
        let Some((slot, wait)) = self.take_wait(menu) else {
            return Err(plan);
        };
        match wait.finish_prunes(plan) {
            Ok(swept) => {
                self.set_command_stage(CommandStage::Swept(swept));
                Ok((slot, Picked::Nothing))
            }
            Err(why) => {
                self.set_command_stage(CommandStage::search_error(why));
                Ok((slot, Picked::Nothing))
            }
        }
    }

    pub fn pruned(
        &mut self,
        menu: MenuId,
        pruned: Result<prunes::Pruned, prunes::Unpruned>,
    ) -> Result<(WaitSlot, Picked), Result<prunes::Pruned, prunes::Unpruned>> {
        let Some((slot, wait)) = self.take_wait(menu) else {
            return Err(pruned);
        };
        let picked = match wait.finish_pruned(pruned) {
            WaitPruned::Changed(swept) => {
                self.set_command_stage(CommandStage::Swept(swept));
                Picked::Nothing
            }
            WaitPruned::Done(done) => self.finish_wait(done),
            WaitPruned::Failed(why) => {
                self.set_command_stage(CommandStage::search_error(why));
                Picked::Nothing
            }
        };
        Ok((slot, picked))
    }

    pub fn printed(
        &mut self,
        menu: MenuId,
        printed: Result<Printed, String>,
        ran_in: impl FnOnce(&Machine, &Listed, TerminalKey) -> Ran,
    ) -> Result<(WaitSlot, Picked), Result<Printed, String>> {
        let Some((slot, wait)) = self.take_wait(menu) else {
            return Err(printed);
        };
        let on = self.palette.context.machine();
        let harness = self.palette.agent.harness();
        let done = wait.finish_printed(printed, on, harness, ran_in);
        Ok((slot, self.finish_wait(done)))
    }

    pub fn checks(
        &mut self,
        menu: MenuId,
        checks: Result<checks::Failing, String>,
    ) -> Result<(WaitSlot, Picked), Result<checks::Failing, String>> {
        let Some((slot, wait)) = self.take_wait(menu) else {
            return Err(checks);
        };
        let on = self.palette.context.machine();
        let harness = self.palette.agent.harness();
        let done = wait.finish_checks(checks, on, harness);
        Ok((slot, self.finish_wait(done)))
    }

    pub fn rebased(
        &mut self,
        menu: MenuId,
        rebased: Result<Rebased, Unrebased>,
    ) -> Result<(WaitSlot, Picked), Result<Rebased, Unrebased>> {
        let Some((slot, wait)) = self.take_wait(menu) else {
            return Err(rebased);
        };
        let on = self.palette.context.machine();
        let harness = self.palette.agent.harness();
        let done = wait.finish_rebased(rebased, on, harness);
        Ok((slot, self.finish_wait(done)))
    }

    pub fn planned(&mut self, plan: Result<Plan, String>) -> Picked {
        match &mut self.mode {
            Mode::Browse { stage, .. } => {
                if !matches!(stage, BrowseStage::Planning { .. }) {
                    return Picked::Nothing;
                }
                let BrowseStage::Planning {
                    on,
                    session,
                    scope,
                    agreed,
                } = std::mem::replace(stage, BrowseStage::search())
                else {
                    unreachable!("matched a browse planning stage");
                };
                match resolve_close_plan(agreed.as_ref(), plan) {
                    ClosePlanOutcome::Failed(why) => {
                        *stage = BrowseStage::Search { error: Some(why) };
                        Picked::Nothing
                    }
                    ClosePlanOutcome::Ask { plan, asks } => {
                        *stage = BrowseStage::Asking {
                            on,
                            session,
                            scope,
                            plan,
                            asks,
                        };
                        Picked::Nothing
                    }
                    ClosePlanOutcome::Act(act) => Picked::Act { on, act },
                }
            }
            Mode::Commands { stage, .. } => {
                if !matches!(stage, CommandStage::Planning { .. }) {
                    return Picked::Nothing;
                }
                let CommandStage::Planning {
                    on,
                    session,
                    scope,
                    agreed,
                } = std::mem::replace(stage, CommandStage::search())
                else {
                    unreachable!("matched a command planning stage");
                };
                match resolve_close_plan(agreed.as_ref(), plan) {
                    ClosePlanOutcome::Failed(why) => {
                        *stage = CommandStage::search_error(why);
                        Picked::Nothing
                    }
                    ClosePlanOutcome::Ask { plan, asks } => {
                        *stage = CommandStage::Asking {
                            on,
                            session,
                            scope,
                            plan,
                            asks,
                        };
                        Picked::Nothing
                    }
                    ClosePlanOutcome::Act(act) => Picked::Done {
                        done: Done::Act(on, act),
                        origin: self.palette.context.origin(),
                    },
                }
            }
        }
    }

    fn preview_due(&self) -> Option<Instant> {
        let (preview, since) = self.wanted.as_ref()?;
        let asked = match preview {
            Preview::Screen(looked) => self.peeks.contains_key(looked),
            Preview::Dir(located) => self.contents.contains_key(located),
            Preview::File(file) => self.file_previews.contains_key(file),
        };
        (!asked).then(|| *since + PREVIEW_DELAY)
    }

    fn debounce_due(&self) -> Option<Instant> {
        match self.history_lookup {
            HistoryLookup::Debouncing { due, .. } if self.mode.list() == List::History => Some(due),
            _ => None,
        }
    }

    pub fn due(&self) -> Option<Instant> {
        let dues = [self.preview_due(), self.debounce_due()];
        dues.into_iter().flatten().min()
    }

    pub fn ticked(&mut self, now: Instant) {
        if self.debounce_due().is_some_and(|due| now >= due) {
            self.search_now();
        }
        if self.preview_due().is_none_or(|due| now < due) {
            return;
        }
        let Some((preview, _)) = self.wanted.clone() else {
            return;
        };
        match preview {
            Preview::Screen(looked) => {
                if self.peeks.len() >= PEEKS_MAX {
                    self.peeks.clear();
                }
                self.peeks.insert(looked.clone(), Peek::Reading);
                let (on, project, asked) = looked;
                self.asking.push(Ask::Peek { on, project, asked });
            }
            Preview::Dir((on, path)) => {
                if self.contents.len() >= PEEKS_MAX {
                    self.contents.clear();
                }
                self.contents
                    .insert((on.clone(), path.clone()), Contents::Reading);
                self.asking.push(Ask::List { on, path });
            }
            Preview::File((on, worktree, path)) => {
                if self.file_previews.len() >= PEEKS_MAX {
                    self.file_previews.clear();
                }
                self.file_previews
                    .insert((on.clone(), worktree, path.clone()), FilePreview::Reading);
                self.asking.push(Ask::FilePreview { on, worktree, path });
            }
        }
    }

    pub fn area(over: Rect) -> Rect {
        let three_fifths_width = u16::try_from(u32::from(over.width) * 3 / 5)
            .expect("three fifths of a width fits its type");
        let three_fifths_height = u16::try_from(u32::from(over.height) * 3 / 5)
            .expect("three fifths of a height fits its type");
        let width = three_fifths_width.max(over.width.min(PICKER_WIDTH_MIN));
        let x = over.x + (over.width - width) / 2;
        let area = Rect::new(x, over.y + over.height / 5, width, three_fifths_height);
        assert!(
            area.right() <= over.right(),
            "the picker fits the width it is drawn over"
        );
        assert!(
            area.bottom() <= over.bottom(),
            "the picker fits the height it is drawn over"
        );
        area
    }

    fn compact(over: Rect) -> Rect {
        let three_fifths = u16::try_from(u32::from(over.width) * 3 / 5);
        let three_fifths = three_fifths.expect("three fifths of a width fits its type");
        let (fewest, most) = (
            over.width.min(PALETTE_WIDTH_MIN),
            over.width.min(PALETTE_WIDTH_MAX),
        );
        let width = three_fifths.clamp(fewest, most);
        let height = PALETTE_HEIGHT.min(over.height);
        let x = over.x + (over.width - width) / 2;
        let y = (over.y + over.height / 5).min(over.bottom() - height);
        let area = Rect::new(x, y, width, height);
        assert!(
            area.right() <= over.right(),
            "the palette fits the width it is drawn over"
        );
        assert!(
            area.bottom() <= over.bottom(),
            "the palette fits the height it is drawn over"
        );
        area
    }

    pub fn draw(
        &self,
        buffer: &mut Buffer,
        over: Rect,
        wall: SystemTime,
        shortcuts: SingleKeyShortcuts,
    ) -> (Drawn, Cadence, Option<crate::cursor::CursorPlacement>) {
        let mut cadence = Cadence::default();
        let area = match &self.mode {
            Mode::Commands { .. } => Picker::compact(over),
            Mode::Browse { .. } => Picker::area(over),
        };
        let (Some(width), Some(height)) = (area.width.checked_sub(2), area.height.checked_sub(2))
        else {
            return (
                Drawn::Picker {
                    number: self.number,
                    area,
                    spots: Spots::default(),
                },
                cadence,
                None,
            );
        };
        framed(buffer, area, TITLE, "", Vec::new());
        let inner_area = Rect::new(area.x + 1, area.y + 1, width, height);
        let layout = Layout::of(inner_area);
        let layout = if self.mode.previews() {
            layout
        } else {
            Layout {
                results: layout.full,
                preview: None,
                ..layout
            }
        };
        let (active, error) = match self.draw_stage() {
            DrawStage::Prompt { prompt, on, aimed } => {
                let aimed = match aimed {
                    ChainTarget::Palette => self.aimed_at(),
                    ChainTarget::Project(project) => {
                        let named = self.housed(on, project).map_or(project, |it| &it.project);
                        there(named.listed().name().as_str(), on)
                    }
                    ChainTarget::Worktree { place, name } => {
                        let worktree = self.worktree(on, place);
                        there(worktree.map_or(name.as_str(), |it| it.named.name()), on)
                    }
                    ChainTarget::Named(name) => there(name, on),
                };
                let (spots, cursor) =
                    self.draw_prompt_chain(buffer, &layout, prompt, &aimed, shortcuts);
                return (
                    Drawn::Picker {
                        number: self.number,
                        area,
                        spots,
                    },
                    cadence,
                    cursor,
                );
            }
            DrawStage::Skills { skills } => {
                let aimed = self.aimed_at();
                let (spots, cursor) =
                    self.draw_skills_chain(buffer, &layout, skills, &aimed, shortcuts);
                return (
                    Drawn::Picker {
                        number: self.number,
                        area,
                        spots,
                    },
                    cadence,
                    cursor,
                );
            }
            DrawStage::FlowSkills { skills } => {
                let aimed = self.aimed_at();
                let (spots, cursor) =
                    self.draw_flow_skills(buffer, &layout, skills, &aimed, shortcuts);
                return (
                    Drawn::Picker {
                        number: self.number,
                        area,
                        spots,
                    },
                    cadence,
                    cursor,
                );
            }
            DrawStage::CloseAsk { scope, asks } => {
                let aimed = self.aimed_at();
                let spots = self.draw_panel(
                    buffer,
                    inner_area,
                    layout.help,
                    scope.title(),
                    &aimed,
                    shortcuts,
                    |size| menu::wrap(asks, size.columns, Style::new().fg(NAME)),
                );
                let cursor = crate::cursor::navigation_on_row(buffer, inner_area, inner_area.y);
                return (
                    Drawn::Picker {
                        number: self.number,
                        area,
                        spots,
                    },
                    cadence,
                    cursor,
                );
            }
            DrawStage::TrustQuickCommand {
                command,
                action,
                config,
            } => {
                let aimed = self.aimed_at();
                let title = match config.file {
                    CheckoutFile::Repository => "Trust repository commands",
                    CheckoutFile::Local => "Trust local commands",
                };
                let spots = self.draw_panel(
                    buffer,
                    inner_area,
                    layout.help,
                    title,
                    &aimed,
                    shortcuts,
                    |size| trust_lines(command, config, action, size),
                );
                let cursor = crate::cursor::navigation_on_row(buffer, inner_area, inner_area.y);
                return (
                    Drawn::Picker {
                        number: self.number,
                        area,
                        spots,
                    },
                    cadence,
                    cursor,
                );
            }
            DrawStage::Swept { swept } => {
                let spots = self.draw_panel(
                    buffer,
                    inner_area,
                    layout.help,
                    "Delete merged",
                    swept.repository_name(),
                    shortcuts,
                    |size| swept.lines(size),
                );
                let cursor = crate::cursor::navigation_on_row(buffer, inner_area, inner_area.y);
                return (
                    Drawn::Picker {
                        number: self.number,
                        area,
                        spots,
                    },
                    cadence,
                    cursor,
                );
            }
            DrawStage::Waiting { wait } => {
                let frame = sidebar::frame(wall);
                cadence.spin();
                let aimed = self.aimed_at();
                let right = wait.right(&self.palette.context).unwrap_or(&aimed);
                let doing = wait.doing(&self.palette.context);
                let spots = self.draw_panel(
                    buffer,
                    inner_area,
                    layout.help,
                    wait.title(),
                    right,
                    shortcuts,
                    |size| menu::waiting(&doing, size.columns, Style::new().fg(NAME), frame),
                );
                let cursor = crate::cursor::navigation_on_row(buffer, inner_area, inner_area.y);
                return (
                    Drawn::Picker {
                        number: self.number,
                        area,
                        spots,
                    },
                    cadence,
                    cursor,
                );
            }
            DrawStage::List { active, error } => (active, error),
        };
        let mut spots = Spots::default();
        if let Some(results) = layout.results {
            let inner = usize::from(results.width.saturating_sub(2));
            let rows = usize::from(results.height.saturating_sub(2));
            let notes = self.notes(active, error, inner);
            let (body, picks, body_cadence) =
                self.body(active, inner, rows.saturating_sub(notes.len()), wall);
            cadence.merge(body_cadence);
            let mut count = self.list_count(active);
            if matches!(active, ActiveList::History { .. })
                && matches!(self.history_lookup, HistoryLookup::Asking { .. })
            {
                cadence.spin();
                let glyph = SpinnerFrame::at(wall).glyph();
                count = if count.is_empty() {
                    glyph.to_owned()
                } else {
                    format!("{glyph} {count}")
                };
            }
            let (lines, body_at) = anchored(notes, body, rows);
            let results_title = self.results_title(active);
            framed(buffer, results, &results_title, &count, lines);
            spots.extend(picks.down(body_at).placed(results.inner(Margin::new(1, 1))));
        }
        if let Some(preview) = layout.preview {
            cadence.merge(self.draw_preview(buffer, preview, wall));
        }
        let (prompt, cursor_col) =
            self.prompt(active, usize::from(layout.input.width.saturating_sub(2)));
        let title = match active {
            ActiveList::PickWorktreeProject { .. } | ActiveList::PickIssueProject { .. } => {
                "Project".to_owned()
            }
            ActiveList::Commands {
                domain: Some(domain),
                ..
            } => domain.name().to_owned(),
            ActiveList::Commands { domain: None, .. } => self.aimed_at(),
            ActiveList::Worktrees { .. } => BrowseKind::Worktrees.title().to_owned(),
            ActiveList::Agents(_) => BrowseKind::Agents.title().to_owned(),
            ActiveList::Projects(_) => BrowseKind::Projects.title().to_owned(),
            ActiveList::History { .. } => BrowseKind::History.title().to_owned(),
            ActiveList::Machines(_) => BrowseKind::Machines.title().to_owned(),
            ActiveList::Files(_) => BrowseKind::Files.title().to_owned(),
            ActiveList::Devices(_) => BrowseKind::Devices.title().to_owned(),
        };
        let input_right = self.palette_agent_harness().map(agents::name);
        let cursor = draw_input(
            buffer,
            &layout,
            &title,
            input_right.unwrap_or(""),
            prompt,
            cursor_col,
        );
        spots.extend(self.draw_help(buffer, layout.help, shortcuts));
        (
            Drawn::Picker {
                number: self.number,
                area,
                spots,
            },
            cadence,
            cursor,
        )
    }

    fn draw_stage(&self) -> DrawStage<'_> {
        match &self.mode {
            Mode::Commands { stage, .. } => match stage {
                CommandStage::Prompt {
                    prompt, on, aimed, ..
                } => DrawStage::Prompt { prompt, on, aimed },
                CommandStage::Skills { skills, .. } => DrawStage::Skills { skills },
                CommandStage::FlowSkills(skills) => DrawStage::FlowSkills { skills },
                CommandStage::Asking { scope, asks, .. } => DrawStage::CloseAsk {
                    scope: *scope,
                    asks,
                },
                CommandStage::TrustQuickCommand {
                    command,
                    execution,
                    config,
                    ..
                } => DrawStage::TrustQuickCommand {
                    command,
                    action: execution.trust_action(),
                    config,
                },
                CommandStage::Swept(swept) => DrawStage::Swept { swept },
                CommandStage::Waiting { wait, .. } => DrawStage::Waiting { wait },
                CommandStage::PickProject {
                    kind: PickProjectKind::NewWorktree { error, rows },
                    query,
                    ..
                } => DrawStage::List {
                    active: ActiveList::PickWorktreeProject { rows, query },
                    error: error.as_deref(),
                },
                CommandStage::PickProject {
                    kind: PickProjectKind::FileIssue { rows },
                    query,
                    ..
                } => DrawStage::List {
                    active: ActiveList::PickIssueProject { rows, query },
                    error: None,
                },
                CommandStage::Search { error, .. } => DrawStage::List {
                    active: self.search_list(),
                    error: error.as_deref(),
                },
                CommandStage::Planning { .. } => DrawStage::List {
                    active: self.search_list(),
                    error: None,
                },
            },
            Mode::Browse { stage, .. } => match stage {
                BrowseStage::Prompt { prompt, on, aimed } => {
                    DrawStage::Prompt { prompt, on, aimed }
                }
                BrowseStage::Search { error } => DrawStage::List {
                    active: self.search_list(),
                    error: error.as_deref(),
                },
                BrowseStage::Planning { .. } | BrowseStage::Asking { .. } => DrawStage::List {
                    active: self.search_list(),
                    error: None,
                },
            },
        }
    }

    fn search_list(&self) -> ActiveList<'_> {
        let term = self.term.as_str();
        match &self.mode {
            Mode::Commands { domain, .. } => ActiveList::Commands {
                domain: *domain,
                term,
            },
            Mode::Browse {
                browse: Browse::Worktrees { scope },
                ..
            } => ActiveList::Worktrees {
                scope: scope.as_ref(),
                term,
            },
            Mode::Browse {
                browse: Browse::Agents,
                ..
            } => ActiveList::Agents(term),
            Mode::Browse {
                browse: Browse::Projects,
                ..
            } => ActiveList::Projects(term),
            Mode::Browse {
                browse: Browse::History { on, scope, harness },
                ..
            } => ActiveList::History {
                on,
                scope,
                harness: *harness,
                term,
            },
            Mode::Browse {
                browse: Browse::Machines,
                ..
            } => ActiveList::Machines(term),
            Mode::Browse {
                browse: Browse::Files(_),
                ..
            } => ActiveList::Files(term),
            Mode::Browse {
                browse: Browse::Devices,
                ..
            } => ActiveList::Devices(term),
        }
    }

    fn list_count(&self, active: ActiveList<'_>) -> String {
        match active {
            ActiveList::PickWorktreeProject { rows, .. } => count(rows.at, rows.rows.len()),
            ActiveList::PickIssueProject { rows, .. } => count(rows.at, rows.rows.len()),
            ActiveList::Projects(_) => count(self.projects.at, self.projects.rows.len()),
            ActiveList::Commands { .. } => count(self.actions.at, self.actions.rows.len()),
            ActiveList::Worktrees { .. } => count(self.worktrees.at, self.worktrees.rows.len()),
            ActiveList::Agents(_) => count(self.agents.at, self.agents.rows.len()),
            ActiveList::History { .. } => count(self.history.at, self.history.rows.len()),
            ActiveList::Machines(_) => count(self.machines.at, self.machines.rows.len()),
            ActiveList::Files(_) => count(self.files.at, self.files.rows.len()),
            ActiveList::Devices(_) => count(self.devices.at, self.devices.rows.len()),
        }
    }

    fn active_domain(&self) -> Option<Domain> {
        match &self.mode {
            Mode::Commands { domain, .. } => *domain,
            Mode::Browse { .. } => None,
        }
    }

    fn worktree_scope(&self) -> Option<&Scope> {
        match &self.mode {
            Mode::Browse {
                browse: Browse::Worktrees { scope },
                ..
            } => scope.as_ref(),
            Mode::Commands { .. }
            | Mode::Browse {
                browse:
                    Browse::Agents
                    | Browse::Projects
                    | Browse::History { .. }
                    | Browse::Machines
                    | Browse::Files(_)
                    | Browse::Devices,
                ..
            } => None,
        }
    }

    fn switch_browse(&mut self, kind: BrowseKind) {
        let was_scoped = self.worktree_scope().is_some();
        self.mode = Mode::Browse {
            browse: Browse::of(kind, &self.listing, &self.aim),
            stage: BrowseStage::search(),
        };
        if kind == BrowseKind::Projects {
            self.ask_github_repositories();
        }
        self.ask_sessions();
        self.ask_worktree_files();
        self.ask_devices();
        if was_scoped {
            self.dirty.mark_worktrees(true);
        }
        self.rebuild_active_if_dirty();
        self.follow();
    }

    fn results_title(&self, active: ActiveList<'_>) -> String {
        match active {
            ActiveList::PickWorktreeProject { .. } => "New worktree".to_owned(),
            ActiveList::PickIssueProject { .. } => "File issue".to_owned(),
            ActiveList::Commands {
                domain: Some(domain),
                ..
            } => format!("{} · {}", domain.name(), self.aimed_at()),
            ActiveList::Commands { domain: None, .. } => self.mode.title().to_owned(),
            ActiveList::Worktrees { .. } => BrowseKind::Worktrees.title().to_owned(),
            ActiveList::Agents(_) => BrowseKind::Agents.title().to_owned(),
            ActiveList::Projects(_) => BrowseKind::Projects.title().to_owned(),
            ActiveList::History {
                on, scope, harness, ..
            } => {
                let mut parts = vec![
                    BrowseKind::History.title().to_owned(),
                    scope.label().to_owned(),
                ];
                if let Some(harness) = harness {
                    parts.push(agents::name(harness).to_owned());
                }
                if self.listing.machine_after(on).is_some() {
                    parts.push(self.machine_name(on));
                }
                parts.join(" · ")
            }
            ActiveList::Machines(_) => BrowseKind::Machines.title().to_owned(),
            ActiveList::Files(_) => BrowseKind::Files.title().to_owned(),
            ActiveList::Devices(_) => BrowseKind::Devices.title().to_owned(),
        }
    }

    fn search_harness_override(&self) -> Option<&PromptHarnessOverride> {
        let Mode::Commands {
            domain: None,
            stage: CommandStage::Search {
                harness_override, ..
            },
        } = &self.mode
        else {
            return None;
        };
        harness_override.as_ref()
    }

    fn set_search_harness_override(&mut self, next: Option<PromptHarnessOverride>) {
        if let Mode::Commands {
            domain: None,
            stage: CommandStage::Search {
                harness_override, ..
            },
        } = &mut self.mode
        {
            *harness_override = next;
        }
    }

    fn take_search_harness_override(&mut self) -> Option<PromptHarnessOverride> {
        let Mode::Commands {
            domain: None,
            stage: CommandStage::Search {
                harness_override, ..
            },
        } = &mut self.mode
        else {
            return None;
        };
        harness_override.take()
    }

    fn selected_prompt_quick_command(&self) -> Option<Arc<QuickCommand>> {
        let Mode::Commands {
            domain: None,
            stage: CommandStage::Search { .. },
        } = &self.mode
        else {
            return None;
        };
        match &self.actions.selected()?.key {
            Key::QuickCommand(command) if matches!(command.kind, QuickCommandKind::Prompt(_)) => {
                Some(Arc::clone(command))
            }
            _ => None,
        }
    }

    fn quick_command_override_for(&self, command: &QuickCommand) -> Option<agents::Harness> {
        self.search_harness_override()?.for_command(command)
    }

    fn prompt_quick_command_harness(&self, command: &QuickCommand) -> Option<agents::Harness> {
        let QuickCommandKind::Prompt(prompt) = &command.kind else {
            return None;
        };
        Some(prompt_harness(
            prompt,
            self.quick_command_override_for(command),
            self.palette.agent.harness(),
        ))
    }

    fn sync_quick_command_harness_override(&mut self) {
        let keeps = self
            .search_harness_override()
            .zip(self.selected_prompt_quick_command())
            .is_some_and(|(active, selected)| active.matches(&selected));
        if !keeps {
            self.set_search_harness_override(None);
        }
    }

    fn palette_uses_agent(&self) -> bool {
        let Mode::Commands { domain, stage } = &self.mode else {
            return false;
        };
        match stage {
            CommandStage::Search { .. } => {
                if domain.is_some_and(Domain::launches_agent) {
                    return true;
                }
                if self.selected_prompt_quick_command().is_some() {
                    return true;
                }
                domain.is_none()
                    && self
                        .actions
                        .rows
                        .iter()
                        .any(|row| matches!(row.key, Key::Pasted { .. }))
            }
            CommandStage::Prompt { prompt, .. } => prompt.launches_agent(),
            CommandStage::Skills { .. } | CommandStage::FlowSkills(_) => true,
            CommandStage::PickProject { .. }
            | CommandStage::Planning { .. }
            | CommandStage::Asking { .. }
            | CommandStage::TrustQuickCommand { .. }
            | CommandStage::Swept(_)
            | CommandStage::Waiting { .. } => false,
        }
    }

    fn palette_agent_harness(&self) -> Option<agents::Harness> {
        if !self.palette_uses_agent() {
            return None;
        }
        if let Some(command) = self.selected_prompt_quick_command() {
            return self.prompt_quick_command_harness(&command);
        }
        Some(self.palette.agent.harness())
    }

    fn cycle_palette_agent(&mut self) -> Picked {
        if let Some(command) = self.selected_prompt_quick_command()
            && let QuickCommandKind::Prompt(prompt) = &command.kind
            && prompt.harness.is_some()
        {
            let next = PromptHarnessOverride::cycle(self.search_harness_override(), command);
            self.set_search_harness_override(next);
            return Picked::Nothing;
        }
        if self.palette_uses_agent() {
            self.palette.agent = self.palette.agent.next();
            return Picked::KeepAgent(self.palette.agent.harness());
        }
        Picked::Nothing
    }

    fn draw_panel(
        &self,
        buffer: &mut Buffer,
        inner: Rect,
        help: Option<Rect>,
        title: &str,
        right: &str,
        shortcuts: SingleKeyShortcuts,
        body: impl FnOnce(PanelSize) -> Vec<Line<'static>>,
    ) -> Spots<Pick> {
        let panel = Rect::new(
            inner.x,
            inner.y,
            inner.width,
            inner.height.saturating_sub(u16::from(help.is_some())),
        );
        if let Some(help) = help {
            assert_eq!(help.height, 1, "panel help bar is one row tall");
            assert_eq!(help.y + 1, inner.bottom(), "panel help sits at the bottom");
            assert_eq!(panel.bottom(), help.y, "panel ends above the help bar");
        }
        if panel.height >= 2 {
            let size = PanelSize {
                columns: usize::from(panel.width.saturating_sub(2)),
                rows: usize::from(panel.height.saturating_sub(2)),
            };
            let lines = body(size);
            framed(buffer, panel, title, right, lines);
        } else if panel.height == 1 {
            let size = PanelSize {
                columns: usize::from(panel.width),
                rows: 1,
            };
            let lines = body(size);
            if let Some(first) = lines.first() {
                buffer.set_line(panel.x, panel.y, first, panel.width);
            }
        }
        self.draw_help(buffer, help, shortcuts)
    }

    fn draw_prompt_chain(
        &self,
        buffer: &mut Buffer,
        layout: &Layout,
        prompt: &Prompt,
        aimed: &str,
        shortcuts: SingleKeyShortcuts,
    ) -> (Spots<Pick>, Option<crate::cursor::CursorPlacement>) {
        let mut picked = Spots::default();
        if let Some(full) = layout.full {
            let inner = usize::from(full.width.saturating_sub(2));
            let harness_error = prompt.harness_error(self.palette.agent.harness());
            let says = match (prompt.says(), harness_error.as_deref()) {
                (menu::Says::Wrong(wrong), _) => menu::Says::Wrong(wrong),
                (_, Some(why)) => menu::Says::Wrong(why),
                (menu::Says::Hint(hint), None) => menu::Says::Hint(hint),
            };
            let mut lines = menu::says_lines(says, inner);
            let room = usize::from(full.height.saturating_sub(2)).saturating_sub(lines.len());
            let (flows, picks) = prompt.flow_lines(inner, room);
            picked.extend(
                picks
                    .map(Pick::Flow)
                    .down(lines.len())
                    .placed(full.inner(Margin::new(1, 1))),
            );
            lines.extend(flows);
            framed(buffer, full, prompt.title(), "", lines);
        }
        let width = usize::from(layout.input.width.saturating_sub(2));
        let (line, cursor_col) = typed(
            prompt.typed_row(width),
            PromptRight::Enter(Cow::Borrowed(prompt.enter())),
            width,
        );
        let right = if prompt.launches_agent() {
            agents::name(self.palette.agent.harness())
        } else {
            ""
        };
        let cursor = draw_input(buffer, layout, aimed, right, line, cursor_col);
        picked.extend(self.draw_help(buffer, layout.help, shortcuts));
        (picked, cursor)
    }

    fn draw_skills_chain(
        &self,
        buffer: &mut Buffer,
        layout: &Layout,
        skills: &SkillsChain,
        aimed: &str,
        shortcuts: SingleKeyShortcuts,
    ) -> (Spots<Pick>, Option<crate::cursor::CursorPlacement>) {
        let mut spots = Spots::default();
        let search = skills.search();
        if let Some(full) = layout.full {
            let inner = usize::from(full.width.saturating_sub(2));
            let rows = usize::from(full.height.saturating_sub(2));
            let (body, picks) = menu::skill_list(search, inner, rows);
            assert!(body.len() <= rows);
            let (lines, body_at) = anchored(Vec::new(), body, rows);
            assert_eq!(lines.len(), rows);
            assert!(body_at <= rows);
            let count = count(search.selected(), search.count());
            framed(buffer, full, SkillsChain::title(), &count, lines);
            spots.extend(
                picks
                    .map(Pick::Skill)
                    .down(body_at)
                    .placed(full.inner(Margin::new(1, 1))),
            );
        }
        let right_hint = match search.listing() {
            skills::Listing::Matched(_) => PromptRight::Enter(Cow::Borrowed(SkillsChain::enter())),
            skills::Listing::Finding
            | skills::Listing::Failed(_)
            | skills::Listing::Empty
            | skills::Listing::NoMatch => PromptRight::None,
        };
        let width = usize::from(layout.input.width.saturating_sub(2));
        let (prompt, cursor_col) = typed(sidebar::query(skills.typed(), width), right_hint, width);
        let right = agents::name(self.palette.agent.harness());
        let cursor = draw_input(buffer, layout, aimed, right, prompt, cursor_col);
        spots.extend(self.draw_help(buffer, layout.help, shortcuts));
        (spots, cursor)
    }

    fn draw_flow_skills(
        &self,
        buffer: &mut Buffer,
        layout: &Layout,
        skills: &FlowSkillsState,
        aimed: &str,
        shortcuts: SingleKeyShortcuts,
    ) -> (Spots<Pick>, Option<crate::cursor::CursorPlacement>) {
        let mut spots = Spots::default();
        let search = &skills.search;
        if let Some(full) = layout.full {
            let inner = usize::from(full.width.saturating_sub(2));
            let rows = usize::from(full.height.saturating_sub(2));
            let notes: Vec<Line<'static>> = skills
                .error
                .as_deref()
                .map(|why| menu::wrap(why, inner, Style::new().fg(ERROR)))
                .unwrap_or_default();
            let body_rows = rows.saturating_sub(notes.len());
            let (body, picks) = menu::skill_checklist(search, &skills.checked, inner, body_rows);
            assert!(body.len() <= body_rows);
            let (lines, body_at) = anchored(notes, body, rows);
            assert_eq!(lines.len(), rows);
            assert!(body_at <= rows);
            let selected_note =
                if skills.kind() == FlowSkillsKind::Ship && skills.checked.is_empty() {
                    "skip review".to_owned()
                } else {
                    format!("{} selected", skills.checked.len())
                };
            let list_count = count(search.selected(), search.count());
            let right = if list_count.is_empty() {
                selected_note
            } else {
                format!("{selected_note} · {list_count}")
            };
            framed(buffer, full, skills.title(), &right, lines);
            spots.extend(
                picks
                    .map(Pick::Skill)
                    .down(body_at)
                    .placed(full.inner(Margin::new(1, 1))),
            );
        }
        let right_hint = if skills.kind() == FlowSkillsKind::Review
            && skills.checked.is_empty()
            && skills.touched
        {
            PromptRight::None
        } else {
            PromptRight::Enter(Cow::Borrowed(skills.enter_label()))
        };
        let width = usize::from(layout.input.width.saturating_sub(2));
        let (prompt, cursor_col) = typed(sidebar::query(search.term(), width), right_hint, width);
        let right = agents::name(self.palette.agent.harness());
        let cursor = draw_input(buffer, layout, aimed, right, prompt, cursor_col);
        spots.extend(self.draw_help(buffer, layout.help, shortcuts));
        (spots, cursor)
    }

    fn picks(&self) -> bool {
        matches!(
            &self.mode,
            Mode::Commands {
                stage: CommandStage::Search { .. } | CommandStage::PickProject { .. },
                ..
            } | Mode::Browse {
                stage: BrowseStage::Search { .. },
                ..
            }
        )
    }

    fn step_rows(&mut self, by: isize) {
        match &mut self.mode {
            Mode::Commands {
                stage: CommandStage::PickProject { kind, .. },
                ..
            } => kind.step(by),
            Mode::Browse {
                browse: Browse::Projects,
                ..
            } => self.projects.step(by),
            Mode::Commands { .. } => {
                self.actions.step(by);
                self.sync_quick_command_harness_override();
            }
            Mode::Browse {
                browse: Browse::Worktrees { .. },
                ..
            } => self.worktrees.step(by),
            Mode::Browse {
                browse: Browse::Agents,
                ..
            } => self.agents.step(by),
            Mode::Browse {
                browse: Browse::History { .. },
                ..
            } => {
                self.history.step(by);
                self.history_preview_scroll.set(0);
            }
            Mode::Browse {
                browse: Browse::Machines,
                ..
            } => self.machines.step(by),
            Mode::Browse {
                browse: Browse::Files(_),
                ..
            } => self.files.step(by),
            Mode::Browse {
                browse: Browse::Devices,
                ..
            } => self.devices.step(by),
        }
    }

    fn search_key(&mut self, key: &KeyEvent) -> Picked {
        let control = key.modifiers == KeyModifiers::CONTROL;
        let held_super = key.modifiers == KeyModifiers::SUPER;
        if (key.code, key.modifiers) == actions::PALETTE {
            if matches!(self.mode, Mode::Commands { .. }) {
                return Picked::Close;
            }
            self.mode = Mode::Commands {
                domain: None,
                stage: CommandStage::search(),
            };
            self.term.clear();
            self.ask_quick_commands();
            self.rebuild(true);
            return Picked::Nothing;
        }
        if (key.code, key.modifiers) == actions::QUICK_OPEN {
            if matches!(
                self.mode,
                Mode::Browse {
                    browse: Browse::Files(_),
                    ..
                }
            ) {
                return Picked::Close;
            }
            self.term.clear();
            self.switch_browse(BrowseKind::Files);
            return Picked::Nothing;
        }
        if control
            && let Some(command) = self.selected_quick_command()
            && let Some(action) = QuickCommandAction::of_control_key(key.code)
        {
            return self.trigger_quick_command(command, action);
        }
        match key.code {
            KeyCode::Esc => self.escape(),
            KeyCode::Tab => match &self.mode {
                Mode::Commands { .. } => self.cycle_palette_agent(),
                Mode::Browse { browse, .. } => {
                    let next = browse.kind().next();
                    self.switch_browse(next);
                    Picked::Nothing
                }
            },
            KeyCode::BackTab => match &self.mode {
                Mode::Commands { .. } => Picked::Nothing,
                Mode::Browse { browse, .. } => {
                    let back = browse.kind().back();
                    self.switch_browse(back);
                    Picked::Nothing
                }
            },
            KeyCode::Char('j') if held_super => {
                self.switch_browse(BrowseKind::Worktrees);
                Picked::Nothing
            }
            KeyCode::Char('b') if control => {
                self.switch_browse(BrowseKind::Agents);
                Picked::Nothing
            }
            KeyCode::Char('o') if held_super => {
                self.switch_browse(BrowseKind::Projects);
                Picked::Nothing
            }
            KeyCode::Char('f') if control && self.mode.list() == List::Projects => self
                .selected_open_project()
                .map_or(Picked::Nothing, |(on, project)| Picked::FilterProject {
                    on: on.clone(),
                    project: project.id(),
                }),
            KeyCode::Char('s') if control => {
                self.step_session_scope();
                Picked::Nothing
            }
            KeyCode::Char('a') if control => {
                self.step_session_harness();
                Picked::Nothing
            }
            KeyCode::Char('o') if control => {
                self.step_session_machine();
                Picked::Nothing
            }
            KeyCode::Char('r') if control && self.history_failed() => {
                self.search_now();
                Picked::Nothing
            }
            KeyCode::Char('r') if control && self.files_failed() => {
                self.retry_files();
                Picked::Nothing
            }
            KeyCode::Char('r') if control && self.mode.list() == List::Devices => {
                self.retry_devices();
                Picked::Nothing
            }
            KeyCode::Char('r') if control && self.mode.list() == List::Machines => {
                self.reconnect_selected_machine()
            }
            KeyCode::Char('r') if control => {
                if let Some(stage) = self.rename_stage() {
                    self.set_browse_stage(stage);
                }
                Picked::Nothing
            }
            KeyCode::PageDown if self.mode.list() == List::History => {
                let scroll = self.history_preview_scroll.get_mut();
                *scroll = scroll.saturating_add(HISTORY_PREVIEW_SCROLL_STEP);
                Picked::Nothing
            }
            KeyCode::PageUp if self.mode.list() == List::History => {
                let scroll = self.history_preview_scroll.get_mut();
                *scroll = scroll.saturating_sub(HISTORY_PREVIEW_SCROLL_STEP);
                Picked::Nothing
            }
            KeyCode::Enter if self.debounce_due().is_some() => {
                self.search_now();
                Picked::Nothing
            }
            KeyCode::Enter => self.enter(),
            KeyCode::Delete => self.close_selected(),
            KeyCode::Down => {
                self.step_rows(1);
                Picked::Nothing
            }
            KeyCode::Up => {
                self.step_rows(-1);
                Picked::Nothing
            }
            KeyCode::Backspace => {
                if self.term.is_empty()
                    && let Mode::Commands {
                        domain: Some(domain),
                        ..
                    } = self.mode
                {
                    self.mode = Mode::Commands {
                        domain: None,
                        stage: CommandStage::search(),
                    };
                    self.dirty.mark_actions(true);
                    self.rebuild_active_if_dirty();
                    self.actions
                        .light(|key| matches!(key, Key::Domain(at) if *at == domain));
                    self.follow();
                    return Picked::Nothing;
                }
                self.edit_term(SingleLine::pop);
                Picked::Nothing
            }
            KeyCode::Char(c) if plain(key) => {
                self.edit_term(|term| term.push(c));
                Picked::Nothing
            }
            _ => Picked::Nothing,
        }
    }

    fn escape(&mut self) -> Picked {
        if let Mode::Commands {
            domain: Some(domain),
            ..
        } = self.mode
        {
            self.mode = Mode::Commands {
                domain: None,
                stage: CommandStage::search(),
            };
            if self.term.is_empty() {
                self.dirty.mark_actions(true);
            } else {
                self.term.clear();
                self.dirty.mark_all(true);
            }
            self.rebuild_active_if_dirty();
            self.actions
                .light(|key| matches!(key, Key::Domain(at) if *at == domain));
            self.follow();
            return Picked::Nothing;
        }
        let Mode::Browse {
            browse: Browse::Worktrees { scope },
            ..
        } = &mut self.mode
        else {
            return Picked::Close;
        };
        let Some(Scope {
            on,
            project,
            back: Back::To(kind),
        }) = scope.take_if(|scope| matches!(scope.back, Back::To(_)))
        else {
            return Picked::Close;
        };
        self.term.clear();
        self.dirty.mark_all(true);
        self.switch_browse(kind);
        let row = |key: &Key| matches!(key, Key::Project { on: at, project: row, .. } if *at == on && row.id() == project);
        match &self.mode {
            Mode::Commands { .. } => self.actions.light(row),
            Mode::Browse {
                browse: Browse::Worktrees { .. },
                ..
            } => self.worktrees.light(row),
            Mode::Browse {
                browse: Browse::Agents,
                ..
            } => self.agents.light(row),
            Mode::Browse {
                browse: Browse::Projects,
                ..
            } => self.projects.light(|key| {
                matches!(key, ProjectKey::Housed { on: at, goes, .. } if *at == on && goes.project().id() == project)
            }),
            Mode::Browse {
                browse:
                    Browse::History { .. } | Browse::Machines | Browse::Files(_) | Browse::Devices,
                ..
            } => {}
        }
        self.follow();
        Picked::Nothing
    }

    fn selected_open_project(&self) -> Option<(&Machine, &ProjectRow)> {
        match &self.projects.selected()?.key {
            ProjectKey::Housed { on, goes, .. } => Some((on, goes.project())),
            _ => None,
        }
    }

    fn enter_project(&self) -> Picked {
        let Some(row) = self.projects.selected() else {
            return Picked::Nothing;
        };
        match &row.key {
            ProjectKey::Housed {
                on,
                goes: Goes::Last(place),
                ..
            } if self.is_shown(on, place) => Picked::Close,
            ProjectKey::Housed { on, goes, .. } => {
                let place = match goes {
                    Goes::Last(place) => Place::Worktree(place.clone()),
                    Goes::Home(project) => Place::Session(project.listed().clone()),
                };
                Picked::Go {
                    on: on.clone(),
                    place,
                }
            }
            ProjectKey::Repository { on, repository, .. } => Picked::Make {
                on: on.clone(),
                folder: Folder::from(repository.path()),
            },
            ProjectKey::Folder { on, folder } => Picked::Visit {
                on: on.clone(),
                folder: folder.clone(),
            },
            ProjectKey::GitHub { on, repository } => Picked::Clone {
                on: on.clone(),
                repository: repository.clone(),
            },
            ProjectKey::New { on, folder } => Picked::New {
                on: on.clone(),
                folder: folder.clone(),
            },
        }
    }

    fn step_session_scope(&mut self) {
        let Mode::Browse {
            browse: Browse::History { on, scope, .. },
            ..
        } = &mut self.mode
        else {
            return;
        };
        let scopes = self.listing.session_scopes_on(on);
        let kind = std::mem::discriminant(&*scope);
        let at = scopes
            .iter()
            .position(|scope| std::mem::discriminant(scope) == kind);
        let next = at.map_or(0, |at| (at + 1) % scopes.len());
        *scope = scopes[next].clone();
        self.search_now();
    }

    fn step_session_harness(&mut self) {
        let Mode::Browse {
            browse: Browse::History { harness, .. },
            ..
        } = &mut self.mode
        else {
            return;
        };
        *harness = next_harness_filter(*harness);
        self.search_now();
    }

    fn step_session_machine(&mut self) {
        let Mode::Browse {
            browse: Browse::History { on, scope, .. },
            ..
        } = &mut self.mode
        else {
            return;
        };
        let Some(next) = self.listing.machine_after(on) else {
            return;
        };
        *on = next;
        let scopes = self.listing.session_scopes_on(on);
        if !scopes.contains(scope) {
            *scope = scopes[0].clone();
        }
        self.search_now();
    }

    fn history_failed(&self) -> bool {
        self.mode.list() == List::History && matches!(self.history_lookup, HistoryLookup::Failed(_))
    }

    fn files_failed(&self) -> bool {
        matches!(
            (&self.mode, &self.files_lookup),
            (
                Mode::Browse {
                    browse: Browse::Files(Some(target)),
                    ..
                },
                FilesLookup::Failed { target: failed, .. },
            ) if failed == target
        )
    }

    fn devices_failed(&self) -> bool {
        self.mode.list() == List::Devices && matches!(self.devices_lookup, DevicesLookup::Failed(_))
    }

    fn live_session(&self, HistoryKey { on, session }: &HistoryKey) -> Option<&Seated> {
        let agents = &self.runs(on)?.agents;
        agents
            .iter()
            .find(|seated| seated.transcript.as_ref() == Some(&session.session_id))
    }

    fn resumes(&self, key: &HistoryKey) -> Resumes {
        if let Some(seated) = self.live_session(key) {
            return Resumes::Focus(seated.place.view_place());
        }
        let HistoryKey { on, session } = key;
        if session.live {
            return Resumes::Refused("it runs outside lune's views, so it can't be resumed here");
        }
        let Some(folder) = &session.cwd else {
            return Resumes::Refused("its transcript names no folder to resume it in");
        };
        let worktree = self
            .projects_on(on)
            .iter()
            .flat_map(Housed::worktrees)
            .filter(|worktree| worktree.folder.below(folder).is_some())
            .max_by_key(|worktree| worktree.folder.as_str().len());
        Resumes::In {
            folder: folder.clone(),
            worktree: worktree.map(|worktree| worktree.id),
        }
    }

    fn enter_history(&mut self) -> Picked {
        match self.history_lookup {
            HistoryLookup::Asking { .. } => return Picked::Nothing,
            HistoryLookup::Failed(_) => {
                self.search_now();
                return Picked::Nothing;
            }
            HistoryLookup::Idle | HistoryLookup::Debouncing { .. } | HistoryLookup::Listed(_) => {}
        }
        let Some(row) = self.history.selected() else {
            return Picked::Nothing;
        };
        let HistoryKey { on, session } = &row.key;
        match self.resumes(&row.key) {
            Resumes::Focus(view) => Picked::Go {
                on: on.clone(),
                place: Place::View(view),
            },
            Resumes::In { folder, worktree } => Picked::ResumeSession {
                on: on.clone(),
                folder,
                worktree,
                argv: Argv::resume(session.harness, session.session_id.as_str()),
            },
            Resumes::Refused(why) => {
                let error = Some(why.to_owned());
                self.set_browse_stage(BrowseStage::Search { error });
                Picked::Nothing
            }
        }
    }

    fn enter(&mut self) -> Picked {
        let rows = match &self.mode {
            Mode::Commands { .. } => &self.actions,
            Mode::Browse {
                browse: Browse::Worktrees { .. },
                ..
            } => &self.worktrees,
            Mode::Browse {
                browse: Browse::Agents,
                ..
            } => &self.agents,
            Mode::Browse {
                browse: Browse::Projects,
                ..
            } => return self.enter_project(),
            Mode::Browse {
                browse: Browse::History { .. },
                ..
            } => return self.enter_history(),
            Mode::Browse {
                browse: Browse::Machines,
                ..
            } => return self.enter_machine(),
            Mode::Browse {
                browse: Browse::Files(_),
                ..
            } => return self.enter_file(),
            Mode::Browse {
                browse: Browse::Devices,
                ..
            } => return self.enter_device(),
        };
        let Some(row) = rows.selected() else {
            return Picked::Nothing;
        };
        match &row.key {
            Key::Worktree { on, place } if self.is_shown(on, place) => Picked::Close,
            Key::Worktree { on, place } => Picked::Go {
                on: on.clone(),
                place: Place::Worktree(place.clone()),
            },
            Key::Project { on, project, lone } => match lone {
                Lone::Clone => {
                    let project = project.clone();
                    let on = on.clone();
                    self.set_browse_stage(BrowseStage::Prompt {
                        prompt: Prompt::branch(project.clone()),
                        on,
                        aimed: ChainTarget::Project(project),
                    });
                    Picked::Nothing
                }
                Lone::NoneOpen => {
                    let (on, project) = (on.clone(), project.id());
                    let back = match &self.mode {
                        Mode::Browse { browse, .. } => Back::To(browse.kind()),
                        Mode::Commands { .. } => Back::Close,
                    };
                    self.mode = Mode::Browse {
                        browse: Browse::Worktrees {
                            scope: Some(Scope { on, project, back }),
                        },
                        stage: BrowseStage::search(),
                    };
                    self.term.clear();
                    self.rebuild(true);
                    let listed = self.worktrees.rows.len();
                    assert!(
                        listed > 0,
                        "a project with none open lists its worktrees not open"
                    );
                    Picked::Nothing
                }
                Lone::Unlisted(_) => Picked::Nothing,
            },
            Key::Unopened {
                on,
                project,
                folder,
            } => {
                let (on, project, folder) = (on.clone(), project.clone(), folder.clone());
                Picked::Add {
                    on,
                    project,
                    folder,
                }
            }
            Key::Machine { .. } => Picked::Nothing,
            Key::Agent { on, place } => Picked::Go {
                on: on.clone(),
                place: Place::View(place.view_place()),
            },
            Key::New {
                on,
                project,
                branch,
            } => {
                let done = Done::Worktree(on.clone(), project.id(), branch.clone());
                Picked::Done {
                    done,
                    origin: self.palette.context.origin(),
                }
            }
            Key::Domain(domain) => {
                let domain = *domain;
                let fitting = self.palette.context.fitting_in(domain);
                if let Some(leaf) = domain.direct_leaf(&fitting) {
                    self.act(leaf.action)
                } else {
                    self.mode = Mode::Commands {
                        domain: Some(domain),
                        stage: CommandStage::search(),
                    };
                    if self.term.is_empty() {
                        self.dirty.mark_actions(true);
                    } else {
                        self.term.clear();
                        self.dirty.mark_all(true);
                    }
                    self.rebuild_active_if_dirty();
                    self.follow();
                    Picked::Nothing
                }
            }
            Key::Action(action) => self.act(*action),
            Key::QuickCommand(command) => {
                let command = Arc::clone(command);
                let action = QuickCommandAction::Run(command.mode);
                self.trigger_quick_command(command, action)
            }
            Key::Pasted { work, pull } => {
                let parsed = Work::parse_in(
                    self.term.as_str(),
                    WorkFrom {
                        file: self.palette.context.cwd().cloned(),
                        linear: self.palette.context.link_dir(),
                    },
                );
                assert_eq!(
                    parsed.as_ref(),
                    Some(work),
                    "pasted rows are rebuilt with the term"
                );
                let pulls = match Pulls::of(*pull, self.palette.agent.harness()) {
                    Ok(pulls) => pulls,
                    Err(why) => {
                        self.set_command_stage(CommandStage::search_error(why));
                        return Picked::Nothing;
                    }
                };
                match pulls {
                    Pulls::Ship { .. } => {
                        self.open_flow_skills(
                            FlowSkillsTarget::PastedWork {
                                context: Box::new(self.palette.context.clone()),
                                work: work.clone(),
                                kind: FlowSkillsKind::Ship,
                            },
                            FlowSkillsBack::Search,
                        );
                        Picked::Nothing
                    }
                    Pulls::Review { .. } => {
                        self.open_flow_skills(
                            FlowSkillsTarget::PastedWork {
                                context: Box::new(self.palette.context.clone()),
                                work: work.clone(),
                                kind: FlowSkillsKind::Review,
                            },
                            FlowSkillsBack::Search,
                        );
                        Picked::Nothing
                    }
                    other => Picked::Pull {
                        context: self.palette.context.clone(),
                        work: work.clone(),
                        pulls: other,
                    },
                }
            }
        }
    }

    fn act(&mut self, action: Action) -> Picked {
        if let Some(shortcut) = action.shortcut() {
            let browse = match shortcut {
                Shortcut::Worktrees => BrowseKind::Worktrees,
                Shortcut::Projects => BrowseKind::Projects,
                Shortcut::Agents => BrowseKind::Agents,
                Shortcut::History => BrowseKind::History,
                Shortcut::Machines => BrowseKind::Machines,
                other => return Picked::Shortcut(other),
            };
            self.term.clear();
            self.dirty.mark_all(true);
            self.switch_browse(browse);
            return Picked::Nothing;
        }
        if let Some(why) = self.refused(action) {
            self.set_command_stage(CommandStage::search_error(why));
            return Picked::Nothing;
        }
        let harness = self.palette.agent.harness();
        let offer = Chain::of(&self.palette.context, action, harness, || {
            skills::AskId::bump(&mut self.skills_asked)
        });
        match offer {
            ChainOffer::Chain(chain) => {
                match *chain {
                    Chain::Prompt { prompt, on, aimed } => {
                        self.set_command_stage(CommandStage::Prompt {
                            prompt,
                            on,
                            aimed,
                            back: PromptBack::Search,
                        });
                    }
                    Chain::PickProject(purpose) => {
                        self.set_command_stage(CommandStage::PickProject {
                            kind: PickProjectKind::of(purpose),
                            query: ProjectQuery::default(),
                            back: ChainBack::Search,
                        });
                        self.aim = self.palette.context.machine().clone();
                        self.aiming = true;
                        self.rebuild_pick_project(true);
                    }
                }
                return Picked::Nothing;
            }
            ChainOffer::Skills {
                skills,
                on,
                dir,
                ask,
            } => {
                self.enqueue_skills(on.clone(), dir, harness, ask);
                self.set_command_stage(CommandStage::Skills {
                    skills: *skills,
                    on,
                });
                return Picked::Nothing;
            }
            ChainOffer::FlowStartPr { on, worktree, mode } => {
                if let Err(why) = FlowHarness::of(harness) {
                    self.set_command_stage(CommandStage::search_error(why));
                    return Picked::Nothing;
                }
                self.open_flow_skills(
                    FlowSkillsTarget::StartFlow {
                        on,
                        worktree,
                        mode,
                        prompt: None,
                    },
                    FlowSkillsBack::Search,
                );
                return Picked::Nothing;
            }
            ChainOffer::Close { on, session, scope } => {
                return self.plan_palette(on, session, scope, None);
            }
            ChainOffer::Wait(start) => {
                return Picked::StartWait(start);
            }
            ChainOffer::Refused(why) => {
                self.set_command_stage(CommandStage::search_error(why));
                return Picked::Nothing;
            }
            ChainOffer::None => {}
        }
        Picked::Menu {
            context: self.palette.context.clone(),
            action,
            agent: self.palette.agent,
        }
    }

    fn refused(&self, action: Action) -> Option<String> {
        if action != Action::NewWorktree {
            return None;
        }
        let project = self.palette.context.project()?;
        let housed = self.housed(self.palette.context.machine(), &project)?;
        housed.refuses_new_worktree()
    }

    fn selected_quick_command(&self) -> Option<Arc<QuickCommand>> {
        let Mode::Commands {
            domain: None,
            stage: CommandStage::Search { .. },
        } = &self.mode
        else {
            return None;
        };
        match &self.actions.selected()?.key {
            Key::QuickCommand(command) => Some(Arc::clone(command)),
            _ => None,
        }
    }

    fn action_rows(&self, finder: Option<&Finder>) -> Vec<Row> {
        if let Some(domain) = self.active_domain() {
            return self.sub_action_rows(domain, finder);
        }
        if let Some(pasted) = self.pasted_rows() {
            return pasted;
        }
        let domains = self.palette.context.available_domains();
        let Some(finder) = finder else {
            let quick = self.quick_commands.iter().map(quick_command_row);
            return domains
                .into_iter()
                .map(|domain| Row::plain(Key::Domain(domain), domain.name().to_owned()))
                .chain(quick)
                .collect();
        };
        let mut found: Vec<(DomainHit, Fit, Row)> = domains
            .into_iter()
            .filter_map(|domain| self.found_domain(finder, domain))
            .collect();
        let quick = self.quick_commands.iter();
        found.extend(quick.filter_map(|command| found_quick_command(finder, command)));
        found.sort_by_key(|(hit, fit, _)| (*hit, Reverse(*fit)));
        found.into_iter().map(|(.., row)| row).collect()
    }

    fn found_domain(&self, finder: &Finder, domain: Domain) -> Option<(DomainHit, Fit, Row)> {
        let name = domain.name();
        if let Some((by_name, fit, hits)) = tier(finder, name, Some(name)) {
            return Some((
                DomainHit::Name(by_name),
                fit,
                Row::named(
                    Key::Domain(domain),
                    label::Named::whole(name.to_owned()),
                    hits,
                ),
            ));
        }
        let (by_sub, fit) = self
            .palette
            .context
            .fitting_in(domain)
            .into_iter()
            .filter_map(|action| match_action(finder, action, &self.palette.context))
            .min_by_key(|(tier, fit)| (*tier, Reverse(*fit)))?;
        Some((
            DomainHit::Sub(by_sub),
            fit,
            Row::plain(Key::Domain(domain), name.to_owned()),
        ))
    }

    fn sub_action_rows(&self, domain: Domain, finder: Option<&Finder>) -> Vec<Row> {
        let fitting = self.palette.context.fitting_in(domain);
        let Some(finder) = finder else {
            return fitting
                .into_iter()
                .map(|action| {
                    Row::plain(Key::Action(action), titled(action, &self.palette.context))
                })
                .collect();
        };
        let mut found: Vec<(Tier, HitKind, Fit, Row)> = fitting
            .into_iter()
            .filter_map(|action| found_action(finder, action, &self.palette.context))
            .collect();
        found.sort_by_key(|(tier, kind, fit, _)| (*tier, *kind, Reverse(*fit)));
        found.into_iter().map(|(.., row)| row).collect()
    }

    fn pasted_rows(&self) -> Option<Vec<Row>> {
        let work = Work::parse_in(
            self.term.as_str(),
            WorkFrom {
                file: self.palette.context.cwd().cloned(),
                linear: self.palette.context.link_dir(),
            },
        )?;
        let row = |(pull, pasted): (Pull, Pasted)| {
            let name = format!(
                "{} {}",
                titled(pasted.action(), &self.palette.context),
                work.tab()
            );
            Row::plain(
                Key::Pasted {
                    work: work.clone(),
                    pull,
                },
                name,
            )
        };
        Some(Pull::offered(&work).into_iter().map(row).collect())
    }

    fn aimed_at(&self) -> String {
        let context = &self.palette.context;
        let on = context.machine();
        let named = match context.focus() {
            Focus::View { worktree, view, .. } => {
                let project = worktree.place.project.listed().name();
                let named = in_project(project, &worktree.name);
                format!("{named} · terminal {}", view.key.id)
            }
            Focus::Sleeping { worktree, view, .. } => {
                let project = worktree.place.project.listed().name();
                let named = in_project(project, &worktree.name);
                format!("{named} · sleeping {}", view.get())
            }
            Focus::NonTerminal { worktree, kind, .. } => {
                let project = worktree.place.project.listed().name();
                let named = in_project(project, &worktree.name);
                format!("{named} · {}", kind.label())
            }
            Focus::Worktree { worktree, .. } => {
                in_project(worktree.place.project.listed().name(), &worktree.name)
            }
            Focus::Project(project) => project.project.listed().name().to_string(),
            Focus::Machine => return self.machine_name(on),
        };
        there(&named, on)
    }

    fn here_project(&self) -> Option<(&Machine, &Housed)> {
        let (on, place) = self.listing.shown.as_ref()?;
        Some((on, self.housed(on, &place.project)?))
    }

    fn typed_rows(&self) -> Vec<Row> {
        let named = self.unopened_named();
        if !named.is_empty() {
            return named;
        }
        match self.new_key() {
            Some(Ok(key)) => vec![Row::plain(key, self.term.as_str().to_owned())],
            Some(Err(_)) | None => Vec::new(),
        }
    }

    fn unopened_named(&self) -> Vec<Row> {
        let Some((on, housed)) = self.here_project() else {
            return Vec::new();
        };
        let named = housed
            .unopened_folders()
            .iter()
            .filter(|folder| folder.last() == self.term.as_str());
        let found: Vec<Found> = named
            .map(|folder| unopened_found(on, housed, folder))
            .collect();
        matched(None, candidates_of(&found))
    }

    fn new_key(&self) -> Option<Result<Key, String>> {
        let (on, housed) = self.here_project()?;
        if let Some(why) = housed.refuses_new_worktree() {
            return Some(Err(why));
        }
        let (on, project) = (on.clone(), housed.project.clone());
        Some(Branch::parse(self.term.as_str()).map(|branch| Key::New {
            on,
            project,
            branch,
        }))
    }

    fn close_selected(&mut self) -> Picked {
        let rows = match &self.mode {
            Mode::Commands { .. } => &self.actions,
            Mode::Browse {
                browse: Browse::Worktrees { .. },
                ..
            } => &self.worktrees,
            Mode::Browse {
                browse: Browse::Agents,
                ..
            } => &self.agents,
            Mode::Browse {
                browse: Browse::Machines,
                ..
            } => return self.forget_selected_machine(),
            Mode::Browse {
                browse: Browse::Devices,
                ..
            } => return self.enter_device(),
            Mode::Browse {
                browse: Browse::Projects | Browse::History { .. } | Browse::Files(_),
                ..
            } => return Picked::Nothing,
        };
        let Some(key) = rows.selected().map(|row| row.key.clone()) else {
            return Picked::Nothing;
        };
        match key {
            Key::Worktree { on, place } => {
                let session = place.project.listed().clone();
                self.plan_browse(on, session, close::Scope::Worktree(place.worktree), None)
            }
            Key::Project { project, .. } => {
                let name = project.listed().name();
                self.set_browse_stage(BrowseStage::Search {
                    error: Some(format!("{name} holds no worktree to close")),
                });
                Picked::Nothing
            }
            Key::Agent { on, place } => self.plan_browse(
                on,
                place.listed().clone(),
                close::Scope::View(ViewKey::of(place.terminal())),
                None,
            ),
            Key::Unopened { .. } => {
                self.set_browse_stage(BrowseStage::Search {
                    error: Some("a worktree not open has no terminals to close".to_owned()),
                });
                Picked::Nothing
            }
            Key::Machine { .. }
            | Key::New { .. }
            | Key::Domain(_)
            | Key::Action(_)
            | Key::Pasted { .. }
            | Key::QuickCommand(_) => Picked::Nothing,
        }
    }

    fn plan_browse(
        &mut self,
        on: Machine,
        session: Listed,
        scope: close::Scope,
        agreed: Option<Plan>,
    ) -> Picked {
        let picked = Picked::Plan {
            on: on.clone(),
            session: session.clone(),
            scope,
        };
        self.set_browse_stage(BrowseStage::Planning {
            on,
            session,
            scope,
            agreed,
        });
        picked
    }

    fn plan_palette(
        &mut self,
        on: Machine,
        session: Listed,
        scope: close::Scope,
        agreed: Option<Plan>,
    ) -> Picked {
        let picked = Picked::Plan {
            on: on.clone(),
            session: session.clone(),
            scope,
        };
        self.set_command_stage(CommandStage::Planning {
            on,
            session,
            scope,
            agreed,
        });
        picked
    }

    fn rename_row(&self) -> Option<RenameRow<'_>> {
        match &self.mode {
            Mode::Browse {
                browse: Browse::Projects,
                ..
            } => self
                .selected_open_project()
                .map(|(on, project)| RenameRow::Project(on, project)),
            Mode::Browse {
                browse: Browse::Worktrees { .. },
                ..
            } => match self.worktrees.selected().map(|row| &row.key) {
                Some(Key::Worktree { on, place }) => Some(RenameRow::Worktree(on, place)),
                Some(Key::Project { on, project, .. }) => Some(RenameRow::Project(on, project)),
                _ => None,
            },
            Mode::Commands { .. }
            | Mode::Browse {
                browse:
                    Browse::Agents
                    | Browse::History { .. }
                    | Browse::Machines
                    | Browse::Files(_)
                    | Browse::Devices,
                ..
            } => None,
        }
    }

    fn rename_stage(&self) -> Option<BrowseStage> {
        let (on, renames, aimed) = match self.rename_row()? {
            RenameRow::Worktree(on, place) => {
                let name = self.row_worktree(on, place).named.name().to_owned();
                let renames = menu::Renames::Worktree(place.worktree);
                (
                    on.clone(),
                    renames,
                    ChainTarget::Worktree {
                        place: place.clone(),
                        name,
                    },
                )
            }
            RenameRow::Project(on, project) => {
                let renames = menu::Renames::Project(project.id());
                (on.clone(), renames, ChainTarget::Project(project.clone()))
            }
        };
        Some(BrowseStage::Prompt {
            prompt: Prompt::rename(renames),
            on,
            aimed,
        })
    }

    fn taken(&self, on: &Machine) -> Vec<&str> {
        let projects = self
            .shelved(on)
            .into_iter()
            .flat_map(|shelved| &shelved.projects);
        let projects = projects.map(|housed| housed.project.listed().name().as_str());
        self.here_session(on).into_iter().chain(projects).collect()
    }

    fn edit_term(&mut self, edit: impl FnOnce(&mut SingleLine<TYPED_BYTES_MAX>) -> bool) {
        if edit(&mut self.term) {
            self.debounce_sessions();
            self.rebuild(true);
        }
    }

    fn rebuild(&mut self, snap: bool) {
        self.dirty.mark_all(snap);
        self.rebuild_pick_project(snap);
        self.rebuild_active_if_dirty();
        self.follow();
    }

    fn refresh_projects_after_lookup(&mut self) {
        self.dirty.mark_projects(false);
        self.rebuild_pick_project(false);
        self.rebuild_active_if_dirty();
        self.follow();
    }

    fn rebuild_active_if_dirty(&mut self) {
        match &self.mode {
            Mode::Commands {
                stage: CommandStage::PickProject { .. },
                ..
            } => {}
            Mode::Commands { .. } => {
                if let Some(snap) = self.dirty.actions.take() {
                    self.rebuild_actions(snap);
                }
            }
            Mode::Browse {
                browse: Browse::Worktrees { .. },
                ..
            } => {
                if let Some(snap) = self.dirty.worktrees.take() {
                    self.rebuild_worktrees(snap);
                }
            }
            Mode::Browse {
                browse: Browse::Agents,
                ..
            } => {
                if let Some(snap) = self.dirty.agents.take() {
                    self.rebuild_agents(snap);
                }
            }
            Mode::Browse {
                browse: Browse::Projects,
                ..
            } => {
                if let Some(snap) = self.dirty.projects.take() {
                    self.rebuild_projects(snap);
                }
            }
            Mode::Browse {
                browse: Browse::History { .. },
                ..
            } => {
                if let Some(snap) = self.dirty.history.take() {
                    self.rebuild_history(snap);
                }
            }
            Mode::Browse {
                browse: Browse::Machines,
                ..
            } => {
                if let Some(snap) = self.dirty.machines.take() {
                    self.rebuild_machines(snap);
                }
            }
            Mode::Browse {
                browse: Browse::Files(_),
                ..
            } => {
                if let Some(snap) = self.dirty.files.take() {
                    self.rebuild_files(snap);
                }
            }
            Mode::Browse {
                browse: Browse::Devices,
                ..
            } => {
                if let Some(snap) = self.dirty.devices.take() {
                    self.rebuild_devices(snap);
                }
            }
        }
    }

    fn enter_machine(&mut self) -> Picked {
        let Some(row) = self.machines.selected() else {
            return Picked::Nothing;
        };
        match &row.key {
            MachineKey::Machine { on, .. } => Picked::FocusMachine(on.clone()),
            MachineKey::Add => {
                self.set_browse_stage(BrowseStage::Prompt {
                    prompt: Prompt::machine(),
                    on: Machine::Local,
                    aimed: ChainTarget::Palette,
                });
                Picked::Nothing
            }
        }
    }

    fn forget_selected_machine(&self) -> Picked {
        match self.machines.selected().map(|row| &row.key) {
            Some(MachineKey::Machine {
                on: Machine::Remote(destination),
                ..
            }) => Picked::Done {
                done: Done::Forget(destination.clone()),
                origin: self.palette.context.origin(),
            },
            Some(
                MachineKey::Machine {
                    on: Machine::Local, ..
                }
                | MachineKey::Add,
            )
            | None => Picked::Nothing,
        }
    }

    fn reconnect_selected_machine(&self) -> Picked {
        match self.machines.selected().map(|row| &row.key) {
            Some(MachineKey::Machine { on, reach, .. })
                if reach.can_reconnect() || reach.is_reconnecting() =>
            {
                Picked::ReconnectMachine(on.clone())
            }
            Some(MachineKey::Machine { .. } | MachineKey::Add) | None => Picked::Nothing,
        }
    }

    fn rebuild_machines(&mut self, snap: bool) {
        #[cfg(test)]
        {
            self.rebuild_counts.machines += 1;
        }
        let term = self.term.as_str();
        let machine_label = |on: &Machine| match on {
            Machine::Local if self.listing.this.is_empty() => "local".to_owned(),
            on => self.machine_name(on),
        };
        let local_away = self.listing.away.as_deref();
        let mut entries: Vec<(MachineKey, String, &'static str)> = self
            .listing
            .shelves
            .iter()
            .map(|shelved| {
                let name = machine_label(&shelved.on);
                let kind = match &shelved.on {
                    Machine::Local => "local",
                    Machine::Remote(_) => "remote ssh",
                };
                let reach = if shelved.on == Machine::Local
                    && let Some(why) = local_away
                {
                    MachineReach::unreached(UnreachedReason::LocalDaemon, why, None)
                } else {
                    shelved.reach.clone()
                };
                (
                    MachineKey::Machine {
                        on: shelved.on.clone(),
                        reach,
                        projects: shelved.projects.len(),
                    },
                    name,
                    kind,
                )
            })
            .collect();
        if entries.is_empty() {
            let reach = match local_away {
                Some(why) => MachineReach::unreached(UnreachedReason::LocalDaemon, why, None),
                None => MachineReach::Reachable,
            };
            entries.push((
                MachineKey::Machine {
                    on: Machine::Local,
                    reach,
                    projects: 0,
                },
                machine_label(&Machine::Local),
                "local",
            ));
        }
        let rows = if term.is_empty() {
            let mut rows: Vec<Row<MachineKey>> = entries
                .into_iter()
                .map(|(key, name, _)| Row::plain(key, name))
                .collect();
            rows.push(Row::plain(MachineKey::Add, "Add machine…".to_owned()));
            rows
        } else {
            let mut matched: Vec<(u16, usize, Row<MachineKey>)> = Typos::found(|typos| {
                let fuzzy = Fuzzy::new(term, typos);
                let mut found = Vec::new();
                for (index, (key, name, kind)) in entries.iter().enumerate() {
                    let status = match key {
                        MachineKey::Machine { reach, .. } => reach.badge().0,
                        MachineKey::Add => "",
                    };
                    if let Some((score, hits)) = fuzzy.hits(name) {
                        found.push((
                            score,
                            index,
                            Row::named(key.clone(), label::Named::whole(name.clone()), hits),
                        ));
                    } else if let Some(score) = fuzzy.score(&format!("{name} {status} {kind}")) {
                        found.push((score, index, Row::plain(key.clone(), name.clone())));
                    }
                }
                let add_label = "Add machine…";
                if let Some((score, hits)) = fuzzy.hits(add_label) {
                    found.push((
                        score,
                        entries.len(),
                        Row::named(
                            MachineKey::Add,
                            label::Named::whole(add_label.to_owned()),
                            hits,
                        ),
                    ));
                } else if let Some(score) = fuzzy.score("add machine ssh host remote new") {
                    found.push((
                        score,
                        entries.len(),
                        Row::plain(MachineKey::Add, add_label.to_owned()),
                    ));
                }
                found
            });
            matched.sort_by(|(a_score, a_idx, _), (b_score, b_idx, _)| {
                Reverse(*a_score)
                    .cmp(&Reverse(*b_score))
                    .then_with(|| a_idx.cmp(b_idx))
            });
            matched.into_iter().map(|(_, _, row)| row).collect()
        };
        let start = if snap && self.aiming && term.is_empty() {
            rows.iter()
                .position(
                    |row| matches!(&row.key, MachineKey::Machine { on, .. } if *on == self.aim),
                )
                .unwrap_or(0)
        } else {
            0
        };
        let held = self
            .machines
            .selected()
            .map(|row| row.key.clone())
            .filter(|_| !snap);
        self.machines.replace(rows, held.as_ref(), start);
    }

    fn enter_file(&mut self) -> Picked {
        match self.files_lookup {
            FilesLookup::Idle | FilesLookup::Asking { .. } => return Picked::Nothing,
            FilesLookup::Failed { .. } => {
                self.retry_files();
                return Picked::Nothing;
            }
            FilesLookup::Listed { .. } => {}
        }
        let Some(row) = self.files.selected() else {
            return Picked::Nothing;
        };
        Picked::OpenFile {
            on: row.key.on.clone(),
            worktree: row.key.worktree,
            path: row.key.path.clone(),
        }
    }

    fn rebuild_files(&mut self, snap: bool) {
        #[cfg(test)]
        {
            self.rebuild_counts.files += 1;
        }
        let rows = match &self.files_lookup {
            FilesLookup::Listed { target, files } => {
                let term = self.term.as_str();
                if term.is_empty() {
                    files
                        .files
                        .iter()
                        .map(|entry| {
                            let key = FileKey {
                                on: target.on.clone(),
                                worktree: target.worktree,
                                path: entry.path.clone(),
                                status: entry.status,
                            };
                            Row::plain(key, entry.path.to_string())
                        })
                        .collect()
                } else {
                    let mut matched = Typos::found(|typos| {
                        let fuzzy = Fuzzy::new(term, typos);
                        files
                            .files
                            .iter()
                            .filter_map(|entry| {
                                let (score, hits) = fuzzy.hits(entry.path.as_str())?;
                                Some((score, entry, hits))
                            })
                            .collect()
                    });
                    matched.sort_by(|(a_score, a_entry, _), (b_score, b_entry, _)| {
                        Reverse(*a_score)
                            .cmp(&Reverse(*b_score))
                            .then_with(|| a_entry.path.cmp(&b_entry.path))
                    });
                    matched
                        .into_iter()
                        .map(|(_, entry, hits)| {
                            let key = FileKey {
                                on: target.on.clone(),
                                worktree: target.worktree,
                                path: entry.path.clone(),
                                status: entry.status,
                            };
                            Row::named(key, label::Named::whole(entry.path.to_string()), hits)
                        })
                        .collect()
                }
            }
            FilesLookup::Idle | FilesLookup::Asking { .. } | FilesLookup::Failed { .. } => {
                Vec::new()
            }
        };
        let held = self
            .files
            .selected()
            .map(|row| row.key.clone())
            .filter(|_| !snap);
        self.files.replace(rows, held.as_ref(), 0);
    }

    fn enter_device(&mut self) -> Picked {
        match self.devices_lookup {
            DevicesLookup::Idle | DevicesLookup::Asking { .. } => return Picked::Nothing,
            DevicesLookup::Failed(_) => {
                self.retry_devices();
                return Picked::Nothing;
            }
            DevicesLookup::Listed(_) => {}
        }
        let Some(row) = self.devices.selected() else {
            return Picked::Nothing;
        };
        if !self.revoking_devices.insert(row.key.id.clone()) {
            return Picked::Nothing;
        }
        assert!(self.revoking_devices.len() <= DEVICES_MAX);
        Picked::RevokeDevice {
            id: row.key.id.clone(),
            label: row.key.label.clone(),
        }
    }

    fn rebuild_devices(&mut self, snap: bool) {
        #[cfg(test)]
        {
            self.rebuild_counts.devices += 1;
        }
        let rows = match &self.devices_lookup {
            DevicesLookup::Listed(devices) => {
                let term = self.term.as_str();
                if term.is_empty() {
                    devices
                        .iter()
                        .map(|device| {
                            let display = if device.label.is_empty() {
                                device.id.as_str().to_owned()
                            } else {
                                format!("{} ({})", device.label, device.id)
                            };
                            Row::plain(
                                DeviceKey {
                                    id: device.id.clone(),
                                    label: device.label.clone(),
                                },
                                display,
                            )
                        })
                        .collect()
                } else {
                    let mut matched = Typos::found(|typos| {
                        let fuzzy = Fuzzy::new(term, typos);
                        devices
                            .iter()
                            .filter_map(|device| {
                                let display = if device.label.is_empty() {
                                    device.id.as_str().to_owned()
                                } else {
                                    format!("{} ({})", device.label, device.id)
                                };
                                let (score, hits) = fuzzy.hits(&display)?;
                                Some((score, device, display, hits))
                            })
                            .collect()
                    });
                    matched.sort_by(|(a_score, a_dev, _, _), (b_score, b_dev, _, _)| {
                        Reverse(*a_score)
                            .cmp(&Reverse(*b_score))
                            .then_with(|| a_dev.id.cmp(&b_dev.id))
                    });
                    matched
                        .into_iter()
                        .map(|(_, device, display, hits)| {
                            Row::named(
                                DeviceKey {
                                    id: device.id.clone(),
                                    label: device.label.clone(),
                                },
                                label::Named::whole(display),
                                hits,
                            )
                        })
                        .collect()
                }
            }
            DevicesLookup::Idle | DevicesLookup::Asking { .. } | DevicesLookup::Failed(_) => {
                Vec::new()
            }
        };
        let held = self
            .devices
            .selected()
            .map(|row| row.key.clone())
            .filter(|_| !snap);
        self.devices.replace(rows, held.as_ref(), 0);
    }

    fn rebuild_history(&mut self, snap: bool) {
        #[cfg(test)]
        {
            self.rebuild_counts.history += 1;
        }
        let rows = self.history_lookup.shown().map_or_else(Vec::new, |shown| {
            let row = |session: &SessionSummary| {
                let key = HistoryKey {
                    on: shown.about.on.clone(),
                    session: session.clone(),
                };
                Row::plain(key, session.display_title())
            };
            shown.page.sessions.iter().map(row).collect()
        });
        let was = self.history.selected().map(|row| row.key.clone());
        let held = was.as_ref().filter(|_| !snap);
        self.history.replace(rows, held, 0);
        if self.history.selected().map(|row| &row.key) != was.as_ref() {
            self.history_preview_scroll.set(0);
        }
    }

    fn rebuild_agents(&mut self, snap: bool) {
        #[cfg(test)]
        {
            self.rebuild_counts.agents += 1;
        }
        let ruled = !self.listing.remotes.is_empty();
        let term = self.term.as_str();
        let agents = Typos::found(|typos| {
            let finder = Finder::of(term, typos);
            let mut agents = Vec::new();
            for (on, runs) in self.each() {
                let rule = ruled.then(|| self.machine_name(&on));
                let found = self.agent_rows(finder.as_ref(), &on, runs);
                grouped(&mut agents, found, rule);
            }
            agents
        });
        let held_agent = self
            .agents
            .selected()
            .map(|row| row.key.clone())
            .filter(|_| !snap);
        self.agents.replace(agents, held_agent.as_ref(), 0);
    }

    fn rebuild_worktrees(&mut self, snap: bool) {
        #[cfg(test)]
        {
            self.rebuild_counts.worktrees += 1;
        }
        let term = self.term.as_str();
        let mut worktrees = Typos::found(|typos| {
            let finder = Finder::of(term, typos);
            self.worktree_rows(finder.as_ref())
        });
        if worktrees.is_empty() && self.worktree_scope().is_none() {
            worktrees = self.typed_rows();
        }
        let worktree_start = match worktrees.first().map(|row| &row.key) {
            Some(Key::Worktree { on, place }) if self.is_shown(on, place) => {
                usize::from(self.term.is_empty())
            }
            Some(_) | None => 0,
        };
        let held_worktree = self
            .worktrees
            .selected()
            .map(|row| row.key.clone())
            .filter(|_| !snap);
        self.worktrees
            .replace(worktrees, held_worktree.as_ref(), worktree_start);
    }

    fn rebuild_actions(&mut self, snap: bool) {
        #[cfg(test)]
        {
            self.rebuild_counts.actions += 1;
        }
        let term = self.term.as_str();
        let actions = Typos::found(|typos| self.action_rows(Finder::of(term, typos).as_ref()));
        let held_action = self
            .actions
            .selected()
            .map(|row| row.key.clone())
            .filter(|_| !snap);
        self.actions.replace(actions, held_action.as_ref(), 0);
        self.sync_quick_command_harness_override();
    }

    fn rebuild_projects(&mut self, snap: bool) {
        #[cfg(test)]
        {
            self.rebuild_counts.projects += 1;
        }
        let (projects, aimed) = self.project_rows();
        let held_project = self
            .projects
            .selected()
            .map(|row| row.key.clone())
            .filter(|_| !snap && !self.aiming);
        self.projects
            .replace(projects, held_project.as_ref(), aimed.unwrap_or(0));
    }

    fn rebuild_pick_project(&mut self, snap: bool) {
        let Mode::Commands {
            stage: CommandStage::PickProject { kind, query, .. },
            ..
        } = &self.mode
        else {
            return;
        };
        #[cfg(test)]
        {
            self.rebuild_counts.pick_project += 1;
        }
        let term = query.as_str().to_owned();
        match kind {
            PickProjectKind::NewWorktree { .. } => {
                let (built, aimed) = self.worktree_project_rows(&term);
                let Mode::Commands {
                    stage:
                        CommandStage::PickProject {
                            kind: PickProjectKind::NewWorktree { rows, .. },
                            ..
                        },
                    ..
                } = &mut self.mode
                else {
                    return;
                };
                let held = rows
                    .selected()
                    .map(|row| row.key.clone())
                    .filter(|_| !snap && !self.aiming);
                rows.replace(built, held.as_ref(), aimed.unwrap_or(0));
            }
            PickProjectKind::FileIssue { .. } => {
                let (built, aimed) = self.issue_project_rows(&term);
                let Mode::Commands {
                    stage:
                        CommandStage::PickProject {
                            kind: PickProjectKind::FileIssue { rows },
                            ..
                        },
                    ..
                } = &mut self.mode
                else {
                    return;
                };
                let held = rows
                    .selected()
                    .map(|row| row.key.clone())
                    .filter(|_| !snap && !self.aiming);
                rows.replace(built, held.as_ref(), aimed.unwrap_or(0));
            }
        }
    }

    fn worktree_rows(&self, finder: Option<&Finder>) -> Vec<Row> {
        if let Some(Scope { on, project, .. }) = self.worktree_scope() {
            return self.worktree_rows_scoped(finder, on, *project);
        }
        self.listed_worktrees(finder)
    }

    fn listed_worktrees(&self, finder: Option<&Finder>) -> Vec<Row> {
        let tagged = self.tagged();
        let mut found = Vec::new();
        let mut machines = Vec::new();
        for shelved in &self.listing.shelves {
            let on = &shelved.on;
            if shelved.projects.is_empty() && (tagged || shelved.reach.is_away()) {
                machines.push(Row::plain(
                    Key::Machine { on: on.clone() },
                    self.machine_name(on),
                ));
            }
            for housed in &shelved.projects {
                let project = housed.project.listed().name().as_str();
                if let Holds::Clone {
                    worktrees,
                    unopened,
                } = &housed.holds
                    && worktrees.is_empty()
                {
                    let key = Key::Project {
                        on: on.clone(),
                        project: housed.project.clone(),
                        lone: Lone::of(unopened),
                    };
                    let dir = sidebar::short_cwd(housed.dir.as_str());
                    found.push((
                        on,
                        (
                            None,
                            label::Named::whole(project.to_owned()),
                            vec![dir],
                            key,
                        ),
                    ));
                    continue;
                }
                for worktree in housed.worktrees() {
                    let name = label::Named::placed(project, worktree.named.name());
                    let folder = sidebar::short_cwd(worktree.folder.as_str());
                    let branch = worktree
                        .named
                        .apart()
                        .map(|branch| branch.as_str().to_owned());
                    let title = worktree.flow_title.as_ref().map(FlowTitle::to_string);
                    let also: Vec<String> =
                        branch.into_iter().chain(title).chain([folder]).collect();
                    let key = Key::Worktree {
                        on: on.clone(),
                        place: housed.place(worktree.id),
                    };
                    found.push((on, (worktree.used, name, also, key)));
                }
            }
        }
        self.disambiguate_machines(&mut found);
        found.sort_by_key(|(_, (used, ..))| Reverse(*used));
        let mut rows = matched(finder, found.iter().map(|(_, entry)| candidate_of(entry)));
        if finder.is_none() {
            rows.extend(machines);
        }
        rows
    }

    fn disambiguate_machines(&self, found: &mut [(&Machine, Found)]) {
        #[derive(Clone, Copy, PartialEq, Eq)]
        enum SeenOn<'a> {
            One(&'a Machine),
            Multiple,
        }

        if !self.tagged() {
            return;
        }
        let mut seen_on: HashMap<&str, SeenOn<'_>> = HashMap::with_capacity(found.len());
        let mut any_ambiguous = false;
        for (on, (_, name, _, _)) in found.iter() {
            seen_on
                .entry(name.shown())
                .and_modify(|seen| {
                    if *seen != SeenOn::One(on) {
                        *seen = SeenOn::Multiple;
                        any_ambiguous = true;
                    }
                })
                .or_insert(SeenOn::One(on));
        }
        if !any_ambiguous {
            return;
        }
        let ambiguous: Vec<bool> = found
            .iter()
            .map(|(_, (_, name, _, _))| seen_on.get(name.shown()) == Some(&SeenOn::Multiple))
            .collect();
        assert_eq!(
            ambiguous.len(),
            found.len(),
            "one ambiguity flag per listed row"
        );
        for ((on, (_, name, _, _)), is_ambiguous) in found.iter_mut().zip(ambiguous) {
            if is_ambiguous {
                let machine = self.machine_name(on);
                name.prefix_machine(&machine);
            }
        }
    }

    fn worktree_rows_scoped(
        &self,
        finder: Option<&Finder>,
        on: &Machine,
        project: ProjectId,
    ) -> Vec<Row> {
        let shelved = self
            .listing
            .shelves
            .iter()
            .filter(|shelved| shelved.on == *on);
        let housed = shelved.flat_map(|shelved| &shelved.projects);
        let scoped = housed.filter(|housed| housed.project.id() == project);
        let found: Vec<Found> = scoped.flat_map(|housed| unopened_of(on, housed)).collect();
        matched(finder, candidates_of(&found))
    }

    fn agent_rows(&self, finder: Option<&Finder>, on: &Machine, runs: &Runs) -> Vec<Row> {
        let yours = self.here_view(on);
        let agents = runs
            .agents
            .iter()
            .filter(|seated| yours.is_none_or(|here| !seated.place.matches_view(here)));
        let agents: Vec<(label::Named, Vec<Option<&str>>, Key)> = agents
            .map(|seated| {
                let session = seated.place.listed().name().as_str();
                let also = vec![Some(session), Some(seated.dir.as_str())];
                let key = Key::Agent {
                    on: on.clone(),
                    place: seated.place.clone(),
                };
                (
                    label::Named::whole(agent_name(&runs.agents, seated)),
                    also,
                    key,
                )
            })
            .collect();
        matched(finder, agents.into_iter())
    }

    fn collect_project_rows<K>(
        &self,
        term: &str,
        focused: Option<&(Machine, ProjectId)>,
        map_existing: impl Fn(IssueProjectKey) -> K,
        map_home: impl Fn(Machine, projects::Below) -> Option<K>,
        append_github: impl Fn(&Fuzzy, &str, &Machine, &mut Vec<Row<K>>),
        typed_row: impl Fn(&Machine, &[Row<K>]) -> Option<Row<K>>,
    ) -> (Vec<Row<K>>, Option<usize>) {
        let mut machines = self.machines();
        if let Some((focused_on, _)) = focused
            && let Some(index) = machines.iter().position(|on| on == focused_on)
        {
            let machine = machines.remove(index);
            machines.insert(0, machine);
        }
        let ruled = machines.len() > 1;
        let typed = Folder::typed(term);
        let per_machine = Typos::found(|typos| {
            let fuzzy = Fuzzy::new(term, typos);
            let per_machine = machines.iter().filter_map(|on| {
                let taken = self.taken(on);
                let projects = self.projects_on(on);
                let mut kept: Vec<(&Housed, Option<(Used, WorktreeId)>)> = projects
                    .iter()
                    .map(|housed| (housed, last_used(housed)))
                    .collect();
                kept.sort_by_key(|(housed, last)| {
                    let focused_first = focused.is_some_and(|(focused_on, focused_id)| {
                        focused_on == on && housed.project.id() == *focused_id
                    });
                    (!focused_first, Reverse(last.map(|(used, _)| used)))
                });
                let kept = kept.into_iter().map(|(housed, last)| {
                    let goes = match last {
                        Some((_, id)) => Goes::Last(housed.place(id)),
                        None => Goes::Home(housed.project.clone()),
                    };
                    let name = housed.project.listed().name().to_string();
                    let dir = housed.dir.clone();
                    (
                        map_existing(IssueProjectKey::Housed {
                            on: on.clone(),
                            dir: dir.clone(),
                            goes,
                        }),
                        name,
                        dir,
                    )
                });
                let unkept = self
                    .found_on(on)
                    .iter()
                    .filter(|it| unhoused(projects, it.path()));
                let unkept = unkept.map(|repository| {
                    let name = repository.name().free(&taken);
                    let shown = name.to_string();
                    let (on, path) = (on.clone(), repository.path().clone());
                    (
                        map_existing(IssueProjectKey::Repository {
                            on,
                            repository: repository.clone(),
                            name,
                        }),
                        shown,
                        path,
                    )
                });
                let mut rows = place_rows(&fuzzy, term, kept.chain(unkept));
                let owned = self.owned_on(on);
                if let Some(folder) = typed.as_ref().filter(|it| !it.is_in(owned)) {
                    let key = match folder {
                        Folder::At(dir) => Some(map_existing(IssueProjectKey::Absolute {
                            on: on.clone(),
                            dir: dir.clone(),
                        })),
                        Folder::Home(below) => map_home(on.clone(), below.clone()),
                    };
                    if let Some(key) = key {
                        rows.push(Row::plain(key, folder.to_string()));
                    }
                }
                append_github(&fuzzy, term, on, &mut rows);
                (!rows.is_empty()).then_some((on, rows))
            });
            per_machine.collect()
        });
        let mut matches = per_machine.into_iter().peekable();
        let (mut rows, mut aimed) = (Vec::new(), None);
        for on in &machines {
            let mut found = matches
                .next_if(|(machine, _)| *machine == on)
                .map(|(_, rows)| rows)
                .unwrap_or_default();
            if let Some(row) = typed_row(on, &found) {
                found.push(row);
            }
            let first = grouped(&mut rows, found, ruled.then(|| self.machine_name(on)));
            if self.aim == *on {
                aimed = first;
            }
        }
        assert!(matches.next().is_none(), "matches follow the machine order");
        if let Some(aimed) = aimed {
            assert!(aimed < rows.len(), "the aimed machine's first row is a row");
        }
        (rows, aimed)
    }

    fn issue_project_rows(&self, term: &str) -> (Vec<Row<IssueProjectKey>>, Option<usize>) {
        let focused = self
            .palette
            .context
            .project()
            .map(|project| (self.palette.context.machine().clone(), project.id()));
        self.collect_project_rows(
            term,
            focused.as_ref(),
            |key| key,
            |_, _| None,
            |_, _, _, _| {},
            |_, _| None,
        )
    }

    fn worktree_project_rows(&self, term: &str) -> (Vec<Row<WorktreeProjectKey>>, Option<usize>) {
        self.collect_project_rows(
            term,
            None,
            WorktreeProjectKey::Existing,
            |on, below| Some(WorktreeProjectKey::Home { on, below }),
            |_, _, _, _| {},
            |_, _| None,
        )
    }

    fn project_rows(&self) -> (Vec<Row<ProjectKey>>, Option<usize>) {
        let term = self.term.as_str();
        let typed = TypedProject::parse(term);
        self.collect_project_rows(
            term,
            None,
            |existing| existing.to_project_key(),
            |on, below| {
                Some(ProjectKey::Folder {
                    on,
                    folder: Folder::Home(below),
                })
            },
            |fuzzy, term, on, rows| {
                if let Some(found) = self.github_found_on(on) {
                    rows.extend(github_rows(fuzzy, term, on, found));
                }
            },
            |on, rows| match typed.as_ref()? {
                TypedProject::Clone(repository) => {
                    typed_clone_row(repository, on, self.github_found_on(on), rows)
                }
                TypedProject::New(folder) => self.typed_new_row(folder, on),
            },
        )
    }

    fn typed_new_row(&self, folder: &NewFolder, on: &Machine) -> Option<Row<ProjectKey>> {
        let named = |name: &str| name.eq_ignore_ascii_case(folder.as_str());
        let kept = self
            .projects_on(on)
            .iter()
            .any(|housed| named(housed.project.listed().name().as_str()));
        let found = self
            .found_on(on)
            .iter()
            .any(|repository| named(repository.name().as_str()));
        if kept || found {
            return None;
        }
        let name = folder.as_str().to_owned();
        let key = ProjectKey::New {
            on: on.clone(),
            folder: folder.clone(),
        };
        Some(Row::plain(key, name))
    }

    fn machine_name(&self, on: &Machine) -> String {
        match on {
            Machine::Local => self.listing.this.clone(),
            Machine::Remote(destination) => destination.to_string(),
        }
    }

    fn follow(&mut self) {
        let preview = match &self.mode {
            Mode::Commands { .. }
            | Mode::Browse {
                stage: BrowseStage::Prompt { .. },
                ..
            }
            | Mode::Browse {
                browse: Browse::History { .. } | Browse::Machines | Browse::Devices,
                ..
            } => None,
            Mode::Browse {
                browse: Browse::Projects,
                ..
            } => match self.projects.selected().map(|row| &row.key) {
                Some(ProjectKey::Housed { on, dir, .. }) => {
                    Some(Preview::Dir((on.clone(), dir.clone())))
                }
                Some(ProjectKey::Repository { on, repository, .. }) => {
                    Some(Preview::Dir((on.clone(), repository.path().clone())))
                }
                Some(
                    ProjectKey::Folder { .. } | ProjectKey::GitHub { .. } | ProjectKey::New { .. },
                )
                | None => None,
            },
            Mode::Browse {
                browse: Browse::Worktrees { .. },
                ..
            } => match self.worktrees.selected().map(|row| &row.key) {
                Some(Key::Worktree { on, place }) => {
                    let focus = self.focus(on, self.row_worktree(on, place));
                    let looked = |focus| (on.clone(), place.project.id(), Some(focus));
                    focus.map(|focus| Preview::Screen(looked(focus)))
                }
                Some(Key::Unopened { on, folder, .. }) => {
                    Some(Preview::Dir((on.clone(), folder.clone())))
                }
                _ => None,
            },
            Mode::Browse {
                browse: Browse::Agents,
                ..
            } => match self.agents.selected().map(|row| &row.key) {
                Some(Key::Agent { on, place }) => Some(Preview::Screen((
                    on.clone(),
                    place.listed().project(),
                    Some(place.terminal()),
                ))),
                _ => None,
            },
            Mode::Browse {
                browse: Browse::Files(_),
                ..
            } => self.files.selected().map(|row| {
                Preview::File((row.key.on.clone(), row.key.worktree, row.key.path.clone()))
            }),
        };
        match (preview, &self.wanted) {
            (Some(preview), Some((wanted, _))) if preview == *wanted => {}
            (Some(preview), _) => {
                match &preview {
                    Preview::Screen(looked) => {
                        if matches!(self.peeks.get(looked), Some(Peek::Failed(_))) {
                            self.peeks.remove(looked);
                        }
                    }
                    Preview::Dir(located) => {
                        if matches!(self.contents.get(located), Some(Contents::Failed(_))) {
                            self.contents.remove(located);
                        }
                    }
                    Preview::File(file) => {
                        if matches!(self.file_previews.get(file), Some(FilePreview::Failed(_))) {
                            self.file_previews.remove(file);
                        }
                    }
                }
                self.wanted = Some((preview, Instant::now()));
            }
            (None, _) => self.wanted = None,
        }
    }

    fn notes(
        &self,
        active: ActiveList<'_>,
        list_error: Option<&str>,
        width: usize,
    ) -> Vec<Line<'static>> {
        let error = Style::new().fg(ERROR);
        let mut notes = Vec::new();
        if let Mode::Browse {
            stage: BrowseStage::Asking { asks, .. },
            ..
        } = &self.mode
        {
            let asking = Style::new().fg(ACCENT).add_modifier(Modifier::BOLD);
            notes.extend(menu::wrap(asks, width, asking));
        }
        if let Some(why) = list_error {
            notes.extend(menu::wrap(why, width, error));
        }
        match active {
            ActiveList::Commands { .. } | ActiveList::Worktrees { .. } => {}
            ActiveList::PickWorktreeProject { .. }
            | ActiveList::PickIssueProject { .. }
            | ActiveList::Projects(_) => {
                let show_github = matches!(active, ActiveList::Projects(_));
                for on in self.machines() {
                    let mut local_failed = None;
                    match self.lookups.get(&on) {
                        Some(Lookup::Failed(why)) => {
                            local_failed = Some(why.as_str());
                            notes.extend(menu::wrap(why, width, error));
                        }
                        Some(Lookup::Listed(found)) => {
                            for why in &found.unread {
                                notes.extend(menu::wrap(why, width, error));
                            }
                            let projects = self.projects_on(&on);
                            let holding = found.repositories.iter();
                            let holding = holding.filter(|it| holds_a_project(projects, it.path()));
                            let holding = holding.count();
                            if holding > 0 {
                                let there = match &on {
                                    Machine::Local => String::new(),
                                    Machine::Remote(destination) => format!("{destination}: "),
                                };
                                let why = format!("left out {holding} clones a project lies in");
                                notes.extend(menu::wrap(&format!("{there}{why}"), width, error));
                            }
                        }
                        Some(Lookup::Asking(_)) | None => {}
                    }
                    if show_github {
                        match self.github_lookups.get(&on) {
                            Some(GitHubLookup::Failed(why))
                                if local_failed != Some(why.as_str()) =>
                            {
                                notes.extend(menu::wrap(why, width, error));
                            }
                            Some(GitHubLookup::Listed(found)) => {
                                for why in found.unread() {
                                    notes.extend(menu::wrap(why, width, error));
                                }
                            }
                            Some(GitHubLookup::Failed(_) | GitHubLookup::Asking(_)) | None => {}
                        }
                    }
                }
            }
            ActiveList::Agents(_) | ActiveList::Machines(_) => {
                if let Some(why) = &self.listing.away {
                    let why = format!("luned does not answer: {why}");
                    notes.extend(menu::wrap(&why, width, error));
                }
            }
            ActiveList::History { .. } => match &self.history_lookup {
                HistoryLookup::Failed(why) => {
                    let note = format!("{why} (Ctrl+r or Enter to retry)");
                    notes.extend(menu::wrap(&note, width, error));
                }
                lookup if lookup.shown().is_some_and(|shown| shown.page.truncated) => {
                    let note = "showing bounded results; narrow query or scope for more";
                    notes.extend(menu::wrap(note, width, Style::new().fg(moonlight::MUTE)));
                }
                HistoryLookup::Idle
                | HistoryLookup::Debouncing { .. }
                | HistoryLookup::Asking { .. }
                | HistoryLookup::Listed(_) => {}
            },
            ActiveList::Files(_) => match &self.files_lookup {
                FilesLookup::Failed { why, .. } => {
                    let note = format!("{why} (Ctrl+r or Enter to retry)");
                    notes.extend(menu::wrap(&note, width, error));
                }
                FilesLookup::Listed { files, .. } if files.truncated => {
                    let note = format!(
                        "only the first {WORKTREE_FILES_MAX} files are listed and searched"
                    );
                    notes.extend(menu::wrap(&note, width, Style::new().fg(moonlight::MUTE)));
                }
                FilesLookup::Idle | FilesLookup::Asking { .. } | FilesLookup::Listed { .. } => {}
            },
            ActiveList::Devices(_) => match &self.devices_lookup {
                DevicesLookup::Failed(why) => {
                    let note = format!("{why} (Ctrl+r or Enter to retry)");
                    notes.extend(menu::wrap(&note, width, error));
                }
                DevicesLookup::Idle | DevicesLookup::Asking { .. } | DevicesLookup::Listed(_) => {}
            },
        }
        notes
    }

    fn body(
        &self,
        active: ActiveList<'_>,
        width: usize,
        room: usize,
        wall: SystemTime,
    ) -> (Vec<Line<'static>>, Spots<Pick>, Cadence) {
        let mut lines = Vec::new();
        let mut spots = Spots::default();
        let mut cadence = Cadence::default();
        let mut room = room;
        if matches!(active, ActiveList::Agents(_))
            && let Some((yours, agents)) = self.yours()
        {
            if room == 0 {
                return (lines, spots, cadence);
            }
            lines.push(here_line(&agent_name(agents, yours), width));
            room -= 1;
        }
        if room == 0 {
            return (lines, spots, cadence);
        }
        let frame = sidebar::frame(wall);
        match active {
            ActiveList::PickWorktreeProject { rows, .. } => {
                self.render_rows(
                    rows,
                    active,
                    width,
                    room,
                    &mut lines,
                    &mut spots,
                    |shown, row_width| {
                        (
                            self.worktree_project_row_line(shown, row_width),
                            Pick::ProjectRow(shown.key.to_project_key()),
                        )
                    },
                );
            }
            ActiveList::PickIssueProject { rows, .. } => {
                self.render_rows(
                    rows,
                    active,
                    width,
                    room,
                    &mut lines,
                    &mut spots,
                    |shown, row_width| {
                        (
                            self.issue_project_row_line(shown, row_width),
                            Pick::ProjectRow(shown.key.to_project_key()),
                        )
                    },
                );
            }
            ActiveList::Projects(_) => {
                self.render_rows(
                    &self.projects,
                    active,
                    width,
                    room,
                    &mut lines,
                    &mut spots,
                    |shown, row_width| {
                        (
                            self.project_row_line(shown, row_width),
                            Pick::ProjectRow(shown.key.clone()),
                        )
                    },
                );
            }
            ActiveList::Commands { .. } => {
                self.render_key_rows(
                    &self.actions,
                    active,
                    width,
                    room,
                    frame,
                    wall,
                    &mut lines,
                    &mut spots,
                    &mut cadence,
                );
            }
            ActiveList::Worktrees { .. } => {
                self.render_key_rows(
                    &self.worktrees,
                    active,
                    width,
                    room,
                    frame,
                    wall,
                    &mut lines,
                    &mut spots,
                    &mut cadence,
                );
            }
            ActiveList::Agents(_) => {
                self.render_key_rows(
                    &self.agents,
                    active,
                    width,
                    room,
                    frame,
                    wall,
                    &mut lines,
                    &mut spots,
                    &mut cadence,
                );
            }
            ActiveList::History { .. } => {
                self.render_rows(
                    &self.history,
                    active,
                    width,
                    room,
                    &mut lines,
                    &mut spots,
                    |shown, row_width| {
                        (
                            self.history_row_line(shown, row_width, wall),
                            Pick::HistoryRow(shown.key.clone()),
                        )
                    },
                );
            }
            ActiveList::Machines(_) => {
                self.render_rows(
                    &self.machines,
                    active,
                    width,
                    room,
                    &mut lines,
                    &mut spots,
                    |shown, row_width| {
                        (
                            Self::machine_row_line(shown, row_width),
                            Pick::MachineRow(shown.key.clone()),
                        )
                    },
                );
            }
            ActiveList::Files(_) => {
                self.render_rows(
                    &self.files,
                    active,
                    width,
                    room,
                    &mut lines,
                    &mut spots,
                    |shown, row_width| {
                        (
                            Self::file_row_line(shown, row_width),
                            Pick::FileRow(shown.key.clone()),
                        )
                    },
                );
            }
            ActiveList::Devices(_) => {
                self.render_rows(
                    &self.devices,
                    active,
                    width,
                    room,
                    &mut lines,
                    &mut spots,
                    |shown, row_width| {
                        (
                            Self::device_row_line(shown, row_width),
                            Pick::DeviceRow(shown.key.clone()),
                        )
                    },
                );
            }
        }
        (lines, spots, cadence)
    }

    fn device_row_line(row: &Row<DeviceKey>, width: usize) -> Line<'static> {
        if width == 0 {
            return Line::default();
        }
        let hit_style = Style::new().fg(ACCENT).add_modifier(Modifier::BOLD);
        let normal_style = Style::new().fg(moonlight::TEXT);
        let text = row.shown();
        let mut spans = vec![Span::raw(" ")];
        let max_text = width.saturating_sub(1);
        let needs_ellipsis = text.width() > max_text;
        let char_budget = if needs_ellipsis {
            max_text.saturating_sub(1)
        } else {
            max_text
        };
        let mut current = String::new();
        let mut current_style = normal_style;
        let mut used = 0usize;
        let mut hit_iter = row.hits.iter().copied().peekable();
        for (idx, ch) in text.chars().enumerate() {
            let ch_width = unicode_width::UnicodeWidthChar::width(ch).unwrap_or(0);
            if used + ch_width > char_budget {
                break;
            }
            let is_hit = hit_iter.peek().copied() == Some(idx);
            if is_hit {
                hit_iter.next();
            }
            let style = if is_hit { hit_style } else { normal_style };
            if style != current_style {
                if !current.is_empty() {
                    spans.push(Span::styled(std::mem::take(&mut current), current_style));
                }
                current_style = style;
            }
            current.push(ch);
            used += ch_width;
        }
        if !current.is_empty() {
            spans.push(Span::styled(current, current_style));
        }
        if needs_ellipsis && max_text > 0 {
            spans.push(Span::styled("…", normal_style));
        }
        let line = Line::from(spans);
        assert!(
            line.width() <= width,
            "device row line fits within its width"
        );
        line
    }

    fn machine_row_line(row: &Row<MachineKey>, width: usize) -> Line<'static> {
        if width == 0 {
            return Line::default();
        }
        let hit_style = Style::new().fg(ACCENT).add_modifier(Modifier::BOLD);
        let normal_style = Style::new().fg(moonlight::TEXT);
        let mute_style = Style::new().fg(moonlight::MUTE);
        let (badge_text, badge_style, detail) = match &row.key {
            MachineKey::Machine {
                reach, projects, ..
            } => {
                let (status, style) = reach.badge();
                let count = if reach.is_away() {
                    None
                } else if *projects == 1 {
                    Some("1 project".to_owned())
                } else {
                    Some(format!("{projects} projects"))
                };
                (status, style, count)
            }
            MachineKey::Add => ("ssh", Style::new().fg(ACCENT), Some("add host".to_owned())),
        };
        let name = row.shown();
        let min_name = name.width().min(4).min(width);
        let badge_gap = 2 + badge_text.width();
        let detail_gap = detail.as_ref().map_or(0, |text| 2 + text.width());
        let (show_badge, show_detail, name_room) =
            if detail.is_some() && width >= min_name + badge_gap + detail_gap {
                (true, true, width - badge_gap - detail_gap)
            } else if width >= min_name + badge_gap {
                (true, false, width - badge_gap)
            } else {
                (false, false, width)
            };
        let truncated = name.width() > name_room;
        let char_budget = if truncated {
            name_room.saturating_sub(1)
        } else {
            name_room
        };
        let mut spans = Vec::new();
        let mut current = String::new();
        let mut current_style = normal_style;
        let mut used = 0usize;
        for (idx, ch) in name.chars().enumerate() {
            let ch_width = unicode_width::UnicodeWidthChar::width(ch).unwrap_or(0);
            if used + ch_width > char_budget {
                break;
            }
            let style = if row.hits.binary_search(&idx).is_ok() {
                hit_style
            } else {
                normal_style
            };
            if style != current_style {
                if !current.is_empty() {
                    spans.push(Span::styled(std::mem::take(&mut current), current_style));
                }
                current_style = style;
            }
            current.push(ch);
            used += ch_width;
        }
        if !current.is_empty() {
            spans.push(Span::styled(current, current_style));
        }
        if truncated && name_room > 0 {
            spans.push(Span::styled("…", mute_style));
        }
        if show_badge {
            spans.push(Span::raw("  "));
            spans.push(Span::styled(badge_text.to_owned(), badge_style));
        }
        if show_detail && let Some(detail) = detail {
            spans.push(Span::raw("  "));
            spans.push(Span::styled(detail, mute_style));
        }
        let line = Line::from(spans);
        assert!(
            line.width() <= width,
            "machine row line fits within its width"
        );
        line
    }

    fn draw_machine_preview(&self, buffer: &mut Buffer, area: Rect) {
        let grey = Style::new().fg(moonlight::MUTE);
        let text_style = Style::new().fg(moonlight::TEXT);
        let hint_style = Style::new().fg(moonlight::YELLOW);
        let inner = usize::from(area.width.saturating_sub(BORDER_LINES)).max(1);
        let Some(row) = self.machines.selected() else {
            let lines = vec![Line::styled(" nothing highlighted", grey)];
            framed(buffer, area, "Preview", "", lines);
            return;
        };
        match &row.key {
            MachineKey::Machine {
                on,
                reach,
                projects,
            } => {
                let (status, status_style) = reach.badge();
                let kind = match on {
                    Machine::Local => "Local machine",
                    Machine::Remote(_) => "Remote SSH host",
                };
                let mut lines = vec![
                    Line::from(vec![
                        Span::raw(" "),
                        Span::styled(kind, grey),
                        Span::raw(" · "),
                        Span::styled(status, status_style),
                    ]),
                    Line::default(),
                ];
                match reach {
                    MachineReach::Reachable => {
                        if let Some(shelved) = self.shelved(on) {
                            if shelved.projects.is_empty() {
                                lines.push(Line::styled(" No open projects", grey));
                            } else {
                                for housed in shelved.projects.iter().take(12) {
                                    lines.push(Line::styled(
                                        format!(" • {}", housed.project.listed().name()),
                                        text_style,
                                    ));
                                }
                                if shelved.projects.len() > 12 {
                                    lines.push(Line::styled(
                                        format!(" … and {} more", shelved.projects.len() - 12),
                                        grey,
                                    ));
                                }
                            }
                        }
                    }
                    MachineReach::Reaching => {
                        lines.extend(menu::wrap(
                            "Connecting to remote host. Projects are unavailable while connecting.",
                            inner,
                            grey,
                        ));
                    }
                    MachineReach::Reconnecting => {
                        lines.extend(menu::wrap(
                            "Reconnecting to remote host. Projects will appear once connected.",
                            inner,
                            hint_style,
                        ));
                    }
                    MachineReach::Here => {
                        lines.extend(menu::wrap(
                            "This destination resolves to the local machine.",
                            inner,
                            grey,
                        ));
                    }
                    MachineReach::Unreached(detail) => {
                        lines.extend(menu::wrap(
                            "Projects are unavailable while this host is offline.",
                            inner,
                            grey,
                        ));
                        if let Some(why) = detail.why() {
                            assert_ne!(why, "");
                            assert!(!why.chars().any(char::is_control));
                            lines.push(Line::default());
                            lines.extend(menu::wrap(&format!("Reason: {why}"), inner, text_style));
                        }
                        if let Some(said) = detail.ssh_said() {
                            assert_ne!(said, "");
                            assert!(!said.chars().any(char::is_control));
                            lines.extend(menu::wrap(&format!("SSH said: {said}"), inner, grey));
                        }
                        lines.push(Line::default());
                        lines.extend(menu::wrap(
                            &format!("Recovery: {}", detail.reason().recovery_hint()),
                            inner,
                            hint_style,
                        ));
                    }
                }
                lines.push(Line::default());
                let mut actions = vec!["Enter focuses this machine in the sidebar."];
                if reach.can_reconnect() {
                    actions.push("Ctrl+r triggers an immediate reconnect.");
                } else if reach.is_reconnecting() {
                    actions.push("Reconnection is in progress.");
                }
                if matches!(on, Machine::Remote(_)) {
                    actions.push("Delete forgets this remote host.");
                }
                lines.extend(menu::wrap(&actions.join(" "), inner, grey));
                let right = match reach {
                    MachineReach::Reachable => {
                        if *projects == 1 {
                            "1 project".to_owned()
                        } else {
                            format!("{projects} projects")
                        }
                    }
                    MachineReach::Reaching => "connecting".to_owned(),
                    MachineReach::Reconnecting => "reconnecting".to_owned(),
                    MachineReach::Here => String::new(),
                    MachineReach::Unreached(_) => "offline".to_owned(),
                };
                framed(buffer, area, row.shown(), &right, lines);
            }
            MachineKey::Add => {
                let mut lines = vec![
                    Line::styled(" Add an SSH destination to lune's hosts file", grey),
                    Line::default(),
                ];
                lines.extend(menu::wrap(
                    "Enter opens the SSH destination prompt (for example user@host or an SSH config alias).",
                    inner,
                    grey,
                ));
                framed(buffer, area, "Add machine", "", lines);
            }
        }
    }

    fn file_row_line(row: &Row<FileKey>, width: usize) -> Line<'static> {
        let status_width = 3usize;
        let status_span = match row.key.status {
            Some(FileState::Untracked) => Span::styled("?  ", Style::new().fg(moonlight::GREEN)),
            Some(FileState::Staged) => Span::styled("A  ", Style::new().fg(moonlight::GREEN)),
            Some(FileState::Unstaged) => Span::styled("M  ", Style::new().fg(moonlight::YELLOW)),
            Some(FileState::PartlyStaged) => {
                Span::styled("MM ", Style::new().fg(moonlight::YELLOW))
            }
            None => Span::raw("   "),
        };
        let path_room = width.saturating_sub(status_width);
        let path = row.shown();
        let path_chars: Vec<char> = path.chars().collect();
        let total_width = path.width();
        let mut start_char = 0usize;
        let mut prefix_ellipsis = false;
        if total_width > path_room && path_room > 1 {
            prefix_ellipsis = true;
            let budget = path_room.saturating_sub(1);
            let mut used = 0usize;
            start_char = path_chars.len();
            for (idx, ch) in path_chars.iter().enumerate().rev() {
                let w = unicode_width::UnicodeWidthChar::width(*ch).unwrap_or(0);
                if used + w > budget {
                    break;
                }
                used += w;
                start_char = idx;
            }
        }
        let mut spans = vec![status_span];
        if prefix_ellipsis {
            spans.push(Span::styled("…", Style::new().fg(moonlight::MUTE)));
        }
        let hit_style = Style::new().fg(ACCENT).add_modifier(Modifier::BOLD);
        let normal_style = Style::new().fg(moonlight::TEXT);
        let dir_style = Style::new().fg(moonlight::MUTE);
        let last_slash = path_chars.iter().rposition(|ch| *ch == '/');
        let mut current = String::new();
        let mut current_style = normal_style;
        for (idx, ch) in path_chars.iter().enumerate().skip(start_char) {
            let style = if row.hits.binary_search(&idx).is_ok() {
                hit_style
            } else if last_slash.is_some_and(|slash| idx <= slash) {
                dir_style
            } else {
                normal_style
            };
            if style != current_style {
                if !current.is_empty() {
                    spans.push(Span::styled(std::mem::take(&mut current), current_style));
                }
                current_style = style;
            }
            current.push(*ch);
        }
        if !current.is_empty() {
            spans.push(Span::styled(current, current_style));
        }
        Line::from(spans)
    }

    fn history_row_line(
        &self,
        row: &Row<HistoryKey>,
        width: usize,
        wall: SystemTime,
    ) -> Line<'static> {
        let HistoryKey { session, .. } = &row.key;
        let live = session.live || self.live_session(&row.key).is_some();
        let harness = session.harness.program();
        let place = session.place.as_ref();
        let right = place
            .map(|place| place.worktree_name.clone())
            .into_iter()
            .chain(session.matched.as_ref().map(SessionMatch::hits))
            .chain([sidebar::age(session.last_activity, wall)])
            .collect::<Vec<String>>()
            .join(" · ");
        let badge = if live {
            format!("● {harness} ")
        } else {
            format!("  {harness} ")
        };
        let badge_width = badge.width();
        let right_width = right.width();
        let reserved = badge_width + right_width + 2;
        let label_room = width.saturating_sub(reserved);
        let title = if row.shown().width() > label_room {
            let mut clipped = String::new();
            let mut used = 0;
            for ch in row.shown().chars() {
                let w = unicode_width::UnicodeWidthChar::width(ch).unwrap_or(0);
                if used + w + 1 > label_room {
                    clipped.push('…');
                    break;
                }
                clipped.push(ch);
                used += w;
            }
            clipped
        } else {
            row.shown().to_owned()
        };
        let gap = width
            .saturating_sub(badge_width + title.width() + right_width + 1)
            .max(1);
        let badge_style = if live {
            Style::new().fg(ACCENT).add_modifier(Modifier::BOLD)
        } else {
            Style::new().fg(moonlight::MUTE)
        };
        Line::from(vec![
            Span::styled(badge, badge_style),
            Span::styled(title, Style::new().fg(moonlight::TEXT)),
            Span::raw(" ".repeat(gap)),
            Span::styled(right, Style::new().fg(moonlight::MUTE)),
        ])
    }

    fn render_key_rows(
        &self,
        rows: &Rows,
        active: ActiveList<'_>,
        width: usize,
        room: usize,
        frame: SpinnerFrame,
        wall: SystemTime,
        lines: &mut Vec<Line<'static>>,
        spots: &mut Spots<Pick>,
        cadence: &mut Cadence,
    ) {
        self.render_rows(
            rows,
            active,
            width,
            room,
            lines,
            spots,
            |shown, row_width| {
                if width > 0
                    && let Key::Agent { on, place } = &shown.key
                    && let Some(seated) = self.seated(on, place)
                {
                    if seated.mark == Mark::Busy {
                        cadence.spin();
                    }
                    if let Some(since) = seated.since {
                        cadence.age(since, wall);
                    }
                }
                (
                    self.row_line(shown, row_width, frame, wall),
                    Pick::Row(shown.key.clone()),
                )
            },
        );
    }

    fn render_rows<K>(
        &self,
        rows: &Rows<K>,
        active: ActiveList<'_>,
        width: usize,
        room: usize,
        lines: &mut Vec<Line<'static>>,
        spots: &mut Spots<Pick>,
        mut draw_row: impl FnMut(&Row<K>, usize) -> (Line<'static>, Pick),
    ) {
        if rows.rows.is_empty() {
            lines.extend(menu::wrap(
                &self.empty(active),
                width,
                Style::new().fg(moonlight::MUTE),
            ));
            return;
        }
        let row_width = width.saturating_sub(moonlight::SELECTION_GUTTER);
        let mut items = Vec::new();
        let mut lit_at = 0;
        for (at, row) in rows.rows.iter().enumerate() {
            items.extend(row.rules.machine.as_deref().map(Item::Machine));
            if rows.at == Some(at) {
                lit_at = items.len();
            }
            items.push(Item::Row(at));
        }
        let (start, end) = viewport(lit_at, items.len(), room);
        for item in &items[start..end] {
            let row = match item {
                Item::Machine(name) => {
                    lines.push(machine_rule(name, width));
                    continue;
                }
                Item::Row(row) => *row,
            };
            let lit = rows.at == Some(row);
            let shown = &rows.rows[row];
            let (line, pick) = draw_row(shown, row_width);
            if self.picks() {
                spots.add(lines.len(), 0..width, pick);
            }
            let state = moonlight::SelectionState::focused_if(lit);
            lines.push(moonlight::selection_line(line, state, state.box_ground()));
        }
    }

    fn issue_project_row_line(&self, row: &Row<IssueProjectKey>, width: usize) -> Line<'static> {
        match &row.key {
            IssueProjectKey::Absolute { .. } => issue_folder_row_line(row, width),
            IssueProjectKey::Housed { .. } | IssueProjectKey::Repository { .. } => {
                self.existing_project_row_line(row, &row.key, width)
            }
        }
    }

    fn existing_project_row_line<K>(
        &self,
        row: &Row<K>,
        key: &IssueProjectKey,
        width: usize,
    ) -> Line<'static> {
        let bold = Style::new().add_modifier(Modifier::BOLD);
        let dim = Style::new().fg(moonlight::MUTE);
        match key {
            IssueProjectKey::Housed { on, dir, .. } => {
                let away = self
                    .shelved(on)
                    .is_some_and(|shelved| shelved.reach.is_away());
                place_line(row, dir.as_str(), if away { dim } else { bold }, width)
            }
            IssueProjectKey::Repository { repository, .. } => {
                let path = repository.path().as_str();
                place_line(row, path, Style::new().fg(moonlight::TEXT), width)
            }
            IssueProjectKey::Absolute { .. } => folder_row_line(row, width),
        }
    }

    fn worktree_project_row_line(
        &self,
        row: &Row<WorktreeProjectKey>,
        width: usize,
    ) -> Line<'static> {
        match &row.key {
            WorktreeProjectKey::Existing(existing) => {
                self.existing_project_row_line(row, existing, width)
            }
            WorktreeProjectKey::Home { .. } => folder_row_line(row, width),
        }
    }

    fn project_row_line(&self, row: &Row<ProjectKey>, width: usize) -> Line<'static> {
        let bold = Style::new().add_modifier(Modifier::BOLD);
        let grey = Style::new().fg(moonlight::MUTE);
        match &row.key {
            ProjectKey::Housed { on, dir, .. } => {
                let away = self
                    .shelved(on)
                    .is_some_and(|shelved| shelved.reach.is_away());
                place_line(row, dir.as_str(), if away { grey } else { bold }, width)
            }
            ProjectKey::Repository { repository, .. } => {
                let path = repository.path().as_str();
                place_line(row, path, Style::new().fg(moonlight::TEXT), width)
            }
            ProjectKey::Folder { .. } => folder_row_line(row, width),
            ProjectKey::New { .. } => new_row_line(row, width),
            ProjectKey::GitHub { repository, .. } => {
                let fixed = Fill::Blank.least() + 1;
                let usable = width.saturating_sub(fixed);
                let spare = usable.saturating_sub(row.shown().width().min(usable / 2));
                let clone_into = sidebar::cut(&repository.clone_into(), spare);
                let right = Span::styled(clone_into, grey);
                let right_width = right.content.width();
                let room = width.saturating_sub(fixed + right_width);
                let (name, named) = sidebar::lit(
                    row.shown(),
                    room,
                    Keep::Start,
                    &row.hits,
                    Style::new().fg(moonlight::TEXT),
                );
                let mut spans = name;
                let gap = width.saturating_sub(named + right_width + 1);
                spans.push(Span::raw(" ".repeat(gap)));
                spans.push(right);
                spans.push(Span::raw(" "));
                Line::from(spans)
            }
        }
    }

    fn here_session(&self, on: &Machine) -> Option<&str> {
        let here = self.listing.here.as_ref().filter(|here| here.on() == on)?;
        Some(here.session())
    }

    fn here_view(&self, on: &Machine) -> Option<&ViewPlace> {
        self.listing
            .here
            .as_ref()
            .filter(|here| here.on() == on)?
            .view()
    }

    fn yours(&self) -> Option<(&Seated, &[Seated])> {
        let here = self.listing.here.as_ref()?;
        let (view, agents) = (here.view()?, &self.runs(here.on())?.agents);
        Some((
            agents
                .iter()
                .find(|seated| seated.place.matches_view(view))?,
            agents,
        ))
    }

    fn row_line(
        &self,
        row: &Row,
        width: usize,
        frame: SpinnerFrame,
        now: SystemTime,
    ) -> Line<'static> {
        let bold = Style::new().add_modifier(Modifier::BOLD);
        let grey = Style::new().fg(moonlight::MUTE);
        let fill = match &row.key {
            Key::Worktree { on, place } if self.is_shown(on, place) => Fill::Rule,
            _ => Fill::Blank,
        };
        let fixed = |lead: usize| lead + fill.least() + 1;
        let (lead, name_style, right) = match &row.key {
            Key::Worktree { on, place } => {
                let worktree = self.row_worktree(on, place);
                let away = self
                    .shelved(on)
                    .and_then(|shelved| shelved.reach.away_word());
                let usable = width.saturating_sub(fixed(0));
                let machined = row.name.is_machined();
                let spare = if machined {
                    usable.saturating_sub(row.shown().width())
                } else {
                    usable.saturating_sub(row.shown().width().min(usable / 2))
                };
                let right: Vec<Span<'static>> = worktree
                    .named
                    .apart()
                    .and_then(|branch| {
                        if machined {
                            if spare == 0 {
                                return None;
                            }
                            let cut = sidebar::cut(branch, spare);
                            let kept = !cut.is_empty() && (cut != "…" || branch.as_str() == "…");
                            kept.then(|| Span::styled(cut, grey))
                        } else {
                            Some(Span::styled(sidebar::cut(branch, spare), grey))
                        }
                    })
                    .into_iter()
                    .collect();
                let style = match (away, fill) {
                    (Some(_), _) => grey,
                    (None, Fill::Rule) => Style::new().fg(NAME).add_modifier(Modifier::BOLD),
                    (None, Fill::Blank) => bold,
                };
                (None, style, right)
            }
            Key::Project { on, lone, .. } => {
                let away = self
                    .shelved(on)
                    .and_then(|shelved| shelved.reach.away_word());
                let right = if row.name.is_machined() {
                    let usable = width.saturating_sub(fixed(0));
                    match usable.checked_sub(row.shown().width()) {
                        None => Vec::new(),
                        Some(spare) => {
                            let tag = Span::styled(lone.tag(), grey);
                            match away {
                                Some(word) => {
                                    let error = Span::styled(word, Style::new().fg(ERROR));
                                    if error.content.width() + 2 + tag.content.width() <= spare {
                                        vec![error, Span::raw("  "), tag]
                                    } else if error.content.width() <= spare {
                                        vec![error]
                                    } else {
                                        Vec::new()
                                    }
                                }
                                None if tag.content.width() <= spare => vec![tag],
                                None => Vec::new(),
                            }
                        }
                    }
                } else {
                    let mut right = self.tag(on, away);
                    right.push(Span::styled(lone.tag(), grey));
                    right
                };
                (None, if away.is_some() { grey } else { bold }, right)
            }
            Key::Unopened { on, .. } => {
                let away = self
                    .shelved(on)
                    .and_then(|shelved| shelved.reach.away_word());
                let mut right = self.tag(on, away);
                right.push(Span::styled(UNOPENED, grey));
                (None, grey, right)
            }
            Key::Machine { on } => {
                let away = self
                    .shelved(on)
                    .and_then(|shelved| shelved.reach.away_word());
                let said = match away {
                    Some(word) => Span::styled(word, Style::new().fg(ERROR)),
                    None => Span::styled("no projects", grey),
                };
                (None, grey, vec![said])
            }
            Key::Agent { on, place } => {
                let Some(seated) = self.seated(on, place) else {
                    return Line::from(Span::raw(" ".repeat(width)));
                };
                let (glyph, style) = seated.mark.glyph(frame);
                let name_style = if seated.mark == Mark::Waiting {
                    Style::new().fg(ACCENT).add_modifier(Modifier::BOLD)
                } else {
                    Style::new()
                };
                let age = seated
                    .since
                    .map_or_default(|since| sidebar::age(since, now));
                let mut right = Vec::new();
                if width >= row.shown().width() + seated.dir.width() + age.width() + 10 {
                    right.push(Span::styled(seated.dir.clone(), grey));
                    right.push(Span::raw("  "));
                }
                right.push(Span::styled(age, grey));
                (Some(Span::styled(glyph, style)), name_style, right)
            }
            Key::New { .. } => {
                let lead = Span::styled("+", Style::new().fg(moonlight::GREEN));
                (Some(lead), bold, vec![Span::styled("new worktree", grey)])
            }
            Key::Domain(domain) => {
                let fitting = self.palette.context.fitting_in(*domain);
                let summary = self.palette.context.domain_summary(*domain);
                let right = match domain.direct_leaf(&fitting) {
                    Some(leaf) => {
                        menu::spelled_leaf(*domain, leaf.action, self.palette.context.origin())
                    }
                    None => "▸".to_owned(),
                };
                return domain_line(row, &summary, &right, width);
            }
            Key::Action(action) => {
                let key = menu::spelled(*action, self.palette.context.origin());
                let style = Style::new().fg(ACCENT).add_modifier(Modifier::BOLD);
                (None, style, vec![Span::styled(key, grey)])
            }
            Key::Pasted { work, .. } => {
                let whence = vec![Span::styled(menu::whence(work), grey)];
                let style = Style::new().fg(ACCENT).add_modifier(Modifier::BOLD);
                (None, style, whence)
            }
            Key::QuickCommand(command) => {
                let tag = command.scope_tag.as_ref();
                let mut parts = vec![
                    command.source.as_str(),
                    tag.map_or(command.kind.as_str(), |tag| tag.as_str()),
                ];
                if let QuickCommandKind::Prompt(prompt) = &command.kind
                    && let Some(harness) = prompt.harness
                {
                    parts.push(agents::name(harness));
                }
                parts.push(command.mode.as_str());
                let badge = parts.join(" · ");
                let style = Style::new().fg(ACCENT).add_modifier(Modifier::BOLD);
                (None, style, vec![Span::styled(badge, grey)])
            }
        };
        let right_width: usize = right.iter().map(|span| span.content.width()).sum();
        let lead_width = lead.as_ref().map_or(0, |lead| lead.content.width() + 1);
        let between = if right_width == 0 && fill == Fill::Blank {
            0
        } else {
            fill.least()
        };
        let room = width.saturating_sub(lead_width + between + right_width + 1);
        let (name, named) = sidebar::lit(row.shown(), room, Keep::Start, &row.hits, name_style);
        let mut spans = Vec::new();
        if let Some(lead) = lead {
            spans.push(lead);
            spans.push(Span::raw(" "));
        }
        spans.extend(name);
        let gap = width.saturating_sub(lead_width + named + right_width + 1);
        match fill {
            Fill::Blank => spans.push(Span::raw(" ".repeat(gap))),
            Fill::Rule => {
                let accent = Style::new().fg(ACCENT);
                let rule = gap.saturating_sub(1 + HERE.width() + 1);
                spans.push(Span::raw(" "));
                spans.push(Span::styled("─".repeat(rule), accent));
                spans.push(Span::styled(HERE, accent));
                spans.push(Span::raw(" "));
            }
        }
        spans.extend(right);
        spans.push(Span::raw(" "));
        Line::from(spans)
    }

    fn tagged(&self) -> bool {
        self.listing.shelves.len() > 1
    }

    fn tag(&self, on: &Machine, away: Option<&'static str>) -> Vec<Span<'static>> {
        if !self.tagged() {
            return Vec::new();
        }
        let machine = self.machine_name(on);
        let tag = match away {
            Some(word) => Span::styled(format!("{machine} · {word}"), Style::new().fg(ERROR)),
            None => Span::styled(machine, Style::new().fg(moonlight::MUTE)),
        };
        vec![tag, Span::raw("  ")]
    }

    fn scoped_empty(&self, Scope { on, project, .. }: &Scope) -> String {
        let shelved = self
            .listing
            .shelves
            .iter()
            .filter(|shelved| shelved.on == *on);
        let mut housed = shelved.flat_map(|shelved| &shelved.projects);
        let Some(housed) = housed.find(|housed| housed.project.id() == *project) else {
            return "luned keeps that project no more".to_owned();
        };
        let name = housed.project.listed().name();
        match &housed.holds {
            Holds::Folder(_) | Holds::Scratch(_) | Holds::Visit(_) => {
                projects::folder_has_one_worktree(name)
            }
            Holds::Clone {
                unopened: Unopened::Unlisted(why),
                ..
            } => unlisted(name, why),
            Holds::Clone {
                unopened: Unopened::Listed(_),
                ..
            } => "every worktree is open".to_owned(),
        }
    }

    fn empty(&self, active: ActiveList<'_>) -> String {
        if matches!(active, ActiveList::History { .. }) {
            match self.history_lookup {
                HistoryLookup::Debouncing { .. } | HistoryLookup::Asking { .. } => {
                    return "searching sessions…".to_owned();
                }
                HistoryLookup::Failed(_) => return "no sessions read".to_owned(),
                HistoryLookup::Idle | HistoryLookup::Listed(_) => {}
            }
        }
        if matches!(active, ActiveList::Files(_)) {
            match self.files_lookup {
                FilesLookup::Asking { .. } => return "listing worktree files…".to_owned(),
                FilesLookup::Failed { .. } => return "could not list files".to_owned(),
                FilesLookup::Idle | FilesLookup::Listed { .. } => {}
            }
        }
        if matches!(active, ActiveList::Devices(_)) {
            match self.devices_lookup {
                DevicesLookup::Asking { .. } => return "loading paired devices…".to_owned(),
                DevicesLookup::Failed(_) => return "could not list paired devices".to_owned(),
                DevicesLookup::Idle | DevicesLookup::Listed(_) => {}
            }
        }
        let term = active.term();
        if !term.is_empty() {
            return format!("no match for \"{term}\"");
        }
        match active {
            ActiveList::PickWorktreeProject { .. }
            | ActiveList::PickIssueProject { .. }
            | ActiveList::Projects(_) => {
                let lookups = self
                    .machines()
                    .into_iter()
                    .filter_map(|on| self.lookups.get(&on));
                let lookups: Vec<&Lookup> = lookups.collect();
                if lookups
                    .iter()
                    .any(|lookup| matches!(lookup, Lookup::Asking(_)))
                {
                    "looking for repositories…".to_owned()
                } else {
                    NO_PROJECTS.to_owned()
                }
            }
            ActiveList::Commands { .. } => "no action fits here".to_owned(),
            ActiveList::Worktrees {
                scope: Some(scope), ..
            } => self.scoped_empty(scope),
            ActiveList::Worktrees { scope: None, .. } if self.listing.away.is_some() => {
                "no worktrees".to_owned()
            }
            ActiveList::Worktrees { scope: None, .. } => "luned keeps no worktree yet".to_owned(),
            ActiveList::Agents(_) if self.listing.away.is_some() => "no agents".to_owned(),
            ActiveList::Agents(_) if self.yours().is_some() => "no other agents".to_owned(),
            ActiveList::Agents(_) => "no agents running".to_owned(),
            ActiveList::History { scope, harness, .. } => {
                let scope = scope.label().to_lowercase();
                match harness {
                    Some(harness) => {
                        format!("no {} sessions in {scope} scope", agents::name(harness))
                    }
                    None => format!("no sessions in {scope} scope"),
                }
            }
            ActiveList::Machines(_) => "no machines".to_owned(),
            ActiveList::Files(_) => {
                if matches!(
                    self.mode,
                    Mode::Browse {
                        browse: Browse::Files(None),
                        ..
                    }
                ) {
                    "no active worktree".to_owned()
                } else {
                    "no files in worktree".to_owned()
                }
            }
            ActiveList::Devices(_) => "no paired devices".to_owned(),
        }
    }

    fn draw_preview(&self, buffer: &mut Buffer, area: Rect, wall: SystemTime) -> Cadence {
        let mut cadence = Cadence::default();
        let inner = usize::from(area.width.saturating_sub(2));
        let grey = Style::new().fg(moonlight::MUTE);
        let said = |caption: Vec<Span<'static>>, said: &str| {
            let mut lines = vec![Line::from(caption), Line::default()];
            lines.extend(menu::wrap(said, inner, grey));
            lines
        };
        let rows = match &self.mode {
            Mode::Browse {
                browse: Browse::Projects,
                ..
            } => {
                let Some(row) = self.projects.selected() else {
                    let lines = vec![Line::styled(" nothing highlighted", grey)];
                    framed(buffer, area, "Preview", "", lines);
                    return cadence;
                };
                match &row.key {
                    ProjectKey::Housed { on, dir, .. } => {
                        self.draw_contents(buffer, area, row.shown(), on, dir);
                    }
                    ProjectKey::Repository { on, repository, .. } => {
                        self.draw_contents(buffer, area, row.shown(), on, repository.path());
                    }
                    ProjectKey::Folder { on, folder } => {
                        let mut caption = vec![Span::raw(" ")];
                        caption.extend(machined(on, inner));
                        caption.push(Span::styled("open here", grey));
                        let words = format!(
                            "Enter opens a quick visit in {folder} without keeping it as a \
                             project. In a folder of a project already, it goes to that project",
                        );
                        framed(buffer, area, row.shown(), "", said(caption, &words));
                    }
                    ProjectKey::GitHub { on, repository } => {
                        let mut caption = vec![Span::raw(" ")];
                        caption.extend(machined(on, inner));
                        caption.push(Span::styled(repository.clone_into(), grey));
                        let mut lines = vec![Line::from(caption), Line::default()];
                        if !repository.description().is_empty() {
                            lines.extend(menu::wrap(
                                repository.description(),
                                inner,
                                Style::new().fg(moonlight::TEXT),
                            ));
                            lines.push(Line::default());
                        }
                        let words = format!(
                            "Enter clones {} into {} and opens its default branch, with the \
                             agent you picked last running in it",
                            repository.name_with_owner(),
                            repository.target(),
                        );
                        lines.extend(menu::wrap(&words, inner, grey));
                        framed(buffer, area, row.shown(), "", lines);
                    }
                    ProjectKey::New { on, folder } => {
                        let mut caption = vec![Span::raw(" ")];
                        caption.extend(machined(on, inner));
                        caption.push(Span::styled(format!("make {}", folder.target()), grey));
                        let words = format!(
                            "Enter makes an empty repository at {} with wt new, with one empty \
                             commit on its default branch, and opens that branch as the \
                             project {folder}, with the agent you picked last running in it",
                            folder.target(),
                        );
                        framed(buffer, area, row.shown(), "", said(caption, &words));
                    }
                }
                return cadence;
            }
            Mode::Commands { .. } => &self.actions,
            Mode::Browse {
                browse: Browse::Worktrees { .. },
                ..
            } => &self.worktrees,
            Mode::Browse {
                browse: Browse::Agents,
                ..
            } => &self.agents,
            Mode::Browse {
                browse: Browse::History { .. },
                ..
            } => {
                self.draw_history_preview(buffer, area, wall);
                return cadence;
            }
            Mode::Browse {
                browse: Browse::Machines,
                ..
            } => {
                self.draw_machine_preview(buffer, area);
                return cadence;
            }
            Mode::Browse {
                browse: Browse::Files(_),
                ..
            } => {
                self.draw_file_preview(buffer, area);
                return cadence;
            }
            Mode::Browse {
                browse: Browse::Devices,
                ..
            } => {
                self.draw_device_preview(buffer, area);
                return cadence;
            }
        };
        let Some(row) = rows.selected() else {
            let mut lines = vec![Line::styled(" nothing highlighted", grey)];
            let makes = |(_, housed): (_, &Housed)| housed.refuses_new_worktree().is_none();
            let offers = matches!(
                self.mode,
                Mode::Browse {
                    browse: Browse::Worktrees { scope: None },
                    ..
                }
            );
            if offers && self.here_project().is_some_and(makes) {
                lines.push(Line::default());
                lines.push(Line::styled(" type a branch to make its worktree", grey));
            }
            framed(buffer, area, "Preview", "", lines);
            return cadence;
        };
        let (title, right, caption, looked) = match &row.key {
            Key::Unopened {
                on, folder: path, ..
            } => {
                self.draw_contents(buffer, area, row.shown(), on, path);
                return cadence;
            }
            Key::New {
                project, branch, ..
            } => {
                let project = project.listed().name();
                let words = format!(
                    "no worktree matches: Enter makes the worktree of branch {branch} in \
                     {project}, as w n does, and goes to it. A branch git has is checked out, \
                     and any other is made from the default branch",
                );
                let lines = said(vec![Span::styled(" new", grey)], &words);
                framed(buffer, area, row.shown(), "", lines);
                return cadence;
            }
            Key::Project { on, project, lone } => {
                let mut caption = vec![Span::raw(" ")];
                caption.extend(machined(on, inner));
                caption.push(Span::styled(lone.tag(), grey));
                let name = project.listed().name();
                let words = match lone {
                    Lone::Clone => format!(
                        "{name} is a clone with no worktree: Enter asks for a branch and makes \
                         its worktree, as w n does",
                    ),
                    Lone::NoneOpen => format!(
                        "{name} has no worktree open: Enter lists its worktrees not open, as w o \
                         does",
                    ),
                    Lone::Unlisted(why) => unlisted(name, why),
                };
                framed(buffer, area, row.shown(), "", said(caption, &words));
                return cadence;
            }
            Key::Machine { on } => {
                let words = match self.out_of_reach(on) {
                    Some(why) => format!("{why}, and heard of no project there before"),
                    None => format!("luned on {} keeps no project", self.machine_name(on)),
                };
                framed(buffer, area, row.shown(), "", said(Vec::new(), &words));
                return cadence;
            }
            Key::Worktree { on, place } => {
                let worktree = self.row_worktree(on, place);
                let title = row.shown().to_owned();
                let count = worktree.terminals.len();
                let right = if count == 1 {
                    "1 terminal".to_owned()
                } else {
                    format!("{count} terminals")
                };
                let mut caption = vec![Span::raw(" ")];
                caption.extend(machined(on, inner));
                let room = inner.saturating_sub(1 + caption.iter().map(Span::width).sum::<usize>());
                caption.push(Span::styled(
                    sidebar::tail(worktree.folder.as_str(), room),
                    grey,
                ));
                let Some(focus) = self.focus(on, worktree) else {
                    let lines = said(caption, "it holds no terminal to look at");
                    framed(buffer, area, &title, &right, lines);
                    return cadence;
                };
                let looked = (on.clone(), place.project.id(), Some(focus));
                (title, right, Line::from(caption), looked)
            }
            Key::Domain(_) | Key::Action(_) | Key::Pasted { .. } | Key::QuickCommand(_) => {
                unreachable!("commands are listed in the Commands list, which previews none")
            }
            Key::Agent { on, place } => {
                let mut caption = vec![Span::raw(" ")];
                caption.extend(machined(on, inner));
                if let Some(seated) = self.seated(on, place) {
                    let status = if seated.mark == Mark::Waiting {
                        Style::new().fg(ACCENT).add_modifier(Modifier::BOLD)
                    } else {
                        Style::new().fg(moonlight::TEXT)
                    };
                    if inner > 0
                        && let Some(since) = seated.since
                    {
                        cadence.age(since, wall);
                    }
                    let age = seated.since.map(|since| sidebar::age(since, wall));
                    caption.extend([
                        Span::styled(seated.status.clone(), status),
                        Span::styled(" · ", grey),
                        Span::styled(age.unwrap_or_default(), grey),
                        Span::styled(" · ", grey),
                        Span::styled(seated.dir.clone(), grey),
                    ]);
                }
                let looked = (on.clone(), place.listed().project(), Some(place.terminal()));
                (
                    row.shown().to_owned(),
                    String::new(),
                    Line::from(caption),
                    looked,
                )
            }
        };
        let peek = self.peeks.get(&looked);
        let mut lines = vec![caption, Line::default()];
        match peek {
            None | Some(Peek::Reading) => lines.push(Line::styled(" reading…", grey)),
            Some(Peek::Failed(why)) => {
                lines.extend(menu::wrap(why, inner, Style::new().fg(ERROR)));
            }
            Some(Peek::Blank) => lines.push(Line::styled(" nothing on this screen", grey)),
            Some(Peek::Ready { .. }) => {}
        }
        framed(buffer, area, &title, &right, lines);
        if let Some(Peek::Ready { shot }) = peek {
            shot.show_bottom(buffer, under_caption(area));
        }
        cadence
    }

    fn draw_history_preview(&self, buffer: &mut Buffer, area: Rect, wall: SystemTime) {
        let inner = usize::from(area.width.saturating_sub(2));
        let grey = Style::new().fg(moonlight::MUTE);
        let text = Style::new().fg(moonlight::TEXT);
        let heading = Style::new().fg(ACCENT).add_modifier(Modifier::BOLD);
        let Some(row) = self.history.selected() else {
            let msg = match self.history_lookup {
                HistoryLookup::Debouncing { .. } | HistoryLookup::Asking { .. } => {
                    " searching sessions…"
                }
                HistoryLookup::Idle | HistoryLookup::Listed(_) | HistoryLookup::Failed(_) => {
                    " nothing highlighted"
                }
            };
            framed(buffer, area, "Preview", "", vec![Line::styled(msg, grey)]);
            return;
        };
        let HistoryKey { on, session } = &row.key;
        let live = session.live || self.live_session(&row.key).is_some();
        let harness = session.harness.program();
        let status = if live { "live" } else { "exited" };
        let right = format!("{harness} · {status}");
        let age = sidebar::age(session.last_activity, wall);
        let mut caption = vec![Span::raw(" ")];
        caption.extend(machined(on, inner));
        if let Some(place) = &session.place {
            caption.push(Span::styled(place.worktree_name.clone(), text));
            caption.push(Span::styled(" · ", grey));
        }
        caption.push(Span::styled(age, grey));
        let mut lines = vec![Line::from(caption)];
        if let Some(cwd) = &session.cwd {
            lines.push(Line::styled(
                format!(" {}", sidebar::tail(cwd.as_str(), inner.saturating_sub(1))),
                grey,
            ));
        }
        let action = match self.resumes(&row.key) {
            Resumes::Focus(_) => "Enter focuses the running agent view".to_owned(),
            Resumes::In { .. } => {
                let argv = Argv::resume(session.harness, session.session_id.as_str());
                format!("Enter resumes: {}", projects::quoted(argv.words()))
            }
            Resumes::Refused(why) => why.to_owned(),
        };
        lines.extend(menu::wrap(&action, inner, grey));
        if let Some(matched) = &session.matched {
            let heading_said = format!(" Match ({})", matched.hits());
            lines.push(Line::styled(heading_said, heading));
            lines.extend(menu::wrap(&matched.snippet, inner, text));
        }
        if session.first_prompt.is_some() || session.latest_reply.is_some() {
            lines.push(Line::default());
        }
        if let Some(prompt) = &session.first_prompt {
            lines.push(Line::styled(" First prompt", heading));
            lines.extend(menu::wrap(prompt, inner, text));
            if session.latest_reply.is_some() {
                lines.push(Line::default());
            }
        }
        if let Some(reply) = &session.latest_reply {
            lines.push(Line::styled(" Latest reply", heading));
            lines.extend(menu::wrap(reply, inner, text));
        }
        let room = usize::from(area.height.saturating_sub(2));
        let scroll_max = lines.len().saturating_sub(room);
        let scroll = self.history_preview_scroll.get().min(scroll_max);
        self.history_preview_scroll.set(scroll);
        framed(buffer, area, row.shown(), &right, lines.split_off(scroll));
    }

    fn draw_file_preview(&self, buffer: &mut Buffer, area: Rect) {
        let inner = usize::from(area.width.saturating_sub(2));
        let grey = Style::new().fg(moonlight::MUTE);
        let Some(row) = self.files.selected() else {
            let msg = if matches!(self.files_lookup, FilesLookup::Asking { .. }) {
                " listing worktree files…"
            } else {
                " nothing highlighted"
            };
            framed(buffer, area, "Preview", "", vec![Line::styled(msg, grey)]);
            return;
        };
        let key = (row.key.on.clone(), row.key.worktree, row.key.path.clone());
        let mut caption = vec![Span::raw(" ")];
        caption.extend(machined(&row.key.on, inner));
        let room = inner.saturating_sub(1 + caption.iter().map(Span::width).sum::<usize>());
        caption.push(Span::styled(
            sidebar::tail(row.key.path.as_str(), room),
            grey,
        ));
        let mut lines = vec![Line::from(caption), Line::default()];
        let status = match row.key.status {
            Some(FileState::Untracked) => Some("untracked"),
            Some(FileState::Staged) => Some("staged"),
            Some(FileState::Unstaged) => Some("modified"),
            Some(FileState::PartlyStaged) => Some("staged + modified"),
            None => None,
        };
        let preview = self.file_previews.get(&key);
        let right = match preview {
            Some(FilePreview::Binary { total_bytes } | FilePreview::Text { total_bytes, .. }) => {
                match status {
                    Some(label) => format!("{label} · {total_bytes} B"),
                    None => format!("{total_bytes} B"),
                }
            }
            None | Some(FilePreview::Reading | FilePreview::Failed(_)) => {
                status.unwrap_or_default().to_owned()
            }
        };
        match preview {
            None | Some(FilePreview::Reading) => {
                lines.push(Line::styled(" reading…", grey));
            }
            Some(FilePreview::Failed(why)) => {
                lines.extend(menu::wrap(why, inner, Style::new().fg(ERROR)));
            }
            Some(FilePreview::Binary { total_bytes }) => {
                lines.push(Line::styled(
                    format!(" binary file ({total_bytes} bytes)"),
                    grey,
                ));
            }
            Some(FilePreview::Text {
                lines: preview_lines,
                truncated,
                ..
            }) => {
                let avail_body = usize::from(area.height.saturating_sub(4));
                if preview_lines.is_empty() && !*truncated {
                    lines.push(Line::styled(" empty file", grey));
                } else {
                    let max_body = avail_body.saturating_sub(usize::from(*truncated));
                    for line in preview_lines.iter().take(max_body) {
                        lines.push(line.clone());
                    }
                    if *truncated && avail_body > 0 {
                        lines.push(Line::styled(" … (preview truncated)", grey));
                    }
                }
            }
        }
        framed(buffer, area, row.shown(), &right, lines);
    }

    fn draw_contents(&self, buffer: &mut Buffer, area: Rect, name: &str, on: &Machine, path: &Dir) {
        let inner = usize::from(area.width.saturating_sub(2));
        let grey = Style::new().fg(moonlight::MUTE);
        let mut caption = vec![Span::raw(" ")];
        caption.extend(machined(on, inner));
        let room = inner.saturating_sub(1 + caption.iter().map(Span::width).sum::<usize>());
        caption.push(Span::styled(sidebar::tail(path.as_str(), room), grey));
        let mut lines = vec![Line::from(caption), Line::default()];
        let contents = self.contents.get(&(on.clone(), path.clone()));
        let mut right = String::new();
        match contents {
            None | Some(Contents::Reading) => lines.push(Line::styled(" reading…", grey)),
            Some(Contents::Failed(why)) => {
                lines.extend(menu::wrap(why, inner, Style::new().fg(ERROR)));
            }
            Some(Contents::Ready { total, .. }) => {
                right = if *total == 1 {
                    "1 item".to_owned()
                } else {
                    format!("{total} items")
                };
            }
            Some(Contents::Empty) => lines.push(Line::styled(" empty", grey)),
        }
        framed(buffer, area, name, &right, lines);
        if let Some(Contents::Ready { shot, .. }) = contents {
            shot.show_top(buffer, under_caption(area));
        }
    }

    fn prompt(&self, active: ActiveList<'_>, width: usize) -> (Line<'static>, u16) {
        let action = match active {
            ActiveList::PickWorktreeProject { rows, query } => {
                let action = match rows.selected() {
                    Some(row) => match &row.key {
                        WorktreeProjectKey::Existing(IssueProjectKey::Housed {
                            on, goes, ..
                        }) => match self.row_housed(on, goes.project()).refuses_new_worktree() {
                            Some(why) => PromptRight::Error(Cow::Owned(why)),
                            None => PromptRight::Enter(Cow::Owned(there("Branch", on))),
                        },
                        WorktreeProjectKey::Existing(
                            IssueProjectKey::Repository { on, .. }
                            | IssueProjectKey::Absolute { on, .. },
                        )
                        | WorktreeProjectKey::Home { on, .. } => {
                            PromptRight::Enter(Cow::Owned(there("Branch", on)))
                        }
                    },
                    None => PromptRight::None,
                };
                return typed(query.row(width), action, width);
            }
            ActiveList::PickIssueProject { rows, query } => {
                let action = match rows.selected() {
                    Some(row) => {
                        let on = match &row.key {
                            IssueProjectKey::Housed { on, .. }
                            | IssueProjectKey::Repository { on, .. }
                            | IssueProjectKey::Absolute { on, .. } => on,
                        };
                        PromptRight::Enter(Cow::Owned(there("File issue", on)))
                    }
                    None => PromptRight::None,
                };
                return typed(query.row(width), action, width);
            }
            ActiveList::Projects(term) => {
                let action = match self.projects.selected() {
                    Some(row) => match &row.key {
                        ProjectKey::Housed {
                            on,
                            goes: Goes::Last(place),
                            ..
                        } if self.is_shown(on, place) => {
                            PromptRight::Enter(Cow::Borrowed("you are in it"))
                        }
                        ProjectKey::Housed { on, .. } => {
                            PromptRight::Enter(Cow::Owned(there("Go", on)))
                        }
                        ProjectKey::Repository { on, name, .. } => {
                            PromptRight::Enter(Cow::Owned(there(&format!("Make \"{name}\""), on)))
                        }
                        ProjectKey::Folder { on, .. } => {
                            PromptRight::Enter(Cow::Owned(there("Open here", on)))
                        }
                        ProjectKey::GitHub { on, repository } => PromptRight::Enter(Cow::Owned(
                            there(&format!("Clone into {}", repository.target()), on),
                        )),
                        ProjectKey::New { on, folder } => PromptRight::Enter(Cow::Owned(there(
                            &format!("Make {}", folder.target()),
                            on,
                        ))),
                    },
                    None => PromptRight::None,
                };
                return typed(sidebar::query(term, width), action, width);
            }
            ActiveList::Commands { .. } => self.key_prompt(&self.actions),
            ActiveList::Worktrees { .. } => self.key_prompt(&self.worktrees),
            ActiveList::Agents(_) => self.key_prompt(&self.agents),
            ActiveList::History { .. } => match (&self.history_lookup, self.history.selected()) {
                (HistoryLookup::Failed(_), _) => PromptRight::Enter(Cow::Borrowed("Retry")),
                (HistoryLookup::Asking { .. }, _) | (_, None) => PromptRight::None,
                (_, Some(row)) => match self.resumes(&row.key) {
                    Resumes::Focus(_) => {
                        PromptRight::Enter(Cow::Owned(there("Focus live agent", &row.key.on)))
                    }
                    Resumes::In { .. } => {
                        PromptRight::Enter(Cow::Owned(there("Resume", &row.key.on)))
                    }
                    Resumes::Refused(_) => PromptRight::None,
                },
            },
            ActiveList::Machines(_) => match self.machines.selected().map(|row| &row.key) {
                Some(MachineKey::Machine { .. }) => PromptRight::Enter(Cow::Borrowed("Focus")),
                Some(MachineKey::Add) => PromptRight::Enter(Cow::Borrowed("Add")),
                None => PromptRight::None,
            },
            ActiveList::Files(_) => match (&self.files_lookup, self.files.selected()) {
                (FilesLookup::Failed { .. }, _) => PromptRight::Enter(Cow::Borrowed("Retry")),
                (FilesLookup::Listed { .. }, Some(row)) => {
                    PromptRight::Enter(Cow::Owned(there("Open", &row.key.on)))
                }
                (
                    FilesLookup::Idle | FilesLookup::Asking { .. } | FilesLookup::Listed { .. },
                    _,
                ) => PromptRight::None,
            },
            ActiveList::Devices(_) => match (&self.devices_lookup, self.devices.selected()) {
                (DevicesLookup::Failed(_), _) => PromptRight::Enter(Cow::Borrowed("Retry")),
                (DevicesLookup::Listed(_), Some(row))
                    if !self.revoking_devices.contains(&row.key.id) =>
                {
                    PromptRight::Enter(Cow::Borrowed("Revoke"))
                }
                (
                    DevicesLookup::Idle | DevicesLookup::Asking { .. } | DevicesLookup::Listed(_),
                    _,
                ) => PromptRight::None,
            },
        };
        typed(sidebar::query(self.term.as_str(), width), action, width)
    }

    fn key_prompt(&self, rows: &Rows) -> PromptRight<'_> {
        match rows.selected() {
            Some(row) => match &row.key {
                Key::Worktree { on, place } if self.is_shown(on, place) => {
                    PromptRight::Enter(Cow::Borrowed("you are in it"))
                }
                Key::Worktree { on, .. } => PromptRight::Enter(Cow::Owned(there("Go", on))),
                Key::Project {
                    on,
                    lone: Lone::Clone,
                    ..
                } => PromptRight::Enter(Cow::Owned(there("New worktree", on))),
                Key::Project {
                    on,
                    lone: Lone::NoneOpen,
                    ..
                } => PromptRight::Enter(Cow::Owned(there("Open a worktree", on))),
                Key::Project {
                    project,
                    lone: Lone::Unlisted(why),
                    ..
                } => PromptRight::Error(Cow::Owned(unlisted(project.listed().name(), why))),
                Key::Unopened { on, .. } => PromptRight::Enter(Cow::Owned(there("Open", on))),
                Key::Machine { on } => PromptRight::Error(Cow::Owned(
                    self.out_of_reach(on)
                        .unwrap_or_else(|| format!("{} keeps no project", self.machine_name(on))),
                )),
                Key::Agent { on, .. } => PromptRight::Enter(Cow::Owned(there("Go to agent", on))),
                Key::New {
                    project, branch, ..
                } => {
                    let project = project.listed().name();
                    PromptRight::Enter(Cow::Owned(format!(
                        "New worktree \"{branch}\" in {project}"
                    )))
                }
                Key::Domain(domain) => {
                    let fitting = self.palette.context.fitting_in(*domain);
                    if domain.direct_leaf(&fitting).is_some() {
                        PromptRight::Enter(Cow::Borrowed("Run"))
                    } else {
                        PromptRight::Enter(Cow::Borrowed("Open"))
                    }
                }
                Key::Action(_) | Key::Pasted { .. } => PromptRight::Enter(Cow::Borrowed("Run")),
                Key::QuickCommand(_) => {
                    PromptRight::Enter(Cow::Borrowed(self.palette_enter_label()))
                }
            },
            None if matches!(
                self.mode,
                Mode::Browse {
                    browse: Browse::Worktrees { scope: None },
                    ..
                }
            ) && !self.term.is_empty() =>
            {
                match self.new_key() {
                    Some(Err(why)) => PromptRight::Error(Cow::Owned(why)),
                    Some(Ok(_)) | None => PromptRight::None,
                }
            }
            None => PromptRight::None,
        }
    }

    fn draw_help(
        &self,
        buffer: &mut Buffer,
        help: Option<Rect>,
        shortcuts: SingleKeyShortcuts,
    ) -> Spots<Pick> {
        let Some(help) = help else {
            return Spots::default();
        };
        let tiered = self
            .keys(shortcuts)
            .into_iter()
            .map(|(hint, label)| (hint, label, HintDropOrder::of(hint)))
            .collect();
        let hints = menu::fit_hints(usize::from(help.width), tiered);
        let (keys, spots) = menu::keyed(usize::from(help.width), &hints);
        let keys = moonlight::line_on(keys, moonlight::LIFTED);
        buffer.set_line(help.x, help.y, &keys, help.width);
        spots.map(Pick::Key).placed(help)
    }

    fn palette_enter_label(&self) -> &'static str {
        if self.active_domain().is_some() {
            return "Run";
        }
        match self.actions.selected().map(|row| &row.key) {
            Some(Key::Domain(domain)) => {
                let fitting = self.palette.context.fitting_in(*domain);
                if domain.direct_leaf(&fitting).is_some() {
                    "Run"
                } else {
                    "Open"
                }
            }
            Some(Key::Action(_) | Key::Pasted { .. }) => "Run",
            Some(Key::QuickCommand(command)) => match command.mode {
                QuickCommandMode::Insert => "Insert",
                QuickCommandMode::Open(_) => "Run",
            },
            _ => "Open",
        }
    }

    fn keys(&self, shortcuts: SingleKeyShortcuts) -> Vec<(Hint, &'static str)> {
        let confirm_hint = menu::pane_hint('y', shortcuts).unwrap_or(Hint::Ctrl('y'));
        match &self.mode {
            Mode::Commands { domain, stage } => match stage {
                CommandStage::Asking { .. }
                | CommandStage::TrustQuickCommand { .. }
                | CommandStage::Swept(Swept::Confirmable(_)) => {
                    vec![(confirm_hint, "Yes"), (Hint::Esc, "Back")]
                }
                CommandStage::Planning { .. }
                | CommandStage::Waiting { .. }
                | CommandStage::Swept(Swept::Empty(_)) => {
                    vec![(Hint::Esc, "Back")]
                }
                CommandStage::PickProject { back, .. } => vec![
                    (Hint::Moves, "Move"),
                    (Hint::Enter, "Next"),
                    (
                        Hint::Esc,
                        match back {
                            ChainBack::Search => "Back",
                            ChainBack::Close => "Close",
                        },
                    ),
                ],
                CommandStage::Prompt { prompt, .. } => {
                    let mut hints = vec![(Hint::Enter, prompt.enter())];
                    if prompt.launches_agent() {
                        hints.push((Hint::Tab, agents::name(self.palette.agent.harness())));
                    }
                    hints.push((Hint::Esc, "Back"));
                    hints
                }
                CommandStage::Skills { .. } => vec![
                    (Hint::Moves, "Move"),
                    (Hint::Enter, SkillsChain::enter()),
                    (Hint::Tab, agents::name(self.palette.agent.harness())),
                    (Hint::Esc, "Back"),
                ],
                CommandStage::FlowSkills(skills) => vec![
                    (Hint::Space, "Toggle"),
                    (Hint::Enter, skills.enter_label()),
                    (Hint::Ctrl('d'), "Defaults"),
                    (Hint::Ctrl('x'), "Clear"),
                    (Hint::Tab, agents::name(self.palette.agent.harness())),
                    (Hint::Esc, "Back"),
                ],
                CommandStage::Search { .. } => {
                    let mut hints = vec![(Hint::Moves, "Move")];
                    if self.actions.selected().is_some() {
                        hints.push((Hint::Enter, self.palette_enter_label()));
                    }
                    if let Some(command) = self.selected_quick_command() {
                        hints.push((Hint::Ctrl('t'), "Tab"));
                        hints.push((Hint::Ctrl('r'), "Split R"));
                        hints.push((Hint::Ctrl('d'), "Split D"));
                        hints.push((Hint::Ctrl('e'), "Insert"));
                        hints.push((Hint::Ctrl('y'), "Copy"));
                        if let Some(harness) = self.prompt_quick_command_harness(&command) {
                            hints.push((Hint::Tab, agents::name(harness)));
                        }
                    } else if let Some(harness) = self.palette_agent_harness() {
                        hints.push((Hint::Tab, agents::name(harness)));
                    }
                    hints.push((Hint::Esc, if domain.is_some() { "Back" } else { "Close" }));
                    hints
                }
            },
            Mode::Browse { browse, stage } => match stage {
                BrowseStage::Asking { .. } => {
                    vec![(confirm_hint, "Yes"), (Hint::Esc, "Cancel")]
                }
                BrowseStage::Planning { .. } => vec![(Hint::Esc, "Give up")],
                BrowseStage::Prompt { prompt, .. } => {
                    let mut hints = vec![(Hint::Enter, prompt.enter())];
                    if prompt.launches_agent() {
                        hints.push((Hint::Tab, agents::name(self.palette.agent.harness())));
                    }
                    hints.push((Hint::Esc, "Back"));
                    hints
                }
                BrowseStage::Search { .. } => match browse {
                    Browse::Worktrees { .. } => {
                        let mut hints = vec![(Hint::Moves, "Move")];
                        if self.worktrees.selected().is_some() {
                            hints.push((Hint::Enter, "Go"));
                        }
                        hints.push((Hint::Tab, BrowseKind::Worktrees.next().title()));
                        if self.rename_row().is_some() {
                            hints.push((Hint::Ctrl('r'), "Rename"));
                        }
                        if matches!(
                            self.worktrees.selected().map(|row| &row.key),
                            Some(Key::Worktree { .. })
                        ) {
                            hints.push((Hint::Delete, "End"));
                        }
                        hints.push((Hint::Esc, "Close"));
                        hints
                    }
                    Browse::Agents => {
                        let mut hints = vec![(Hint::Moves, "Move")];
                        if self.agents.selected().is_some() {
                            hints.push((Hint::Enter, "Go"));
                        }
                        hints.push((Hint::Tab, BrowseKind::Agents.next().title()));
                        if matches!(
                            self.agents.selected().map(|row| &row.key),
                            Some(Key::Agent { .. })
                        ) {
                            hints.push((Hint::Delete, "End"));
                        }
                        hints.push((Hint::Esc, "Close"));
                        hints
                    }
                    Browse::Projects => {
                        let mut hints = vec![(Hint::Moves, "Move")];
                        if self.projects.selected().is_some() {
                            hints.push((Hint::Enter, "Open"));
                        }
                        hints.push((Hint::Tab, BrowseKind::Projects.next().title()));
                        if self.selected_open_project().is_some() {
                            hints.push((Hint::Ctrl('r'), "Rename"));
                            hints.push((Hint::Ctrl('f'), "Filter"));
                        }
                        hints.push((Hint::Esc, "Close"));
                        hints
                    }
                    Browse::History { on, scope, harness } => {
                        let mut hints = vec![(Hint::Moves, "Move")];
                        if self.history_failed() {
                            hints.push((Hint::Enter, "Retry"));
                        } else if !matches!(self.history_lookup, HistoryLookup::Asking { .. })
                            && self.history.selected().is_some()
                        {
                            hints.push((Hint::Enter, "Resume"));
                        }
                        if self.listing.session_scopes_on(on).len() > 1 {
                            hints.push((Hint::Ctrl('s'), scope.label()));
                        }
                        hints.push((Hint::Ctrl('a'), harness.map_or("All agents", agents::name)));
                        if self.listing.machine_after(on).is_some() {
                            hints.push((Hint::Ctrl('o'), "Machine"));
                        }
                        hints.push((Hint::Tab, BrowseKind::History.next().title()));
                        hints.push((Hint::Esc, "Close"));
                        hints
                    }
                    Browse::Machines => {
                        let selected = self.machines.selected().map(|row| &row.key);
                        let mut hints = vec![(Hint::Moves, "Move")];
                        if let Some(selected) = selected {
                            let enter = match selected {
                                MachineKey::Add => "Add",
                                MachineKey::Machine { .. } => "Focus",
                            };
                            hints.push((Hint::Enter, enter));
                        }
                        hints.push((Hint::Tab, BrowseKind::Machines.next().title()));
                        if matches!(
                            selected,
                            Some(MachineKey::Machine { reach, .. }) if reach.can_reconnect()
                        ) {
                            hints.push((Hint::Ctrl('r'), "Reconnect"));
                        }
                        if matches!(
                            selected,
                            Some(MachineKey::Machine {
                                on: Machine::Remote(_),
                                ..
                            })
                        ) {
                            hints.push((Hint::Delete, "Forget"));
                        }
                        hints.push((Hint::Esc, "Close"));
                        hints
                    }
                    Browse::Files(_) => {
                        let mut hints = vec![(Hint::Moves, "Move")];
                        if self.files_failed() {
                            hints.push((Hint::Enter, "Retry"));
                        } else if matches!(self.files_lookup, FilesLookup::Listed { .. })
                            && self.files.selected().is_some()
                        {
                            hints.push((Hint::Enter, "Open"));
                        }
                        hints.push((Hint::Esc, "Close"));
                        hints
                    }
                    Browse::Devices => {
                        let mut hints = vec![(Hint::Moves, "Move")];
                        if self.devices_failed() {
                            hints.push((Hint::Enter, "Retry"));
                        } else {
                            if let Some(row) = self.devices.selected()
                                && !self.revoking_devices.contains(&row.key.id)
                            {
                                hints.push((Hint::Enter, "Revoke"));
                            }
                            hints.push((Hint::Ctrl('r'), "Refresh"));
                        }
                        hints.push((Hint::Esc, "Close"));
                        hints
                    }
                },
            },
        }
    }

    fn draw_device_preview(&self, buffer: &mut Buffer, area: Rect) {
        let grey = Style::new().fg(moonlight::MUTE);
        let text = Style::new().fg(moonlight::TEXT);
        let accent = Style::new().fg(ACCENT).add_modifier(Modifier::BOLD);
        let inner = usize::from(area.width.saturating_sub(BORDER_LINES)).max(1);
        let Some(row) = self.devices.selected() else {
            let msg = match &self.devices_lookup {
                DevicesLookup::Asking { .. } => " loading paired devices…",
                DevicesLookup::Failed(_) => " could not load paired devices",
                DevicesLookup::Idle | DevicesLookup::Listed(_) => " no device highlighted",
            };
            framed(buffer, area, "Device", "", vec![Line::styled(msg, grey)]);
            return;
        };
        let mut lines = vec![Line::from(vec![
            Span::styled(" StableID: ", grey),
            Span::styled(row.key.id.as_str().to_owned(), accent),
        ])];
        if !row.key.label.is_empty() {
            lines.push(Line::from(vec![
                Span::styled(" Label:    ", grey),
                Span::styled(row.key.label.clone(), text),
            ]));
        }
        lines.push(Line::default());
        let note = if self.revoking_devices.contains(&row.key.id) {
            "Revoking this device…"
        } else {
            "Press Enter to revoke this device and drop its tailnet connection."
        };
        lines.extend(menu::wrap(note, inner, grey));
        framed(buffer, area, "Device", "", lines);
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
enum Tier {
    Exact,
    Leads,
    Word,
    Fuzzy,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
enum DomainHit {
    Name(Tier),
    Sub(Tier),
}

fn next_harness_filter(current: Option<agents::Harness>) -> Option<agents::Harness> {
    match current {
        None => agents::Harness::ALL.first().copied(),
        Some(harness) => agents::Harness::ALL
            .iter()
            .position(|candidate| *candidate == harness)
            .and_then(|at| agents::Harness::ALL.get(at + 1).copied()),
    }
}

fn titled_name(name: &str) -> String {
    let mut chars = name.chars();
    chars
        .next()
        .map_or_default(|first| first.to_uppercase().chain(chars).collect())
}

fn titled(action: Action, context: &menu::Context) -> String {
    titled_name(context.action_label(action))
}

fn tier(finder: &Finder, text: &str, own: Option<&str>) -> Option<(Tier, Fit, Vec<usize>)> {
    let (fit, hits) = finder.find(text, &[])?;
    Some((tier_of(finder, text, own), fit, hits))
}

fn tier_of(finder: &Finder, text: &str, own: Option<&str>) -> Tier {
    let term = finder.term();
    let lower = text.to_lowercase();
    let own = own.map(str::to_lowercase);
    let words = lower.match_indices([' ', '/', '-']).map(|(at, _)| at + 1);
    let starts = std::iter::once(0)
        .chain(words)
        .any(|at| lower[at..].starts_with(term));
    if lower == term || own.as_deref() == Some(term) {
        Tier::Exact
    } else if own.is_some_and(|own| own.starts_with(term)) {
        Tier::Leads
    } else if starts {
        Tier::Word
    } else {
        Tier::Fuzzy
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
enum HitKind {
    Name,
    Keyword,
}

enum ActionHit {
    Name {
        title: String,
        hits: Vec<usize>,
    },
    Keyword {
        title: String,
        keyword: &'static str,
        hits: Vec<usize>,
    },
}

impl ActionHit {
    const fn kind(&self) -> HitKind {
        match self {
            ActionHit::Name { .. } => HitKind::Name,
            ActionHit::Keyword { .. } => HitKind::Keyword,
        }
    }
}

fn best_action_match(
    finder: &Finder,
    action: Action,
    context: &menu::Context,
) -> Option<(Tier, Fit, ActionHit)> {
    let Spec { keywords, .. } = action.spec();
    let title = titled(action, context);
    let mut named = tier(finder, &title, Some(title.trim_start_matches('/')));
    let label = context.action_label(action);
    if label != action.name() {
        let base = titled_name(action.name());
        if let Some((canonical_tier, canonical_fit, canonical_hits)) =
            tier(finder, &base, Some(base.trim_start_matches('/')))
        {
            let hits = if title.starts_with(&base) {
                canonical_hits
            } else {
                Vec::new()
            };
            named = match named {
                Some(existing)
                    if (existing.0, Reverse(existing.1))
                        <= (canonical_tier, Reverse(canonical_fit)) =>
                {
                    Some(existing)
                }
                _ => Some((canonical_tier, canonical_fit, hits)),
            };
        }
    }
    let keyword = keywords
        .iter()
        .filter_map(|it| Some((tier(finder, it, None)?, *it)))
        .min_by_key(|((tier, fit, _), _)| (*tier, Reverse(*fit)));
    match (named, keyword) {
        (Some((by_name, fit, hits)), Some(((by_keyword, ..), _))) if by_name <= by_keyword => {
            let title_chars = title.chars().count();
            assert!(hits.iter().all(|&index| index < title_chars));
            Some((by_name, fit, ActionHit::Name { title, hits }))
        }
        (Some((by_name, fit, hits)), None) => {
            let title_chars = title.chars().count();
            assert!(hits.iter().all(|&index| index < title_chars));
            Some((by_name, fit, ActionHit::Name { title, hits }))
        }
        (_, Some(((by_keyword, fit, hits), keyword))) => Some((
            by_keyword,
            fit,
            ActionHit::Keyword {
                title,
                keyword,
                hits,
            },
        )),
        (None, None) => None,
    }
}

fn match_action(finder: &Finder, action: Action, context: &menu::Context) -> Option<(Tier, Fit)> {
    best_action_match(finder, action, context).map(|(tier, fit, _)| (tier, fit))
}

fn found_action(
    finder: &Finder,
    action: Action,
    context: &menu::Context,
) -> Option<(Tier, HitKind, Fit, Row)> {
    let (tier, fit, hit) = best_action_match(finder, action, context)?;
    let kind = hit.kind();
    let key = Key::Action(action);
    let row = match hit {
        ActionHit::Name { title, hits } => Row::named(key, label::Named::whole(title), hits),
        ActionHit::Keyword {
            title,
            keyword,
            hits,
        } => {
            let lead = format!("{title} (");
            let shift = lead.chars().count();
            let hits = hits.into_iter().map(|hit| hit + shift).collect();
            Row::named(key, label::Named::whole(format!("{lead}{keyword})")), hits)
        }
    };
    Some((tier, kind, fit, row))
}

fn quick_command_row(command: &Arc<QuickCommand>) -> Row {
    Row::plain(
        Key::QuickCommand(Arc::clone(command)),
        command.label.as_str().to_owned(),
    )
}

fn found_quick_command(
    finder: &Finder,
    command: &Arc<QuickCommand>,
) -> Option<(DomainHit, Fit, Row)> {
    let label = command.label.as_str();
    if let Some((by_name, fit, hits)) = tier(finder, label, Some(label)) {
        return Some((
            DomainHit::Name(by_name),
            fit,
            Row::named(
                Key::QuickCommand(Arc::clone(command)),
                label::Named::whole(label.to_owned()),
                hits,
            ),
        ));
    }
    let (by_sub, fit) = [
        command.id.as_str(),
        command.source.as_str(),
        command.kind.as_str(),
    ]
    .into_iter()
    .chain(command.scope_tag.as_ref().map(projects::Name::as_str))
    .filter_map(|candidate| {
        tier(finder, candidate, Some(candidate)).map(|(tier, fit, _)| (tier, fit))
    })
    .min_by_key(|(tier, fit)| (*tier, Reverse(*fit)))?;
    Some((DomainHit::Sub(by_sub), fit, quick_command_row(command)))
}

fn trust_lines(
    command: &QuickCommand,
    config: &CheckoutConfig,
    action: run_cli::TrustAction,
    size: PanelSize,
) -> Vec<Line<'static>> {
    let asking = Style::new().fg(ACCENT).add_modifier(Modifier::BOLD);
    let mut lines = menu::wrap(
        &run_cli::trust_question(command, config, action),
        size.columns,
        asking,
    );
    lines.push(Line::default());
    for line in command.preview_lines() {
        let shown = sidebar::wrapped(&line, size.columns, Style::new().fg(NAME));
        if shown.is_empty() {
            lines.push(Line::default());
        }
        lines.extend(shown);
    }
    if lines.len() > size.rows {
        let kept = size.rows.saturating_sub(1);
        let hidden = lines.len() - kept;
        lines.truncate(kept);
        lines.push(Line::styled(
            format!(" … {hidden} more lines: read the file first"),
            Style::new().fg(ERROR),
        ));
    }
    lines
}

fn plain(key: &KeyEvent) -> bool {
    key.modifiers.difference(KeyModifiers::SHIFT).is_empty()
}

fn bare_press(key: &KeyEvent) -> bool {
    key.kind != KeyEventKind::Repeat && menu::bare(key)
}

fn agent_name(agents: &[Seated], seated: &Seated) -> String {
    let alike = agents.iter().filter(|other| other.label == seated.label);
    let sessions: HashSet<&SessionName> = alike
        .clone()
        .map(|other| other.place.listed().name().session())
        .collect();
    let (session, view) = (seated.place.listed().name(), seated.place.terminal().id);
    match (alike.count(), sessions.len()) {
        (0 | 1, _) => seated.label.clone(),
        (_, 1) => format!("{}:{view}", seated.label),
        _ => format!("{} ({session}:{view})", seated.label),
    }
}

fn grouped<K>(
    into: &mut Vec<Row<K>>,
    mut rows: Vec<Row<K>>,
    rule: Option<String>,
) -> Option<usize> {
    let first = rows.first_mut()?;
    first.rules.machine = rule;
    let at = into.len();
    into.extend(rows);
    Some(at)
}

fn unopened_of<'a>(on: &'a Machine, housed: &'a Housed) -> impl Iterator<Item = Found> {
    housed
        .unopened_folders()
        .iter()
        .map(move |unopened| unopened_found(on, housed, unopened))
}

fn unopened_found(on: &Machine, housed: &Housed, unopened: &projects::Dir) -> Found {
    let project = housed.project.listed().name().as_str();
    let name = label::Named::placed(project, unopened.last());
    let folder = sidebar::short_cwd(unopened.as_str());
    let (row, at) = (housed.project.clone(), unopened.clone());
    let key = Key::Unopened {
        on: on.clone(),
        project: row,
        folder: at,
    };
    (None, name, vec![UNOPENED.to_owned(), folder], key)
}

fn candidate_of((_, name, also, key): &Found) -> (label::Named, Vec<Option<&str>>, Key) {
    (
        name.clone(),
        also.iter().map(|text| Some(text.as_str())).collect(),
        key.clone(),
    )
}

fn candidates_of(found: &[Found]) -> impl Iterator<Item = (label::Named, Vec<Option<&str>>, Key)> {
    found.iter().map(candidate_of)
}

fn matched<'a>(
    finder: Option<&Finder>,
    candidates: impl Iterator<Item = (label::Named, Vec<Option<&'a str>>, Key)>,
) -> Vec<Row> {
    let Some(finder) = finder else {
        let row = |(named, _, key)| Row::named(key, named, Vec::new());
        return candidates.map(row).collect();
    };
    let mut found: Vec<(Fit, Row)> = Vec::new();
    for (named, also, key) in candidates {
        if let Some((fit, hits)) = finder.find_own(named.shown(), Some(named.own()), &also) {
            found.push((fit, Row::named(key, named, hits)));
        }
    }
    found.sort_by_key(|(fit, _)| Reverse(*fit));
    found.into_iter().map(|(_, row)| row).collect()
}

fn last_used(housed: &Housed) -> Option<(Used, WorktreeId)> {
    let used = housed
        .worktrees()
        .iter()
        .filter_map(|it| Some((it.used?, it.id)));
    used.max_by_key(|(used, _)| *used)
}

fn unhoused(projects: &[Housed], root: &projects::Dir) -> bool {
    !projects.iter().any(|housed| housed.dir.nests(root))
}

fn holds_a_project(projects: &[Housed], root: &projects::Dir) -> bool {
    projects
        .iter()
        .any(|housed| housed.dir != *root && root.below(&housed.dir).is_some())
}

struct Matched<K = Key> {
    exact: bool,
    score: Score,
    at: usize,
    row: Row<K>,
}

fn place_rows<K>(
    fuzzy: &Fuzzy,
    term: &str,
    places: impl Iterator<Item = (K, String, projects::Dir)>,
) -> Vec<Row<K>> {
    let mut matched: Vec<Matched<K>> = Vec::new();
    for (at, (key, name, path)) in places.enumerate() {
        let hit = if term.is_empty() {
            Some((0, Vec::new()))
        } else {
            fuzzy.hits(path.as_str()).or_else(|| {
                let score = fuzzy.score(&name)?;
                Some((score, Vec::new()))
            })
        };
        if let Some((score, hits)) = hit {
            assert!(
                hits.iter().all(|hit| *hit < path.as_str().len()),
                "a hit is in the path"
            );
            let exact = name == term || path.last() == term;
            let row = Row::named(key, label::Named::whole(name), hits);
            matched.push(Matched {
                exact,
                score,
                at,
                row,
            });
        }
    }
    matched.sort_by_key(|it| (Reverse(it.exact), Reverse(it.score), it.at));
    matched.into_iter().map(|it| it.row).collect()
}

fn github_rows(
    fuzzy: &Fuzzy,
    term: &str,
    on: &Machine,
    found: &repositories::FoundGitHub,
) -> Vec<Row<ProjectKey>> {
    let repositories = found.repositories();
    let mut matched: Vec<Matched<ProjectKey>> = Vec::new();
    for (at, repository) in repositories.iter().enumerate() {
        let shown = repository.name_with_owner().to_string();
        let hit = if term.is_empty() {
            Some((0, Vec::new()))
        } else {
            fuzzy.hits(&shown)
        };
        if let Some((score, hits)) = hit {
            assert!(
                hits.iter().all(|hit| *hit < shown.len()),
                "a hit is in the GitHub repository name"
            );
            let exact = shown.eq_ignore_ascii_case(term)
                || repository
                    .name_with_owner()
                    .name()
                    .eq_ignore_ascii_case(term);
            let key = ProjectKey::GitHub {
                on: on.clone(),
                repository: repository.clone(),
            };
            let row = Row::named(key, label::Named::whole(shown), hits);
            matched.push(Matched {
                exact,
                score,
                at,
                row,
            });
        }
    }
    assert!(
        matched.len() <= repositories.len(),
        "matched GitHub rows never outnumber input repositories"
    );
    matched.sort_by_key(|it| (Reverse(it.exact), Reverse(it.score), it.at));
    matched.into_iter().map(|it| it.row).collect()
}

fn domain_line(row: &Row, summary: &str, right: &str, width: usize) -> Line<'static> {
    const MARGIN_WIDTH: usize = 1;
    const DOMAIN_COLUMN_MIN: usize = 10;
    const SUMMARY_GAP_MIN: usize = 2;
    const SUMMARY_TRAIL_GAP: usize = 1;
    const ALIGNED_SUMMARY_MIN: usize = 2;
    const COMPACT_SUMMARY_MIN: usize = 1;

    assert!(
        row.hits.iter().all(|hit| *hit < row.shown().len()),
        "a domain row's hits are in its name"
    );
    let name_style = Style::new().fg(ACCENT).add_modifier(Modifier::BOLD);
    let grey = Style::new().fg(moonlight::MUTE);
    let right_width = right.width();
    let frame_width = right_width + MARGIN_WIDTH;
    let name_room = width.saturating_sub(frame_width + SUMMARY_TRAIL_GAP);
    let (name_spans, named) =
        sidebar::lit(row.shown(), name_room, Keep::Start, &row.hits, name_style);
    let mut spans = name_spans;
    let column = DOMAIN_COLUMN_MIN.max(named + SUMMARY_GAP_MIN);
    let pad = column - named;
    let remaining = width.saturating_sub(frame_width + named);
    if !summary.is_empty() && remaining >= pad + ALIGNED_SUMMARY_MIN + SUMMARY_TRAIL_GAP {
        let summary_room = remaining - pad - SUMMARY_TRAIL_GAP;
        let cut = sidebar::cut(summary, summary_room);
        let used = frame_width + named + pad + cut.width();
        assert!(used <= width, "aligned domain summary fits in width");
        let gap = width - used;
        spans.push(Span::raw(" ".repeat(pad)));
        spans.push(Span::styled(cut, grey));
        spans.push(Span::raw(" ".repeat(gap)));
    } else if !summary.is_empty()
        && remaining >= SUMMARY_GAP_MIN + COMPACT_SUMMARY_MIN + SUMMARY_TRAIL_GAP
    {
        let summary_room = remaining - SUMMARY_GAP_MIN - SUMMARY_TRAIL_GAP;
        let cut = sidebar::cut(summary, summary_room);
        let used = frame_width + named + SUMMARY_GAP_MIN + cut.width();
        assert!(used <= width, "compact domain summary fits in width");
        let gap = width - used;
        spans.push(Span::raw("  "));
        spans.push(Span::styled(cut, grey));
        spans.push(Span::raw(" ".repeat(gap)));
    } else {
        let gap = width.saturating_sub(frame_width + named);
        spans.push(Span::raw(" ".repeat(gap)));
    }
    spans.push(Span::styled(right.to_owned(), grey));
    spans.push(Span::raw(" "));
    Line::from(spans)
}

fn typed_clone_row(
    typed: &NameWithOwner,
    on: &Machine,
    found: Option<&repositories::FoundGitHub>,
    rows: &[Row<ProjectKey>],
) -> Option<Row<ProjectKey>> {
    let shown = rows.iter().any(|row| {
        matches!(&row.key, ProjectKey::GitHub { repository, .. } if repository.name_with_owner() == typed)
    });
    if shown {
        return None;
    }
    let listed = found.and_then(|found| {
        found
            .repositories()
            .iter()
            .find(|it| it.name_with_owner() == typed)
    });
    let repository = match listed {
        Some(listed) => listed.clone(),
        None => GitHubRepository::typed(typed.clone())?,
    };
    let name = repository.name_with_owner().to_string();
    let key = ProjectKey::GitHub {
        on: on.clone(),
        repository,
    };
    Some(Row::plain(key, name))
}

fn new_row_line<K>(row: &Row<K>, width: usize) -> Line<'static> {
    let tag = format!("new project in ~/{}", repositories::OWNED_FOLDER);
    typed_row_line(row, tag, width)
}

fn folder_row_line<K>(row: &Row<K>, width: usize) -> Line<'static> {
    typed_row_line(row, "open here".to_owned(), width)
}

fn typed_row_line<K>(row: &Row<K>, tag: String, width: usize) -> Line<'static> {
    let bold = Style::new().add_modifier(Modifier::BOLD);
    let grey = Style::new().fg(moonlight::MUTE);
    let lead = Span::styled("+", Style::new().fg(moonlight::GREEN));
    let right = Span::styled(tag, grey);
    let right_width = right.content.width();
    let lead_width = lead.content.width() + 1;
    let room = width.saturating_sub(lead_width + Fill::Blank.least() + 1 + right_width);
    let (name, named) = sidebar::lit(row.shown(), room, Keep::Start, &row.hits, bold);
    let mut spans = vec![lead, Span::raw(" ")];
    spans.extend(name);
    let gap = width.saturating_sub(lead_width + named + right_width + 1);
    spans.push(Span::raw(" ".repeat(gap)));
    spans.push(right);
    spans.push(Span::raw(" "));
    Line::from(spans)
}

fn issue_folder_row_line<K>(row: &Row<K>, width: usize) -> Line<'static> {
    let bold = Style::new().add_modifier(Modifier::BOLD);
    let grey = Style::new().fg(moonlight::MUTE);
    let right = Span::styled("folder", grey);
    let right_width = right.content.width();
    let room = width.saturating_sub(Fill::Blank.least() + 1 + right_width);
    let (name, named) = sidebar::lit(row.shown(), room, Keep::Start, &row.hits, bold);
    let mut spans = name;
    let gap = width.saturating_sub(named + right_width + 1);
    spans.push(Span::raw(" ".repeat(gap)));
    spans.push(right);
    spans.push(Span::raw(" "));
    Line::from(spans)
}

fn place_line<K>(row: &Row<K>, path: &str, style: Style, width: usize) -> Line<'static> {
    assert!(
        row.hits.iter().all(|hit| *hit < path.len()),
        "a row's hits are in its path"
    );
    let name = sidebar::cut(
        row.shown(),
        width.saturating_sub(3 + path.width()).max(width / 3),
    );
    let room = width.saturating_sub(3 + name.width());
    let grey = Style::new().fg(moonlight::MUTE);
    let (shown, wide) = sidebar::lit(path, room, Keep::End, &row.hits, grey);
    let gap = width.saturating_sub(name.width() + wide + 1);
    let mut spans = vec![Span::styled(name, style), Span::raw(" ".repeat(gap))];
    spans.extend(shown);
    spans.push(Span::raw(" "));
    Line::from(spans)
}

fn in_project(project: impl fmt::Display, name: impl fmt::Display) -> String {
    format!("{project} › {name}")
}

fn unlisted(name: impl fmt::Display, why: &str) -> String {
    format!("{name}'s worktrees: {why}")
}

fn there(action: &str, on: &Machine) -> String {
    match on {
        Machine::Local => action.to_owned(),
        Machine::Remote(destination) => format!("{action} on {destination}"),
    }
}

fn machined(on: &Machine, width: usize) -> Vec<Span<'static>> {
    let Machine::Remote(destination) = on else {
        return Vec::new();
    };
    let machine = sidebar::cut(&destination.to_string(), width / 2);
    let dim = Style::new().fg(moonlight::MUTE);
    vec![
        Span::styled(machine, Style::new().fg(NAME)),
        Span::styled(" · ", dim),
    ]
}

fn here_line(name: &str, width: usize) -> Line<'static> {
    let name = sidebar::cut(name, width.saturating_sub(8));
    let rule = width.saturating_sub(1 + name.width() + 1 + 1 + 4 + 1);
    Line::from(vec![
        Span::raw(" "),
        Span::styled(name, Style::new().fg(NAME).add_modifier(Modifier::BOLD)),
        Span::raw(" "),
        Span::styled("─".repeat(rule), Style::new().fg(ACCENT)),
        Span::raw(" "),
        Span::styled("here", Style::new().fg(ACCENT)),
        Span::raw(" "),
    ])
}

fn machine_rule(name: &str, width: usize) -> Line<'static> {
    let name = sidebar::cut(name, width.saturating_sub(4));
    let rule = width.saturating_sub(2 + name.width() + 1);
    let dim = Style::new().fg(moonlight::MUTE);
    Line::from(vec![
        Span::styled("─ ", dim),
        Span::styled(
            name,
            Style::new()
                .fg(moonlight::TEXT)
                .add_modifier(Modifier::BOLD),
        ),
        Span::raw(" "),
        Span::styled("─".repeat(rule), dim),
    ])
}

fn viewport(selected: usize, total: usize, visible: usize) -> (usize, usize) {
    if visible >= total {
        return (0, total);
    }
    let start = (selected + 1).saturating_sub(visible);
    (start, (start + visible).min(total))
}

fn under_caption(area: Rect) -> Rect {
    Rect::new(
        area.x + 2,
        area.y + 3,
        area.width.saturating_sub(4),
        area.height.saturating_sub(4),
    )
}

fn anchored(
    notes: Vec<Line<'static>>,
    body: Vec<Line<'static>>,
    rows: usize,
) -> (Vec<Line<'static>>, usize) {
    let notes: Vec<Line<'static>> = notes.into_iter().take(rows).collect();
    let body: Vec<Line<'static>> = body.into_iter().take(rows - notes.len()).collect();
    let blank = notes.len() + body.len()..rows;
    let mut lines: Vec<Line<'static>> = blank.map(|_| Line::default()).collect();
    lines.extend(notes);
    let body_at = lines.len();
    lines.extend(body);
    (lines, body_at)
}

fn count(at: Option<usize>, total: usize) -> String {
    match at {
        Some(at) if total > 0 => format!("{}/{total}", at + 1),
        _ if total > 0 => total.to_string(),
        _ => String::new(),
    }
}

enum PromptRight<'a> {
    None,
    Enter(Cow<'a, str>),
    Error(Cow<'a, str>),
}

fn typed(
    (query_line, cursor_col): (Line<'static>, u16),
    action: PromptRight<'_>,
    width: usize,
) -> (Line<'static>, u16) {
    let mut spans = query_line.spans;
    let used: usize = spans.iter().map(|span| span.content.width()).sum();
    let reserved = used.max(usize::from(cursor_col) + 1);
    let shown = match action {
        PromptRight::Enter(action) => Some((format!("<ENTER> {action}"), Style::new().fg(NAME))),
        PromptRight::Error(why) => Some((why.into_owned(), Style::new().fg(ERROR))),
        PromptRight::None => None,
    };
    let room = width.saturating_sub(reserved + 2);
    if let Some((action, style)) = shown
        && room >= MIN_ACTION
    {
        let action = sidebar::cut(&action, room);
        spans.push(Span::raw(
            " ".repeat(width.saturating_sub(used + action.width() + 1)),
        ));
        spans.push(Span::styled(action, style));
    }
    (Line::from(spans), cursor_col)
}

fn framed(buffer: &mut Buffer, area: Rect, title: &str, right: &str, mut lines: Vec<Line<'_>>) {
    let inner = usize::from(area.width.saturating_sub(2));
    lines.resize(usize::from(area.height.saturating_sub(2)), Line::default());
    menu::boxed(buffer, area, &menu::rule(title, right, inner), &lines);
}

fn draw_input(
    buffer: &mut Buffer,
    layout: &Layout,
    title: &str,
    right: &str,
    prompt: Line<'static>,
    cursor_col: u16,
) -> Option<crate::cursor::CursorPlacement> {
    let input = layout.input;
    if layout.bordered {
        framed(buffer, input, title, right, vec![prompt]);
        let inner = input.inner(Margin::new(1, 1));
        crate::cursor::CursorPlacement::text_input(
            ratatui::layout::Position::new(inner.x.saturating_add(cursor_col), inner.y),
            inner,
        )
    } else {
        buffer.set_line(input.x, input.y, &prompt, input.width);
        crate::cursor::CursorPlacement::text_input(
            ratatui::layout::Position::new(input.x.saturating_add(cursor_col), input.y),
            input,
        )
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct Layout {
    results: Option<Rect>,
    preview: Option<Rect>,
    full: Option<Rect>,
    input: Rect,
    bordered: bool,
    help: Option<Rect>,
}

impl Layout {
    fn of(area: Rect) -> Layout {
        let help = (area.height > INPUT_HEIGHT)
            .then(|| Rect::new(area.x, area.bottom() - 1, area.width, 1));
        let bordered = area.height >= INPUT_HEIGHT;
        let height = if bordered {
            INPUT_HEIGHT
        } else {
            area.height.min(1)
        };
        let input_y = area
            .bottom()
            .saturating_sub(u16::from(help.is_some()) + height);
        let input = Rect::new(area.x, input_y, area.width, height);
        let above = input_y - area.y;
        let full = (above >= MIN_RESULTS).then(|| Rect::new(area.x, area.y, area.width, above));
        let split = full.filter(|full| full.width >= MIN_HALF * 2).map(|full| {
            let left = full.width / 2;
            let right = Rect {
                x: full.x + left,
                width: full.width - left,
                ..full
            };
            (
                Rect {
                    width: left,
                    ..full
                },
                right,
            )
        });
        let (results, preview) = match split {
            Some((results, preview)) => (Some(results), Some(preview)),
            None => (full, None),
        };
        Layout {
            results,
            preview,
            full,
            input,
            bordered,
            help,
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
enum HintDropOrder {
    Dismiss,
    Primary,
    SwitchTab,
    Destructive,
    Shortcut,
    Navigation,
}

impl HintDropOrder {
    const fn of(hint: Hint) -> Self {
        match hint {
            Hint::Esc => Self::Dismiss,
            Hint::Enter | Hint::Space | Hint::Backspace | Hint::AnyKey | Hint::AnyOtherKey => {
                Self::Primary
            }
            Hint::Tab => Self::SwitchTab,
            Hint::Delete => Self::Destructive,
            Hint::Ctrl(_) | Hint::Alt(_) | Hint::Char(_) => Self::Shortcut,
            Hint::Moves | Hint::Pages => Self::Navigation,
        }
    }
}

#[cfg(test)]
mod tests {
    use std::time::UNIX_EPOCH;

    use lune_domain::projects::{Name, ProjectName, WorktreeId};
    use luned::quick_commands::{
        CheckoutFile, ConfigDigest, PromptCommand, PromptText, QuickCommandId, QuickCommandSource,
        ShellCommand, ShellScript,
    };
    use ratatui::layout::Position;

    use super::*;
    use crate::close::Doing;
    use crate::menu::{Folder, Ran, ShelvedTerminal, ViewRow, WorktreeRow};
    use crate::spots::Hit;
    use crate::viewed::Placing;
    use lune_domain::projects::ViewId;

    const NOW: Duration = Duration::from_secs(1000);

    fn now() -> SystemTime {
        UNIX_EPOCH + NOW
    }

    fn listed(name: &str, id: u64) -> Listed {
        Listed::new_project(name, id)
    }

    fn terminal_key(id: u32) -> TerminalKey {
        ViewKey::terminal(id).key()
    }

    fn dump(columns: u16, rows: u16, text: &str) -> ScreenDump {
        let size = Size {
            columns: Side::new(columns).unwrap(),
            rows: Side::new(rows).unwrap(),
        };
        ScreenDump::new(size, text.to_owned())
    }

    fn seated(name: &str, started: u64, view: u32, label: &str, mark: Mark) -> Seated {
        Seated {
            place: TerminalPlace::new(place(name, started, 1), terminal_key(view)),
            label: label.to_owned(),
            mark,
            status: "idle".to_owned(),
            since: Some(now() - Duration::from_mins(1)),
            dir: "lune/main".to_owned(),
            pid: view,
            transcript: None,
            doing: crate::alerts::Doing::Idle,
        }
    }

    fn here(session: &str) -> Here {
        Here::Session {
            on: Machine::Local,
            session: session.to_owned(),
        }
    }

    fn agents(agents: Vec<Seated>) -> Runs {
        Runs { agents }
    }

    fn directory(path: &str) -> Dir {
        Dir::parse(path).unwrap()
    }

    fn repository(path: &str) -> Repository {
        Repository::at(projects::Dir::parse(path).unwrap()).unwrap()
    }

    fn found_in(owned: &str, repositories: Vec<Repository>) -> repositories::Found {
        let owned = Some(OwnedFolder::of(projects::Dir::parse(owned).unwrap(), None));
        repositories::Found {
            repositories,
            owned,
            unread: Vec::new(),
        }
    }

    fn heard_here(found: Result<Vec<Repository>, String>) -> Heard {
        let found = found.map(|repositories| found_in("/home/you/lune", repositories));
        Heard::Repositories {
            on: Machine::Local,
            ask: 1,
            found,
        }
    }

    fn heard_there(ask: u64, found: Result<Vec<Repository>, String>) -> Heard {
        let found = found.map(|repositories| found_in("/home/me/lune", repositories));
        Heard::Repositories {
            on: nixos(),
            ask,
            found,
        }
    }

    fn project(name: &str, id: u64) -> ProjectRow {
        ProjectRow::new(name, id)
    }

    fn non_empty(text: &str) -> Said {
        Said::new(text.to_owned()).unwrap()
    }

    fn worktree_id(project: u64, worktree: u64) -> WorktreeId {
        WorktreeId::of(project * 10 + worktree).unwrap()
    }

    fn place(project: &str, id: u64, worktree: u64) -> WorktreePlace {
        WorktreePlace {
            project: self::project(project, id),
            worktree: worktree_id(id, worktree),
        }
    }

    fn worktree(id: WorktreeId, name: &str, used: Option<u64>, terminals: &[u32]) -> Worktree {
        Worktree {
            id,
            named: sidebar::Named::of(non_empty(name), None),
            folder: projects::Dir::parse(&format!("/home/you/{name}")).unwrap(),
            used: used.map(|at| Used::read(at * 1_000).unwrap()),
            flow_title: None,
            terminals: terminals.iter().map(|id| terminal_key(*id)).collect(),
        }
    }

    fn branched(worktree: &mut Worktree, branch: &str) {
        let name = non_empty(worktree.named.name());
        worktree.named = sidebar::Named::of(name, Some(non_empty(branch)));
    }

    fn worktrees_mut(housed: &mut Housed) -> &mut [Worktree] {
        match &mut housed.holds {
            Holds::Folder(own) | Holds::Scratch(own) | Holds::Visit(own) => {
                std::slice::from_mut(own)
            }
            Holds::Clone { worktrees, .. } => worktrees,
        }
    }

    fn set_unopened(housed: &mut Housed, unopened: Unopened) {
        let Holds::Clone { unopened: held, .. } = &mut housed.holds else {
            panic!("only a clone holds unopened worktrees");
        };
        *held = unopened;
    }

    fn housed(name: &str, id: u64, worktrees: Vec<Worktree>) -> Housed {
        let dir = projects::Dir::parse(&format!("/home/you/{name}")).unwrap();
        Housed {
            project: project(name, id),
            dir,
            holds: Holds::Clone {
                worktrees,
                unopened: Unopened::Listed(Vec::new()),
            },
        }
    }

    fn housed_folder(name: &str, id: u64, own: Worktree) -> Housed {
        let dir = projects::Dir::parse(&format!("/home/you/{name}")).unwrap();
        Housed {
            project: project(name, id),
            dir,
            holds: Holds::Folder(own),
        }
    }

    fn shelved(on: Machine, projects: Vec<Housed>) -> Shelved {
        Shelved {
            on,
            reach: MachineReach::Reachable,
            projects,
        }
    }

    fn fix() -> WorktreePlace {
        place("lune", 1, 2)
    }

    fn api() -> WorktreePlace {
        place("web", 3, 1)
    }

    fn main_place() -> WorktreePlace {
        place("lune", 1, 1)
    }

    fn lune() -> Housed {
        housed(
            "lune",
            1,
            vec![
                worktree(main_place().worktree, "main", Some(30), &[1, 2]),
                worktree(fix().worktree, "fix", Some(50), &[5, 3]),
                worktree(worktree_id(1, 3), "docs", None, &[]),
            ],
        )
    }

    fn works() -> Listing {
        let projects = vec![
            lune(),
            housed("notes", 2, Vec::new()),
            housed(
                "web",
                3,
                vec![worktree(api().worktree, "api", Some(40), &[4])],
            ),
        ];
        let at = ViewPlace::new(fix(), ViewKey::terminal(3));
        Listing {
            here: Some(Here::View {
                on: Machine::Local,
                place: at,
            }),
            shown: Some((Machine::Local, fix())),
            shelves: vec![shelved(Machine::Local, projects)],
            ..Listing::default()
        }
    }

    fn at_host() -> Palette {
        Palette {
            context: Context::of_machine(Machine::Local, Origin::Views),
            agent: agents::Picked::ByYou(agents::Harness::ClaudeCode),
        }
    }

    fn fix_worktree_row() -> WorktreeRow {
        WorktreeRow {
            place: fix(),
            name: "fix".to_owned(),
            folder: directory("/home/you/fix"),
            branch: None,
            repository: None,
            pull_request: None,
            issue: None,
            arranged: None,
            flow: None,
        }
    }

    fn fix_view_row() -> ViewRow {
        ViewRow {
            key: terminal_key(3),
            ran: Ran::Unhooked,
            shelved: Some(ShelvedTerminal {
                id: ViewId::of(3).unwrap(),
                folder: Box::new(Folder {
                    dir: directory("/home/you/fix"),
                    branch: None,
                    repository: None,
                    pull_request: None,
                    issue: None,
                }),
                has_agent: false,
            }),
        }
    }

    fn fix_context(origin: Origin) -> Context {
        Context::of_view(
            Machine::Local,
            directory("/home/you"),
            fix_worktree_row(),
            fix_view_row(),
            origin,
        )
    }

    fn at_fix(origin: Origin) -> Palette {
        Palette {
            context: fix_context(origin),
            agent: agents::Picked::ByYou(agents::Harness::ClaudeCode),
        }
    }

    fn palette_on(listing: Listing, palette: Palette) -> Picker {
        let mut picker = Picker::open(1, List::Actions, listing, Machine::Local, palette);
        picker.asks();
        picker
    }

    fn palette(origin: Origin) -> Picker {
        palette_on(works(), at_fix(origin))
    }

    fn shown_actions(picker: &Picker) -> (Vec<String>, Option<String>) {
        let buffer = drawn(picker);
        let area = Picker::compact(Rect::new(0, 0, 200, 50));
        let inside = Rect::new(area.x + 1, area.y + 1, area.width - 2, area.height - 2);
        let results = Layout::of(inside).full.unwrap();
        let results = results.inner(Margin::new(1, 1));
        let lines = text(&buffer, results);
        let lit = (results.y..results.bottom())
            .position(|y| buffer[(results.x, y)].bg == menu::BOX_HIGHLIGHT);
        let lit = lit.map(|at| lines[at].clone());
        (
            lines.into_iter().filter(|line| !line.is_empty()).collect(),
            lit,
        )
    }

    fn keyed_action(picker: &Picker) -> (String, String) {
        let lit = shown_actions(picker).1.unwrap_or_default();
        let key = lit.rsplit("  ").next().unwrap_or("").trim().to_owned();
        (named(&lit), key)
    }

    fn every_action(picker: &mut Picker) -> Vec<String> {
        let mut every = vec![keyed_action(picker).0];
        for _ in 0..80 {
            press(picker, KeyCode::Down);
            let (lit, _) = keyed_action(picker);
            if every.last() == Some(&lit) {
                return every;
            }
            every.push(lit);
        }
        panic!("the palette's rows never end: {every:?}");
    }

    fn super_k(picker: &mut Picker) -> Picked {
        picker.key(
            &KeyEvent::new(KeyCode::Char('k'), KeyModifiers::SUPER),
            luned::keys::SingleKeyShortcuts::Enabled,
        )
    }

    fn opened(listing: Listing) -> Picker {
        let mut picker = Picker::open(1, List::Worktrees, listing, Machine::Local, at_host());
        picker.asks();
        picker
    }

    fn press(picker: &mut Picker, code: KeyCode) -> Picked {
        picker.key(
            &KeyEvent::new(code, KeyModifiers::NONE),
            luned::keys::SingleKeyShortcuts::Enabled,
        )
    }

    fn control(picker: &mut Picker, c: char) -> Picked {
        picker.key(
            &KeyEvent::new(KeyCode::Char(c), KeyModifiers::CONTROL),
            luned::keys::SingleKeyShortcuts::Enabled,
        )
    }

    fn typed(picker: &mut Picker, text: &str) {
        for c in text.chars() {
            press(picker, KeyCode::Char(c));
        }
    }

    fn retyped(picker: &mut Picker, text: &str) {
        for _ in 0..picker.term.as_str().chars().count() {
            press(picker, KeyCode::Backspace);
        }
        typed(picker, text);
    }

    fn drawn(picker: &Picker) -> Buffer {
        let over = Rect::new(0, 0, 200, 50);
        let mut buffer = Buffer::empty(over);
        picker.draw(
            &mut buffer,
            over,
            now(),
            luned::keys::SingleKeyShortcuts::Enabled,
        );
        buffer
    }

    fn text(buffer: &Buffer, area: Rect) -> Vec<String> {
        let line = |y| {
            (area.x..area.right())
                .map(|x| buffer[(x, y)].symbol())
                .collect::<String>()
        };
        (area.y..area.bottom())
            .map(|y| line(y).trim().to_owned())
            .collect()
    }

    fn parts() -> (Rect, Rect) {
        let area = Picker::area(Rect::new(0, 0, 200, 50));
        let inner = |rect: Rect| Rect::new(rect.x + 1, rect.y + 1, rect.width - 2, rect.height - 2);
        let layout = Layout::of(inner(area));
        (
            inner(layout.results.unwrap()),
            inner(layout.preview.unwrap()),
        )
    }

    fn list(picker: &Picker) -> (Vec<String>, Option<String>) {
        let buffer = drawn(picker);
        let (results, _) = parts();
        let lines = text(&buffer, results);
        let lit = (results.y..results.bottom())
            .position(|y| buffer[(results.x, y)].bg == menu::BOX_HIGHLIGHT);
        let lit = lit.map(|at| lines[at].clone());
        (
            lines.into_iter().filter(|line| !line.is_empty()).collect(),
            lit,
        )
    }

    fn found(picker: &Picker) -> Vec<(String, String)> {
        let buffer = drawn(picker);
        let (results, _) = parts();
        let gutter = u16::try_from(moonlight::SELECTION_GUTTER).expect("selection gutter fits u16");
        let lit = |y| -> String {
            let cells =
                (results.x.saturating_add(gutter)..results.right()).map(|x| &buffer[(x, y)]);
            cells
                .filter(|cell| cell.fg == ACCENT)
                .map(ratatui::buffer::Cell::symbol)
                .collect()
        };
        let lines = (results.y..results.bottom()).zip(text(&buffer, results));
        lines
            .map(|(y, line)| (line, lit(y)))
            .filter(|(line, _)| !line.is_empty())
            .collect()
    }

    fn without_selection_marker(line: &str) -> &str {
        line.strip_prefix("▸ ")
            .or_else(|| line.strip_prefix("▹ "))
            .unwrap_or(line)
            .trim_start()
    }

    fn named(line: &str) -> String {
        let line = without_selection_marker(line);
        let name = line.split("  ").next().unwrap_or("");
        name.split(" ─").next().unwrap_or("").trim().to_owned()
    }

    fn rows(picker: &Picker) -> Vec<String> {
        list(picker).0.iter().map(|line| named(line)).collect()
    }

    fn names(picker: &Picker) -> Vec<String> {
        let (lines, _) = list(picker);
        lines
            .iter()
            .map(|line| {
                without_selection_marker(line)
                    .split(' ')
                    .next()
                    .unwrap_or("")
                    .to_owned()
            })
            .collect()
    }

    fn grouped(picker: &Picker) -> Vec<String> {
        let (lines, _) = list(picker);
        let word = |line: &String| {
            let line = without_selection_marker(line);
            match line.strip_prefix("─ ") {
                Some(rule) => format!("── {}", rule.split(' ').next().unwrap_or("")),
                None => line.split(' ').next().unwrap_or("").to_owned(),
            }
        };
        lines.iter().map(word).collect()
    }

    fn nixos() -> Machine {
        Machine::Remote("nixos".parse().unwrap())
    }

    fn two_machines() -> Listing {
        on_nixos(Runs::default())
    }

    fn on_nixos(runs: Runs) -> Listing {
        let remotes = vec![("nixos".parse().unwrap(), runs)];
        Listing {
            this: "desk".to_owned(),
            remotes,
            ..Listing::default()
        }
    }

    fn said(picker: &Picker) -> String {
        let buffer = drawn(picker);
        text(&buffer, buffer.area).join(" ")
    }

    fn lit(picker: &Picker) -> String {
        let (_, lit) = list(picker);
        named(&lit.unwrap_or_default())
    }

    fn go(on: Machine, place: WorktreePlace) -> Picked {
        Picked::Go {
            on,
            place: Place::Worktree(place),
        }
    }

    fn down_to(picker: &mut Picker, row: &str) {
        for _ in 0..10 {
            if lit(picker) == row {
                return;
            }
            press(picker, KeyCode::Down);
        }
        panic!("no row {row}: {:?}", rows(picker));
    }

    #[test]
    fn the_worktrees_go_by_their_last_use_and_an_empty_project_is_one_row() {
        let mut listing = works();
        branched(
            &mut worktrees_mut(&mut listing.shelves[0].projects[2])[0],
            "feat/api",
        );
        let mut picker = Picker::open(1, List::Worktrees, listing, Machine::Local, at_host());
        let on = Machine::Local;
        assert_eq!(picker.asks(), [Ask::Repositories { on, ask: 1 }]);
        let shown = [
            "lune › fix",
            "web › api",
            "lune › main",
            "lune › docs",
            "notes",
        ];
        assert_eq!(rows(&picker), shown);
        let (lines, _) = list(&picker);
        assert!(lines[0].ends_with("─ here"), "{lines:?}");
        let words: Vec<&str> = lines[1].split_whitespace().collect();
        assert_eq!(
            words,
            ["▸", "web", "›", "api", "feat/api"],
            "its project, its name and its branch, and nothing else"
        );
        assert!(lines[4].ends_with("no worktree"), "{lines:?}");
        assert_eq!(lit(&picker), "web › api");
        assert!(said(&picker).contains("<ENTER> Go"), "{}", said(&picker));
        assert_eq!(
            press(&mut picker, KeyCode::Enter),
            go(Machine::Local, api())
        );
        press(&mut picker, KeyCode::Up);
        assert!(said(&picker).contains("you are in it"), "{}", said(&picker));
        assert_eq!(press(&mut picker, KeyCode::Enter), Picked::Close);
        down_to(&mut picker, "notes");

        let mut later = works();
        let shelf = worktrees_mut(&mut later.shelves[0].projects[0]);
        shelf[0].used = Some(Used::read(60_000).unwrap());
        picker.listed(later);
        assert_eq!(
            rows(&picker)[..3],
            ["lune › main", "lune › fix", "web › api"]
        );
        assert_eq!(lit(&picker), "notes");
    }

    #[test]
    fn a_long_branch_is_cut_and_leaves_the_name_its_share_of_the_row() {
        let long = format!("feat/{}", "x".repeat(120));
        let mut listing = works();
        branched(
            &mut worktrees_mut(&mut listing.shelves[0].projects[2])[0],
            &long,
        );
        branched(
            &mut worktrees_mut(&mut listing.shelves[0].projects[0])[1],
            &long,
        );
        let mut wide = worktree(worktree_id(4, 1), "fix", Some(35), &[6]);
        branched(&mut wide, &long);
        listing.shelves[0]
            .projects
            .push(housed("antigravity-cli", 4, vec![wide]));
        let picker = Picker::open(1, List::Worktrees, listing, Machine::Local, at_host());
        let (lines, _) = list(&picker);
        let width = usize::from(parts().0.width);
        let expected = ["lune › fix", "web › api", "antigravity-cli › fix"];
        for (line, name) in lines.iter().zip(expected) {
            assert!(
                without_selection_marker(line).starts_with(&format!("{name} ")),
                "{lines:?}"
            );
            assert!(line.ends_with('…'), "the branch is cut: {lines:?}");
            assert!(line.width() < width, "{line:?} fits its row");
        }
        assert!(
            lines[0].contains(HERE),
            "the rule keeps its room: {lines:?}"
        );
    }

    #[test]
    fn a_long_name_on_the_shown_row_is_cut_and_leaves_the_rule_and_the_branch_their_room() {
        let width = usize::from(parts().0.width);
        let mut listing = works();
        let shown = &mut worktrees_mut(&mut listing.shelves[0].projects[0])[1];
        shown.named = sidebar::Named::of(non_empty(&"f".repeat(width)), Some(non_empty("main")));
        let picker = Picker::open(1, List::Worktrees, listing, Machine::Local, at_host());
        let (lines, _) = list(&picker);
        assert!(lines[0].ends_with("f… ─ here main"), "{lines:?}");
        assert_eq!(
            lines[0].width(),
            width - moonlight::SELECTION_GUTTER - 1,
            "selection gutter on the left, one blank on the right: {lines:?}"
        );
    }

    #[test]
    fn a_worktree_named_for_its_branch_says_the_name_once() {
        let mut listing = works();
        branched(
            &mut worktrees_mut(&mut listing.shelves[0].projects[2])[0],
            "api",
        );
        let mut picker = Picker::open(1, List::Worktrees, listing, Machine::Local, at_host());
        let (lines, _) = list(&picker);
        assert_eq!(lines[1], "▸ web › api", "{lines:?}");
        typed(&mut picker, "api");
        assert_eq!(rows(&picker), ["web › api"]);
    }

    #[test]
    fn a_clone_with_no_worktree_asks_a_branch_or_says_why_not_and_a_folder_lists_its_own() {
        let alone = |unopened: Unopened| {
            let mut listing = works();
            set_unopened(&mut listing.shelves[0].projects[1], unopened);
            let mut picker = opened(listing);
            down_to(&mut picker, "notes");
            picker
        };
        let preview = |picker: &Picker| text(&drawn(picker), parts().1).join(" ");
        let tagged = |picker: &Picker, tag: &str| list(picker).1.unwrap().ends_with(tag);

        let mut folder = works();
        let own = worktree(worktree_id(2, 1), "notes", Some(5), &[6]);
        folder.shelves[0].projects[1] = housed_folder("notes", 2, own);
        let picker = opened(folder);
        assert!(
            rows(&picker).contains(&"notes › notes".to_owned()),
            "a folder project lists its single worktree: {:?}",
            rows(&picker)
        );

        let mut clone = alone(Unopened::Listed(Vec::new()));
        assert!(tagged(&clone, "no worktree"), "{:?}", list(&clone));
        assert!(
            said(&clone).contains("<ENTER> New worktree"),
            "{}",
            said(&clone)
        );
        assert!(
            !said(&clone).contains("Start a worktree"),
            "{}",
            said(&clone)
        );
        let words = "notes is a clone with no worktree: Enter asks for a branch and makes its \
                     worktree, as w n does";
        assert!(preview(&clone).contains(words), "{}", preview(&clone));
        assert_eq!(
            press(&mut clone, KeyCode::Enter),
            Picked::Nothing,
            "no worktree at its root"
        );
        let asked = said(&clone);
        assert!(asked.contains("─ New worktree ─"), "{asked}");
        assert!(
            asked.contains("─ notes ─"),
            "the clone is named over the input: {asked}"
        );
        let mut renamed = works();
        renamed.shelves[0].projects[1] = housed("jots", 2, Vec::new());
        clone.listed(renamed);
        let asked = said(&clone);
        assert!(
            asked.contains("─ jots ─"),
            "its name follows the listing: {asked}"
        );
        assert_eq!(press(&mut clone, KeyCode::Esc), Picked::Nothing);
        assert_eq!(lit(&clone), "jots", "Esc goes back to the row");
        press(&mut clone, KeyCode::Enter);
        typed(&mut clone, "fix/notes");
        let branch = Branch::parse("fix/notes").unwrap();
        let done = Done::Worktree(Machine::Local, project("notes", 2).id(), branch);
        let made = Picked::Done {
            done,
            origin: Origin::Views,
        };
        assert_eq!(press(&mut clone, KeyCode::Enter), made);

        let mut unlisted = alone(Unopened::Unlisted("/home/you/notes is missing".to_owned()));
        assert!(tagged(&unlisted, "not listed"), "{:?}", list(&unlisted));
        let why = "notes's worktrees: /home/you/notes is missing";
        assert!(said(&unlisted).contains(why), "{}", said(&unlisted));
        assert!(preview(&unlisted).contains(why), "{}", preview(&unlisted));
        let promised = said(&unlisted).contains("Start a worktree");
        assert!(
            !promised && !preview(&unlisted).contains("starts a worktree"),
            "no start"
        );
        assert_eq!(press(&mut unlisted, KeyCode::Enter), Picked::Nothing);
        assert!(
            !said(&unlisted).contains("─ New worktree ─"),
            "{}",
            said(&unlisted)
        );
    }

    fn with_unopened(mut listing: Listing) -> Listing {
        let folder = |at: &str| projects::Dir::parse(at).unwrap();
        let projects = &mut listing.shelves[0].projects;
        let lune = |it: &str| folder(&format!("/home/you/lune/{it}"));
        set_unopened(
            &mut projects[0],
            Unopened::Listed(vec![lune("old"), lune("spike")]),
        );
        set_unopened(
            &mut projects[2],
            Unopened::Listed(vec![folder("/home/you/web/legacy")]),
        );
        listing
    }

    #[test]
    fn super_j_lists_the_open_worktrees_alone_and_a_project_with_none_open_once() {
        let mut picker = opened(with_unopened(works()));
        let open = [
            "lune › fix",
            "web › api",
            "lune › main",
            "lune › docs",
            "notes",
        ];
        assert_eq!(
            rows(&picker),
            open,
            "no worktree that is not open is listed"
        );
        typed(&mut picker, "spik");
        assert_eq!(
            rows(&picker),
            ["+ spik"],
            "a part of a name not open is n w's row"
        );
        typed(&mut picker, "e");
        assert_eq!(
            rows(&picker),
            ["lune › spike"],
            "a whole folder name not open is that folder"
        );
        let spike = Picked::Add {
            on: Machine::Local,
            project: project("lune", 1),
            folder: directory("/home/you/lune/spike"),
        };
        assert_eq!(
            press(&mut picker, KeyCode::Enter),
            spike,
            "whatever branch spike holds"
        );

        let mut picker = opened(none_open());
        assert_eq!(rows(&picker), open, "notes is one row, not its worktree");
        down_to(&mut picker, "notes");
        assert!(
            list(&picker).1.unwrap().ends_with("none open"),
            "{:?}",
            list(&picker)
        );
        assert!(
            said(&picker).contains("<ENTER> Open a worktree"),
            "{}",
            said(&picker)
        );
        let shown = text(&drawn(&picker), parts().1).join(" ");
        let words = "notes has no worktree open: Enter lists its worktrees not open, as w o does";
        assert!(shown.contains(words), "{shown}");
        assert_eq!(press(&mut picker, KeyCode::Enter), Picked::Nothing);
        assert_eq!(
            rows(&picker),
            ["notes › jots"],
            "Enter lists notes's as o w does"
        );
        assert!(said(&picker).contains("<ENTER> Open"), "{}", said(&picker));
        let opens = Picked::Add {
            on: Machine::Local,
            project: project("notes", 2),
            folder: directory("/home/you/notes/jots"),
        };
        assert_eq!(press(&mut picker, KeyCode::Enter), opens);
    }

    fn none_open() -> Listing {
        let mut listing = with_unopened(works());
        let jots = projects::Dir::parse("/home/you/notes/jots").unwrap();
        set_unopened(
            &mut listing.shelves[0].projects[1],
            Unopened::Listed(vec![jots]),
        );
        listing
    }

    #[test]
    fn esc_in_a_project_with_none_open_goes_back_to_its_row_and_esc_again_closes() {
        let mut picker = opened(none_open());
        down_to(&mut picker, "notes");
        press(&mut picker, KeyCode::Enter);
        typed(&mut picker, "jo");
        assert_eq!(rows(&picker), ["notes › jots"]);
        assert_eq!(press(&mut picker, KeyCode::Esc), Picked::Nothing);
        let open = [
            "lune › fix",
            "web › api",
            "lune › main",
            "lune › docs",
            "notes",
        ];
        assert_eq!(
            rows(&picker),
            open,
            "back on Super j's list, the search let go"
        );
        assert_eq!(lit(&picker), "notes", "on the row Enter was pressed on");
        assert_eq!(press(&mut picker, KeyCode::Esc), Picked::Close);
    }

    #[test]
    fn enter_on_a_project_with_none_open_from_worktree_switch_lists_its_worktrees_and_esc_goes_back()
     {
        let mut picker = palette_on(none_open(), at_fix(Origin::Views));
        typed(&mut picker, "worktree");
        assert_eq!(press(&mut picker, KeyCode::Enter), Picked::Nothing);
        typed(&mut picker, "switch");
        assert_eq!(press(&mut picker, KeyCode::Enter), Picked::Nothing);
        typed(&mut picker, "notes");
        assert_eq!(lit(&picker), "notes");
        assert_eq!(press(&mut picker, KeyCode::Enter), Picked::Nothing);
        assert_eq!(rows(&picker), ["notes › jots"], "w o's list for notes");
        assert_eq!(press(&mut picker, KeyCode::Esc), Picked::Nothing);
        assert_eq!(lit(&picker), "notes", "back on Worktrees, on notes");
    }

    #[test]
    fn backtab_from_scoped_o_w_cycles_jump_pickers_without_mixing_into_commands() {
        let lune = project("lune", 1).id();
        let mut picker = Picker::opening(1, none_open(), (Machine::Local, lune), at_host());
        assert_eq!(rows(&picker), ["lune › old", "lune › spike"]);
        assert_eq!(press(&mut picker, KeyCode::BackTab), Picked::Nothing);
        assert!(said(&picker).contains("─ Machines"), "{}", said(&picker));
        assert_eq!(press(&mut picker, KeyCode::Tab), Picked::Nothing);
        assert_eq!(
            rows(&picker),
            [
                "lune › fix",
                "web › api",
                "lune › main",
                "lune › docs",
                "notes"
            ],
            "cycling away from w o clears its scope and rebuilds all worktrees"
        );
        assert_eq!(press(&mut picker, KeyCode::Esc), Picked::Close);
    }

    #[test]
    fn o_w_lists_the_worktrees_of_its_project_alone_that_are_not_open() {
        let lune = project("lune", 1).id();
        let listing = with_unopened(works());
        let mut picker = Picker::opening(1, listing, (Machine::Local, lune), at_host());
        assert_eq!(rows(&picker), ["lune › old", "lune › spike"]);
        typed(&mut picker, "zzz");
        assert_eq!(
            rows(&picker),
            ["no match for \"zzz\""],
            "no worktree is made of what is typed"
        );
        typed(&mut picker, "#3");
        let unbranched = "names an issue or a pull request";
        assert!(
            !said(&picker).contains(unbranched),
            "no branch is asked for: {}",
            said(&picker)
        );
        let (_, preview) = parts();
        let shown = text(&drawn(&picker), preview).join(" ");
        assert!(
            !shown.contains("type a branch"),
            "o w makes no worktree: {shown}"
        );
        let mut all_open = works();
        set_unopened(
            &mut all_open.shelves[0].projects[2],
            Unopened::Listed(vec![projects::Dir::parse("/home/you/web/legacy").unwrap()]),
        );
        let picker = Picker::opening(2, all_open, (Machine::Local, lune), at_host());
        assert_eq!(rows(&picker), ["every worktree is open"]);
        let mut unlisted = works();
        set_unopened(
            &mut unlisted.shelves[0].projects[0],
            Unopened::Unlisted("not listed yet".to_owned()),
        );
        let picker = Picker::opening(3, unlisted, (Machine::Local, lune), at_host());
        let said = "lune's worktrees: not listed yet";
        assert_eq!(
            rows(&picker),
            [said],
            "a clone not listed yet is not said all open"
        );
        let mut folder = works();
        folder.shelves[0].projects[0] = housed_folder(
            "lune",
            1,
            worktree(fix().worktree, "fix", Some(50), &[5, 3]),
        );
        let picker = Picker::opening(4, folder, (Machine::Local, lune), at_host());
        let said = "lune is a folder, and its own is its one worktree";
        assert_eq!(rows(&picker), [said]);
    }

    #[test]
    fn o_w_lists_no_other_machine_even_one_that_keeps_no_project() {
        let mut listing = machines();
        let old = projects::Dir::parse("/home/you/lune/old").unwrap();
        set_unopened(
            &mut listing.shelves[0].projects[0],
            Unopened::Listed(vec![old]),
        );
        let lune = project("lune", 1).id();
        let picker = Picker::opening(1, listing, (Machine::Local, lune), at_host());
        assert_eq!(rows(&picker), ["lune › old"]);
    }

    fn clicks(picker: &Picker, key: &str) -> (Vec<(String, Option<Pick>)>, Option<Pick>) {
        let over = Rect::new(0, 0, 200, 50);
        let mut buffer = Buffer::empty(over);
        let (drawn, _, _) = picker.draw(
            &mut buffer,
            over,
            now(),
            luned::keys::SingleKeyShortcuts::Enabled,
        );
        assert_eq!(drawn.boxed(), Some(Picker::area(over)));
        let pick = |at| {
            drawn.at(at).map(|hit| match hit {
                Hit::Picker(number, pick) if number == picker.number() => pick,
                hit => panic!("{hit:?} is not the picker's"),
            })
        };
        let (results, _) = parts();
        let lines = (results.y..results.bottom()).zip(text(&buffer, results));
        let rows = lines.filter(|(_, line)| !line.is_empty()).map(|(y, line)| {
            let word = match line.strip_prefix("─ ") {
                Some(rule) => format!("── {}", rule.split(' ').next().unwrap_or("")),
                None => named(&line),
            };
            (word, pick(Position::new(results.x + 2, y)))
        });
        let help = (over.top()..over.bottom()).rev().find_map(|y| {
            let cells = (over.left()..over.right()).map(|x| buffer[(x, y)].symbol());
            let line: String = cells.collect();
            let at = line.find(key)?;
            Some(Position::new(
                u16::try_from(line[..at].chars().count()).ok()?,
                y,
            ))
        });
        let spot = help.and_then(pick);
        (rows.collect(), spot)
    }

    #[test]
    fn a_click_on_a_row_does_what_enter_does_on_it() {
        let mut picker = opened(works());
        let (rows, tab) = clicks(&picker, "<TAB>");
        assert!(
            rows.len() == 5 && rows.iter().all(|(_, pick)| pick.is_some()),
            "{rows:?}"
        );
        let row = |word: &str| {
            let shown = rows.iter().find(|(it, _)| it == word);
            shown.and_then(|(_, pick)| pick.clone()).expect("a row")
        };
        assert_eq!(tab, Some(Pick::Key(KeyEvent::from(KeyCode::Tab))));
        assert_eq!(clicks(&picker, "<↓↑>").1, None);
        let main = go(Machine::Local, main_place());
        assert_eq!(
            picker.click(row("lune › main"), luned::keys::SingleKeyShortcuts::Enabled),
            main
        );
        assert_eq!(
            picker.click(row("lune › fix"), luned::keys::SingleKeyShortcuts::Enabled),
            Picked::Close
        );
        typed(&mut picker, "api");
        assert_eq!(
            picker.click(row("lune › main"), luned::keys::SingleKeyShortcuts::Enabled),
            Picked::Nothing
        );
        press(&mut picker, KeyCode::Backspace);
        press(&mut picker, KeyCode::Backspace);
        press(&mut picker, KeyCode::Backspace);
        assert_eq!(
            picker.click(row("lune › main"), luned::keys::SingleKeyShortcuts::Enabled),
            main
        );
        control(&mut picker, 'r');
        assert_eq!(
            picker.click(row("web › api"), luned::keys::SingleKeyShortcuts::Enabled),
            Picked::Nothing
        );
        let rename = clicks(&picker, "<ENTER>").1;
        assert_eq!(rename, Some(Pick::Key(KeyEvent::from(KeyCode::Enter))));
    }

    #[test]
    fn no_row_is_a_spot_while_a_close_waits_or_asks() {
        let mut picker = opened(works());
        down_to(&mut picker, "lune › main");
        assert!(matches!(
            press(&mut picker, KeyCode::Delete),
            Picked::Plan { .. }
        ));
        let (rows, give_up) = clicks(&picker, "<ESC>");
        assert!(
            rows.len() > 1 && rows.iter().all(|(_, pick)| pick.is_none()),
            "{rows:?}"
        );
        assert_eq!(give_up, Some(Pick::Key(KeyEvent::from(KeyCode::Esc))));
        let terminal = ViewKey::terminal(1).key();
        let (worktree, views) = (main_place().worktree, vec![terminal]);
        let act = Act::Worktree {
            worktree,
            views,
            seen: Vec::new(),
        };
        let busy = Plan::of(act, Ok(&[(terminal, Doing::Busy)]));
        assert_eq!(picker.planned(Ok(busy)), Picked::Nothing);
        let (rows, yes) = clicks(&picker, "<y>");
        assert!(
            rows.len() > 1 && rows.iter().all(|(_, pick)| pick.is_none()),
            "{rows:?}"
        );
        assert_eq!(yes, Some(Pick::Key(KeyEvent::from(KeyCode::Char('y')))));
    }

    #[test]
    fn what_is_typed_narrows_the_list_and_enter_makes_the_worktree_of_a_branch_no_row_matches() {
        let mut shared = works();
        let api_main = worktree(worktree_id(4, 1), "main", Some(10), &[6]);
        shared.shelves[0]
            .projects
            .push(housed("api", 4, vec![api_main]));
        let mut picker = opened(shared);
        typed(&mut picker, "main");
        assert_eq!(rows(&picker), ["lune › main", "api › main"]);
        retyped(&mut picker, "api");
        assert_eq!(rows(&picker), ["web › api", "api › main"]);
        assert_eq!(found(&picker)[0].1, "api");
        assert_eq!(found(&picker)[1].1, "api");
        let mut cased = works();
        cased.shelves[0].projects.push(housed(
            "Ops",
            4,
            vec![
                worktree(worktree_id(4, 1), "Api-v2", Some(90), &[6]),
                worktree(worktree_id(4, 2), "Api", Some(10), &[7]),
            ],
        ));
        cased.shelves[0].projects.push(housed(
            "Api",
            5,
            vec![worktree(worktree_id(5, 1), "main", Some(80), &[8])],
        ));
        let mut cased_picker = opened(cased);
        typed(&mut cased_picker, "ops › api");
        assert_eq!(rows(&cased_picker), ["Ops › Api", "Ops › Api-v2"]);
        retyped(&mut cased_picker, "Api");
        assert_eq!(
            rows(&cased_picker),
            ["Ops › Api", "Ops › Api-v2", "Api › main"]
        );
        assert!(Finder::of("", Typos::None).is_none());

        let mut ranked = works();
        let mut scratch = worktree(worktree_id(4, 1), "scratch", Some(10), &[6]);
        branched(&mut scratch, "fix-old");
        let mut renamed_api = worktree(worktree_id(4, 2), "Api", Some(20), &[7]);
        renamed_api.folder = projects::Dir::parse("/home/you/ops/api").unwrap();
        branched(&mut renamed_api, "api-v2");
        let mut dot = worktree(worktree_id(4, 3), ".Github", Some(15), &[8]);
        dot.folder = projects::Dir::parse("/home/you/ops/.github").unwrap();
        branched(&mut dot, ".github-ci");
        ranked.shelves[0].projects.push(housed(
            "ops",
            4,
            vec![
                worktree(worktree_id(4, 4), "fix-875", Some(50), &[9]),
                scratch,
                renamed_api,
                dot,
            ],
        ));
        let mut ranked_picker = opened(ranked);
        typed(&mut ranked_picker, "fix-");
        assert_eq!(rows(&ranked_picker), ["ops › fix-875", "ops › scratch"]);
        assert_eq!(found(&ranked_picker)[0].1, "fix-");
        assert_eq!(found(&ranked_picker)[1].1, "");
        retyped(&mut ranked_picker, "api");
        assert_eq!(rows(&ranked_picker), ["web › api", "ops › Api"]);
        assert_eq!(found(&ranked_picker)[1].1, "Api");
        retyped(&mut ranked_picker, "ap");
        assert_eq!(rows(&ranked_picker), ["web › api", "ops › Api"]);
        assert_eq!(found(&ranked_picker)[1].1, "Ap");
        retyped(&mut ranked_picker, ".git");
        assert_eq!(rows(&ranked_picker), ["ops › .Github"]);
        assert_eq!(found(&ranked_picker)[0].1, ".Git");

        let mut picker = opened(works());
        typed(&mut picker, "api");
        assert_eq!(rows(&picker), ["web › api"]);
        assert_eq!(found(&picker)[0].1, "api");
        retyped(&mut picker, "lune");
        assert_eq!(rows(&picker), ["lune › fix", "lune › main", "lune › docs"]);
        assert_eq!(lit(&picker), "lune › fix");
        assert!(found(&picker)[0].1.starts_with("lune─"));
        assert_eq!(found(&picker)[1].1, "lune");
        assert_eq!(found(&picker)[2].1, "lune");
        retyped(&mut picker, "zzz");
        let (lines, lit) = list(&picker);
        let new = lines[0].starts_with("▸ + zzz ") && lines[0].ends_with(" new worktree");
        assert!(new, "{lines:?}");
        assert_eq!(lit.as_ref(), lines.first());
        let words = r#"<ENTER> New worktree "zzz" in lune"#;
        assert!(said(&picker).contains(words), "{}", said(&picker));
        let (_, preview) = parts();
        let shown = text(&drawn(&picker), preview).join(" ");
        assert!(
            shown.contains("the worktree of branch zzz in lune, as w n does"),
            "{shown}"
        );
        let branch = Branch::parse("zzz").unwrap();
        let lune = project("lune", 1).id();
        let done = Done::Worktree(Machine::Local, lune, branch);
        let made = Picked::Done {
            done,
            origin: Origin::Views,
        };
        assert_eq!(press(&mut picker, KeyCode::Enter), made);
        typed(&mut picker, "#3");
        assert_eq!(list(&picker).0, [r#"no match for "zzz#3""#]);
        let numbered = "zzz#3 names an issue or a pull request: paste its link";
        assert!(said(&picker).contains(numbered), "{}", said(&picker));
        let shown = text(&drawn(&picker), preview).join(" ");
        assert!(
            shown.contains("type a branch to make its worktree"),
            "{shown}"
        );
        assert_eq!(press(&mut picker, KeyCode::Enter), Picked::Nothing);

        let mut folder = works();
        folder.shelves[0].projects[0] = housed_folder(
            "lune",
            1,
            worktree(fix().worktree, "fix", Some(50), &[5, 3]),
        );
        let mut picker = opened(folder);
        typed(&mut picker, "zzz");
        assert_eq!(list(&picker).0, [r#"no match for "zzz""#]);
        let refused = projects::folder_has_one_worktree("lune");
        assert!(said(&picker).contains(&refused), "{}", said(&picker));
        let shown = text(&drawn(&picker), preview).join(" ");
        assert!(
            !shown.contains("type a branch"),
            "a folder makes no worktree: {shown}"
        );
        assert_eq!(press(&mut picker, KeyCode::Enter), Picked::Nothing);

        let mut picker = opened(Listing {
            shown: None,
            ..works()
        });
        typed(&mut picker, "zzz");
        assert_eq!(list(&picker).0, [r#"no match for "zzz""#]);
        assert_eq!(press(&mut picker, KeyCode::Enter), Picked::Nothing);

        let titled = |picker: &Picker, title: &str| {
            let buffer = drawn(picker);
            let (results, _) = parts();
            let rule = Rect::new(results.x - 1, results.y - 1, results.width + 2, 1);
            text(&buffer, rule)[0].starts_with(&format!("╭─ {title} ─"))
        };
        assert!(titled(&picker, "Worktrees"));
        press(&mut picker, KeyCode::Tab);
        assert!(titled(&picker, "Agents"));
        assert_eq!(press(&mut picker, KeyCode::Enter), Picked::Nothing);
        press(&mut picker, KeyCode::Tab);
        assert!(titled(&picker, "Projects"));
        let zzz = Picked::New {
            on: Machine::Local,
            folder: NewFolder::parse("zzz").unwrap(),
        };
        assert_eq!(press(&mut picker, KeyCode::Enter), zzz);
        for title in [
            "Agents",
            "Worktrees",
            "Machines",
            "History · All",
            "Projects",
        ] {
            press(&mut picker, KeyCode::BackTab);
            assert!(titled(&picker, title), "{title}");
        }
    }

    #[test]
    fn del_on_a_worktree_plans_its_close_as_d_d_does() {
        let mut picker = opened(works());
        assert_eq!(lit(&picker), "web › api");
        let session = api().project.listed().clone();
        let scope = close::Scope::Worktree(api().worktree);
        let planning = Picked::Plan {
            on: Machine::Local,
            session,
            scope,
        };
        assert_eq!(press(&mut picker, KeyCode::Delete), planning);
        let terminal = ViewKey::terminal(4).key();
        let (worktree, views) = (api().worktree, vec![terminal]);
        let act = Act::Worktree {
            worktree,
            views,
            seen: Vec::new(),
        };
        let plan = || Plan::of(act.clone(), Ok(&[(terminal, Doing::Busy)]));
        assert_eq!(picker.planned(Ok(plan())), Picked::Nothing);
        let asks = "Close the worktree? 1 agent, 1 busy";
        assert!(said(&picker).contains(asks), "{}", said(&picker));
        assert_eq!(press(&mut picker, KeyCode::Char('y')), planning);
        assert_eq!(
            picker.planned(Ok(plan())),
            Picked::Act {
                on: Machine::Local,
                act
            }
        );
        assert_eq!(
            picker.asks(),
            [] as [Ask; 0],
            "the host closes it, as it closes a view"
        );

        let gone = "worktree 31 is no longer listed";
        assert_eq!(press(&mut picker, KeyCode::Delete), planning);
        assert_eq!(picker.planned(Err(gone.to_owned())), Picked::Nothing);
        assert!(said(&picker).contains(gone), "{}", said(&picker));

        down_to(&mut picker, "notes");
        press(&mut picker, KeyCode::Delete);
        assert!(
            said(&picker).contains("notes holds no worktree to close"),
            "{}",
            said(&picker)
        );
    }

    fn renamed(on: Machine, rename: menu::Rename) -> Picked {
        Picked::Done {
            done: Done::Rename(on, rename),
            origin: Origin::Views,
        }
    }

    #[test]
    fn ctrl_r_renames_the_highlighted_worktree_or_empty_project_in_the_chain() {
        let mut picker = opened(works());
        control(&mut picker, 'r');
        let asked = said(&picker);
        assert!(asked.contains("─ Rename ─"), "{asked}");
        assert!(
            asked.contains("its new name; with none, it goes back"),
            "{asked}"
        );
        assert_eq!(press(&mut picker, KeyCode::Esc), Picked::Nothing);
        assert_eq!(lit(&picker), "web › api", "Esc goes back to the list");

        press(&mut picker, KeyCode::Up);
        control(&mut picker, 'r');
        let mut renamed_fix = works();
        let relisted = &mut worktrees_mut(&mut renamed_fix.shelves[0].projects[0])[1];
        relisted.named = sidebar::Named::of(non_empty("fixed"), None);
        picker.listed(renamed_fix);
        typed(&mut picker, "patch");
        let input = drawn(&picker);
        let rule = text(&input, Rect::new(0, 0, 200, 50)).join(" ");
        assert!(
            rule.contains("─ fixed ─"),
            "the box names the worktree as listed: {rule}"
        );
        let patch = Some(Name::parse("patch").unwrap());
        let fixed = menu::Rename::Worktree(fix().worktree, patch);
        assert_eq!(
            press(&mut picker, KeyCode::Enter),
            renamed(Machine::Local, fixed)
        );
        assert!(
            picker.asks().is_empty(),
            "the sidebar asks luned, not the picker"
        );

        down_to(&mut picker, "notes");
        control(&mut picker, 'r');
        assert!(said(&picker).contains("its new name"), "{}", said(&picker));
        assert!(
            !said(&picker).contains("with none"),
            "a project keeps a name"
        );
        typed(&mut picker, "jots/old");
        assert_eq!(press(&mut picker, KeyCode::Enter), Picked::Nothing);
        assert!(
            said(&picker).contains("names no project"),
            "{}",
            said(&picker)
        );
        for _ in "jots/old".chars() {
            press(&mut picker, KeyCode::Backspace);
        }
        assert_eq!(press(&mut picker, KeyCode::Enter), Picked::Nothing);
        assert!(
            said(&picker).contains("a project keeps a name"),
            "{}",
            said(&picker)
        );
        typed(&mut picker, "jots");
        let jots = ProjectName::parse("jots").unwrap();
        let jots = menu::Rename::Project(project("notes", 2).id(), jots);
        assert_eq!(
            press(&mut picker, KeyCode::Enter),
            renamed(Machine::Local, jots)
        );
    }

    #[test]
    fn a_worktree_renamed_from_its_row_or_the_palette_reads_the_same_names_the_same_way() {
        let from_row = |to: &str| {
            let mut picker = opened(works());
            press(&mut picker, KeyCode::Up);
            assert_eq!(lit(&picker), "lune › fix");
            control(&mut picker, 'r');
            typed(&mut picker, to);
            (press(&mut picker, KeyCode::Enter), picker)
        };
        let from_palette = |to: &str| {
            let mut picker = palette(Origin::Views);
            typed(&mut picker, "worktree");
            assert_eq!(press(&mut picker, KeyCode::Enter), Picked::Nothing);
            typed(&mut picker, "rename");
            assert_eq!(keyed_action(&picker).0, "Rename…");
            press(&mut picker, KeyCode::Enter);
            typed(&mut picker, to);
            (press(&mut picker, KeyCode::Enter), picker)
        };
        let named = |to: &str| Some(Name::parse(to).unwrap());
        let long = "x".repeat(projects::NAME_CHARS_MAX + 1);
        let cases = [
            ("", Some(None)),
            ("fix", Some(named("fix"))),
            ("fixed", Some(named("fixed"))),
            (long.as_str(), None),
        ];
        for (to, outcome) in cases {
            let ((row, row_picker), (palette, palette_picker)) = (from_row(to), from_palette(to));
            assert_eq!(row, palette, "{to:?}");
            let Some(name) = outcome else {
                assert_eq!(row, Picked::Nothing, "{to:?}");
                let why = format!("longer than {}", projects::NAME_CHARS_MAX);
                assert!(said(&row_picker).contains(&why), "{}", said(&row_picker));
                assert!(
                    said(&palette_picker).contains(&why),
                    "{}",
                    said(&palette_picker)
                );
                continue;
            };
            let rename = menu::Rename::Worktree(fix().worktree, name);
            assert_eq!(row, renamed(Machine::Local, rename), "{to:?}");
        }
    }

    fn machines() -> Listing {
        let mut far = shelved(
            Machine::Remote("far".parse().unwrap()),
            vec![housed(
                "old",
                5,
                vec![worktree(worktree_id(5, 1), "stale", Some(10), &[7])],
            )],
        );
        far.reach = MachineReach::unreached(UnreachedReason::Unreachable, "", None);
        let gateway = worktree(worktree_id(4, 1), "gateway", Some(60), &[6]);
        let shelves = vec![
            shelved(Machine::Local, vec![lune()]),
            shelved(nixos(), vec![housed("api", 4, vec![gateway])]),
            far,
            shelved(Machine::Remote("mini".parse().unwrap()), Vec::new()),
        ];
        let mini = ("mini".parse().unwrap(), Runs::default());
        let remotes = vec![("nixos".parse().unwrap(), Runs::default()), mini];
        let (shown, this) = (Some((Machine::Local, fix())), "desk".to_owned());
        Listing {
            shown,
            remotes,
            shelves,
            this,
            ..Listing::default()
        }
    }

    #[test]
    fn every_machine_s_worktrees_are_listed_an_unreachable_one_s_greyed() {
        let mut listing = machines();
        branched(
            &mut worktrees_mut(&mut listing.shelves[2].projects[0])[0],
            "relics",
        );
        let mut picker = opened(listing);
        let shown = [
            "api › gateway",
            "lune › fix",
            "lune › main",
            "old › stale",
            "lune › docs",
            "mini",
        ];
        assert_eq!(rows(&picker), shown);
        let (lines, _) = list(&picker);
        let stale: Vec<&str> = lines[3].split_whitespace().collect();
        assert_eq!([lines[0].as_str()], ["▸ api › gateway"], "no machine tag");
        assert_eq!(stale, ["old", "›", "stale", "relics"], "no machine tag");
        assert!(lines[5].ends_with("no projects"), "{lines:?}");
        let buffer = drawn(&picker);
        let (results, _) = parts();
        let shown = text(&buffer, results);
        let quiet = |row: &str| {
            let y = shown
                .iter()
                .position(|line| line.starts_with(row))
                .expect("a row");
            let y = results.y + u16::try_from(y).unwrap();
            let cell = &buffer[(
                results.x + u16::try_from(moonlight::SELECTION_GUTTER).unwrap(),
                y,
            )];
            !cell.modifier.contains(Modifier::BOLD) && !cell.modifier.contains(Modifier::DIM)
        };
        assert!(quiet("old › stale"));
        assert!(!quiet("lune › main"));
        let at = shown
            .iter()
            .position(|line| line.starts_with("old › stale"))
            .expect("a row");
        let last = buffer[(results.right() - 2, results.y + u16::try_from(at).unwrap())].clone();
        assert_eq!(last.symbol(), "s", "stale's branch ends its row");
        assert!(
            !last.modifier.contains(Modifier::DIM),
            "away branch uses moonlight tokens instead of Modifier::DIM"
        );
        moonlight::assert_buffer_contrast(&buffer, "picker away worktree rows");
        assert_eq!(lit(&picker), "api › gateway");
        assert!(
            said(&picker).contains("<ENTER> Go on nixos"),
            "{}",
            said(&picker)
        );
        let gateway = place("api", 4, 1);
        assert_eq!(
            press(&mut picker, KeyCode::Enter),
            go(nixos(), gateway.clone())
        );
        let session = gateway.project.listed().clone();
        let scope = close::Scope::Worktree(gateway.worktree);
        let planning = Picked::Plan {
            on: nixos(),
            session,
            scope,
        };
        assert_eq!(press(&mut picker, KeyCode::Delete), planning);
        press(&mut picker, KeyCode::Esc);
        control(&mut picker, 'r');
        assert!(
            said(&picker).contains("─ gateway on nixos ─"),
            "{}",
            said(&picker)
        );
        typed(&mut picker, "gw");
        let gw = menu::Rename::Worktree(gateway.worktree, Some(Name::parse("gw").unwrap()));
        assert_eq!(press(&mut picker, KeyCode::Enter), renamed(nixos(), gw));

        down_to(&mut picker, "old › stale");
        let far = Machine::Remote("far".parse().unwrap());
        assert_eq!(
            press(&mut picker, KeyCode::Enter),
            go(far.clone(), place("old", 5, 1))
        );
        let stale = place("old", 5, 1);
        let scope = close::Scope::Worktree(stale.worktree);
        let planning = Picked::Plan {
            on: far,
            session: stale.project.listed().clone(),
            scope,
        };
        assert_eq!(
            press(&mut picker, KeyCode::Delete),
            planning,
            "the sidebar says it is away"
        );
        press(&mut picker, KeyCode::Esc);
        down_to(&mut picker, "mini");
        assert!(
            said(&picker).contains("mini keeps no project"),
            "{}",
            said(&picker)
        );
        assert_eq!(press(&mut picker, KeyCode::Enter), Picked::Nothing);

        typed(&mut picker, "a");
        assert!(
            !rows(&picker).contains(&"mini".to_owned()),
            "{:?}",
            rows(&picker)
        );
    }

    #[test]
    fn a_worktree_is_found_by_the_title_of_its_flow_and_keeps_its_name() {
        let mut listing = works();
        let shipping = &mut worktrees_mut(&mut listing.shelves[0].projects[0])[2];
        shipping.flow_title = FlowTitle::folded("Cache proofs between runs");
        let mut picker = opened(listing);
        typed(&mut picker, "proofs");
        assert_eq!(rows(&picker)[0], "lune › docs");
    }

    #[test]
    fn ambiguous_worktrees_and_clones_name_their_machine_and_filter_on_it() {
        let mac = Machine::Remote("mac".parse().unwrap());
        let old = projects::Dir::parse("/home/you/notes/old").unwrap();
        let mut local_notes = housed("notes", 2, Vec::new());
        set_unopened(&mut local_notes, Unopened::Listed(vec![old.clone()]));
        let mut mac_notes = housed("notes", 20, Vec::new());
        set_unopened(&mut mac_notes, Unopened::Listed(vec![old]));
        let local_lune = housed(
            "lune",
            1,
            vec![
                worktree(worktree_id(1, 1), "main", Some(30), &[1]),
                worktree(worktree_id(1, 2), "docs", Some(10), &[2]),
            ],
        );
        let mac_lune = housed(
            "lune",
            10,
            vec![worktree(worktree_id(10, 1), "main", Some(20), &[3])],
        );
        let solo = housed("solo", 30, Vec::new());
        let listing = Listing {
            this: "here".to_owned(),
            remotes: vec![("mac".parse().unwrap(), Runs::default())],
            shelves: vec![
                shelved(
                    Machine::Local,
                    vec![local_lune.clone(), local_notes.clone()],
                ),
                shelved(mac, vec![mac_lune, mac_notes, solo]),
            ],
            ..Listing::default()
        };
        let mut picker = opened(listing);
        assert_eq!(
            rows(&picker),
            [
                "here › lune › main",
                "mac › lune › main",
                "lune › docs",
                "here › notes",
                "mac › notes",
                "solo",
            ]
        );
        let (lines, _) = list(&picker);
        assert!(
            lines[4].starts_with("mac › notes") && !lines[4].contains("mac  none open"),
            "an ambiguous clone does not repeat its machine on the right: {:?}",
            lines[4]
        );
        assert!(
            lines[5].contains("mac  no worktree"),
            "a unique clone keeps its machine tag on the right: {:?}",
            lines[5]
        );

        typed(&mut picker, "mac");
        assert_eq!(rows(&picker), ["mac › lune › main", "mac › notes"]);
        let hits: Vec<String> = found(&picker).into_iter().map(|(_, hit)| hit).collect();
        assert_eq!(
            hits,
            ["mac", "mac"],
            "highlighting covers the machine name when it is shown"
        );

        retyped(&mut picker, "main");
        assert_eq!(rows(&picker), ["here › lune › main", "mac › lune › main"]);
        let hits: Vec<String> = found(&picker).into_iter().map(|(_, hit)| hit).collect();
        assert_eq!(hits, ["main", "main"]);

        retyped(&mut picker, "");
        down_to(&mut picker, "here › notes");
        assert_eq!(press(&mut picker, KeyCode::Enter), Picked::Nothing);
        assert_eq!(
            rows(&picker),
            ["notes › old"],
            "the scoped list stays unchanged"
        );

        let one_machine = Listing {
            this: "here".to_owned(),
            shelves: vec![shelved(Machine::Local, vec![local_lune, local_notes])],
            ..Listing::default()
        };
        let single = opened(one_machine);
        assert_eq!(rows(&single), ["lune › main", "lune › docs", "notes"]);
    }

    #[test]
    fn narrow_picker_drops_ambiguous_row_details_before_cutting_its_label() {
        let mac = Machine::Remote("mac".parse().unwrap());
        let mut here_main = worktree(worktree_id(1, 1), "main", Some(30), &[1]);
        branched(&mut here_main, "feature/very-long-branch");
        let mut mac_main = worktree(worktree_id(10, 1), "main", Some(20), &[2]);
        branched(&mut mac_main, "feature/very-long-branch");
        let listing = Listing {
            this: "here".to_owned(),
            remotes: vec![("mac".parse().unwrap(), Runs::default())],
            shelves: vec![
                shelved(
                    Machine::Local,
                    vec![
                        housed("lune", 1, vec![here_main]),
                        housed("notes", 2, Vec::new()),
                    ],
                ),
                shelved(
                    mac,
                    vec![
                        housed("lune", 10, vec![mac_main]),
                        housed("notes", 20, Vec::new()),
                    ],
                ),
            ],
            ..Listing::default()
        };
        let picker = opened(listing);

        let over = Rect::new(0, 0, 24, 30);
        let mut buffer = Buffer::empty(over);
        picker.draw(
            &mut buffer,
            over,
            now(),
            luned::keys::SingleKeyShortcuts::Enabled,
        );
        let area = Picker::area(over);
        let inner = |rect: Rect| Rect::new(rect.x + 1, rect.y + 1, rect.width - 2, rect.height - 2);
        let results = inner(Layout::of(inner(area)).results.unwrap());
        assert_eq!(results.width, 20);
        let lines: Vec<String> = text(&buffer, results)
            .into_iter()
            .filter(|line| !line.is_empty())
            .collect();
        assert_eq!(
            lines,
            [
                "▸ here › lune › ma…",
                "mac › lune › main",
                "here › notes",
                "mac › notes",
            ],
            "details drop before any part of machine › project › worktree is cut"
        );
    }

    #[test]
    fn ambiguous_away_clones_shown_worktrees_and_same_machine_duplicates() {
        let mac = Machine::Remote("mac".parse().unwrap());
        let mut here_main = worktree(worktree_id(1, 1), "main", Some(30), &[1]);
        branched(&mut here_main, "feature/very-long-branch");
        let here_lune = housed(
            "lune",
            1,
            vec![
                here_main,
                worktree(worktree_id(1, 2), "dup", Some(15), &[3]),
                worktree(worktree_id(1, 3), "dup", Some(14), &[4]),
            ],
        );
        let shown_place = here_lune.place(worktree_id(1, 1));
        let mut mac_shelf = shelved(
            mac,
            vec![
                housed(
                    "lune",
                    10,
                    vec![worktree(worktree_id(10, 1), "main", Some(20), &[2])],
                ),
                housed("notes", 20, Vec::new()),
            ],
        );
        mac_shelf.reach = MachineReach::unreached(UnreachedReason::Unreachable, "", None);
        let listing = Listing {
            this: "here".to_owned(),
            shown: Some((Machine::Local, shown_place)),
            remotes: vec![("mac".parse().unwrap(), Runs::default())],
            shelves: vec![
                shelved(
                    Machine::Local,
                    vec![here_lune, housed("notes", 2, Vec::new())],
                ),
                mac_shelf,
            ],
            ..Listing::default()
        };
        let picker = opened(listing);

        assert_eq!(
            rows(&picker),
            [
                "here › lune › main",
                "mac › lune › main",
                "lune › dup",
                "lune › dup",
                "here › notes",
                "mac › notes",
            ],
            "same-machine duplicates stay unprefixed while cross-machine collisions name their machine"
        );

        let line_at = |index: usize, width: usize| -> String {
            let wall = now();
            picker
                .row_line(
                    &picker.worktrees.rows[index],
                    width,
                    SpinnerFrame::at(wall),
                    wall,
                )
                .to_string()
                .trim()
                .to_owned()
        };

        assert_eq!(
            line_at(5, 42).split_whitespace().collect::<Vec<_>>(),
            ["mac", "›", "notes", "unreachable", "no", "worktree"],
            "ambiguous away clone keeps status and clone tag without repeating machine"
        );
        assert_eq!(
            line_at(5, 30).split_whitespace().collect::<Vec<_>>(),
            ["mac", "›", "notes", "unreachable"],
            "clone tag drops before away status"
        );
        assert_eq!(
            line_at(5, 20),
            "mac › notes",
            "away status drops before cutting the label"
        );

        assert_eq!(
            line_at(0, 27),
            "here › lune › main ─ here",
            "currently-shown ambiguous worktree drops its branch before cutting its label"
        );
    }

    #[test]
    fn the_preview_shows_the_terminal_lune_is_on_else_the_worktree_s_first() {
        let mut picker = opened(works());
        let peek = |project: ProjectId, view| Ask::Peek {
            on: Machine::Local,
            project,
            asked: Some(terminal_key(view)),
        };
        let due = picker.due().unwrap();
        picker.ticked(due.checked_sub(Duration::from_millis(1)).unwrap());
        assert_eq!(picker.asks(), [] as [Ask; 0]);
        picker.ticked(due);
        let web = api().project.id();
        assert_eq!(picker.asks(), [peek(web, 4)]);
        assert_eq!(picker.due(), None);
        press(&mut picker, KeyCode::Up);
        picker.ticked(picker.due().unwrap());
        let lune = fix().project.id();
        assert_eq!(picker.asks(), [peek(lune, 3)]);
        press(&mut picker, KeyCode::Down);
        press(&mut picker, KeyCode::Down);
        picker.ticked(picker.due().unwrap());
        assert_eq!(picker.asks(), [peek(lune, 1)]);
        press(&mut picker, KeyCode::Down);
        assert_eq!(picker.due(), None);
        let (_, preview) = parts();
        let shown = text(&drawn(&picker), preview);
        assert_eq!(
            shown[..3],
            ["/home/you/docs", "", "it holds no terminal to look at"]
        );
    }

    #[test]
    fn the_preview_shows_the_last_lines_of_the_screen_inside_its_box() {
        let mut picker = opened(works());
        let dumped = (1..=40)
            .map(|n| format!("\x1b[mline {n}"))
            .collect::<Vec<_>>()
            .join("\r\n");
        let peek = Ok((4, dump(20, 45, &format!("{dumped}\r\n\r\n\r\n"))));
        let (project, asked) = (api().project.id(), Some(terminal_key(4)));
        picker.heard(Heard::Peek {
            on: Machine::Local,
            project,
            asked,
            peek,
        });
        let buffer = drawn(&picker);
        let area = Picker::area(Rect::new(0, 0, 200, 50));
        assert_eq!((area.x, area.y, area.width, area.height), (40, 10, 120, 30));
        assert_eq!(buffer[(area.x, area.y)].symbol(), "╭");
        assert_eq!(buffer[(area.right() - 1, area.bottom() - 1)].symbol(), "╯");
        let (_, preview) = parts();
        let lines = text(&buffer, preview);
        assert_eq!(lines[0], "/home/you/api");
        let rule = text(
            &buffer,
            Rect {
                y: preview.y - 1,
                height: 1,
                ..preview
            },
        );
        assert!(rule[0].starts_with("─ web › api ─") && rule[0].ends_with(" 1 terminal ─"));
        assert_eq!(lines.last().map(String::as_str), Some("line 40"));
        assert_eq!(lines[2], format!("line {}", 40 - (lines.len() - 3)));
        for y in preview.y..preview.bottom() {
            assert_eq!(buffer[(preview.x - 1, y)].symbol(), "│");
            assert_eq!(buffer[(preview.right(), y)].symbol(), "│");
        }
    }

    #[test]
    fn a_preview_keeps_only_the_last_rows_its_screen_uses() {
        let dumped = (1..=300)
            .map(|n| format!("line {n}"))
            .collect::<Vec<_>>()
            .join("\r\n");
        let peek = Peek::of(&dump(10, 400, &format!("\r\n{dumped}\r\n\r\n")));
        let Peek::Ready { shot } = peek else {
            panic!("the dump is read: {peek:?}");
        };
        assert_eq!(shot.rows.len(), PEEK_LINES_MAX);
        let area = Rect::new(0, 0, 10, 1);
        let mut buffer = Buffer::empty(area);
        shot.show_top(&mut buffer, area);
        let row: String = (0..8).map(|x| buffer[(x, 0)].symbol()).collect();
        assert_eq!(row, format!("line {}", 300 - PEEK_LINES_MAX + 1));
        shot.show_bottom(&mut buffer, area);
        let row: String = (0..8).map(|x| buffer[(x, 0)].symbol()).collect();
        assert_eq!(row, "line 300");
    }

    #[test]
    fn a_screen_that_shows_nothing_is_a_blank_peek() {
        let peek = Peek::of(&dump(10, 3, "\r\n  \r\n"));
        assert!(matches!(peek, Peek::Blank), "{peek:?}");
    }

    #[test]
    fn a_listing_whose_lines_show_nothing_is_empty() {
        for listed in ["", "\x1b[0m\n\x1b[31m\n"] {
            let contents = Contents::of(listed);
            assert!(matches!(contents, Contents::Empty), "{contents:?}");
        }
    }

    #[test]
    fn a_preview_is_as_wide_as_the_terminal_whose_dump_steps_over_blanks() {
        let peek = Peek::of(&dump(12, 2, "x\x1b[10Cy"));
        let Peek::Ready { shot } = peek else {
            panic!("the dump is read: {peek:?}");
        };
        let area = Rect::new(0, 0, 12, 2);
        let mut buffer = Buffer::empty(area);
        shot.show_top(&mut buffer, area);
        let row: String = (0..12).map(|x| buffer[(x, 0)].symbol()).collect();
        assert_eq!(row, format!("x{}y", " ".repeat(10)));
    }

    #[test]
    fn the_preview_of_another_machine_s_worktree_is_its_screen_there() {
        let mut picker = opened(machines());
        picker.ticked(picker.due().unwrap());
        let project = place("api", 4, 1).project.id();
        let asked = Some(terminal_key(6));
        assert_eq!(
            picker.asks(),
            [Ask::Peek {
                on: nixos(),
                project,
                asked
            }]
        );
        let peek = |on, project, screen: &str| {
            let peek = Ok((6, dump(20, 4, screen)));
            Heard::Peek {
                on,
                project,
                asked,
                peek,
            }
        };
        let shown = |picker: &Picker| text(&drawn(picker), parts().1);
        picker.heard(peek(Machine::Local, project, "here"));
        assert_eq!(
            shown(&picker)[..3],
            ["nixos · /home/you/gateway", "", "reading…"]
        );
        picker.heard(peek(nixos(), project, "there"));
        assert_eq!(
            shown(&picker)[..3],
            ["nixos · /home/you/gateway", "", "there"]
        );
    }

    #[test]
    fn a_preview_that_failed_is_asked_for_again_as_the_highlight_comes_back() {
        let mut picker = opened(works());
        picker.ticked(picker.due().unwrap());
        let (project, asked) = (api().project.id(), Some(terminal_key(4)));
        let peek = || Ask::Peek {
            on: Machine::Local,
            project,
            asked,
        };
        assert_eq!(picker.asks(), [peek()]);
        let failed = Err("lune-mux did not answer".to_owned());
        let on = Machine::Local;
        picker.heard(Heard::Peek {
            on,
            project,
            asked,
            peek: failed,
        });
        assert_eq!(picker.due(), None);
        press(&mut picker, KeyCode::Down);
        press(&mut picker, KeyCode::Up);
        picker.ticked(picker.due().unwrap());
        assert_eq!(picker.asks(), [peek()]);

        let path = || directory("/home/you/lune");
        let super_o = KeyEvent::new(KeyCode::Char('o'), KeyModifiers::SUPER);
        picker.key(&super_o, luned::keys::SingleKeyShortcuts::Enabled);
        picker.heard(heard_here(Ok(vec![repository("/home/you/lune")])));
        picker.ticked(picker.due().unwrap());
        let list = || Ask::List {
            on: Machine::Local,
            path: path(),
        };
        assert_eq!(
            picker.asks(),
            [
                Ask::GitHubRepositories {
                    on: Machine::Local,
                    ask: 1,
                },
                list(),
            ]
        );
        let failed = Err("Permission denied".to_owned());
        picker.heard(Heard::Listed {
            on: Machine::Local,
            path: path(),
            listed: failed,
        });
        assert_eq!(picker.due(), None);
        picker.key(
            &KeyEvent::new(KeyCode::Char('j'), KeyModifiers::SUPER),
            luned::keys::SingleKeyShortcuts::Enabled,
        );
        picker.key(&super_o, luned::keys::SingleKeyShortcuts::Enabled);
        picker.ticked(picker.due().unwrap());
        assert_eq!(picker.asks(), [list()]);
    }

    #[test]
    fn the_keys_that_open_each_list_go_to_it_and_ctrl_j_goes_to_none() {
        let none = Listing::default();
        let mut picker = Picker::open(1, List::Agents, none, Machine::Local, at_host());
        control(&mut picker, 'j');
        assert_eq!(
            picker.mode.list(),
            List::Agents,
            "Ctrl j is the views' Down"
        );
        picker.key(
            &KeyEvent::new(KeyCode::Char('j'), KeyModifiers::SUPER),
            luned::keys::SingleKeyShortcuts::Enabled,
        );
        assert_eq!(picker.mode.list(), List::Worktrees);
        control(&mut picker, 'd');
        assert_eq!(
            picker.mode.list(),
            List::Worktrees,
            "Ctrl d is the terminal's"
        );
        picker.key(
            &KeyEvent::new(KeyCode::Char('o'), KeyModifiers::SUPER),
            luned::keys::SingleKeyShortcuts::Enabled,
        );
        assert_eq!(picker.mode.list(), List::Projects);
        control(&mut picker, 'b');
        assert_eq!(picker.mode.list(), List::Agents);
        assert_eq!(picker.term.as_str(), "", "no key typed into the search");
    }

    #[test]
    fn del_on_an_agent_asks_before_ending_it_at_work_and_goes_ahead_on_yes_to_the_same_plan() {
        let listing = Listing {
            local: agents(vec![seated("c", 30, 4, "fold", Mark::Idle)]),
            ..Listing::default()
        };
        let mut picker = Picker::open(1, List::Agents, listing, Machine::Local, at_host());
        picker.asks();
        let c = listed("c", 30);
        let scope = close::Scope::View(ViewKey::terminal(4));
        let planning = Picked::Plan {
            on: Machine::Local,
            session: c.clone(),
            scope,
        };
        let act = || Act::View(ViewKey::terminal(4));
        let plan = |doing: Doing| Plan::of(act(), Ok(&[(ViewKey::terminal(4).key(), doing)]));
        assert_eq!(press(&mut picker, KeyCode::Delete), planning);
        assert_eq!(picker.planned(Ok(plan(Doing::Busy))), Picked::Nothing);
        let asks = |picker: &Picker| said(picker).contains("Close the view? 1 agent, 1 busy");
        assert!(asks(&picker));
        assert_eq!(press(&mut picker, KeyCode::Char('n')), Picked::Nothing);
        assert!(!asks(&picker));

        press(&mut picker, KeyCode::Delete);
        picker.planned(Ok(plan(Doing::Busy)));
        assert_eq!(press(&mut picker, KeyCode::Char('y')), planning);
        assert_eq!(picker.planned(Ok(plan(Doing::Waiting))), Picked::Nothing);
        assert_eq!(press(&mut picker, KeyCode::Char('y')), planning);
        let ended = Picked::Act {
            on: Machine::Local,
            act: act(),
        };
        assert_eq!(picker.planned(Ok(plan(Doing::Waiting))), ended);

        assert_eq!(press(&mut picker, KeyCode::Delete), planning);
        assert_eq!(picker.planned(Ok(plan(Doing::Idle))), ended);
    }

    #[test]
    fn del_on_an_agent_plans_closing_its_view_and_asks_nothing_of_another_thread() {
        let listing = Listing {
            local: agents(vec![seated("c", 30, 4, "fold", Mark::Idle)]),
            ..Listing::default()
        };
        let mut picker = Picker::open(1, List::Agents, listing, Machine::Local, at_host());
        picker.asks();
        let scope = close::Scope::View(ViewKey::terminal(4));
        let plan = Picked::Plan {
            on: Machine::Local,
            session: listed("c", 30),
            scope,
        };
        assert_eq!(press(&mut picker, KeyCode::Delete), plan);
        assert_eq!(picker.asks(), []);
    }

    #[test]
    fn agents_named_alike_are_told_apart_and_yours_is_pinned_over_them() {
        let place = ViewPlace::new(self::place("work", 20, 1), ViewKey::terminal(9));
        let listing = Listing {
            here: Some(Here::View {
                on: Machine::Local,
                place,
            }),
            local: agents(vec![
                seated("work", 20, 9, "mine", Mark::Busy),
                seated("work", 20, 1, "fix", Mark::Waiting),
                seated("work", 20, 2, "fix", Mark::Idle),
                seated("work", 20, 3, "docs", Mark::Idle),
                seated("review", 10, 4, "docs", Mark::Idle),
            ]),
            ..Listing::default()
        };
        let mut picker = Picker::open(1, List::Agents, listing, Machine::Local, at_host());
        let (lines, lit) = list(&picker);
        assert!(
            lines[0].starts_with("mine ─") && lines[0].ends_with("─ here"),
            "{lines:?}"
        );
        let name = |line: &String| {
            let rest: String = without_selection_marker(line).chars().skip(2).collect();
            rest.split("  ").next().unwrap_or("").to_owned()
        };
        let named: Vec<String> = lines[1..].iter().map(name).collect();
        assert_eq!(
            named,
            ["fix:1", "fix:2", "docs (work:3)", "docs (review:4)"]
        );
        assert!(lit.is_some_and(|lit| lit.contains("fix:1")));
        typed(&mut picker, "review");
        let rows = found(&picker);
        assert_eq!(rows.len(), 2, "{rows:?}");
        let (line, lit) = &rows[1];
        assert!(
            line.contains("docs (review:4)") && lit == "review",
            "{rows:?}"
        );
    }

    #[test]
    fn a_search_weighs_an_agent_by_its_name_or_its_directory_whichever_fits_best() {
        let at = |view, label, dir: &str| Seated {
            dir: dir.to_owned(),
            ..seated("work", 20, view, label, Mark::Idle)
        };
        let listing = Listing {
            local: agents(vec![
                at(1, "Zero-length lines in jobs", "src/mux"),
                at(2, "fix", "src/mux"),
                at(3, "mux panics", "misc/lune"),
                at(4, "docs", "lune/main"),
            ]),
            ..Listing::default()
        };
        let mut picker = Picker::open(1, List::Agents, listing, Machine::Local, at_host());
        typed(&mut picker, "mux");
        let rows = found(&picker);
        let shown = [
            ("mux panics", "mux"),
            ("Zero-length lines in jobs", ""),
            ("fix", ""),
        ];
        assert_eq!(rows.len(), shown.len(), "{rows:?}");
        for ((line, lit), (label, lights)) in rows.iter().zip(shown) {
            assert!(line.contains(label) && lit == lights, "{rows:?}");
        }
    }

    #[test]
    fn the_projects_go_by_their_last_use_then_the_clones_wt_made_that_are_not_projects() {
        let mut picker = Picker::open(1, List::Projects, works(), Machine::Local, at_host());
        assert_eq!(names(&picker), ["lune", "web", "notes"]);
        picker.heard(heard_here(Ok(vec![
            repository("/home/you/lune"),
            repository("/home/you/Work/bipa"),
            repository("/srv/notes"),
        ])));
        assert_eq!(names(&picker), ["lune", "web", "notes", "bipa", "notes-2"]);
        let (lines, _) = list(&picker);
        assert!(lines[0].ends_with(" /home/you/lune"), "{lines:?}");
        assert!(
            said(&picker).contains("<ENTER> you are in it"),
            "{}",
            said(&picker)
        );
        let used_last = "lune is on fix, used last";
        assert_eq!(
            press(&mut picker, KeyCode::Enter),
            Picked::Close,
            "{used_last}"
        );
        down_to(&mut picker, "web");
        assert_eq!(
            press(&mut picker, KeyCode::Enter),
            go(Machine::Local, api())
        );
        down_to(&mut picker, "notes");
        let home = Place::Session(project("notes", 2).listed().clone());
        let home = Picked::Go {
            on: Machine::Local,
            place: home,
        };
        assert_eq!(press(&mut picker, KeyCode::Enter), home);
        down_to(&mut picker, "notes-2");
        assert!(
            said(&picker).contains(r#"<ENTER> Make "notes-2""#),
            "{}",
            said(&picker)
        );
        let folder = crate::worktrees::Folder::from(&projects::Dir::parse("/srv/notes").unwrap());
        let made = Picked::Make {
            on: Machine::Local,
            folder,
        };
        assert_eq!(press(&mut picker, KeyCode::Enter), made);
        picker.asks();
        assert_eq!(press(&mut picker, KeyCode::Delete), Picked::Nothing);
        assert_eq!(picker.asks(), [] as [Ask; 0]);
    }

    #[test]
    fn a_typed_folder_makes_the_project_of_it_on_each_machine() {
        let mut picker = Picker::open(1, List::Projects, two_machines(), Machine::Local, at_host());
        picker.heard(heard_here(Ok(vec![repository("/home/you/lune")])));
        picker.heard(heard_there(2, Ok(Vec::new())));
        typed(&mut picker, "code/app/src");
        assert_eq!(
            list(&picker).0,
            ["no match for \"code/app/src\""],
            "no path, no folder to make"
        );
        retyped(&mut picker, "~/code/app");
        assert_eq!(grouped(&picker), ["── desk", "+", "── nixos", "+"]);
        let (lines, _) = list(&picker);
        let words: Vec<&str> = lines[1].split_whitespace().collect();
        assert_eq!(words, ["▸", "+", "~/code/app", "open", "here"]);
        assert!(said(&picker).contains("Enter opens a quick visit in ~/code/app"));
        assert!(
            said(&picker).contains("<ENTER> Open here"),
            "{}",
            said(&picker)
        );
        let folder = crate::worktrees::Folder::typed("~/code/app").unwrap();
        let visited = |on| Picked::Visit {
            on,
            folder: folder.clone(),
        };
        assert_eq!(press(&mut picker, KeyCode::Enter), visited(Machine::Local));
        press(&mut picker, KeyCode::Down);
        assert_eq!(press(&mut picker, KeyCode::Enter), visited(nixos()));
        retyped(&mut picker, "/home/you/lune/");
        let held_here = ["── nixos", "+"];
        assert_eq!(
            grouped(&picker),
            held_here,
            "each machine's own clone folder"
        );
        for held in [
            "~",
            "~/",
            "~/lune",
            "~/lune/",
            "/",
            "//",
            "/home",
            "~/code/..",
            "~/./code",
        ] {
            retyped(&mut picker, held);
            let rows = grouped(&picker);
            assert!(
                !rows.contains(&"+".to_owned()),
                "no project holds ~/lune: {held} {rows:?}"
            );
        }
        retyped(&mut picker, "/home/you/lune/app");
        let both = ["── desk", "+", "── nixos", "+"];
        assert_eq!(
            grouped(&picker),
            both,
            "a folder in it holds no clone folder"
        );
    }

    #[test]
    fn no_project_takes_the_name_of_the_one_lune_is_on_its_way_to() {
        let listing = Listing {
            here: Some(here("notes")),
            shelves: vec![shelved(Machine::Local, vec![housed("lune", 1, Vec::new())])],
            ..Listing::default()
        };
        let mut picker = Picker::open(1, List::Projects, listing, Machine::Local, at_host());
        picker.heard(heard_here(Ok(vec![
            repository("/srv/notes"),
            repository("/srv/lune"),
        ])));
        assert_eq!(names(&picker), ["lune", "notes-2", "lune-2"]);
    }

    #[test]
    fn a_search_finds_a_repository_by_its_path_or_its_name() {
        let far = "/home/you/Projects/misc/far/away/down/lune-main";
        let none = Listing::default();
        let mut picker = Picker::open(1, List::Projects, none, Machine::Local, at_host());
        picker.heard(heard_here(Ok(vec![
            repository(far),
            repository("/home/you/lune"),
            repository("/srv/app"),
        ])));
        typed(&mut picker, "lune");
        assert_eq!(names(&picker), ["lune", "lune-main"]);
        typed(&mut picker, "-m");
        assert_eq!(names(&picker), ["lune-main", "+"]);
        retyped(&mut picker, "down/l");
        let buffer = drawn(&picker);
        let (results, _) = parts();
        let y = (results.y..results.bottom())
            .find(|y| buffer[(results.x, *y)].bg == menu::BOX_HIGHLIGHT)
            .unwrap();
        let cells: Vec<_> = (results.x..results.right())
            .map(|x| &buffer[(x, y)])
            .collect();
        let row: String = cells.iter().map(|cell| cell.symbol()).collect();
        let lit: String = cells[moonlight::SELECTION_GUTTER..]
            .iter()
            .filter(|cell| cell.fg == ACCENT)
            .map(|cell| cell.symbol())
            .collect();
        assert!(
            row.trim_end()
                .ends_with("…/you/Projects/misc/far/away/down/lune-main"),
            "{row}"
        );
        assert_eq!(lit, "down/l");
        retyped(&mut picker, "lnue");
        assert_eq!(
            names(&picker),
            ["lune-main", "lune", "+"],
            "a typo is forgiven where none fits, above the new project typed"
        );
    }

    #[test]
    fn the_preview_lists_what_eza_says_is_in_the_folder() {
        let path = "/home/you/lune";
        let mut picker = opened(works());
        picker.key(
            &KeyEvent::new(KeyCode::Char('o'), KeyModifiers::SUPER),
            luned::keys::SingleKeyShortcuts::Enabled,
        );
        picker.heard(heard_here(Ok(Vec::new())));
        picker.asks();
        let due = picker.due().unwrap();
        picker.ticked(due);
        assert_eq!(
            picker.asks(),
            vec![Ask::List {
                on: Machine::Local,
                path: directory(path)
            }]
        );
        let preview = |picker: &Picker| {
            let buffer = drawn(picker);
            let (_, preview) = parts();
            (text(&buffer, preview), text(&buffer, buffer.area).join(" "))
        };
        assert_eq!(preview(&picker).0[..3], [path, "", "reading…"]);
        let listed = Ok("\x1b[34msrc\x1b[0m/\nCargo.toml\nREADME.md\n".to_owned());
        picker.heard(Heard::Listed {
            on: Machine::Local,
            path: directory(path),
            listed,
        });
        let (lines, said) = preview(&picker);
        assert_eq!(lines[..5], [path, "", "src/", "Cargo.toml", "README.md"]);
        assert!(said.contains("3 items"), "{said}");
        let listed = Err("Permission denied".to_owned());
        picker.heard(Heard::Listed {
            on: Machine::Local,
            path: directory(path),
            listed,
        });
        assert_eq!(preview(&picker).0[..3], [path, "", "Permission denied"]);
    }

    #[test]
    fn every_machine_s_projects_go_under_its_rule_this_one_s_first() {
        let mut picker = Picker::open(1, List::Projects, two_machines(), Machine::Local, at_host());
        let sought = |on: Machine, ask: u64| Ask::Repositories { on, ask };
        let github = |on: Machine, ask: u64| Ask::GitHubRepositories { on, ask };
        assert_eq!(
            picker.asks(),
            [
                sought(Machine::Local, 1),
                sought(nixos(), 2),
                github(Machine::Local, 1),
                github(nixos(), 2),
            ]
        );
        let api = "/home/me/Projects/api";
        let there = vec![repository(api), repository("/home/me/blog")];
        picker.heard(heard_there(2, Ok(there)));
        let lune = repository("/home/you/lune");
        let here = vec![lune, repository("/home/you/blog")];
        picker.heard(heard_here(Ok(here)));
        let rows = ["── desk", "lune", "blog", "── nixos", "api", "blog"];
        assert_eq!(grouped(&picker), rows);
        assert_eq!(lit(&picker), "lune");

        press(&mut picker, KeyCode::Down);
        press(&mut picker, KeyCode::Down);
        assert_eq!(lit(&picker), "api");
        assert!(
            said(&picker).contains(r#"<ENTER> Make "api" on nixos"#),
            "{}",
            said(&picker)
        );
        let folder = crate::worktrees::Folder::from(&projects::Dir::parse(api).unwrap());
        let made = Picked::Make {
            on: nixos(),
            folder,
        };
        assert_eq!(press(&mut picker, KeyCode::Enter), made);
        picker.ticked(picker.due().unwrap());
        assert_eq!(
            picker.asks(),
            vec![Ask::List {
                on: nixos(),
                path: directory(api)
            }]
        );
        let listed = Ok("src/\nCargo.toml\n".to_owned());
        picker.heard(Heard::Listed {
            on: nixos(),
            path: directory(api),
            listed,
        });
        let (_, preview) = parts();
        let shown = text(&drawn(&picker), preview);
        assert_eq!(
            shown[..4],
            ["nixos · /home/me/Projects/api", "", "src/", "Cargo.toml"]
        );

        typed(&mut picker, "blog");
        assert_eq!(grouped(&picker), ["── desk", "blog", "── nixos", "blog"]);
        assert_eq!(lit(&picker), "blog");
    }

    #[test]
    fn super_o_on_a_machine_s_header_has_the_highlight_on_its_projects() {
        let here = || heard_here(Ok(vec![repository("/home/you/notes")]));
        let there = || {
            let api = repository("/home/me/api");
            let found = vec![api, repository("/home/me/blog")];
            heard_there(2, Ok(found))
        };
        let mut picker = Picker::open(1, List::Projects, two_machines(), nixos(), at_host());
        picker.heard(here());
        assert_eq!(lit(&picker), "notes");
        picker.heard(there());
        assert_eq!(lit(&picker), "api");
        press(&mut picker, KeyCode::Down);
        picker.listed(two_machines());
        assert_eq!(lit(&picker), "blog");

        let mut picker = Picker::open(1, List::Projects, two_machines(), nixos(), at_host());
        picker.heard(there());
        picker.heard(here());
        assert_eq!(lit(&picker), "api");

        let mut picker = Picker::open(1, List::Projects, two_machines(), nixos(), at_host());
        picker.heard(here());
        press(&mut picker, KeyCode::Up);
        picker.heard(there());
        assert_eq!(lit(&picker), "notes");
    }

    #[test]
    fn each_machine_s_repositories_are_asked_once_and_say_why_none_were_found() {
        let sought = |picker: &mut Picker| -> Vec<Ask> {
            let asks = picker.asks().into_iter();
            asks.filter(|ask| matches!(ask, Ask::Repositories { .. }))
                .collect()
        };
        let none = Listing::default();
        let mut picker = Picker::open(1, List::Projects, none, Machine::Local, at_host());
        assert_eq!(
            sought(&mut picker),
            [Ask::Repositories {
                on: Machine::Local,
                ask: 1
            }]
        );
        picker.listed(two_machines());
        assert_eq!(
            sought(&mut picker),
            [Ask::Repositories {
                on: nixos(),
                ask: 2
            }]
        );
        picker.listed(two_machines());
        assert_eq!(picker.asks(), [] as [Ask; 0]);
        assert_eq!(list(&picker).0, ["looking for repositories…"]);
        picker.heard(heard_here(Ok(vec![repository("/home/you/notes")])));
        let older = "nixos: its luned, or this one, is older than what lune asked of it";
        let failed = Err(older.to_owned());
        picker.heard(heard_there(2, failed));
        let (lines, _) = list(&picker);
        assert_eq!(lines[..2].join(" "), older);
        assert_eq!(grouped(&picker)[2..], ["── desk", "notes"]);

        let gone = || Listing {
            remotes: Vec::new(),
            ..two_machines()
        };
        picker.listed(gone());
        picker.listed(two_machines());
        assert_eq!(
            sought(&mut picker),
            [Ask::Repositories {
                on: nixos(),
                ask: 3
            }]
        );
        picker.listed(gone());
        picker.listed(two_machines());
        assert_eq!(
            sought(&mut picker),
            [Ask::Repositories {
                on: nixos(),
                ask: 4
            }]
        );
        let lost = Err("nixos: luned does not reach nixos now".to_owned());
        picker.heard(heard_there(3, lost));
        let there = Ok(vec![repository("/home/me/api")]);
        picker.heard(heard_there(4, there));
        assert_eq!(grouped(&picker), ["── desk", "notes", "── nixos", "api"]);
    }

    #[test]
    fn the_projects_say_why_no_repository_was_found() {
        let none = Listing::default();
        let mut picker = Picker::open(1, List::Projects, none, Machine::Local, at_host());
        picker.heard(heard_here(Err("luned does not reach nixos now".to_owned())));
        let (lines, _) = list(&picker);
        assert_eq!(lines[0], "luned does not reach nixos now");
        assert_eq!(lines[1..].join(" "), NO_PROJECTS);
    }

    #[test]
    fn the_clones_found_are_listed_and_what_was_left_unread_is_said_above_them() {
        let none = Listing::default();
        let mut picker = Picker::open(1, List::Projects, none, Machine::Local, at_host());
        let said = "zoxide is not on the PATH, so only the clones in ~/lune are listed";
        let repositories = vec![repository("/home/you/lune/app")];
        let unread = vec![said.to_owned()];
        let found = Ok(repositories::Found {
            repositories,
            owned: None,
            unread,
        });
        picker.heard(Heard::Repositories {
            on: Machine::Local,
            ask: 1,
            found,
        });
        let (lines, _) = list(&picker);
        assert_eq!(lines[..2].join(" "), said);
        assert_eq!(names(&picker).last().map(String::as_str), Some("app"));
    }

    #[test]
    fn another_machine_s_clone_takes_a_name_free_there_and_one_holding_a_project_is_left_out() {
        let shelves = vec![shelved(nixos(), vec![housed("api", 1, Vec::new())])];
        let listing = Listing {
            shelves,
            ..two_machines()
        };
        let mut picker = Picker::open(1, List::Projects, listing, Machine::Local, at_host());
        picker.heard(heard_here(Ok(Vec::new())));
        let there = vec![repository("/srv/api"), repository("/home/you")];
        picker.heard(heard_there(2, Ok(there)));
        assert_eq!(grouped(&picker)[1..], ["── nixos", "api", "api-2"]);
        let (lines, _) = list(&picker);
        assert_eq!(lines[0], "nixos: left out 1 clones a project lies in");
    }

    #[test]
    fn a_project_of_another_machine_takes_no_name_here() {
        let shelves = vec![shelved(nixos(), vec![housed("api", 1, Vec::new())])];
        let listing = Listing {
            shelves,
            ..two_machines()
        };
        let mut picker = Picker::open(1, List::Projects, listing, Machine::Local, at_host());
        picker.heard(heard_here(Ok(vec![repository("/srv/api")])));
        assert_eq!(grouped(&picker), ["── desk", "api", "── nixos", "api"]);
    }

    fn gh_repo(owner: &str, name: &str, folder: &str, description: &str) -> GitHubRepository {
        GitHubRepository::new(
            lune_protocol::github::NameWithOwner::parse(owner, name).unwrap(),
            repositories::CloneFolder::parse(folder).unwrap(),
            description,
        )
    }

    #[test]
    fn github_repositories_are_asked_once_when_projects_opens_and_cached_across_tabs() {
        let mut picker = Picker::open(1, List::Worktrees, works(), Machine::Local, at_host());
        assert_eq!(
            picker.asks(),
            [Ask::Repositories {
                on: Machine::Local,
                ask: 1
            }],
            "opening worktrees does not ask gh"
        );
        press(&mut picker, KeyCode::Tab);
        assert_eq!(picker.asks(), [] as [Ask; 0], "agents does not ask gh");
        press(&mut picker, KeyCode::Tab);
        assert_eq!(
            picker.asks(),
            [Ask::GitHubRepositories {
                on: Machine::Local,
                ask: 1
            }],
            "switching to Projects asks gh once"
        );
        let cdk = gh_repo("cashubtc", "cdk", "cdk", "Cashu Development Kit");
        picker.heard(Heard::GitHubRepositories {
            on: Machine::Local,
            ask: 1,
            found: Ok(repositories::FoundGitHub::new(vec![cdk], Vec::new())),
        });
        press(&mut picker, KeyCode::Tab);
        let _ = picker.asks();
        press(&mut picker, KeyCode::Tab);
        press(&mut picker, KeyCode::Tab);
        press(&mut picker, KeyCode::Tab);
        press(&mut picker, KeyCode::Tab);
        assert_eq!(
            picker.asks(),
            [] as [Ask; 0],
            "revisiting Projects reuses the cached gh answer"
        );
        assert!(rows(&picker).iter().any(|row| row == "cashubtc/cdk"));
    }

    #[test]
    fn github_rows_come_after_every_local_row_show_clone_target_and_emit_clone() {
        let mut picker = Picker::open(1, List::Projects, works(), Machine::Local, at_host());
        picker.asks();
        picker.heard(heard_here(Ok(vec![repository("/home/you/Work/cdk-local")])));
        let local_before = rows(&picker);
        assert!(
            local_before.iter().any(|row| row == "cdk-local"),
            "local rows appear without waiting on gh: {local_before:?}"
        );

        let cdk = gh_repo("cashubtc", "cdk", "cdk", "Cashu Development Kit");
        let fork = gh_repo("other", "cdk", "cdk-other", "");
        picker.heard(Heard::GitHubRepositories {
            on: Machine::Local,
            ask: 1,
            found: Ok(repositories::FoundGitHub::new(
                vec![cdk.clone(), fork],
                Vec::new(),
            )),
        });

        let all = rows(&picker);
        let local_last = all.iter().position(|row| row == "cdk-local").unwrap();
        let gh_first = all.iter().position(|row| row == "cashubtc/cdk").unwrap();
        assert!(
            gh_first > local_last,
            "GitHub rows come after every local row: {all:?}"
        );

        typed(&mut picker, "cdk");
        assert_eq!(
            rows(&picker),
            ["cdk-local", "cashubtc/cdk", "other/cdk", "+ cdk"]
        );
        let (lines, _) = list(&picker);
        assert!(
            lines[1].contains("cashubtc/cdk") && lines[1].contains("clone into ~/lune/cdk"),
            "{lines:?}"
        );
        assert!(
            lines[2].contains("other/cdk") && lines[2].contains("clone into ~/lune/cdk-other"),
            "{lines:?}"
        );

        press(&mut picker, KeyCode::Down);
        assert_eq!(lit(&picker), "cashubtc/cdk");
        assert!(
            said(&picker).contains("<ENTER> Clone into ~/lune/cdk"),
            "{}",
            said(&picker)
        );
        let (_, preview) = parts();
        let shown = text(&drawn(&picker), preview);
        assert_eq!(shown[0], "clone into ~/lune/cdk");
        assert_eq!(shown[2], "Cashu Development Kit");
        assert_eq!(
            press(&mut picker, KeyCode::Enter),
            Picked::Clone {
                on: Machine::Local,
                repository: cdk,
            }
        );
    }

    #[test]
    fn a_typed_repository_or_its_link_offers_its_clone_on_each_machine() {
        let mut picker = Picker::open(1, List::Projects, two_machines(), Machine::Local, at_host());
        picker.asks();
        picker.heard(heard_here(Ok(Vec::new())));
        picker.heard(heard_there(2, Ok(Vec::new())));
        let cdk = lune_protocol::github::NameWithOwner::parse("cashubtc", "cdk").unwrap();
        let typed_cdk = GitHubRepository::typed(cdk).unwrap();
        for spelled in [
            "cashubtc/cdk",
            "https://github.com/cashubtc/cdk",
            "github.com/cashubtc/cdk/tree/main",
            "git@github.com:cashubtc/cdk.git",
        ] {
            retyped(&mut picker, spelled);
            assert_eq!(
                grouped(&picker),
                ["── desk", "cashubtc/cdk", "── nixos", "cashubtc/cdk"],
                "{spelled}"
            );
        }
        assert!(
            said(&picker).contains("<ENTER> Clone into ~/lune/cdk"),
            "{}",
            said(&picker)
        );
        assert_eq!(
            press(&mut picker, KeyCode::Enter),
            Picked::Clone {
                on: Machine::Local,
                repository: typed_cdk,
            }
        );

        let listed = gh_repo("cashubtc", "cdk", "cdk-cashubtc", "Cashu Development Kit");
        picker.heard(Heard::GitHubRepositories {
            on: Machine::Local,
            ask: 1,
            found: Ok(repositories::FoundGitHub::new(
                vec![listed.clone()],
                Vec::new(),
            )),
        });
        retyped(&mut picker, "cashubtc/cdk");
        assert_eq!(
            grouped(&picker),
            ["── desk", "cashubtc/cdk", "── nixos", "cashubtc/cdk"],
            "a listed repository is not offered twice"
        );
        retyped(&mut picker, "https://github.com/CashuBTC/CDK");
        assert_eq!(
            press(&mut picker, KeyCode::Enter),
            Picked::Clone {
                on: Machine::Local,
                repository: listed,
            },
            "a link to a listed repository clones where the list says"
        );
    }

    #[test]
    fn a_typed_name_offers_a_new_project_in_lune_unless_one_is_named_so() {
        let mut picker = Picker::open(1, List::Projects, two_machines(), Machine::Local, at_host());
        picker.asks();
        picker.heard(heard_here(Ok(vec![repository("/home/you/lune/app")])));
        picker.heard(heard_there(2, Ok(Vec::new())));
        typed(&mut picker, "notes");
        assert_eq!(grouped(&picker), ["── desk", "+", "── nixos", "+"]);
        let (lines, _) = list(&picker);
        assert!(
            lines[1].contains("+ notes") && lines[1].contains("new project in ~/lune"),
            "{lines:?}"
        );
        assert!(
            said(&picker).contains("<ENTER> Make ~/lune/notes"),
            "{}",
            said(&picker)
        );
        let (_, preview) = parts();
        let shown = text(&drawn(&picker), preview).join(" ");
        assert!(shown.contains("make ~/lune/notes"), "{shown}");
        assert!(shown.contains("wt new"), "{shown}");
        let notes = NewFolder::parse("notes").unwrap();
        assert_eq!(
            press(&mut picker, KeyCode::Enter),
            Picked::New {
                on: Machine::Local,
                folder: notes.clone(),
            }
        );
        press(&mut picker, KeyCode::Down);
        assert_eq!(
            press(&mut picker, KeyCode::Enter),
            Picked::New {
                on: nixos(),
                folder: notes,
            }
        );

        retyped(&mut picker, "app");
        assert_eq!(
            grouped(&picker),
            ["── desk", "app", "── nixos", "+"],
            "a name a clone here has makes no new project here"
        );
        for unmade in [".hidden", "-flag", "~x", "a/b/c", "two words "] {
            retyped(&mut picker, unmade);
            assert!(
                !grouped(&picker).contains(&"+".to_owned()),
                "{unmade}: {:?}",
                grouped(&picker)
            );
        }
    }

    #[test]
    fn github_rows_on_another_machine_show_under_its_rule_and_deduplicate_errors() {
        let mut picker = Picker::open(1, List::Projects, two_machines(), Machine::Local, at_host());
        picker.asks();
        picker.heard(heard_here(Ok(vec![repository("/home/you/lune")])));
        picker.heard(heard_there(2, Ok(vec![repository("/home/me/api")])));
        let remote_cdk = gh_repo("cashubtc", "cdk", "cdk", "");
        picker.heard(Heard::GitHubRepositories {
            on: nixos(),
            ask: 2,
            found: Ok(repositories::FoundGitHub::new(
                vec![remote_cdk.clone()],
                Vec::new(),
            )),
        });
        picker.heard(Heard::GitHubRepositories {
            on: Machine::Local,
            ask: 1,
            found: Err("gh is not on the PATH".to_owned()),
        });
        let (lines, _) = list(&picker);
        assert_eq!(lines[0], "gh is not on the PATH");
        assert_eq!(
            grouped(&picker)[1..],
            ["── desk", "lune", "── nixos", "api", "cashubtc/cdk"]
        );

        typed(&mut picker, "cdk");
        assert_eq!(
            grouped(&picker)[1..],
            ["── desk", "+", "── nixos", "cashubtc/cdk", "+"]
        );
        assert_eq!(lit(&picker), "+ cdk", "this machine's row comes first");
        press(&mut picker, KeyCode::Down);
        assert_eq!(lit(&picker), "cashubtc/cdk");
        assert!(
            said(&picker).contains("<ENTER> Clone into ~/lune/cdk on nixos"),
            "{}",
            said(&picker)
        );
        assert_eq!(
            press(&mut picker, KeyCode::Enter),
            Picked::Clone {
                on: nixos(),
                repository: remote_cdk,
            }
        );

        let mut failed = Picker::open(
            1,
            List::Projects,
            Listing::default(),
            Machine::Local,
            at_host(),
        );
        let why = "luned did not answer".to_owned();
        failed.heard(heard_here(Err(why.clone())));
        failed.heard(Heard::GitHubRepositories {
            on: Machine::Local,
            ask: 1,
            found: Err(why.clone()),
        });
        let (lines, _) = list(&failed);
        assert_eq!(
            lines.iter().filter(|line| line.as_str() == why).count(),
            1,
            "identical local and gh errors are shown once: {lines:?}"
        );
    }

    #[test]
    fn lune_s_agent_on_another_machine_is_pinned_over_that_machine_s_rows() {
        let at = |view| ViewPlace::new(place("api", 40, 1), view);
        let there = agents(vec![
            seated("api", 40, 9, "mine", Mark::Busy),
            seated("api", 40, 2, "fix", Mark::Idle),
        ]);
        let listing = Listing {
            here: Some(Here::View {
                on: nixos(),
                place: at(ViewKey::terminal(9)),
            }),
            local: agents(vec![seated("api", 30, 1, "fix", Mark::Idle)]),
            ..on_nixos(there)
        };
        let mut picker = Picker::open(1, List::Agents, listing, Machine::Local, at_host());
        picker.asks();
        let (lines, _) = list(&picker);
        assert!(
            lines[0].starts_with("mine ─") && lines[0].ends_with("─ here"),
            "{lines:?}"
        );
        let name = |line: &String| {
            if let Some(rule) = line.strip_prefix("─ ") {
                return format!("── {}", rule.split(' ').next().unwrap_or(""));
            }
            let rest: String = without_selection_marker(line).chars().skip(2).collect();
            rest.split("  ").next().unwrap_or("").to_owned()
        };
        let named: Vec<String> = lines[1..].iter().map(name).collect();
        assert_eq!(named, ["── desk", "fix", "── nixos", "fix"]);
        press(&mut picker, KeyCode::Down);
        let fix = Picked::Go {
            on: nixos(),
            place: Place::View(at(ViewKey::terminal(2))),
        };
        assert_eq!(press(&mut picker, KeyCode::Enter), fix);
        let scope = close::Scope::View(ViewKey::terminal(2));
        let plan = Picked::Plan {
            on: nixos(),
            session: listed("api", 40),
            scope,
        };
        assert_eq!(press(&mut picker, KeyCode::Delete), plan);
    }

    fn asked(ask: Ask, projected: &Projected) -> Heard {
        let (events, heard) = crate::host::events();
        super::ask(1, ask, projected, None, &events);
        match heard.wait("the picker's ask") {
            Event::Picker { number: 1, heard } => heard,
            _ => panic!("the picker hears another event"),
        }
    }

    #[test]
    fn a_peek_at_another_machine_s_view_is_not_done_yet() {
        let projected = Projected::default();
        let project = ProjectId::of(7).unwrap();
        let far = Machine::Remote("far".parse().unwrap());
        let peek = Ask::Peek {
            on: far,
            project,
            asked: Some(terminal_key(4)),
        };
        let peeked = asked(peek, &projected);
        let Heard::Peek { peek, .. } = peeked else {
            panic!("a peek is answered with a screen");
        };
        assert_eq!(peek, Err(crate::host::NOT_YET.to_owned()));
    }

    #[test]
    fn step_one_lists_domains_with_summaries_and_no_worktrees() {
        let mut picker = palette(Origin::Views);
        let (shown, _) = shown_actions(&picker);
        let names: Vec<String> = shown
            .iter()
            .map(|line| {
                without_selection_marker(line)
                    .split_whitespace()
                    .next()
                    .unwrap_or("")
                    .to_owned()
            })
            .collect();
        assert_eq!(
            names,
            [
                "Terminal", "Worktree", "Project", "Ship", "Review", "Ask", "Talk", "Issue",
                "Agent", "Brief", "Machine", "Forward", "Update", "Git", "Voice", "Layout",
            ]
        );
        assert!(
            !shown.iter().any(|line| line.contains("lune › fix")),
            "Super k never mixes worktrees into Commands: {shown:?}"
        );
        assert!(shown[0].ends_with('▸'), "groups end with ▸: {}", shown[0]);
        assert!(
            shown[5].ends_with("Space a"),
            "direct leaves show their shortcut: {}",
            shown[5]
        );
        assert!(shown[6].ends_with('▸'), "Talk is a group: {}", shown[6]);
        assert!(
            shown[11].ends_with("Space f"),
            "Forward is a direct leaf: {}",
            shown[11]
        );
        assert!(
            shown[12].ends_with("Space u"),
            "Update is a direct leaf: {}",
            shown[12]
        );

        typed(&mut picker, "fix");
        let (shown, _) = shown_actions(&picker);
        assert!(
            !shown.iter().any(|line| line.contains("lune › fix")),
            "searching never mixes worktrees into Commands: {shown:?}"
        );
        assert!(
            shown
                .iter()
                .any(|line| without_selection_marker(line).starts_with("Agent")),
            "searching a sub-action surfaces its domain: {shown:?}"
        );
    }

    #[test]
    fn step_two_drills_into_a_domain_and_esc_or_backspace_returns_to_step_one() {
        let mut picker = palette(Origin::Views);
        typed(&mut picker, "term");
        assert_eq!(press(&mut picker, KeyCode::Enter), Picked::Nothing);
        let screen = said(&picker);
        assert!(
            screen.contains("Terminal · lune › fix · terminal 3"),
            "Step 2 header shows domain and context: {screen}"
        );
        let (shown, _) = shown_actions(&picker);
        let names: Vec<String> = shown.iter().map(|line| named(line)).collect();
        assert_eq!(
            names,
            [
                "Split",
                "Split right",
                "Split down",
                "Tab",
                "Close",
                "Rename…",
                "Revive",
                "Welcome",
                "Unread"
            ]
        );
        assert_eq!(
            keyed_action(&picker),
            ("Split".to_owned(), "Space t s".to_owned())
        );

        typed(&mut picker, "rev");
        assert_eq!(
            keyed_action(&picker),
            ("Revive".to_owned(), "Super T".to_owned())
        );

        assert_eq!(press(&mut picker, KeyCode::Esc), Picked::Nothing);
        assert_eq!(
            picker.active_domain(),
            None,
            "Esc in Step 2 returns to Step 1"
        );
        let (_, lit) = shown_actions(&picker);
        assert!(
            lit.as_deref()
                .is_some_and(|line| without_selection_marker(line).starts_with("Terminal")),
            "returning to Step 1 re-highlights the domain: {lit:?}"
        );

        assert_eq!(press(&mut picker, KeyCode::Enter), Picked::Nothing);
        assert_eq!(picker.active_domain(), Some(Domain::Terminal));
        assert_eq!(press(&mut picker, KeyCode::Backspace), Picked::Nothing);
        assert_eq!(
            picker.active_domain(),
            None,
            "Backspace on empty search in Step 2 returns to Step 1"
        );
        assert_eq!(
            press(&mut picker, KeyCode::Esc),
            Picked::Close,
            "Esc at Step 1 closes the palette"
        );
    }

    #[test]
    fn sub_actions_show_origin_shortcuts_and_direct_leaves_execute_immediately() {
        for (origin, expected_open, expected_quit) in [
            (Origin::Views, "Space t s", "Space q"),
            (Origin::Sidebar, "Space t s", "q"),
        ] {
            let mut picker = palette(origin);
            assert_eq!(press(&mut picker, KeyCode::Enter), Picked::Nothing);
            assert_eq!(
                keyed_action(&picker),
                ("Split".to_owned(), expected_open.to_owned())
            );
            assert_eq!(press(&mut picker, KeyCode::Esc), Picked::Nothing);
            typed(&mut picker, "quit");
            let (_, lit) = shown_actions(&picker);
            assert!(
                lit.as_deref()
                    .is_some_and(|line| line.ends_with(expected_quit)),
                "{origin:?}: {lit:?}"
            );
            assert_eq!(
                press(&mut picker, KeyCode::Enter),
                Picked::Menu {
                    context: fix_context(origin),
                    action: Action::Quit,
                    agent: agents::Picked::ByYou(agents::Harness::ClaudeCode),
                }
            );
        }

        let mut picker = palette(Origin::Views);
        typed(&mut picker, "ask");
        assert_eq!(
            press(&mut picker, KeyCode::Enter),
            Picked::Menu {
                context: fix_context(Origin::Views),
                action: Action::Ask,
                agent: agents::Picked::ByYou(agents::Harness::ClaudeCode),
            }
        );
    }

    #[test]
    fn tab_cycles_agent_harness_only_for_agent_commands_and_never_cycles_pickers() {
        let mut picker = palette(Origin::Views);
        assert_eq!(press(&mut picker, KeyCode::Tab), Picked::Nothing);
        assert_eq!(
            picker.mode.list(),
            List::Actions,
            "Tab in Step 1 never switches lists"
        );
        assert_eq!(press(&mut picker, KeyCode::BackTab), Picked::Nothing);
        assert_eq!(picker.mode.list(), List::Actions);

        assert_eq!(press(&mut picker, KeyCode::Enter), Picked::Nothing);
        assert_eq!(picker.active_domain(), Some(Domain::Terminal));
        assert_eq!(
            press(&mut picker, KeyCode::Tab),
            Picked::Nothing,
            "Tab inside non-agent domain does nothing"
        );
        assert_eq!(press(&mut picker, KeyCode::Esc), Picked::Nothing);

        for domain_query in ["agent", "ship", "review", "issue"] {
            let mut picker = palette(Origin::Views);
            typed(&mut picker, domain_query);
            assert_eq!(press(&mut picker, KeyCode::Enter), Picked::Nothing);
            assert_eq!(
                press(&mut picker, KeyCode::Tab),
                Picked::KeepAgent(agents::Harness::Pi),
                "Tab cycles harness in {domain_query}"
            );
            assert_eq!(
                press(&mut picker, KeyCode::Tab),
                Picked::KeepAgent(agents::Harness::Antigravity),
                "Tab cycles again in {domain_query}"
            );
        }

        let mut picker = palette(Origin::Views);
        typed(&mut picker, "ship");
        press(&mut picker, KeyCode::Enter);
        typed(&mut picker, "from link");
        assert_eq!(press(&mut picker, KeyCode::Enter), Picked::Nothing);
        picker.paste("https://github.com/lorenzolfm/lune/pull/650");
        assert_eq!(
            press(&mut picker, KeyCode::Tab),
            Picked::KeepAgent(agents::Harness::Pi),
            "Tab cycles harness inside From link prompt after pasting"
        );
        assert!(
            said(&picker).contains("pi"),
            "From link prompt shows the cycled harness: {}",
            said(&picker)
        );
        let work = Work::parse("https://github.com/lorenzolfm/lune/pull/650", None).unwrap();
        assert_eq!(
            press(&mut picker, KeyCode::Enter),
            Picked::Nothing,
            "submitting Ship from link opens the review skills picker"
        );
        assert!(
            said(&picker).contains("─ Ship skills ─"),
            "Ship skills step is shown: {}",
            said(&picker)
        );
        assert_eq!(
            press(&mut picker, KeyCode::Enter),
            Picked::Done {
                done: Done::Pull {
                    on: Machine::Local,
                    project: ProjectId::of(1),
                    target: menu::PullTarget::Work(work),
                    pulls: Pulls::ship(
                        lune_domain::agent::FlowHarness::Pi,
                        ShipReviewSkills::Default,
                    ),
                },
                origin: Origin::Views,
            }
        );
    }

    #[test]
    fn an_action_that_asks_a_name_asks_it_in_the_palette_and_backspace_goes_back() {
        let mut picker = palette(Origin::Views);
        typed(&mut picker, "terminal");
        press(&mut picker, KeyCode::Enter);
        typed(&mut picker, "rename");
        assert_eq!(keyed_action(&picker).0, "Rename…");
        assert_eq!(press(&mut picker, KeyCode::Enter), Picked::Nothing);
        let asked = said(&picker);
        assert!(asked.contains("─ Rename ─"), "{asked}");
        assert!(
            asked.contains("its new name; with none, it goes back"),
            "{asked}"
        );
        let target = "lune › fix · terminal 3";
        assert!(
            asked.contains(target),
            "the target is named over the input: {asked}"
        );
        assert_eq!(press(&mut picker, KeyCode::Backspace), Picked::Nothing);
        assert_eq!(
            keyed_action(&picker).0,
            "Rename…",
            "back on Step 2, as typed"
        );
        press(&mut picker, KeyCode::Enter);
        typed(&mut picker, "logs");
        press(&mut picker, KeyCode::Esc);
        assert_eq!(
            keyed_action(&picker).0,
            "Rename…",
            "Esc goes back to Step 2 too"
        );
        press(&mut picker, KeyCode::Enter);
        typed(&mut picker, "logs");
        let logs = Some(Name::parse("logs").unwrap());
        let rename = menu::Rename::Terminal(ViewId::of(3).unwrap(), logs);
        let done = Done::Rename(Machine::Local, rename);
        let origin = Origin::Views;
        assert_eq!(
            press(&mut picker, KeyCode::Enter),
            Picked::Done { done, origin }
        );
        press(&mut picker, KeyCode::Enter);
        assert_eq!(
            super_k(&mut picker),
            Picked::Close,
            "the key again closes it, chained or not"
        );
    }

    #[test]
    fn enter_on_sub_actions_dispatches_menu_chords_and_refusals() {
        let mut picker = palette(Origin::Views);
        typed(&mut picker, "terminal");
        press(&mut picker, KeyCode::Enter);
        typed(&mut picker, "split");
        let act = Picked::Menu {
            context: fix_context(Origin::Views),
            action: Action::SplitTerminal,
            agent: agents::Picked::ByYou(agents::Harness::ClaudeCode),
        };
        assert_eq!(press(&mut picker, KeyCode::Enter), act);

        let mut picker = palette(Origin::Views);
        typed(&mut picker, "terminal");
        press(&mut picker, KeyCode::Enter);
        typed(&mut picker, "close");
        let close = Picked::Plan {
            on: Machine::Local,
            session: fix().project.listed().clone(),
            scope: close::Scope::View(ViewKey::terminal(3)),
        };
        assert_eq!(press(&mut picker, KeyCode::Enter), close);

        let mut picker = palette(Origin::Views);
        typed(&mut picker, "layout");
        press(&mut picker, KeyCode::Enter);
        typed(&mut picker, "swap");
        assert_eq!(
            press(&mut picker, KeyCode::Enter),
            Picked::Shortcut(Shortcut::Swap)
        );

        let mut picker = palette(Origin::Views);
        typed(&mut picker, "agent");
        press(&mut picker, KeyCode::Enter);
        typed(&mut picker, "switch");
        assert_eq!(press(&mut picker, KeyCode::Enter), Picked::Nothing);
        assert!(
            said(&picker).contains("─ Agents"),
            "Switch opens the Agents picker in place"
        );

        let mut listing = works();
        listing.shelves[0].projects[0] = housed_folder(
            "lune",
            1,
            worktree(fix().worktree, "fix", Some(50), &[5, 3]),
        );
        let mut picker = palette_on(listing, at_fix(Origin::Views));
        typed(&mut picker, "worktree");
        press(&mut picker, KeyCode::Enter);
        typed(&mut picker, "new");
        assert_eq!(press(&mut picker, KeyCode::Enter), Picked::Nothing);
        let refused = projects::folder_has_one_worktree(fix().project.listed().name());
        assert!(said(&picker).contains(&refused), "{}", said(&picker));
    }

    #[test]
    fn a_worktree_action_from_a_view_runs_with_full_hierarchical_context() {
        let mut picker = palette(Origin::Views);
        typed(&mut picker, "worktree");
        press(&mut picker, KeyCode::Enter);
        typed(&mut picker, "close");
        let close = Picked::Plan {
            on: Machine::Local,
            session: fix().project.listed().clone(),
            scope: close::Scope::Worktree(fix().worktree),
        };
        assert_eq!(press(&mut picker, KeyCode::Enter), close);
    }

    #[test]
    fn enter_on_a_fresh_paste_starts_the_agent_and_tab_cycles_harness() {
        let issue = "https://github.com/lorenzolfm/lune/issues/648";
        let mut picker = palette(Origin::Views);
        picker.paste(&format!("{issue}\n"));
        assert_eq!(
            press(&mut picker, KeyCode::Tab),
            Picked::KeepAgent(agents::Harness::Pi)
        );
        let work = Work::parse(issue, None).expect("an issue's link");
        let tackle = Picked::Pull {
            context: fix_context(Origin::Views),
            work,
            pulls: Pulls::Agent(
                agents::Harness::Pi,
                lune_domain::agent::LaunchOptions::default(),
            ),
        };
        assert_eq!(press(&mut picker, KeyCode::Enter), tackle);

        let linear = "https://linear.app/acme/issue/ENG-123/fix-login";
        let mut picker = palette(Origin::Views);
        picker.paste(&format!("{linear}\n"));
        assert_eq!(keyed_action(&picker).1, "acme");
        assert_eq!(
            press(&mut picker, KeyCode::Tab),
            Picked::KeepAgent(agents::Harness::Pi)
        );
        let expected_work = Work::parse_in(
            linear,
            WorkFrom {
                file: fix_context(Origin::Views).cwd().cloned(),
                linear: fix_context(Origin::Views).link_dir(),
            },
        )
        .expect("a Linear issue link");
        let linear_tackle = Picked::Pull {
            context: fix_context(Origin::Views),
            work: expected_work,
            pulls: Pulls::Agent(
                agents::Harness::Pi,
                lune_domain::agent::LaunchOptions::default(),
            ),
        };
        assert_eq!(press(&mut picker, KeyCode::Enter), linear_tackle);

        let mut listed = palette(Origin::Views);
        listed.paste(&format!("{linear}\n"));
        assert_eq!(
            every_action(&mut listed),
            ["Tackle ENG-123", "Ship ENG-123", "Worktree ENG-123"]
        );
    }

    #[test]
    fn a_pasted_link_lists_what_the_menu_offers_for_it_and_enter_pulls_it() {
        let issue = "https://github.com/lorenzolfm/lune/issues/648";
        let mut picker = palette(Origin::Views);
        picker.paste(&format!("{issue}\n"));
        assert_eq!(
            every_action(&mut picker),
            ["Tackle #648", "Ship #648", "Worktree #648"]
        );
        assert_eq!(keyed_action(&picker).1, "lorenzolfm/lune");
        let work = Work::parse(issue, None).expect("an issue's link");
        let worktree = Picked::Pull {
            context: fix_context(Origin::Views),
            work,
            pulls: Pulls::Worktree,
        };
        assert_eq!(press(&mut picker, KeyCode::Enter), worktree);

        let pr = "https://github.com/lorenzolfm/lune/pull/650";
        let mut picker = palette(Origin::Sidebar);
        typed(&mut picker, pr);
        assert_eq!(
            every_action(&mut picker),
            ["Review !650", "Ship !650", "Worktree !650"]
        );
        press(&mut picker, KeyCode::Up);
        press(&mut picker, KeyCode::Up);
        let work = Work::parse(pr, None).expect("a pull request's link");
        let review = Picked::Pull {
            context: fix_context(Origin::Sidebar),
            work,
            pulls: Pulls::review(lune_domain::agent::FlowHarness::ClaudeCode, None),
        };
        assert_eq!(
            press(&mut picker, KeyCode::Enter),
            Picked::Nothing,
            "selecting pasted Review opens the review skills picker"
        );
        assert!(
            said(&picker).contains("─ Review skills ─"),
            "Review skills step is shown: {}",
            said(&picker)
        );
        assert_eq!(press(&mut picker, KeyCode::Enter), review);
    }

    #[test]
    fn super_k_opens_commands_and_tab_cycles_only_jump_pickers() {
        let mut picker = palette(Origin::Views);
        assert_eq!(super_k(&mut picker), Picked::Close);
        assert_eq!(
            press(&mut palette(Origin::Views), KeyCode::Esc),
            Picked::Close
        );
        let aimed = at_fix(Origin::Views);
        let mut picker = Picker::open(1, List::Worktrees, works(), Machine::Local, aimed);
        for list in ["Agents", "Projects", "History", "Machines", "Worktrees"] {
            press(&mut picker, KeyCode::Tab);
            assert!(
                said(&picker).contains(&format!("─ {list}")),
                "{list}: {}",
                said(&picker)
            );
        }
        assert_eq!(super_k(&mut picker), Picked::Nothing);
        assert!(said(&picker).contains("─ Commands"), "{}", said(&picker));
    }

    #[test]
    fn from_a_view_the_palette_lists_unread_pr_actions_and_open_unopened_with_origin_keys() {
        for (origin, expected_unread) in [(Origin::Views, "Space t m"), (Origin::Sidebar, "u")] {
            let mut picker = palette(origin);
            typed(&mut picker, "unread");
            let (_, lit) = shown_actions(&picker);
            assert!(
                lit.as_deref()
                    .is_some_and(|line| without_selection_marker(line).starts_with("Terminal")),
                "{origin:?}: typing unread surfaces Terminal: {lit:?}"
            );
            assert_eq!(press(&mut picker, KeyCode::Enter), Picked::Nothing);
            typed(&mut picker, "unread");
            assert_eq!(
                keyed_action(&picker),
                ("Unread".to_owned(), expected_unread.to_owned())
            );
            assert_eq!(
                press(&mut picker, KeyCode::Enter),
                Picked::Menu {
                    context: fix_context(origin),
                    action: Action::UnreadTerminal,
                    agent: agents::Picked::ByYou(agents::Harness::ClaudeCode),
                }
            );
        }

        for (domain_query, sub_query, expected) in [
            ("git", "open pr", Action::OpenPull),
            ("git", "yank pr", Action::YankPull),
            ("worktree", "open unopened", Action::OpenWorktree),
        ] {
            let mut picker = palette(Origin::Views);
            typed(&mut picker, domain_query);
            assert_eq!(press(&mut picker, KeyCode::Enter), Picked::Nothing);
            typed(&mut picker, sub_query);
            assert_eq!(
                press(&mut picker, KeyCode::Enter),
                Picked::Menu {
                    context: fix_context(Origin::Views),
                    action: expected,
                    agent: agents::Picked::ByYou(agents::Harness::ClaudeCode),
                }
            );
        }
    }

    #[test]
    fn the_voice_palette_runs_playback_controls() {
        let context = Context::of_machine(Machine::Local, Origin::Views).with_aloud_active(true);
        for (word, action) in [
            ("pause", Action::PauseAloud),
            ("resume", Action::PauseAloud),
            ("faster", Action::ReadFaster),
            ("slower", Action::ReadSlower),
            ("normal", Action::NormalSpeed),
        ] {
            let mut picker = palette_on(
                Listing::default(),
                Palette {
                    context: context.clone(),
                    agent: agents::Picked::ByYou(agents::Harness::ClaudeCode),
                },
            );
            typed(&mut picker, "voice");
            assert_eq!(press(&mut picker, KeyCode::Enter), Picked::Nothing);
            assert_eq!(picker.active_domain(), Some(Domain::Voice));
            typed(&mut picker, word);
            assert_eq!(
                press(&mut picker, KeyCode::Enter),
                Picked::Shortcut(action.shortcut().unwrap())
            );
        }
    }

    #[test]
    fn the_palette_opens_talk_and_a_fresh_talk_from_anywhere() {
        let context = Context::of_machine(Machine::Local, Origin::Views);
        let unplaced = || {
            palette_on(
                Listing::default(),
                Palette {
                    context: context.clone(),
                    agent: agents::Picked::ByYou(agents::Harness::ClaudeCode),
                },
            )
        };
        for (typing, action) in [("open", Action::TalkOpen), ("new", Action::TalkNew)] {
            let mut picker = unplaced();
            typed(&mut picker, "talk");
            assert_eq!(press(&mut picker, KeyCode::Enter), Picked::Nothing);
            assert_eq!(picker.active_domain(), Some(Domain::Talk));
            typed(&mut picker, typing);
            assert_eq!(
                press(&mut picker, KeyCode::Enter),
                Picked::Menu {
                    context: context.clone(),
                    action,
                    agent: agents::Picked::ByYou(agents::Harness::ClaudeCode),
                }
            );
        }
    }

    #[test]
    fn an_unplaced_palette_lists_and_runs_target_free_actions() {
        let context = Context::of_machine(Machine::Local, Origin::Views);
        let unplaced = || {
            palette_on(
                Listing::default(),
                Palette {
                    context: context.clone(),
                    agent: agents::Picked::ByYou(agents::Harness::ClaudeCode),
                },
            )
        };

        assert!(!context.fits(Action::UnreadTerminal));
        assert!(!context.fits(Action::OpenPull));
        assert!(!context.fits(Action::YankPull));

        let mut picker = unplaced();
        typed(&mut picker, "terminal");
        assert_eq!(press(&mut picker, KeyCode::Enter), Picked::Nothing);
        let (shown, _) = shown_actions(&picker);
        let names: Vec<String> = shown.iter().map(|line| named(line)).collect();
        assert_eq!(
            names,
            ["Revive"],
            "unplaced Terminal lists only Revive, not Unread"
        );

        let mut picker = unplaced();
        typed(&mut picker, "project");
        assert_eq!(press(&mut picker, KeyCode::Enter), Picked::Nothing);
        assert_eq!(keyed_action(&picker).0, "Open");
        assert_eq!(press(&mut picker, KeyCode::Enter), Picked::Nothing);
        assert!(
            said(&picker).contains("─ Projects"),
            "Project -> Open switches to the Projects picker: {}",
            said(&picker)
        );

        let mut picker = unplaced();
        typed(&mut picker, "machine");
        assert_eq!(press(&mut picker, KeyCode::Enter), Picked::Nothing);
        assert_eq!(keyed_action(&picker).0, "Switch…");
        typed(&mut picker, "add");
        assert_eq!(keyed_action(&picker).0, "Add…");
        assert_eq!(press(&mut picker, KeyCode::Enter), Picked::Nothing);
        typed(&mut picker, "me@vps");
        assert_eq!(
            press(&mut picker, KeyCode::Enter),
            Picked::Done {
                done: Done::Ssh("me@vps".parse().unwrap()),
                origin: Origin::Views,
            }
        );

        let mut picker = unplaced();
        typed(&mut picker, "brief");
        assert_eq!(press(&mut picker, KeyCode::Enter), Picked::Nothing);
        typed(&mut picker, "every");
        assert_eq!(
            press(&mut picker, KeyCode::Enter),
            Picked::Menu {
                context: context.clone(),
                action: Action::BriefEvery,
                agent: agents::Picked::ByYou(agents::Harness::ClaudeCode),
            }
        );

        let mut picker = unplaced();
        typed(&mut picker, "quit");
        assert_eq!(
            press(&mut picker, KeyCode::Enter),
            Picked::Menu {
                context,
                action: Action::Quit,
                agent: agents::Picked::ByYou(agents::Harness::ClaudeCode),
            }
        );
    }

    #[test]
    fn palette_hints_say_run_for_direct_leaves_and_open_for_groups() {
        let aimed = Palette {
            context: fix_context(Origin::Views),
            agent: agents::Picked::ByYou(agents::Harness::ClaudeCode),
        };
        let mut picker = palette_on(works(), aimed);
        assert!(
            picker
                .keys(luned::keys::SingleKeyShortcuts::Enabled)
                .contains(&(Hint::Enter, "Open")),
            "group domain shows Open: {:?}",
            picker.keys(luned::keys::SingleKeyShortcuts::Enabled)
        );
        typed(&mut picker, "ask");
        assert!(
            picker
                .keys(luned::keys::SingleKeyShortcuts::Enabled)
                .contains(&(Hint::Enter, "Run")),
            "leaf domain shows Run: {:?}",
            picker.keys(luned::keys::SingleKeyShortcuts::Enabled)
        );
    }

    #[test]
    fn pasted_link_ship_with_unsupported_harness_stays_open_with_error() {
        let aimed = Palette {
            context: fix_context(Origin::Views),
            agent: agents::Picked::ByYou(agents::Harness::Codex),
        };
        let mut picker = palette_on(works(), aimed);
        picker.paste("https://github.com/lorenzolfm/lune/pull/650\n");
        press(&mut picker, KeyCode::Down);
        assert_eq!(press(&mut picker, KeyCode::Enter), Picked::Nothing);
        assert!(
            said(&picker).contains("codex"),
            "unsupported ship harness error is shown inline: {}",
            said(&picker)
        );
        assert_eq!(
            press(&mut picker, KeyCode::Tab),
            Picked::KeepAgent(agents::Harness::ClaudeCode),
        );
        assert!(
            !said(&picker).contains("no flow runs on codex"),
            "Tab clears the stale Codex error inline: {}",
            said(&picker)
        );
    }

    #[test]
    fn tabbing_away_from_a_scoped_project_list_does_not_return_to_worktrees_on_esc() {
        let mut listing = works();
        let old = projects::Dir::parse("/home/you/notes/old").unwrap();
        set_unopened(
            &mut listing.shelves[0].projects[1],
            Unopened::Listed(vec![old]),
        );
        let mut picker = opened(listing);
        down_to(&mut picker, "notes");
        assert_eq!(press(&mut picker, KeyCode::Enter), Picked::Nothing);
        assert_eq!(rows(&picker), ["notes › old"]);
        press(&mut picker, KeyCode::Tab);
        assert!(
            said(&picker).contains("─ Agents"),
            "tabbing moves to agents: {}",
            said(&picker)
        );
        assert_eq!(press(&mut picker, KeyCode::Esc), Picked::Close);
    }

    #[test]
    fn leaving_a_scoped_worktree_list_via_switch_browse_rebuilds_unscoped_worktrees() {
        let mut listing = works();
        let old = projects::Dir::parse("/home/you/notes/old").unwrap();
        set_unopened(
            &mut listing.shelves[0].projects[1],
            Unopened::Listed(vec![old]),
        );
        let mut picker = opened(listing);
        down_to(&mut picker, "notes");
        assert_eq!(press(&mut picker, KeyCode::Enter), Picked::Nothing);
        assert_eq!(rows(&picker), ["notes › old"]);

        picker.key(
            &KeyEvent::new(KeyCode::Char('j'), KeyModifiers::SUPER),
            luned::keys::SingleKeyShortcuts::Enabled,
        );
        let all = rows(&picker);
        assert!(
            all.iter().any(|row| row.contains("fix")),
            "Super j clears worktree scope and rebuilds all worktrees: {all:?}"
        );
    }

    #[test]
    fn ctrl_r_in_projects_picker_renames_housed_projects_and_ignores_unopened_ones() {
        let listing = |lune_name: &str| Listing {
            shelves: vec![
                shelved(
                    Machine::Local,
                    vec![
                        housed(
                            lune_name,
                            1,
                            vec![worktree(worktree_id(1, 1), "fix", Some(50), &[1])],
                        ),
                        housed("notes", 2, Vec::new()),
                    ],
                ),
                shelved(nixos(), vec![housed("api", 3, Vec::new())]),
            ],
            ..two_machines()
        };
        let mut picker = Picker::open(
            1,
            List::Projects,
            listing("lune"),
            Machine::Local,
            at_host(),
        );
        picker.heard(heard_here(Ok(vec![repository("/home/you/lune/unopened")])));
        picker.heard(heard_there(2, Ok(Vec::new())));

        assert_eq!(lit(&picker), "lune");
        assert!(
            picker
                .keys(luned::keys::SingleKeyShortcuts::Enabled)
                .contains(&(Hint::Ctrl('r'), "Rename")),
            "a housed project offers Ctrl r: {:?}",
            picker.keys(luned::keys::SingleKeyShortcuts::Enabled)
        );
        control(&mut picker, 'r');
        let asked = said(&picker);
        assert!(asked.contains("─ Rename ─"), "{asked}");
        assert!(asked.contains("its new name"), "{asked}");
        assert!(
            !asked.contains("with none"),
            "a project keeps a name: {asked}"
        );
        picker.listed(listing("moon"));
        let input = drawn(&picker);
        let rule = text(&input, Rect::new(0, 0, 200, 50)).join(" ");
        assert!(
            rule.contains("─ moon ─"),
            "the box tracks the project's live name: {rule}"
        );
        assert_eq!(press(&mut picker, KeyCode::Esc), Picked::Nothing);
        assert_eq!(
            lit(&picker),
            "moon",
            "escaping keeps the renamed project selected"
        );

        control(&mut picker, 'r');
        assert_eq!(press(&mut picker, KeyCode::Enter), Picked::Nothing);
        assert!(
            said(&picker).contains("a project keeps a name"),
            "{}",
            said(&picker)
        );
        typed(&mut picker, "orbit");
        let orbit = ProjectName::parse("orbit").unwrap();
        assert_eq!(
            press(&mut picker, KeyCode::Enter),
            renamed(
                Machine::Local,
                menu::Rename::Project(project("lune", 1).id(), orbit)
            )
        );

        down_to(&mut picker, "notes");
        assert!(
            picker
                .keys(luned::keys::SingleKeyShortcuts::Enabled)
                .contains(&(Hint::Ctrl('r'), "Rename")),
            "an empty housed project offers Ctrl r: {:?}",
            picker.keys(luned::keys::SingleKeyShortcuts::Enabled)
        );
        control(&mut picker, 'r');
        typed(&mut picker, "jots");
        let jots = ProjectName::parse("jots").unwrap();
        assert_eq!(
            press(&mut picker, KeyCode::Enter),
            renamed(
                Machine::Local,
                menu::Rename::Project(project("notes", 2).id(), jots)
            )
        );

        down_to(&mut picker, "unopened");
        assert!(
            !picker
                .keys(luned::keys::SingleKeyShortcuts::Enabled)
                .contains(&(Hint::Ctrl('r'), "Rename")),
            "an unopened repository does not offer Ctrl r: {:?}",
            picker.keys(luned::keys::SingleKeyShortcuts::Enabled)
        );
        control(&mut picker, 'r');
        assert_eq!(
            lit(&picker),
            "unopened",
            "Ctrl r on an unopened repository stays on the list"
        );

        down_to(&mut picker, "api");
        control(&mut picker, 'r');
        typed(&mut picker, "gateway");
        let gateway = ProjectName::parse("gateway").unwrap();
        assert_eq!(
            press(&mut picker, KeyCode::Enter),
            renamed(
                nixos(),
                menu::Rename::Project(project("api", 3).id(), gateway)
            )
        );

        typed(&mut picker, "/tmp/new-project");
        assert!(
            !picker
                .keys(luned::keys::SingleKeyShortcuts::Enabled)
                .contains(&(Hint::Ctrl('r'), "Rename")),
            "a typed folder does not offer Ctrl r: {:?}",
            picker.keys(luned::keys::SingleKeyShortcuts::Enabled)
        );
        control(&mut picker, 'r');
        assert_eq!(
            lit(&picker),
            "+ /tmp/new-project",
            "Ctrl r on a typed folder stays on the list"
        );
    }

    #[test]
    fn key_same_matches_by_project_id_and_rejects_mismatched_identities() {
        let dir = projects::Dir::parse("/home/you/lune").unwrap();
        let lune = ProjectKey::Housed {
            on: Machine::Local,
            dir: dir.clone(),
            goes: Goes::Home(project("lune", 1)),
        };
        let renamed = ProjectKey::Housed {
            on: Machine::Local,
            dir: dir.clone(),
            goes: Goes::Home(project("moon", 1)),
        };
        let other_id = ProjectKey::Housed {
            on: Machine::Local,
            dir: dir.clone(),
            goes: Goes::Home(project("lune", 2)),
        };
        let remote = ProjectKey::Housed {
            on: nixos(),
            dir,
            goes: Goes::Home(project("lune", 1)),
        };
        let machine = Key::Machine { on: Machine::Local };
        let repo = repository("/home/you/lune/alpha");
        let repo_alpha = ProjectKey::Repository {
            on: Machine::Local,
            repository: repo.clone(),
            name: ProjectName::parse("alpha").unwrap(),
        };
        let repo_disambiguated = ProjectKey::Repository {
            on: Machine::Local,
            repository: repo.clone(),
            name: ProjectName::parse("alpha-2").unwrap(),
        };
        let repo_other = ProjectKey::Repository {
            on: Machine::Local,
            repository: repository("/home/you/lune/beta"),
            name: ProjectName::parse("alpha").unwrap(),
        };
        let repo_remote = ProjectKey::Repository {
            on: nixos(),
            repository: repo,
            name: ProjectName::parse("alpha").unwrap(),
        };

        assert!(lune.same(&renamed));
        assert!(!lune.same(&other_id));
        assert!(!lune.same(&remote));
        assert!(machine.same(&Key::Machine { on: Machine::Local }));
        assert!(!machine.same(&Key::Machine { on: nixos() }));
        assert!(repo_alpha.same(&repo_disambiguated));
        assert!(!repo_alpha.same(&repo_other));
        assert!(!repo_alpha.same(&repo_remote));
        assert!(!repo_alpha.same(&lune));
    }

    #[test]
    fn renaming_a_project_from_the_palette_names_the_project_and_matches_the_projects_picker() {
        let mut picker = palette(Origin::Views);
        typed(&mut picker, "project");
        assert_eq!(press(&mut picker, KeyCode::Enter), Picked::Nothing);
        typed(&mut picker, "rename");
        assert_eq!(keyed_action(&picker).0, "Rename…");
        assert_eq!(press(&mut picker, KeyCode::Enter), Picked::Nothing);
        let input = drawn(&picker);
        let rule = text(&input, Rect::new(0, 0, 200, 50)).join(" ");
        assert!(
            rule.contains("─ lune ─"),
            "palette project rename names the project, not the terminal: {rule}"
        );
        typed(&mut picker, "lunar");
        let lunar = ProjectName::parse("lunar").unwrap();
        assert_eq!(
            press(&mut picker, KeyCode::Enter),
            renamed(
                Machine::Local,
                menu::Rename::Project(project("lune", 1).id(), lunar)
            )
        );
    }

    #[test]
    fn preview_cache_and_row_clicks_survive_a_project_rename() {
        let listing = |name: &str| Listing {
            shelves: vec![shelved(
                Machine::Local,
                vec![housed(
                    name,
                    1,
                    vec![worktree(worktree_id(1, 1), "fix", Some(50), &[4])],
                )],
            )],
            ..Listing::default()
        };
        let mut picker = opened(listing("lune"));
        let stale_key = picker.worktrees.selected().unwrap().key.clone();
        picker.ticked(picker.due().unwrap());
        let project_id = project("lune", 1).id();
        assert_eq!(
            picker.asks(),
            [Ask::Peek {
                on: Machine::Local,
                project: project_id,
                asked: Some(terminal_key(4)),
            }]
        );
        picker.heard(Heard::Peek {
            on: Machine::Local,
            project: project_id,
            asked: Some(terminal_key(4)),
            peek: Ok((4, dump(20, 4, "hello"))),
        });

        picker.listed(listing("moon"));
        assert_eq!(
            picker.due(),
            None,
            "preview cache keeps the peek across rename"
        );
        let (_, preview) = parts();
        let shown = text(&drawn(&picker), preview);
        assert_eq!(shown[2], "hello");

        assert_eq!(
            picker.click(
                Pick::Row(stale_key),
                luned::keys::SingleKeyShortcuts::Enabled
            ),
            Picked::Go {
                on: Machine::Local,
                place: Place::Worktree(WorktreePlace {
                    project: project("moon", 1),
                    worktree: worktree_id(1, 1),
                }),
            }
        );
    }

    #[test]
    fn palette_worktree_rename_and_new_worktree_name_their_targets() {
        let mut picker = palette(Origin::Views);
        typed(&mut picker, "worktree");
        assert_eq!(press(&mut picker, KeyCode::Enter), Picked::Nothing);
        typed(&mut picker, "rename");
        assert_eq!(keyed_action(&picker).0, "Rename…");
        assert_eq!(press(&mut picker, KeyCode::Enter), Picked::Nothing);
        let rule = text(&drawn(&picker), Rect::new(0, 0, 200, 50)).join(" ");
        assert!(
            rule.contains("─ fix ─") && !rule.contains("terminal"),
            "palette worktree rename names the worktree, not the terminal: {rule}"
        );
        assert_eq!(press(&mut picker, KeyCode::Esc), Picked::Nothing);

        let mut picker = palette(Origin::Views);
        typed(&mut picker, "worktree");
        assert_eq!(press(&mut picker, KeyCode::Enter), Picked::Nothing);
        typed(&mut picker, "new");
        assert_eq!(keyed_action(&picker).0, "New…");
        assert_eq!(press(&mut picker, KeyCode::Enter), Picked::Nothing);
        let rule = text(&drawn(&picker), Rect::new(0, 0, 200, 50)).join(" ");
        assert!(
            rule.contains("─ lune ─") && !rule.contains("terminal"),
            "palette new worktree names the project, not the terminal: {rule}"
        );
    }

    #[test]
    fn worktrees_picker_shows_rename_hint_only_on_renameable_rows() {
        let mut picker = opened(works());
        assert!(
            picker
                .keys(luned::keys::SingleKeyShortcuts::Enabled)
                .contains(&(Hint::Ctrl('r'), "Rename")),
            "a worktree row offers Ctrl r: {:?}",
            picker.keys(luned::keys::SingleKeyShortcuts::Enabled)
        );
        typed(&mut picker, "new-branch");
        assert!(
            !picker
                .keys(luned::keys::SingleKeyShortcuts::Enabled)
                .contains(&(Hint::Ctrl('r'), "Rename")),
            "a typed new branch does not offer Ctrl r: {:?}",
            picker.keys(luned::keys::SingleKeyShortcuts::Enabled)
        );

        let empty_machine = Listing {
            shelves: vec![
                shelved(Machine::Local, Vec::new()),
                shelved(nixos(), Vec::new()),
            ],
            ..two_machines()
        };
        let machine_picker = opened(empty_machine);
        assert!(
            !machine_picker
                .keys(luned::keys::SingleKeyShortcuts::Enabled)
                .contains(&(Hint::Ctrl('r'), "Rename")),
            "a machine row does not offer Ctrl r: {:?}",
            machine_picker.keys(luned::keys::SingleKeyShortcuts::Enabled)
        );
    }

    fn skill(name: &str, description: &str) -> skills::Skill {
        skills::Skill {
            name: skills::Name::new(name.to_owned()).expect("a name"),
            description: description.to_owned(),
            runs: skills::Runs::ForAnyone,
        }
    }

    fn opened_skill_search(picker: &mut Picker) {
        typed(picker, "agent");
        assert_eq!(press(picker, KeyCode::Enter), Picked::Nothing);
        typed(picker, "search");
        assert_eq!(keyed_action(picker).0, "Search skills…");
        assert_eq!(press(picker, KeyCode::Enter), Picked::Nothing);
    }

    fn ask_id(n: u64) -> skills::AskId {
        skills::AskId::of(n).expect("test ask id is non-zero")
    }

    #[test]
    fn search_skills_from_the_palette_chains_in_the_box_and_keeps_query_on_back() {
        let mut picker = palette(Origin::Views);
        let _ = picker.asks();
        opened_skill_search(&mut picker);

        assert_eq!(
            picker.asks(),
            [Ask::Skills {
                on: Machine::Local,
                dir: directory("/home/you/fix"),
                agent: agents::Harness::ClaudeCode,
                ask: ask_id(1),
            }]
        );
        let finding = said(&picker);
        assert!(finding.contains("─ Skills ─"), "{finding}");
        assert!(finding.contains("finding skills…"), "{finding}");
        assert!(
            finding.contains("lune › fix · terminal 3"),
            "aimed target stays over the input: {finding}"
        );
        assert!(finding.contains("claude"), "{finding}");
        assert_eq!(
            picker.keys(luned::keys::SingleKeyShortcuts::Enabled),
            vec![
                (Hint::Moves, "Move"),
                (Hint::Enter, "Start"),
                (Hint::Tab, "claude"),
                (Hint::Esc, "Back"),
            ]
        );
        assert_eq!(
            press(&mut picker, KeyCode::Enter),
            Picked::Nothing,
            "Enter while finding does nothing"
        );

        let found = vec![
            skill("code-review", "Review changes since a fixed point."),
            skill("tigerstyle", "Review code as TigerBeetle writes it."),
        ];
        assert_eq!(
            picker.heard(Heard::Skills {
                agent: agents::Harness::ClaudeCode,
                ask: ask_id(1),
                skills: Ok(found.clone()),
            }),
            Picked::Nothing
        );
        let listed = said(&picker);
        assert!(listed.contains("1/2"), "{listed}");
        assert!(listed.contains("/code-review"), "{listed}");
        assert!(listed.contains("/tigerstyle"), "{listed}");
        assert!(listed.contains("<ENTER> Start"), "{listed}");

        typed(&mut picker, "ti");
        let narrowed = said(&picker);
        assert!(narrowed.contains("1/1"), "{narrowed}");
        assert!(narrowed.contains("/tigerstyle"), "{narrowed}");
        assert!(!narrowed.contains("/code-review"), "{narrowed}");

        assert_eq!(press(&mut picker, KeyCode::Backspace), Picked::Nothing);
        assert_eq!(press(&mut picker, KeyCode::Backspace), Picked::Nothing);
        assert!(said(&picker).contains("1/2"), "popping stays in skills");
        assert_eq!(
            press(&mut picker, KeyCode::Backspace),
            Picked::Nothing,
            "Backspace on empty input returns to palette list"
        );
        assert_eq!(
            keyed_action(&picker).0,
            "Search skills…",
            "palette keeps the filtered query after Backspace"
        );

        assert_eq!(press(&mut picker, KeyCode::Enter), Picked::Nothing);
        assert_eq!(
            picker.asks(),
            [Ask::Skills {
                on: Machine::Local,
                dir: directory("/home/you/fix"),
                agent: agents::Harness::ClaudeCode,
                ask: ask_id(2),
            }]
        );
        picker.paste("rev\n");
        assert_eq!(
            picker.heard(Heard::Skills {
                agent: agents::Harness::ClaudeCode,
                ask: ask_id(1),
                skills: Ok(found.clone()),
            }),
            Picked::Nothing
        );
        assert!(
            said(&picker).contains("finding skills…"),
            "stale ask reply is ignored"
        );
        assert_eq!(
            press(&mut picker, KeyCode::Esc),
            Picked::Nothing,
            "Esc returns to palette list even with text typed"
        );
        assert_eq!(
            keyed_action(&picker).0,
            "Search skills…",
            "palette keeps the filtered query after Esc"
        );

        assert_eq!(press(&mut picker, KeyCode::Enter), Picked::Nothing);
        let _ = picker.asks();
        assert_eq!(
            press(&mut picker, KeyCode::Tab),
            Picked::KeepAgent(agents::Harness::Pi)
        );
        assert_eq!(
            picker.asks(),
            [Ask::Skills {
                on: Machine::Local,
                dir: directory("/home/you/fix"),
                agent: agents::Harness::Pi,
                ask: ask_id(4),
            }]
        );
        assert_eq!(
            picker.heard(Heard::Skills {
                agent: agents::Harness::ClaudeCode,
                ask: ask_id(3),
                skills: Ok(found),
            }),
            Picked::Nothing
        );
        assert!(said(&picker).contains("finding skills…"));
        assert_eq!(
            picker.heard(Heard::Skills {
                agent: agents::Harness::Pi,
                ask: ask_id(4),
                skills: Ok(vec![
                    skill("code-review", "Review changes."),
                    skill("tdd", "Test-driven development."),
                ]),
            }),
            Picked::Nothing
        );
        picker.scroll(1);
        assert!(said(&picker).contains("2/2"));
        let expected = Done::Open {
            on: Machine::Local,
            placing: Placing::Tab,
            session: fix().project.listed().clone(),
            view: ViewKey::terminal(3),
            opens: projects::Opens::Command(
                agents::on_skill(
                    agents::Harness::Pi,
                    skills::NameRef::from_static("tdd"),
                    None,
                )
                .unwrap(),
            ),
        };
        assert_eq!(
            press(&mut picker, KeyCode::Enter),
            Picked::Done {
                done: expected,
                origin: Origin::Views,
            }
        );

        assert_eq!(press(&mut picker, KeyCode::Enter), Picked::Nothing);
        let _ = picker.asks();
        assert_eq!(
            super_k(&mut picker),
            Picked::Close,
            "Super+k closes the palette while in skills search"
        );
    }

    #[test]
    fn clicking_a_skill_in_the_palette_starts_it_and_worktree_or_unsaid_targets_match_menu() {
        let mut picker = palette(Origin::Views);
        let _ = picker.asks();
        opened_skill_search(&mut picker);
        let _ = picker.asks();
        picker.heard(Heard::Skills {
            agent: agents::Harness::ClaudeCode,
            ask: ask_id(1),
            skills: Ok(vec![
                skill("code-review", "Review changes."),
                skill("tigerstyle", "TigerStyle review."),
            ]),
        });
        let area = Rect::new(0, 0, 200, 50);
        let mut buffer = Buffer::empty(area);
        let (Drawn::Picker { spots, .. }, _, _) = picker.draw(
            &mut buffer,
            area,
            UNIX_EPOCH,
            luned::keys::SingleKeyShortcuts::Enabled,
        ) else {
            panic!("palette draws a picker");
        };
        let tigerstyle = skills::Name::new("tigerstyle".to_owned()).unwrap();
        let clicked = (0..area.height)
            .flat_map(|y| (0..area.width).map(move |x| ratatui::layout::Position::new(x, y)))
            .find_map(|pos| {
                spots
                    .at(pos)
                    .filter(|pick| **pick == Pick::Skill(tigerstyle.clone()))
            })
            .cloned()
            .expect("the rendered skills list has a clickable spot for tigerstyle");
        let expected = Done::Open {
            on: Machine::Local,
            placing: Placing::Tab,
            session: fix().project.listed().clone(),
            view: ViewKey::terminal(3),
            opens: projects::Opens::Command(
                agents::on_skill(
                    agents::Harness::ClaudeCode,
                    skills::NameRef::from_static("tigerstyle"),
                    None,
                )
                .unwrap(),
            ),
        };
        assert_eq!(
            picker.click(clicked, luned::keys::SingleKeyShortcuts::Enabled),
            Picked::Done {
                done: expected,
                origin: Origin::Views,
            }
        );
        assert_eq!(
            keyed_action(&picker).0,
            "Search skills…",
            "clicking a skill resets stage back to palette search like Enter"
        );

        let worktree_palette = Palette {
            context: Context::of_worktree(
                Machine::Local,
                directory("/home/you"),
                fix_worktree_row(),
                Origin::Sidebar,
            ),
            agent: agents::Picked::ByYou(agents::Harness::ClaudeCode),
        };
        let mut picker = palette_on(works(), worktree_palette);
        let _ = picker.asks();
        opened_skill_search(&mut picker);
        assert_eq!(
            picker.asks(),
            [Ask::Skills {
                on: Machine::Local,
                dir: directory("/home/you/fix"),
                agent: agents::Harness::ClaudeCode,
                ask: ask_id(1),
            }]
        );
        picker.heard(Heard::Skills {
            agent: agents::Harness::ClaudeCode,
            ask: ask_id(1),
            skills: Ok(vec![skill("code-review", "Review changes.")]),
        });
        assert_eq!(
            press(&mut picker, KeyCode::Enter),
            Picked::Done {
                done: Done::OpenIn {
                    on: Machine::Local,
                    placing: Placing::Tab,
                    worktree: fix().worktree,
                    opens: projects::Opens::Command(
                        agents::on_skill(
                            agents::Harness::ClaudeCode,
                            skills::NameRef::from_static("code-review"),
                            None,
                        )
                        .unwrap(),
                    ),
                },
                origin: Origin::Sidebar,
            }
        );

        let unsaid_view = ViewRow {
            key: terminal_key(3),
            ran: Ran::Unhooked,
            shelved: None,
        };
        let unsaid_palette = Palette {
            context: Context::of_view(
                Machine::Local,
                directory("/home/you"),
                fix_worktree_row(),
                unsaid_view,
                Origin::Views,
            ),
            agent: agents::Picked::ByYou(agents::Harness::ClaudeCode),
        };
        let mut picker = palette_on(works(), unsaid_palette);
        let _ = picker.asks();
        opened_skill_search(&mut picker);
        assert!(picker.asks().is_empty(), "unsaid cwd asks no skills");
        assert_eq!(
            picker.skills_asked, None,
            "refused SearchSkills does not bump skills_asked"
        );
        let shown = said(&picker);
        assert!(
            shown.contains("does not know yet where terminal 3 works"),
            "{shown}"
        );
    }

    #[test]
    fn search_skills_in_the_palette_shows_failed_empty_and_no_match_notes() {
        let mut picker = palette(Origin::Views);
        let _ = picker.asks();
        opened_skill_search(&mut picker);
        let _ = picker.asks();
        picker.heard(Heard::Skills {
            agent: agents::Harness::ClaudeCode,
            ask: ask_id(1),
            skills: Err("daemon unreachable".to_owned()),
        });
        assert!(said(&picker).contains("daemon unreachable"));
        assert_eq!(press(&mut picker, KeyCode::Enter), Picked::Nothing);

        press(&mut picker, KeyCode::Esc);
        press(&mut picker, KeyCode::Enter);
        let _ = picker.asks();
        picker.heard(Heard::Skills {
            agent: agents::Harness::ClaudeCode,
            ask: ask_id(2),
            skills: Ok(Vec::new()),
        });
        assert!(said(&picker).contains("no skills here"));

        press(&mut picker, KeyCode::Esc);
        press(&mut picker, KeyCode::Enter);
        let _ = picker.asks();
        picker.heard(Heard::Skills {
            agent: agents::Harness::ClaudeCode,
            ask: ask_id(3),
            skills: Ok(vec![skill("code-review", "Review changes.")]),
        });
        typed(&mut picker, "zzz");
        assert!(said(&picker).contains("no match"));
        assert_eq!(press(&mut picker, KeyCode::Enter), Picked::Nothing);
    }

    #[test]
    fn rapid_tab_switches_coalesce_pending_skills_asks_and_leaving_cancels_them() {
        let mut picker = palette(Origin::Views);
        let _ = picker.asks();
        opened_skill_search(&mut picker);
        assert_eq!(
            press(&mut picker, KeyCode::Tab),
            Picked::KeepAgent(agents::Harness::Pi)
        );
        assert_eq!(
            press(&mut picker, KeyCode::Tab),
            Picked::KeepAgent(agents::Harness::Antigravity)
        );
        assert_eq!(
            picker.asks(),
            [Ask::Skills {
                on: Machine::Local,
                dir: directory("/home/you/fix"),
                agent: agents::Harness::Antigravity,
                ask: ask_id(3),
            }],
            "queued obsolete skills asks are replaced by the latest ask"
        );

        assert_eq!(press(&mut picker, KeyCode::Esc), Picked::Nothing);
        assert_eq!(press(&mut picker, KeyCode::Enter), Picked::Nothing);
        assert_eq!(press(&mut picker, KeyCode::Esc), Picked::Nothing);
        assert!(
            picker.asks().is_empty(),
            "leaving skills chain before asks are drained cancels queued Ask::Skills"
        );
    }

    #[test]
    fn search_paste_bounds_picker_term_to_typed_bytes_max() {
        let mut picker = palette(Origin::Views);
        let oversized = format!("\n{}\t", "a".repeat(TYPED_BYTES_MAX + 64));
        picker.paste(&oversized);
        assert_eq!(picker.term.as_str().len(), TYPED_BYTES_MAX);
    }

    fn lit_in_palette(picker: &Picker) -> String {
        let (_, lit) = shown_actions(picker);
        named(&lit.unwrap_or_default())
    }

    fn down_in_palette(picker: &mut Picker, row: &str) {
        for _ in 0..10 {
            if lit_in_palette(picker) == row {
                return;
            }
            press(picker, KeyCode::Down);
        }
        panic!("no palette row {row}: {:?}", shown_actions(picker).0);
    }

    fn under_cursor(picker: &Picker) -> String {
        let over = Rect::new(0, 0, 200, 50);
        let mut buffer = Buffer::empty(over);
        let (_, _, cursor) = picker.draw(
            &mut buffer,
            over,
            now(),
            luned::keys::SingleKeyShortcuts::Enabled,
        );
        let cursor = cursor.expect("a picker that takes text places its cursor");
        buffer[cursor.position].symbol().to_owned()
    }

    #[test]
    fn project_query_and_prompt_draw_the_cursor_where_they_edit() {
        let mut picker = palette(Origin::Views);
        typed(&mut picker, "worktree");
        press(&mut picker, KeyCode::Enter);
        typed(&mut picker, "in");
        press(&mut picker, KeyCode::Enter);

        typed(&mut picker, "ntes");
        for _ in 0..3 {
            press(&mut picker, KeyCode::Left);
        }
        assert_eq!(under_cursor(&picker), "t");
        typed(&mut picker, "o");
        assert_eq!(under_cursor(&picker), "t");
        assert_eq!(lit_in_palette(&picker), "notes");

        press(&mut picker, KeyCode::Enter);
        typed(&mut picker, "fx");
        press(&mut picker, KeyCode::Left);
        assert_eq!(under_cursor(&picker), "x");
        typed(&mut picker, "i");
        assert_eq!(under_cursor(&picker), "x");
        press(&mut picker, KeyCode::Home);
        assert_eq!(under_cursor(&picker), "f");
        assert!(said(&picker).contains(" fix "));
    }

    #[test]
    fn palette_new_worktree_in_chains_project_and_branch_with_back_stepping() {
        let mut picker = palette(Origin::Views);
        typed(&mut picker, "worktree");
        assert_eq!(press(&mut picker, KeyCode::Enter), Picked::Nothing);
        typed(&mut picker, "in");
        assert_eq!(keyed_action(&picker).0, "New in…");
        assert_eq!(press(&mut picker, KeyCode::Enter), Picked::Nothing);

        let step1 = said(&picker);
        assert!(step1.contains("─ New worktree"), "{step1}");
        assert!(step1.contains("─ Project ─"), "{step1}");
        assert!(
            picker
                .keys(luned::keys::SingleKeyShortcuts::Enabled)
                .contains(&(Hint::Enter, "Next"))
                && picker
                    .keys(luned::keys::SingleKeyShortcuts::Enabled)
                    .contains(&(Hint::Esc, "Back")),
            "step 1 hints: {:?}",
            picker.keys(luned::keys::SingleKeyShortcuts::Enabled)
        );
        assert_eq!(lit_in_palette(&picker), "lune");

        typed(&mut picker, "no");
        assert_eq!(lit_in_palette(&picker), "notes");

        assert_eq!(press(&mut picker, KeyCode::Backspace), Picked::Nothing);
        assert_eq!(lit_in_palette(&picker), "notes");

        assert_eq!(press(&mut picker, KeyCode::Enter), Picked::Nothing);
        let step2 = said(&picker);
        assert!(step2.contains("─ New worktree ─"), "{step2}");
        assert!(step2.contains("─ notes ─"), "{step2}");
        assert!(step2.contains("its branch:"), "{step2}");
        assert!(
            picker
                .keys(luned::keys::SingleKeyShortcuts::Enabled)
                .contains(&(Hint::Enter, "Make"))
                && picker
                    .keys(luned::keys::SingleKeyShortcuts::Enabled)
                    .contains(&(Hint::Esc, "Back")),
            "step 2 hints: {:?}",
            picker.keys(luned::keys::SingleKeyShortcuts::Enabled)
        );

        typed(&mut picker, "fx");
        assert_eq!(press(&mut picker, KeyCode::Backspace), Picked::Nothing);
        assert!(said(&picker).contains("─ notes ─"));

        assert_eq!(press(&mut picker, KeyCode::Esc), Picked::Nothing);
        assert!(said(&picker).contains("─ Project ─"));
        assert_eq!(lit_in_palette(&picker), "notes");

        assert_eq!(press(&mut picker, KeyCode::Enter), Picked::Nothing);
        assert!(said(&picker).contains("─ notes ─"));
        assert_eq!(press(&mut picker, KeyCode::Backspace), Picked::Nothing);
        assert!(said(&picker).contains("─ Project ─"));
        assert_eq!(lit_in_palette(&picker), "notes");

        assert_eq!(press(&mut picker, KeyCode::Esc), Picked::Nothing);
        assert_eq!(picker.term.as_str(), "in");
        assert_eq!(keyed_action(&picker).0, "New in…");

        assert_eq!(press(&mut picker, KeyCode::Enter), Picked::Nothing);
        assert_eq!(lit_in_palette(&picker), "lune");
        assert_eq!(press(&mut picker, KeyCode::Backspace), Picked::Nothing);
        assert_eq!(picker.term.as_str(), "in");
        assert_eq!(keyed_action(&picker).0, "New in…");

        assert_eq!(press(&mut picker, KeyCode::Enter), Picked::Nothing);
        down_in_palette(&mut picker, "notes");
        assert_eq!(press(&mut picker, KeyCode::Enter), Picked::Nothing);
        typed(&mut picker, "feat/chain");
        let branch = Branch::parse("feat/chain").unwrap();
        assert_eq!(
            press(&mut picker, KeyCode::Enter),
            Picked::Done {
                done: Done::Worktree(Machine::Local, project("notes", 2).id(), branch),
                origin: Origin::Views,
            }
        );
    }

    #[test]
    fn palette_new_worktree_in_handles_plain_folders_repositories_remotes_and_machine_focus() {
        let mut listing = Listing {
            shelves: vec![
                shelved(
                    Machine::Local,
                    vec![
                        housed_folder(
                            "plain",
                            1,
                            worktree(worktree_id(1, 1), "plain", Some(50), &[1]),
                        ),
                        housed("notes", 2, Vec::new()),
                    ],
                ),
                shelved(nixos(), vec![housed("api", 3, Vec::new())]),
            ],
            ..two_machines()
        };
        listing.here = None;

        let mut picker = palette_on(listing, at_host());
        typed(&mut picker, "worktree");
        assert_eq!(press(&mut picker, KeyCode::Enter), Picked::Nothing);
        typed(&mut picker, "in");
        assert_eq!(keyed_action(&picker).0, "New in…");
        assert_eq!(press(&mut picker, KeyCode::Enter), Picked::Nothing);

        picker.heard(heard_here(Ok(vec![repository("/home/you/lune/unkept")])));
        picker.heard(heard_there(2, Ok(Vec::new())));

        assert_eq!(lit_in_palette(&picker), "plain");
        assert_eq!(press(&mut picker, KeyCode::Enter), Picked::Nothing);
        let refused = projects::folder_has_one_worktree(project("plain", 1).listed().name());
        assert!(said(&picker).contains(&refused), "{}", said(&picker));
        assert!(said(&picker).contains("─ Project ─"));

        down_in_palette(&mut picker, "api");
        assert_eq!(press(&mut picker, KeyCode::Enter), Picked::Nothing);
        assert!(
            said(&picker).contains("─ api on nixos ─"),
            "{}",
            said(&picker)
        );
        typed(&mut picker, "fix-remote");
        assert_eq!(
            press(&mut picker, KeyCode::Enter),
            Picked::Done {
                done: Done::Worktree(
                    nixos(),
                    project("api", 3).id(),
                    Branch::parse("fix-remote").unwrap()
                ),
                origin: Origin::Views,
            }
        );

        let mut picker = Picker::new_worktree_in(1, two_machines(), Machine::Local, at_host());
        picker.heard(heard_here(Ok(vec![repository("/home/you/lune/unkept")])));
        picker.heard(heard_there(2, Ok(Vec::new())));
        down_in_palette(&mut picker, "unkept");
        assert_eq!(press(&mut picker, KeyCode::Enter), Picked::Nothing);
        assert!(said(&picker).contains("─ unkept ─"), "{}", said(&picker));
        typed(&mut picker, "feat/new");
        let expected_folder =
            crate::worktrees::Folder::from(&projects::Dir::parse("/home/you/lune/unkept").unwrap());
        assert_eq!(
            press(&mut picker, KeyCode::Enter),
            Picked::Done {
                done: Done::WorktreeAt(
                    Machine::Local,
                    expected_folder,
                    Branch::parse("feat/new").unwrap()
                ),
                origin: Origin::Views,
            }
        );

        let mut picker = Picker::new_worktree_in(1, works(), Machine::Local, at_host());
        typed(&mut picker, "/tmp/custom-clone");
        assert_eq!(lit_in_palette(&picker), "+ /tmp/custom-clone");
        assert_eq!(press(&mut picker, KeyCode::Enter), Picked::Nothing);
        assert!(
            said(&picker).contains("─ /tmp/custom-clone ─"),
            "{}",
            said(&picker)
        );
        typed(&mut picker, "topic");
        let expected_folder = crate::worktrees::Folder::typed("/tmp/custom-clone").unwrap();
        assert_eq!(
            press(&mut picker, KeyCode::Enter),
            Picked::Done {
                done: Done::WorktreeAt(
                    Machine::Local,
                    expected_folder,
                    Branch::parse("topic").unwrap()
                ),
                origin: Origin::Views,
            }
        );
    }

    #[test]
    fn new_worktree_in_from_menu_closes_on_back_from_step_1_and_supports_clicks_and_super_k() {
        let mut picker = Picker::new_worktree_in(1, works(), Machine::Local, at_host());
        assert!(
            picker
                .keys(luned::keys::SingleKeyShortcuts::Enabled)
                .contains(&(Hint::Esc, "Close")),
            "opened from menu closes on Esc from step 1: {:?}",
            picker.keys(luned::keys::SingleKeyShortcuts::Enabled)
        );
        assert_eq!(press(&mut picker, KeyCode::Esc), Picked::Close);

        let mut picker = Picker::new_worktree_in(1, works(), Machine::Local, at_host());
        assert_eq!(press(&mut picker, KeyCode::Backspace), Picked::Close);

        let mut picker = Picker::new_worktree_in(1, works(), Machine::Local, at_host());
        let Mode::Commands {
            stage:
                CommandStage::PickProject {
                    kind: PickProjectKind::NewWorktree { rows, .. },
                    ..
                },
            ..
        } = &picker.mode
        else {
            panic!("new_worktree_in opens in NewWorktree project picker");
        };
        let notes_key = rows
            .rows
            .iter()
            .find(|row| row.shown() == "notes")
            .unwrap()
            .key
            .to_project_key();
        assert_eq!(
            picker.click(
                Pick::ProjectRow(notes_key),
                luned::keys::SingleKeyShortcuts::Enabled
            ),
            Picked::Nothing
        );
        assert!(said(&picker).contains("─ notes ─"), "{}", said(&picker));
        assert_eq!(super_k(&mut picker), Picked::Close);
    }

    #[test]
    fn palette_new_worktree_in_aims_at_context_remote_machine() {
        let listing = Listing {
            shelves: vec![
                shelved(Machine::Local, vec![housed("local-app", 1, Vec::new())]),
                shelved(nixos(), vec![housed("remote-api", 2, Vec::new())]),
            ],
            ..two_machines()
        };
        let remote_palette = Palette {
            context: Context::of_machine(nixos(), Origin::Views),
            agent: agents::Picked::ByYou(agents::Harness::ClaudeCode),
        };
        let mut picker = Picker::open(1, List::Actions, listing, Machine::Local, remote_palette);
        typed(&mut picker, "worktree");
        assert_eq!(press(&mut picker, KeyCode::Enter), Picked::Nothing);
        typed(&mut picker, "in");
        assert_eq!(keyed_action(&picker).0, "New in…");
        assert_eq!(press(&mut picker, KeyCode::Enter), Picked::Nothing);
        assert_eq!(lit_in_palette(&picker), "remote-api");
    }

    #[test]
    fn pasting_in_project_picking_clears_plain_folder_refusal_error() {
        let listing = Listing {
            shelves: vec![shelved(
                Machine::Local,
                vec![
                    housed_folder(
                        "plain",
                        1,
                        worktree(worktree_id(1, 1), "plain", Some(50), &[1]),
                    ),
                    housed("notes", 2, Vec::new()),
                ],
            )],
            ..works()
        };
        let mut picker = Picker::new_worktree_in(1, listing, Machine::Local, at_host());
        assert_eq!(lit_in_palette(&picker), "plain");
        assert_eq!(press(&mut picker, KeyCode::Enter), Picked::Nothing);
        let refused = projects::folder_has_one_worktree(project("plain", 1).listed().name());
        assert!(said(&picker).contains(&refused), "{}", said(&picker));

        picker.paste("notes\n");
        assert!(!said(&picker).contains(&refused), "{}", said(&picker));
        assert_eq!(lit_in_palette(&picker), "notes");
    }

    #[test]
    fn palette_close_asks_in_its_own_box_and_back_keeps_query() {
        let mut picker = palette(Origin::Sidebar);
        typed(&mut picker, "terminal");
        press(&mut picker, KeyCode::Enter);
        typed(&mut picker, "close");
        let planning = Picked::Plan {
            on: Machine::Local,
            session: fix().project.listed().clone(),
            scope: close::Scope::View(ViewKey::terminal(3)),
        };
        assert_eq!(press(&mut picker, KeyCode::Enter), planning);

        let view = ViewKey::terminal(3);
        let act = Act::View(view);
        let busy_plan = || Plan::of(act.clone(), Ok(&[(view.key(), close::Doing::Busy)]));
        assert_eq!(picker.planned(Ok(busy_plan())), Picked::Nothing);

        let box_text = said(&picker);
        assert!(box_text.contains("─ Terminal ─"), "{box_text}");
        assert!(
            box_text.contains("Close the view? 1 agent, 1 busy"),
            "{box_text}"
        );
        assert!(box_text.contains("lune › fix · terminal 3"), "{box_text}");

        let repeat_y =
            KeyEvent::new_with_kind(KeyCode::Char('y'), KeyModifiers::NONE, KeyEventKind::Repeat);
        assert_eq!(
            picker.key(&repeat_y, luned::keys::SingleKeyShortcuts::Enabled),
            Picked::Nothing
        );
        assert!(said(&picker).contains("Close the view? 1 agent, 1 busy"));

        for back_key in [KeyCode::Backspace, KeyCode::Char('n'), KeyCode::Esc] {
            assert_eq!(press(&mut picker, back_key), Picked::Nothing);
            assert_eq!(
                picker.term.as_str(),
                "close",
                "query kept after {back_key:?}"
            );
            assert_eq!(keyed_action(&picker).0, "Close");
            assert_eq!(press(&mut picker, KeyCode::Enter), planning);
            assert_eq!(picker.planned(Ok(busy_plan())), Picked::Nothing);
        }

        assert_eq!(press(&mut picker, KeyCode::Char('y')), planning);
        let waiting_plan = Plan::of(act.clone(), Ok(&[(view.key(), close::Doing::Waiting)]));
        assert_eq!(picker.planned(Ok(waiting_plan)), Picked::Nothing);
        assert!(said(&picker).contains("Close the view? 1 agent, 1 waiting"));

        assert_eq!(press(&mut picker, KeyCode::Char('y')), planning);
        let waiting_again = Plan::of(act.clone(), Ok(&[(view.key(), close::Doing::Waiting)]));
        assert_eq!(
            picker.planned(Ok(waiting_again)),
            Picked::Done {
                done: Done::Act(Machine::Local, act.clone()),
                origin: Origin::Sidebar,
            }
        );

        let mut idle_picker = palette(Origin::Views);
        typed(&mut idle_picker, "terminal");
        press(&mut idle_picker, KeyCode::Enter);
        typed(&mut idle_picker, "close");
        assert_eq!(press(&mut idle_picker, KeyCode::Enter), planning);
        let idle_plan = Plan::of(act.clone(), Ok(&[(view.key(), close::Doing::Idle)]));
        assert_eq!(
            idle_picker.planned(Ok(idle_plan)),
            Picked::Done {
                done: Done::Act(Machine::Local, act),
                origin: Origin::Views,
            }
        );

        let mut project_picker = palette(Origin::Views);
        typed(&mut project_picker, "project");
        press(&mut project_picker, KeyCode::Enter);
        typed(&mut project_picker, "close");
        assert_eq!(
            press(&mut project_picker, KeyCode::Enter),
            Picked::Plan {
                on: Machine::Local,
                session: fix().project.listed().clone(),
                scope: close::Scope::Project,
            }
        );
        let project_act = Act::Project {
            session: SessionName::parse("lune").unwrap(),
            project: fix().project.id(),
            worktrees: vec![fix().worktree],
            seen: Vec::new(),
        };
        let project_plan = Plan::of(project_act, Ok(&[]));
        assert_eq!(project_picker.planned(Ok(project_plan)), Picked::Nothing);
        let box_text = said(&project_picker);
        assert!(box_text.contains("─ Project ─"), "{box_text}");
        assert!(
            box_text.contains("Close project lune? no agent"),
            "{box_text}"
        );
        assert_eq!(super_k(&mut project_picker), Picked::Close);
    }

    #[test]
    fn palette_close_plan_error_restores_search_with_message() {
        let mut picker = palette(Origin::Sidebar);
        typed(&mut picker, "terminal");
        press(&mut picker, KeyCode::Enter);
        typed(&mut picker, "close");
        let planning = Picked::Plan {
            on: Machine::Local,
            session: fix().project.listed().clone(),
            scope: close::Scope::View(ViewKey::terminal(3)),
        };
        assert_eq!(press(&mut picker, KeyCode::Enter), planning);

        let gone = "view terminal 3 is no longer open";
        assert_eq!(picker.planned(Err(gone.to_owned())), Picked::Nothing);
        assert!(
            matches!(
                &picker.mode,
                Mode::Commands {
                    stage: CommandStage::Search {
                        error: Some(error),
                        ..
                    },
                    ..
                } if error == gone
            ),
            "command mode should restore Search with the plan error"
        );
        assert!(said(&picker).contains(gone), "{}", said(&picker));
        assert_eq!(picker.term.as_str(), "close");
    }

    #[test]
    fn palette_delete_merged_waits_asks_and_prunes_in_its_own_box() {
        let mut wt = fix_worktree_row();
        wt.repository = Some("/home/you/lune".to_owned());
        let context =
            Context::of_worktree(Machine::Local, directory("/home/you"), wt, Origin::Views);
        let make_picker = || {
            let mut picker = palette_on(
                works(),
                Palette {
                    context: context.clone(),
                    agent: agents::Picked::ByYou(agents::Harness::ClaudeCode),
                },
            );
            typed(&mut picker, "worktree");
            press(&mut picker, KeyCode::Enter);
            typed(&mut picker, "delete merged");
            picker
        };

        let sample_plan = |goes: bool| {
            let head =
                lune_domain::flows::GitOid::parse("abcabcabcabcabcabcabcabcabcabcabcabcabca")
                    .unwrap();
            let goes = if goes {
                vec![prunes::Goes {
                    folder: directory("/home/you/lune-old"),
                    branch: prunes::ShortBranch::parse("old").unwrap(),
                    head,
                    number: lune_protocol::github::PullNumber::of(12).unwrap(),
                    bytes: Some(2048),
                    pushed: prunes::Pushed::Nowhere,
                }]
            } else {
                Vec::new()
            };
            prunes::Plan {
                repository: "/home/you/lune".to_owned(),
                goes,
                kept: Vec::new(),
                unasked: Vec::new(),
            }
        };

        let mut picker = make_picker();
        let Picked::StartWait(start) = press(&mut picker, KeyCode::Enter) else {
            panic!("Delete merged should start waiting");
        };
        let menu = MenuId::of(1);
        let Some((started_menu, on, wants)) = picker.admit_wait(*start, || Ok(WaitSlot::of(menu)))
        else {
            panic!("Delete merged wait should be admitted");
        };
        assert_eq!(started_menu, menu);
        assert_eq!(on, Machine::Local);
        assert_eq!(
            wants,
            WaitingWants::Prunes {
                dir: directory("/home/you/fix")
            }
        );
        assert!(picker.awaits(menu));
        let mut buffer = Buffer::empty(Rect::new(0, 0, 200, 50));
        let (_, cadence, _) = picker.draw(
            &mut buffer,
            Rect::new(0, 0, 200, 50),
            UNIX_EPOCH,
            luned::keys::SingleKeyShortcuts::Enabled,
        );
        assert!(cadence.spinning(), "waiting palette spins");
        let shown = said(&picker);
        assert!(shown.contains("─ Delete merged ─"), "{shown}");
        assert!(
            shown.contains("Asking gh about the worktrees of lune…"),
            "{shown}"
        );

        assert_eq!(
            press(&mut picker, KeyCode::Backspace),
            Picked::ReleaseWait(WaitSlot::of(menu))
        );
        assert!(!picker.awaits(menu));
        assert_eq!(picker.term.as_str(), "delete merged");

        let Picked::StartWait(start) = press(&mut picker, KeyCode::Enter) else {
            panic!("Delete merged should start waiting");
        };
        assert!(
            picker
                .admit_wait(*start, || Ok(WaitSlot::of(MenuId::of(2))))
                .is_some()
        );
        assert_eq!(super_k(&mut picker), Picked::Close);
        assert!(picker.into_waiting().is_some());

        let mut picker = make_picker();
        let Picked::StartWait(start) = press(&mut picker, KeyCode::Enter) else {
            panic!("Delete merged should start waiting");
        };
        assert!(
            picker
                .admit_wait(*start, || Ok(WaitSlot::of(MenuId::of(3))))
                .is_some()
        );
        assert_eq!(
            picker.prunes(MenuId::of(3), Ok(sample_plan(false))),
            Ok((WaitSlot::of(MenuId::of(3)), Picked::Nothing))
        );
        assert!(said(&picker).contains("No merged worktree to delete"));
        assert_eq!(press(&mut picker, KeyCode::Char('y')), Picked::Nothing);
        assert!(said(&picker).contains("No merged worktree to delete"));
        assert_eq!(press(&mut picker, KeyCode::Backspace), Picked::Nothing);
        assert_eq!(picker.term.as_str(), "delete merged");

        let Picked::StartWait(start) = press(&mut picker, KeyCode::Enter) else {
            panic!("Delete merged should start waiting");
        };
        assert!(
            picker
                .admit_wait(*start, || Ok(WaitSlot::of(MenuId::of(4))))
                .is_some()
        );
        assert_eq!(
            picker.prunes(MenuId::of(4), Ok(sample_plan(true))),
            Ok((WaitSlot::of(MenuId::of(4)), Picked::Nothing))
        );
        let shown = said(&picker);
        assert!(shown.contains("Delete 1 merged worktree?"), "{shown}");
        assert!(shown.contains("lune-old"), "{shown}");
        let Picked::StartWait(start) = press(&mut picker, KeyCode::Char('y')) else {
            panic!("confirming Swept should start Pruning");
        };
        let Some((_, _, wants)) = picker.admit_wait(*start, || Ok(WaitSlot::of(MenuId::of(5))))
        else {
            panic!("Pruning wait should be admitted");
        };
        assert!(matches!(wants, WaitingWants::Prune { .. }));
        assert!(said(&picker).contains("Deleting 1 merged worktree…"));

        assert_eq!(
            picker.pruned(
                MenuId::of(5),
                Ok(prunes::Pruned::Changed(sample_plan(true)))
            ),
            Ok((WaitSlot::of(MenuId::of(5)), Picked::Nothing))
        );
        assert!(said(&picker).contains("Delete 1 merged worktree?"));

        let Picked::StartWait(start) = press(&mut picker, KeyCode::Char('y')) else {
            panic!("confirming Swept should start Pruning");
        };
        assert!(
            picker
                .admit_wait(*start, || Ok(WaitSlot::of(MenuId::of(6))))
                .is_some()
        );
        assert!(matches!(
            press(&mut picker, KeyCode::Backspace),
            Picked::KeepWaiting { slot, .. } if slot.menu() == MenuId::of(6)
        ));
        assert_eq!(picker.term.as_str(), "delete merged");

        let Picked::StartWait(start) = press(&mut picker, KeyCode::Enter) else {
            panic!("Delete merged should start waiting");
        };
        assert!(
            picker
                .admit_wait(*start, || Ok(WaitSlot::of(MenuId::of(7))))
                .is_some()
        );
        assert!(picker.prunes(MenuId::of(7), Ok(sample_plan(true))).is_ok());
        let Picked::StartWait(start) = press(&mut picker, KeyCode::Char('y')) else {
            panic!("confirming Swept should start Pruning");
        };
        assert!(
            picker
                .admit_wait(*start, || Ok(WaitSlot::of(MenuId::of(8))))
                .is_some()
        );
        let outcomes = vec![prunes::Outcome {
            folder: "/home/you/lune-old".to_owned(),
            came: prunes::Came::Stays("dirty".to_owned()),
        }];
        assert!(matches!(
            picker.pruned(MenuId::of(8), Ok(prunes::Pruned::Went(outcomes))),
            Ok((
                slot,
                Picked::Done {
                    done: Done::Warned(_),
                    origin: Origin::Views,
                },
            )) if slot.menu() == MenuId::of(8)
        ));

        let mut dup_plan = sample_plan(true);
        let mut copy = dup_plan.goes[0].clone();
        copy.number = lune_protocol::github::PullNumber::of(99).unwrap();
        dup_plan.goes.push(copy);
        let Picked::StartWait(start) = press(&mut picker, KeyCode::Enter) else {
            panic!("Delete merged should start waiting");
        };
        assert!(
            picker
                .admit_wait(*start, || Ok(WaitSlot::of(MenuId::of(9))))
                .is_some()
        );
        assert_eq!(
            picker.planned(Err("stale close plan".to_owned())),
            Picked::Nothing
        );
        assert!(
            picker.awaits(MenuId::of(9)),
            "planned outside Planning leaves an active wait intact"
        );
        assert_eq!(
            picker.prunes(MenuId::of(9), Ok(dup_plan)),
            Ok((WaitSlot::of(MenuId::of(9)), Picked::Nothing))
        );
        assert!(
            said(&picker).contains("duplicate worktrees in prune plan"),
            "{}",
            said(&picker)
        );
    }

    #[test]
    fn palette_fix_last_fix_checks_and_rebase_wait_in_its_own_box() {
        use lune_protocol::github::{PullPage, PullRequest, State};
        use lune_protocol::shell::Ending;
        use luned::rebases::{Came, Rebased, Unrebased};

        let ended = menu::Ended {
            command: Said::new("cargo test".to_owned()).unwrap(),
            ending: Some(Ending::Exited(101)),
            at: UNIX_EPOCH,
        };
        let pr = PullRequest {
            page: PullPage::parse("https://github.com/lorenzolfm/lune/pull/42").unwrap(),
            state: State::Open {
                draft: false,
                checks: None,
                mergeability: None,
            },
            stale: false,
        };
        let mut wt = fix_worktree_row();
        wt.branch = Some(Said::new("fix".to_owned()).unwrap());
        wt.repository = Some("/home/you/lune".to_owned());
        wt.pull_request = Some(pr);
        let mut view = fix_view_row();
        view.ran = Ran::Ended(ended.clone());
        let context = Context::of_view(
            Machine::Local,
            directory("/home/you"),
            wt,
            view,
            Origin::Views,
        );
        let make_picker = |ctx: Context| {
            palette_on(
                works(),
                Palette {
                    context: ctx,
                    agent: agents::Picked::ByYou(agents::Harness::ClaudeCode),
                },
            )
        };

        let mut unhooked = palette(Origin::Views);
        typed(&mut unhooked, "agent");
        press(&mut unhooked, KeyCode::Enter);
        typed(&mut unhooked, "fix last");
        assert_eq!(press(&mut unhooked, KeyCode::Enter), Picked::Nothing);
        assert!(said(&unhooked).contains("marks none of the commands"));

        let mut picker = make_picker(context.clone());
        typed(&mut picker, "agent");
        press(&mut picker, KeyCode::Enter);
        typed(&mut picker, "fix last");
        let Picked::StartWait(start) = press(&mut picker, KeyCode::Enter) else {
            panic!("Fix last should start waiting");
        };
        let Some((_, _, wants)) = picker.admit_wait(*start, || Ok(WaitSlot::of(MenuId::of(1))))
        else {
            panic!("Fix last wait should be admitted");
        };
        assert!(matches!(wants, WaitingWants::Printed { .. }));
        assert!(said(&picker).contains("Reading what `cargo test` printed…"));
        assert!(matches!(
            picker.printed(MenuId::of(1), Ok(Printed::Nothing), |_, _, _| {
                Ran::Ended(ended.clone())
            }),
            Ok((
                slot,
                Picked::Done {
                    done: Done::Open { .. },
                    origin: Origin::Views,
                },
            )) if slot.menu() == MenuId::of(1)
        ));

        let mut picker = make_picker(context.clone());
        typed(&mut picker, "git");
        press(&mut picker, KeyCode::Enter);
        typed(&mut picker, "fix checks");
        let Picked::StartWait(start) = press(&mut picker, KeyCode::Enter) else {
            panic!("Fix checks should start waiting");
        };
        let Some((_, _, wants)) = picker.admit_wait(*start, || Ok(WaitSlot::of(MenuId::of(2))))
        else {
            panic!("Fix checks wait should be admitted");
        };
        assert!(matches!(wants, WaitingWants::Checks { .. }));
        assert!(said(&picker).contains("Asking gh about the checks of !42…"));
        let none_failed = checks::Failing {
            head: "abc".to_owned(),
            failed: Vec::new(),
            pending: 0,
            passed: 1,
        };
        assert_eq!(
            picker.checks(MenuId::of(2), Ok(none_failed)),
            Ok((WaitSlot::of(MenuId::of(2)), Picked::Nothing))
        );
        assert!(said(&picker).contains("no check failed on the head of !42"));
        assert_eq!(picker.term.as_str(), "fix checks");

        let mut picker = make_picker(context);
        typed(&mut picker, "git");
        press(&mut picker, KeyCode::Enter);
        typed(&mut picker, "rebase");
        let Picked::StartWait(start) = press(&mut picker, KeyCode::Enter) else {
            panic!("Rebase should start waiting");
        };
        let Some((_, _, wants)) = picker.admit_wait(*start, || Ok(WaitSlot::of(MenuId::of(3))))
        else {
            panic!("Rebase wait should be admitted");
        };
        assert!(matches!(wants, WaitingWants::Rebase { .. }));
        assert!(said(&picker).contains("Rebasing fix onto upstream…"));
        assert!(matches!(
            press(&mut picker, KeyCode::Backspace),
            Picked::KeepWaiting { slot, .. } if slot.menu() == MenuId::of(3)
        ));
        assert_eq!(picker.term.as_str(), "rebase");

        let Picked::StartWait(start) = press(&mut picker, KeyCode::Enter) else {
            panic!("Rebase should start waiting");
        };
        assert!(
            picker
                .admit_wait(*start, || Ok(WaitSlot::of(MenuId::of(4))))
                .is_some()
        );
        let clean = Rebased {
            branch: Said::new("fix".to_owned()).unwrap(),
            onto: Said::new("origin/main".to_owned()).unwrap(),
            came: Came::Clean { ahead: 1 },
        };
        assert!(matches!(
            picker.rebased(MenuId::of(4), Ok(clean)),
            Ok((
                slot,
                Picked::Done {
                    done: Done::Said(said),
                    origin: Origin::Views,
                },
            )) if slot.menu() == MenuId::of(4) && said.contains("fix is rebased onto origin/main")
        ));

        let Picked::StartWait(start) = press(&mut picker, KeyCode::Enter) else {
            panic!("Rebase should start waiting");
        };
        assert!(
            picker
                .admit_wait(*start, || Ok(WaitSlot::of(MenuId::of(5))))
                .is_some()
        );
        assert_eq!(
            picker.rebased(MenuId::of(5), Err(Unrebased::Refused("dirty".to_owned()))),
            Ok((WaitSlot::of(MenuId::of(5)), Picked::Nothing))
        );
        assert!(said(&picker).contains("dirty"));
    }

    #[test]
    #[should_panic(expected = "prunes event routed to a non-sweeping wait")]
    fn mismatched_wait_event_panics_instead_of_hanging_spinner() {
        let mut wt = fix_worktree_row();
        wt.branch = Some(Said::new("fix".to_owned()).unwrap());
        wt.repository = Some("/home/you/lune".to_owned());
        let context =
            Context::of_worktree(Machine::Local, directory("/home/you"), wt, Origin::Views);
        let mut picker = palette_on(
            works(),
            Palette {
                context,
                agent: agents::Picked::ByYou(agents::Harness::ClaudeCode),
            },
        );
        typed(&mut picker, "git");
        press(&mut picker, KeyCode::Enter);
        typed(&mut picker, "rebase");
        let Picked::StartWait(start) = press(&mut picker, KeyCode::Enter) else {
            panic!("Rebase should start waiting");
        };
        assert!(
            picker
                .admit_wait(*start, || Ok(WaitSlot::of(MenuId::of(1))))
                .is_some()
        );
        let _ = picker.prunes(MenuId::of(1), Err("wrong event".to_owned()));
    }

    #[test]
    fn file_issue_puts_focused_project_first_and_allows_picking_any_project() {
        let recent = housed(
            "blindpay",
            2,
            vec![worktree(worktree_id(2, 1), "main", Some(200), &[2])],
        );
        let focused = housed(
            "lune",
            1,
            vec![worktree(worktree_id(1, 1), "issue-1037", Some(10), &[1])],
        );
        let plain = housed_folder(
            "plain",
            3,
            worktree(worktree_id(3, 1), "plain", Some(150), &[3]),
        );
        let listing = Listing {
            shelves: vec![shelved(Machine::Local, vec![recent, focused, plain])],
            ..works()
        };
        let focused_context = Context::of_project(
            Machine::Local,
            menu::ProjectTarget {
                project: project("lune", 1),
                dir: Dir::parse("/home/you/lune").unwrap(),
            },
            Origin::Sidebar,
        );
        let palette = Palette {
            context: focused_context,
            agent: agents::Picked::ByYou(agents::Harness::ClaudeCode),
        };

        let mut picker = Picker::file_issue(1, listing, Machine::Local, palette.clone());
        assert_eq!(
            lit_in_palette(&picker),
            "lune",
            "focused project comes first even when another project was used more recently"
        );
        assert!(said(&picker).contains("File issue"), "{}", said(&picker));
        assert_eq!(
            press(&mut picker, KeyCode::Enter),
            Picked::Issue(issue::Repository {
                on: Machine::Local,
                dir: Dir::parse("/home/you/issue-1037").unwrap(),
                home: "/home/you/lune".to_owned(),
                name: "lune".to_owned(),
            })
        );

        let mut picker = Picker::file_issue(
            2,
            Listing {
                shelves: vec![shelved(
                    Machine::Local,
                    vec![
                        housed(
                            "blindpay",
                            2,
                            vec![worktree(worktree_id(2, 1), "main", Some(200), &[2])],
                        ),
                        housed(
                            "lune",
                            1,
                            vec![worktree(worktree_id(1, 1), "issue-1037", Some(10), &[1])],
                        ),
                        housed_folder(
                            "plain",
                            3,
                            worktree(worktree_id(3, 1), "plain", Some(150), &[3]),
                        ),
                    ],
                )],
                ..works()
            },
            Machine::Local,
            palette,
        );
        down_in_palette(&mut picker, "plain");
        assert_eq!(
            press(&mut picker, KeyCode::Enter),
            Picked::Issue(issue::Repository {
                on: Machine::Local,
                dir: Dir::parse("/home/you/plain").unwrap(),
                home: "/home/you/plain".to_owned(),
                name: "plain".to_owned(),
            })
        );

        let remote_listing = Listing {
            shelves: vec![
                shelved(Machine::Local, vec![housed("local-app", 1, Vec::new())]),
                shelved(
                    nixos(),
                    vec![
                        housed(
                            "other",
                            2,
                            vec![worktree(worktree_id(2, 1), "main", Some(200), &[2])],
                        ),
                        housed(
                            "remote-api",
                            3,
                            vec![worktree(worktree_id(3, 1), "feat", Some(10), &[3])],
                        ),
                    ],
                ),
            ],
            ..two_machines()
        };
        let remote_palette = Palette {
            context: Context::of_project(
                nixos(),
                menu::ProjectTarget {
                    project: project("remote-api", 3),
                    dir: Dir::parse("/home/you/remote-api").unwrap(),
                },
                Origin::Views,
            ),
            agent: agents::Picked::ByYou(agents::Harness::ClaudeCode),
        };
        let mut picker = Picker::open(
            3,
            List::Actions,
            remote_listing,
            Machine::Local,
            remote_palette,
        );
        typed(&mut picker, "issue");
        assert_eq!(press(&mut picker, KeyCode::Enter), Picked::Nothing);
        assert_eq!(keyed_action(&picker).0, "File…");
        assert_eq!(press(&mut picker, KeyCode::Enter), Picked::Nothing);
        assert_eq!(lit_in_palette(&picker), "remote-api");
        assert_eq!(
            press(&mut picker, KeyCode::Enter),
            Picked::Issue(issue::Repository {
                on: nixos(),
                dir: Dir::parse("/home/you/feat").unwrap(),
                home: "/home/you/remote-api".to_owned(),
                name: "remote-api".to_owned(),
            })
        );
    }

    #[test]
    fn file_issue_picker_excludes_home_folders_and_ignores_non_issue_clicks() {
        let mut picker = Picker::file_issue(1, works(), Machine::Local, at_host());
        typed(&mut picker, "~/relative-only");
        assert_eq!(
            picker.click(
                Pick::ProjectRow(ProjectKey::Folder {
                    on: Machine::Local,
                    folder: crate::worktrees::Folder::typed("~/relative-only").unwrap(),
                }),
                luned::keys::SingleKeyShortcuts::Enabled
            ),
            Picked::Nothing
        );
        assert_eq!(press(&mut picker, KeyCode::Enter), Picked::Nothing);

        let mut picker = Picker::file_issue(2, works(), Machine::Local, at_host());
        typed(&mut picker, "/tmp/custom-repo");
        let drawn = said(&picker);
        assert!(drawn.contains("folder"), "{drawn}");
        assert!(
            !drawn.contains("new project"),
            "File issue picker should not label an absolute folder as new project: {drawn}"
        );
        assert_eq!(
            press(&mut picker, KeyCode::Enter),
            Picked::Issue(issue::Repository {
                on: Machine::Local,
                dir: Dir::parse("/tmp/custom-repo").unwrap(),
                home: "/tmp/custom-repo".to_owned(),
                name: "custom-repo".to_owned(),
            })
        );
    }

    #[test]
    fn backing_out_of_new_worktree_branch_prompt_preserves_selected_project() {
        let mut picker = Picker::new_worktree_in(1, works(), Machine::Local, at_host());
        down_in_palette(&mut picker, "notes");
        assert_eq!(lit_in_palette(&picker), "notes");
        assert_eq!(press(&mut picker, KeyCode::Enter), Picked::Nothing);
        assert!(said(&picker).contains("─ notes ─"), "{}", said(&picker));
        assert_eq!(press(&mut picker, KeyCode::Esc), Picked::Nothing);
        assert_eq!(
            lit_in_palette(&picker),
            "notes",
            "backing out of branch prompt should keep the previously selected project highlighted"
        );
    }

    #[test]
    fn ship_skills_step_supports_defaults_toggling_skip_review_and_back_to_prompt() {
        let skill = |name: &str, desc: &str| skills::Skill {
            name: skills::Name::new(name.to_owned()).unwrap(),
            description: desc.to_owned(),
            runs: skills::Runs::ForAnyone,
        };
        let skill_name = |name: &str| SkillName::parse(name).unwrap();

        let mut picker = palette(Origin::Views);
        typed(&mut picker, "ship");
        assert_eq!(press(&mut picker, KeyCode::Enter), Picked::Nothing);
        typed(&mut picker, "prompt auto");
        assert_eq!(press(&mut picker, KeyCode::Enter), Picked::Nothing);
        typed(&mut picker, "fix race condition");
        assert_eq!(press(&mut picker, KeyCode::Enter), Picked::Nothing);
        assert!(
            said(&picker).contains("─ Ship skills ─"),
            "Ship prompt enters skills step: {}",
            said(&picker)
        );
        let asks = picker.asks();
        assert_eq!(asks.len(), 1);
        let Ask::FlowSkills {
            ask, agent, kind, ..
        } = &asks[0]
        else {
            panic!("expected Ask::FlowSkills, got {:?}", asks[0]);
        };
        assert_eq!(*kind, FlowSkillsKind::Ship);
        assert_eq!(*agent, agents::Harness::ClaudeCode);
        let ask_id = *ask;

        assert_eq!(press(&mut picker, KeyCode::Esc), Picked::Nothing);
        assert!(
            said(&picker).contains("fix race condition"),
            "Esc from Ship skills restores typed prompt: {}",
            said(&picker)
        );

        assert_eq!(press(&mut picker, KeyCode::Enter), Picked::Nothing);
        let asks = picker.asks();
        let Ask::FlowSkills { ask: ask_id2, .. } = &asks[0] else {
            panic!("expected Ask::FlowSkills");
        };
        assert_ne!(*ask_id2, ask_id);
        let _ = picker.heard(Heard::FlowSkills {
            agent: agents::Harness::ClaudeCode,
            ask: *ask_id2,
            skills: Ok(vec![
                skill("tigerstyle", "TigerBeetle style"),
                skill("thermo-nuclear-review", "Deep review"),
                skill("security-audit", "Security check"),
            ]),
            default_skills: Ok(Some(vec![skill_name("tigerstyle")])),
        });
        let shown = said(&picker);
        assert!(shown.contains("[x] /tigerstyle"), "{shown}");
        assert!(shown.contains("[ ] /security-audit"), "{shown}");

        assert_eq!(
            picker.click(
                Pick::Skill(skills::Name::new("security-audit".to_owned()).unwrap()),
                luned::keys::SingleKeyShortcuts::Enabled
            ),
            Picked::Nothing
        );
        let shown = said(&picker);
        assert!(shown.contains("[x] /security-audit"), "{shown}");
        assert!(shown.contains("2 selected"), "{shown}");

        press(&mut picker, KeyCode::Up);
        press(&mut picker, KeyCode::Up);
        assert_eq!(press(&mut picker, KeyCode::Char(' ')), Picked::Nothing);
        let shown = said(&picker);
        assert!(shown.contains("[ ] /tigerstyle"), "{shown}");
        assert!(shown.contains("1 selected"), "{shown}");

        assert_eq!(
            press(&mut picker, KeyCode::Enter),
            Picked::Done {
                done: Done::StartFlow {
                    on: Machine::Local,
                    worktree: fix().worktree,
                    harness: lune_domain::agent::FlowHarness::ClaudeCode,
                    start: crate::flow::FlowStart::Ship {
                        mode: lune_domain::flows::FlowMode::Unattended,
                        prompt: Some("fix race condition".to_owned()),
                        skills: ShipReviewSkills::Selected(ReviewSkills::single(skill_name(
                            "security-audit",
                        ))),
                        terms: Box::default(),
                    },
                    go: None,
                },
                origin: Origin::Views,
            }
        );

        let mut picker = palette(Origin::Views);
        typed(&mut picker, "ship");
        press(&mut picker, KeyCode::Enter);
        typed(&mut picker, "pr auto");
        assert_eq!(press(&mut picker, KeyCode::Enter), Picked::Nothing);
        assert!(said(&picker).contains("─ Ship skills ─"));
        assert_eq!(
            picker.key(
                &KeyEvent::new(KeyCode::Char('x'), KeyModifiers::CONTROL),
                luned::keys::SingleKeyShortcuts::Enabled
            ),
            Picked::Nothing
        );
        let shown = said(&picker);
        assert!(shown.contains("skip review"), "{shown}");
        assert!(shown.contains("Skip review"), "{shown}");
        assert_eq!(
            press(&mut picker, KeyCode::Enter),
            Picked::Done {
                done: Done::StartFlow {
                    on: Machine::Local,
                    worktree: fix().worktree,
                    harness: lune_domain::agent::FlowHarness::ClaudeCode,
                    start: crate::flow::FlowStart::Ship {
                        mode: lune_domain::flows::FlowMode::Unattended,
                        prompt: None,
                        skills: ShipReviewSkills::Skip,
                        terms: Box::default(),
                    },
                    go: None,
                },
                origin: Origin::Views,
            }
        );

        let mut picker = palette(Origin::Views);
        typed(&mut picker, "ship");
        press(&mut picker, KeyCode::Enter);
        typed(&mut picker, "pr auto");
        press(&mut picker, KeyCode::Enter);
        picker.key(
            &KeyEvent::new(KeyCode::Char('x'), KeyModifiers::CONTROL),
            luned::keys::SingleKeyShortcuts::Enabled,
        );
        assert_eq!(
            picker.key(
                &KeyEvent::new(KeyCode::Char('d'), KeyModifiers::CONTROL),
                luned::keys::SingleKeyShortcuts::Enabled
            ),
            Picked::Done {
                done: Done::StartFlow {
                    on: Machine::Local,
                    worktree: fix().worktree,
                    harness: lune_domain::agent::FlowHarness::ClaudeCode,
                    start: crate::flow::FlowStart::Ship {
                        mode: lune_domain::flows::FlowMode::Unattended,
                        prompt: None,
                        skills: ShipReviewSkills::Default,
                        terms: Box::default(),
                    },
                    go: None,
                },
                origin: Origin::Views,
            }
        );
    }

    #[test]
    fn review_picker_uses_daemon_defaults_and_can_add_uninstalled_builtins() {
        let defaults = luned::api::FlowDefaults {
            ship_review_skills: vec!["ship-only".to_owned()],
            review_skills: Some(luned::api::ReviewSkillSelection {
                skills: vec!["team-review".to_owned()],
            }),
        };
        let mut picker = palette(Origin::Views);
        typed(&mut picker, "https://github.com/lorenzolfm/lune/pull/650");
        press(&mut picker, KeyCode::Enter);
        let asks = picker.asks();
        let Ask::FlowSkills { ask, kind, .. } = &asks[0] else {
            panic!("expected Ask::FlowSkills");
        };
        let _ = picker.heard(Heard::FlowSkills {
            agent: agents::Harness::ClaudeCode,
            ask: *ask,
            skills: Ok(Vec::new()),
            default_skills: kind.defaults(defaults),
        });
        let shown = said(&picker);
        assert!(shown.contains("[x] /team-review"), "{shown}");
        assert!(shown.contains("[ ] /correctness-review"), "{shown}");
        assert!(!shown.contains("ship-only"), "{shown}");
        typed(&mut picker, "correctness");
        press(&mut picker, KeyCode::Char(' '));
        assert!(said(&picker).contains("2 selected"));
        assert_eq!(
            FlowSkillsKind::Review.defaults(luned::api::FlowDefaults::default()),
            Ok(None)
        );
    }

    #[test]
    fn review_skills_step_defaults_to_two_skills_refuses_zero_and_reloads_on_tab() {
        let skill = |name: &str, desc: &str| skills::Skill {
            name: skills::Name::new(name.to_owned()).unwrap(),
            description: desc.to_owned(),
            runs: skills::Runs::ForAnyone,
        };
        let skill_name = |name: &str| SkillName::parse(name).unwrap();

        let pr = "https://github.com/lorenzolfm/lune/pull/650";
        let mut picker = palette(Origin::Views);
        typed(&mut picker, pr);
        assert_eq!(press(&mut picker, KeyCode::Enter), Picked::Nothing);
        assert!(said(&picker).contains("─ Review skills ─"));
        let asks = picker.asks();
        assert_eq!(asks.len(), 1);
        let Ask::FlowSkills { ask, kind, .. } = &asks[0] else {
            panic!("expected Ask::FlowSkills");
        };
        assert_eq!(*kind, FlowSkillsKind::Review);
        let _ = picker.heard(Heard::FlowSkills {
            agent: agents::Harness::ClaudeCode,
            ask: *ask,
            skills: Ok(vec![
                skill("correctness-review", "Correctness review"),
                skill("state-invariants-review", "State invariants review"),
                skill("tigerstyle", "TigerStyle"),
            ]),
            default_skills: Ok(None),
        });
        let shown = said(&picker);
        assert!(shown.contains("[x] /correctness-review"), "{shown}");
        assert!(shown.contains("[x] /state-invariants-review"), "{shown}");
        assert!(shown.contains("[ ] /tigerstyle"), "{shown}");
        assert!(shown.contains("2 selected"), "{shown}");

        picker.key(
            &KeyEvent::new(KeyCode::Char('x'), KeyModifiers::CONTROL),
            luned::keys::SingleKeyShortcuts::Enabled,
        );
        assert_eq!(press(&mut picker, KeyCode::Enter), Picked::Nothing);
        let shown = said(&picker);
        assert!(
            shown.contains("pick at least one skill to review"),
            "{shown}"
        );

        typed(&mut picker, "tiger");
        assert_eq!(press(&mut picker, KeyCode::Char(' ')), Picked::Nothing);
        assert_eq!(
            press(&mut picker, KeyCode::Tab),
            Picked::KeepAgent(agents::Harness::Pi)
        );
        let asks = picker.asks();
        assert!(matches!(
            asks.as_slice(),
            [Ask::FlowSkills {
                agent: agents::Harness::Pi,
                kind: FlowSkillsKind::Review,
                ..
            }]
        ));
        let work = Work::parse(pr, None).unwrap();
        assert_eq!(
            press(&mut picker, KeyCode::Enter),
            Picked::Pull {
                context: fix_context(Origin::Views),
                work,
                pulls: Pulls::review(
                    lune_domain::agent::FlowHarness::Pi,
                    Some(ReviewSkills::single(skill_name("tigerstyle"))),
                ),
            }
        );
    }

    #[test]
    fn flow_skills_surfaces_default_errors_labels_harness_missing_skills_and_keeps_skip_on_tab() {
        let skill = |name: &str, desc: &str| skills::Skill {
            name: skills::Name::new(name.to_owned()).unwrap(),
            description: desc.to_owned(),
            runs: skills::Runs::ForAnyone,
        };
        let skill_name = |name: &str| SkillName::parse(name).unwrap();

        let mut picker = palette(Origin::Views);
        typed(&mut picker, "ship");
        press(&mut picker, KeyCode::Enter);
        typed(&mut picker, "pr auto");
        press(&mut picker, KeyCode::Enter);
        let asks = picker.asks();
        let Ask::FlowSkills { ask, .. } = &asks[0] else {
            panic!("expected Ask::FlowSkills");
        };
        let _ = picker.heard(Heard::FlowSkills {
            agent: agents::Harness::ClaudeCode,
            ask: *ask,
            skills: Ok(vec![skill("claude-only", "Only on Claude")]),
            default_skills: Err("daemon timed out".to_owned()),
        });
        let shown = said(&picker);
        assert!(
            shown.contains("using built-in defaults: daemon timed out"),
            "{shown}"
        );
        assert!(shown.contains("[ ] /claude-only"), "{shown}");

        picker.key(
            &KeyEvent::new(KeyCode::Char('x'), KeyModifiers::CONTROL),
            luned::keys::SingleKeyShortcuts::Enabled,
        );
        typed(&mut picker, "claude-only");
        press(&mut picker, KeyCode::Char(' '));
        assert_eq!(
            press(&mut picker, KeyCode::Tab),
            Picked::KeepAgent(agents::Harness::Pi)
        );
        let asks = picker.asks();
        let Ask::FlowSkills { ask: ask_pi, .. } = &asks[0] else {
            panic!("expected Ask::FlowSkills");
        };
        let _ = picker.heard(Heard::FlowSkills {
            agent: agents::Harness::Pi,
            ask: *ask_pi,
            skills: Ok(vec![skill("tigerstyle", "TigerStyle")]),
            default_skills: Ok(Some(vec![skill_name("tigerstyle")])),
        });
        let shown = said(&picker);
        assert!(shown.contains("(not found for this harness)"), "{shown}");
        assert!(!shown.contains("(configured default)"), "{shown}");

        let mut picker = palette(Origin::Views);
        typed(&mut picker, "ship");
        press(&mut picker, KeyCode::Enter);
        typed(&mut picker, "pr auto");
        press(&mut picker, KeyCode::Enter);
        let asks = picker.asks();
        let Ask::FlowSkills { ask, .. } = &asks[0] else {
            panic!("expected Ask::FlowSkills");
        };
        let _ = picker.heard(Heard::FlowSkills {
            agent: agents::Harness::ClaudeCode,
            ask: *ask,
            skills: Ok(vec![skill("tigerstyle", "TigerStyle")]),
            default_skills: Ok(Some(Vec::new())),
        });
        assert!(said(&picker).contains("skip review"));
        assert!(said(&picker).contains("Skip review"));
        assert_eq!(
            press(&mut picker, KeyCode::Tab),
            Picked::KeepAgent(agents::Harness::Pi)
        );
        let shown = said(&picker);
        assert!(shown.contains("skip review"), "{shown}");
        assert!(shown.contains("Skip review"), "{shown}");
    }

    #[test]
    fn talk_hands_free_palette_title_shows_toggle_state() {
        for (on, expected) in [(false, "Hands-free (off)"), (true, "Hands-free (on)")] {
            let context =
                menu::Context::of_machine(Machine::Local, Origin::Views).with_hands_free(on);
            assert_eq!(titled(Action::TalkHandsFree, &context), expected);
            let mut picker = palette_on(
                works(),
                Palette {
                    context: context.clone(),
                    agent: agents::Picked::ByYou(agents::Harness::ClaudeCode),
                },
            );
            typed(&mut picker, "talk");
            press(&mut picker, KeyCode::Enter);
            let shown = said(&picker);
            assert!(shown.contains(expected), "{shown}");

            let mut search = palette_on(
                works(),
                Palette {
                    context,
                    agent: agents::Picked::ByYou(agents::Harness::ClaudeCode),
                },
            );
            typed(&mut search, "talk");
            press(&mut search, KeyCode::Enter);
            typed(&mut search, "hands-free");
            assert_eq!(lit_in_palette(&search), expected);
        }
    }

    #[test]
    fn cancel_auto_resume_dynamic_label_matches_both_pause_and_cancel() {
        let label = |text: &str| lune_domain::flows::FlowLabel::parse("label", text).unwrap();
        let mut wt_row = fix_worktree_row();
        wt_row.flow = Some(Box::new(lune_domain::rows::FlowRow {
            stage_kind: None,
            place: None,
            label: None,
            title: None,
            harness: Some(lune_domain::agent::Harness::ClaudeCode),
            harness_next: None,
            flow_name: label("default"),
            mode: lune_domain::flows::FlowMode::Unattended,
            step: lune_domain::flows::StepAt::of(2, 3).unwrap(),
            stage_label: label("implement"),
            stage_skills: None,
            badge: "agent quota limit".to_owned(),
            status: lune_domain::flows::FlowStatus::Paused {
                reason: lune_domain::flows::PauseReason::AgentQuotaLimited,
                taken_over: false,
                notice_dismissed: false,
            },
            detail: None,
            awaiting_idle: None,
            limit_resets_at: None,
            active_view: None,
            resume_session: None,
            controls: vec![
                lune_domain::flows::FlowControl::Pause,
                lune_domain::flows::FlowControl::Abort,
            ],
            step_limits: None,
            landing: false,
            overnight: false,
            since: None,
            pending_land_hold: None,
            land_hold_editable: false,
            up_next: None,
            start_after: None,
            land_after: None,
        }));
        let context = Context::of_worktree(
            Machine::Local,
            directory("/w/lune"),
            wt_row,
            Origin::Sidebar,
        );
        assert_eq!(titled(Action::FlowPause, &context), "Cancel auto-resume");

        for term in ["pause", "cancel", "auto-resume"] {
            let finder = Finder::of(term, Typos::None).expect("non-empty search term");
            let (_, _, hit) = best_action_match(&finder, Action::FlowPause, &context)
                .expect("dynamic FlowPause matches both canonical and replacement terms");
            match hit {
                ActionHit::Name { title, hits } => {
                    assert_eq!(title, "Cancel auto-resume");
                    assert_eq!(hits.is_empty(), term == "pause");
                }
                ActionHit::Keyword { title, .. } => {
                    assert_eq!(title, "Cancel auto-resume");
                }
            }
        }
    }

    #[test]
    fn stateful_toggle_labels_still_match_canonical_queries() {
        use crate::alerts::MuteState;
        use crate::notices::Fading;

        let context = Context::of_machine(Machine::Local, Origin::Views)
            .with_mute_state(MuteState::MutedAndSilenced)
            .with_reduced_motion(true)
            .with_toasts_fading(Fading::Never)
            .with_talk_speaks(true)
            .with_talk_interrupt(true);

        let cases = [
            (
                Action::ToggleMute,
                "mute notifications",
                "Unmute machine (silenced)",
            ),
            (
                Action::ToggleMotion,
                "reduced motion",
                "Reduced motion (on)",
            ),
            (
                Action::PauseToasts,
                "pause toasts",
                "Pause toasts (off in config)",
            ),
            (Action::TalkSpeaks, "speak answers", "Speak answers (on)"),
            (
                Action::TalkInterrupt,
                "interrupt reading",
                "Interrupt reading (on)",
            ),
        ];

        for (action, term, expected_title) in cases {
            assert_eq!(titled(action, &context), expected_title);
            let finder = Finder::of(term, Typos::None).expect("non-empty search term");
            let (_, _, hit) = best_action_match(&finder, action, &context)
                .unwrap_or_else(|| panic!("expected {action:?} to match canonical query {term:?}"));
            let title = match hit {
                ActionHit::Name { title, .. } | ActionHit::Keyword { title, .. } => title,
            };
            assert_eq!(title, expected_title);
        }
    }

    #[test]
    fn typing_rebuilds_only_the_active_list_and_skips_hidden_lists() {
        let make_listing = || {
            let mut listing = works();
            listing.local = agents(vec![
                seated("lune", 1, 3, "claude", Mark::Waiting),
                seated("web", 3, 4, "codex", Mark::Waiting),
            ]);
            listing
        };

        for active in [List::Worktrees, List::Agents, List::Projects, List::Actions] {
            let mut picker = Picker::open(1, active, make_listing(), Machine::Local, at_host());
            assert_eq!(
                picker.rebuild_counts,
                RebuildCounts {
                    worktrees: usize::from(active == List::Worktrees),
                    agents: usize::from(active == List::Agents),
                    projects: usize::from(active == List::Projects),
                    actions: usize::from(active == List::Actions),
                    history: usize::from(active == List::History),
                    machines: usize::from(active == List::Machines),
                    files: usize::from(active == List::Files),
                    devices: usize::from(active == List::Devices),
                    pick_project: 0,
                }
            );

            typed(&mut picker, "lu");
            assert_eq!(
                picker.rebuild_counts,
                RebuildCounts {
                    worktrees: if active == List::Worktrees { 3 } else { 0 },
                    agents: if active == List::Agents { 3 } else { 0 },
                    projects: if active == List::Projects { 3 } else { 0 },
                    actions: if active == List::Actions { 3 } else { 0 },
                    history: if active == List::History { 3 } else { 0 },
                    machines: if active == List::Machines { 3 } else { 0 },
                    files: if active == List::Files { 3 } else { 0 },
                    devices: if active == List::Devices { 3 } else { 0 },
                    pick_project: 0,
                }
            );
            assert_eq!(
                picker.dirty,
                Dirty {
                    worktrees: (active != List::Worktrees).then_some(true),
                    agents: (active != List::Agents).then_some(true),
                    projects: (active != List::Projects).then_some(true),
                    actions: (active != List::Actions).then_some(true),
                    history: (active != List::History).then_some(true),
                    machines: (active != List::Machines).then_some(true),
                    files: (active != List::Files).then_some(true),
                    devices: (active != List::Devices).then_some(true),
                }
            );
        }

        let mut lazy = Picker::open(
            1,
            List::Worktrees,
            make_listing(),
            Machine::Local,
            at_host(),
        );
        typed(&mut lazy, "lune");
        assert_eq!(lazy.rebuild_counts.agents, 0);
        assert_eq!(lazy.rebuild_counts.projects, 0);
        assert_eq!(lazy.rebuild_counts.actions, 0);

        press(&mut lazy, KeyCode::Tab);
        assert_eq!(lazy.rebuild_counts.agents, 1);
        assert_eq!(lazy.rebuild_counts.projects, 0);
        let mut eager_agents =
            Picker::open(2, List::Agents, make_listing(), Machine::Local, at_host());
        typed(&mut eager_agents, "lune");
        assert_eq!(rows(&lazy), rows(&eager_agents));
        assert_eq!(lazy.agents.at, eager_agents.agents.at);

        press(&mut lazy, KeyCode::Tab);
        assert_eq!(lazy.rebuild_counts.projects, 1);
        let mut eager_projects =
            Picker::open(3, List::Projects, make_listing(), Machine::Local, at_host());
        typed(&mut eager_projects, "lune");
        assert_eq!(rows(&lazy), rows(&eager_projects));
        assert_eq!(lazy.projects.at, eager_projects.projects.at);
    }

    #[test]
    fn repository_replies_invalidate_only_projects_and_skip_hidden_rebuilds() {
        let mut picker = Picker::open(1, List::Worktrees, works(), Machine::Local, at_host());
        let _ = picker.asks();
        picker.switch_browse(BrowseKind::Projects);
        let _ = picker.asks();
        picker.switch_browse(BrowseKind::Agents);
        picker.switch_browse(BrowseKind::Worktrees);
        assert_eq!(picker.dirty.worktrees, None);
        assert_eq!(picker.dirty.agents, None);
        assert_eq!(picker.dirty.projects, None);
        let before = picker.rebuild_counts;

        picker.heard(heard_here(Ok(vec![repository("/home/you/code/extra")])));
        assert_eq!(picker.rebuild_counts, before);
        assert_eq!(picker.dirty.worktrees, None);
        assert_eq!(picker.dirty.agents, None);
        assert_eq!(picker.dirty.projects, Some(false));

        let cdk = gh_repo("cashubtc", "cdk", "cdk", "Cashu Development Kit");
        picker.heard(Heard::GitHubRepositories {
            on: Machine::Local,
            ask: 1,
            found: Ok(repositories::FoundGitHub::new(vec![cdk], Vec::new())),
        });
        assert_eq!(picker.rebuild_counts, before);
        assert_eq!(picker.dirty.worktrees, None);
        assert_eq!(picker.dirty.agents, None);
        assert_eq!(picker.dirty.projects, Some(false));

        picker.switch_browse(BrowseKind::Projects);
        assert_eq!(picker.rebuild_counts.projects, before.projects + 1);
        assert_eq!(picker.rebuild_counts.worktrees, before.worktrees);
        assert_eq!(picker.dirty.projects, None);
        let shown = rows(&picker);
        assert!(
            shown.iter().any(|row| row.contains("extra")),
            "local repository appears on switch to Projects: {shown:?}"
        );
        assert!(
            shown.iter().any(|row| row.contains("cashubtc/cdk")),
            "GitHub repository appears on switch to Projects: {shown:?}"
        );

        let mut pick_project = Picker::new_worktree_in(2, works(), Machine::Local, at_host());
        let _ = pick_project.asks();
        let before_pick = pick_project.rebuild_counts;
        assert_eq!(before_pick.pick_project, 1);
        assert_eq!(before_pick.worktrees, 0);
        assert_eq!(before_pick.agents, 0);
        assert_eq!(before_pick.projects, 0);
        assert_eq!(before_pick.actions, 0);

        pick_project.heard(heard_here(Ok(vec![repository("/home/you/lune/fresh")])));
        assert_eq!(
            pick_project.rebuild_counts.pick_project,
            before_pick.pick_project + 1
        );
        assert_eq!(pick_project.rebuild_counts.projects, 0);
        assert_eq!(pick_project.rebuild_counts.worktrees, 0);
        assert_eq!(pick_project.rebuild_counts.agents, 0);
        assert_eq!(pick_project.rebuild_counts.actions, 0);
    }

    #[test]
    fn listed_and_mixed_snap_dirty_flags_preserve_sticky_snap_and_selection() {
        let mut picker = Picker::open(1, List::Projects, works(), Machine::Local, at_host());
        let _ = picker.asks();
        press(&mut picker, KeyCode::Down);
        let selected_before = picker.projects.selected().map(|row| row.key.clone());
        assert_eq!(picker.projects.at, Some(1));

        picker.switch_browse(BrowseKind::Worktrees);
        let before_listed = picker.rebuild_counts;
        picker.listed(works());
        assert_eq!(picker.rebuild_counts.worktrees, before_listed.worktrees + 1);
        assert_eq!(picker.rebuild_counts.projects, before_listed.projects);
        assert_eq!(picker.rebuild_counts.agents, before_listed.agents);
        assert_eq!(picker.rebuild_counts.actions, before_listed.actions);
        assert_eq!(picker.dirty.projects, Some(false));

        picker.switch_browse(BrowseKind::Projects);
        assert_eq!(picker.rebuild_counts.projects, before_listed.projects + 1);
        assert_eq!(
            picker.projects.selected().map(|row| row.key.clone()),
            selected_before,
            "snap=false invalidation preserves selection on tab return"
        );

        picker.switch_browse(BrowseKind::Worktrees);
        typed(&mut picker, "l");
        assert_eq!(picker.dirty.projects, Some(true));
        picker.listed(works());
        assert_eq!(
            picker.dirty.projects,
            Some(true),
            "background listed(snap=false) must not clear sticky snap=true"
        );
        picker.heard(heard_here(Ok(vec![repository("/home/you/lune/alpha")])));
        assert_eq!(
            picker.dirty.projects,
            Some(true),
            "repository reply(snap=false) must not clear sticky snap=true"
        );

        picker.switch_browse(BrowseKind::Projects);
        assert_eq!(picker.dirty.projects, None);
        assert_eq!(
            picker.projects.at,
            Some(0),
            "sticky snap=true snaps selection on tab return"
        );

        let mut palette = palette(Origin::Views);
        typed(&mut palette, "worktree");
        press(&mut palette, KeyCode::Enter);
        typed(&mut palette, "in");
        press(&mut palette, KeyCode::Enter);
        assert!(matches!(
            palette.mode,
            Mode::Commands {
                stage: CommandStage::PickProject { .. },
                ..
            }
        ));
        let before_pick_listed = palette.rebuild_counts;
        palette.listed(works());
        assert_eq!(
            palette.rebuild_counts.pick_project,
            before_pick_listed.pick_project + 1
        );
        assert_eq!(palette.rebuild_counts.actions, before_pick_listed.actions);
        assert_eq!(palette.dirty.actions, Some(false));

        press(&mut palette, KeyCode::Esc);
        assert!(matches!(
            palette.mode,
            Mode::Commands {
                stage: CommandStage::Search { .. },
                ..
            }
        ));
        assert_eq!(
            palette.rebuild_counts.actions,
            before_pick_listed.actions + 1
        );
        assert_eq!(palette.dirty.actions, None);
    }

    #[test]
    fn lazy_rebuilds_keep_preview_and_scoped_worktree_transitions_in_sync() {
        let mut listing = works();
        let old = projects::Dir::parse("/home/you/notes/old").unwrap();
        set_unopened(
            &mut listing.shelves[0].projects[1],
            Unopened::Listed(vec![old]),
        );
        let mut picker = opened(listing);
        down_to(&mut picker, "notes");
        assert_eq!(press(&mut picker, KeyCode::Enter), Picked::Nothing);
        assert_eq!(rows(&picker), ["notes › old"]);

        let before_tab = picker.rebuild_counts;
        press(&mut picker, KeyCode::Tab);
        assert_eq!(picker.rebuild_counts.agents, before_tab.agents + 1);
        assert_eq!(
            picker.rebuild_counts.worktrees, before_tab.worktrees,
            "leaving scoped worktrees marks worktrees dirty without eager rebuild"
        );
        assert_eq!(picker.dirty.worktrees, Some(true));

        picker.key(
            &KeyEvent::new(KeyCode::Char('j'), KeyModifiers::SUPER),
            luned::keys::SingleKeyShortcuts::Enabled,
        );
        assert_eq!(picker.rebuild_counts.worktrees, before_tab.worktrees + 1);
        assert_eq!(picker.dirty.worktrees, None);
        let all = rows(&picker);
        assert!(
            all.iter().any(|row| row.contains("fix")),
            "returning to Worktrees lazily rebuilds unscoped list: {all:?}"
        );
        assert!(
            matches!(picker.wanted, Some((Preview::Screen(_), _))),
            "returning to Worktrees updates preview immediately"
        );

        let before_palette = picker.rebuild_counts;
        picker.key(
            &KeyEvent::new(actions::PALETTE.0, actions::PALETTE.1),
            luned::keys::SingleKeyShortcuts::Enabled,
        );
        assert_eq!(picker.rebuild_counts.actions, before_palette.actions + 1);
        assert_eq!(picker.rebuild_counts.worktrees, before_palette.worktrees);
        assert_eq!(picker.rebuild_counts.agents, before_palette.agents);
        assert_eq!(picker.rebuild_counts.projects, before_palette.projects);
        assert!(picker.wanted.is_none());

        typed(&mut picker, "talk");
        let before_domain = picker.rebuild_counts;
        press(&mut picker, KeyCode::Enter);
        assert_eq!(picker.rebuild_counts.actions, before_domain.actions + 1);
        assert_eq!(picker.rebuild_counts.worktrees, before_domain.worktrees);
        press(&mut picker, KeyCode::Backspace);
        assert_eq!(picker.rebuild_counts.actions, before_domain.actions + 2);
        assert_eq!(picker.rebuild_counts.worktrees, before_domain.worktrees);
    }

    fn summary(id: &str, cwd: Option<&str>) -> SessionSummary {
        SessionSummary {
            session_id: SessionId::parse(id).unwrap(),
            harness: agents::Harness::Codex,
            cwd: cwd.map(directory),
            title: Some("Fix session picker".to_owned()),
            first_prompt: Some("Add a history tab to the picker".to_owned()),
            latest_reply: Some("Implemented the history tab".to_owned()),
            last_activity: SystemTime::UNIX_EPOCH + Duration::from_secs(1_700_000_000),
            matched: None,
            place: None,
            live: false,
        }
    }

    fn sessions_asked(picker: &mut Picker) -> Option<(u64, SessionsAsk)> {
        let mut asked = picker.asks().into_iter().filter_map(|ask| match ask {
            Ask::Sessions { ask, about } => Some((ask, about)),
            _ => None,
        });
        let first = asked.next();
        assert_eq!(asked.next(), None, "the picker asks for sessions once");
        first
    }

    fn page(sessions: Vec<SessionSummary>) -> SessionsPage {
        SessionsPage {
            sessions,
            truncated: false,
        }
    }

    fn history_of(listing: Listing, sessions: Vec<SessionSummary>) -> Picker {
        let mut picker = Picker::open(1, List::History, listing, Machine::Local, at_host());
        let (ask, _) = sessions_asked(&mut picker).expect("History asks for sessions");
        let found = Ok(page(sessions));
        picker.heard(Heard::Sessions { ask, found });
        picker
    }

    const PAST: &str = "22222222-2222-4222-8222-222222222222";

    #[test]
    fn history_resumes_a_past_session_in_its_own_folder() {
        let matched = SessionMatch {
            count: std::num::NonZeroU32::new(2).unwrap(),
            snippet: "…history tab and preview…".to_owned(),
        };
        let found = SessionSummary {
            matched: Some(matched),
            ..summary(PAST, Some("/home/you/fix/crates/lune"))
        };
        let mut picker = history_of(works(), vec![found]);
        let shown = said(&picker);
        for part in [
            "History · Workspace",
            "Fix session picker",
            "2 hits",
            "Add a history tab to the picker",
            "Implemented the history tab",
            "…history tab and preview…",
            "codex resume",
        ] {
            assert!(shown.contains(part), "{part}: {shown}");
        }
        let argv = Argv::parse(["codex", "resume", PAST].map(str::to_owned).to_vec()).unwrap();
        assert_eq!(
            press(&mut picker, KeyCode::Enter),
            Picked::ResumeSession {
                on: Machine::Local,
                folder: directory("/home/you/fix/crates/lune"),
                worktree: Some(fix().worktree),
                argv: argv.clone(),
            }
        );
        let elsewhere = summary(PAST, Some("/home/you/fixture"));
        let mut picker = history_of(works(), vec![elsewhere]);
        assert_eq!(
            press(&mut picker, KeyCode::Enter),
            Picked::ResumeSession {
                on: Machine::Local,
                folder: directory("/home/you/fixture"),
                worktree: None,
                argv,
            },
            "a folder that only starts with a worktree's name is not in it"
        );
    }

    #[test]
    fn history_focuses_a_running_session_and_never_resumes_it_twice() {
        let mut listing = works();
        let mut agent = seated("lune", 1, 3, "claude", Mark::Waiting);
        agent.transcript = Some(SessionId::parse(PAST).unwrap());
        let view = agent.place.view_place();
        listing.local = agents(vec![agent]);
        let running = SessionSummary {
            live: true,
            ..summary(PAST, Some("/home/you/fix"))
        };
        let mut picker = history_of(listing, vec![running.clone()]);
        assert_eq!(
            press(&mut picker, KeyCode::Enter),
            Picked::Go {
                on: Machine::Local,
                place: Place::View(view),
            }
        );
        let mut picker = history_of(works(), vec![running]);
        assert_eq!(press(&mut picker, KeyCode::Enter), Picked::Nothing);
        assert!(said(&picker).contains("runs outside lune's views"));
        let mut picker = history_of(works(), vec![summary(PAST, None)]);
        assert_eq!(press(&mut picker, KeyCode::Enter), Picked::Nothing);
        assert!(said(&picker).contains("names no folder"));
    }

    #[test]
    fn history_supersedes_in_flight_search_and_ignores_stale_responses() {
        let mut picker = Picker::open(1, List::History, works(), Machine::Local, at_host());
        let (opened, about) = sessions_asked(&mut picker).unwrap();
        assert_eq!(
            about,
            SessionsAsk {
                on: Machine::Local,
                scope: SessionScope::Workspace(directory("/home/you/fix")),
                harness: None,
                query: String::new(),
            }
        );
        typed(&mut picker, "pick");
        assert_eq!(sessions_asked(&mut picker), None);
        control(&mut picker, 's');
        let (asked, about) = sessions_asked(&mut picker).unwrap();
        assert_ne!(asked, opened);
        assert_eq!(
            (&about.scope, about.query.as_str()),
            (&SessionScope::Project(directory("/home/you/lune")), "pick")
        );
        assert_eq!(picker.due(), None);
        assert!(said(&picker).contains("searching sessions…"));
        let stale = Ok(page(vec![summary(PAST, None)]));
        let heard = Heard::Sessions {
            ask: opened,
            found: stale,
        };
        picker.heard(heard);
        assert_eq!(list(&picker).0, ["searching sessions…"]);
        assert_eq!(sessions_asked(&mut picker), None);
        let found = Ok(page(vec![summary(PAST, None)]));
        picker.heard(Heard::Sessions { ask: asked, found });
        assert_eq!(sessions_asked(&mut picker), None);
        assert!(said(&picker).contains("Fix session picker"));
        control(&mut picker, 's');
        assert_eq!(
            sessions_asked(&mut picker).unwrap().1.scope,
            SessionScope::All
        );
        assert!(said(&picker).contains("Fix session picker"));
    }

    #[test]
    fn history_debounces_five_keystrokes_and_preserves_displayed_rows() {
        let mut picker = history_of(works(), vec![summary(PAST, None)]);
        assert!(said(&picker).contains("Fix session picker"));
        assert_eq!(picker.due(), None);

        for c in "picke".chars() {
            press(&mut picker, KeyCode::Char(c));
            assert_eq!(sessions_asked(&mut picker), None);
            assert!(
                said(&picker).contains("Fix session picker"),
                "displayed rows stay visible while waiting for debounce"
            );
        }

        let due = picker.due().expect("debounce timer is scheduled");
        picker.ticked(due.checked_sub(Duration::from_millis(1)).unwrap());
        assert_eq!(sessions_asked(&mut picker), None);
        assert!(said(&picker).contains("Fix session picker"));

        picker.ticked(due);
        assert_eq!(picker.due(), None);
        let (ask, about) = sessions_asked(&mut picker).expect("one debounced search is emitted");
        assert_eq!(about.query, "picke");
        assert!(said(&picker).contains("Fix session picker"));

        picker.heard(Heard::Sessions {
            ask,
            found: Ok(page(vec![summary(PAST, None)])),
        });
        assert!(said(&picker).contains("Fix session picker"));
    }

    #[test]
    fn history_dispatches_immediately_on_open_switch_scope_and_clear() {
        let mut picker = Picker::open(1, List::Worktrees, works(), Machine::Local, at_host());
        assert_eq!(sessions_asked(&mut picker), None);

        press(&mut picker, KeyCode::Tab);
        press(&mut picker, KeyCode::Tab);
        press(&mut picker, KeyCode::Tab);
        let (switched, about) =
            sessions_asked(&mut picker).expect("switching to History dispatches immediately");
        assert_eq!(about.query, "");
        picker.heard(Heard::Sessions {
            ask: switched,
            found: Ok(page(vec![summary(PAST, None)])),
        });

        press(&mut picker, KeyCode::Char('p'));
        assert_eq!(sessions_asked(&mut picker), None);
        assert!(picker.due().is_some());

        press(&mut picker, KeyCode::Backspace);
        assert_eq!(picker.due(), None);
        assert_eq!(
            sessions_asked(&mut picker),
            None,
            "returning to the already-listed empty query avoids a redundant RPC"
        );

        typed(&mut picker, "pi");
        let due = picker.due().unwrap();
        picker.ticked(due);
        let (searched, _) = sessions_asked(&mut picker).unwrap();
        picker.heard(Heard::Sessions {
            ask: searched,
            found: Ok(page(vec![summary(PAST, None)])),
        });

        press(&mut picker, KeyCode::Backspace);
        assert_eq!(sessions_asked(&mut picker), None);
        assert!(picker.due().is_some());

        press(&mut picker, KeyCode::Backspace);
        assert_eq!(picker.due(), None);
        let (_, cleared) =
            sessions_asked(&mut picker).expect("clearing query to empty dispatches immediately");
        assert_eq!(cleared.query, "");
    }

    #[test]
    fn history_supersedes_in_flight_search_after_debounce_expires() {
        let mut picker = history_of(works(), vec![summary(PAST, None)]);
        press(&mut picker, KeyCode::Char('p'));
        let due = picker.due().unwrap();
        picker.ticked(due);
        let (first, first_about) = sessions_asked(&mut picker).unwrap();
        assert_eq!(first_about.query, "p");

        typed(&mut picker, "icker");
        assert_eq!(sessions_asked(&mut picker), None);
        let due = picker.due().unwrap();
        picker.ticked(due);
        let (second, second_about) = sessions_asked(&mut picker).unwrap();
        assert_ne!(second, first);
        assert_eq!(second_about.query, "picker");

        picker.heard(Heard::Sessions {
            ask: first,
            found: Ok(page(Vec::new())),
        });
        assert!(said(&picker).contains("Fix session picker"));

        picker.heard(Heard::Sessions {
            ask: second,
            found: Ok(page(vec![summary(PAST, None)])),
        });
        assert!(said(&picker).contains("Fix session picker"));
    }

    #[test]
    fn enter_while_history_debounces_searches_at_once_and_opens_no_stale_row() {
        let past = || vec![summary(PAST, Some("/home/you/fix"))];
        let mut picker = history_of(works(), past());
        typed(&mut picker, "pick");
        assert!(said(&picker).contains("Fix session picker"));
        assert_eq!(press(&mut picker, KeyCode::Enter), Picked::Nothing);
        assert_eq!(picker.due(), None);
        let (ask, about) = sessions_asked(&mut picker).expect("Enter searches at once");
        assert_eq!(about.query, "pick");
        assert!(said(&picker).contains("Fix session picker"));
        assert_eq!(press(&mut picker, KeyCode::Enter), Picked::Nothing);
        assert_eq!(sessions_asked(&mut picker), None);

        let found = Ok(page(past()));
        picker.heard(Heard::Sessions { ask, found });
        assert!(matches!(
            press(&mut picker, KeyCode::Enter),
            Picked::ResumeSession { .. }
        ));
    }

    #[test]
    fn typing_back_to_the_listed_query_keeps_its_rows_with_no_search() {
        let mut picker = history_of(works(), vec![summary(PAST, Some("/home/you/fix"))]);
        typed(&mut picker, "pi");
        picker.ticked(picker.due().unwrap());
        let (ask, _) = sessions_asked(&mut picker).unwrap();
        let found = Ok(page(vec![summary(PAST, Some("/home/you/fix"))]));
        picker.heard(Heard::Sessions { ask, found });

        press(&mut picker, KeyCode::Char('c'));
        assert!(picker.due().is_some());
        press(&mut picker, KeyCode::Backspace);
        press(&mut picker, KeyCode::Char(' '));
        assert_eq!(
            picker.due(),
            None,
            "a space around the query changes nothing"
        );
        assert_eq!(sessions_asked(&mut picker), None);
        assert!(matches!(
            press(&mut picker, KeyCode::Enter),
            Picked::ResumeSession { .. }
        ));
    }

    #[test]
    fn a_debounce_left_behind_waits_for_history_and_asks_on_return() {
        let mut picker = history_of(works(), vec![summary(PAST, None)]);
        press(&mut picker, KeyCode::Char('p'));
        let due = picker.due().unwrap();
        press(&mut picker, KeyCode::BackTab);
        picker.ticked(due);
        assert_eq!(sessions_asked(&mut picker), None);
        press(&mut picker, KeyCode::Tab);
        let (_, about) = sessions_asked(&mut picker).expect("returning to History asks at once");
        assert_eq!(about.query, "p");
    }

    #[test]
    fn history_of_no_worktree_has_the_one_scope_of_all() {
        let unshown = Listing {
            shown: None,
            here: None,
            ..works()
        };
        let mut picker = history_of(unshown, vec![summary(PAST, None)]);
        let shown = said(&picker);
        assert!(shown.contains("History · All"));
        assert!(!shown.contains("<Ctrl s>"), "{shown}");
        control(&mut picker, 's');
        assert_eq!(sessions_asked(&mut picker), None);
        assert!(said(&picker).contains("History · All"));
    }

    #[test]
    fn history_debounces_typing_and_keeps_prior_rows_with_spinner() {
        let mut picker = history_of(works(), vec![summary(PAST, Some("/home/you/fix"))]);
        assert!(said(&picker).contains("Fix session picker"));
        assert_eq!(picker.due(), None);

        typed(&mut picker, "alpha");
        assert_eq!(sessions_asked(&mut picker), None);
        assert!(said(&picker).contains("Fix session picker"));

        let due = picker.due().expect("debounced session ask is scheduled");
        picker.ticked(due.checked_sub(Duration::from_millis(1)).unwrap());
        assert_eq!(sessions_asked(&mut picker), None);

        picker.ticked(due);
        let (ask, about) = sessions_asked(&mut picker).expect("one debounced ask fires");
        assert_eq!(about.query, "alpha");
        assert_eq!(picker.due(), None);

        let over = Rect::new(0, 0, 200, 50);
        let mut buffer = Buffer::empty(over);
        let (_, cadence, _) = picker.draw(
            &mut buffer,
            over,
            now(),
            luned::keys::SingleKeyShortcuts::Enabled,
        );
        assert!(cadence.spinning(), "history spinner spins while asking");
        let shown = said(&picker);
        assert!(shown.contains("Fix session picker"), "{shown}");
        assert!(shown.contains(SpinnerFrame::at(now()).glyph()), "{shown}");

        picker.heard(Heard::Sessions {
            ask,
            found: Ok(page(vec![SessionSummary {
                title: Some("Alpha session".to_owned()),
                ..summary(PAST, Some("/home/you/fix"))
            }])),
        });
        let mut after_buffer = Buffer::empty(over);
        let (_, after_cadence, _) = picker.draw(
            &mut after_buffer,
            over,
            now(),
            luned::keys::SingleKeyShortcuts::Enabled,
        );
        assert!(!after_cadence.spinning());
        assert!(said(&picker).contains("Alpha session"));
    }

    #[test]
    fn history_preview_shows_match_and_action_without_clipping_and_scrolls() {
        let long_prompt = format!("PROMPT_START {} PROMPT_END", "p".repeat(210));
        let long_reply = format!("REPLY_START {} REPLY_END", "r".repeat(210));
        let matched = SessionMatch {
            count: std::num::NonZeroU32::new(4).unwrap(),
            snippet: "matched needle inside transcript".to_owned(),
        };
        let found = SessionSummary {
            first_prompt: Some(long_prompt),
            latest_reply: Some(long_reply),
            matched: Some(matched),
            ..summary(PAST, Some("/home/you/fix/crates/lune"))
        };
        let mut picker = history_of(works(), vec![found]);
        for (width, height) in [(120_u16, 30_u16), (160_u16, 40_u16)] {
            let over = Rect::new(0, 0, width, height);
            let mut buffer = Buffer::empty(over);
            picker.draw(
                &mut buffer,
                over,
                now(),
                luned::keys::SingleKeyShortcuts::Enabled,
            );
            let area = Picker::area(over);
            let inner = Rect::new(area.x + 1, area.y + 1, area.width - 2, area.height - 2);
            let preview = Layout::of(inner).preview.unwrap();
            let top_text = text(&buffer, preview).join("\n");
            assert!(
                top_text.contains("Match (4 hits)"),
                "{width}x{height}: {top_text}"
            );
            assert!(
                top_text.contains("matched needle"),
                "{width}x{height}: {top_text}"
            );
            assert!(
                top_text.contains("Enter resumes:"),
                "{width}x{height}: {top_text}"
            );

            press(&mut picker, KeyCode::PageDown);
            press(&mut picker, KeyCode::PageDown);
            let mut scrolled = Buffer::empty(over);
            picker.draw(
                &mut scrolled,
                over,
                now(),
                luned::keys::SingleKeyShortcuts::Enabled,
            );
            let scrolled_text = text(&scrolled, preview).join("\n");
            assert!(
                scrolled_text.contains("PROMPT_START") || scrolled_text.contains("PROMPT_END"),
                "{width}x{height} after PageDown: {scrolled_text}"
            );

            press(&mut picker, KeyCode::PageUp);
            press(&mut picker, KeyCode::PageUp);
            let mut returned = Buffer::empty(over);
            picker.draw(
                &mut returned,
                over,
                now(),
                luned::keys::SingleKeyShortcuts::Enabled,
            );
            let returned_text = text(&returned, preview).join("\n");
            assert!(
                returned_text.contains("Match (4 hits)"),
                "{width}x{height} after PageUp: {returned_text}"
            );
        }
    }

    #[test]
    fn history_failed_lookup_retries_with_ctrl_r_and_enter() {
        let mut picker = Picker::open(1, List::History, works(), Machine::Local, at_host());
        let (first_ask, _) = sessions_asked(&mut picker).unwrap();
        picker.heard(Heard::Sessions {
            ask: first_ask,
            found: Err("daemon busy".to_owned()),
        });
        let shown = said(&picker);
        assert!(shown.contains("daemon busy"), "{shown}");
        assert!(shown.contains("Ctrl+r or Enter to retry"), "{shown}");
        assert!(shown.contains("<ENTER>"), "{shown}");
        assert!(shown.contains("Retry"), "{shown}");
        assert!(!shown.contains("<Ctrl r>"), "{shown}");

        control(&mut picker, 'r');
        let (second_ask, _) = sessions_asked(&mut picker).expect("Ctrl+r retries failed lookup");
        picker.heard(Heard::Sessions {
            ask: second_ask,
            found: Err("still busy".to_owned()),
        });

        assert_eq!(press(&mut picker, KeyCode::Enter), Picked::Nothing);
        let (third_ask, _) = sessions_asked(&mut picker).expect("Enter retries when no rows");
        picker.heard(Heard::Sessions {
            ask: third_ask,
            found: Ok(page(vec![summary(PAST, Some("/home/you/fix"))])),
        });
        assert!(said(&picker).contains("Fix session picker"));
    }

    #[test]
    fn history_cycles_harness_filter_and_switches_machines() {
        let remote: Destination = "you@mac".parse().unwrap();
        let mut listing = works();
        listing.remotes = vec![(remote.clone(), Runs::default())];
        let mut picker = history_of(listing, vec![summary(PAST, Some("/home/you/fix"))]);
        let initial = said(&picker);
        assert!(initial.contains("<Ctrl s>"), "{initial}");
        assert!(initial.contains("<Ctrl a>"), "{initial}");
        assert!(initial.contains("<Ctrl o>"), "{initial}");

        control(&mut picker, 'a');
        let (ask, about) = sessions_asked(&mut picker).expect("Ctrl+a queries filtered harness");
        assert_eq!(about.harness, Some(agents::Harness::ALL[0]));
        assert!(
            said(&picker).contains(agents::name(agents::Harness::ALL[0])),
            "{}",
            said(&picker)
        );
        picker.heard(Heard::Sessions {
            ask,
            found: Ok(page(vec![summary(PAST, Some("/home/you/fix"))])),
        });

        control(&mut picker, 'o');
        let (ask, about) = sessions_asked(&mut picker).expect("Ctrl+o switches to remote machine");
        assert_eq!(about.on, Machine::Remote(remote.clone()));
        assert_eq!(about.scope, SessionScope::All);
        assert_eq!(about.harness, Some(agents::Harness::ALL[0]));
        let remote_shown = said(&picker);
        assert!(remote_shown.contains("History · All"), "{remote_shown}");
        assert!(remote_shown.contains("you@mac"), "{remote_shown}");
        assert!(!remote_shown.contains("<Ctrl s>"), "{remote_shown}");
        picker.heard(Heard::Sessions {
            ask,
            found: Ok(page(vec![])),
        });
    }

    fn works_with_a_remote() -> (Listing, Machine) {
        let remote: Destination = "you@mac".parse().unwrap();
        let listing = Listing {
            remotes: vec![(remote.clone(), Runs::default())],
            ..works()
        };
        (listing, Machine::Remote(remote))
    }

    #[test]
    fn history_keeps_its_machine_while_that_machine_is_away() {
        let (listing, remote) = works_with_a_remote();
        let mut picker = history_of(listing, vec![summary(PAST, None)]);
        control(&mut picker, 'o');
        let (ask, about) = sessions_asked(&mut picker).unwrap();
        assert_eq!(about.on, remote);
        let found = Ok(page(vec![SessionSummary {
            title: Some("Session on the mac".to_owned()),
            ..summary(PAST, None)
        }]));
        picker.heard(Heard::Sessions { ask, found });

        picker.listed(works());
        assert_eq!(sessions_asked(&mut picker), None);
        let shown = said(&picker);
        assert!(shown.contains("Session on the mac"), "{shown}");
        assert!(shown.contains("History · All · you@mac"), "{shown}");
        assert!(shown.contains("<Ctrl o>"), "{shown}");

        control(&mut picker, 'o');
        let (_, about) = sessions_asked(&mut picker).expect("Ctrl+o leaves a machine that is away");
        assert_eq!(about.on, Machine::Local);
        let shown = said(&picker);
        assert!(!shown.contains("<Ctrl o>"), "{shown}");
    }

    #[test]
    fn history_preview_scrolls_back_at_once_from_its_end() {
        let long = SessionSummary {
            first_prompt: Some(format!("PROMPT_START {}", "word ".repeat(400))),
            ..summary(PAST, Some("/home/you/fix"))
        };
        let mut picker = history_of(works(), vec![long]);
        let top = said(&picker);
        for _ in 0..100 {
            press(&mut picker, KeyCode::PageDown);
            said(&picker);
        }
        let end = said(&picker);
        assert_ne!(end, top);
        press(&mut picker, KeyCode::PageUp);
        assert_ne!(said(&picker), end);
    }

    #[test]
    fn a_small_history_preview_shows_the_middle_of_its_snippet_and_the_action() {
        let snippet = format!("…{}needle{}…", "before ".repeat(13), " after".repeat(14));
        let found = SessionSummary {
            matched: Some(SessionMatch {
                count: std::num::NonZeroU32::MIN,
                snippet,
            }),
            ..summary(PAST, Some("/home/you/fix/crates/lune"))
        };
        let picker = history_of(works(), vec![found]);
        let over = Rect::new(0, 0, 120, 30);
        let mut buffer = Buffer::empty(over);
        picker.draw(
            &mut buffer,
            over,
            now(),
            luned::keys::SingleKeyShortcuts::Enabled,
        );
        let shown = text(&buffer, buffer.area).join("\n");
        assert!(shown.contains("Enter resumes:"), "{shown}");
        assert!(shown.contains("needle"), "{shown}");
    }

    #[test]
    fn history_offers_no_row_action_while_it_searches() {
        let mut picker = history_of(works(), vec![summary(PAST, Some("/home/you/fix"))]);
        let action = |picker: &Picker| {
            let (line, _) = picker.prompt(picker.search_list(), 80);
            line.to_string()
        };
        assert!(action(&picker).contains("Resume"));
        control(&mut picker, 'a');
        let (ask, _) = sessions_asked(&mut picker).unwrap();
        assert!(said(&picker).contains("Fix session picker"));
        assert!(!action(&picker).contains("Resume"));
        assert_eq!(press(&mut picker, KeyCode::Enter), Picked::Nothing);
        let found = Ok(page(Vec::new()));
        picker.heard(Heard::Sessions { ask, found });
        let shown = said(&picker);
        let empty = "no claude sessions in workspace scope";
        assert!(shown.contains(empty), "{shown}");
    }

    #[test]
    fn agents_picker_rows_emit_distinct_status_glyphs_under_colourless() {
        use std::collections::HashSet;

        let listing = Listing {
            local: agents(vec![
                seated("work", 20, 1, "waiter", Mark::Waiting),
                seated("work", 20, 2, "idler", Mark::Idle),
                seated("work", 20, 3, "finisher", Mark::Finished),
                seated("work", 20, 4, "errored", Mark::Error),
                seated("work", 20, 5, "ended", Mark::Ended),
                seated("work", 20, 6, "worker", Mark::Busy),
            ]),
            ..Listing::default()
        };
        let picker = Picker::open(1, List::Agents, listing, Machine::Local, at_host());
        let mut buffer = drawn(&picker);
        moonlight::Look::Colourless.recolour(&mut buffer);
        let (results, _) = parts();
        let lines = text(&buffer, results);

        let expected = [
            ("waiter", "◈"),
            ("idler", "●"),
            ("finisher", "✓"),
            ("errored", "✗"),
            ("ended", "○"),
            ("worker", SpinnerFrame::REST.glyph()),
        ];
        let mut glyphs = HashSet::new();
        for (name, glyph) in expected {
            let line = lines
                .iter()
                .find(|line| line.contains(name))
                .unwrap_or_else(|| panic!("missing {name} in {lines:?}"));
            assert!(
                without_selection_marker(line).starts_with(&format!("{glyph} {name}")),
                "{line:?}"
            );
            glyphs.insert(glyph);
        }
        assert_eq!(glyphs.len(), expected.len());
    }

    fn quick_commands_asked(picker: &mut Picker) -> (Option<Dir>, u64) {
        let asked = picker.asks().into_iter().find_map(|ask| match ask {
            Ask::QuickCommands { dir, ask, .. } => Some((dir, ask)),
            _ => None,
        });
        asked.expect("the palette asks for quick commands")
    }

    fn quick_command(
        source: QuickCommandSource,
        mode: QuickCommandMode,
        runs: &str,
    ) -> QuickCommand {
        QuickCommand {
            id: QuickCommandId::parse("cargo-test").unwrap(),
            label: Name::parse("Run the Suite").unwrap(),
            source,
            mode,
            scope_tag: Some(Name::parse("rust").unwrap()),
            kind: QuickCommandKind::Shell(ShellCommand::Script(ShellScript::parse(runs).unwrap())),
        }
    }

    fn checkout(file: CheckoutFile) -> CheckoutConfig {
        CheckoutConfig {
            root: directory("/home/you/fix"),
            file,
            digest: ConfigDigest::of("one"),
        }
    }

    fn listing_of(
        commands: Vec<QuickCommand>,
        untrusted: Vec<CheckoutConfig>,
    ) -> QuickCommandsFound {
        let warnings = Vec::new();
        QuickCommandsFound {
            loaded: LoadedQuickCommands { commands, warnings },
            untrusted,
        }
    }

    fn palette_of(found: Result<QuickCommandsFound, String>) -> Picker {
        let palette = at_fix(Origin::Views);
        let mut picker = Picker::open(1, List::Actions, works(), Machine::Local, palette);
        let (_, ask) = quick_commands_asked(&mut picker);
        picker.heard(Heard::QuickCommands { ask, found });
        picker
    }

    fn prompt_quick_command(
        id: &str,
        label: &str,
        source: QuickCommandSource,
        mode: QuickCommandMode,
        harness: Option<agents::Harness>,
    ) -> QuickCommand {
        QuickCommand {
            id: QuickCommandId::parse(id).unwrap(),
            label: Name::parse(label).unwrap(),
            source,
            mode,
            scope_tag: None,
            kind: QuickCommandKind::Prompt(PromptCommand {
                prompt: PromptText::parse("review the diff").unwrap(),
                harness,
            }),
        }
    }

    fn picked(
        picker: &Picker,
        command: &QuickCommand,
        action: QuickCommandAction,
        trusts: Option<CheckoutConfig>,
    ) -> Picked {
        picked_with_override(picker, command, action, trusts, None)
    }

    fn picked_with_override(
        picker: &Picker,
        command: &QuickCommand,
        action: QuickCommandAction,
        trusts: Option<CheckoutConfig>,
        override_harness: Option<agents::Harness>,
    ) -> Picked {
        match action {
            QuickCommandAction::Copy => Picked::QuickCommand(QuickCommandPick::Copy {
                text: command.insert_text(),
            }),
            QuickCommandAction::Run(mode) => {
                let execution = QuickCommandExecution::resolve(
                    command,
                    mode,
                    override_harness,
                    picker.palette.agent.harness(),
                )
                .unwrap();
                Picked::QuickCommand(QuickCommandPick::Run(Box::new(QuickCommandRun {
                    context: picker.palette.context.clone(),
                    label: command.label.clone(),
                    execution,
                    trusts,
                })))
            }
        }
    }

    #[test]
    fn unpinned_prompt_quick_command_shows_and_cycles_palette_agent() {
        let command = prompt_quick_command(
            "review-diff",
            "Review Diff",
            QuickCommandSource::Global,
            QuickCommandMode::TAB,
            None,
        );
        let mut picker = palette_of(Ok(listing_of(vec![command.clone()], Vec::new())));
        typed(&mut picker, "review-diff");

        assert_eq!(
            picker.palette_agent_harness(),
            Some(agents::Harness::ClaudeCode)
        );
        assert!(
            picker
                .keys(luned::keys::SingleKeyShortcuts::Enabled)
                .contains(&(Hint::Tab, agents::name(agents::Harness::ClaudeCode)))
        );
        let shown = said(&picker);
        assert!(shown.contains("claude"), "{shown}");

        let switched = press(&mut picker, KeyCode::Tab);
        assert_eq!(switched, Picked::KeepAgent(agents::Harness::Pi));
        assert_eq!(picker.palette.agent.harness(), agents::Harness::Pi);
        assert_eq!(picker.palette_agent_harness(), Some(agents::Harness::Pi));
        assert!(
            picker
                .keys(luned::keys::SingleKeyShortcuts::Enabled)
                .contains(&(Hint::Tab, agents::name(agents::Harness::Pi)))
        );

        let entered = press(&mut picker, KeyCode::Enter);
        assert_eq!(
            entered,
            picked(
                &picker,
                &command,
                QuickCommandAction::Run(QuickCommandMode::TAB),
                None,
            )
        );
        for (key, action) in [
            ('t', QuickCommandAction::Run(QuickCommandMode::TAB)),
            ('r', QuickCommandAction::Run(QuickCommandMode::SPLIT_RIGHT)),
            ('d', QuickCommandAction::Run(QuickCommandMode::SPLIT_DOWN)),
            ('e', QuickCommandAction::Run(QuickCommandMode::Insert)),
            ('y', QuickCommandAction::Copy),
        ] {
            let pressed = control(&mut picker, key);
            assert_eq!(pressed, picked(&picker, &command, action, None), "{key}");
        }
    }

    #[test]
    fn pinned_prompt_quick_command_shows_badge_and_cycles_temporary_override() {
        let pinned = prompt_quick_command(
            "codex-review",
            "Codex Review",
            QuickCommandSource::Global,
            QuickCommandMode::TAB,
            Some(agents::Harness::Codex),
        );
        let other = QuickCommand {
            id: QuickCommandId::parse("codex-shell").unwrap(),
            label: Name::parse("Codex Shell").unwrap(),
            source: QuickCommandSource::Global,
            mode: QuickCommandMode::SPLIT_RIGHT,
            scope_tag: None,
            kind: QuickCommandKind::Shell(ShellCommand::Script(
                ShellScript::parse("cargo test").unwrap(),
            )),
        };
        let mut picker = palette_of(Ok(listing_of(
            vec![other.clone(), pinned.clone()],
            Vec::new(),
        )));

        typed(&mut picker, "codex");
        let filtered = said(&picker);
        assert!(
            filtered.contains("global · prompt · codex · tab"),
            "{filtered}"
        );

        typed(&mut picker, "-review");
        assert_eq!(picker.palette.agent.harness(), agents::Harness::ClaudeCode);
        assert_eq!(picker.palette_agent_harness(), Some(agents::Harness::Codex));
        assert!(
            picker
                .keys(luned::keys::SingleKeyShortcuts::Enabled)
                .contains(&(Hint::Tab, agents::name(agents::Harness::Codex)))
        );
        let selected_view = said(&picker);
        assert!(
            selected_view.contains("global · prompt · codex · tab"),
            "{selected_view}"
        );

        let default_launch = press(&mut picker, KeyCode::Enter);
        assert_eq!(
            default_launch,
            picked(
                &picker,
                &pinned,
                QuickCommandAction::Run(QuickCommandMode::TAB),
                None,
            )
        );

        assert_eq!(press(&mut picker, KeyCode::Tab), Picked::Nothing);
        assert_eq!(picker.palette.agent.harness(), agents::Harness::ClaudeCode);
        assert_eq!(
            picker.palette_agent_harness(),
            Some(agents::Harness::ClaudeCode)
        );
        assert!(
            picker
                .keys(luned::keys::SingleKeyShortcuts::Enabled)
                .contains(&(Hint::Tab, agents::name(agents::Harness::ClaudeCode)))
        );

        let overridden = press(&mut picker, KeyCode::Enter);
        assert_eq!(
            overridden,
            picked_with_override(
                &picker,
                &pinned,
                QuickCommandAction::Run(QuickCommandMode::TAB),
                None,
                Some(agents::Harness::ClaudeCode),
            )
        );

        let split = control(&mut picker, 'r');
        assert_eq!(
            split,
            picked_with_override(
                &picker,
                &pinned,
                QuickCommandAction::Run(QuickCommandMode::SPLIT_RIGHT),
                None,
                Some(agents::Harness::ClaudeCode),
            )
        );

        assert_eq!(
            control(&mut picker, 'e'),
            Picked::QuickCommand(QuickCommandPick::Run(Box::new(QuickCommandRun {
                context: picker.palette.context.clone(),
                label: pinned.label.clone(),
                execution: QuickCommandExecution::Insert {
                    text: pinned.insert_text(),
                },
                trusts: None,
            })))
        );
        assert_eq!(
            control(&mut picker, 'y'),
            Picked::QuickCommand(QuickCommandPick::Copy {
                text: pinned.insert_text(),
            })
        );

        assert_eq!(press(&mut picker, KeyCode::Tab), Picked::Nothing);
        assert_eq!(picker.palette_agent_harness(), Some(agents::Harness::Pi));
        assert_eq!(press(&mut picker, KeyCode::Tab), Picked::Nothing);
        assert_eq!(
            picker.palette_agent_harness(),
            Some(agents::Harness::Antigravity)
        );
        assert_eq!(press(&mut picker, KeyCode::Tab), Picked::Nothing);
        assert_eq!(picker.palette_agent_harness(), Some(agents::Harness::Codex));
        assert_eq!(picker.search_harness_override(), None);
    }

    #[test]
    fn pinned_prompt_override_clears_when_selection_moves_and_survives_trust_confirmation() {
        let config = checkout(CheckoutFile::Repository);
        let pinned = prompt_quick_command(
            "pinned-prompt",
            "Pinned Prompt",
            QuickCommandSource::Checkout(config.clone()),
            QuickCommandMode::TAB,
            Some(agents::Harness::Pi),
        );
        let shell = quick_command(
            QuickCommandSource::Global,
            QuickCommandMode::SPLIT_RIGHT,
            "cargo test",
        );
        let mut picker = palette_of(Ok(listing_of(
            vec![pinned.clone(), shell.clone()],
            vec![config.clone()],
        )));

        let pinned_index = picker
            .actions
            .rows
            .iter()
            .position(|row| matches!(&row.key, Key::QuickCommand(cmd) if cmd.id == pinned.id))
            .unwrap();
        picker.actions.at = Some(pinned_index);
        assert_eq!(picker.palette_agent_harness(), Some(agents::Harness::Pi));

        assert_eq!(press(&mut picker, KeyCode::Tab), Picked::Nothing);
        assert_eq!(
            picker.palette_agent_harness(),
            Some(agents::Harness::Antigravity)
        );

        press(&mut picker, KeyCode::Down);
        assert_eq!(picker.palette_agent_harness(), None);
        press(&mut picker, KeyCode::Up);
        assert_eq!(picker.palette_agent_harness(), Some(agents::Harness::Pi));

        assert_eq!(press(&mut picker, KeyCode::Tab), Picked::Nothing);
        assert_eq!(press(&mut picker, KeyCode::Enter), Picked::Nothing);
        let trust_open = said(&picker);
        assert!(trust_open.contains("ask agy"), "{trust_open}");
        assert_eq!(press(&mut picker, KeyCode::Esc), Picked::Nothing);
        assert_eq!(
            picker.palette_agent_harness(),
            Some(agents::Harness::Antigravity)
        );

        assert_eq!(control(&mut picker, 'e'), Picked::Nothing);
        let trust_insert = said(&picker);
        assert!(trust_insert.contains("insert"), "{trust_insert}");
        assert!(!trust_insert.contains("ask agy"), "{trust_insert}");
        assert_eq!(press(&mut picker, KeyCode::Char('n')), Picked::Nothing);
        assert_eq!(
            picker.palette_agent_harness(),
            Some(agents::Harness::Antigravity)
        );

        assert_eq!(press(&mut picker, KeyCode::Enter), Picked::Nothing);
        let agreed = press(&mut picker, KeyCode::Char('y'));
        assert_eq!(
            agreed,
            picked_with_override(
                &picker,
                &pinned,
                QuickCommandAction::Run(QuickCommandMode::TAB),
                Some(config),
                Some(agents::Harness::Antigravity),
            )
        );
    }

    #[test]
    fn shell_quick_command_hides_agent_indicator_and_ignores_tab() {
        let command = quick_command(
            QuickCommandSource::Global,
            QuickCommandMode::SPLIT_RIGHT,
            "cargo test",
        );
        let mut picker = palette_of(Ok(listing_of(vec![command], Vec::new())));
        typed(&mut picker, "cargo-test");

        assert_eq!(picker.palette_agent_harness(), None);
        assert!(
            !picker
                .keys(luned::keys::SingleKeyShortcuts::Enabled)
                .iter()
                .any(|(hint, _)| *hint == Hint::Tab)
        );
        assert_eq!(press(&mut picker, KeyCode::Tab), Picked::Nothing);
        assert_eq!(picker.palette.agent.harness(), agents::Harness::ClaudeCode);
    }

    #[test]
    fn a_quick_command_is_found_by_its_id_and_runs_in_its_mode_or_the_one_pressed() {
        let global = QuickCommandSource::Global;
        let command = quick_command(global, QuickCommandMode::SPLIT_RIGHT, "cargo test");
        let mut picker = palette_of(Ok(listing_of(vec![command.clone()], Vec::new())));
        typed(&mut picker, "cargo-test");
        let run = QuickCommandAction::Run;

        let entered = press(&mut picker, KeyCode::Enter);
        assert_eq!(
            entered,
            picked(&picker, &command, run(QuickCommandMode::SPLIT_RIGHT), None)
        );
        for (key, action) in [
            ('t', run(QuickCommandMode::TAB)),
            ('r', run(QuickCommandMode::SPLIT_RIGHT)),
            ('d', run(QuickCommandMode::SPLIT_DOWN)),
            ('e', run(QuickCommandMode::Insert)),
            ('y', QuickCommandAction::Copy),
        ] {
            let pressed = control(&mut picker, key);
            assert_eq!(pressed, picked(&picker, &command, action, None), "{key}");
        }
    }

    #[test]
    fn quick_command_keys_do_nothing_on_another_row() {
        let mut picker = palette_of(Ok(listing_of(Vec::new(), Vec::new())));
        for key in ['t', 'r', 'd', 'e', 'y'] {
            assert_eq!(control(&mut picker, key), Picked::Nothing, "{key}");
        }
    }

    #[test]
    fn a_command_of_either_checkout_file_runs_only_after_its_file_is_trusted() {
        for (file, title) in [
            (CheckoutFile::Repository, "Trust repository commands"),
            (CheckoutFile::Local, "Trust local commands"),
        ] {
            let config = checkout(file);
            let source = QuickCommandSource::Checkout(config.clone());
            let command = quick_command(source, QuickCommandMode::TAB, "npm run dev");
            let run = QuickCommandAction::Run(QuickCommandMode::TAB);
            let mut picker =
                palette_of(Ok(listing_of(vec![command.clone()], vec![config.clone()])));
            typed(&mut picker, "cargo-test");

            for back in [KeyCode::Esc, KeyCode::Backspace, KeyCode::Char('n')] {
                assert_eq!(press(&mut picker, KeyCode::Enter), Picked::Nothing);
                let shown = said(&picker);
                assert!(shown.contains(title), "{shown}");
                assert!(shown.contains(file.name()), "{shown}");
                assert!(shown.contains("npm run dev"), "{shown}");
                assert_eq!(press(&mut picker, KeyCode::Enter), Picked::Nothing);
                assert!(said(&picker).contains(title));
                assert_eq!(press(&mut picker, back), Picked::Nothing);
                assert!(!said(&picker).contains(title));
            }
            let copied = control(&mut picker, 'y');
            assert_eq!(
                copied,
                picked(&picker, &command, QuickCommandAction::Copy, None)
            );

            assert_eq!(press(&mut picker, KeyCode::Enter), Picked::Nothing);
            let agreed = press(&mut picker, KeyCode::Char('y'));
            assert_eq!(agreed, picked(&picker, &command, run, Some(config)));

            let mut trusted = palette_of(Ok(listing_of(vec![command.clone()], Vec::new())));
            typed(&mut trusted, "cargo-test");
            let entered = press(&mut trusted, KeyCode::Enter);
            assert_eq!(entered, picked(&trusted, &command, run, None));
        }
    }

    #[test]
    fn each_untrusted_file_is_named_once_and_a_trusted_one_not_at_all() {
        let folder = tempfile::tempdir().unwrap();
        let store = QuickCommandTrustStore::at(folder.path().join("trust.json"));
        let [repository, local] = [CheckoutFile::Repository, CheckoutFile::Local].map(checkout);
        let of = |config: &CheckoutConfig| {
            let source = QuickCommandSource::Checkout(config.clone());
            quick_command(source, QuickCommandMode::TAB, "npm run dev")
        };
        let loaded = LoadedQuickCommands {
            commands: vec![of(&local), of(&repository), of(&repository)],
            warnings: Vec::new(),
        };
        let untrusted = |on: &Machine| QuickCommandsFound::of(loaded.clone(), on, &store).untrusted;
        assert_eq!(
            untrusted(&Machine::Local),
            [local.clone(), repository.clone()]
        );
        store.trust(None, &local).unwrap();
        assert_eq!(
            untrusted(&Machine::Local),
            std::slice::from_ref(&repository)
        );
        let far = Machine::Remote("far".parse().unwrap());
        assert_eq!(untrusted(&far), [local, repository]);
    }

    #[test]
    fn the_palette_says_why_quick_commands_are_missing_until_the_next_key() {
        let mut warned = listing_of(Vec::new(), Vec::new());
        warned.loaded.warnings = vec![
            "/repo/lune.toml is writable by group or others\u{1b}".to_owned(),
            "another".to_owned(),
        ];
        for (found, says) in [
            (
                Ok(warned),
                "/repo/lune.toml is writable by group or others\\x1b (and 1",
            ),
            (
                Err("luned is not running".to_owned()),
                "luned is not running",
            ),
        ] {
            let mut picker = palette_of(found);
            let shown = said(&picker);
            assert!(shown.contains("quick commands: "), "{shown}");
            assert!(shown.contains(says), "{shown}");
            typed(&mut picker, "t");
            assert!(!said(&picker).contains("quick commands: "));
        }
    }

    #[test]
    fn quick_commands_come_from_the_worktree_and_not_where_its_terminal_went() {
        let mut palette = at_fix(Origin::Views);
        let mut view = palette.context.view_row().unwrap().clone();
        view.shelved.as_mut().unwrap().folder.dir = directory("/elsewhere");
        palette.context = Context::of_view(
            Machine::Local,
            directory("/home/you"),
            fix_worktree_row(),
            view,
            Origin::Views,
        );
        let mut picker = Picker::open(1, List::Actions, works(), Machine::Local, palette);
        let (dir, _) = quick_commands_asked(&mut picker);
        assert_eq!(dir, Some(fix_worktree_row().folder));
    }

    #[test]
    fn the_trust_question_shows_a_script_line_by_line_and_counts_what_it_cuts() {
        let config = checkout(CheckoutFile::Repository);
        let source = QuickCommandSource::Checkout(config.clone());
        let command = quick_command(source, QuickCommandMode::TAB, "one\n\n  two\nthree");
        let lines = |rows| {
            let size = PanelSize { columns: 200, rows };
            let lines = trust_lines(&command, &config, run_cli::TrustAction::RunShell, size);
            assert!(lines.len() <= rows);
            lines.iter().map(ToString::to_string).collect::<Vec<_>>()
        };
        let whole = lines(6);
        assert!(whole[0].starts_with(" Trust every command in /home/you/fix/lune.toml"));
        assert_eq!(whole[1..], ["", " one", "", "   two", " three"]);
        assert_eq!(
            lines(5)[2..],
            [" one", "", " … 2 more lines: read the file first"]
        );
    }

    #[test]
    fn untrusted_quick_command_without_focus_stays_in_search_with_inline_error() {
        let config = checkout(CheckoutFile::Local);
        let source = QuickCommandSource::Checkout(config.clone());
        let open_cmd = quick_command(source.clone(), QuickCommandMode::TAB, "npm run dev");
        let insert_cmd = quick_command(source, QuickCommandMode::Insert, "npm run dev");

        let mut worktree_only = at_fix(Origin::Views);
        worktree_only.context = Context::of_worktree(
            Machine::Local,
            directory("/home/you"),
            fix_worktree_row(),
            Origin::Views,
        );
        let mut picker = Picker::open(1, List::Actions, works(), Machine::Local, worktree_only);
        let (_, ask) = quick_commands_asked(&mut picker);
        picker.heard(Heard::QuickCommands {
            ask,
            found: Ok(listing_of(vec![insert_cmd], vec![config.clone()])),
        });
        typed(&mut picker, "cargo-test");
        assert_eq!(press(&mut picker, KeyCode::Enter), Picked::Nothing);
        let shown = said(&picker);
        assert!(
            shown.contains("focus a terminal to insert a quick command"),
            "{shown}"
        );
        assert!(!shown.contains("Trust local commands"), "{shown}");
        assert!(matches!(
            picker.mode,
            Mode::Commands {
                stage: CommandStage::Search { error: Some(_), .. },
                ..
            }
        ));

        let mut machine_only = at_fix(Origin::Views);
        machine_only.context = Context::of_machine(Machine::Local, Origin::Views);
        let mut picker = Picker::open(1, List::Actions, works(), Machine::Local, machine_only);
        let (_, ask) = quick_commands_asked(&mut picker);
        picker.heard(Heard::QuickCommands {
            ask,
            found: Ok(listing_of(vec![open_cmd], vec![config])),
        });
        typed(&mut picker, "cargo-test");
        assert_eq!(press(&mut picker, KeyCode::Enter), Picked::Nothing);
        let shown = said(&picker);
        assert!(
            shown.contains("focus a worktree to run a quick command"),
            "{shown}"
        );
        assert!(!shown.contains("Trust local commands"), "{shown}");
        assert!(matches!(
            picker.mode,
            Mode::Commands {
                stage: CommandStage::Search { error: Some(_), .. },
                ..
            }
        ));
    }

    #[test]
    fn trust_modal_shows_effective_mode_resolved_agent_and_source_title() {
        use luned::quick_commands::{PromptCommand, PromptText};

        let local = checkout(CheckoutFile::Local);
        let unpinned = QuickCommand {
            id: QuickCommandId::parse("quick-branch-check").unwrap(),
            label: Name::parse("Branch Check").unwrap(),
            source: QuickCommandSource::Checkout(local.clone()),
            mode: QuickCommandMode::TAB,
            scope_tag: None,
            kind: QuickCommandKind::Prompt(PromptCommand {
                prompt: PromptText::parse("Review this branch").unwrap(),
                harness: None,
            }),
        };
        let mut palette = at_fix(Origin::Views);
        palette.agent = agents::Picked::ByYou(agents::Harness::Codex);
        let mut picker = Picker::open(1, List::Actions, works(), Machine::Local, palette);
        let (_, ask) = quick_commands_asked(&mut picker);
        picker.heard(Heard::QuickCommands {
            ask,
            found: Ok(listing_of(vec![unpinned], vec![local])),
        });
        typed(&mut picker, "quick-branch-check");

        assert_eq!(press(&mut picker, KeyCode::Enter), Picked::Nothing);
        let open_shown = said(&picker);
        let open_words = open_shown
            .replace('│', " ")
            .split_whitespace()
            .collect::<Vec<_>>()
            .join(" ");
        assert!(open_shown.contains("Trust local commands"), "{open_shown}");
        assert!(open_words.contains("ask codex"), "{open_shown}");

        assert_eq!(press(&mut picker, KeyCode::Esc), Picked::Nothing);
        assert_eq!(control(&mut picker, 'e'), Picked::Nothing);
        let insert_shown = said(&picker);
        assert!(
            insert_shown.contains("Trust local commands"),
            "{insert_shown}"
        );
        assert!(insert_shown.contains("insert"), "{insert_shown}");
        assert!(!insert_shown.contains("ask codex"), "{insert_shown}");

        let repo = checkout(CheckoutFile::Repository);
        let pinned = QuickCommand {
            id: QuickCommandId::parse("ask-pi").unwrap(),
            label: Name::parse("Ask Pi").unwrap(),
            source: QuickCommandSource::Checkout(repo.clone()),
            mode: QuickCommandMode::TAB,
            scope_tag: None,
            kind: QuickCommandKind::Prompt(PromptCommand {
                prompt: PromptText::parse("Summarize changes").unwrap(),
                harness: Some(agents::Harness::Pi),
            }),
        };
        let mut palette = at_fix(Origin::Views);
        palette.agent = agents::Picked::ByYou(agents::Harness::Codex);
        let mut picker = Picker::open(1, List::Actions, works(), Machine::Local, palette);
        let (_, ask) = quick_commands_asked(&mut picker);
        picker.heard(Heard::QuickCommands {
            ask,
            found: Ok(listing_of(vec![pinned], vec![repo])),
        });
        typed(&mut picker, "ask-pi");

        assert_eq!(press(&mut picker, KeyCode::Enter), Picked::Nothing);
        let repo_shown = said(&picker);
        assert!(
            repo_shown.contains("Trust repository commands"),
            "{repo_shown}"
        );
        assert!(repo_shown.contains("ask pi"), "{repo_shown}");
    }

    fn relative(path: &str) -> RelativePath {
        RelativePath::parse(path.to_owned()).unwrap()
    }

    #[test]
    fn quick_open_lists_filters_previews_and_opens_worktree_files() {
        use luned::files::{FileBody, ListedWorktreeFiles, ReadFileContent, WorktreeFileEntry};

        let listing = works();
        let expected_wt = listing.shown.as_ref().unwrap().1.worktree;
        let mut picker = Picker::open(1, List::Files, listing, Machine::Local, at_host());
        let asks = picker.asks();
        assert!(
            asks.contains(&Ask::WorktreeFiles {
                on: Machine::Local,
                worktree: expected_wt,
                ask: 1,
            }),
            "asks were {asks:?}"
        );

        picker.heard(Heard::WorktreeFiles {
            on: Machine::Local,
            worktree: expected_wt,
            ask: 1,
            found: Ok(ListedWorktreeFiles {
                files: vec![
                    WorktreeFileEntry {
                        path: relative("Cargo.toml"),
                        status: Some(FileState::Unstaged),
                    },
                    WorktreeFileEntry {
                        path: relative("src/main.rs"),
                        status: Some(FileState::Untracked),
                    },
                    WorktreeFileEntry {
                        path: relative("src/file_view.rs"),
                        status: None,
                    },
                ],
                truncated: false,
            }),
        });
        assert_eq!(picker.files.rows.len(), 3);

        typed(&mut picker, "fview");
        assert_eq!(picker.files.rows.len(), 1);
        assert_eq!(picker.files.rows[0].key.path.as_str(), "src/file_view.rs");

        let due = picker.due().expect("selected file schedules preview");
        picker.ticked(due);
        let preview_asks = picker.asks();
        assert!(
            preview_asks.contains(&Ask::FilePreview {
                on: Machine::Local,
                worktree: expected_wt,
                path: relative("src/file_view.rs"),
            }),
            "preview asks were {preview_asks:?}"
        );

        picker.heard(Heard::FilePreview {
            on: Machine::Local,
            worktree: expected_wt,
            path: relative("src/file_view.rs"),
            read: Ok(ReadFileContent {
                total_bytes: 27,
                body: FileBody::Text {
                    content: "pub fn preview_marker() {}\n".to_owned(),
                    truncated: false,
                },
            }),
        });
        let rendered = said(&picker);
        assert!(rendered.contains("preview_marker"), "{rendered}");

        assert_eq!(
            press(&mut picker, KeyCode::Enter),
            Picked::OpenFile {
                on: Machine::Local,
                worktree: expected_wt,
                path: relative("src/file_view.rs"),
            }
        );
    }

    #[test]
    fn quick_open_preview_reports_binary_files_without_crashing() {
        use luned::files::{FileBody, ListedWorktreeFiles, ReadFileContent, WorktreeFileEntry};

        let listing = works();
        let expected_wt = listing.shown.as_ref().unwrap().1.worktree;
        let mut picker = Picker::open(1, List::Files, listing, Machine::Local, at_host());
        let _ = picker.asks();
        picker.heard(Heard::WorktreeFiles {
            on: Machine::Local,
            worktree: expected_wt,
            ask: 1,
            found: Ok(ListedWorktreeFiles {
                files: vec![WorktreeFileEntry {
                    path: relative("assets/logo.png"),
                    status: None,
                }],
                truncated: false,
            }),
        });
        let due = picker
            .due()
            .expect("selected binary file schedules preview");
        picker.ticked(due);
        let _ = picker.asks();
        picker.heard(Heard::FilePreview {
            on: Machine::Local,
            worktree: expected_wt,
            path: relative("assets/logo.png"),
            read: Ok(ReadFileContent {
                total_bytes: 2048,
                body: FileBody::Binary,
            }),
        });
        let rendered = said(&picker);
        assert!(rendered.contains("binary file (2048 bytes)"), "{rendered}");
    }

    #[test]
    fn quick_open_failed_lookup_retries_with_ctrl_r_and_enter() {
        use luned::files::{ListedWorktreeFiles, WorktreeFileEntry};

        let listing = works();
        let expected_wt = listing.shown.as_ref().unwrap().1.worktree;
        let mut picker = Picker::open(1, List::Files, listing, Machine::Local, at_host());
        let first_asks = picker.asks();
        assert!(
            first_asks.contains(&Ask::WorktreeFiles {
                on: Machine::Local,
                worktree: expected_wt,
                ask: 1,
            }),
            "first asks were {first_asks:?}"
        );

        assert_eq!(press(&mut picker, KeyCode::Enter), Picked::Nothing);
        control(&mut picker, 'r');
        assert!(
            picker.asks().is_empty(),
            "Enter and Ctrl+r must not issue duplicate asks while asking"
        );

        picker.heard(Heard::WorktreeFiles {
            on: Machine::Local,
            worktree: expected_wt,
            ask: 1,
            found: Err("worktree unreachable".to_owned()),
        });
        let shown = said(&picker);
        assert!(shown.contains("worktree unreachable"), "{shown}");
        assert!(shown.contains("Ctrl+r or Enter to retry"), "{shown}");
        assert!(shown.contains("<ENTER>"), "{shown}");
        assert!(shown.contains("Retry"), "{shown}");
        assert!(!shown.contains("<Ctrl r>"), "{shown}");

        control(&mut picker, 'r');
        let second_asks = picker.asks();
        assert!(
            second_asks.contains(&Ask::WorktreeFiles {
                on: Machine::Local,
                worktree: expected_wt,
                ask: 2,
            }),
            "Ctrl+r should retry failed file lookup, asks were {second_asks:?}"
        );
        picker.heard(Heard::WorktreeFiles {
            on: Machine::Local,
            worktree: expected_wt,
            ask: 2,
            found: Err("still unreachable".to_owned()),
        });

        assert_eq!(press(&mut picker, KeyCode::Enter), Picked::Nothing);
        let third_asks = picker.asks();
        assert!(
            third_asks.contains(&Ask::WorktreeFiles {
                on: Machine::Local,
                worktree: expected_wt,
                ask: 3,
            }),
            "Enter should retry failed file lookup, asks were {third_asks:?}"
        );
        picker.heard(Heard::WorktreeFiles {
            on: Machine::Local,
            worktree: expected_wt,
            ask: 3,
            found: Ok(ListedWorktreeFiles {
                files: vec![WorktreeFileEntry {
                    path: relative("src/lib.rs"),
                    status: None,
                }],
                truncated: false,
            }),
        });
        let recovered = said(&picker);
        assert!(recovered.contains("src/lib.rs"), "{recovered}");
        assert!(
            !recovered.contains("Ctrl+r or Enter to retry"),
            "{recovered}"
        );
    }

    #[test]
    fn quick_open_preview_keeps_git_status_and_byte_size_in_header() {
        use luned::files::{FileBody, ListedWorktreeFiles, ReadFileContent, WorktreeFileEntry};

        let listing = works();
        let expected_wt = listing.shown.as_ref().unwrap().1.worktree;
        let mut picker = Picker::open(1, List::Files, listing, Machine::Local, at_host());
        let _ = picker.asks();
        picker.heard(Heard::WorktreeFiles {
            on: Machine::Local,
            worktree: expected_wt,
            ask: 1,
            found: Ok(ListedWorktreeFiles {
                files: vec![
                    WorktreeFileEntry {
                        path: relative("src/main.rs"),
                        status: Some(FileState::Unstaged),
                    },
                    WorktreeFileEntry {
                        path: relative("assets/icon.png"),
                        status: Some(FileState::Untracked),
                    },
                    WorktreeFileEntry {
                        path: relative("README.md"),
                        status: None,
                    },
                ],
                truncated: false,
            }),
        });

        let due = picker.due().expect("first file schedules preview");
        picker.ticked(due);
        let _ = picker.asks();
        picker.heard(Heard::FilePreview {
            on: Machine::Local,
            worktree: expected_wt,
            path: relative("src/main.rs"),
            read: Ok(ReadFileContent {
                total_bytes: 128,
                body: FileBody::Text {
                    content: "fn main() {}\n".to_owned(),
                    truncated: false,
                },
            }),
        });
        let text_rendered = said(&picker);
        assert!(
            text_rendered.contains("modified · 128 B"),
            "{text_rendered}"
        );

        press(&mut picker, KeyCode::Down);
        let due = picker.due().expect("second file schedules preview");
        picker.ticked(due);
        let _ = picker.asks();
        picker.heard(Heard::FilePreview {
            on: Machine::Local,
            worktree: expected_wt,
            path: relative("assets/icon.png"),
            read: Ok(ReadFileContent {
                total_bytes: 512,
                body: FileBody::Binary,
            }),
        });
        let binary_rendered = said(&picker);
        assert!(
            binary_rendered.contains("untracked · 512 B"),
            "{binary_rendered}"
        );

        press(&mut picker, KeyCode::Down);
        let due = picker.due().expect("third file schedules preview");
        picker.ticked(due);
        let _ = picker.asks();
        picker.heard(Heard::FilePreview {
            on: Machine::Local,
            worktree: expected_wt,
            path: relative("README.md"),
            read: Ok(ReadFileContent {
                total_bytes: 64,
                body: FileBody::Text {
                    content: "# hello\n".to_owned(),
                    truncated: false,
                },
            }),
        });
        let plain_rendered = said(&picker);
        assert!(plain_rendered.contains("64 B"), "{plain_rendered}");
        assert!(!plain_rendered.contains("· 64 B"), "{plain_rendered}");
    }

    #[test]
    fn quick_open_truncated_preview_keeps_notice_visible_inside_frame() {
        use luned::files::{FileBody, ListedWorktreeFiles, ReadFileContent, WorktreeFileEntry};

        let listing = works();
        let expected_wt = listing.shown.as_ref().unwrap().1.worktree;
        let mut picker = Picker::open(1, List::Files, listing, Machine::Local, at_host());
        let _ = picker.asks();
        picker.heard(Heard::WorktreeFiles {
            on: Machine::Local,
            worktree: expected_wt,
            ask: 1,
            found: Ok(ListedWorktreeFiles {
                files: vec![WorktreeFileEntry {
                    path: relative("src/big.rs"),
                    status: Some(FileState::Staged),
                }],
                truncated: false,
            }),
        });
        let due = picker.due().expect("selected file schedules preview");
        picker.ticked(due);
        let _ = picker.asks();
        let content = (1..=60)
            .map(|n| format!("let line_{n} = {n};"))
            .collect::<Vec<_>>()
            .join("\n");
        picker.heard(Heard::FilePreview {
            on: Machine::Local,
            worktree: expected_wt,
            path: relative("src/big.rs"),
            read: Ok(ReadFileContent {
                total_bytes: 4096,
                body: FileBody::Text {
                    content,
                    truncated: true,
                },
            }),
        });

        let rendered = said(&picker);
        assert!(rendered.contains("staged · 4096 B"), "{rendered}");
        assert!(rendered.contains("let line_19 = 19;"), "{rendered}");
        assert!(!rendered.contains("let line_20 = 20;"), "{rendered}");
        assert!(rendered.contains("… (preview truncated)"), "{rendered}");

        let one_body_row = Rect::new(0, 0, 120, 19);
        let mut buffer = Buffer::empty(one_body_row);
        picker.draw(
            &mut buffer,
            one_body_row,
            now(),
            luned::keys::SingleKeyShortcuts::Enabled,
        );
        let compact = text(&buffer, one_body_row).join(" ");
        assert!(compact.contains("… (preview truncated)"), "{compact}");
        assert!(!compact.contains("let line_1 = 1;"), "{compact}");

        let zero_body_rows = Rect::new(0, 0, 120, 17);
        let mut buffer = Buffer::empty(zero_body_rows);
        picker.draw(
            &mut buffer,
            zero_body_rows,
            now(),
            luned::keys::SingleKeyShortcuts::Enabled,
        );
        let cramped = text(&buffer, zero_body_rows).join(" ");
        assert!(!cramped.contains("… (preview truncated)"), "{cramped}");
    }

    #[test]
    fn quick_open_clears_stale_lookup_when_no_active_worktree() {
        use luned::files::{ListedWorktreeFiles, WorktreeFileEntry};

        let listing = works();
        let expected_wt = listing.shown.as_ref().unwrap().1.worktree;
        let mut picker = Picker::open(1, List::Files, listing, Machine::Local, at_host());
        let _ = picker.asks();
        picker.heard(Heard::WorktreeFiles {
            on: Machine::Local,
            worktree: expected_wt,
            ask: 1,
            found: Err("worktree unreachable".to_owned()),
        });
        assert!(said(&picker).contains("Ctrl+r or Enter to retry"));

        picker.key(
            &KeyEvent::new(KeyCode::Char('b'), KeyModifiers::CONTROL),
            luned::keys::SingleKeyShortcuts::Enabled,
        );
        let mut no_shown = works();
        no_shown.shown = None;
        picker.listed(no_shown);
        picker.key(
            &KeyEvent::new(actions::QUICK_OPEN.0, actions::QUICK_OPEN.1),
            luned::keys::SingleKeyShortcuts::Enabled,
        );
        let _ = picker.asks();

        let rendered = said(&picker);
        assert!(rendered.contains("no active worktree"), "{rendered}");
        assert!(!rendered.contains("worktree unreachable"), "{rendered}");
        assert!(!rendered.contains("Ctrl+r or Enter to retry"), "{rendered}");
        assert!(!rendered.contains("Retry"), "{rendered}");
        assert_eq!(press(&mut picker, KeyCode::Enter), Picked::Nothing);
        control(&mut picker, 'r');
        assert_eq!(picker.asks(), Vec::<Ask>::new());

        let mut picker = Picker::open(1, List::Files, works(), Machine::Local, at_host());
        let _ = picker.asks();
        picker.heard(Heard::WorktreeFiles {
            on: Machine::Local,
            worktree: expected_wt,
            ask: 1,
            found: Ok(ListedWorktreeFiles {
                files: vec![WorktreeFileEntry {
                    path: relative("src/lib.rs"),
                    status: None,
                }],
                truncated: false,
            }),
        });
        assert!(said(&picker).contains("src/lib.rs"));

        picker.key(
            &KeyEvent::new(KeyCode::Char('b'), KeyModifiers::CONTROL),
            luned::keys::SingleKeyShortcuts::Enabled,
        );
        let mut no_shown = works();
        no_shown.shown = None;
        picker.listed(no_shown);
        picker.key(
            &KeyEvent::new(actions::QUICK_OPEN.0, actions::QUICK_OPEN.1),
            luned::keys::SingleKeyShortcuts::Enabled,
        );
        let _ = picker.asks();

        let rendered = said(&picker);
        assert!(rendered.contains("no active worktree"), "{rendered}");
        assert!(!rendered.contains("src/lib.rs"), "{rendered}");
        assert_eq!(press(&mut picker, KeyCode::Enter), Picked::Nothing);
    }

    #[test]
    fn picker_confirmation_stages_respect_single_key_shortcuts_modes() {
        use luned::keys::SingleKeyShortcuts::{Alt, Disabled};

        let mut picker = Picker::open(1, List::Worktrees, works(), Machine::Local, at_host());
        let config = checkout(CheckoutFile::Repository);
        let command = Arc::new(quick_command(
            QuickCommandSource::Checkout(config.clone()),
            QuickCommandMode::TAB,
            "cargo test",
        ));
        let execution = QuickCommandExecution::resolve(
            &command,
            QuickCommandMode::TAB,
            None,
            agents::Harness::ClaudeCode,
        )
        .unwrap();
        picker.mode = Mode::Commands {
            domain: None,
            stage: CommandStage::TrustQuickCommand {
                command,
                execution,
                config,
                previous_override: None,
            },
        };

        let render_in = |picker: &Picker, mode| {
            let area = Rect::new(0, 0, 80, 20);
            let mut buf = Buffer::empty(area);
            let _ = picker.draw(&mut buf, area, SystemTime::UNIX_EPOCH, mode);
            (0..area.height)
                .map(|y| {
                    (0..area.width)
                        .map(|x| buf[(x, y)].symbol())
                        .collect::<String>()
                })
                .collect::<Vec<_>>()
                .join("\n")
        };

        assert!(render_in(&picker, Alt).contains("<Alt y>"));
        assert!(render_in(&picker, Disabled).contains("<Ctrl y>"));
        assert_eq!(
            picker.key(&KeyEvent::from(KeyCode::Char('y')), Disabled),
            Picked::Nothing
        );
        assert_eq!(
            picker.key(&KeyEvent::from(KeyCode::Char('n')), Disabled),
            Picked::Nothing
        );
        assert_eq!(
            picker.key(&KeyEvent::from(KeyCode::Char('y')), Alt),
            Picked::Nothing
        );
        assert!(matches!(
            picker.key(
                &KeyEvent::new(KeyCode::Char('y'), KeyModifiers::CONTROL),
                Disabled,
            ),
            Picked::QuickCommand(_)
        ));
    }

    #[test]
    fn machines_browse_filters_shows_status_and_focuses_machine() {
        let reachable_dest: Destination = "dev@box".parse().unwrap();
        let reaching_dest: Destination = "ops@edge".parse().unwrap();
        let away_dest: Destination = "me@vps".parse().unwrap();
        let listing = Listing {
            this: "workstation".to_owned(),
            shelves: vec![
                Shelved {
                    on: Machine::Local,
                    reach: MachineReach::Reachable,
                    projects: vec![housed("lune", 1, Vec::new()), housed("web", 2, Vec::new())],
                },
                Shelved {
                    on: Machine::Remote(reachable_dest.clone()),
                    reach: MachineReach::Reachable,
                    projects: vec![housed("api", 3, Vec::new())],
                },
                Shelved {
                    on: Machine::Remote(reaching_dest.clone()),
                    reach: MachineReach::Reaching,
                    projects: Vec::new(),
                },
                Shelved {
                    on: Machine::Remote(away_dest.clone()),
                    reach: MachineReach::unreached(
                        UnreachedReason::Unreachable,
                        "ssh exited with 255",
                        None,
                    ),
                    projects: Vec::new(),
                },
            ],
            ..Listing::default()
        };
        let mut picker = Picker::open(
            1,
            List::Machines,
            listing,
            Machine::Remote(reachable_dest.clone()),
            at_host(),
        );
        let rendered = said(&picker);
        assert!(rendered.contains("workstation"), "{rendered}");
        assert!(rendered.contains("2 projects"), "{rendered}");
        assert!(rendered.contains("dev@box"), "{rendered}");
        assert!(rendered.contains("1 project"), "{rendered}");
        assert!(rendered.contains("ops@edge"), "{rendered}");
        assert!(rendered.contains("reaching…"), "{rendered}");
        assert!(rendered.contains("me@vps"), "{rendered}");
        assert!(rendered.contains("unreachable"), "{rendered}");
        assert!(rendered.contains("Add machine…"), "{rendered}");
        assert_eq!(
            press(&mut picker, KeyCode::Enter),
            Picked::FocusMachine(Machine::Remote(reachable_dest.clone())),
            "opening Machines preselects aim"
        );

        typed(&mut picker, "vps");
        assert_eq!(
            press(&mut picker, KeyCode::Enter),
            Picked::FocusMachine(Machine::Remote(away_dest))
        );
    }

    #[test]
    fn machines_browse_gates_delete_and_reconnect_and_supports_inline_add() {
        let reachable_dest: Destination = "dev@box".parse().unwrap();
        let away_dest: Destination = "me@vps".parse().unwrap();
        let listing = Listing {
            this: "workstation".to_owned(),
            shelves: vec![
                Shelved {
                    on: Machine::Local,
                    reach: MachineReach::Reachable,
                    projects: vec![housed("lune", 1, Vec::new())],
                },
                Shelved {
                    on: Machine::Remote(reachable_dest.clone()),
                    reach: MachineReach::Reachable,
                    projects: Vec::new(),
                },
                Shelved {
                    on: Machine::Remote(away_dest.clone()),
                    reach: MachineReach::unreached(
                        UnreachedReason::Unreachable,
                        "connection timed out",
                        None,
                    ),
                    projects: Vec::new(),
                },
            ],
            ..Listing::default()
        };
        let mut picker = Picker::open(1, List::Machines, listing, Machine::Local, at_host());
        let local_screen = said(&picker);
        assert!(!local_screen.contains("<Del> - Forget"), "{local_screen}");
        assert!(
            !local_screen.contains("<Ctrl r> - Reconnect"),
            "{local_screen}"
        );
        assert_eq!(press(&mut picker, KeyCode::Delete), Picked::Nothing);
        assert_eq!(control(&mut picker, 'r'), Picked::Nothing);

        press(&mut picker, KeyCode::Down);
        let reachable_screen = said(&picker);
        assert!(
            reachable_screen.contains("<Del> - Forget"),
            "{reachable_screen}"
        );
        assert!(
            !reachable_screen.contains("<Ctrl r> - Reconnect"),
            "{reachable_screen}"
        );
        assert_eq!(control(&mut picker, 'r'), Picked::Nothing);
        assert_eq!(
            press(&mut picker, KeyCode::Delete),
            Picked::Done {
                done: Done::Forget(reachable_dest),
                origin: Origin::Views,
            }
        );

        press(&mut picker, KeyCode::Down);
        let away_screen = said(&picker);
        assert!(
            away_screen.contains("<Ctrl r> - Reconnect"),
            "{away_screen}"
        );
        assert!(away_screen.contains("<Del> - Forget"), "{away_screen}");
        assert_eq!(
            control(&mut picker, 'r'),
            Picked::ReconnectMachine(Machine::Remote(away_dest.clone()))
        );
        assert_eq!(
            press(&mut picker, KeyCode::Delete),
            Picked::Done {
                done: Done::Forget(away_dest),
                origin: Origin::Views,
            }
        );

        press(&mut picker, KeyCode::Down);
        let add_screen = said(&picker);
        assert!(add_screen.contains("<ENTER> - Add"), "{add_screen}");
        assert_eq!(press(&mut picker, KeyCode::Enter), Picked::Nothing);
        typed(&mut picker, "alice@build");
        assert_eq!(
            press(&mut picker, KeyCode::Enter),
            Picked::Done {
                done: Done::Ssh("alice@build".parse().unwrap()),
                origin: Origin::Views,
            }
        );
    }

    #[test]
    fn command_palette_machine_switch_opens_machines_browse_mode() {
        let mut picker = palette(Origin::Views);
        typed(&mut picker, "machine");
        assert_eq!(press(&mut picker, KeyCode::Enter), Picked::Nothing);
        assert_eq!(keyed_action(&picker).0, "Switch…");
        assert_eq!(press(&mut picker, KeyCode::Enter), Picked::Nothing);
        assert_eq!(picker.mode.list(), List::Machines);
        assert!(said(&picker).contains("─ Machines"), "{}", said(&picker));
    }

    #[test]
    fn machines_browse_marks_local_unreachable_when_daemon_disconnects_with_shelves() {
        let listing = Listing {
            this: "workstation".to_owned(),
            away: Some("connection refused".to_owned()),
            shelves: vec![Shelved {
                on: Machine::Local,
                reach: MachineReach::Reachable,
                projects: vec![housed("lune", 1, Vec::new())],
            }],
            ..Listing::default()
        };
        let mut picker = Picker::open(1, List::Machines, listing, Machine::Local, at_host());
        let screen = said(&picker);
        assert!(screen.contains("unreachable"), "{screen}");
        assert!(!screen.contains("Local machine · reachable"), "{screen}");
        assert!(screen.contains("<Ctrl r> - Reconnect"), "{screen}");
        assert_eq!(
            control(&mut picker, 'r'),
            Picked::ReconnectMachine(Machine::Local)
        );
    }

    #[test]
    fn machines_browse_gates_reconnect_on_reaching_and_here_and_styles_non_255_errors() {
        let reaching_dest: Destination = "ops@edge".parse().unwrap();
        let here_dest: Destination = "localhost".parse().unwrap();
        let missing_lune_dest: Destination = "dev@old".parse().unwrap();
        let listing = Listing {
            this: "workstation".to_owned(),
            shelves: vec![
                Shelved {
                    on: Machine::Remote(reaching_dest),
                    reach: MachineReach::Reaching,
                    projects: Vec::new(),
                },
                Shelved {
                    on: Machine::Remote(here_dest),
                    reach: MachineReach::Here,
                    projects: Vec::new(),
                },
                Shelved {
                    on: Machine::Remote(missing_lune_dest.clone()),
                    reach: MachineReach::unreached(
                        UnreachedReason::NoLuneThere,
                        "lune not found",
                        None,
                    ),
                    projects: Vec::new(),
                },
            ],
            ..Listing::default()
        };
        let mut picker = Picker::open(1, List::Machines, listing, Machine::Local, at_host());

        let reaching_screen = said(&picker);
        assert!(
            !reaching_screen.contains("<Ctrl r> - Reconnect"),
            "{reaching_screen}"
        );
        assert_eq!(control(&mut picker, 'r'), Picked::Nothing);

        press(&mut picker, KeyCode::Down);
        let here_screen = said(&picker);
        assert!(here_screen.contains("this machine"), "{here_screen}");
        assert!(
            !here_screen.contains("<Ctrl r> - Reconnect"),
            "{here_screen}"
        );
        assert_eq!(control(&mut picker, 'r'), Picked::Nothing);

        press(&mut picker, KeyCode::Down);
        let missing_screen = said(&picker);
        assert!(missing_screen.contains("no lune there"), "{missing_screen}");
        assert!(
            missing_screen.contains("<Ctrl r> - Reconnect"),
            "{missing_screen}"
        );
        assert_eq!(
            control(&mut picker, 'r'),
            Picked::ReconnectMachine(Machine::Remote(missing_lune_dest))
        );
        assert_eq!(
            MachineReach::unreached(UnreachedReason::NoLuneThere, "", None).badge(),
            ("no lune there", Style::new().fg(ERROR))
        );
        assert_eq!(
            MachineReach::Here.badge(),
            ("this machine", Style::new().fg(moonlight::MUTE))
        );
        assert_eq!(
            MachineReach::Reaching.badge(),
            ("reaching…", Style::new().fg(moonlight::YELLOW))
        );
        assert_eq!(
            MachineReach::Reconnecting.badge(),
            ("reconnecting…", Style::new().fg(moonlight::YELLOW))
        );
    }

    #[test]
    fn machine_row_line_fits_narrow_widths_and_truncates_with_ellipsis() {
        let dest: Destination = "alice@very-long-build-machine.example.com".parse().unwrap();
        let row = Row::named(
            MachineKey::Machine {
                on: Machine::Remote(dest),
                reach: MachineReach::unreached(UnreachedReason::LuneFailed, "", None),
                projects: 12,
            },
            label::Named::whole("alice@very-long-build-machine.example.com".to_owned()),
            vec![0, 1, 2],
        );
        for width in [0, 1, 4, 8, 16, 28, 40, 80] {
            let line = Picker::machine_row_line(&row, width);
            assert!(
                line.width() <= width,
                "width {width} overflowed with {}",
                line.width()
            );
            if width >= 4 {
                let text: String = line.spans.iter().map(|s| s.content.as_ref()).collect();
                assert!(text.starts_with("ali"), "width {width}: {text:?}");
            }
        }
        let medium = Picker::machine_row_line(&row, 40);
        let medium_text: String = medium.spans.iter().map(|s| s.content.as_ref()).collect();
        assert!(medium_text.contains('…'), "{medium_text:?}");
        assert!(medium_text.contains("lune there failed"), "{medium_text:?}");
        assert_eq!(
            medium.spans[0].style,
            Style::new().fg(ACCENT).add_modifier(Modifier::BOLD)
        );
    }

    #[test]
    fn devices_picker_lists_filters_revokes_and_retries_errors() {
        let mut picker = Picker::open(
            1,
            List::Devices,
            Listing::default(),
            Machine::Local,
            at_host(),
        );
        let first_ask = picker
            .asks()
            .into_iter()
            .find_map(|ask| match ask {
                Ask::Devices { ask } => Some(ask),
                _ => None,
            })
            .expect("expected Ask::Devices on open");
        assert!(said(&picker).contains("loading paired devices"));

        picker.heard(Heard::Devices {
            ask: first_ask,
            found: Err("luned unreachable".to_owned()),
        });
        let failed = said(&picker);
        assert!(failed.contains("luned unreachable"), "{failed}");
        assert_eq!(press(&mut picker, KeyCode::Enter), Picked::Nothing);
        let second_ask = match picker.asks().as_slice() {
            [Ask::Devices { ask }] => *ask,
            other => panic!("expected retry Ask::Devices on Enter, got {other:?}"),
        };

        picker.heard(Heard::Devices {
            ask: second_ask,
            found: Err("still unreachable".to_owned()),
        });
        assert_eq!(control(&mut picker, 'r'), Picked::Nothing);
        let third_ask = match picker.asks().as_slice() {
            [Ask::Devices { ask }] => *ask,
            other => panic!("expected retry Ask::Devices on Ctrl+r, got {other:?}"),
        };

        let dev1 = DeviceId::parse("dev1").unwrap();
        let dev2 = DeviceId::parse("dev2").unwrap();
        picker.heard(Heard::Devices {
            ask: third_ask,
            found: Ok(vec![
                ListedDevice {
                    id: dev1.clone(),
                    label: "Lorenzo's iPhone".to_owned(),
                },
                ListedDevice {
                    id: dev2.clone(),
                    label: "Work iPad".to_owned(),
                },
            ]),
        });
        let listed = said(&picker);
        assert!(listed.contains("Lorenzo's iPhone"), "{listed}");
        assert!(listed.contains("Work iPad"), "{listed}");
        assert!(listed.contains("dev1"), "{listed}");

        assert_eq!(press(&mut picker, KeyCode::Tab), Picked::Nothing);
        assert_eq!(press(&mut picker, KeyCode::BackTab), Picked::Nothing);
        assert!(
            picker.asks().is_empty(),
            "Tab/BackTab in Devices picker must not clear the list or re-query luned"
        );
        assert!(said(&picker).contains("Lorenzo's iPhone"));

        for ch in "ipad".chars() {
            let _ = press(&mut picker, KeyCode::Char(ch));
        }
        let filtered = said(&picker);
        assert!(filtered.contains("Work iPad"), "{filtered}");
        assert!(!filtered.contains("Lorenzo's iPhone"), "{filtered}");

        assert_eq!(
            press(&mut picker, KeyCode::Enter),
            Picked::RevokeDevice {
                id: dev2.clone(),
                label: "Work iPad".to_owned(),
            }
        );
        assert_eq!(
            press(&mut picker, KeyCode::Enter),
            Picked::Nothing,
            "duplicate Enter while revoke is in flight must be ignored"
        );

        picker.heard_device_revoked(&dev2, DeviceRevokeState::Failed);
        assert_eq!(
            press(&mut picker, KeyCode::Enter),
            Picked::RevokeDevice {
                id: dev2.clone(),
                label: "Work iPad".to_owned(),
            },
            "failed revoke clears in-flight guard so user can retry"
        );

        picker.heard_device_revoked(&dev2, DeviceRevokeState::Removed);
        let after_revoke = said(&picker);
        assert!(!after_revoke.contains("Work iPad"), "{after_revoke}");
    }

    #[test]
    fn machines_browse_omits_zero_projects_and_shows_diagnostics_for_offline_and_connecting() {
        let reaching_dest: Destination = "ops@edge".parse().unwrap();
        let reconnecting_dest: Destination = "ci@runner".parse().unwrap();
        let away_dest: Destination = "me@vps".parse().unwrap();
        let listing = Listing {
            this: "workstation".to_owned(),
            shelves: vec![
                Shelved {
                    on: Machine::Remote(reaching_dest),
                    reach: MachineReach::Reaching,
                    projects: Vec::new(),
                },
                Shelved {
                    on: Machine::Remote(reconnecting_dest.clone()),
                    reach: MachineReach::Reconnecting,
                    projects: Vec::new(),
                },
                Shelved {
                    on: Machine::Remote(away_dest.clone()),
                    reach: MachineReach::unreached(
                        UnreachedReason::LoginPrints,
                        "login shell wrote banner",
                        Some("Welcome to Ubuntu"),
                    ),
                    projects: Vec::new(),
                },
            ],
            ..Listing::default()
        };
        let mut picker = Picker::open(1, List::Machines, listing, Machine::Local, at_host());

        let reaching_screen = said(&picker);
        assert!(!reaching_screen.contains("0 projects"), "{reaching_screen}");
        assert!(
            !reaching_screen.contains("No open projects"),
            "{reaching_screen}"
        );
        assert!(
            reaching_screen.contains("Projects are unavailable")
                && reaching_screen.contains("while connecting"),
            "{reaching_screen}"
        );

        press(&mut picker, KeyCode::Down);
        let reconnecting_screen = said(&picker);
        assert!(
            reconnecting_screen.contains("reconnecting…"),
            "{reconnecting_screen}"
        );
        assert!(
            !reconnecting_screen.contains("0 projects"),
            "{reconnecting_screen}"
        );
        assert!(
            !reconnecting_screen.contains("No open projects"),
            "{reconnecting_screen}"
        );
        assert_eq!(
            control(&mut picker, 'r'),
            Picked::ReconnectMachine(Machine::Remote(reconnecting_dest))
        );

        press(&mut picker, KeyCode::Down);
        let away_screen = said(&picker);
        assert!(!away_screen.contains("0 projects"), "{away_screen}");
        assert!(!away_screen.contains("No open projects"), "{away_screen}");
        assert!(
            away_screen.contains("Projects are unavailable")
                && away_screen.contains("while this host is offline"),
            "{away_screen}"
        );
        assert!(
            away_screen.contains("login shell wrote banner"),
            "{away_screen}"
        );
        assert!(away_screen.contains("Welcome to Ubuntu"), "{away_screen}");
        assert!(
            away_screen.contains("Silence shell startup output"),
            "{away_screen}"
        );
        assert_eq!(
            control(&mut picker, 'r'),
            Picked::ReconnectMachine(Machine::Remote(away_dest))
        );
    }

    #[test]
    fn unreached_reason_maps_every_variant_to_word_and_recovery_hint() {
        let reasons = [
            UnreachedReason::LocalDaemon,
            UnreachedReason::Unreachable,
            UnreachedReason::NoLuneThere,
            UnreachedReason::LuneFailed,
            UnreachedReason::SshEnded,
            UnreachedReason::SshUnstarted,
            UnreachedReason::LoginPrints,
            UnreachedReason::Silent,
            UnreachedReason::Lost,
            UnreachedReason::Unwatched,
            UnreachedReason::Incompatible,
            UnreachedReason::Other,
        ];
        for reason in reasons {
            assert!(!reason.word().is_empty(), "{reason:?}");
            assert!(!reason.recovery_hint().is_empty(), "{reason:?}");
        }
        assert!(
            UnreachedReason::LocalDaemon
                .recovery_hint()
                .contains("luned")
        );
        assert!(!UnreachedReason::LocalDaemon.recovery_hint().contains("SSH"));
    }

    #[test]
    fn unreached_detail_sanitizes_control_chars_bounds_length_and_normalizes_blank_fields() {
        let blank =
            UnreachedDetail::new(UnreachedReason::Unreachable, "  \n\t\x1b ", Some("\r\n  "));
        assert_eq!(blank.why(), None);
        assert_eq!(blank.ssh_said(), None);

        let noisy = UnreachedDetail::new(
            UnreachedReason::LoginPrints,
            "  ssh\x1b[31mfailed\nline2\t ",
            Some("Welcome\r\n\x07banner"),
        );
        assert_eq!(noisy.why(), Some("ssh [31mfailed line2"));
        assert_eq!(noisy.ssh_said(), Some("Welcome banner"));
        assert!(!noisy.why().unwrap().chars().any(char::is_control));
        assert!(!noisy.ssh_said().unwrap().chars().any(char::is_control));

        let oversized = "x".repeat(UNREACHED_DETAIL_CHARS_MAX + 50);
        let bounded = UnreachedDetail::new(UnreachedReason::Other, &oversized, None);
        let why = bounded.why().unwrap();
        assert_eq!(why.chars().count(), UNREACHED_DETAIL_CHARS_MAX);
        assert!(why.ends_with('…'));

        let local_offline = Listing {
            this: "workstation".to_owned(),
            away: Some("local socket gone".to_owned()),
            ..Listing::default()
        };
        let picker = Picker::open(1, List::Machines, local_offline, Machine::Local, at_host());
        let screen = said(&picker);
        assert!(screen.contains("local socket gone"), "{screen}");
        assert!(screen.contains("local luned daemon"), "{screen}");
        assert!(!screen.contains("SSH config"), "{screen}");
    }

    fn footer_at(picker: &Picker, width: u16, height: u16) -> String {
        let over = Rect::new(0, 0, width, height);
        let mut buffer = Buffer::empty(over);
        picker.draw(
            &mut buffer,
            over,
            now(),
            luned::keys::SingleKeyShortcuts::Enabled,
        );
        let area = match &picker.mode {
            Mode::Commands { .. } => Picker::compact(over),
            Mode::Browse { .. } => Picker::area(over),
        };
        let inside = Rect::new(area.x + 1, area.y + 1, area.width - 2, area.height - 2);
        let help = Layout::of(inside).help.expect("help row should render");
        text(&buffer, help).into_iter().next().unwrap_or_default()
    }

    #[test]
    fn picker_area_and_compact_width_floors_and_centering() {
        let area_80 = Picker::area(Rect::new(0, 0, 80, 30));
        assert_eq!(area_80.width, 64);
        assert_eq!(area_80.x, 8);

        let area_120 = Picker::area(Rect::new(0, 0, 120, 30));
        assert_eq!(area_120.width, 72);
        assert_eq!(area_120.x, 24);

        let area_200 = Picker::area(Rect::new(0, 0, 200, 50));
        assert_eq!(area_200.width, 120);
        assert_eq!(area_200.x, 40);

        let area_narrow = Picker::area(Rect::new(0, 0, 50, 30));
        assert_eq!(area_narrow.width, 50);
        assert_eq!(area_narrow.x, 0);

        let compact_80 = Picker::compact(Rect::new(0, 0, 80, 30));
        assert_eq!(compact_80.width, 64);
        assert_eq!(compact_80.x, 8);

        let compact_120 = Picker::compact(Rect::new(0, 0, 120, 30));
        assert_eq!(compact_120.width, 72);
        assert_eq!(compact_120.x, 24);

        let compact_200 = Picker::compact(Rect::new(0, 0, 200, 50));
        assert_eq!(compact_200.width, 108);
        assert_eq!(compact_200.x, 46);

        let compact_narrow = Picker::compact(Rect::new(0, 0, 50, 30));
        assert_eq!(compact_narrow.width, 50);
        assert_eq!(compact_narrow.x, 0);
    }

    #[test]
    fn picker_footer_guards_delete_and_uses_concise_labels() {
        let empty_project_listing = Listing {
            shelves: vec![shelved(
                Machine::Local,
                vec![housed("notes", 1, Vec::new())],
            )],
            ..Listing::default()
        };
        let worktrees_on_project = opened(empty_project_listing);
        let project_keys = worktrees_on_project.keys(luned::keys::SingleKeyShortcuts::Enabled);
        assert!(
            !project_keys.iter().any(|(hint, _)| *hint == Hint::Delete),
            "non-closable project row must not advertise Delete: {project_keys:?}"
        );

        let worktree_listing = works();
        let worktrees_on_wt = opened(worktree_listing);
        let wt_keys = worktrees_on_wt.keys(luned::keys::SingleKeyShortcuts::Enabled);
        assert!(
            wt_keys.contains(&(Hint::Delete, "End")),
            "closable worktree row must show distinct Delete label: {wt_keys:?}"
        );

        let empty_agents = Picker::open(
            1,
            List::Agents,
            Listing::default(),
            Machine::Local,
            at_host(),
        );
        let empty_agent_keys = empty_agents.keys(luned::keys::SingleKeyShortcuts::Enabled);
        assert!(
            !empty_agent_keys
                .iter()
                .any(|(hint, _)| *hint == Hint::Delete),
            "empty agents list must not advertise Delete: {empty_agent_keys:?}"
        );

        let agent_listing = Listing {
            local: agents(vec![seated("c", 30, 4, "fold", Mark::Idle)]),
            ..Listing::default()
        };
        let active_agents = Picker::open(1, List::Agents, agent_listing, Machine::Local, at_host());
        let active_agent_keys = active_agents.keys(luned::keys::SingleKeyShortcuts::Enabled);
        assert!(
            active_agent_keys.contains(&(Hint::Delete, "End")),
            "active agent row must show distinct Delete label: {active_agent_keys:?}"
        );

        let projects_picker = Picker::open(1, List::Projects, works(), Machine::Local, at_host());
        let project_tab_keys = projects_picker.keys(luned::keys::SingleKeyShortcuts::Enabled);
        assert!(
            project_tab_keys.contains(&(Hint::Ctrl('f'), "Filter")),
            "projects tab must use concise Filter label: {project_tab_keys:?}"
        );
    }

    #[test]
    fn picker_footers_never_collapse_or_clip_esc_across_widths() {
        let project_only = Listing {
            shelves: vec![shelved(
                Machine::Local,
                vec![housed("notes", 1, Vec::new())],
            )],
            ..Listing::default()
        };
        let worktrees_project = opened(project_only);
        for width in [80u16, 120, 200] {
            let line = footer_at(&worktrees_project, width, 30);
            assert!(
                !line.contains(">/<"),
                "bare keycaps at {width} cols: {line:?}"
            );
            assert!(
                line.contains("<ESC>") && line.contains("Close"),
                "missing <ESC> Close at {width} cols: {line:?}"
            );
            assert!(
                !line.contains("<Del>"),
                "non-closable project must omit <Del> at {width} cols: {line:?}"
            );
        }
        let wt_80 = footer_at(&worktrees_project, 80, 30);
        assert_eq!(
            wt_80,
            "<↓↑> Move <ENTER> Go <TAB> Agents <Ctrl r> Rename <ESC> Close"
        );

        let agent_listing = Listing {
            local: agents(vec![seated("c", 30, 4, "fold", Mark::Idle)]),
            ..Listing::default()
        };
        let agents_picker = Picker::open(1, List::Agents, agent_listing, Machine::Local, at_host());
        for width in [80u16, 120, 200] {
            let line = footer_at(&agents_picker, width, 30);
            assert!(
                !line.contains(">/<"),
                "bare keycaps on Agents at {width} cols: {line:?}"
            );
            assert!(
                line.contains("<Del>") && line.contains("<ESC>"),
                "missing Del/ESC on Agents at {width} cols: {line:?}"
            );
        }
        let agents_120 = footer_at(&agents_picker, 120, 30);
        assert_eq!(
            agents_120,
            "<↓↑> Move  <ENTER> Go  <TAB> Projects  <Del> End  <ESC> Close"
        );

        let projects_picker = Picker::open(1, List::Projects, works(), Machine::Local, at_host());
        for width in [80u16, 120, 200] {
            let line = footer_at(&projects_picker, width, 30);
            assert!(
                !line.contains(">/<"),
                "bare keycaps on Projects at {width} cols: {line:?}"
            );
            assert!(
                line.contains("<Ctrl r>") && line.contains("Rename"),
                "missing Rename on Projects at {width} cols: {line:?}"
            );
            assert!(
                line.contains("<ESC>") && line.contains("Close"),
                "missing ESC on Projects at {width} cols: {line:?}"
            );
        }

        let local = checkout(CheckoutFile::Local);
        let command = QuickCommand {
            id: QuickCommandId::parse("quick-run-tests").unwrap(),
            label: Name::parse("Run Tests").unwrap(),
            source: QuickCommandSource::Checkout(local.clone()),
            mode: QuickCommandMode::TAB,
            scope_tag: None,
            kind: QuickCommandKind::Shell(luned::quick_commands::ShellCommand::Script(
                luned::quick_commands::ShellScript::parse("cargo test").unwrap(),
            )),
        };
        let mut quick_picker = Picker::open(
            1,
            List::Actions,
            works(),
            Machine::Local,
            at_fix(Origin::Views),
        );
        let (_, ask) = quick_commands_asked(&mut quick_picker);
        quick_picker.heard(Heard::QuickCommands {
            ask,
            found: Ok(listing_of(vec![command], vec![local])),
        });
        typed(&mut quick_picker, "quick-run-tests");
        for width in [80u16, 120, 200] {
            let line = footer_at(&quick_picker, width, 30);
            assert!(
                !line.contains(">/<"),
                "bare keycaps on quick command at {width} cols: {line:?}"
            );
            assert!(
                line.contains("<ENTER>")
                    && line.contains("Run")
                    && line.contains("<ESC>")
                    && line.contains("Close"),
                "missing primary/ESC labels on quick command at {width} cols: {line:?}"
            );
        }
        let quick_200 = footer_at(&quick_picker, 200, 50);
        assert_eq!(
            quick_200,
            "<ENTER> Run <Ctrl t> Tab <Ctrl r> Split R <Ctrl d> Split D <Ctrl e> Insert <Ctrl y> Copy <ESC> Close"
        );
    }

    #[test]
    fn picker_footer_guards_enter_on_empty_and_loading_states() {
        let shortcuts = luned::keys::SingleKeyShortcuts::Enabled;

        let mut actions_picker = Picker::open(1, List::Actions, works(), Machine::Local, at_host());
        typed(&mut actions_picker, "zzz-no-command-match");
        assert!(
            !actions_picker
                .keys(shortcuts)
                .iter()
                .any(|(hint, _)| *hint == Hint::Enter),
            "empty Actions must omit Enter: {:?}",
            actions_picker.keys(shortcuts)
        );
        assert_eq!(press(&mut actions_picker, KeyCode::Enter), Picked::Nothing);

        let mut empty_worktrees = opened(Listing::default());
        assert!(
            !empty_worktrees
                .keys(shortcuts)
                .iter()
                .any(|(hint, _)| *hint == Hint::Enter),
            "empty Worktrees must omit Enter: {:?}",
            empty_worktrees.keys(shortcuts)
        );
        assert_eq!(press(&mut empty_worktrees, KeyCode::Enter), Picked::Nothing);

        let mut empty_agents = Picker::open(
            1,
            List::Agents,
            Listing::default(),
            Machine::Local,
            at_host(),
        );
        assert!(
            !empty_agents
                .keys(shortcuts)
                .iter()
                .any(|(hint, _)| *hint == Hint::Enter),
            "empty Agents must omit Enter: {:?}",
            empty_agents.keys(shortcuts)
        );
        assert_eq!(press(&mut empty_agents, KeyCode::Enter), Picked::Nothing);

        let mut empty_projects = Picker::open(
            1,
            List::Projects,
            Listing::default(),
            Machine::Local,
            at_host(),
        );
        assert!(
            !empty_projects
                .keys(shortcuts)
                .iter()
                .any(|(hint, _)| *hint == Hint::Enter),
            "empty Projects must omit Enter: {:?}",
            empty_projects.keys(shortcuts)
        );
        assert_eq!(press(&mut empty_projects, KeyCode::Enter), Picked::Nothing);

        let mut history_picker = Picker::open(1, List::History, works(), Machine::Local, at_host());
        let (first_ask, _) = sessions_asked(&mut history_picker).unwrap();
        assert!(
            !history_picker
                .keys(shortcuts)
                .iter()
                .any(|(hint, _)| *hint == Hint::Enter),
            "loading History must omit Enter: {:?}",
            history_picker.keys(shortcuts)
        );
        assert_eq!(press(&mut history_picker, KeyCode::Enter), Picked::Nothing);

        history_picker.heard(Heard::Sessions {
            ask: first_ask,
            found: Ok(page(Vec::new())),
        });
        assert!(
            !history_picker
                .keys(shortcuts)
                .iter()
                .any(|(hint, _)| *hint == Hint::Enter),
            "empty History must omit Enter: {:?}",
            history_picker.keys(shortcuts)
        );

        let mut debouncing_history =
            history_of(works(), vec![summary(PAST, Some("/home/you/fix"))]);
        typed(&mut debouncing_history, "fix");
        assert!(
            matches!(
                debouncing_history.history_lookup,
                HistoryLookup::Debouncing { .. }
            ),
            "typing into History should enter Debouncing"
        );
        assert!(
            debouncing_history
                .keys(shortcuts)
                .contains(&(Hint::Enter, "Resume")),
            "debouncing History with selection must keep Enter: {:?}",
            debouncing_history.keys(shortcuts)
        );

        let mut files_idle = Picker::open(
            1,
            List::Files,
            Listing::default(),
            Machine::Local,
            at_host(),
        );
        assert!(
            !files_idle
                .keys(shortcuts)
                .iter()
                .any(|(hint, _)| *hint == Hint::Enter),
            "idle Files must omit Enter: {:?}",
            files_idle.keys(shortcuts)
        );
        assert_eq!(press(&mut files_idle, KeyCode::Enter), Picked::Nothing);

        let listing = works();
        let expected_wt = listing.shown.as_ref().unwrap().1.worktree;
        let mut files_picker = Picker::open(1, List::Files, listing, Machine::Local, at_host());
        let _ = files_picker.asks();
        assert!(
            !files_picker
                .keys(shortcuts)
                .iter()
                .any(|(hint, _)| *hint == Hint::Enter),
            "loading Files must omit Enter: {:?}",
            files_picker.keys(shortcuts)
        );
        for width in [80u16, 120, 200] {
            let line = footer_at(&files_picker, width, 30);
            assert!(
                !line.contains("<ENTER>"),
                "loading Files footer must omit <ENTER> at {width} cols: {line:?}"
            );
        }

        files_picker.heard(Heard::WorktreeFiles {
            on: Machine::Local,
            worktree: expected_wt,
            ask: 1,
            found: Ok(luned::files::ListedWorktreeFiles {
                files: Vec::new(),
                truncated: false,
            }),
        });
        assert!(
            !files_picker
                .keys(shortcuts)
                .iter()
                .any(|(hint, _)| *hint == Hint::Enter),
            "empty listed Files must omit Enter: {:?}",
            files_picker.keys(shortcuts)
        );
    }

    #[test]
    fn picker_footer_has_no_duplicate_labels_across_widths() {
        let shortcuts = luned::keys::SingleKeyShortcuts::Enabled;
        let assert_unique = |name: &str, picker: &Picker| {
            let keys = picker.keys(shortcuts);
            let mut seen = std::collections::HashSet::new();
            for (_, label) in &keys {
                assert!(
                    seen.insert(*label),
                    "{name} has duplicate footer label {label:?} in {keys:?}"
                );
            }
            for width in [80u16, 120, 200] {
                let line = footer_at(picker, width, 30);
                assert!(
                    !line.contains(">/<"),
                    "{name} collapsed to bare keycaps at {width} cols: {line:?}"
                );
                assert!(
                    line.contains("<ESC>") && line.contains("Close"),
                    "{name} clipped <ESC> Close at {width} cols: {line:?}"
                );
            }
        };

        let worktrees = opened(works());
        assert_unique("Worktrees", &worktrees);

        let agent_listing = Listing {
            local: agents(vec![seated("c", 30, 4, "fold", Mark::Idle)]),
            ..Listing::default()
        };
        let agents_picker = Picker::open(1, List::Agents, agent_listing, Machine::Local, at_host());
        assert_unique("Agents", &agents_picker);

        let mut failed_history = Picker::open(1, List::History, works(), Machine::Local, at_host());
        let (ask, _) = sessions_asked(&mut failed_history).unwrap();
        failed_history.heard(Heard::Sessions {
            ask,
            found: Err("daemon busy".to_owned()),
        });
        assert_unique("History failed", &failed_history);
        assert_eq!(
            failed_history
                .keys(shortcuts)
                .iter()
                .filter(|(_, label)| *label == "Retry")
                .count(),
            1
        );

        let listing = works();
        let expected_wt = listing.shown.as_ref().unwrap().1.worktree;
        let mut failed_files = Picker::open(1, List::Files, listing, Machine::Local, at_host());
        let _ = failed_files.asks();
        failed_files.heard(Heard::WorktreeFiles {
            on: Machine::Local,
            worktree: expected_wt,
            ask: 1,
            found: Err("unreachable".to_owned()),
        });
        assert_unique("Files failed", &failed_files);
        assert_eq!(
            failed_files
                .keys(shortcuts)
                .iter()
                .filter(|(_, label)| *label == "Retry")
                .count(),
            1
        );

        let mut failed_devices = Picker::open(
            1,
            List::Devices,
            Listing::default(),
            Machine::Local,
            at_host(),
        );
        let device_ask = failed_devices
            .asks()
            .into_iter()
            .find_map(|ask| match ask {
                Ask::Devices { ask } => Some(ask),
                _ => None,
            })
            .unwrap();
        failed_devices.heard(Heard::Devices {
            ask: device_ask,
            found: Err("unreachable".to_owned()),
        });
        assert_unique("Devices failed", &failed_devices);
        assert_eq!(
            failed_devices
                .keys(shortcuts)
                .iter()
                .filter(|(_, label)| *label == "Retry")
                .count(),
            1
        );
    }
}

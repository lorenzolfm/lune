use crossterm::event::{KeyCode, KeyEvent, KeyEventKind, KeyModifiers};
use lune_domain::flows::FlowControl;
use luned::skills::NameRef;
use luned::{Direction, Growth};

use crate::aloud;
use crate::dictation;

pub type Chord = (KeyCode, KeyModifiers);

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum PressKind {
    Press,
    Repeat,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct PressedKey {
    event: KeyEvent,
    kind: PressKind,
}

impl PressedKey {
    #[must_use]
    pub fn press(code: KeyCode, modifiers: KeyModifiers) -> PressedKey {
        PressedKey {
            event: KeyEvent::new(code, modifiers),
            kind: PressKind::Press,
        }
    }

    #[must_use]
    pub fn parse(event: KeyEvent) -> Option<PressedKey> {
        let kind = match event.kind {
            KeyEventKind::Press => PressKind::Press,
            KeyEventKind::Repeat => PressKind::Repeat,
            KeyEventKind::Release => return None,
        };
        Some(PressedKey { event, kind })
    }

    #[must_use]
    pub const fn chord(&self) -> Chord {
        (self.event.code, self.event.modifiers)
    }

    #[must_use]
    pub const fn code(&self) -> KeyCode {
        self.event.code
    }

    #[must_use]
    pub const fn modifiers(&self) -> KeyModifiers {
        self.event.modifiers
    }

    #[must_use]
    pub const fn kind(&self) -> PressKind {
        self.kind
    }

    #[must_use]
    pub const fn is_press(&self) -> bool {
        matches!(self.kind, PressKind::Press)
    }

    #[must_use]
    pub const fn event(&self) -> &KeyEvent {
        &self.event
    }
}

pub const NORMAL: Chord = (KeyCode::Esc, KeyModifiers::NONE);

pub const LOCK: Chord = (KeyCode::Char('l'), KeyModifiers::ALT);

pub const LEADER: Chord = (KeyCode::Char(' '), KeyModifiers::NONE);

pub const WINDOW: Chord = (KeyCode::Char('w'), KeyModifiers::CONTROL);

pub const PALETTE: Chord = (KeyCode::Char('k'), KeyModifiers::SUPER);

pub const WORKTREES: Chord = (KeyCode::Char('j'), KeyModifiers::SUPER);

pub const LEFT: Chord = (KeyCode::Char('h'), KeyModifiers::CONTROL);

pub const DOWN: Chord = (KeyCode::Char('j'), KeyModifiers::CONTROL);

pub const UP: Chord = (KeyCode::Char('k'), KeyModifiers::CONTROL);

pub const RIGHT: Chord = (KeyCode::Char('l'), KeyModifiers::CONTROL);

pub const GROW: Chord = (KeyCode::Char('='), KeyModifiers::ALT);

pub const SHRINK: Chord = (KeyCode::Char('-'), KeyModifiers::ALT);

pub const PROJECTS: Chord = (KeyCode::Char('o'), KeyModifiers::SUPER);

pub const QUICK_OPEN: Chord = (KeyCode::Char('p'), KeyModifiers::SUPER);

pub const REVIVE: Chord = (KeyCode::Char('T'), KeyModifiers::SUPER);

#[must_use]
pub fn revives((code, modifiers): Chord) -> bool {
    let super_shift = KeyModifiers::SUPER | KeyModifiers::SHIFT;
    match (code, modifiers) {
        (KeyCode::Char('t' | 'T'), held) if held == super_shift => true,
        (KeyCode::Char('T'), KeyModifiers::SUPER) => true,
        _ => false,
    }
}

pub const REVIEW: NameRef<'static> = NameRef::from_static("thermo-nuclear-review");

pub const QUIT: char = 'q';
pub const DISMISS: char = 'x';
pub const DIFF_PANEL: char = 'D';

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum Domain {
    Terminal,
    Worktree,
    Project,
    Ship,
    Review,
    Ask,
    Talk,
    Issue,
    Agent,
    Brief,
    Machine,
    Forward,
    Update,
    Git,
    Voice,
    Layout,
    Log,
    Quit,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum DomainKind {
    Group,
    Leaf {
        action: Action,
        summary: &'static str,
    },
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct DirectLeaf {
    pub action: Action,
    pub summary: &'static str,
}

impl Domain {
    pub const ALL: [Domain; 18] = [
        Domain::Terminal,
        Domain::Worktree,
        Domain::Project,
        Domain::Ship,
        Domain::Review,
        Domain::Ask,
        Domain::Talk,
        Domain::Issue,
        Domain::Agent,
        Domain::Brief,
        Domain::Machine,
        Domain::Forward,
        Domain::Update,
        Domain::Git,
        Domain::Voice,
        Domain::Layout,
        Domain::Log,
        Domain::Quit,
    ];

    #[must_use]
    pub const fn key(self) -> char {
        match self {
            Domain::Talk => 'k',
            Domain::Terminal => 't',
            Domain::Worktree => 'w',
            Domain::Project => 'p',
            Domain::Ship => 's',
            Domain::Review => 'r',
            Domain::Ask => 'a',
            Domain::Issue => 'i',
            Domain::Agent => 'c',
            Domain::Brief => 'b',
            Domain::Machine => 'm',
            Domain::Forward => 'f',
            Domain::Update => 'u',
            Domain::Git => 'g',
            Domain::Voice => 'v',
            Domain::Layout => 'l',
            Domain::Log => 'n',
            Domain::Quit => QUIT,
        }
    }

    #[must_use]
    pub const fn name(self) -> &'static str {
        match self {
            Domain::Talk => "Talk",
            Domain::Terminal => "Terminal",
            Domain::Worktree => "Worktree",
            Domain::Project => "Project",
            Domain::Ship => "Ship",
            Domain::Review => "Review",
            Domain::Ask => "Ask",
            Domain::Issue => "Issue",
            Domain::Agent => "Agent",
            Domain::Brief => "Brief",
            Domain::Machine => "Machine",
            Domain::Forward => "Forward",
            Domain::Update => "Update",
            Domain::Git => "Git",
            Domain::Voice => "Voice",
            Domain::Layout => "Layout",
            Domain::Log => "Log",
            Domain::Quit => "Quit",
        }
    }

    #[must_use]
    pub const fn kind(self) -> DomainKind {
        match self {
            Domain::Ask => DomainKind::Leaf {
                action: Action::Ask,
                summary: "open ask box",
            },
            Domain::Forward => DomainKind::Leaf {
                action: Action::Forward,
                summary: "forward remote ports",
            },
            Domain::Update => DomainKind::Leaf {
                action: Action::Update,
                summary: "update what runs an older build",
            },
            Domain::Quit => DomainKind::Leaf {
                action: Action::Quit,
                summary: "quit / detach lune",
            },
            Domain::Talk
            | Domain::Terminal
            | Domain::Worktree
            | Domain::Project
            | Domain::Ship
            | Domain::Review
            | Domain::Issue
            | Domain::Agent
            | Domain::Brief
            | Domain::Machine
            | Domain::Git
            | Domain::Voice
            | Domain::Layout
            | Domain::Log => DomainKind::Group,
        }
    }

    #[must_use]
    pub const fn launches_agent(self) -> bool {
        matches!(
            self,
            Domain::Agent | Domain::Ship | Domain::Review | Domain::Issue
        )
    }

    #[must_use]
    pub fn direct_leaf(self, fitting: &[Action]) -> Option<DirectLeaf> {
        match (self.kind(), fitting) {
            (DomainKind::Leaf { action, summary }, [only]) if *only == action => {
                Some(DirectLeaf { action, summary })
            }
            _ => None,
        }
    }

    pub fn actions(self) -> impl Iterator<Item = Action> {
        Action::ALL
            .into_iter()
            .filter(move |action| action.domain() == Some(self))
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum Shortcut {
    Revive,
    Worktrees,
    Projects,
    Agents,
    History,
    Machines,
    QuickOpen,
    ReadAloud,
    ControlAloud(aloud::Control),
    Dictate,
    Collapse,
    Swap,
    Grow,
    Shrink,
    ZoomPane,
    TakeSize,
    SwapPane(Direction),
    ResizePane { side: Direction, growth: Growth },
    WidenSidebar,
    NarrowSidebar,
    FilterProject,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ChordScope {
    Anywhere,
    Unlocked,
    Normal,
    Insert,
    InsertAndLocked,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct ChordSpec {
    pub chord: Chord,
    pub scope: ChordScope,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Placement {
    Leaf {
        domain: Domain,
        chord: Option<ChordSpec>,
    },
    Sub {
        domain: Domain,
        key: char,
        chord: Option<ChordSpec>,
    },
    Sidebar(Command),
    Pasted(char),
    Scoped(ChordSpec),
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Spec {
    pub name: &'static str,
    pub keywords: &'static [&'static str],
    pub placement: Placement,
}

macro_rules! actions {
    ($($action:ident,)+) => {
        #[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
        pub enum Action {
            $($action,)+
        }

        impl Action {
            pub const ALL: [Action; [$(stringify!($action),)+].len()] = [$(Action::$action,)+];
        }
    };
}

actions! {
    SplitTerminal,
    SplitRight,
    SplitDown,
    TabTerminal,
    CloseTerminal,
    RenameTerminal,
    ReviveTerminal,
    NewWelcome,
    UnreadTerminal,
    ScrollbackSearch,
    ScrollbackNextMatch,
    ScrollbackPrevMatch,
    ScrollbackSelectChar,
    ScrollbackSelectLine,
    ScrollbackYank,
    ScrollbackTop,
    ScrollbackBottom,
    ScrollbackNextWord,
    ScrollbackPrevWord,
    ScrollbackTextFlash,
    Worktrees,
    QuickOpen,
    NewWorktree,
    NewWorktreeIn,
    OpenWorktree,
    WorktreeFromLink,
    RenameWorktree,
    CloseWorktree,
    DeleteMerged,
    Projects,
    FilterProject,
    RenameProject,
    PromoteScratch,
    CloseProject,
    ShipFromLink,
    FlowStartPrAuto,
    FlowStartPrInteractive,
    FlowStartPrHeld,
    FlowStartPromptAuto,
    FlowStartPromptInteractive,
    FlowAdvance,
    FlowSetHold,
    FlowClearHold,
    FlowStartNext,
    FlowStartAfter,
    FlowClearStartAfter,
    FlowLandAfter,
    FlowAutoRest,
    FlowTakeOver,
    FlowResume,
    FlowResumeWithHarness,
    FlowRetryStep,
    FlowRetryStepWithHarness,
    FlowSwitchHarness,
    FlowSkipStep,
    FlowPause,
    FlowDismissNotice,
    FlowAbort,
    ClearOvernightOrders,
    NewReview,
    DiffPanel,
    DiffPanelReload,
    DiffPanelNextFile,
    DiffPanelPrevFile,
    DiffPanelToggleSelect,
    DiffPanelAddComment,
    DiffPanelEditComment,
    DiffPanelBrowseComments,
    DiffPanelSendComments,
    DiffPanelUndoDeleteComment,
    Review,
    ReviewFromLink,
    AckPull,
    ReviewFindings,
    PastReviews,
    ReviewNextFinding,
    ReviewPrevFinding,
    ReviewEditFinding,
    ReviewPickFinding,
    ReviewActOnFindings,
    ReviewFileFollowUp,
    ReviewReloadFindings,
    ReviewReloadDiff,
    ReviewAddComment,
    ReviewEditComment,
    ReviewBrowseComments,
    ReviewSendComments,
    ReviewUndoDeleteComment,
    ReviewNextHunk,
    ReviewPrevHunk,
    ReviewNextFile,
    ReviewPrevFile,
    ReviewToggleLayout,
    ReviewToggleFileTree,
    ReviewMarkFileViewed,
    ReviewToggleSelect,
    ReviewSearchDiff,
    ReviewNextMatch,
    ReviewPrevMatch,
    ReviewExplainSelection,
    ReviewAskSelection,
    PostReviewComments,
    HideReview,
    UnwatchReview,
    ToggleHiddenReviews,
    Ask,
    FileIssue,
    IssueFromLink,
    NewAgent,
    SwitchHarness,
    SleepAgent,
    WakeAgent,
    Agents,
    SessionHistory,
    SearchSkills,
    IllegalStates,
    TigerStyle,
    FixLast,
    ExplainLast,
    CopySuggestedCommand,
    BriefEvery,
    BriefThis,
    BriefHighlighted,
    Machines,
    NewMachine,
    ForgetMachine,
    PairPhone,
    PairedDevices,
    RevokeDevice,
    Forward,
    Update,
    Rebase,
    SourceControl,
    StageAll,
    UnstageAll,
    RefreshGitStatus,
    Commit,
    Push,
    CreatePull,
    OpenPull,
    YankPull,
    OpenIssue,
    YankIssue,
    FixChecks,
    ReadAloud,
    ReadAgentLast,
    PauseAloud,
    StopAloud,
    ReadFaster,
    ReadSlower,
    NormalSpeed,
    ShowTabs,
    ShowPanes,
    Collapse,
    Swap,
    Grow,
    Shrink,
    ZoomPane,
    TakeSize,
    SwapLeft,
    SwapDown,
    SwapUp,
    SwapRight,
    GrowLeft,
    GrowDown,
    GrowUp,
    GrowRight,
    ShrinkLeft,
    ShrinkDown,
    ShrinkUp,
    ShrinkRight,
    WidenSidebar,
    NarrowSidebar,
    Dashboard,
    DashboardResolveNeed,
    DashboardToggleAutomationPause,
    DashboardRunAutomationNow,
    FileEdit,
    FileSearch,
    FileNextMatch,
    FilePrevMatch,
    Board,
    Dependencies,
    WorkSection,
    FlowsSection,
    ReviewsSection,
    OrchestratorsSection,
    InboxSection,
    InboxResolveNeed,
    InboxRefresh,
    InboxToggleActivity,
    InboxCycleActivityFilter,
    ToggleMotion,
    TalkOpen,
    TalkNew,
    TalkSpeaks,
    TalkHandsFree,
    TalkInterrupt,
    Quit,
    Search,
    NeedsYou,
    Reorder,
    LogOpen,
    LogClose,
    LogYank,
    Dismiss,
    PauseToasts,
    ToggleMute,
    PastedWorktree,
    PastedReview,
    PastedTackle,
    PastedShip,
    ViewLeft,
    ViewDown,
    ViewUp,
    ViewRight,
    WindowMove,
    NormalMode,
    LockMode,
    Menu,
    Palette,
    Dictate,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Command {
    Search,
    Unread,
    NeedsYou,
    Reorder,
    Dismiss,
    DiffPanel,
    OpenFindings,
    Quit,
}

impl Command {
    pub const ALL: [Command; 8] = [
        Command::Search,
        Command::Unread,
        Command::NeedsYou,
        Command::Reorder,
        Command::Dismiss,
        Command::DiffPanel,
        Command::OpenFindings,
        Command::Quit,
    ];

    #[must_use]
    pub const fn key(self) -> char {
        match self {
            Command::Search => '/',
            Command::Unread => 'u',
            Command::NeedsYou => 'n',
            Command::Reorder => 'v',
            Command::Dismiss => DISMISS,
            Command::DiffPanel => DIFF_PANEL,
            Command::OpenFindings => 'o',
            Command::Quit => QUIT,
        }
    }

    #[must_use]
    pub const fn name(self) -> &'static str {
        match self {
            Command::Search => "Search",
            Command::Unread => "Unread",
            Command::NeedsYou => "Nearest that needs you",
            Command::Reorder => "Reorder",
            Command::Dismiss => "Dismiss notice",
            Command::DiffPanel => "Diff panel",
            Command::OpenFindings => "Findings",
            Command::Quit => "Quit",
        }
    }

    #[must_use]
    pub const fn of(action: Action) -> Option<Command> {
        match action {
            Action::Search => Some(Command::Search),
            Action::UnreadTerminal => Some(Command::Unread),
            Action::NeedsYou => Some(Command::NeedsYou),
            Action::Reorder => Some(Command::Reorder),
            Action::Dismiss => Some(Command::Dismiss),
            Action::DiffPanel => Some(Command::DiffPanel),
            Action::ReviewFindings => Some(Command::OpenFindings),
            Action::Quit => Some(Command::Quit),
            _ => None,
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Pasted {
    Worktree,
    Review,
    Tackle,
    Ship,
}

impl Pasted {
    const ALL: [Pasted; 4] = [
        Pasted::Worktree,
        Pasted::Review,
        Pasted::Tackle,
        Pasted::Ship,
    ];

    #[must_use]
    pub const fn key(self) -> char {
        match self {
            Pasted::Worktree => 'w',
            Pasted::Review => 'r',
            Pasted::Tackle => 't',
            Pasted::Ship => 's',
        }
    }

    #[must_use]
    pub const fn action(self) -> Action {
        match self {
            Pasted::Worktree => Action::PastedWorktree,
            Pasted::Review => Action::PastedReview,
            Pasted::Tackle => Action::PastedTackle,
            Pasted::Ship => Action::PastedShip,
        }
    }
}

const fn spec(name: &'static str, keywords: &'static [&'static str], placement: Placement) -> Spec {
    Spec {
        name,
        keywords,
        placement,
    }
}

const fn sub(
    domain: Domain,
    key: char,
    name: &'static str,
    keywords: &'static [&'static str],
) -> Spec {
    spec(
        name,
        keywords,
        Placement::Sub {
            domain,
            key,
            chord: None,
        },
    )
}

const fn sub_chord(
    domain: Domain,
    key: char,
    chord: Chord,
    scope: ChordScope,
    name: &'static str,
    keywords: &'static [&'static str],
) -> Spec {
    spec(
        name,
        keywords,
        Placement::Sub {
            domain,
            key,
            chord: Some(ChordSpec { chord, scope }),
        },
    )
}

const fn leaf(domain: Domain, name: &'static str, keywords: &'static [&'static str]) -> Spec {
    spec(
        name,
        keywords,
        Placement::Leaf {
            domain,
            chord: None,
        },
    )
}

const fn scoped(
    name: &'static str,
    keywords: &'static [&'static str],
    chord: Chord,
    scope: ChordScope,
) -> Spec {
    spec(
        name,
        keywords,
        Placement::Scoped(ChordSpec { chord, scope }),
    )
}

impl Action {
    #[must_use]
    pub const fn spec(self) -> Spec {
        match self {
            Action::SplitTerminal => sub(
                Domain::Terminal,
                's',
                "Split",
                &["new", "shell", "pane", "open"],
            ),
            Action::SplitRight => sub(
                Domain::Terminal,
                'v',
                "Split right",
                &["new", "shell", "pane", "open", "vertical", "beside"],
            ),
            Action::SplitDown => sub(
                Domain::Terminal,
                'x',
                "Split down",
                &["new", "shell", "pane", "open", "horizontal", "below"],
            ),
            Action::TabTerminal => sub(Domain::Terminal, 't', "Tab", &["new", "shell", "open"]),
            Action::CloseTerminal => sub(
                Domain::Terminal,
                'd',
                "Close",
                &["kill", "exit", "pane", "end"],
            ),
            Action::RenameTerminal => sub(
                Domain::Terminal,
                'r',
                "Rename…",
                &["name", "title", "label"],
            ),
            Action::ReviveTerminal => sub_chord(
                Domain::Terminal,
                'u',
                REVIVE,
                ChordScope::Anywhere,
                "Revive",
                &["closed", "reopen", "undo", "last"],
            ),
            Action::NewWelcome => sub(
                Domain::Terminal,
                'h',
                "Welcome",
                &["home", "start", "greeting"],
            ),
            Action::UnreadTerminal => {
                sub(Domain::Terminal, 'm', "Unread", &["mark", "read", "dot"])
            }
            Action::ScrollbackSearch => sub(
                Domain::Terminal,
                '/',
                "Search scrollback",
                &["find", "query", "visual", "output"],
            ),
            Action::ScrollbackNextMatch => sub(
                Domain::Terminal,
                'n',
                "Next match",
                &["search", "forward", "scrollback", "visual"],
            ),
            Action::ScrollbackPrevMatch => sub(
                Domain::Terminal,
                'N',
                "Previous match",
                &["search", "backward", "scrollback", "visual"],
            ),
            Action::ScrollbackSelectChar => sub(
                Domain::Terminal,
                'c',
                "Select by character",
                &["visual", "scrollback", "mark", "highlight"],
            ),
            Action::ScrollbackSelectLine => sub(
                Domain::Terminal,
                'V',
                "Select by line",
                &["visual", "scrollback", "mark", "highlight"],
            ),
            Action::ScrollbackYank => sub(
                Domain::Terminal,
                'y',
                "Yank selection",
                &["copy", "clipboard", "osc52", "scrollback", "visual"],
            ),
            Action::ScrollbackTop => sub(
                Domain::Terminal,
                'g',
                "Top of scrollback",
                &["first", "start", "jump", "visual"],
            ),
            Action::ScrollbackBottom => sub(
                Domain::Terminal,
                'G',
                "Bottom of scrollback",
                &["last", "end", "jump", "visual"],
            ),
            Action::ScrollbackNextWord => sub(
                Domain::Terminal,
                'w',
                "Next word",
                &["motion", "forward", "scrollback", "visual"],
            ),
            Action::ScrollbackPrevWord => sub(
                Domain::Terminal,
                'b',
                "Previous word",
                &["motion", "backward", "scrollback", "visual"],
            ),
            Action::ScrollbackTextFlash => sub(
                Domain::Terminal,
                'f',
                "Text flash",
                &["jump", "screen", "scrollback", "visual"],
            ),
            Action::Worktrees => sub_chord(
                Domain::Worktree,
                's',
                WORKTREES,
                ChordScope::Anywhere,
                "Switch",
                &["finder", "jump", "pick"],
            ),
            Action::QuickOpen => sub_chord(
                Domain::Worktree,
                'f',
                QUICK_OPEN,
                ChordScope::Anywhere,
                "Quick open file…",
                &["files", "browse", "find", "view", "path"],
            ),
            Action::NewWorktree => {
                sub(Domain::Worktree, 'n', "New…", &["branch", "create", "task"])
            }
            Action::NewWorktreeIn => sub(
                Domain::Worktree,
                'i',
                "New in…",
                &["project", "branch", "create", "other"],
            ),
            Action::OpenWorktree => sub(
                Domain::Worktree,
                'o',
                "Open unopened",
                &["checkout", "branch", "existing"],
            ),
            Action::WorktreeFromLink => sub(
                Domain::Worktree,
                'l',
                "From link…",
                &["url", "issue", "pull", "pr", "linear"],
            ),
            Action::RenameWorktree => sub(
                Domain::Worktree,
                'r',
                "Rename…",
                &["name", "title", "label"],
            ),
            Action::CloseWorktree => sub(
                Domain::Worktree,
                'd',
                "Close",
                &["kill", "end", "terminals"],
            ),
            Action::DeleteMerged => sub(
                Domain::Worktree,
                'm',
                "Delete merged",
                &["prune", "clean", "branches"],
            ),
            Action::Projects => sub_chord(
                Domain::Project,
                'o',
                PROJECTS,
                ChordScope::Anywhere,
                "Open",
                &["finder", "folder", "directory", "repository", "new", "add"],
            ),
            Action::FilterProject => sub(
                Domain::Project,
                'f',
                "Filter or clear filter",
                &["sidebar", "only", "show", "all"],
            ),
            Action::RenameProject => {
                sub(Domain::Project, 'r', "Rename…", &["name", "title", "label"])
            }
            Action::PromoteScratch => sub(
                Domain::Project,
                'p',
                "Make it a project…",
                &["scratch", "promote", "keep", "save"],
            ),
            Action::CloseProject => sub(
                Domain::Project,
                'd',
                "Close",
                &["remove", "forget", "delete", "worktrees"],
            ),
            Action::ShipFromLink => sub(
                Domain::Ship,
                'l',
                "From link…",
                &["url", "issue", "pr", "file", "flow", "linear"],
            ),
            Action::FlowStartPrAuto => sub(
                Domain::Ship,
                'a',
                "PR (auto)",
                &["unattended", "pipeline", "flow"],
            ),
            Action::FlowStartPrInteractive => sub(
                Domain::Ship,
                'i',
                "PR (interactive)",
                &["manual", "pipeline", "flow"],
            ),
            Action::FlowStartPrHeld => sub(
                Domain::Ship,
                'H',
                "PR (held)…",
                &["hold", "land", "pause", "wait", "unattended", "flow"],
            ),
            Action::FlowStartPromptAuto => sub(
                Domain::Ship,
                'p',
                "Prompt (auto)…",
                &["implement", "unattended", "flow"],
            ),
            Action::FlowStartPromptInteractive => sub(
                Domain::Ship,
                'w',
                "Prompt (interactive)…",
                &["implement", "manual", "flow"],
            ),
            Action::FlowAdvance => sub(
                Domain::Ship,
                'n',
                "Advance",
                &[
                    "next", "stage", "continue", "merge", "release", "hold", "land",
                ],
            ),
            Action::FlowSetHold => sub(
                Domain::Ship,
                'm',
                "Hold before land…",
                &["pause", "wait", "reason", "edit", "flow"],
            ),
            Action::FlowClearHold => sub(
                Domain::Ship,
                'c',
                "Clear land hold",
                &["unhold", "remove", "release", "flow"],
            ),
            Action::FlowStartNext => sub(
                Domain::Ship,
                'f',
                "Start next",
                &["first", "top", "order", "queue", "priority", "move", "flow"],
            ),
            Action::FlowStartAfter => sub(
                Domain::Ship,
                'A',
                "Start after…",
                &["wait", "depend", "order", "queue", "block", "flow"],
            ),
            Action::FlowClearStartAfter => sub(
                Domain::Ship,
                'C',
                "Clear start after",
                &["remove", "depend", "order", "queue", "unblock", "flow"],
            ),
            Action::FlowLandAfter => sub(
                Domain::Ship,
                'L',
                "Land after…",
                &["wait", "hold", "depend", "order", "merge", "stack", "flow"],
            ),
            Action::FlowAutoRest => sub(
                Domain::Ship,
                'u',
                "Auto the rest",
                &["unattended", "finish", "flow"],
            ),
            Action::FlowTakeOver => sub(
                Domain::Ship,
                'o',
                "Take over",
                &["interactive", "session", "control"],
            ),
            Action::FlowResume => sub(
                Domain::Ship,
                'r',
                "Resume",
                &["continue", "unpause", "flow"],
            ),
            Action::FlowResumeWithHarness => sub(
                Domain::Ship,
                'R',
                "Resume with harness…",
                &["continue", "unpause", "switch", "agent", "flow"],
            ),
            Action::FlowRetryStep => {
                sub(Domain::Ship, 't', "Retry step", &["rerun", "again", "flow"])
            }
            Action::FlowRetryStepWithHarness => sub(
                Domain::Ship,
                'T',
                "Retry step with harness…",
                &["rerun", "again", "switch", "agent", "flow"],
            ),
            Action::FlowSwitchHarness => sub(
                Domain::Ship,
                'h',
                "Switch harness…",
                &["agent", "provider", "swap", "flow"],
            ),
            Action::FlowSkipStep => {
                sub(Domain::Ship, 's', "Skip step", &["bypass", "next", "flow"])
            }
            Action::FlowPause => sub(
                Domain::Ship,
                'z',
                "Pause",
                &["halt", "stop", "hold", "cancel", "auto-resume", "flow"],
            ),
            Action::FlowDismissNotice => sub(
                Domain::Ship,
                'd',
                "Dismiss notice",
                &["acknowledge", "clear", "mute", "hide", "flow"],
            ),
            Action::FlowAbort => sub(Domain::Ship, 'x', "Abort", &["cancel", "terminate", "flow"]),
            Action::ClearOvernightOrders => sub(
                Domain::Ship,
                'P',
                "Clear orders that need you",
                &["overnight", "queue", "prune", "flows", "waiting"],
            ),
            Action::NewReview => sub(Domain::Review, 'd', "Diff", &["changes", "patch", "split"]),
            Action::DiffPanel => sub(
                Domain::Review,
                'p',
                "Diff panel",
                &["changes", "patch", "sidebar", "right"],
            ),
            Action::DiffPanelReload => sub(
                Domain::Review,
                'R',
                "Reload diff panel",
                &["refresh", "sync", "changes"],
            ),
            Action::DiffPanelNextFile => sub(
                Domain::Review,
                'J',
                "Next diff file",
                &["jump", "forward", "panel"],
            ),
            Action::DiffPanelPrevFile => sub(
                Domain::Review,
                'K',
                "Previous diff file",
                &["jump", "back", "panel"],
            ),
            Action::DiffPanelToggleSelect => sub(
                Domain::Review,
                'V',
                "Toggle diff line selection",
                &["visual", "range", "mark", "panel"],
            ),
            Action::DiffPanelAddComment => sub(
                Domain::Review,
                'A',
                "Add diff comment",
                &["note", "inline", "new", "panel"],
            ),
            Action::DiffPanelEditComment => sub(
                Domain::Review,
                'I',
                "Edit diff comment",
                &["modify", "inline", "note", "panel"],
            ),
            Action::DiffPanelBrowseComments => sub(
                Domain::Review,
                'B',
                "Browse diff comments",
                &["list", "inline", "notes", "panel"],
            ),
            Action::DiffPanelSendComments => sub(
                Domain::Review,
                'S',
                "Send diff comments",
                &["submit", "agent", "batch", "panel"],
            ),
            Action::DiffPanelUndoDeleteComment => sub(
                Domain::Review,
                'U',
                "Undo deleted diff comment",
                &["restore", "recover", "panel"],
            ),
            Action::Review => sub(
                Domain::Review,
                't',
                "/thermo-nuclear-review",
                &["critique", "audit", "skill"],
            ),
            Action::ReviewFromLink => {
                sub(Domain::Review, 'l', "From link…", &["url", "pr", "pull"])
            }
            Action::AckPull => sub(
                Domain::Review,
                'a',
                "ACK",
                &["utack", "pull", "pr", "commit"],
            ),
            Action::ReviewFindings => sub(
                Domain::Review,
                'f',
                "Findings",
                &["comments", "list", "triage"],
            ),
            Action::PastReviews => sub(
                Domain::Review,
                'h',
                "Past reviews…",
                &["history", "findings", "saved", "old"],
            ),
            Action::ReviewNextFinding => sub(
                Domain::Review,
                'n',
                "Next finding",
                &["comment", "jump", "forward"],
            ),
            Action::ReviewPrevFinding => sub(
                Domain::Review,
                'b',
                "Previous finding",
                &["comment", "jump", "back"],
            ),
            Action::ReviewEditFinding => sub(
                Domain::Review,
                'e',
                "Edit note / draft",
                &["comment", "finding", "modify"],
            ),
            Action::ReviewPickFinding => sub(
                Domain::Review,
                'x',
                "Pick / unpick finding",
                &["toggle", "select", "skip"],
            ),
            Action::ReviewActOnFindings => sub(
                Domain::Review,
                'g',
                "Act on picked",
                &["fix", "post", "run", "findings"],
            ),
            Action::ReviewFileFollowUp => sub(
                Domain::Review,
                'i',
                "File follow-up issue",
                &["github", "finding", "bug", "track"],
            ),
            Action::ReviewReloadFindings => sub(
                Domain::Review,
                'r',
                "Reload findings",
                &["refresh", "retry", "sync", "review"],
            ),
            Action::ReviewReloadDiff => sub(
                Domain::Review,
                'o',
                "Reload diff",
                &["refresh", "retry", "sync", "review"],
            ),
            Action::ReviewAddComment => sub(
                Domain::Review,
                'C',
                "Add comment",
                &["note", "inline", "new", "review", "changes"],
            ),
            Action::ReviewEditComment => sub(
                Domain::Review,
                'E',
                "Edit comment",
                &["modify", "inline", "note", "review", "changes"],
            ),
            Action::ReviewBrowseComments => sub(
                Domain::Review,
                'O',
                "Browse comments",
                &["list", "inline", "notes", "review", "changes"],
            ),
            Action::ReviewSendComments => sub(
                Domain::Review,
                'W',
                "Send comments",
                &["submit", "agent", "batch", "review", "changes"],
            ),
            Action::ReviewUndoDeleteComment => sub(
                Domain::Review,
                'Z',
                "Undo deleted comment",
                &["restore", "recover", "review", "changes"],
            ),
            Action::ReviewNextHunk => sub(
                Domain::Review,
                ']',
                "Next hunk",
                &["jump", "forward", "change", "patch"],
            ),
            Action::ReviewPrevHunk => sub(
                Domain::Review,
                '[',
                "Previous hunk",
                &["jump", "back", "change", "patch"],
            ),
            Action::ReviewNextFile => sub(
                Domain::Review,
                '}',
                "Next file",
                &["jump", "forward", "changes", "review"],
            ),
            Action::ReviewPrevFile => sub(
                Domain::Review,
                '{',
                "Previous file",
                &["jump", "back", "changes", "review"],
            ),
            Action::ReviewToggleLayout => sub(
                Domain::Review,
                's',
                "Toggle split / unified",
                &["layout", "view", "changes", "side"],
            ),
            Action::ReviewToggleFileTree => sub(
                Domain::Review,
                'F',
                "Toggle files tree",
                &["sidebar", "drawer", "changes", "review"],
            ),
            Action::ReviewMarkFileViewed => sub(
                Domain::Review,
                'm',
                "Mark file viewed",
                &["toggle", "seen", "check", "changes"],
            ),
            Action::ReviewToggleSelect => sub(
                Domain::Review,
                'L',
                "Toggle line selection",
                &["visual", "range", "mark", "changes"],
            ),
            Action::ReviewSearchDiff => sub(
                Domain::Review,
                '/',
                "Search diff",
                &["find", "query", "review"],
            ),
            Action::ReviewNextMatch => sub(
                Domain::Review,
                'j',
                "Next search match",
                &["find", "forward", "changes"],
            ),
            Action::ReviewPrevMatch => sub(
                Domain::Review,
                'k',
                "Previous search match",
                &["find", "back", "changes"],
            ),
            Action::ReviewExplainSelection => sub(
                Domain::Review,
                'X',
                "Explain selected lines",
                &["agent", "describe", "changes", "review"],
            ),
            Action::ReviewAskSelection => sub(
                Domain::Review,
                '?',
                "Ask about selected lines",
                &["question", "agent", "changes", "review"],
            ),
            Action::PostReviewComments => sub(
                Domain::Review,
                'c',
                "Post comments",
                &["pr", "pull", "github", "submit", "drafts"],
            ),
            Action::HideReview => sub(
                Domain::Review,
                'H',
                "Hide",
                &[
                    "unhide", "show", "snooze", "mute", "watch", "pr", "pull", "review",
                ],
            ),
            Action::UnwatchReview => sub(
                Domain::Review,
                'u',
                "Unwatch",
                &["stop", "watch", "pr", "pull", "review"],
            ),
            Action::ToggleHiddenReviews => sub(
                Domain::Review,
                'v',
                "Show hidden reviews",
                &["filter", "toggle", "pr", "pull", "watched"],
            ),
            Action::Ask => leaf(Domain::Ask, "Ask", &["question", "chat"]),
            Action::FileIssue => sub(
                Domain::Issue,
                'f',
                "File…",
                &["bug", "report", "github", "new"],
            ),
            Action::IssueFromLink => sub(
                Domain::Issue,
                'l',
                "Tackle link…",
                &["url", "github", "linear", "file", "work"],
            ),
            Action::OpenIssue => sub(
                Domain::Issue,
                'o',
                "Open",
                &["browser", "github", "linear", "page"],
            ),
            Action::YankIssue => sub(
                Domain::Issue,
                'y',
                "Yank link",
                &["copy", "url", "github", "linear"],
            ),
            Action::NewAgent => sub(
                Domain::Agent,
                'n',
                "New",
                &["bare", "plain", "session", "claude", "pi", "agy", "codex"],
            ),
            Action::SwitchHarness => sub(
                Domain::Agent,
                'H',
                "Switch harness…",
                &[
                    "handoff", "provider", "swap", "claude", "pi", "agy", "codex",
                ],
            ),
            Action::SleepAgent => sub(
                Domain::Agent,
                'z',
                "Sleep",
                &["hibernate", "idle", "pause", "stop"],
            ),
            Action::WakeAgent => sub(
                Domain::Agent,
                'w',
                "Wake",
                &["resume", "unhibernate", "start"],
            ),
            Action::Agents => sub(Domain::Agent, 's', "Switch", &["finder", "jump", "claude"]),
            Action::SessionHistory => sub(
                Domain::Agent,
                'h',
                "History",
                &["sessions", "past", "transcript", "resume"],
            ),
            Action::SearchSkills => sub(
                Domain::Agent,
                '/',
                "Search skills…",
                &["slash", "command", "find"],
            ),
            Action::IllegalStates => sub(
                Domain::Agent,
                'm',
                "/make-illegal-states-unrepresentable",
                &["types", "model", "skill"],
            ),
            Action::TigerStyle => sub(
                Domain::Agent,
                't',
                "/tigerstyle",
                &["style", "safety", "skill"],
            ),
            Action::FixLast => sub(Domain::Agent, 'f', "Fix last command", &["error", "shell"]),
            Action::ExplainLast => sub(
                Domain::Agent,
                'e',
                "Explain last command",
                &["error", "shell", "why"],
            ),
            Action::CopySuggestedCommand => sub(
                Domain::Agent,
                'y',
                "Copy suggested command",
                &["yank", "clipboard", "shell", "code", "block"],
            ),
            Action::BriefEvery => sub(Domain::Brief, 'e', "Every session", &["summary", "all"]),
            Action::BriefThis => sub(Domain::Brief, 't', "This session", &["summary", "project"]),
            Action::BriefHighlighted => sub(
                Domain::Brief,
                'h',
                "Highlighted",
                &["summary", "row", "agent"],
            ),
            Action::Machines => sub(
                Domain::Machine,
                's',
                "Switch…",
                &[
                    "ssh",
                    "host",
                    "remote",
                    "list",
                    "manage",
                    "pick",
                    "reconnect",
                ],
            ),
            Action::NewMachine => sub(
                Domain::Machine,
                'a',
                "Add…",
                &["ssh", "host", "remote", "new"],
            ),
            Action::ForgetMachine => sub(
                Domain::Machine,
                'd',
                "Forget",
                &["remove", "ssh", "host", "delete"],
            ),
            Action::PairPhone => sub(
                Domain::Machine,
                'p',
                "Pair phone…",
                &["device", "ios", "mobile", "qr", "tailscale", "connect"],
            ),
            Action::PairedDevices => sub(
                Domain::Machine,
                'l',
                "Paired devices…",
                &["phone", "ios", "mobile", "list", "tailscale", "manage"],
            ),
            Action::RevokeDevice => sub(
                Domain::Machine,
                'r',
                "Revoke device…",
                &[
                    "phone",
                    "ios",
                    "mobile",
                    "remove",
                    "unpair",
                    "delete",
                    "tailscale",
                ],
            ),
            Action::Forward => leaf(
                Domain::Forward,
                "Forward",
                &["port", "ports", "tunnel", "localhost", "open"],
            ),
            Action::Update => leaf(
                Domain::Update,
                "Update",
                &[
                    "upgrade", "build", "version", "restart", "luned", "mux", "install",
                ],
            ),
            Action::Rebase => sub(
                Domain::Git,
                'r',
                "Rebase",
                &["upstream", "update", "main", "conflicts", "branch"],
            ),
            Action::SourceControl => sub(
                Domain::Git,
                's',
                "Source control",
                &["status", "stage", "unstage", "files", "changes"],
            ),
            Action::StageAll => sub(
                Domain::Git,
                'a',
                "Stage all",
                &["add", "changes", "files", "index"],
            ),
            Action::UnstageAll => sub(
                Domain::Git,
                'U',
                "Unstage all",
                &["reset", "changes", "files", "index"],
            ),
            Action::RefreshGitStatus => sub(
                Domain::Git,
                'R',
                "Refresh git status",
                &["reload", "sync", "changes", "files"],
            ),
            Action::Commit => sub(
                Domain::Git,
                'm',
                "Commit",
                &["stage", "amend", "message", "source", "control"],
            ),
            Action::Push => sub(
                Domain::Git,
                'u',
                "Push",
                &["remote", "upstream", "force-with-lease", "branch"],
            ),
            Action::CreatePull => sub(
                Domain::Git,
                'n',
                "Create PR",
                &["pull", "request", "github", "draft", "open"],
            ),
            Action::OpenPull => sub(Domain::Git, 'p', "Open PR", &["browser", "pull", "request"]),
            Action::YankPull => sub(Domain::Git, 'y', "Yank PR link", &["copy", "url", "pull"]),
            Action::FixChecks => sub(
                Domain::Git,
                'c',
                "Fix failing checks",
                &["ci", "pull", "request"],
            ),
            Action::ReadAloud => sub_chord(
                Domain::Voice,
                'r',
                aloud::KEY,
                ChordScope::Unlocked,
                "Read aloud",
                &["speak", "selection", "tts"],
            ),
            Action::ReadAgentLast => sub(
                Domain::Voice,
                'a',
                "Read agent's last message",
                &["speak", "reply", "aloud", "tts"],
            ),
            Action::PauseAloud => sub_chord(
                Domain::Voice,
                'p',
                aloud::TOGGLE,
                ChordScope::Normal,
                "Pause or resume reading",
                &["play", "continue", "aloud", "tts"],
            ),
            Action::StopAloud => sub_chord(
                Domain::Voice,
                's',
                aloud::STOPS,
                ChordScope::Normal,
                "Stop reading",
                &["speak", "silence", "tts"],
            ),
            Action::ReadFaster => sub(
                Domain::Voice,
                'f',
                "Read faster",
                &["speed", "aloud", "tts"],
            ),
            Action::ReadSlower => sub(
                Domain::Voice,
                'l',
                "Read slower",
                &["speed", "aloud", "tts"],
            ),
            Action::NormalSpeed => sub(
                Domain::Voice,
                'n',
                "Normal reading speed",
                &["reset", "aloud", "tts"],
            ),
            Action::ShowTabs => sub(
                Domain::Layout,
                't',
                "Show as tabs",
                &["arrange", "terminals"],
            ),
            Action::ShowPanes => sub(Domain::Layout, 'p', "Show as panes", &["arrange", "split"]),
            Action::Collapse => sub(Domain::Layout, 'c', "Collapse sidebar", &["hide", "fold"]),
            Action::Swap => sub(Domain::Layout, 's', "Swap focus", &["sidebar", "switch"]),
            Action::Grow => sub_chord(
                Domain::Layout,
                '+',
                GROW,
                ChordScope::Normal,
                "Grow",
                &["resize", "bigger"],
            ),
            Action::Shrink => sub_chord(
                Domain::Layout,
                '-',
                SHRINK,
                ChordScope::Normal,
                "Shrink",
                &["resize", "smaller"],
            ),
            Action::ZoomPane => sub(
                Domain::Layout,
                'z',
                "Zoom pane",
                &["fullscreen", "maximize", "expand", "focus"],
            ),
            Action::TakeSize => sub(
                Domain::Layout,
                '=',
                "Take size",
                &["resize", "claim", "fit", "window", "other", "foreign"],
            ),
            Action::SwapLeft => sub(
                Domain::Layout,
                'H',
                "Swap pane left",
                &["move", "exchange", "trade"],
            ),
            Action::SwapDown => sub(
                Domain::Layout,
                'J',
                "Swap pane down",
                &["move", "exchange", "trade"],
            ),
            Action::SwapUp => sub(
                Domain::Layout,
                'K',
                "Swap pane up",
                &["move", "exchange", "trade"],
            ),
            Action::SwapRight => sub(
                Domain::Layout,
                'L',
                "Swap pane right",
                &["move", "exchange", "trade"],
            ),
            Action::GrowLeft => sub(
                Domain::Layout,
                'h',
                "Grow left border",
                &["resize", "widen", "expand", "pane"],
            ),
            Action::GrowDown => sub(
                Domain::Layout,
                'j',
                "Grow down border",
                &["resize", "taller", "expand", "pane"],
            ),
            Action::GrowUp => sub(
                Domain::Layout,
                'k',
                "Grow up border",
                &["resize", "taller", "expand", "pane"],
            ),
            Action::GrowRight => sub(
                Domain::Layout,
                'l',
                "Grow right border",
                &["resize", "widen", "expand", "pane"],
            ),
            Action::ShrinkLeft => sub(
                Domain::Layout,
                '<',
                "Shrink left border",
                &["resize", "narrow", "pane"],
            ),
            Action::ShrinkDown => sub(
                Domain::Layout,
                'v',
                "Shrink down border",
                &["resize", "shorter", "pane"],
            ),
            Action::ShrinkUp => sub(
                Domain::Layout,
                '^',
                "Shrink up border",
                &["resize", "shorter", "pane"],
            ),
            Action::ShrinkRight => sub(
                Domain::Layout,
                '>',
                "Shrink right border",
                &["resize", "narrow", "pane"],
            ),
            Action::WidenSidebar => sub(
                Domain::Layout,
                ']',
                "Widen sidebar",
                &["resize", "width", "wider", "grow"],
            ),
            Action::NarrowSidebar => sub(
                Domain::Layout,
                '[',
                "Narrow sidebar",
                &["resize", "width", "narrower", "shrink"],
            ),
            Action::Dashboard => sub(
                Domain::Layout,
                'd',
                "Dashboard",
                &[
                    "work", "hardware", "tokens", "usage", "cost", "cpu", "memory", "machines",
                    "overview",
                ],
            ),
            Action::DashboardResolveNeed => sub(
                Domain::Layout,
                'R',
                "Resolve need",
                &["dashboard", "ask", "clear", "done", "open"],
            ),
            Action::DashboardToggleAutomationPause => sub(
                Domain::Layout,
                'P',
                "Pause or resume automation",
                &["dashboard", "toggle", "schedule", "timer"],
            ),
            Action::DashboardRunAutomationNow => sub(
                Domain::Layout,
                'X',
                "Run automation now",
                &["dashboard", "trigger", "start", "schedule"],
            ),
            Action::FileEdit => sub(
                Domain::Layout,
                'e',
                "Edit file",
                &["editor", "open", "line", "view"],
            ),
            Action::FileSearch => sub(
                Domain::Layout,
                '/',
                "Search file",
                &["find", "query", "text", "view"],
            ),
            Action::FileNextMatch => sub(
                Domain::Layout,
                'n',
                "Next file match",
                &["search", "forward", "find", "view"],
            ),
            Action::FilePrevMatch => sub(
                Domain::Layout,
                'N',
                "Previous file match",
                &["search", "back", "find", "view"],
            ),
            Action::Board => sub(
                Domain::Layout,
                'b',
                "Board",
                &[
                    "kanban", "flows", "ship", "columns", "cards", "queue", "landing", "order",
                    "priority", "overview",
                ],
            ),
            Action::Dependencies => sub(
                Domain::Layout,
                'g',
                "Dependencies",
                &[
                    "chart", "graph", "board", "flows", "ship", "chain", "waits", "after",
                    "blocks", "depend", "order",
                ],
            ),
            Action::WorkSection => sub(
                Domain::Layout,
                'w',
                "Work section",
                &["sidebar", "tab", "projects", "worktrees", "tree"],
            ),
            Action::FlowsSection => sub(
                Domain::Layout,
                'f',
                "Flows section",
                &["sidebar", "tab", "running", "paused", "ship", "tackle"],
            ),
            Action::ReviewsSection => sub(
                Domain::Layout,
                'r',
                "Reviews section",
                &[
                    "sidebar", "tab", "findings", "post", "ack", "pull", "requests",
                ],
            ),
            Action::OrchestratorsSection => sub(
                Domain::Layout,
                'o',
                "Orchestrators section",
                &["sidebar", "tab", "main", "projects", "agents"],
            ),
            Action::InboxSection => sub(
                Domain::Layout,
                'i',
                "Inbox section",
                &["sidebar", "tab", "waiting", "needs", "finished", "feed"],
            ),
            Action::InboxResolveNeed => sub(
                Domain::Layout,
                'x',
                "Resolve inbox need",
                &["mark", "done", "ask", "clear", "open"],
            ),
            Action::InboxRefresh => sub(
                Domain::Layout,
                'I',
                "Refresh inbox",
                &["feed", "reload", "sync", "ended"],
            ),
            Action::InboxToggleActivity => sub(
                Domain::Layout,
                'T',
                "Toggle activity feed",
                &["inbox", "timeline", "chronological", "journal"],
            ),
            Action::InboxCycleActivityFilter => sub(
                Domain::Layout,
                'C',
                "Cycle activity filter",
                &["inbox", "category", "agents", "flows", "prs", "reviews"],
            ),
            Action::ToggleMotion => sub(
                Domain::Layout,
                'm',
                "Reduced motion",
                &["animation", "spinner", "still", "accessibility", "toggle"],
            ),
            Action::TalkOpen => sub(
                Domain::Talk,
                'o',
                "Open",
                &[
                    "talk",
                    "brief",
                    "chat",
                    "conversation",
                    "lune",
                    "orders",
                    "news",
                    "since",
                ],
            ),
            Action::TalkNew => sub(
                Domain::Talk,
                'n',
                "New",
                &["talk", "fresh", "session", "restart", "summary", "chat"],
            ),
            Action::TalkSpeaks => sub(
                Domain::Talk,
                's',
                "Speak answers",
                &[
                    "talk", "voice", "read", "aloud", "spoken", "say", "toggle", "quiet",
                ],
            ),
            Action::TalkHandsFree => sub(
                Domain::Talk,
                'h',
                "Hands-free",
                &[
                    "talk",
                    "voice",
                    "listen",
                    "mic",
                    "microphone",
                    "loop",
                    "conversation",
                    "toggle",
                ],
            ),
            Action::TalkInterrupt => sub(
                Domain::Talk,
                'i',
                "Interrupt reading",
                &[
                    "talk",
                    "voice",
                    "cut",
                    "over",
                    "barge",
                    "speak",
                    "hands-free",
                    "echo",
                    "toggle",
                ],
            ),
            Action::Quit => leaf(Domain::Quit, "Quit", &["detach", "exit", "leave"]),
            Action::Search => spec(
                "Search",
                &["find", "filter"],
                Placement::Sidebar(Command::Search),
            ),
            Action::NeedsYou => spec(
                "Nearest that needs you",
                &["waiting", "jump", "attention", "blocked"],
                Placement::Sidebar(Command::NeedsYou),
            ),
            Action::Reorder => spec(
                "Reorder",
                &["move", "select"],
                Placement::Sidebar(Command::Reorder),
            ),
            Action::Dismiss => sub(
                Domain::Log,
                DISMISS,
                "Dismiss notice",
                &["warning", "error", "clear", "next", "toast"],
            ),
            Action::PauseToasts => sub(
                Domain::Log,
                'p',
                "Pause toasts",
                &[
                    "resume",
                    "notices",
                    "fade",
                    "timer",
                    "accessibility",
                    "toggle",
                ],
            ),
            Action::ToggleMute => sub(
                Domain::Log,
                'm',
                "Mute notifications",
                &[
                    "unmute", "alerts", "silent", "quiet", "machine", "project", "worktree",
                ],
            ),
            Action::LogOpen => sub(
                Domain::Log,
                'o',
                "Open",
                &["notices", "history", "errors", "warnings"],
            ),
            Action::LogClose => sub(Domain::Log, 'c', "Close", &["notices", "history"]),
            Action::LogYank => sub(
                Domain::Log,
                'y',
                "Yank",
                &["copy", "notices", "history", "errors"],
            ),
            Action::PastedWorktree => spec(
                "Worktree",
                &["checkout", "branch"],
                Placement::Pasted(Pasted::Worktree.key()),
            ),
            Action::PastedReview => spec(
                "Review",
                &["critique", "pull", "flow"],
                Placement::Pasted(Pasted::Review.key()),
            ),
            Action::PastedTackle => spec(
                "Tackle",
                &["issue", "work"],
                Placement::Pasted(Pasted::Tackle.key()),
            ),
            Action::PastedShip => spec(
                "Ship",
                &["flow", "automate", "pipeline"],
                Placement::Pasted(Pasted::Ship.key()),
            ),
            Action::ViewLeft => scoped(
                "Focus left, previous worktree, or sidebar",
                &["move", "pane"],
                LEFT,
                ChordScope::Normal,
            ),
            Action::ViewDown => scoped("Focus below", &["move", "pane"], DOWN, ChordScope::Normal),
            Action::ViewUp => scoped("Focus above", &["move", "pane"], UP, ChordScope::Normal),
            Action::ViewRight => scoped(
                "Focus right, or next worktree",
                &["move", "pane"],
                RIGHT,
                ChordScope::Normal,
            ),
            Action::WindowMove => scoped(
                "Window move prefix",
                &["pane", "focus", "navigate"],
                WINDOW,
                ChordScope::Normal,
            ),
            Action::NormalMode => scoped(
                "Normal mode",
                &["leave", "insert", "escape"],
                NORMAL,
                ChordScope::Insert,
            ),
            Action::LockMode => scoped(
                "Lock or unlock view",
                &["toggle", "vim", "pass"],
                LOCK,
                ChordScope::InsertAndLocked,
            ),
            Action::Menu => scoped(
                "Commands menu",
                &["which-key", "actions", "leader"],
                LEADER,
                ChordScope::Normal,
            ),
            Action::Palette => scoped(
                "Command palette",
                &["actions", "run"],
                PALETTE,
                ChordScope::Anywhere,
            ),
            Action::Dictate => sub_chord(
                Domain::Voice,
                'd',
                dictation::KEY,
                ChordScope::Unlocked,
                "Dictate",
                &["voice", "speech"],
            ),
        }
    }

    #[must_use]
    pub const fn name(self) -> &'static str {
        self.spec().name
    }

    #[must_use]
    pub const fn placement(self) -> Placement {
        self.spec().placement
    }

    #[must_use]
    pub const fn domain(self) -> Option<Domain> {
        match self.placement() {
            Placement::Leaf { domain, .. } | Placement::Sub { domain, .. } => Some(domain),
            Placement::Sidebar(_) | Placement::Pasted(_) | Placement::Scoped(_) => None,
        }
    }

    #[must_use]
    pub const fn flow_control(self) -> Option<FlowControl> {
        match self {
            Action::FlowAdvance => Some(FlowControl::Advance),
            Action::FlowAutoRest => Some(FlowControl::AutoRest),
            Action::FlowPause => Some(FlowControl::Pause),
            Action::FlowResume => Some(FlowControl::Resume),
            Action::FlowRetryStep => Some(FlowControl::RetryStep),
            Action::FlowSkipStep => Some(FlowControl::SkipStep),
            Action::FlowTakeOver => Some(FlowControl::TakeOver),
            Action::FlowDismissNotice => Some(FlowControl::DismissNotice),
            Action::FlowAbort => Some(FlowControl::Abort),
            _ => None,
        }
    }

    #[must_use]
    pub const fn sub_key(self) -> Option<char> {
        match self.placement() {
            Placement::Sub { key, .. } => Some(key),
            Placement::Leaf { .. }
            | Placement::Sidebar(_)
            | Placement::Pasted(_)
            | Placement::Scoped(_) => None,
        }
    }

    #[must_use]
    pub const fn chord_spec(self) -> Option<ChordSpec> {
        match self.placement() {
            Placement::Leaf { chord, .. } | Placement::Sub { chord, .. } => chord,
            Placement::Scoped(spec) => Some(spec),
            Placement::Sidebar(_) | Placement::Pasted(_) => None,
        }
    }

    #[must_use]
    pub const fn chord(self) -> Option<Chord> {
        match self.chord_spec() {
            Some(spec) => Some(spec.chord),
            None => None,
        }
    }

    #[must_use]
    pub const fn shortcut(self) -> Option<Shortcut> {
        use aloud::{Change, Control};
        match self {
            Action::ReviveTerminal => Some(Shortcut::Revive),
            Action::Worktrees => Some(Shortcut::Worktrees),
            Action::Projects => Some(Shortcut::Projects),
            Action::Agents => Some(Shortcut::Agents),
            Action::SessionHistory => Some(Shortcut::History),
            Action::Machines => Some(Shortcut::Machines),
            Action::QuickOpen => Some(Shortcut::QuickOpen),
            Action::ReadAloud => Some(Shortcut::ReadAloud),
            Action::PauseAloud => Some(Shortcut::ControlAloud(Control::Toggle)),
            Action::StopAloud => Some(Shortcut::ControlAloud(Control::Stop)),
            Action::ReadFaster => Some(Shortcut::ControlAloud(Control::Speed(Change::Faster))),
            Action::ReadSlower => Some(Shortcut::ControlAloud(Control::Speed(Change::Slower))),
            Action::NormalSpeed => Some(Shortcut::ControlAloud(Control::Speed(Change::Normal))),
            Action::Dictate => Some(Shortcut::Dictate),
            Action::Collapse => Some(Shortcut::Collapse),
            Action::Swap => Some(Shortcut::Swap),
            Action::Grow => Some(Shortcut::Grow),
            Action::Shrink => Some(Shortcut::Shrink),
            Action::ZoomPane => Some(Shortcut::ZoomPane),
            Action::TakeSize => Some(Shortcut::TakeSize),
            Action::SwapLeft => Some(Shortcut::SwapPane(Direction::Left)),
            Action::SwapDown => Some(Shortcut::SwapPane(Direction::Down)),
            Action::SwapUp => Some(Shortcut::SwapPane(Direction::Up)),
            Action::SwapRight => Some(Shortcut::SwapPane(Direction::Right)),
            Action::GrowLeft => Some(Shortcut::ResizePane {
                side: Direction::Left,
                growth: Growth::Grow,
            }),
            Action::GrowDown => Some(Shortcut::ResizePane {
                side: Direction::Down,
                growth: Growth::Grow,
            }),
            Action::GrowUp => Some(Shortcut::ResizePane {
                side: Direction::Up,
                growth: Growth::Grow,
            }),
            Action::GrowRight => Some(Shortcut::ResizePane {
                side: Direction::Right,
                growth: Growth::Grow,
            }),
            Action::ShrinkLeft => Some(Shortcut::ResizePane {
                side: Direction::Left,
                growth: Growth::Shrink,
            }),
            Action::ShrinkDown => Some(Shortcut::ResizePane {
                side: Direction::Down,
                growth: Growth::Shrink,
            }),
            Action::ShrinkUp => Some(Shortcut::ResizePane {
                side: Direction::Up,
                growth: Growth::Shrink,
            }),
            Action::ShrinkRight => Some(Shortcut::ResizePane {
                side: Direction::Right,
                growth: Growth::Shrink,
            }),
            Action::WidenSidebar => Some(Shortcut::WidenSidebar),
            Action::NarrowSidebar => Some(Shortcut::NarrowSidebar),
            Action::FilterProject => Some(Shortcut::FilterProject),
            _ => None,
        }
    }

    #[must_use]
    pub const fn skill(self) -> Option<NameRef<'static>> {
        match self {
            Action::Review => Some(REVIEW),
            Action::IllegalStates => {
                Some(NameRef::from_static("make-illegal-states-unrepresentable"))
            }
            Action::TigerStyle => Some(NameRef::from_static("tigerstyle")),
            _ => None,
        }
    }

    #[must_use]
    pub const fn sidebar_key(self) -> Option<char> {
        match Command::of(self) {
            Some(command) => Some(command.key()),
            None => None,
        }
    }

    pub fn pasted() -> impl Iterator<Item = (Action, char)> {
        Action::ALL
            .into_iter()
            .filter_map(|action| match action.placement() {
                Placement::Pasted(key) => Some((action, key)),
                Placement::Leaf { .. }
                | Placement::Sub { .. }
                | Placement::Sidebar(_)
                | Placement::Scoped(_) => None,
            })
    }

    pub fn anywhere() -> impl Iterator<Item = (Action, Chord)> {
        Action::ALL.into_iter().filter_map(|action| {
            let spec = action.chord_spec()?;
            matches!(spec.scope, ChordScope::Anywhere).then_some((action, spec.chord))
        })
    }
}

const fn chord_code_supported(code: KeyCode) -> bool {
    matches!(
        code,
        KeyCode::Char(_) | KeyCode::Enter | KeyCode::Esc | KeyCode::Tab | KeyCode::Backspace
    )
}

const fn chord_eq(a: Chord, b: Chord) -> bool {
    assert!(
        chord_code_supported(a.0),
        "global chord key code is supported by chord_eq"
    );
    assert!(
        chord_code_supported(b.0),
        "global chord key code is supported by chord_eq"
    );
    let code_eq = match (a.0, b.0) {
        (KeyCode::Char(ca), KeyCode::Char(cb)) => ca == cb,
        (KeyCode::Enter, KeyCode::Enter)
        | (KeyCode::Esc, KeyCode::Esc)
        | (KeyCode::Tab, KeyCode::Tab)
        | (KeyCode::Backspace, KeyCode::Backspace) => true,
        _ => false,
    };
    code_eq && a.1.bits() == b.1.bits()
}

const fn str_eq(a: &str, b: &str) -> bool {
    let (a, b) = (a.as_bytes(), b.as_bytes());
    if a.len() != b.len() {
        return false;
    }
    let mut at = 0;
    while at < a.len() {
        if a[at] != b[at] {
            return false;
        }
        at += 1;
    }
    true
}

const fn pasted_key(key: char) -> bool {
    let mut at = 0;
    while at < Pasted::ALL.len() {
        if Pasted::ALL[at].key() == key {
            return true;
        }
        at += 1;
    }
    false
}

const _: () = {
    let mut i = 0;
    while i < Domain::ALL.len() {
        let mut j = i + 1;
        while j < Domain::ALL.len() {
            assert!(
                Domain::ALL[i].key() != Domain::ALL[j].key(),
                "every top-level domain command has a unique root key"
            );
            j += 1;
        }
        i += 1;
    }

    let mut d = 0;
    while d < Domain::ALL.len() {
        let domain = Domain::ALL[d];
        let mut leaves = 0usize;
        let mut subs = 0usize;
        let mut a = 0;
        while a < Action::ALL.len() {
            let action = Action::ALL[a];
            match action.placement() {
                Placement::Leaf { domain: own, .. } if own as u8 == domain as u8 => {
                    leaves += 1;
                }
                Placement::Sub {
                    domain: own, key, ..
                } if own as u8 == domain as u8 => {
                    subs += 1;
                    let mut b = a + 1;
                    while b < Action::ALL.len() {
                        if let Placement::Sub {
                            domain: other_domain,
                            key: other_key,
                            ..
                        } = Action::ALL[b].placement()
                            && other_domain as u8 == domain as u8
                        {
                            assert!(
                                key != other_key,
                                "sub-action keys within a domain command are unique"
                            );
                        }
                        b += 1;
                    }
                }
                _ => {}
            }
            a += 1;
        }
        match domain.kind() {
            DomainKind::Leaf { action, summary } => {
                assert!(leaves == 1, "a leaf domain has exactly one leaf action");
                assert!(subs == 0, "a leaf domain has no sub-actions");
                assert!(
                    matches!(
                        action.placement(),
                        Placement::Leaf { domain: own, .. } if own as u8 == domain as u8
                    ),
                    "a leaf domain names its own leaf action"
                );
                assert!(!summary.is_empty(), "a leaf domain has a non-empty summary");
            }
            DomainKind::Group => {
                assert!(leaves == 0, "a group domain has no leaf action");
                assert!(subs > 0, "a group domain has at least one sub-action");
            }
        }
        d += 1;
    }

    let mut a = 0;
    while a < Action::ALL.len() {
        let action = Action::ALL[a];
        if let Placement::Sidebar(command) = action.placement() {
            let Some(mapped) = Command::of(action) else {
                panic!("a sidebar-only action maps to its Command");
            };
            assert!(
                mapped as u8 == command as u8,
                "a sidebar-only action maps to the same Command"
            );
        }
        if let Some(command) = Command::of(action) {
            assert!(
                str_eq(action.name(), command.name()),
                "every action mapped to a Command shares its name"
            );
        }
        if let Placement::Pasted(key) = action.placement() {
            assert!(pasted_key(key), "a pasted action uses a Pasted key");
        }
        if action.shortcut().is_none() && action.domain().is_some() {
            assert!(
                action.chord_spec().is_none(),
                "every domain action with a chord has a Shortcut variant"
            );
        }
        if let Some(ChordSpec { chord, scope }) = action.chord_spec() {
            assert!(
                chord_code_supported(chord.0),
                "every scoped chord uses a KeyCode variant compared by chord_eq"
            );
            if matches!(scope, ChordScope::Anywhere) {
                assert!(
                    chord.1.contains(KeyModifiers::SUPER),
                    "every Anywhere chord requires the Super modifier"
                );
            }
            let mut b = a + 1;
            while b < Action::ALL.len() {
                if let Some(other) = Action::ALL[b].chord() {
                    assert!(!chord_eq(chord, other), "chords are unique");
                }
                b += 1;
            }
        }
        a += 1;
    }

    let mut c = 0;
    while c < Command::ALL.len() {
        let command = Command::ALL[c];
        assert!(!command.name().is_empty(), "every Command has a name");
        let mut d = c + 1;
        while d < Command::ALL.len() {
            assert!(
                command.key() != Command::ALL[d].key(),
                "sidebar command keys are unique"
            );
            d += 1;
        }
        let mut mapped = false;
        let mut a = 0;
        while a < Action::ALL.len() {
            if let Some(of) = Command::of(Action::ALL[a])
                && of as u8 == command as u8
            {
                mapped = true;
            }
            a += 1;
        }
        assert!(mapped, "every Command is backed by at least one Action");
        c += 1;
    }

    let mut p = 0;
    while p < Pasted::ALL.len() {
        let pasted = Pasted::ALL[p];
        let keyed =
            matches!(pasted.action().placement(), Placement::Pasted(key) if key == pasted.key());
        assert!(keyed, "a Pasted's action is keyed as it");
        let mut q = p + 1;
        while q < Pasted::ALL.len() {
            assert!(
                pasted.key() != Pasted::ALL[q].key(),
                "pasted action keys are unique"
            );
            q += 1;
        }
        p += 1;
    }
};

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn each_flow_control_has_one_action() {
        for control in FlowControl::ALL {
            let actions = Action::ALL
                .into_iter()
                .filter(|action| action.flow_control() == Some(control));
            assert_eq!(actions.count(), 1, "{control:?}");
        }
    }

    #[test]
    fn eighteen_domain_commands_have_exact_root_keys() {
        let keys: Vec<char> = Domain::ALL.into_iter().map(Domain::key).collect();
        assert_eq!(
            keys,
            [
                't', 'w', 'p', 's', 'r', 'a', 'k', 'i', 'c', 'b', 'm', 'f', 'u', 'g', 'v', 'l',
                'n', 'q'
            ]
        );
    }

    #[test]
    fn agent_launching_domains_match_spec() {
        let launching: Vec<Domain> = Domain::ALL
            .into_iter()
            .filter(|domain| domain.launches_agent())
            .collect();
        assert_eq!(
            launching,
            [Domain::Ship, Domain::Review, Domain::Issue, Domain::Agent]
        );
    }

    #[test]
    fn a_skill_s_action_is_named_as_its_slash_command() {
        for action in Action::ALL {
            if let Some(skill) = action.skill() {
                assert_eq!(action.name(), format!("/{skill}"), "{action:?}");
            }
        }
    }

    #[test]
    fn keywords_add_words_the_name_has_not() {
        for action in Action::ALL {
            let Spec { name, keywords, .. } = action.spec();
            assert!(!keywords.is_empty(), "{action:?}");
            let named: Vec<String> = name
                .split([' ', '/', '-', '(', ')', '…'])
                .filter(|word| !word.is_empty())
                .map(str::to_lowercase)
                .collect();
            for keyword in keywords {
                assert!(
                    !named.contains(&(*keyword).to_owned()),
                    "{action:?} has {keyword}"
                );
            }
        }
    }

    #[test]
    fn revive_shortcut_matches_super_shift_t_variants() {
        let super_shift = KeyModifiers::SUPER | KeyModifiers::SHIFT;
        assert!(revives(REVIVE));
        assert!(revives((KeyCode::Char('t'), super_shift)));
        assert!(revives((KeyCode::Char('T'), super_shift)));
        assert!(revives((KeyCode::Char('T'), KeyModifiers::SUPER)));
        for other in [
            (KeyCode::Char('t'), KeyModifiers::SUPER),
            (
                KeyCode::Char('t'),
                KeyModifiers::CONTROL | KeyModifiers::SHIFT,
            ),
            (KeyCode::Char('T'), KeyModifiers::SHIFT),
            (
                KeyCode::Char('t'),
                KeyModifiers::SUPER | KeyModifiers::ALT | KeyModifiers::SHIFT,
            ),
            (KeyCode::Char('w'), super_shift),
        ] {
            assert!(!revives(other), "{other:?}");
        }
    }
}

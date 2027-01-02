use std::borrow::Cow;
use std::collections::BTreeSet;
use std::fmt;
use std::num::{NonZeroU32, NonZeroU64, NonZeroUsize};
use std::ptr;
use std::sync::Arc;
use std::time::SystemTime;

use crossterm::event::{KeyCode, KeyEvent, KeyEventKind, KeyModifiers};
use lune_domain::agent::{
    Effort, FlowHarness, LaunchOptions, MODEL_BYTES_MAX, ModelName, PermissionMode,
};
use lune_domain::flows::{
    AskedTerms, FlowControl, FlowMode, MoveTo, ReviewSkills, ShipReviewSkills, StartLandHold,
    TACKLE,
};
use lune_domain::mux::TerminalKey;
use lune_domain::names::SessionName;
use lune_domain::projects::{
    self, Argv, Arranged, CloseTarget, Dir, Grouped, Opens, ProjectId, ViewId, WorktreeId,
};
use lune_domain::rows::{FlowRow, NonTerminalKind};
use lune_protocol::github::{self, GitHubIssuePage, GitHubPullPage, Issue, PullRequest, State};
use lune_protocol::said::Said;
use lune_protocol::shell::Ending;
use luned::keys::SingleKeyShortcuts;
use luned::links::Branch;
use luned::prunes;
use luned::rebases::{self, Came, Rebased, Unrebased};
use luned::{Destination, Towards};
use ratatui::buffer::Buffer;
use ratatui::layout::Rect;
use ratatui::style::{Color, Modifier, Style};
use ratatui::symbols::border;
use ratatui::text::{Line, Span};
use unicode_width::UnicodeWidthStr;

use crate::actions::{self, Action, ChordScope, Command, Domain, Pasted, Placement, Shortcut};
use crate::agents::{self, Harness, LaunchChoices, Picked};
use crate::alerts::MuteState;
use crate::cadence::Cadence;
use crate::checks::{self, Failing, PullPage};
use crate::close::{Act, Plan, Scope};
use crate::diff_panel::{DiffPanelCommand, DiffPanelContext};
use crate::file_view::{FileCommand, FilePaneContext};
use crate::flash;
use crate::flow::FlowStart;
use crate::flow_board::BoardTab;
use crate::flow_moves::FlowMove;
use crate::flow_pick::{ActiveFlow, FlowPick, HoldChange, Waits};
use crate::fuzzy::SingleLine;
use crate::icons;
use crate::issue::Repository;
use crate::log_window::LogCommand;
use crate::machines::Machine;
use crate::moonlight;
use crate::mutes::Within;
use crate::notices::Fading;
use crate::printed::{self, Printed};
use crate::prune;
use crate::pull::{At, Found, Kind, Linear, Link, PageLink, Readied, Ready, Wanted, Work};
use crate::rebase;
use crate::review::{ReviewCommand, ReviewDiffCommand, ReviewDiffContext, ReviewFindingsContext};
use crate::sections::{
    CLEAR_LEFT_ORDERS, HIDE_REVIEW, OvernightOrderEntry, Relation, Section, Showing,
    TOGGLE_HIDDEN_REVIEWS,
};
#[cfg(test)]
use crate::sidebar::ViewPlace;
use crate::sidebar::{
    self, ACCENT, Listed, Mark, NAME, Place, ProjectRow, Rest, SpinnerFrame, TAG, ViewKey,
    WorktreePlace,
};
use crate::skills::{self, Listing, Name, NameRef, Search};
use crate::spots::{Drawn, Spots};
use crate::statusbar::ForeignSize;
use crate::sweep::Join;
use crate::talk;
use crate::viewed::{Placing, ScrollbackCommand, ScrollbackContext};
use crate::voiced;

pub const ALL_KEYS: char = '?';
const ALL_KEYS_DOES: &str = "All keys";
pub const SIDEBAR_MENU: char = ' ';

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct GraphicChar(char);

impl GraphicChar {
    #[must_use]
    pub const fn new(c: char) -> Option<Self> {
        if c.is_ascii_graphic() {
            Some(GraphicChar(c))
        } else {
            None
        }
    }

    #[must_use]
    pub const fn from_static(c: char) -> Self {
        let Some(graphic) = Self::new(c) else {
            assert!(c.is_ascii_graphic(), "a key label char is graphic ASCII");
            unreachable!()
        };
        graphic
    }

    #[must_use]
    pub const fn get(self) -> char {
        self.0
    }
}

impl std::fmt::Display for GraphicChar {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        std::fmt::Display::fmt(&self.0, f)
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum SidebarChord {
    Go,
    Fold,
    Close,
    Yank,
}

impl SidebarChord {
    pub const ALL: [SidebarChord; 4] = [
        SidebarChord::Go,
        SidebarChord::Fold,
        SidebarChord::Close,
        SidebarChord::Yank,
    ];

    #[must_use]
    pub const fn lead(self) -> GraphicChar {
        match self {
            SidebarChord::Go => GraphicChar::from_static('g'),
            SidebarChord::Fold => GraphicChar::from_static('z'),
            SidebarChord::Close => GraphicChar::from_static('d'),
            SidebarChord::Yank => GraphicChar::from_static('y'),
        }
    }

    #[must_use]
    pub const fn follow(self) -> GraphicChar {
        match self {
            SidebarChord::Go => GraphicChar::from_static('g'),
            SidebarChord::Fold => GraphicChar::from_static('a'),
            SidebarChord::Close => GraphicChar::from_static('d'),
            SidebarChord::Yank => GraphicChar::from_static('y'),
        }
    }

    #[must_use]
    pub const fn label(self) -> Label {
        Label::Chord(self.lead(), self.follow())
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Label {
    Key(KeyCode, KeyModifiers),
    Two(GraphicChar, GraphicChar),
    Chord(GraphicChar, GraphicChar),
    Pair((KeyCode, KeyModifiers), (KeyCode, KeyModifiers)),
}

impl Label {
    pub const fn char(c: char) -> Label {
        Label::Key(KeyCode::Char(c), KeyModifiers::NONE)
    }

    pub const fn code(code: KeyCode) -> Label {
        Label::Key(code, KeyModifiers::NONE)
    }

    pub const fn chord(lead: char, follow: char) -> Label {
        Label::Chord(
            GraphicChar::from_static(lead),
            GraphicChar::from_static(follow),
        )
    }

    pub const fn two(first: char, second: char) -> Label {
        Label::Two(
            GraphicChar::from_static(first),
            GraphicChar::from_static(second),
        )
    }

    pub const fn pair(first: (KeyCode, KeyModifiers), second: (KeyCode, KeyModifiers)) -> Label {
        assert!(
            !matches!(first.0, KeyCode::Modifier(_)),
            "label pair keys are not bare modifiers"
        );
        assert!(
            !matches!(second.0, KeyCode::Modifier(_)),
            "label pair keys are not bare modifiers"
        );
        assert!(
            !matches!(first, (KeyCode::Char(_), KeyModifiers::NONE)),
            "unmodified character key pairs use Label::two"
        );
        assert!(
            !matches!(second, (KeyCode::Char(_), KeyModifiers::NONE)),
            "unmodified character key pairs use Label::two"
        );
        Label::Pair(first, second)
    }

    fn pressed(self) -> Option<KeyEvent> {
        match self {
            Label::Key(code, modifiers) => Some(KeyEvent::new(code, modifiers)),
            Label::Two(..) | Label::Chord(..) | Label::Pair(..) => None,
        }
    }
}

impl std::fmt::Display for Label {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        let (code, modifiers) = match *self {
            Label::Two(first, second) | Label::Chord(first, second) => {
                return write!(f, "{first} {second}");
            }
            Label::Pair((first_code, first_modifiers), (second_code, second_modifiers)) => {
                return write!(
                    f,
                    "{} / {}",
                    Label::Key(first_code, first_modifiers),
                    Label::Key(second_code, second_modifiers)
                );
            }
            Label::Key(code, modifiers) => (code, modifiers),
        };
        let held = [
            (KeyModifiers::CONTROL, "Ctrl"),
            (KeyModifiers::ALT, "Alt"),
            (KeyModifiers::SHIFT, "Shift"),
            (KeyModifiers::SUPER, "Super"),
        ];
        for (modifier, name) in held {
            if modifiers.contains(modifier) {
                write!(f, "{name} ")?;
            }
        }
        match code {
            KeyCode::Char(' ') => f.write_str("Space"),
            KeyCode::Char(c) => write!(f, "{c}"),
            KeyCode::Enter => f.write_str("Enter"),
            KeyCode::Esc => f.write_str("Esc"),
            KeyCode::Tab => f.write_str("Tab"),
            KeyCode::BackTab => f.write_str("Shift Tab"),
            KeyCode::PageUp => f.write_str("PgUp"),
            KeyCode::PageDown => f.write_str("PgDn"),
            KeyCode::Backspace => f.write_str("BS"),
            other => write!(f, "{other:?}"),
        }
    }
}

pub(crate) const MOVES: [(Label, &str); 14] = [
    (Label::two('j', 'k'), "Next row, row before"),
    (SidebarChord::Go.label(), "First row"),
    (
        SidebarChord::Close.label(),
        "Close the view, worktree or project",
    ),
    (
        SidebarChord::Yank.label(),
        "Yank the row's PR or issue link",
    ),
    (Label::char('G'), "Last row"),
    (
        Label::char(flash::KEY),
        "Flash jump (Normal; Shift for Insert)",
    ),
    (Label::two('h', 'l'), "Fold, unfold"),
    (SidebarChord::Fold.label(), "Fold or unfold"),
    (Label::two('J', 'K'), "Move what v holds"),
    (Label::code(KeyCode::Enter), "Show and enter Insert"),
    (Label::two('i', 'a'), "Show and enter Insert"),
    (Label::char(SIDEBAR_MENU), "Commands"),
    (Label::char(ALL_KEYS), "All keys"),
    (Label::code(KeyCode::Esc), "Cancel pending"),
];

pub(crate) const SECTION_KEYS: [(Label, &str); 9] = [
    (
        Label::char(FILTER_PROJECT),
        "Filter by project or clear filter",
    ),
    (Label::char(Section::Work.key()), "Work"),
    (Label::char(Section::Flows.key()), "Flows"),
    (Label::char(Section::Reviews.key()), "Reviews"),
    (Label::char(Section::Dashboard.key()), "Dashboard"),
    (Label::char(Section::Orchestrators.key()), "Orchestrators"),
    (Label::char(Section::Inbox.key()), "Inbox"),
    (Label::code(KeyCode::Tab), "Next section"),
    (Label::code(KeyCode::BackTab), "Section before"),
];

pub(crate) const FLOWS_SECTION_KEYS: [(Label, &str); 2] = [
    (
        Label::char(Command::Reorder.key()),
        "Hold a flow of Up next",
    ),
    (Label::two('J', 'K'), "Start it later, sooner"),
];

pub(crate) const OVERNIGHT_KEYS: [(Label, &str); 3] = [
    (Label::code(KeyCode::Delete), "Remove order (Flows)"),
    (Label::code(KeyCode::Backspace), "Remove order (Flows)"),
    (
        Label::char(CLEAR_LEFT_ORDERS),
        "Clear orders that need you (Flows)",
    ),
];

pub(crate) const REVIEWS_SECTION_KEYS: [(Label, &str); 2] = [
    (Label::char(HIDE_REVIEW), "Hide or unhide review (Reviews)"),
    (
        Label::char(TOGGLE_HIDDEN_REVIEWS),
        "Show or hide hidden reviews (Reviews)",
    ),
];

pub(crate) const INBOX_SECTION_KEYS: [(Label, &str); 4] = [
    (
        Label::char(crate::inbox::RESOLVE_NEED),
        "Mark need done (Inbox)",
    ),
    (Label::char(crate::inbox::REFRESH), "Refresh feed (Inbox)"),
    (
        Label::char(crate::inbox::TOGGLE_ACTIVITY),
        "Toggle Activity feed (Inbox)",
    ),
    (
        Label::char(crate::inbox::CYCLE_FILTER),
        "Cycle Activity filter (Inbox)",
    ),
];

pub(crate) const MENU_MOVES: [(Label, &str); 3] = [
    (Label::code(KeyCode::Tab), "use another agent"),
    (Label::code(KeyCode::Backspace), "back a group"),
    (Label::code(KeyCode::Esc), "close"),
];

pub(crate) const VISUAL_KEYS: [(Label, &str); 17] = [
    (Label::two('h', 'l'), "Cursor left, right (Normal, Visual)"),
    (Label::two('j', 'k'), "Cursor down, up (Normal, Visual)"),
    (Label::two('w', 'b'), "Next, previous word"),
    (
        Label::Key(KeyCode::Char('u'), KeyModifiers::CONTROL),
        "Half-page up",
    ),
    (
        Label::Key(KeyCode::Char('d'), KeyModifiers::CONTROL),
        "Half-page down",
    ),
    (SidebarChord::Go.label(), "Top of scrollback"),
    (Label::char('G'), "Bottom of scrollback"),
    (Label::char('/'), "Search scrollback"),
    (Label::char('n'), "Next search match"),
    (Label::char('N'), "Previous search match"),
    (Label::char('v'), "Visual select by character"),
    (Label::char('V'), "Visual select by line"),
    (Label::char('y'), "Copy selection (OSC52) to Normal"),
    (
        Label::char(crate::visual::TEXT_FLASH_KEY),
        "Text flash on screen (Normal, Visual)",
    ),
    (Label::chord('g', 't'), "Next tab (Normal)"),
    (Label::chord('g', 'T'), "Tab before (Normal)"),
    (Label::code(KeyCode::Esc), "Leave Visual / cancel"),
];

pub(crate) const REVIEW_KEYS: [(Label, &str); 13] = [
    (Label::two(')', '('), "Next, previous finding"),
    (Label::char('F'), "Findings view"),
    (Label::char('i'), "Edit note / draft (multi-line)"),
    (Label::char('x'), "Pick / unpick finding"),
    (Label::char('a'), "Act on picked (fix / post)"),
    (Label::two(']', '['), "Next, previous hunk"),
    (Label::two('}', '{'), "Next, previous file"),
    (Label::char('s'), "Toggle split / unified"),
    (Label::char('f'), "Toggle files tree"),
    (Label::char('m'), "Mark file viewed"),
    (Label::char('v'), "Select diff lines"),
    (Label::char('e'), "Explain selected lines"),
    (Label::char('?'), "Ask about selected lines"),
];

pub(crate) const FILE_KEYS: [(Label, &str); 8] = [
    (Label::two('j', 'k'), "Next line, line before"),
    (
        Label::Key(KeyCode::Char('d'), KeyModifiers::CONTROL),
        "Half a page down",
    ),
    (
        Label::Key(KeyCode::Char('u'), KeyModifiers::CONTROL),
        "Half a page up",
    ),
    (Label::two('g', 'G'), "First, last line"),
    (Label::char('/'), "Search the file"),
    (Label::two('n', 'N'), "Next match, match before"),
    (Label::code(KeyCode::Esc), "Clear the search"),
    (Label::char('e'), "Edit at this line in $EDITOR"),
];

pub(crate) const DASHBOARD_KEYS: [(Label, &str); 10] = [
    (Label::code(KeyCode::Tab), "Next section"),
    (Label::code(KeyCode::BackTab), "Section before"),
    (Label::two('j', 'k'), "Next row, row before"),
    (Label::two('g', 'G'), "First, last row"),
    (Label::code(KeyCode::PageUp), "Scroll section up"),
    (Label::code(KeyCode::PageDown), "Scroll section down"),
    (Label::code(KeyCode::Enter), "Open item or unfold"),
    (Label::char('r'), "Resolve open need"),
    (Label::char('p'), "Pause or resume automation"),
    (Label::char('x'), "Run automation now"),
];

pub(crate) const BOARD_KEYS: [(Label, &str); 14] = [
    (Label::code(KeyCode::Tab), "Board or Dependencies"),
    (
        Label::two('h', 'l'),
        "Column before, next column; along a chain",
    ),
    (
        Label::two('j', 'k'),
        "Next card, card before; between chains",
    ),
    (Label::two('g', 'G'), "First, last card"),
    (Label::code(KeyCode::PageUp), "Four cards up"),
    (Label::code(KeyCode::PageDown), "Four cards down"),
    (
        Label::two('J', 'K'),
        "Move the card down, up (Up next, Landing)",
    ),
    (
        Label::Key(KeyCode::Down, KeyModifiers::SHIFT),
        "Move the card down",
    ),
    (
        Label::Key(KeyCode::Up, KeyModifiers::SHIFT),
        "Move the card up",
    ),
    (
        Label::char('a'),
        "Start after: move to another flow, then Enter",
    ),
    (
        Label::char('A'),
        "Land after: move to another flow, then Enter",
    ),
    (Label::code(KeyCode::Esc), "Set no dependency"),
    (Label::char('x'), "Stop waiting on another flow"),
    (
        Label::code(KeyCode::Enter),
        "Go to its worktree, or its PR once done",
    ),
];

pub const TITLE: &str = "lune";
const SEARCH_TITLE: &str = "Skills";
const SSH_TITLE: &str = "ssh";
const WORKTREE_TITLE: &str = "New worktree";
const RENAME_TITLE: &str = "Rename";
const SHIP_PROMPT_TITLE: &str = "Ship prompt";
const SHIP_LINK_TITLE: &str = "Ship from link";
const REVIEW_LINK_TITLE: &str = "Review PR";
const TACKLE_LINK_TITLE: &str = "Tackle link";
const WORKTREE_LINK_TITLE: &str = "Worktree from link";

const NEXT_DOES: [&str; 2] = ["another agent", "another"];

const VIEW_S: &str = ", the terminal's";

const GROUP: &str = "▸";

const GAP: usize = 2;

const SEARCH_ROWS: usize = 8;

pub const TYPED_BYTES_MAX: usize = 16 * 1024;

const _: () = assert!(SEARCH_ROWS > 0);
const _: () = assert!(TYPED_BYTES_MAX > projects::NAME_CHARS_MAX);

const FLOATING: (usize, usize) = (24, 62);

pub const NO_LINK: &str = "no pull request or issue on this row";

const FILTER_PROJECT: char = 'p';

const GO_LEAD: char = SidebarChord::Go.lead().get();
const FOLD_LEAD: char = SidebarChord::Fold.lead().get();
const CLOSE_LEAD: char = SidebarChord::Close.lead().get();
const YANK_LEAD: char = SidebarChord::Yank.lead().get();

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Top {
    Move(isize),
    Last,
    Chord(SidebarChord),
    Flash,
    Shift(isize),
    Fold(bool),
    Insert,
    Menu,
    AllKeys,
    FilterProject,
    Section(Section),
    Command(Command),
}

impl Top {
    const fn moves(key: char) -> Option<Top> {
        if let Some(section) = Section::keyed(key) {
            return Some(Top::Section(section));
        }
        match key {
            FILTER_PROJECT => Some(Top::FilterProject),
            'j' => Some(Top::Move(1)),
            'k' => Some(Top::Move(-1)),
            GO_LEAD => Some(Top::Chord(SidebarChord::Go)),
            CLOSE_LEAD => Some(Top::Chord(SidebarChord::Close)),
            YANK_LEAD => Some(Top::Chord(SidebarChord::Yank)),
            'G' => Some(Top::Last),
            flash::KEY => Some(Top::Flash),
            'J' => Some(Top::Shift(1)),
            'K' => Some(Top::Shift(-1)),
            'h' => Some(Top::Fold(true)),
            'l' => Some(Top::Fold(false)),
            FOLD_LEAD => Some(Top::Chord(SidebarChord::Fold)),
            'i' | 'a' => Some(Top::Insert),
            SIDEBAR_MENU => Some(Top::Menu),
            ALL_KEYS => Some(Top::AllKeys),
            _ => None,
        }
    }

    pub fn of(key: char) -> Option<Top> {
        let command = Command::ALL
            .into_iter()
            .find(|command| command.key() == key);
        Top::moves(key).or_else(|| command.map(Top::Command))
    }
}

const _: () = {
    let mut i = 0;
    while i < Command::ALL.len() {
        assert!(
            Top::moves(Command::ALL[i].key()).is_none(),
            "Top::moves and Command::ALL keys are disjoint"
        );
        i += 1;
    }

    let mut a = 0;
    while a < SidebarChord::ALL.len() {
        let chord = SidebarChord::ALL[a];
        assert!(
            chord.follow().get() != actions::QUIT,
            "a sidebar chord follow key cannot collide with Quit"
        );
        assert!(
            matches!(
                Top::moves(chord.lead().get()),
                Some(Top::Chord(parsed)) if parsed as u8 == chord as u8
            ),
            "every SidebarChord lead parses to its Top::Chord variant"
        );
        let mut b = a + 1;
        while b < SidebarChord::ALL.len() {
            assert!(
                chord.lead().get() != SidebarChord::ALL[b].lead().get(),
                "sidebar chord lead keys are unique"
            );
            b += 1;
        }
        a += 1;
    }
};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Last {
    Fix,
    Explain,
}

impl Last {
    const fn asks(self) -> &'static str {
        match self {
            Last::Fix => "Fix this.",
            Last::Explain => "Explain this.",
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Pull {
    Worktree,
    Agent,
    Review,
    Ship,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Pulls {
    Worktree,
    Agent(Harness, LaunchOptions),
    Review {
        harness: FlowHarness,
        skills: Option<ReviewSkills>,
    },
    Ship {
        harness: FlowHarness,
        skills: ShipReviewSkills,
    },
}

impl Pulls {
    pub fn of(pull: Pull, agent: Harness) -> Result<Pulls, String> {
        match pull {
            Pull::Worktree => Ok(Pulls::Worktree),
            Pull::Agent => Ok(Pulls::Agent(agent, LaunchOptions::default())),
            Pull::Review => FlowHarness::of(agent).map(|harness| Pulls::Review {
                harness,
                skills: None,
            }),
            Pull::Ship => FlowHarness::of(agent).map(|harness| Pulls::Ship {
                harness,
                skills: ShipReviewSkills::Default,
            }),
        }
    }

    #[must_use]
    pub fn ship(harness: FlowHarness, skills: ShipReviewSkills) -> Pulls {
        Pulls::Ship { harness, skills }
    }

    #[must_use]
    pub fn review(harness: FlowHarness, skills: Option<ReviewSkills>) -> Pulls {
        Pulls::Review { harness, skills }
    }

    const fn pull(&self) -> Pull {
        match self {
            Pulls::Worktree => Pull::Worktree,
            Pulls::Agent(_, _) => Pull::Agent,
            Pulls::Review { .. } => Pull::Review,
            Pulls::Ship { .. } => Pull::Ship,
        }
    }

    const fn agent(&self) -> Option<Harness> {
        match self {
            Pulls::Worktree => None,
            Pulls::Agent(agent, _) => Some(*agent),
            Pulls::Review { harness, .. } | Pulls::Ship { harness, .. } => Some(harness.harness()),
        }
    }

    #[must_use]
    pub fn launching(self, choices: &LaunchChoices) -> Pulls {
        match self {
            Pulls::Agent(agent, options) => {
                let options = options.with_defaults(&choices.resolved(agent));
                Pulls::Agent(agent, options)
            }
            Pulls::Worktree | Pulls::Review { .. } | Pulls::Ship { .. } => self,
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Asks {
    Review,
    Tackle,
}

impl Asks {
    fn of(work: &Work) -> Asks {
        match work {
            Work::Link(link) => Asks::of_link(link),
            Work::Linear(_) | Work::File(_) => Asks::Tackle,
        }
    }

    fn of_link(link: &Link) -> Asks {
        match link.kind() {
            Kind::Pull => Asks::Review,
            Kind::Issue => Asks::Tackle,
        }
    }
}

impl Pull {
    pub fn offered(work: &Work) -> [(Pull, Pasted); 3] {
        match Asks::of(work) {
            Asks::Review => [
                (Pull::Review, Pasted::Review),
                (Pull::Ship, Pasted::Ship),
                (Pull::Worktree, Pasted::Worktree),
            ],
            Asks::Tackle => [
                (Pull::Agent, Pasted::Tackle),
                (Pull::Ship, Pasted::Ship),
                (Pull::Worktree, Pasted::Worktree),
            ],
        }
    }

    const fn wanted(self) -> Wanted {
        match self {
            Pull::Review => Wanted::AtHead,
            Pull::Worktree | Pull::Agent | Pull::Ship => Wanted::AsItIs,
        }
    }

    fn launches_agent(work: &Work) -> bool {
        Pull::offered(work)
            .iter()
            .any(|(pull, _)| matches!(pull, Pull::Agent))
    }

    fn pressed(key: &KeyEvent, work: &Work, shortcuts: SingleKeyShortcuts) -> Option<Pull> {
        let PaneKey::Shortcut(c) = PaneKey::of(key, shortcuts) else {
            return None;
        };
        let mut offered = Pull::offered(work).into_iter();
        offered
            .find(|(_, pasted)| pasted.key() == c)
            .map(|(pull, _)| pull)
    }
}

struct SubEntry {
    key: char,
    label: &'static str,
    action: Action,
}

enum RootEntry {
    Group {
        key: char,
        domain: Domain,
        name: &'static str,
        entries: Vec<SubEntry>,
        note: Option<String>,
    },
    Leaf {
        key: char,
        label: &'static str,
        action: Action,
    },
}

impl RootEntry {
    fn key(&self) -> char {
        match self {
            RootEntry::Group { key, .. } | RootEntry::Leaf { key, .. } => *key,
        }
    }
}

fn domain_tree(context: &Context) -> Vec<RootEntry> {
    let mut root = Vec::new();
    for domain in Domain::ALL {
        let fitting = context.fitting_in(domain);
        if fitting.is_empty() {
            continue;
        }
        if let Some(leaf) = domain.direct_leaf(&fitting) {
            root.push(RootEntry::Leaf {
                key: domain.key(),
                label: domain.name(),
                action: leaf.action,
            });
            continue;
        }
        let entries: Vec<SubEntry> = fitting
            .into_iter()
            .map(|action| {
                let key = action
                    .sub_key()
                    .expect("every non-leaf domain action has a sub-key");
                SubEntry {
                    key,
                    label: context.action_label(action),
                    action,
                }
            })
            .collect();
        assert!(!entries.is_empty(), "non-empty domain group has entries");
        let note = (domain == Domain::Ship)
            .then(|| {
                context
                    .worktree_flow()
                    .and_then(|(_, flow)| flow)
                    .and_then(|flow| flow.awaiting_idle.as_deref())
                    .map(|why| format!("Recovery unavailable: {why}"))
            })
            .flatten();
        root.push(RootEntry::Group {
            key: domain.key(),
            domain,
            name: domain.name(),
            entries,
            note,
        });
    }
    root
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Pressed {
    Moved,
    Switched(Harness),
    Act(Action),
    Close,
    Nothing,
}

enum KeysAt {
    Root,
    Domain { index: usize, selected: usize },
}

struct Keys {
    root: Vec<RootEntry>,
    at: KeysAt,
    root_selected: usize,
    navigated: bool,
    agent: Picked,
    launch: LaunchForm,
}

impl Keys {
    fn new(context: &Context, agent: Picked) -> Self {
        Self::with_launch(context, agent, LaunchChoices::default())
    }

    fn with_launch(context: &Context, agent: Picked, launch: LaunchChoices) -> Self {
        Keys {
            root: domain_tree(context),
            at: KeysAt::Root,
            root_selected: 0,
            navigated: false,
            agent,
            launch: LaunchForm::new(launch),
        }
    }

    fn open_group(&self) -> Option<(Domain, &'static str, &[SubEntry], Option<&str>)> {
        let KeysAt::Domain { index, .. } = self.at else {
            return None;
        };
        assert!(index < self.root.len());
        match &self.root[index] {
            RootEntry::Group {
                domain,
                name,
                entries,
                note,
                ..
            } => Some((*domain, *name, entries.as_slice(), note.as_deref())),
            RootEntry::Leaf { .. } => unreachable!("KeysAt::Domain always points to a Group"),
        }
    }

    fn starts(&self) -> bool {
        self.open_group()
            .is_some_and(|(domain, _, _, _)| domain.launches_agent())
    }

    const fn cursor_active(&self, shortcuts: SingleKeyShortcuts) -> bool {
        !matches!(shortcuts, SingleKeyShortcuts::Enabled) || self.navigated
    }

    fn entry_count(&self) -> usize {
        match self.at {
            KeysAt::Root => self.root.len(),
            KeysAt::Domain { index, .. } => {
                assert!(index < self.root.len());
                match &self.root[index] {
                    RootEntry::Group { entries, .. } => entries.len(),
                    RootEntry::Leaf { .. } => {
                        unreachable!("KeysAt::Domain always points to a Group")
                    }
                }
            }
        }
    }

    fn selected(&self) -> Option<usize> {
        let count = self.entry_count();
        if count == 0 {
            return None;
        }
        let selected = match self.at {
            KeysAt::Root => self.root_selected,
            KeysAt::Domain { selected, .. } => selected,
        };
        assert!(selected < count);
        Some(selected)
    }

    fn set_selected(&mut self, index: usize) {
        assert!(index < self.entry_count());
        match &mut self.at {
            KeysAt::Root => self.root_selected = index,
            KeysAt::Domain { selected, .. } => *selected = index,
        }
        self.navigated = true;
    }

    fn enter_group(&mut self, index: usize) {
        assert!(index < self.root.len());
        assert!(matches!(self.root[index], RootEntry::Group { .. }));
        self.root_selected = index;
        self.at = KeysAt::Domain { index, selected: 0 };
    }

    fn activate_selected(&mut self) -> Pressed {
        let Some(selected) = self.selected() else {
            return Pressed::Nothing;
        };
        match self.at {
            KeysAt::Root => match &self.root[selected] {
                RootEntry::Leaf { action, .. } => Pressed::Act(*action),
                RootEntry::Group { .. } => {
                    self.enter_group(selected);
                    Pressed::Moved
                }
            },
            KeysAt::Domain { index, .. } => {
                assert!(index < self.root.len());
                let RootEntry::Group { entries, .. } = &self.root[index] else {
                    unreachable!("KeysAt::Domain always points to a Group");
                };
                assert!(selected < entries.len());
                Pressed::Act(entries[selected].action)
            }
        }
    }

    fn key(&mut self, key: &KeyEvent, shortcuts: SingleKeyShortcuts) -> Pressed {
        if closes(key) {
            return Pressed::Close;
        }
        let cursor_active = self.cursor_active(shortcuts);
        if cursor_active && is_activate_key(key) {
            return self.activate_selected();
        }
        match PaneKey::of(key, shortcuts) {
            PaneKey::Bare(KeyCode::Tab) if self.starts() => {
                self.agent = self.agent.next();
                Pressed::Switched(self.agent.harness())
            }
            PaneKey::Bare(KeyCode::Backspace) => match self.at {
                KeysAt::Domain { .. } => {
                    self.at = KeysAt::Root;
                    Pressed::Moved
                }
                KeysAt::Root => Pressed::Close,
            },
            PaneKey::Bare(KeyCode::Down) => {
                let count = self.entry_count();
                let Some(current) = self.selected() else {
                    return Pressed::Nothing;
                };
                let next = if cursor_active {
                    step_index(current, count, true)
                } else {
                    0
                };
                self.set_selected(next);
                Pressed::Moved
            }
            PaneKey::Bare(KeyCode::Up) => {
                let count = self.entry_count();
                let Some(current) = self.selected() else {
                    return Pressed::Nothing;
                };
                let next = if cursor_active {
                    step_index(current, count, false)
                } else {
                    count - 1
                };
                self.set_selected(next);
                Pressed::Moved
            }
            PaneKey::Bare(KeyCode::Home) => {
                if self.entry_count() == 0 {
                    return Pressed::Nothing;
                }
                self.set_selected(0);
                Pressed::Moved
            }
            PaneKey::Bare(KeyCode::End) => {
                let count = self.entry_count();
                if count == 0 {
                    return Pressed::Nothing;
                }
                self.set_selected(count - 1);
                Pressed::Moved
            }
            PaneKey::Shortcut(c) => self.press_shortcut(c, shortcuts),
            _ => Pressed::Nothing,
        }
    }

    fn press_shortcut(&mut self, key: char, shortcuts: SingleKeyShortcuts) -> Pressed {
        let direct = self.press(key);
        if direct != Pressed::Nothing || shortcuts != SingleKeyShortcuts::Alt {
            return direct;
        }
        let alternate = alt_char(&PANE_ALT_REMAPS, key);
        if alternate == key {
            return Pressed::Nothing;
        }
        self.press(alternate)
    }

    fn press(&mut self, key: char) -> Pressed {
        match self.at {
            KeysAt::Root => {
                let Some(at) = self.root.iter().position(|entry| entry.key() == key) else {
                    return Pressed::Nothing;
                };
                match &self.root[at] {
                    RootEntry::Leaf { action, .. } => Pressed::Act(*action),
                    RootEntry::Group { .. } => {
                        self.enter_group(at);
                        Pressed::Moved
                    }
                }
            }
            KeysAt::Domain { index, .. } => {
                assert!(index < self.root.len());
                let RootEntry::Group { entries, .. } = &self.root[index] else {
                    unreachable!("KeysAt::Domain always points to a Group");
                };
                entries
                    .iter()
                    .find(|entry| entry.key == key)
                    .map_or(Pressed::Nothing, |entry| Pressed::Act(entry.action))
            }
        }
    }
}

fn is_enter_press(key: &KeyEvent) -> bool {
    key.kind == KeyEventKind::Press && key.modifiers.is_empty() && key.code == KeyCode::Enter
}

fn is_activate_key(key: &KeyEvent) -> bool {
    key.kind == KeyEventKind::Press
        && key.modifiers.is_empty()
        && matches!(key.code, KeyCode::Enter | KeyCode::Char(' '))
}

const fn step_index(current: usize, len: usize, forward: bool) -> usize {
    assert!(len > 0);
    assert!(current < len);
    let next = if forward {
        (current + 1) % len
    } else if current == 0 {
        len - 1
    } else {
        current - 1
    };
    assert!(next < len);
    next
}

fn alt_key_collides(key: char, all_keys: &[char]) -> bool {
    PANE_ALT_REMAPS
        .iter()
        .any(|&(primary, alternate)| alternate == key && all_keys.contains(&primary))
}

fn menu_key_badges(
    keys: &[char],
    selected: Option<usize>,
    shortcuts: SingleKeyShortcuts,
) -> (Vec<String>, usize) {
    if let Some(index) = selected {
        assert!(index < keys.len());
    }
    let labels: Vec<String> = keys
        .iter()
        .enumerate()
        .map(|(row, &key)| {
            let label = match shortcuts {
                SingleKeyShortcuts::Alt if alt_key_collides(key, keys) => None,
                _ => pane_key_label(key, shortcuts),
            };
            match label {
                Some(label) => label,
                None if selected == Some(row) => GROUP.to_owned(),
                None => String::new(),
            }
        })
        .collect();
    let column = labels
        .iter()
        .map(|label| label.width())
        .max()
        .unwrap_or(1)
        .max(1);
    assert_eq!(labels.len(), keys.len());
    assert!(column >= 1);
    (labels, column)
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct BareKey {
    code: KeyCode,
    kind: KeyEventKind,
}

pub(crate) fn shortcut_modifiers(mode: SingleKeyShortcuts) -> Option<KeyModifiers> {
    match mode {
        SingleKeyShortcuts::Enabled => Some(KeyModifiers::NONE),
        SingleKeyShortcuts::Disabled => None,
        SingleKeyShortcuts::Alt => Some(KeyModifiers::ALT),
    }
}

const ALT_REMAPS: [(char, char); 3] = [
    (FILTER_PROJECT, 'f'),
    (Command::Unread.key(), 'm'),
    (crate::inbox::REFRESH, 'R'),
];

const PANE_ALT_REMAPS: [(char, char); 3] = [('p', 'o'), ('r', 'R'), ('u', 'z')];

fn alt_char(remaps: &[(char, char)], plain: char) -> char {
    remaps
        .iter()
        .find_map(|&(from, to)| (from == plain).then_some(to))
        .unwrap_or(plain)
}

fn plain_char(remaps: &[(char, char)], pressed: char) -> Option<char> {
    if remaps.iter().any(|&(plain, _)| plain == pressed) {
        return None;
    }
    let remapped = remaps
        .iter()
        .find_map(|&(plain, alternate)| (alternate == pressed).then_some(plain));
    Some(remapped.unwrap_or(pressed))
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum PaneKey {
    Shortcut(char),
    Ctrl(char),
    Bare(KeyCode),
    Other,
}

impl PaneKey {
    pub(crate) fn of(key: &KeyEvent, mode: SingleKeyShortcuts) -> PaneKey {
        if key.kind == KeyEventKind::Release {
            return PaneKey::Other;
        }
        match key.code {
            KeyCode::Char(c) if key.modifiers == KeyModifiers::CONTROL => PaneKey::Ctrl(c),
            KeyCode::Char(c) => {
                shortcut_char(c, key.modifiers, mode).map_or(PaneKey::Other, PaneKey::Shortcut)
            }
            KeyCode::Tab | KeyCode::BackTab if key.modifiers == KeyModifiers::SHIFT => {
                PaneKey::Bare(KeyCode::BackTab)
            }
            code if key.modifiers.is_empty() => PaneKey::Bare(code),
            _ => PaneKey::Other,
        }
    }
}

fn shortcut_char(
    character: char,
    modifiers: KeyModifiers,
    mode: SingleKeyShortcuts,
) -> Option<char> {
    let held = if character.is_ascii_lowercase() {
        modifiers
    } else {
        modifiers.difference(KeyModifiers::SHIFT)
    };
    if held != shortcut_modifiers(mode)? {
        return None;
    }
    match mode {
        SingleKeyShortcuts::Alt => plain_char(&PANE_ALT_REMAPS, character),
        SingleKeyShortcuts::Enabled | SingleKeyShortcuts::Disabled => Some(character),
    }
}

pub(crate) fn pane_hint(plain: char, mode: SingleKeyShortcuts) -> Option<Hint> {
    match mode {
        SingleKeyShortcuts::Enabled => Some(Hint::Char(plain)),
        SingleKeyShortcuts::Alt => Some(Hint::Alt(alt_char(&PANE_ALT_REMAPS, plain))),
        SingleKeyShortcuts::Disabled => None,
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum OverlayEsc {
    Closes,
    Reserved,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum OverlayDismiss {
    AnyKey,
    OtherKeys,
    ExceptEsc,
}

impl OverlayDismiss {
    pub(crate) const fn esc(self) -> OverlayEsc {
        match self {
            Self::AnyKey | Self::OtherKeys => OverlayEsc::Closes,
            Self::ExceptEsc => OverlayEsc::Reserved,
        }
    }

    pub(crate) fn dismisses(self, key: &KeyEvent, mode: SingleKeyShortcuts) -> bool {
        overlay_dismisses(key, mode, self.esc())
    }

    pub(crate) const fn hint(self, mode: SingleKeyShortcuts) -> Hint {
        match mode {
            SingleKeyShortcuts::Enabled => match self {
                Self::AnyKey => Hint::AnyKey,
                Self::OtherKeys | Self::ExceptEsc => Hint::AnyOtherKey,
            },
            SingleKeyShortcuts::Alt | SingleKeyShortcuts::Disabled => match self.esc() {
                OverlayEsc::Closes => Hint::Esc,
                OverlayEsc::Reserved => Hint::Enter,
            },
        }
    }
}

pub(crate) fn overlay_dismisses(key: &KeyEvent, mode: SingleKeyShortcuts, esc: OverlayEsc) -> bool {
    if key.kind != KeyEventKind::Press || matches!(key.code, KeyCode::Modifier(_)) {
        return false;
    }
    if closes(key) {
        return esc == OverlayEsc::Closes;
    }
    match mode {
        SingleKeyShortcuts::Enabled => true,
        SingleKeyShortcuts::Alt => {
            matches!(
                (key.code, key.modifiers),
                (KeyCode::Enter | KeyCode::Char(' '), KeyModifiers::NONE)
            ) || matches!(PaneKey::of(key, mode), PaneKey::Shortcut('q'))
        }
        SingleKeyShortcuts::Disabled => matches!(
            (key.code, key.modifiers),
            (KeyCode::Enter | KeyCode::Char(' '), KeyModifiers::NONE)
        ),
    }
}

pub(crate) fn pane_key_label(plain: char, mode: SingleKeyShortcuts) -> Option<String> {
    shortcut_modifiers(mode)?;
    Some(pane_single_key_label(Label::char(plain), mode))
}

pub(crate) fn press_hint(presses: &[(char, &str)], mode: SingleKeyShortcuts) -> String {
    let spelled: Vec<String> = presses
        .iter()
        .filter_map(|(plain, does)| Some(format!("{} {does}", pane_key_label(*plain, mode)?)))
        .collect();
    if spelled.is_empty() {
        String::new()
    } else {
        format!(" — press {}", spelled.join(", "))
    }
}

pub(crate) fn close_chord_label(mode: SingleKeyShortcuts) -> Option<String> {
    shortcut_modifiers(mode)?;
    Some(pane_single_key_label(SidebarChord::Close.label(), mode))
}

pub(crate) fn pane_keys(keys: &str, mode: SingleKeyShortcuts) -> Option<String> {
    if mode == SingleKeyShortcuts::Enabled {
        return Some(keys.to_owned());
    }
    if keys == "dd" {
        return close_chord_label(mode);
    }
    let alternatives: Vec<&str> = if keys == "/" {
        vec![keys]
    } else {
        keys.split('/').collect()
    };
    let mut spelled = Vec::with_capacity(alternatives.len());
    let mut alt_said = false;
    for key in alternatives {
        let mut characters = key.chars();
        let (Some(plain), None) = (characters.next(), characters.next()) else {
            spelled.push(key.to_owned());
            continue;
        };
        if mode == SingleKeyShortcuts::Alt {
            let pressed = alt_char(&PANE_ALT_REMAPS, plain);
            spelled.push(if alt_said {
                pressed.to_string()
            } else {
                format!("Alt {pressed}")
            });
            alt_said = true;
        }
    }
    (!spelled.is_empty()).then(|| spelled.join("/"))
}

pub(crate) fn pane_hints(hints: &'static str, mode: SingleKeyShortcuts) -> Cow<'static, str> {
    if mode == SingleKeyShortcuts::Enabled {
        return Cow::Borrowed(hints);
    }
    let shown: Vec<String> = hints
        .trim()
        .split(" · ")
        .filter_map(|hint| match hint.split_once(' ') {
            Some((keys, does)) => Some(format!("{} {does}", pane_keys(keys, mode)?)),
            None => pane_keys(hint, mode),
        })
        .collect();
    if shown.is_empty() {
        return Cow::Borrowed("");
    }
    let before = if hints.starts_with(' ') { " " } else { "" };
    let after = if hints.ends_with(' ') { " " } else { "" };
    Cow::Owned(format!("{before}{}{after}", shown.join(" · ")))
}

pub(crate) fn space_keys(action: Action) -> String {
    let Placement::Sub { domain, key, .. } = action.placement() else {
        unreachable!("the action is in a Space menu group")
    };
    format!("Space {} {key}", domain.key())
}

#[must_use]
pub fn filter_clear_hint(mode: SingleKeyShortcuts) -> String {
    match mode {
        SingleKeyShortcuts::Enabled => format!("{FILTER_PROJECT} clears"),
        SingleKeyShortcuts::Alt => {
            format!("Alt+{} clears", alt_char(&ALT_REMAPS, FILTER_PROJECT))
        }
        SingleKeyShortcuts::Disabled => {
            format!("{} clears", space_keys(Action::FilterProject))
        }
    }
}

impl BareKey {
    pub(crate) fn shortcut(key: &KeyEvent, mode: SingleKeyShortcuts) -> Option<Self> {
        if matches!(key.code, KeyCode::Modifier(_)) || key.kind == KeyEventKind::Release {
            return None;
        }
        let KeyCode::Char(mut character) = key.code else {
            return Self::parse(key);
        };
        if character == SIDEBAR_MENU {
            return Self::parse(key);
        }
        let modifiers = key.modifiers.difference(KeyModifiers::SHIFT);
        if modifiers != shortcut_modifiers(mode)? {
            return None;
        }
        if mode == SingleKeyShortcuts::Alt {
            character = plain_char(&ALT_REMAPS, character)?;
            if Top::of(character).is_none()
                && character != CLEAR_LEFT_ORDERS
                && character != HIDE_REVIEW
                && character != TOGGLE_HIDDEN_REVIEWS
                && character != crate::inbox::REFRESH
                && character != crate::inbox::TOGGLE_ACTIVITY
                && character != crate::inbox::CYCLE_FILTER
            {
                return None;
            }
        }
        Some(Self {
            code: KeyCode::Char(character),
            kind: key.kind,
        })
    }

    pub(crate) fn is_repeat(self) -> bool {
        self.kind == KeyEventKind::Repeat
    }

    #[must_use]
    pub(crate) const fn parse(key: &KeyEvent) -> Option<Self> {
        if bare(key) {
            Some(BareKey {
                code: key.code,
                kind: key.kind,
            })
        } else {
            None
        }
    }

    #[must_use]
    pub(crate) const fn code(self) -> KeyCode {
        self.code
    }
}

pub(crate) const fn bare(key: &KeyEvent) -> bool {
    key.modifiers.difference(KeyModifiers::SHIFT).is_empty()
}

pub(crate) fn vertical_shift(key: &KeyEvent) -> Option<isize> {
    if key.kind == KeyEventKind::Release {
        return None;
    }
    if !matches!(key.modifiers, KeyModifiers::SHIFT | KeyModifiers::ALT) {
        return None;
    }
    match key.code {
        KeyCode::Up => Some(-1),
        KeyCode::Down => Some(1),
        _ => None,
    }
}

pub fn closes(key: &KeyEvent) -> bool {
    match key.code {
        KeyCode::Char('c') => key.modifiers == KeyModifiers::CONTROL,
        KeyCode::Esc => bare(key),
        _ => false,
    }
}

const SSH_HINT: &str = "what you type ssh to it: a Tailscale name, a Host of your ssh config, or \
                        me@vps";

const UNRENAME_HINT: &str = "its new name; with none, it goes back to the name lune gives it";

const RENAME_HINT: &str = "its new name";

const BRANCH_HINT: &str = "its branch: one git has is checked out, and any other is made from the \
                           default branch";

const SHIP_PROMPT_HINT: &str =
    "what to implement before opening a PR and running the review stages";

const SHIP_LINK_HINT: &str = "an issue or PR link, #issue, or a markdown file path";

const REVIEW_LINK_HINT: &str = "a GitHub pull request link";

const TACKLE_LINK_HINT: &str = "an issue link, #issue, or a markdown file path";

const WORKTREE_LINK_HINT: &str = "an issue or PR link, or #issue";

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum LinkKind {
    Ship,
    Review,
    Tackle,
    Worktree,
}

impl LinkKind {
    const fn title(self) -> &'static str {
        match self {
            LinkKind::Ship => SHIP_LINK_TITLE,
            LinkKind::Review => REVIEW_LINK_TITLE,
            LinkKind::Tackle => TACKLE_LINK_TITLE,
            LinkKind::Worktree => WORKTREE_LINK_TITLE,
        }
    }

    const fn hint(self) -> &'static str {
        match self {
            LinkKind::Ship => SHIP_LINK_HINT,
            LinkKind::Review => REVIEW_LINK_HINT,
            LinkKind::Tackle => TACKLE_LINK_HINT,
            LinkKind::Worktree => WORKTREE_LINK_HINT,
        }
    }

    const fn enter(self) -> &'static str {
        match self {
            LinkKind::Ship => "Ship",
            LinkKind::Review => "Review",
            LinkKind::Tackle => "Tackle",
            LinkKind::Worktree => "Open",
        }
    }

    const fn pull(self) -> Pull {
        match self {
            LinkKind::Ship => Pull::Ship,
            LinkKind::Review => Pull::Review,
            LinkKind::Tackle => Pull::Agent,
            LinkKind::Worktree => Pull::Worktree,
        }
    }

    const fn launches_agent(self) -> bool {
        match self {
            LinkKind::Ship | LinkKind::Review | LinkKind::Tackle => true,
            LinkKind::Worktree => false,
        }
    }

    fn parse(self, typed: &str, from: Option<Dir>) -> Result<PullTarget, String> {
        let trimmed = typed.trim();
        if trimmed.is_empty() {
            return Err(match self {
                LinkKind::Ship => "paste an issue or PR link, #issue, or file path".to_owned(),
                LinkKind::Review => "paste a GitHub pull request link".to_owned(),
                LinkKind::Tackle => "paste an issue link, #issue, or file path".to_owned(),
                LinkKind::Worktree => "paste an issue or PR link, or #issue".to_owned(),
            });
        }
        if let Some(link) = Link::parse(trimmed) {
            return match (self, link.kind()) {
                (LinkKind::Review, Kind::Issue) => {
                    Err("that is an issue link: paste a pull request link".to_owned())
                }
                (LinkKind::Tackle, Kind::Pull) => Err(
                    "that is a pull request link: paste an issue link, #issue, or file path"
                        .to_owned(),
                ),
                _ => Ok(PullTarget::Work(Work::Link(link))),
            };
        }
        if let Some(page) = lune_protocol::linear::LinearIssuePage::parse_link(trimmed) {
            return match self {
                LinkKind::Review => {
                    Err("that is an issue link: paste a pull request link".to_owned())
                }
                LinkKind::Ship | LinkKind::Tackle | LinkKind::Worktree => {
                    let dir = from.ok_or_else(|| {
                        format!(
                            "no repository in context for {page}: select a project or worktree first"
                        )
                    })?;
                    Ok(PullTarget::Work(Work::Linear(Linear::new(page, dir))))
                }
            };
        }
        if let Some(rest) = trimmed.strip_prefix(github::ISSUE_PREFIX) {
            if self == LinkKind::Review {
                return Err("paste a full GitHub pull request link".to_owned());
            }
            let digits = !rest.is_empty() && rest.bytes().all(|byte| byte.is_ascii_digit());
            let number = rest
                .parse::<NonZeroU32>()
                .ok()
                .filter(|_| digits)
                .map(github::IssueNumber::new)
                .ok_or_else(|| format!("{trimmed} is no issue number"))?;
            let dir = from.ok_or_else(|| {
                format!("no repository in context for {trimmed}: paste the full link")
            })?;
            return Ok(PullTarget::Issue { dir, number });
        }
        if self == LinkKind::Review && trimmed.starts_with(github::PULL_PREFIX) {
            return Err("paste a full GitHub pull request link".to_owned());
        }
        if matches!(self, LinkKind::Ship | LinkKind::Tackle)
            && let Some(work) = Work::parse(trimmed, from)
        {
            return Ok(PullTarget::Work(work));
        }
        Err(match self {
            LinkKind::Ship => {
                "not a GitHub or Linear issue link, PR link, #issue, or .md file path".to_owned()
            }
            LinkKind::Review => "not a GitHub pull request link".to_owned(),
            LinkKind::Tackle => {
                "not a GitHub or Linear issue link, #issue, or .md file path".to_owned()
            }
            LinkKind::Worktree => {
                "not a GitHub or Linear issue link, PR link, or #issue".to_owned()
            }
        })
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum PullTarget {
    Work(Work),
    Issue {
        dir: Dir,
        number: github::IssueNumber,
    },
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum WorktreeTarget {
    Project(ProjectRow),
    Folder {
        folder: crate::worktrees::Folder,
        label: String,
    },
}

impl WorktreeTarget {
    #[must_use]
    pub fn aimed(&self) -> ChainTarget {
        match self {
            WorktreeTarget::Project(project) => ChainTarget::Project(project.clone()),
            WorktreeTarget::Folder { label, .. } => ChainTarget::Named(label.clone()),
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
enum Typing {
    Machine,
    Branch(WorktreeTarget),
    Rename(Renames),
    PromoteScratch(Dir),
    FlowPrompt {
        worktree: WorktreeId,
        mode: FlowMode,
    },
    FlowStartPrHeld(FlowPick),
    FlowHold {
        worktree: WorktreeId,
        hint: Cow<'static, str>,
    },
    FlowAfter(FlowPick),
    Link {
        kind: LinkKind,
        project: Option<ProjectId>,
        from: Option<Dir>,
    },
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Renames {
    Terminal(ViewId),
    Worktree(WorktreeId),
    Project(ProjectId),
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Rename {
    Terminal(ViewId, Option<projects::Name>),
    Worktree(WorktreeId, Option<projects::Name>),
    Project(ProjectId, projects::ProjectName),
}

impl Rename {
    #[must_use]
    pub fn noun(&self) -> &'static str {
        match self {
            Rename::Terminal(..) => "terminal",
            Rename::Worktree(..) => "worktree",
            Rename::Project(..) => "project",
        }
    }
}

enum Entered {
    Done(Done),
    Wrong(String),
}

impl Typing {
    fn title(&self) -> &'static str {
        match self {
            Typing::Machine => SSH_TITLE,
            Typing::Branch(_) => WORKTREE_TITLE,
            Typing::Rename(_) => RENAME_TITLE,
            Typing::PromoteScratch(_) => "Make it a project",
            Typing::FlowPrompt { .. } => SHIP_PROMPT_TITLE,
            Typing::FlowStartPrHeld(_) => "Ship PR (held)",
            Typing::FlowHold { .. } => "Hold before land",
            Typing::FlowAfter(pick) => pick.title(),
            Typing::Link { kind, .. } => kind.title(),
        }
    }

    fn hint(&self) -> &str {
        match self {
            Typing::Machine => SSH_HINT,
            Typing::Branch(_) => BRANCH_HINT,
            Typing::Rename(Renames::Terminal(_) | Renames::Worktree(_)) => UNRENAME_HINT,
            Typing::Rename(Renames::Project(_)) => RENAME_HINT,
            Typing::PromoteScratch(_) => "new project name under ~/lune/",
            Typing::FlowPrompt { .. } => SHIP_PROMPT_HINT,
            Typing::FlowHold { hint, .. } => hint,
            Typing::FlowStartPrHeld(_) => {
                "optional hold reason, or pick a flow, #N, or PR link to land after"
            }
            Typing::FlowAfter(pick) => pick.hint(),
            Typing::Link { kind, .. } => kind.hint(),
        }
    }

    fn enter(&self) -> &'static str {
        match self {
            Typing::Machine => "Add",
            Typing::Branch(_) | Typing::PromoteScratch(_) => "Make",
            Typing::Rename(_) => "Rename",
            Typing::FlowPrompt { .. } | Typing::FlowStartPrHeld(_) => "Ship",
            Typing::FlowHold { .. } => "Hold",
            Typing::FlowAfter(_) => "Pick",
            Typing::Link { kind, .. } => kind.enter(),
        }
    }

    fn launches_agent(&self) -> bool {
        match self {
            Typing::FlowPrompt { .. } | Typing::FlowStartPrHeld(_) => true,
            Typing::Link { kind, .. } => kind.launches_agent(),
            Typing::Machine
            | Typing::Branch(_)
            | Typing::Rename(_)
            | Typing::PromoteScratch(_)
            | Typing::FlowHold { .. }
            | Typing::FlowAfter(_) => false,
        }
    }

    fn harness_error(&self, harness: Harness) -> Option<String> {
        match self {
            Typing::FlowPrompt { .. } | Typing::FlowStartPrHeld(_) => {
                FlowHarness::of(harness).err()
            }
            Typing::Link { kind, .. } => Pulls::of(kind.pull(), harness).err(),
            Typing::Machine
            | Typing::Branch(_)
            | Typing::Rename(_)
            | Typing::PromoteScratch(_)
            | Typing::FlowHold { .. }
            | Typing::FlowAfter(_) => None,
        }
    }

    fn typed(self, typed: &str, on: &Machine, harness: Harness) -> Entered {
        let renamed = |rename: Rename| Entered::Done(Done::Rename(on.clone(), rename));
        match self {
            Typing::Machine => match typed.parse::<Destination>() {
                Ok(destination) => Entered::Done(Done::Ssh(destination)),
                Err(why) => Entered::Wrong(format!("not a destination: {why}")),
            },
            Typing::Branch(target) => match Branch::parse(typed) {
                Ok(branch) => Entered::Done(match target {
                    WorktreeTarget::Project(project) => {
                        Done::Worktree(on.clone(), project.id(), branch)
                    }
                    WorktreeTarget::Folder { folder, .. } => {
                        Done::WorktreeAt(on.clone(), folder, branch)
                    }
                }),
                Err(why) => Entered::Wrong(why),
            },
            Typing::Rename(asked) => {
                let rename = match asked {
                    Renames::Terminal(terminal) => named(typed, projects::Name::parse)
                        .map(|name| Rename::Terminal(terminal, name)),
                    Renames::Worktree(worktree) => named(typed, projects::Name::parse)
                        .map(|name| Rename::Worktree(worktree, name)),
                    Renames::Project(project) => {
                        let kept = || "a project keeps a name: type one".to_owned();
                        named(typed, projects::ProjectName::parse)
                            .and_then(|name| name.ok_or_else(kept))
                            .map(|name| Rename::Project(project, name))
                    }
                };
                match rename {
                    Ok(rename) => renamed(rename),
                    Err(why) => Entered::Wrong(why),
                }
            }
            Typing::PromoteScratch(dir) => match luned::repositories::NewFolder::parse(typed) {
                Ok(folder) => Entered::Done(Done::PromoteScratch {
                    on: on.clone(),
                    dir,
                    folder,
                }),
                Err(why) => Entered::Wrong(why),
            },
            Typing::FlowPrompt { worktree, mode } => {
                let prompt = typed.trim();
                if prompt.is_empty() {
                    Entered::Wrong("type a prompt to ship".to_owned())
                } else {
                    match FlowHarness::of(harness) {
                        Ok(harness) => Entered::Done(Done::StartFlow {
                            on: on.clone(),
                            worktree,
                            harness,
                            start: FlowStart::Ship {
                                mode,
                                prompt: Some(prompt.to_owned()),
                                skills: ShipReviewSkills::Default,
                                terms: Box::default(),
                            },
                            go: None,
                        }),
                        Err(why) => Entered::Wrong(why),
                    }
                }
            }
            Typing::FlowStartPrHeld(pick) => {
                let hold = match pick.named(typed) {
                    Some(after) => after.map(StartLandHold::After),
                    None => named(typed, lune_domain::flows::HoldReason::parse)
                        .map(StartLandHold::Manual),
                };
                match hold {
                    Ok(land_hold) => match FlowHarness::of(harness) {
                        Ok(harness) => Entered::Done(Done::StartFlow {
                            on: on.clone(),
                            worktree: pick.worktree(),
                            harness,
                            start: FlowStart::Ship {
                                mode: FlowMode::Unattended,
                                prompt: None,
                                skills: ShipReviewSkills::Default,
                                terms: Box::new(AskedTerms {
                                    land_hold: Some(land_hold),
                                    ..AskedTerms::default()
                                }),
                            },
                            go: None,
                        }),
                        Err(why) => Entered::Wrong(why),
                    },
                    Err(why) => Entered::Wrong(why),
                }
            }
            Typing::FlowHold { worktree, .. } => {
                match named(typed, lune_domain::flows::HoldReason::parse) {
                    Ok(reason) => Entered::Done(Done::SetFlowHold {
                        on: on.clone(),
                        worktree,
                        change: Box::new(HoldChange::Land(Some(StartLandHold::Manual(reason)))),
                    }),
                    Err(why) => Entered::Wrong(why),
                }
            }
            Typing::FlowAfter(pick) => match pick.chosen(typed) {
                Ok(change) => Entered::Done(Done::SetFlowHold {
                    on: on.clone(),
                    worktree: pick.worktree(),
                    change: Box::new(change),
                }),
                Err(why) => Entered::Wrong(why),
            },
            Typing::Link {
                kind,
                project,
                from,
            } => match kind.parse(typed, from) {
                Ok(target) => match Pulls::of(kind.pull(), harness) {
                    Ok(pulls) => Entered::Done(Done::Pull {
                        on: on.clone(),
                        project,
                        target,
                        pulls,
                    }),
                    Err(why) => Entered::Wrong(why),
                },
                Err(why) => Entered::Wrong(why),
            },
        }
    }
}

fn named<N>(typed: &str, parse: fn(&str) -> Result<N, String>) -> Result<Option<N>, String> {
    Some(typed.trim())
        .filter(|name| !name.is_empty())
        .map(parse)
        .transpose()
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Prompt {
    typing: Typing,
    typed: SingleLine<TYPED_BYTES_MAX>,
    wrong: Option<String>,
}

#[derive(Debug, PartialEq, Eq)]
pub enum Prompted {
    Typing(Prompt),
    Switched(Prompt, Harness),
    Back,
    Close,
    Done(Done),
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SkillsChain {
    place: Resolves,
    search: Search,
}

#[derive(Debug, PartialEq, Eq)]
pub enum SkillKeyed {
    Stays(SkillsChain),
    Back,
    Close,
    Done(Done),
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ProjectPurpose {
    NewWorktree,
    FileIssue,
}

#[expect(
    clippy::large_enum_variant,
    reason = "Chain is always held behind Box in ChainOffer"
)]
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Chain {
    Prompt {
        prompt: Prompt,
        on: Machine,
        aimed: ChainTarget,
    },
    PickProject(ProjectPurpose),
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum ChainTarget {
    Palette,
    Project(ProjectRow),
    Worktree { place: WorktreePlace, name: String },
    Named(String),
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct PanelSize {
    pub columns: usize,
    pub rows: usize,
}

#[derive(Debug)]
pub enum Swept {
    Empty(prunes::Plan),
    Confirmable(ConfirmableSweep),
}

#[derive(Debug)]
pub struct ConfirmableSweep {
    dir: Dir,
    plan: prunes::Plan,
    agreed: BTreeSet<prunes::Deleting>,
    count: NonZeroUsize,
}

impl Swept {
    fn from_plan(dir: Dir, plan: prunes::Plan) -> Result<Self, String> {
        if plan.goes.is_empty() {
            return Ok(Swept::Empty(plan));
        }
        let mut folders = BTreeSet::new();
        if !plan.goes.iter().all(|goes| folders.insert(&goes.folder)) {
            return Err("menu: nothing deleted: duplicate worktrees in prune plan".to_owned());
        }
        let agreed = plan.deletes();
        assert_eq!(
            agreed.len(),
            plan.goes.len(),
            "distinct worktree folders produce distinct delete targets"
        );
        let count =
            NonZeroUsize::new(agreed.len()).expect("non-empty prune plan has at least one go");
        Ok(Swept::Confirmable(ConfirmableSweep {
            dir,
            plan,
            agreed,
            count,
        }))
    }

    fn plan(&self) -> &prunes::Plan {
        match self {
            Swept::Empty(plan) => plan,
            Swept::Confirmable(sweep) => &sweep.plan,
        }
    }

    #[must_use]
    pub fn repository_name(&self) -> &str {
        self.plan().repository_name()
    }

    #[must_use]
    pub fn lines(&self, size: PanelSize) -> Vec<Line<'static>> {
        swept_lines(self.plan(), size.columns, size.rows)
    }
}

impl ConfirmableSweep {
    #[must_use]
    pub fn confirm(self) -> StartWait {
        StartWait(StartWaitKind::Pruning {
            dir: self.dir,
            repository: self.plan.repository_name().to_owned(),
            agreed: self.agreed,
            count: self.count,
        })
    }
}

#[derive(Debug)]
pub enum WaitPruned {
    Changed(Swept),
    Done(Done),
    Failed(String),
}

#[derive(Debug, PartialEq, Eq)]
pub struct StartWait(StartWaitKind);

#[derive(Debug, PartialEq, Eq)]
enum StartWaitKind {
    Sweeping {
        dir: Dir,
    },
    Pruning {
        dir: Dir,
        repository: String,
        agreed: BTreeSet<prunes::Deleting>,
        count: NonZeroUsize,
    },
    Reading {
        last: Last,
        beside: Beside,
        terminal: TerminalKey,
        ended: Ended,
    },
    Fetching {
        resolves: Resolves,
        page: PullPage,
    },
    Rebasing {
        resolves: Resolves,
        dir: Dir,
        branch: Said,
    },
    Handoff {
        beside: Beside,
        dir: Dir,
        pr_page: Option<PullPage>,
        harness: Harness,
        options: LaunchOptions,
    },
}

impl StartWait {
    #[must_use]
    pub fn into_parts(self) -> (Wait, WaitingWants) {
        match self.0 {
            StartWaitKind::Sweeping { dir } => (
                Wait(WaitKind::Sweeping { dir: dir.clone() }),
                WaitingWants::Prunes { dir },
            ),
            StartWaitKind::Pruning {
                dir,
                repository,
                agreed,
                count,
            } => (
                Wait(WaitKind::Pruning {
                    dir: dir.clone(),
                    repository,
                    count,
                }),
                WaitingWants::Prune { dir, agreed },
            ),
            StartWaitKind::Reading {
                last,
                beside,
                terminal,
                ended,
            } => {
                let wants = WaitingWants::Printed {
                    session: beside.session.clone(),
                    terminal,
                    ended: ended.clone(),
                };
                (
                    Wait(WaitKind::Reading {
                        last,
                        beside,
                        ended,
                    }),
                    wants,
                )
            }
            StartWaitKind::Fetching { resolves, page } => {
                let wants = WaitingWants::Checks { page: page.clone() };
                (Wait(WaitKind::Fetching { resolves, page }), wants)
            }
            StartWaitKind::Rebasing {
                resolves,
                dir,
                branch,
            } => {
                let wants = WaitingWants::Rebase {
                    dir,
                    branch: branch.clone(),
                };
                (Wait(WaitKind::Rebasing { resolves, branch }), wants)
            }
            StartWaitKind::Handoff {
                beside,
                dir,
                pr_page,
                harness,
                options,
            } => {
                let wants = WaitingWants::Handoff {
                    terminal: beside.view.key(),
                    cwd: dir,
                    pr_page,
                };
                (
                    Wait(WaitKind::Handoff {
                        beside,
                        harness,
                        options,
                    }),
                    wants,
                )
            }
        }
    }
}

#[derive(Debug, PartialEq, Eq)]
pub struct Wait(WaitKind);

#[derive(Debug, PartialEq, Eq)]
enum WaitKind {
    Sweeping {
        dir: Dir,
    },
    Pruning {
        dir: Dir,
        repository: String,
        count: NonZeroUsize,
    },
    Reading {
        last: Last,
        beside: Beside,
        ended: Ended,
    },
    Fetching {
        resolves: Resolves,
        page: PullPage,
    },
    Rebasing {
        resolves: Resolves,
        branch: Said,
    },
    Handoff {
        beside: Beside,
        harness: Harness,
        options: LaunchOptions,
    },
}

impl Wait {
    #[must_use]
    pub fn title(&self) -> &'static str {
        match &self.0 {
            WaitKind::Sweeping { .. } | WaitKind::Pruning { .. } => "Delete merged",
            WaitKind::Reading {
                last: Last::Fix, ..
            } => "Fix last",
            WaitKind::Reading {
                last: Last::Explain,
                ..
            } => "Explain last",
            WaitKind::Fetching { .. } => "Fix checks",
            WaitKind::Rebasing { .. } => "Rebase",
            WaitKind::Handoff { .. } => "Switch harness",
        }
    }

    #[must_use]
    pub fn doing(&self, context: &Context) -> String {
        match &self.0 {
            WaitKind::Sweeping { .. } => sweeping(context.repository_name()),
            WaitKind::Pruning { count, .. } => pruning(*count),
            WaitKind::Reading { ended, .. } => reading(ended),
            WaitKind::Fetching { page, .. } => fetching(page),
            WaitKind::Rebasing { branch, .. } => rebasing(branch),
            WaitKind::Handoff { harness, .. } => {
                format!("Building handoff for {}…", agents::name(*harness))
            }
        }
    }

    #[must_use]
    pub fn right<'a>(&'a self, context: &'a Context) -> Option<&'a str> {
        match &self.0 {
            WaitKind::Sweeping { .. } => Some(context.repository_name()),
            WaitKind::Pruning { repository, .. } => Some(repository.as_str()),
            WaitKind::Reading { .. }
            | WaitKind::Fetching { .. }
            | WaitKind::Rebasing { .. }
            | WaitKind::Handoff { .. } => None,
        }
    }

    #[must_use]
    pub fn is_mutating(&self) -> bool {
        matches!(self.0, WaitKind::Pruning { .. } | WaitKind::Rebasing { .. })
    }

    #[must_use]
    pub fn into_waiting_menu(self, number: MenuId, context: Context, agent: Picked) -> WaitingMenu {
        let keys = Keys::new(&context, agent);
        WaitingMenu {
            number,
            context,
            keys,
            skills_asked: None,
            wait: self,
        }
    }

    pub fn finish_prunes(self, plan: Result<prunes::Plan, String>) -> Result<Swept, String> {
        let WaitKind::Sweeping { dir } = self.0 else {
            unreachable!("prunes event routed to a non-sweeping wait");
        };
        match plan {
            Ok(plan) => Swept::from_plan(dir, plan),
            Err(why) => Err(format!("menu: nothing deleted: {why}")),
        }
    }

    #[must_use]
    pub fn finish_pruned(self, pruned: Result<prunes::Pruned, prunes::Unpruned>) -> WaitPruned {
        let WaitKind::Pruning { dir, .. } = self.0 else {
            unreachable!("pruned event routed to a non-pruning wait");
        };
        match pruned {
            Ok(prunes::Pruned::Changed(plan)) => match Swept::from_plan(dir, plan) {
                Ok(swept) => WaitPruned::Changed(swept),
                Err(why) => WaitPruned::Failed(why),
            },
            Ok(prunes::Pruned::Went(outcomes)) => {
                let done = match prune::note(&outcomes) {
                    Some(note) => Done::Warned(note),
                    None => Done::Nothing,
                };
                WaitPruned::Done(done)
            }
            Err(prunes::Unpruned::Refused(why)) => {
                WaitPruned::Failed(format!("menu: nothing deleted: {why}"))
            }
            Err(prunes::Unpruned::InDoubt(why)) => {
                WaitPruned::Failed(format!("menu: it may have deleted some worktrees: {why}"))
            }
        }
    }

    #[must_use]
    pub fn finish_printed(
        self,
        printed: Result<Printed, String>,
        on: &Machine,
        harness: Harness,
        ran_in: impl FnOnce(&Machine, &Listed, TerminalKey) -> Ran,
    ) -> Done {
        let WaitKind::Reading {
            last,
            beside,
            ended,
        } = self.0
        else {
            unreachable!("printed event routed to a non-reading wait");
        };
        let current = ran_in(on, &beside.session, beside.view.key());
        finish_printed(on, harness, last, beside, &ended, printed, &current)
    }

    #[must_use]
    pub fn finish_checks(
        self,
        checks: Result<Failing, String>,
        on: &Machine,
        harness: Harness,
    ) -> Done {
        let WaitKind::Fetching { resolves, page } = self.0 else {
            unreachable!("checks event routed to a non-fetching wait");
        };
        finish_checks(on, harness, resolves, &page, checks)
    }

    #[must_use]
    pub fn finish_rebased(
        self,
        rebased: Result<Rebased, Unrebased>,
        on: &Machine,
        harness: Harness,
    ) -> Done {
        let WaitKind::Rebasing { resolves, branch } = self.0 else {
            unreachable!("rebased event routed to a non-rebasing wait");
        };
        finish_rebased(on, harness, resolves, &branch, rebased)
    }
}

#[derive(Debug)]
pub enum ChainOffer {
    Chain(Box<Chain>),
    Skills {
        skills: Box<SkillsChain>,
        on: Machine,
        dir: Dir,
        ask: skills::AskId,
    },
    FlowStartPr {
        on: Machine,
        worktree: WorktreeId,
        mode: FlowMode,
    },
    Close {
        on: Machine,
        session: Listed,
        scope: Scope,
    },
    Wait(Box<StartWait>),
    Refused(String),
    None,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Says<'a> {
    Hint(&'a str),
    Wrong(&'a str),
}

impl Prompt {
    fn new(typing: Typing) -> Prompt {
        Prompt {
            typing,
            typed: SingleLine::new(),
            wrong: None,
        }
    }

    #[must_use]
    pub fn machine() -> Prompt {
        Prompt::new(Typing::Machine)
    }

    #[must_use]
    pub fn branch(project: ProjectRow) -> Prompt {
        Prompt::branch_in(WorktreeTarget::Project(project))
    }

    #[must_use]
    pub fn branch_in(target: WorktreeTarget) -> Prompt {
        Prompt::new(Typing::Branch(target))
    }

    #[must_use]
    pub fn rename(renames: Renames) -> Prompt {
        Prompt::new(Typing::Rename(renames))
    }

    #[must_use]
    pub fn promote_scratch(dir: Dir) -> Prompt {
        Prompt::new(Typing::PromoteScratch(dir))
    }

    #[must_use]
    pub fn launches_agent(&self) -> bool {
        self.typing.launches_agent()
    }

    #[must_use]
    pub fn harness_error(&self, harness: Harness) -> Option<String> {
        self.typing.harness_error(harness)
    }

    #[must_use]
    pub fn key(mut self, key: &KeyEvent, on: &Machine, agent: &mut Picked) -> Prompted {
        if key.code == KeyCode::Tab && bare(key) && self.launches_agent() {
            *agent = agent.next();
            self.wrong = None;
            return Prompted::Switched(self, agent.harness());
        }
        if let Some(by) = moves(key)
            && let Typing::FlowAfter(_) | Typing::FlowStartPrHeld(_) = self.typing
        {
            self.step(by);
            return Prompted::Typing(self);
        }
        match type_key(key, &mut self.typed) {
            Typed::Close => Prompted::Close,
            Typed::Back => Prompted::Back,
            Typed::Typing { changed } => {
                if changed {
                    self.wrong = None;
                    self.retyped();
                }
                Prompted::Typing(self)
            }
            Typed::Enter => {
                match self
                    .typing
                    .clone()
                    .typed(self.typed.as_str(), on, agent.harness())
                {
                    Entered::Done(done) => Prompted::Done(done),
                    Entered::Wrong(why) => {
                        self.wrong = Some(why);
                        Prompted::Typing(self)
                    }
                }
            }
        }
    }

    pub fn paste(&mut self, text: &str) {
        if self.typed.insert_str(text) {
            self.wrong = None;
            self.retyped();
        }
    }

    fn retyped(&mut self) {
        if let Typing::FlowAfter(pick) | Typing::FlowStartPrHeld(pick) = &mut self.typing {
            pick.typed();
        }
    }

    pub fn step(&mut self, by: isize) {
        if let Typing::FlowAfter(pick) | Typing::FlowStartPrHeld(pick) = &mut self.typing {
            pick.step(by, self.typed.as_str());
            self.wrong = None;
        }
    }

    #[must_use]
    pub fn light_flow(&mut self, worktree: WorktreeId) -> bool {
        match &mut self.typing {
            Typing::FlowAfter(pick) | Typing::FlowStartPrHeld(pick) => {
                pick.light(worktree, self.typed.as_str())
            }
            _ => false,
        }
    }

    #[must_use]
    pub fn flow_lines(
        &self,
        width: usize,
        rows_max: usize,
    ) -> (Vec<Line<'static>>, Spots<WorktreeId>) {
        match &self.typing {
            Typing::FlowAfter(pick) | Typing::FlowStartPrHeld(pick) => {
                pick.lines(self.typed.as_str(), width, rows_max)
            }
            _ => (Vec::new(), Spots::default()),
        }
    }

    #[must_use]
    pub fn title(&self) -> &'static str {
        self.typing.title()
    }

    #[must_use]
    pub fn enter(&self) -> &'static str {
        self.typing.enter()
    }

    #[must_use]
    pub fn typed(&self) -> &str {
        self.typed.as_str()
    }

    #[must_use]
    pub fn typed_row(&self, width: usize) -> (Line<'static>, u16) {
        typed_row(&self.typed, width)
    }

    #[must_use]
    pub fn says(&self) -> Says<'_> {
        match &self.wrong {
            Some(wrong) => Says::Wrong(wrong),
            None => Says::Hint(self.typing.hint()),
        }
    }
}

impl SkillsChain {
    fn new(
        where_in: &SkillsIn<'_>,
        next_ask: impl FnOnce() -> skills::AskId,
        agent: Harness,
    ) -> Result<(SkillsChain, Dir, skills::AskId), String> {
        let (place, dir) = match *where_in {
            SkillsIn::View(row) => {
                let dir = row.view.folder()?.dir.clone();
                (Resolves::Beside(row.beside()), dir)
            }
            SkillsIn::Worktree(worktree) => (
                Resolves::In(worktree.place.worktree),
                worktree.folder.clone(),
            ),
        };
        let ask = next_ask();
        let skills = SkillsChain {
            place,
            search: Search::new(dir.clone(), ask, agent),
        };
        Ok((skills, dir, ask))
    }

    #[must_use]
    pub fn refind(
        &mut self,
        next_ask: impl FnOnce() -> skills::AskId,
        agent: Harness,
    ) -> (&Dir, skills::AskId) {
        let ask = next_ask();
        self.search.refind(ask, agent);
        (self.search.dir(), ask)
    }

    pub fn found(
        &mut self,
        ask: skills::AskId,
        agent: Harness,
        skills: Result<Vec<crate::skills::Skill>, String>,
    ) {
        let _ = self.search.fill(ask, agent, skills);
    }

    pub fn scroll(&mut self, by: isize) {
        self.search.move_by(by);
    }

    #[must_use]
    pub fn pick(&mut self, name: &Name, on: &Machine, harness: Harness) -> Option<Done> {
        let chosen = self.search.select(name)?.name.as_name();
        Some(start_skill(harness, on, &self.place, chosen).unwrap_or_else(Done::Wrong))
    }

    #[must_use]
    pub fn key(mut self, key: &KeyEvent, on: &Machine, harness: Harness) -> SkillKeyed {
        if key.code == KeyCode::Char('c') && key.modifiers == KeyModifiers::CONTROL {
            return SkillKeyed::Close;
        }
        if !bare(key) {
            return SkillKeyed::Stays(self);
        }
        match key.code {
            KeyCode::Esc => SkillKeyed::Back,
            KeyCode::Backspace => {
                if self.search.pop() {
                    SkillKeyed::Stays(self)
                } else {
                    SkillKeyed::Back
                }
            }
            KeyCode::Down => {
                self.search.move_by(1);
                SkillKeyed::Stays(self)
            }
            KeyCode::Up => {
                self.search.move_by(-1);
                SkillKeyed::Stays(self)
            }
            KeyCode::Enter => match self.search.chosen() {
                Some(skill) => {
                    let done = start_skill(harness, on, &self.place, skill.name.as_name())
                        .unwrap_or_else(Done::Wrong);
                    SkillKeyed::Done(done)
                }
                None => SkillKeyed::Stays(self),
            },
            KeyCode::Char(c) => {
                self.search.push(c);
                SkillKeyed::Stays(self)
            }
            _ => SkillKeyed::Stays(self),
        }
    }

    pub fn paste(&mut self, text: &str) {
        self.search.push_str(text);
    }

    #[must_use]
    pub const fn title() -> &'static str {
        SEARCH_TITLE
    }

    #[must_use]
    pub const fn enter() -> &'static str {
        "Start"
    }

    #[must_use]
    pub fn typed(&self) -> &str {
        self.search.term()
    }

    #[must_use]
    pub fn search(&self) -> &Search {
        &self.search
    }
}

impl Chain {
    #[must_use]
    pub fn of(
        context: &Context,
        action: Action,
        agent: Harness,
        next_ask: impl FnOnce() -> skills::AskId,
    ) -> ChainOffer {
        match context.offer(action) {
            Some(offer) => {
                let on = context.acted_on(action).machine();
                Chain::offered(on, &offer, agent, next_ask)
            }
            None => ChainOffer::None,
        }
    }

    fn offered(
        on: &Machine,
        offer: &Offer<'_>,
        agent: Harness,
        next_ask: impl FnOnce() -> skills::AskId,
    ) -> ChainOffer {
        match offer {
            Offer::SearchSkills(where_in) => match SkillsChain::new(where_in, next_ask, agent) {
                Ok((skills, dir, ask)) => ChainOffer::Skills {
                    skills: Box::new(skills),
                    on: on.clone(),
                    dir,
                    ask,
                },
                Err(why) => ChainOffer::Refused(why),
            },
            Offer::NewWorktree(project) => {
                let project = (*project).clone();
                ChainOffer::Chain(Box::new(Chain::Prompt {
                    prompt: Prompt::branch(project.clone()),
                    on: on.clone(),
                    aimed: ChainTarget::Project(project),
                }))
            }
            Offer::NewWorktreeIn => {
                ChainOffer::Chain(Box::new(Chain::PickProject(ProjectPurpose::NewWorktree)))
            }
            Offer::FileIssue => {
                ChainOffer::Chain(Box::new(Chain::PickProject(ProjectPurpose::FileIssue)))
            }
            Offer::RenameProject(project) => ChainOffer::Chain(Box::new(Chain::Prompt {
                prompt: Prompt::rename(Renames::Project(project.id())),
                on: on.clone(),
                aimed: ChainTarget::Project((*project).clone()),
            })),
            Offer::PromoteScratch(project, dir) => ChainOffer::Chain(Box::new(Chain::Prompt {
                prompt: Prompt::promote_scratch((*dir).clone()),
                on: on.clone(),
                aimed: ChainTarget::Project((*project).clone()),
            })),
            Offer::RenameWorktree(worktree) => ChainOffer::Chain(Box::new(Chain::Prompt {
                prompt: Prompt::rename(Renames::Worktree(worktree.place.worktree)),
                on: on.clone(),
                aimed: ChainTarget::Worktree {
                    place: worktree.place.clone(),
                    name: worktree.name.clone(),
                },
            })),
            Offer::Typed(typing) => ChainOffer::Chain(Box::new(Chain::Prompt {
                prompt: Prompt::new(typing.clone()),
                on: on.clone(),
                aimed: ChainTarget::Palette,
            })),
            Offer::CloseView(listed, target) => ChainOffer::Close {
                on: on.clone(),
                session: (*listed).clone(),
                scope: Scope::from(*target),
            },
            Offer::CloseWorktree(row) => ChainOffer::Close {
                on: on.clone(),
                session: row.place.project.listed().clone(),
                scope: Scope::Worktree(row.place.worktree),
            },
            Offer::CloseProject(listed) => ChainOffer::Close {
                on: on.clone(),
                session: (*listed).clone(),
                scope: Scope::Project,
            },
            Offer::DeleteMerged(dir) => {
                ChainOffer::Wait(Box::new(StartWait(StartWaitKind::Sweeping {
                    dir: dir.clone(),
                })))
            }
            Offer::Last(row, terminal, ran, last) => match row.ended(*terminal, ran) {
                Ok((beside, ended)) => {
                    ChainOffer::Wait(Box::new(StartWait(StartWaitKind::Reading {
                        last: *last,
                        beside,
                        terminal: *terminal,
                        ended,
                    })))
                }
                Err(why) => ChainOffer::Refused(why),
            },
            Offer::FixChecks(where_in) => match resolve_checks(*where_in) {
                Ok((resolves, page)) => {
                    ChainOffer::Wait(Box::new(StartWait(StartWaitKind::Fetching {
                        resolves,
                        page,
                    })))
                }
                Err(why) => ChainOffer::Refused(why),
            },
            Offer::Rebase(rebases) => {
                let (resolves, dir, branch) = rebases.asked();
                ChainOffer::Wait(Box::new(StartWait(StartWaitKind::Rebasing {
                    resolves,
                    dir,
                    branch,
                })))
            }
            Offer::FlowStartPr { worktree, mode } => ChainOffer::FlowStartPr {
                on: on.clone(),
                worktree: *worktree,
                mode: *mode,
            },
            Offer::FlowControl(..)
            | Offer::FlowClearHold(_)
            | Offer::FlowClearStartAfter(_)
            | Offer::FlowMove(_)
            | Offer::FlowControlHarness(..)
            | Offer::Skill(..)
            | Offer::OpenTerminal(..)
            | Offer::NewAgent(_)
            | Offer::SwitchHarness(..)
            | Offer::SleepView(_)
            | Offer::WakeView(_)
            | Offer::NewWelcome(..)
            | Offer::NewReview(..)
            | Offer::OpenFindings(..)
            | Offer::PastReviews
            | Offer::ReviewCommand(_)
            | Offer::ReviewDiffCommand(_)
            | Offer::DiffPanel(_)
            | Offer::DiffPanelCommand(_)
            | Offer::SourceControl(..)
            | Offer::Dashboard(_)
            | Offer::DashboardResolveNeed
            | Offer::DashboardToggleAutomationPause
            | Offer::DashboardRunAutomationNow
            | Offer::InboxResolveNeed(_)
            | Offer::InboxRefresh
            | Offer::InboxToggleActivity
            | Offer::InboxCycleActivityFilter
            | Offer::FileCommand(_)
            | Offer::ClearOvernightOrders
            | Offer::Reorder(_)
            | Offer::ScrollbackCommand(_)
            | Offer::Board(..)
            | Offer::Section(_)
            | Offer::ToggleMotion
            | Offer::ToggleMute(_)
            | Offer::Talk(_)
            | Offer::TalkSpeaks
            | Offer::TalkHandsFree
            | Offer::TalkInterrupt
            | Offer::Arrange(..)
            | Offer::ForgetMachine(_)
            | Offer::OpenWorktree(_)
            | Offer::OpenPull(_)
            | Offer::YankPull(_)
            | Offer::OpenIssue(_)
            | Offer::YankIssue(_)
            | Offer::AckPull(..)
            | Offer::PostReviewComments(..)
            | Offer::HideReview(..)
            | Offer::UnwatchReview(..)
            | Offer::ToggleHiddenReviews
            | Offer::Shortcut(_)
            | Offer::Brief(_)
            | Offer::CopySuggestedCommand(_)
            | Offer::ReadAgentLast(_)
            | Offer::Ask
            | Offer::PairPhone
            | Offer::PairedDevices
            | Offer::RevokeDevice
            | Offer::Forward
            | Offer::Update
            | Offer::Log(_)
            | Offer::Unread(..)
            | Offer::Quit => ChainOffer::None,
        }
    }
}

pub const PROJECT_QUERY_BYTES_MAX: usize = projects::PATH_BYTES_MAX;

const _: () = assert!(
    PROJECT_QUERY_BYTES_MAX > 0,
    "project query accepts at least one byte"
);

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct ProjectQuery(SingleLine<PROJECT_QUERY_BYTES_MAX>);

impl ProjectQuery {
    #[must_use]
    pub fn as_str(&self) -> &str {
        self.0.as_str()
    }

    #[must_use]
    pub fn edit(&mut self, key: &KeyEvent) -> QueryKey {
        match type_key(key, &mut self.0) {
            Typed::Close => QueryKey::Close,
            Typed::Back => QueryKey::Back,
            Typed::Typing { changed: true } => QueryKey::Changed,
            Typed::Typing { changed: false } | Typed::Enter => QueryKey::Unchanged,
        }
    }

    #[must_use]
    pub fn row(&self, width: usize) -> (Line<'static>, u16) {
        typed_row(&self.0, width)
    }

    pub fn paste(&mut self, text: &str) {
        let _ = self.0.insert_str(text);
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum QueryKey {
    Changed,
    Unchanged,
    Back,
    Close,
}

enum Typed {
    Typing { changed: bool },
    Enter,
    Back,
    Close,
}

fn moves(key: &KeyEvent) -> Option<isize> {
    match key.code {
        KeyCode::Down if bare(key) => Some(1),
        KeyCode::Up if bare(key) => Some(-1),
        _ => None,
    }
}

fn type_key<const BYTES_MAX: usize>(key: &KeyEvent, typed: &mut SingleLine<BYTES_MAX>) -> Typed {
    match key.code {
        KeyCode::Char('c') if key.modifiers == KeyModifiers::CONTROL => Typed::Close,
        KeyCode::Esc if bare(key) => Typed::Back,
        KeyCode::Enter if bare(key) => Typed::Enter,
        KeyCode::Backspace if bare(key) && typed.is_empty() => Typed::Back,
        _ => Typed::Typing {
            changed: typed.edit(key),
        },
    }
}

fn typed_row<const BYTES_MAX: usize>(
    typed: &SingleLine<BYTES_MAX>,
    width: usize,
) -> (Line<'static>, u16) {
    let viewport = typed.viewport(width.saturating_sub(1));
    let row = Line::from(vec![
        Span::raw(" "),
        Span::styled(viewport.text.to_owned(), Style::new().fg(ACCENT)),
    ]);
    (row, viewport.cursor_col.saturating_add(1))
}

#[derive(Debug, PartialEq, Eq)]
enum Answer {
    Yes,
    Back,
    Close,
    Nothing,
}

fn answer(key: &KeyEvent, again: Option<char>, shortcuts: SingleKeyShortcuts) -> Answer {
    if key.kind == KeyEventKind::Repeat {
        return Answer::Nothing;
    }
    if closes(key) {
        return Answer::Close;
    }
    match PaneKey::of(key, shortcuts) {
        PaneKey::Ctrl('y') => Answer::Yes,
        PaneKey::Shortcut(c) if c == 'y' || Some(c) == again => Answer::Yes,
        PaneKey::Shortcut('n') | PaneKey::Bare(KeyCode::Backspace) => Answer::Back,
        _ => Answer::Nothing,
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Begun {
    Menu,
    Chord,
}

#[derive(Clone, Debug)]
struct Close {
    session: Listed,
    scope: Scope,
    begun: Begun,
}

impl Close {
    fn again(&self) -> Option<char> {
        match self.begun {
            Begun::Menu => Some(yes_key(self.scope.action())),
            Begun::Chord => None,
        }
    }
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum PaneLayout {
    #[default]
    Single,
    Split,
    Zoomed,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct WatchedPrContext {
    pub page: GitHubPullPage,
    pub hidden: bool,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum HiddenReviewsToggle {
    #[default]
    Unavailable,
    Hidden,
    Shown,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum InboxPaneContext {
    Inbox { need: Option<NonZeroU32> },
    Activity,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum ActivePane {
    #[default]
    Plain,
    Review {
        findings: ReviewFindingsContext,
        diff: ReviewDiffContext,
    },
    Findings(ReviewFindingsContext),
    DiffPanel(DiffPanelContext),
    DashboardNeed,
    DashboardAutomation,
    File(FilePaneContext),
    WaitingOrders,
    Inbox(InboxPaneContext),
    Scrollback(ScrollbackContext),
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(crate) enum Toggle {
    #[default]
    Off,
    On,
}

impl Toggle {
    #[must_use]
    pub(crate) const fn of(on: bool) -> Self {
        if on { Self::On } else { Self::Off }
    }

    #[must_use]
    pub(crate) const fn is_on(self) -> bool {
        matches!(self, Self::On)
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct Toggles {
    pub(crate) reduced_motion: Toggle,
    pub(crate) talk_speaks: Toggle,
    pub(crate) talk_interrupt: Toggle,
}

impl Default for Toggles {
    fn default() -> Self {
        Self {
            reduced_motion: Toggle::Off,
            talk_speaks: Toggle::Off,
            talk_interrupt: Toggle::of(voiced::ECHO_CANCELLATION),
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ReorderKind {
    Work,
    Flow,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Context {
    machine: Machine,
    focus: Focus,
    origin: Origin,
    pane: ActivePane,
    reorder: Option<ReorderKind>,
    watched_pr: Option<WatchedPrContext>,
    hidden_reviews_toggle: HiddenReviewsToggle,
    hands_free: Toggle,
    mute_state: MuteState,
    toggles: Toggles,
    toasts_fading: Fading,
    can_dictate: bool,
    pane_layout: PaneLayout,
    foreign_size: Option<ForeignSize>,
    aloud_active: bool,
    active_flows: Arc<[ActiveFlow]>,
    ship: Option<Box<Context>>,
    whole: Option<Box<Context>>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Focus {
    Machine,
    Project(ProjectTarget),
    Worktree {
        project_dir: Dir,
        worktree: WorktreeRow,
    },
    View {
        project_dir: Dir,
        worktree: WorktreeRow,
        view: Box<ViewRow>,
    },
    Sleeping {
        project_dir: Dir,
        worktree: WorktreeRow,
        view: ViewId,
        rest: Rest,
    },
    NonTerminal {
        project_dir: Dir,
        worktree: WorktreeRow,
        view: ViewId,
        kind: NonTerminalKind,
    },
}

impl Focus {
    pub(crate) fn close_target(&self) -> Option<CloseTarget> {
        match self {
            Focus::View { view, .. } => Some(CloseTarget::Terminal(view.key)),
            Focus::Sleeping {
                view,
                rest: Rest::Asleep,
                ..
            }
            | Focus::NonTerminal { view, .. } => Some(CloseTarget::ViewById(*view)),
            Focus::Machine
            | Focus::Project(_)
            | Focus::Worktree { .. }
            | Focus::Sleeping {
                rest: Rest::Waking, ..
            } => None,
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ProjectTarget {
    pub project: ProjectRow,
    pub dir: Dir,
}

#[derive(Clone, Copy)]
struct ViewAt<'t> {
    worktree: &'t WorktreeRow,
    view: &'t ViewRow,
}

impl<'t> ViewAt<'t> {
    fn listed(self) -> &'t Listed {
        self.worktree.place.project.listed()
    }

    fn view_key(self) -> ViewKey {
        self.view.view()
    }

    fn beside(self) -> Beside {
        Beside {
            session: self.listed().clone(),
            view: self.view_key(),
        }
    }

    fn ended(self, terminal: TerminalKey, ran: &Ran) -> Result<(Beside, Ended), String> {
        let beside = self.beside();
        let view = terminal.id;
        match ran {
            Ran::Ended(ended) => Ok((beside, ended.clone())),
            Ran::Going(Some(command)) => Err(format!(
                "menu: terminal {view} runs `{}` still, and what it prints is not over",
                command.as_str()
            )),
            Ran::Going(None) => Err(format!(
                "menu: terminal {view} runs a command still, and what it prints is not over"
            )),
            Ran::Stopped(Some(command)) => Err(format!(
                "menu: `{}` is stopped in terminal {view}, and not over; bring it back with `fg`",
                command.as_str()
            )),
            Ran::Stopped(None) => Err(format!(
                "menu: a job is stopped in terminal {view}, and not over; bring it back with `fg`"
            )),
            Ran::EndedUnsaid => Err(format!(
                "menu: terminal {view}'s shell said no line of the command it ran last, by which \
                 lune finds what it printed"
            )),
            Ran::Unknown => Err(format!(
                "menu: what terminal {view}'s shell ran is in words this lune cannot read, as a \
                 newer luned's"
            )),
            Ran::Ready => Err(format!("menu: terminal {view}'s shell has run nothing yet")),
            Ran::Unhooked => Err(format!(
                "menu: terminal {view}'s shell marks none of the commands it runs; a shell that \
                 writes OSC 133, as fish 4 does, marks them"
            )),
        }
    }
}

#[derive(Clone, Copy)]
enum OpenPlace<'t> {
    View(ViewAt<'t>),
    Worktree(WorktreeId),
}

impl OpenPlace<'_> {
    fn resolves(self) -> Resolves {
        match self {
            OpenPlace::View(row) => Resolves::Beside(row.beside()),
            OpenPlace::Worktree(worktree) => Resolves::In(worktree),
        }
    }
}

enum SkillsIn<'t> {
    View(ViewAt<'t>),
    Worktree(&'t WorktreeRow),
}

#[derive(Clone, Copy)]
enum ChecksIn<'t> {
    View(ViewAt<'t>),
    Worktree(&'t WorktreeRow),
}

fn resolve_checks(where_in: ChecksIn<'_>) -> Result<(Resolves, PullPage), String> {
    match where_in {
        ChecksIn::View(at) => at.view.folder().and_then(|folder| {
            let pull_request = folder
                .pull_request
                .as_ref()
                .or(at.worktree.pull_request.as_ref());
            let page = open_pull_page(pull_request, &view_named(at.view_key()))?;
            Ok((Resolves::Beside(at.beside()), page))
        }),
        ChecksIn::Worktree(worktree) => {
            open_pull_page(worktree.pull_request.as_ref(), &worktree.name)
                .map(|page| (Resolves::In(worktree.place.worktree), page))
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum SourceControlIntent {
    Inspect,
    StageAll,
    UnstageAll,
    Refresh,
    Commit,
    Push,
    CreatePull,
}

enum Offer<'t> {
    SearchSkills(SkillsIn<'t>),
    Skill(OpenPlace<'t>, NameRef<'static>),
    Last(ViewAt<'t>, TerminalKey, &'t Ran, Last),
    FixChecks(ChecksIn<'t>),
    OpenTerminal(OpenPlace<'t>, Placing),
    NewAgent(OpenPlace<'t>),
    SwitchHarness(Beside, Dir, Option<PullPage>),
    SleepView(ViewId),
    WakeView(ViewId),
    NewWelcome(WorktreeId, Option<ViewKey>),
    NewReview(WorktreeId, Option<ViewKey>),
    OpenFindings(WorktreeId),
    PastReviews,
    ReviewCommand(ReviewCommand),
    ReviewDiffCommand(ReviewDiffCommand),
    DiffPanel(WorktreeId),
    DiffPanelCommand(DiffPanelCommand),
    SourceControl(WorktreeId, SourceControlIntent),
    Dashboard(Option<WorktreeId>),
    DashboardResolveNeed,
    DashboardToggleAutomationPause,
    DashboardRunAutomationNow,
    InboxResolveNeed(NonZeroU32),
    InboxRefresh,
    InboxToggleActivity,
    InboxCycleActivityFilter,
    FileCommand(FileCommand),
    ClearOvernightOrders,
    Reorder(ReorderKind),
    ScrollbackCommand(ScrollbackCommand),
    Board(Option<WorktreeId>, BoardTab),
    Section(Showing),
    ToggleMotion,
    ToggleMute(Within),
    Talk(talk::Asked),
    TalkSpeaks,
    TalkHandsFree,
    TalkInterrupt,
    Arrange(WorktreeId, Option<ViewKey>, Arranged),
    NewWorktree(&'t ProjectRow),
    NewWorktreeIn,
    RenameProject(&'t ProjectRow),
    PromoteScratch(&'t ProjectRow, &'t Dir),
    RenameWorktree(&'t WorktreeRow),
    OpenWorktree(ProjectRow),
    Typed(Typing),
    CloseView(&'t Listed, CloseTarget),
    CloseWorktree(&'t WorktreeRow),
    CloseProject(&'t Listed),
    ForgetMachine(&'t Destination),
    DeleteMerged(Dir),
    Rebase(Rebases<'t>),
    OpenPull(Option<&'t PullRequest>),
    YankPull(Option<&'t PullRequest>),
    OpenIssue(Option<&'t Issue>),
    YankIssue(Option<&'t Issue>),
    AckPull(&'t PullPage, &'t Dir),
    PostReviewComments(GitHubPullPage, &'t Dir),
    HideReview(&'t GitHubPullPage, bool),
    UnwatchReview(&'t GitHubPullPage),
    ToggleHiddenReviews,
    FlowStartPr {
        worktree: WorktreeId,
        mode: FlowMode,
    },
    FlowControl(WorktreeId, FlowControl),
    FlowClearHold(WorktreeId),
    FlowClearStartAfter(WorktreeId),
    FlowMove(FlowMove),
    FlowControlHarness(WorktreeId, FlowHarnessAction, FlowHarnessState),
    Brief(Briefed),
    CopySuggestedCommand(TerminalKey),
    ReadAgentLast(TerminalKey),
    Shortcut(Shortcut),
    Ask,
    PairPhone,
    PairedDevices,
    RevokeDevice,
    Forward,
    Update,
    FileIssue,
    Log(LogCommand),
    Unread(ProjectId, ViewId),
    Quit,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct WorktreeRow {
    pub place: WorktreePlace,
    pub name: String,
    pub folder: Dir,
    pub branch: Option<Said>,
    pub repository: Option<String>,
    pub pull_request: Option<PullRequest>,
    pub issue: Option<Issue>,
    pub arranged: Option<Grouped>,
    pub flow: Option<Box<FlowRow>>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ShelvedTerminal {
    pub id: ViewId,
    pub folder: Box<Folder>,
    pub has_agent: bool,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ViewRow {
    pub key: TerminalKey,
    pub ran: Ran,
    pub shelved: Option<ShelvedTerminal>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Folder {
    pub dir: Dir,
    pub branch: Option<Said>,
    pub repository: Option<String>,
    pub pull_request: Option<PullRequest>,
    pub issue: Option<Issue>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Ran {
    Unhooked,
    Ready,
    Unknown,
    Going(Option<Said>),
    Stopped(Option<Said>),
    Ended(Ended),
    EndedUnsaid,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Ended {
    pub command: Said,
    pub ending: Option<Ending>,
    pub at: SystemTime,
}

fn view_named(view: ViewKey) -> String {
    format!("terminal {}", view.key().id)
}

impl Context {
    fn new(machine: Machine, focus: Focus, origin: Origin) -> Context {
        Context {
            machine,
            focus,
            origin,
            pane: ActivePane::Plain,
            reorder: None,
            watched_pr: None,
            hidden_reviews_toggle: HiddenReviewsToggle::Unavailable,
            hands_free: Toggle::Off,
            mute_state: MuteState::Unmuted,
            toggles: Toggles::default(),
            toasts_fading: Fading::default(),
            can_dictate: false,
            pane_layout: PaneLayout::Single,
            foreign_size: None,
            aloud_active: false,
            active_flows: Arc::default(),
            ship: None,
            whole: None,
        }
    }

    #[must_use]
    pub fn of_machine(machine: Machine, origin: Origin) -> Context {
        Context::new(machine, Focus::Machine, origin)
    }

    #[must_use]
    pub fn of_project(machine: Machine, project: ProjectTarget, origin: Origin) -> Context {
        Context::new(machine, Focus::Project(project), origin)
    }

    #[must_use]
    pub fn of_worktree(
        machine: Machine,
        project_dir: Dir,
        worktree: WorktreeRow,
        origin: Origin,
    ) -> Context {
        Context::new(
            machine,
            Focus::Worktree {
                project_dir,
                worktree,
            },
            origin,
        )
    }

    #[must_use]
    pub fn of_view(
        machine: Machine,
        project_dir: Dir,
        worktree: WorktreeRow,
        view: ViewRow,
        origin: Origin,
    ) -> Context {
        Context::new(
            machine,
            Focus::View {
                project_dir,
                worktree,
                view: Box::new(view),
            },
            origin,
        )
    }

    #[must_use]
    pub fn of_sleeping(
        machine: Machine,
        project_dir: Dir,
        worktree: WorktreeRow,
        view: ViewId,
        rest: Rest,
        origin: Origin,
    ) -> Context {
        Context::new(
            machine,
            Focus::Sleeping {
                project_dir,
                worktree,
                view,
                rest,
            },
            origin,
        )
    }

    #[must_use]
    pub fn of_non_terminal(
        machine: Machine,
        project_dir: Dir,
        worktree: WorktreeRow,
        view: ViewId,
        kind: NonTerminalKind,
        origin: Origin,
    ) -> Context {
        Context::new(
            machine,
            Focus::NonTerminal {
                project_dir,
                worktree,
                view,
                kind,
            },
            origin,
        )
    }

    #[must_use]
    pub fn with_hands_free(mut self, hands_free: bool) -> Context {
        self.hands_free = Toggle::of(hands_free);
        self
    }

    #[must_use]
    pub fn with_reorder(mut self, reorder: Option<ReorderKind>) -> Context {
        if let Some(kind) = reorder {
            assert_eq!(
                self.origin,
                Origin::Sidebar,
                "reorder applies only to sidebar contexts"
            );
            match kind {
                ReorderKind::Work => assert_eq!(
                    self.pane,
                    ActivePane::Plain,
                    "work reorder applies only on a plain sidebar pane"
                ),
                ReorderKind::Flow => assert!(
                    matches!(self.pane, ActivePane::Plain | ActivePane::WaitingOrders),
                    "flow reorder applies only on a flows sidebar pane"
                ),
            }
        }
        self.reorder = reorder;
        self
    }

    #[must_use]
    pub fn with_mute_state(mut self, mute_state: MuteState) -> Context {
        self.mute_state = mute_state;
        self
    }

    #[must_use]
    pub(crate) fn with_toggles(mut self, toggles: Toggles) -> Context {
        self.toggles = toggles;
        self
    }

    #[must_use]
    pub fn with_toasts_fading(mut self, toasts_fading: Fading) -> Context {
        self.toasts_fading = toasts_fading;
        self
    }

    #[cfg(test)]
    #[must_use]
    pub fn with_reduced_motion(mut self, reduced_motion: bool) -> Context {
        self.toggles.reduced_motion = Toggle::of(reduced_motion);
        self
    }

    #[cfg(test)]
    #[must_use]
    pub fn with_talk_speaks(mut self, talk_speaks: bool) -> Context {
        self.toggles.talk_speaks = Toggle::of(talk_speaks);
        self
    }

    #[cfg(test)]
    #[must_use]
    pub fn with_talk_interrupt(mut self, talk_interrupt: bool) -> Context {
        self.toggles.talk_interrupt = Toggle::of(talk_interrupt);
        self
    }

    #[must_use]
    pub fn with_dictation_target(mut self, can_dictate: bool) -> Context {
        self.can_dictate = can_dictate;
        self
    }

    #[must_use]
    pub fn with_pane_layout(mut self, pane_layout: PaneLayout) -> Context {
        self.pane_layout = pane_layout;
        self
    }

    #[must_use]
    pub fn with_foreign_size(mut self, foreign_size: Option<ForeignSize>) -> Context {
        self.foreign_size = foreign_size;
        self
    }

    #[cfg(test)]
    #[must_use]
    pub fn hands_free(&self) -> bool {
        self.hands_free.is_on()
    }

    #[cfg(test)]
    #[must_use]
    pub fn mute_state(&self) -> MuteState {
        self.mute_state
    }

    #[cfg(test)]
    #[must_use]
    pub fn reduced_motion(&self) -> bool {
        self.toggles.reduced_motion.is_on()
    }

    #[cfg(test)]
    #[must_use]
    pub fn toasts_fading(&self) -> Fading {
        self.toasts_fading
    }

    #[cfg(test)]
    #[must_use]
    pub fn talk_speaks(&self) -> bool {
        self.toggles.talk_speaks.is_on()
    }

    #[cfg(test)]
    #[must_use]
    pub fn talk_interrupt(&self) -> bool {
        self.toggles.talk_interrupt.is_on()
    }

    #[must_use]
    pub fn with_active_flows(mut self, active_flows: Vec<ActiveFlow>) -> Context {
        self.active_flows = active_flows.into();
        self
    }

    #[must_use]
    pub fn with_ship(mut self, ship: Context) -> Context {
        assert!(
            ship.ship.is_none() && ship.whole.is_none(),
            "the Ship menu acts on one place"
        );
        assert_eq!(ship.origin, self.origin, "one menu opens from one place");
        self.ship = Some(Box::new(ship));
        self
    }

    fn acted_on(&self, action: Action) -> &Context {
        match &self.ship {
            Some(ship) if action.domain() == Some(Domain::Ship) => ship,
            Some(_) | None => self,
        }
    }

    fn acting(&self, action: Action) -> Context {
        let acted = self.acted_on(action);
        if ptr::eq(acted, self) {
            return self.clone();
        }
        Context {
            whole: Some(Box::new(self.clone())),
            ..acted.clone()
        }
    }

    fn choosing(&self) -> Context {
        self.whole.as_deref().unwrap_or(self).clone()
    }

    #[must_use]
    pub fn with_aloud_active(mut self, aloud_active: bool) -> Context {
        self.aloud_active = aloud_active;
        self
    }

    #[cfg(test)]
    #[must_use]
    pub fn aloud_active(&self) -> bool {
        self.aloud_active
    }

    #[must_use]
    pub fn action_label(&self, action: Action) -> &'static str {
        self.acted_on(action).own_action_label(action)
    }

    fn own_action_label(&self, action: Action) -> &'static str {
        match action {
            Action::TalkHandsFree if self.hands_free.is_on() => "Hands-free (on)",
            Action::TalkHandsFree => "Hands-free (off)",
            Action::TalkSpeaks if self.toggles.talk_speaks.is_on() => "Speak answers (on)",
            Action::TalkSpeaks => "Speak answers (off)",
            Action::TalkInterrupt if self.toggles.talk_interrupt.is_on() => {
                "Interrupt reading (on)"
            }
            Action::TalkInterrupt => "Interrupt reading (off)",
            Action::ToggleMotion if self.toggles.reduced_motion.is_on() => "Reduced motion (on)",
            Action::ToggleMotion => "Reduced motion (off)",
            Action::PauseToasts => match self.toasts_fading {
                Fading::Paused(_) => "Pause toasts (on)",
                Fading::After(_) => "Pause toasts (off)",
                Fading::Never => "Pause toasts (off in config)",
            },
            Action::FlowPause
                if self
                    .worktree_flow()
                    .and_then(|(_, flow)| flow)
                    .is_some_and(|flow| flow.status.waits_for_agent_quota()) =>
            {
                "Cancel auto-resume"
            }
            Action::FlowAdvance
                if self
                    .worktree_flow()
                    .and_then(|(_, flow)| flow)
                    .is_some_and(FlowRow::is_held) =>
            {
                "Release hold"
            }
            Action::FlowSetHold
                if self
                    .worktree_flow()
                    .and_then(|(_, flow)| flow)
                    .is_some_and(FlowRow::has_land_hold) =>
            {
                "Edit land hold…"
            }
            Action::HideReview if self.watched_pr.as_ref().is_some_and(|w| w.hidden) => "Unhide",
            Action::ToggleHiddenReviews
                if self.hidden_reviews_toggle == HiddenReviewsToggle::Shown =>
            {
                "Hide hidden reviews"
            }
            Action::InboxToggleActivity
                if self.pane == ActivePane::Inbox(InboxPaneContext::Activity) =>
            {
                "Show inbox"
            }
            Action::ToggleMute => match (self.within(), self.mute_state) {
                (Within::Machine, MuteState::Unmuted) => "Mute machine",
                (Within::Machine, MuteState::Muted) => "Unmute machine",
                (Within::Machine, MuteState::Silenced) => "Mute machine (silenced)",
                (Within::Machine, MuteState::MutedAndSilenced) => "Unmute machine (silenced)",
                (Within::Project(_), MuteState::Unmuted) => "Mute project",
                (Within::Project(_), MuteState::Muted) => "Unmute project",
                (Within::Project(_), MuteState::Silenced) => "Mute project (silenced)",
                (Within::Project(_), MuteState::MutedAndSilenced) => "Unmute project (silenced)",
                (Within::Worktree(..), MuteState::Unmuted) => "Mute worktree",
                (Within::Worktree(..), MuteState::Muted) => "Unmute worktree",
                (Within::Worktree(..), MuteState::Silenced) => "Mute worktree (silenced)",
                (Within::Worktree(..), MuteState::MutedAndSilenced) => "Unmute worktree (silenced)",
            },
            _ => action.name(),
        }
    }

    #[must_use]
    pub fn within(&self) -> Within {
        match &self.focus {
            Focus::Machine => Within::Machine,
            Focus::Project(target) => Within::Project(target.project.id()),
            Focus::Worktree { worktree, .. }
            | Focus::View { worktree, .. }
            | Focus::Sleeping { worktree, .. }
            | Focus::NonTerminal { worktree, .. } => {
                Within::Worktree(worktree.place.project.id(), worktree.place.worktree)
            }
        }
    }

    #[must_use]
    pub fn with_pane(mut self, pane: ActivePane) -> Context {
        self.pane = pane;
        self.reorder = None;
        self
    }

    fn review_findings(&self) -> ReviewFindingsContext {
        match self.pane {
            ActivePane::Review { findings, .. } | ActivePane::Findings(findings)
                if self.worktree_row().is_some() =>
            {
                findings
            }
            ActivePane::Plain
            | ActivePane::Review { .. }
            | ActivePane::Findings(_)
            | ActivePane::DiffPanel(_)
            | ActivePane::DashboardNeed
            | ActivePane::DashboardAutomation
            | ActivePane::File(_)
            | ActivePane::WaitingOrders
            | ActivePane::Inbox(_)
            | ActivePane::Scrollback(_) => ReviewFindingsContext::None,
        }
    }

    fn review_diff_offer(&self, command: ReviewDiffCommand) -> Option<Offer<'_>> {
        match self.pane {
            ActivePane::Review { diff, .. } if diff.fits(command) => {
                Some(Offer::ReviewDiffCommand(command))
            }
            _ => None,
        }
    }

    fn diff_panel_offer(&self, command: DiffPanelCommand) -> Option<Offer<'_>> {
        match self.pane {
            ActivePane::DiffPanel(panel) if panel.fits(command) => {
                Some(Offer::DiffPanelCommand(command))
            }
            _ => None,
        }
    }

    fn scrollback_offer(&self, command: ScrollbackCommand) -> Option<Offer<'_>> {
        match self.pane {
            ActivePane::Scrollback(scrollback) if scrollback.fits(command) => {
                Some(Offer::ScrollbackCommand(command))
            }
            _ => None,
        }
    }

    #[must_use]
    pub fn with_watched_pr(mut self, watched_pr: Option<WatchedPrContext>) -> Context {
        self.watched_pr = watched_pr;
        self
    }

    #[must_use]
    pub fn with_hidden_reviews_toggle(mut self, toggle: HiddenReviewsToggle) -> Context {
        self.hidden_reviews_toggle = toggle;
        self
    }

    #[must_use]
    pub fn machine(&self) -> &Machine {
        &self.machine
    }

    #[must_use]
    pub fn focus(&self) -> &Focus {
        &self.focus
    }

    pub fn reran(&mut self, ran: Ran) {
        if let Focus::View { view, .. } = &mut self.focus {
            view.ran = ran;
        }
    }

    pub fn refresh_ran(&mut self, lookup: impl FnOnce(&Machine, &Listed, TerminalKey) -> Ran) {
        if let Focus::View { worktree, view, .. } = &mut self.focus {
            view.ran = lookup(&self.machine, worktree.place.project.listed(), view.key);
        }
    }

    #[must_use]
    pub fn origin(&self) -> Origin {
        self.origin
    }

    #[cfg(test)]
    #[must_use]
    pub fn with_origin(mut self, origin: Origin) -> Context {
        self.origin = origin;
        if origin != Origin::Sidebar {
            self.reorder = None;
        }
        self
    }

    #[must_use]
    pub fn worktree_row(&self) -> Option<&WorktreeRow> {
        match &self.focus {
            Focus::Worktree { worktree, .. }
            | Focus::View { worktree, .. }
            | Focus::Sleeping { worktree, .. }
            | Focus::NonTerminal { worktree, .. } => Some(worktree),
            Focus::Machine | Focus::Project(_) => None,
        }
    }

    #[must_use]
    pub fn view_row(&self) -> Option<&ViewRow> {
        match &self.focus {
            Focus::View { view, .. } => Some(view),
            Focus::Machine
            | Focus::Project(_)
            | Focus::Worktree { .. }
            | Focus::Sleeping { .. }
            | Focus::NonTerminal { .. } => None,
        }
    }

    #[cfg(test)]
    #[must_use]
    pub fn view_place(&self) -> Option<ViewPlace> {
        match &self.focus {
            Focus::View { worktree, view, .. } => Some(ViewPlace::of(&worktree.place, view.view())),
            Focus::Machine
            | Focus::Project(_)
            | Focus::Worktree { .. }
            | Focus::Sleeping { .. }
            | Focus::NonTerminal { .. } => None,
        }
    }

    fn view_at(&self) -> Option<ViewAt<'_>> {
        match &self.focus {
            Focus::View { worktree, view, .. } => Some(ViewAt { worktree, view }),
            Focus::Machine
            | Focus::Project(_)
            | Focus::Worktree { .. }
            | Focus::Sleeping { .. }
            | Focus::NonTerminal { .. } => None,
        }
    }

    fn open_place(&self) -> Option<OpenPlace<'_>> {
        match &self.focus {
            Focus::View { worktree, view, .. } => Some(OpenPlace::View(ViewAt { worktree, view })),
            Focus::Worktree { worktree, .. }
            | Focus::Sleeping { worktree, .. }
            | Focus::NonTerminal { worktree, .. } => {
                Some(OpenPlace::Worktree(worktree.place.worktree))
            }
            Focus::Machine | Focus::Project(_) => None,
        }
    }

    fn project_row(&self) -> Option<&ProjectRow> {
        match &self.focus {
            Focus::Machine => None,
            Focus::Project(target) => Some(&target.project),
            Focus::Worktree { worktree, .. }
            | Focus::View { worktree, .. }
            | Focus::Sleeping { worktree, .. }
            | Focus::NonTerminal { worktree, .. } => Some(&worktree.place.project),
        }
    }

    fn project_dir(&self) -> Option<&Dir> {
        match &self.focus {
            Focus::Machine => None,
            Focus::Project(target) => Some(&target.dir),
            Focus::Worktree { project_dir, .. }
            | Focus::View { project_dir, .. }
            | Focus::Sleeping { project_dir, .. }
            | Focus::NonTerminal { project_dir, .. } => Some(project_dir),
        }
    }

    #[must_use]
    pub fn fits(&self, action: Action) -> bool {
        self.offer(action).is_some()
    }

    #[must_use]
    pub fn fitting_in(&self, domain: Domain) -> Vec<Action> {
        domain
            .actions()
            .filter(|action| self.fits(*action))
            .collect()
    }

    #[must_use]
    pub fn available_domains(&self) -> Vec<Domain> {
        Domain::ALL
            .into_iter()
            .filter(|domain| !self.fitting_in(*domain).is_empty())
            .collect()
    }

    #[must_use]
    pub fn domain_summary(&self, domain: Domain) -> String {
        let fitting = self.fitting_in(domain);
        if let Some(leaf) = domain.direct_leaf(&fitting) {
            return leaf.summary.to_owned();
        }
        fitting
            .into_iter()
            .map(|action| action.name().to_lowercase())
            .collect::<Vec<_>>()
            .join(" · ")
    }

    fn offer(&self, action: Action) -> Option<Offer<'_>> {
        self.acted_on(action).own_offer(action)
    }

    fn own_offer(&self, action: Action) -> Option<Offer<'_>> {
        let offer = match action {
            Action::SplitTerminal => Offer::OpenTerminal(self.open_place()?, Placing::Split),
            Action::SplitRight => {
                Offer::OpenTerminal(self.open_place()?, Placing::SplitTowards(Towards::Right))
            }
            Action::SplitDown => {
                Offer::OpenTerminal(self.open_place()?, Placing::SplitTowards(Towards::Down))
            }
            Action::TabTerminal => Offer::OpenTerminal(self.open_place()?, Placing::Tab),
            Action::CloseTerminal => {
                Offer::CloseView(self.project_row()?.listed(), self.focus.close_target()?)
            }
            Action::RenameTerminal => match &self.focus {
                Focus::View { view, .. }
                    if let ViewRow {
                        shelved: Some(shelved),
                        ..
                    } = &**view =>
                {
                    Offer::Typed(Typing::Rename(Renames::Terminal(shelved.id)))
                }
                Focus::Sleeping { view, .. } => {
                    Offer::Typed(Typing::Rename(Renames::Terminal(*view)))
                }
                _ => return None,
            },
            Action::ReviveTerminal => Offer::Shortcut(Shortcut::Revive),
            Action::NewWelcome => match &self.focus {
                Focus::View { worktree, view, .. } => {
                    Offer::NewWelcome(worktree.place.worktree, Some(view.view()))
                }
                Focus::Worktree { worktree, .. }
                | Focus::Sleeping { worktree, .. }
                | Focus::NonTerminal { worktree, .. } => {
                    Offer::NewWelcome(worktree.place.worktree, None)
                }
                Focus::Machine | Focus::Project(_) => return None,
            },
            Action::UnreadTerminal => match &self.focus {
                Focus::View { worktree, view, .. }
                    if let ViewRow {
                        shelved: Some(shelved),
                        ..
                    } = &**view =>
                {
                    Offer::Unread(worktree.place.project.id(), shelved.id)
                }
                _ => return None,
            },
            Action::ScrollbackSearch => self.scrollback_offer(ScrollbackCommand::Search)?,
            Action::ScrollbackNextMatch => self.scrollback_offer(ScrollbackCommand::NextMatch)?,
            Action::ScrollbackPrevMatch => self.scrollback_offer(ScrollbackCommand::PrevMatch)?,
            Action::ScrollbackSelectChar => self.scrollback_offer(ScrollbackCommand::SelectChar)?,
            Action::ScrollbackSelectLine => self.scrollback_offer(ScrollbackCommand::SelectLine)?,
            Action::ScrollbackYank => self.scrollback_offer(ScrollbackCommand::Yank)?,
            Action::ScrollbackTop => self.scrollback_offer(ScrollbackCommand::Top)?,
            Action::ScrollbackBottom => self.scrollback_offer(ScrollbackCommand::Bottom)?,
            Action::ScrollbackNextWord => self.scrollback_offer(ScrollbackCommand::NextWord)?,
            Action::ScrollbackPrevWord => self.scrollback_offer(ScrollbackCommand::PrevWord)?,
            Action::ScrollbackTextFlash => self.scrollback_offer(ScrollbackCommand::TextFlash)?,
            Action::Worktrees => Offer::Shortcut(Shortcut::Worktrees),
            Action::NewWorktree => Offer::NewWorktree(self.project_row()?),
            Action::NewWorktreeIn => Offer::NewWorktreeIn,
            Action::OpenWorktree => Offer::OpenWorktree(self.project()?),
            Action::WorktreeFromLink => Offer::Typed(Typing::Link {
                kind: LinkKind::Worktree,
                project: self.project_row().map(ProjectRow::id),
                from: self.link_dir(),
            }),
            Action::RenameWorktree => Offer::RenameWorktree(self.worktree_row()?),
            Action::CloseWorktree => Offer::CloseWorktree(self.worktree_row()?),
            Action::DeleteMerged => Offer::DeleteMerged(self.merged_in()?),
            Action::Projects => Offer::Shortcut(Shortcut::Projects),
            Action::FilterProject => Offer::Shortcut(Shortcut::FilterProject),
            Action::RenameProject => Offer::RenameProject(self.project_row()?),
            Action::PromoteScratch => {
                let project = self.project_row()?;
                let dir = self.project_dir()?;
                project
                    .is_scratch()
                    .then_some(Offer::PromoteScratch(project, dir))?
            }
            Action::CloseProject => Offer::CloseProject(self.project_row()?.listed()),
            Action::ShipFromLink => Offer::Typed(Typing::Link {
                kind: LinkKind::Ship,
                project: self.project_row().map(ProjectRow::id),
                from: self.link_dir(),
            }),
            Action::FlowStartPrAuto => {
                let (worktree, flow) = self.worktree_flow()?;
                if !flow.is_none_or(FlowRow::is_finished) {
                    return None;
                }
                Offer::FlowStartPr {
                    worktree,
                    mode: FlowMode::Unattended,
                }
            }
            Action::FlowStartPrInteractive => {
                let (worktree, flow) = self.worktree_flow()?;
                if !flow.is_none_or(FlowRow::is_finished) {
                    return None;
                }
                Offer::FlowStartPr {
                    worktree,
                    mode: FlowMode::Interactive,
                }
            }
            Action::FlowStartPrHeld => {
                let (worktree, flow) = self.worktree_flow()?;
                if !flow.is_none_or(FlowRow::is_finished) {
                    return None;
                }
                let pick = FlowPick::optional(worktree, Waits::ToLand, &self.active_flows);
                Offer::Typed(Typing::FlowStartPrHeld(pick))
            }
            Action::FlowStartPromptAuto => {
                let (worktree, flow) = self.worktree_flow()?;
                if !flow.is_none_or(FlowRow::is_finished) {
                    return None;
                }
                Offer::Typed(Typing::FlowPrompt {
                    worktree,
                    mode: FlowMode::Unattended,
                })
            }
            Action::FlowStartPromptInteractive => {
                let (worktree, flow) = self.worktree_flow()?;
                if !flow.is_none_or(FlowRow::is_finished) {
                    return None;
                }
                Offer::Typed(Typing::FlowPrompt {
                    worktree,
                    mode: FlowMode::Interactive,
                })
            }
            Action::FlowAdvance
            | Action::FlowAutoRest
            | Action::FlowPause
            | Action::FlowResume
            | Action::FlowRetryStep
            | Action::FlowSkipStep
            | Action::FlowTakeOver
            | Action::FlowDismissNotice
            | Action::FlowAbort => {
                let (worktree, flow) = self.worktree_flow()?;
                let control = action
                    .flow_control()
                    .expect("matched flow control actions above");
                if !flow.is_some_and(|flow| flow.has_control(control)) {
                    return None;
                }
                Offer::FlowControl(worktree, control)
            }
            Action::FlowSetHold => {
                let (worktree, flow) = self.worktree_flow()?;
                let flow = flow.filter(|flow| flow.land_hold_editable)?;
                let hint = if flow.has_land_hold() {
                    let detail = flow.detail.as_ref().filter(|_| flow.is_held());
                    match detail.or(flow.pending_land_hold.as_ref()) {
                        Some(hold) => {
                            format!("optional reason; replaces current hold: {hold}").into()
                        }
                        None => "optional reason; a manual hold replaces the current one".into(),
                    }
                } else {
                    "optional reason for a manual hold".into()
                };
                Offer::Typed(Typing::FlowHold { worktree, hint })
            }
            Action::FlowClearHold => {
                let (worktree, flow) = self.worktree_flow()?;
                flow.filter(|flow| flow.land_hold_editable && flow.pending_land_hold.is_some())
                    .map(|_| Offer::FlowClearHold(worktree))?
            }
            Action::FlowStartNext => {
                let (worktree, flow) = self.worktree_flow()?;
                flow?.up_next.filter(|number| number.get() > 1)?;
                Offer::FlowMove(FlowMove {
                    worktree,
                    to: MoveTo::First,
                })
            }
            Action::FlowStartAfter => {
                let (worktree, flow) = self.worktree_flow()?;
                flow?.up_next?;
                let pick = FlowPick::new(worktree, Waits::ToStart, &self.active_flows);
                Offer::Typed(Typing::FlowAfter(pick))
            }
            Action::FlowClearStartAfter => {
                let (worktree, flow) = self.worktree_flow()?;
                flow?.start_after.as_ref()?;
                Offer::FlowClearStartAfter(worktree)
            }
            Action::FlowLandAfter => {
                let (worktree, flow) = self.worktree_flow()?;
                flow.filter(|flow| flow.land_hold_editable)?;
                let pick = FlowPick::new(worktree, Waits::ToLand, &self.active_flows);
                Offer::Typed(Typing::FlowAfter(pick))
            }
            Action::FlowResumeWithHarness | Action::FlowRetryStepWithHarness => {
                let (worktree, flow) = self.worktree_flow()?;
                let harness_action = match action {
                    Action::FlowResumeWithHarness => FlowHarnessAction::Resume,
                    Action::FlowRetryStepWithHarness => FlowHarnessAction::RetryStep,
                    _ => unreachable!("matched flow control harness actions above"),
                };
                let flow = flow.filter(|flow| {
                    flow.is_paused() && flow.has_control(harness_action.control())
                })?;
                Offer::FlowControlHarness(worktree, harness_action, FlowHarnessState::of(flow))
            }
            Action::FlowSwitchHarness => {
                let (worktree, flow) = self.worktree_flow()?;
                let flow = flow.filter(|flow| flow.can_switch_active_harness())?;
                Offer::FlowControlHarness(
                    worktree,
                    FlowHarnessAction::Switch,
                    FlowHarnessState::of(flow),
                )
            }
            Action::ClearOvernightOrders => {
                (self.pane == ActivePane::WaitingOrders).then_some(Offer::ClearOvernightOrders)?
            }
            Action::NewReview => match &self.focus {
                Focus::View { worktree, view, .. } => {
                    Offer::NewReview(worktree.place.worktree, Some(view.view()))
                }
                Focus::Worktree { worktree, .. }
                | Focus::Sleeping { worktree, .. }
                | Focus::NonTerminal { worktree, .. } => {
                    Offer::NewReview(worktree.place.worktree, None)
                }
                Focus::Machine | Focus::Project(_) => return None,
            },
            Action::DiffPanel => match &self.focus {
                Focus::View { worktree, .. }
                | Focus::Worktree { worktree, .. }
                | Focus::Sleeping { worktree, .. }
                | Focus::NonTerminal { worktree, .. } => Offer::DiffPanel(worktree.place.worktree),
                Focus::Machine | Focus::Project(_) => return None,
            },
            Action::DiffPanelReload => self.diff_panel_offer(DiffPanelCommand::Reload)?,
            Action::DiffPanelNextFile => self.diff_panel_offer(DiffPanelCommand::NextFile)?,
            Action::DiffPanelPrevFile => self.diff_panel_offer(DiffPanelCommand::PrevFile)?,
            Action::DiffPanelToggleSelect => {
                self.diff_panel_offer(DiffPanelCommand::ToggleSelect)?
            }
            Action::DiffPanelAddComment => self.diff_panel_offer(DiffPanelCommand::AddComment)?,
            Action::DiffPanelEditComment => self.diff_panel_offer(DiffPanelCommand::EditComment)?,
            Action::DiffPanelBrowseComments => {
                self.diff_panel_offer(DiffPanelCommand::BrowseComments)?
            }
            Action::DiffPanelSendComments => {
                self.diff_panel_offer(DiffPanelCommand::SendComments)?
            }
            Action::DiffPanelUndoDeleteComment => {
                self.diff_panel_offer(DiffPanelCommand::UndoDeleteComment)?
            }
            Action::Review | Action::IllegalStates | Action::TigerStyle => {
                Offer::Skill(self.open_place()?, action.skill()?)
            }
            Action::ReviewFromLink => Offer::Typed(Typing::Link {
                kind: LinkKind::Review,
                project: self.project_row().map(ProjectRow::id),
                from: self.link_dir(),
            }),
            Action::AckPull => {
                let (page, dir) = self.open_pull_target()?;
                Offer::AckPull(page, dir)
            }
            Action::ReviewFindings => match &self.focus {
                Focus::View { worktree, .. }
                | Focus::Worktree { worktree, .. }
                | Focus::Sleeping { worktree, .. }
                | Focus::NonTerminal { worktree, .. } => {
                    Offer::OpenFindings(worktree.place.worktree)
                }
                Focus::Machine | Focus::Project(_) => return None,
            },
            Action::PastReviews => {
                if self.machine == Machine::Local {
                    Offer::PastReviews
                } else {
                    return None;
                }
            }
            Action::ReviewNextFinding => match self.review_findings() {
                ReviewFindingsContext::Findings | ReviewFindingsContext::OnFinding => {
                    Offer::ReviewCommand(ReviewCommand::NextFinding)
                }
                ReviewFindingsContext::None | ReviewFindingsContext::SummaryOnly => return None,
            },
            Action::ReviewPrevFinding => match self.review_findings() {
                ReviewFindingsContext::Findings | ReviewFindingsContext::OnFinding => {
                    Offer::ReviewCommand(ReviewCommand::PrevFinding)
                }
                ReviewFindingsContext::None | ReviewFindingsContext::SummaryOnly => return None,
            },
            Action::ReviewEditFinding => match self.review_findings() {
                ReviewFindingsContext::OnFinding => Offer::ReviewCommand(ReviewCommand::EditDraft),
                ReviewFindingsContext::None
                | ReviewFindingsContext::SummaryOnly
                | ReviewFindingsContext::Findings => return None,
            },
            Action::ReviewPickFinding => match self.review_findings() {
                ReviewFindingsContext::OnFinding => Offer::ReviewCommand(ReviewCommand::TogglePick),
                ReviewFindingsContext::None
                | ReviewFindingsContext::SummaryOnly
                | ReviewFindingsContext::Findings => return None,
            },
            Action::ReviewActOnFindings => match self.review_findings() {
                ReviewFindingsContext::Findings | ReviewFindingsContext::OnFinding => {
                    Offer::ReviewCommand(ReviewCommand::ActOnPicked)
                }
                ReviewFindingsContext::None | ReviewFindingsContext::SummaryOnly => return None,
            },
            Action::ReviewFileFollowUp => match self.review_findings() {
                ReviewFindingsContext::OnFinding => {
                    Offer::ReviewCommand(ReviewCommand::FileFollowUp)
                }
                ReviewFindingsContext::None
                | ReviewFindingsContext::SummaryOnly
                | ReviewFindingsContext::Findings => return None,
            },
            Action::ReviewReloadFindings => match self.pane {
                ActivePane::Review { .. } | ActivePane::Findings(_) => {
                    Offer::ReviewCommand(ReviewCommand::ReloadFindings)
                }
                _ => return None,
            },
            Action::ReviewReloadDiff => self.review_diff_offer(ReviewDiffCommand::Reload)?,
            Action::ReviewAddComment => self.review_diff_offer(ReviewDiffCommand::AddComment)?,
            Action::ReviewEditComment => self.review_diff_offer(ReviewDiffCommand::EditComment)?,
            Action::ReviewBrowseComments => {
                self.review_diff_offer(ReviewDiffCommand::BrowseComments)?
            }
            Action::ReviewSendComments => {
                self.review_diff_offer(ReviewDiffCommand::SendComments)?
            }
            Action::ReviewUndoDeleteComment => {
                self.review_diff_offer(ReviewDiffCommand::UndoDeleteComment)?
            }
            Action::ReviewNextHunk => self.review_diff_offer(ReviewDiffCommand::NextHunk)?,
            Action::ReviewPrevHunk => self.review_diff_offer(ReviewDiffCommand::PrevHunk)?,
            Action::ReviewNextFile => self.review_diff_offer(ReviewDiffCommand::NextFile)?,
            Action::ReviewPrevFile => self.review_diff_offer(ReviewDiffCommand::PrevFile)?,
            Action::ReviewToggleLayout => {
                self.review_diff_offer(ReviewDiffCommand::ToggleLayout)?
            }
            Action::ReviewToggleFileTree => {
                self.review_diff_offer(ReviewDiffCommand::ToggleFileTree)?
            }
            Action::ReviewMarkFileViewed => {
                self.review_diff_offer(ReviewDiffCommand::MarkFileViewed)?
            }
            Action::ReviewToggleSelect => {
                self.review_diff_offer(ReviewDiffCommand::ToggleSelect)?
            }
            Action::ReviewSearchDiff => self.review_diff_offer(ReviewDiffCommand::Search)?,
            Action::ReviewNextMatch => self.review_diff_offer(ReviewDiffCommand::NextMatch)?,
            Action::ReviewPrevMatch => self.review_diff_offer(ReviewDiffCommand::PrevMatch)?,
            Action::ReviewExplainSelection => {
                self.review_diff_offer(ReviewDiffCommand::ExplainSelection)?
            }
            Action::ReviewAskSelection => {
                self.review_diff_offer(ReviewDiffCommand::AskSelection)?
            }
            Action::PostReviewComments => {
                let (page, dir) = self.open_pull_target()?;
                let page = GitHubPullPage::of(page.clone()).ok()?;
                Offer::PostReviewComments(page, dir)
            }
            Action::HideReview => {
                let watched = self.watched_pr.as_ref()?;
                Offer::HideReview(&watched.page, !watched.hidden)
            }
            Action::UnwatchReview => {
                let watched = self.watched_pr.as_ref()?;
                Offer::UnwatchReview(&watched.page)
            }
            Action::ToggleHiddenReviews => match self.hidden_reviews_toggle {
                HiddenReviewsToggle::Hidden | HiddenReviewsToggle::Shown => {
                    Offer::ToggleHiddenReviews
                }
                HiddenReviewsToggle::Unavailable => return None,
            },
            Action::Ask => Offer::Ask,
            Action::FileIssue => Offer::FileIssue,
            Action::IssueFromLink => Offer::Typed(Typing::Link {
                kind: LinkKind::Tackle,
                project: self.project_row().map(ProjectRow::id),
                from: self.link_dir(),
            }),
            Action::NewAgent => Offer::NewAgent(self.open_place()?),
            Action::SwitchHarness => match &self.focus {
                Focus::View { worktree, view, .. } => {
                    let shelved = view.shelved.as_ref().filter(|shelved| shelved.has_agent)?;
                    let pr_page = shelved
                        .folder
                        .pull_request
                        .as_ref()
                        .or(worktree.pull_request.as_ref())
                        .map(|pr| pr.page.clone());
                    Offer::SwitchHarness(
                        ViewAt { worktree, view }.beside(),
                        shelved.folder.dir.clone(),
                        pr_page,
                    )
                }
                Focus::Machine
                | Focus::Project(_)
                | Focus::Worktree { .. }
                | Focus::Sleeping { .. }
                | Focus::NonTerminal { .. } => return None,
            },
            Action::SleepAgent => match self.view_row() {
                Some(ViewRow {
                    shelved: Some(shelved),
                    ..
                }) if shelved.has_agent => Offer::SleepView(shelved.id),
                _ => return None,
            },
            Action::WakeAgent => match &self.focus {
                Focus::Sleeping { view, .. } => Offer::WakeView(*view),
                Focus::Machine
                | Focus::Project(_)
                | Focus::Worktree { .. }
                | Focus::View { .. }
                | Focus::NonTerminal { .. } => return None,
            },
            Action::Agents => Offer::Shortcut(Shortcut::Agents),
            Action::SessionHistory => Offer::Shortcut(Shortcut::History),
            Action::QuickOpen => Offer::Shortcut(Shortcut::QuickOpen),
            Action::SearchSkills => match &self.focus {
                Focus::View { worktree, view, .. } => {
                    Offer::SearchSkills(SkillsIn::View(ViewAt { worktree, view }))
                }
                Focus::Worktree { worktree, .. }
                | Focus::Sleeping { worktree, .. }
                | Focus::NonTerminal { worktree, .. } => {
                    Offer::SearchSkills(SkillsIn::Worktree(worktree))
                }
                Focus::Machine | Focus::Project(_) => return None,
            },
            Action::FixLast => {
                let at = self.view_at()?;
                Offer::Last(at, at.view.key, &at.view.ran, Last::Fix)
            }
            Action::ExplainLast => {
                let at = self.view_at()?;
                Offer::Last(at, at.view.key, &at.view.ran, Last::Explain)
            }
            Action::CopySuggestedCommand => {
                let at = self.view_at()?;
                Offer::CopySuggestedCommand(at.view.key)
            }
            Action::BriefEvery => Offer::Brief(Briefed::Every),
            Action::BriefThis => Offer::Brief(self.brief_session()),
            Action::BriefHighlighted => match &self.focus {
                Focus::View { worktree, view, .. } => {
                    let session = worktree.place.project.listed().name().session().clone();
                    Offer::Brief(Briefed::Agent(self.machine.clone(), session, view.key))
                }
                Focus::Machine
                | Focus::Project(_)
                | Focus::Worktree { .. }
                | Focus::Sleeping { .. }
                | Focus::NonTerminal { .. } => Offer::Brief(self.brief_session()),
            },
            Action::Machines => Offer::Shortcut(Shortcut::Machines),
            Action::NewMachine => Offer::Typed(Typing::Machine),
            Action::ForgetMachine => match &self.machine {
                Machine::Remote(destination) => Offer::ForgetMachine(destination),
                Machine::Local => return None,
            },
            Action::PairPhone => Offer::PairPhone,
            Action::PairedDevices => Offer::PairedDevices,
            Action::RevokeDevice => Offer::RevokeDevice,
            Action::Forward => Offer::Forward,
            Action::Update => Offer::Update,
            Action::Rebase => Offer::Rebase(self.rebase_offer()?),
            Action::SourceControl => Offer::SourceControl(
                self.worktree_row()?.place.worktree,
                SourceControlIntent::Inspect,
            ),
            Action::StageAll => Offer::SourceControl(
                self.worktree_row()?.place.worktree,
                SourceControlIntent::StageAll,
            ),
            Action::UnstageAll => Offer::SourceControl(
                self.worktree_row()?.place.worktree,
                SourceControlIntent::UnstageAll,
            ),
            Action::RefreshGitStatus => Offer::SourceControl(
                self.worktree_row()?.place.worktree,
                SourceControlIntent::Refresh,
            ),
            Action::Commit => Offer::SourceControl(
                self.worktree_row()?.place.worktree,
                SourceControlIntent::Commit,
            ),
            Action::Push => Offer::SourceControl(
                self.worktree_row()?.place.worktree,
                SourceControlIntent::Push,
            ),
            Action::CreatePull => Offer::SourceControl(
                self.worktree_row()?.place.worktree,
                SourceControlIntent::CreatePull,
            ),
            Action::OpenPull => {
                self.worktree_row()?;
                Offer::OpenPull(self.pull_request())
            }
            Action::YankPull => {
                self.worktree_row()?;
                Offer::YankPull(self.pull_request())
            }
            Action::OpenIssue => {
                self.worktree_row()?;
                Offer::OpenIssue(self.issue())
            }
            Action::YankIssue => {
                self.worktree_row()?;
                Offer::YankIssue(self.issue())
            }
            Action::FixChecks => match &self.focus {
                Focus::View { worktree, view, .. } => {
                    Offer::FixChecks(ChecksIn::View(ViewAt { worktree, view }))
                }
                Focus::Worktree { worktree, .. }
                | Focus::Sleeping { worktree, .. }
                | Focus::NonTerminal { worktree, .. } => {
                    Offer::FixChecks(ChecksIn::Worktree(worktree))
                }
                Focus::Machine | Focus::Project(_) => return None,
            },
            Action::ReadAloud | Action::ReadFaster | Action::ReadSlower | Action::NormalSpeed => {
                Offer::Shortcut(action.shortcut().expect("voice commands have shortcuts"))
            }
            Action::ReadAgentLast => match &self.focus {
                Focus::View { view, .. }
                    if view
                        .shelved
                        .as_ref()
                        .is_some_and(|shelved| shelved.has_agent) =>
                {
                    Offer::ReadAgentLast(view.key)
                }
                _ => return None,
            },
            Action::PauseAloud | Action::StopAloud => {
                if !self.aloud_active {
                    return None;
                }
                Offer::Shortcut(action.shortcut().expect("voice commands have shortcuts"))
            }
            Action::Dictate => {
                if !self.can_dictate {
                    return None;
                }
                Offer::Shortcut(action.shortcut().expect("voice commands have shortcuts"))
            }
            Action::ShowTabs => {
                if self.arranged().is_none_or(|it| it.is(Arranged::Tabs)) {
                    return None;
                }
                let worktree = self.worktree_id()?;
                let view = self.view_row().map(ViewRow::view);
                Offer::Arrange(worktree, view, Arranged::Tabs)
            }
            Action::ShowPanes => {
                if self.arranged().is_none_or(|it| it.is(Arranged::Panes)) {
                    return None;
                }
                let worktree = self.worktree_id()?;
                let view = self.view_row().map(ViewRow::view);
                Offer::Arrange(worktree, view, Arranged::Panes)
            }
            Action::Collapse => Offer::Shortcut(Shortcut::Collapse),
            Action::Swap => Offer::Shortcut(Shortcut::Swap),
            Action::Grow => Offer::Shortcut(Shortcut::Grow),
            Action::Shrink => Offer::Shortcut(Shortcut::Shrink),
            Action::ZoomPane => match self.pane_layout {
                PaneLayout::Single => return None,
                PaneLayout::Split | PaneLayout::Zoomed => Offer::Shortcut(action.shortcut()?),
            },
            Action::TakeSize => {
                if !self.foreign_size.is_some_and(ForeignSize::can_take) {
                    return None;
                }
                Offer::Shortcut(Shortcut::TakeSize)
            }
            Action::SwapLeft
            | Action::SwapDown
            | Action::SwapUp
            | Action::SwapRight
            | Action::GrowLeft
            | Action::GrowDown
            | Action::GrowUp
            | Action::GrowRight
            | Action::ShrinkLeft
            | Action::ShrinkDown
            | Action::ShrinkUp
            | Action::ShrinkRight => match self.pane_layout {
                PaneLayout::Split => Offer::Shortcut(action.shortcut()?),
                PaneLayout::Single | PaneLayout::Zoomed => return None,
            },
            Action::WidenSidebar => Offer::Shortcut(Shortcut::WidenSidebar),
            Action::NarrowSidebar => Offer::Shortcut(Shortcut::NarrowSidebar),
            Action::Dashboard => Offer::Dashboard(self.worktree_id()),
            Action::DashboardResolveNeed => {
                (self.pane == ActivePane::DashboardNeed).then_some(Offer::DashboardResolveNeed)?
            }
            Action::DashboardToggleAutomationPause => (self.pane
                == ActivePane::DashboardAutomation)
                .then_some(Offer::DashboardToggleAutomationPause)?,
            Action::DashboardRunAutomationNow => (self.pane == ActivePane::DashboardAutomation)
                .then_some(Offer::DashboardRunAutomationNow)?,
            Action::FileEdit => self.file_offer(FileCommand::Edit)?,
            Action::FileSearch => self.file_offer(FileCommand::Search)?,
            Action::FileNextMatch => self.file_offer(FileCommand::NextMatch)?,
            Action::FilePrevMatch => self.file_offer(FileCommand::PrevMatch)?,
            Action::Board => Offer::Board(self.worktree_id(), BoardTab::Board),
            Action::Dependencies => Offer::Board(self.worktree_id(), BoardTab::Dependencies),
            Action::WorkSection => Offer::Section(Showing::Work),
            Action::FlowsSection => Offer::Section(Showing::Flows),
            Action::ReviewsSection => Offer::Section(Showing::Reviews),
            Action::OrchestratorsSection => Offer::Section(Showing::Orchestrators),
            Action::InboxSection => Offer::Section(Showing::Inbox),
            Action::InboxResolveNeed => match self.pane {
                ActivePane::Inbox(InboxPaneContext::Inbox { need: Some(id) }) => {
                    Offer::InboxResolveNeed(id)
                }
                ActivePane::Plain
                | ActivePane::Review { .. }
                | ActivePane::Findings(_)
                | ActivePane::DiffPanel(_)
                | ActivePane::DashboardNeed
                | ActivePane::DashboardAutomation
                | ActivePane::File(_)
                | ActivePane::WaitingOrders
                | ActivePane::Inbox(
                    InboxPaneContext::Inbox { need: None } | InboxPaneContext::Activity,
                )
                | ActivePane::Scrollback(_) => return None,
            },
            Action::InboxRefresh => {
                matches!(self.pane, ActivePane::Inbox(_)).then_some(Offer::InboxRefresh)?
            }
            Action::InboxToggleActivity => {
                matches!(self.pane, ActivePane::Inbox(_)).then_some(Offer::InboxToggleActivity)?
            }
            Action::InboxCycleActivityFilter => (self.pane
                == ActivePane::Inbox(InboxPaneContext::Activity))
            .then_some(Offer::InboxCycleActivityFilter)?,
            Action::ToggleMotion => Offer::ToggleMotion,
            Action::TalkOpen => Offer::Talk(talk::Asked::Open),
            Action::TalkNew => Offer::Talk(talk::Asked::Fresh),
            Action::TalkSpeaks => Offer::TalkSpeaks,
            Action::TalkHandsFree => Offer::TalkHandsFree,
            Action::TalkInterrupt => Offer::TalkInterrupt,
            Action::Quit => Offer::Quit,
            Action::Dismiss => Offer::Log(LogCommand::Dismiss),
            Action::PauseToasts => Offer::Log(LogCommand::TogglePause),
            Action::ToggleMute => Offer::ToggleMute(self.within()),
            Action::LogOpen => Offer::Log(LogCommand::Open),
            Action::LogClose => Offer::Log(LogCommand::Close),
            Action::LogYank => Offer::Log(LogCommand::Yank),
            Action::Reorder => {
                if self.origin != Origin::Sidebar {
                    return None;
                }
                Offer::Reorder(self.reorder?)
            }
            Action::Search
            | Action::NeedsYou
            | Action::PastedWorktree
            | Action::PastedReview
            | Action::PastedTackle
            | Action::PastedShip
            | Action::ViewLeft
            | Action::ViewDown
            | Action::ViewUp
            | Action::ViewRight
            | Action::WindowMove
            | Action::NormalMode
            | Action::LockMode
            | Action::Menu
            | Action::Palette => return None,
        };
        Some(offer)
    }

    fn file_offer(&self, command: FileCommand) -> Option<Offer<'_>> {
        match self.pane {
            ActivePane::File(file) if file.fits(command) => Some(Offer::FileCommand(command)),
            _ => None,
        }
    }

    fn rebase_offer(&self) -> Option<Rebases<'_>> {
        if let Focus::View { worktree, view, .. } = &self.focus
            && let Some(Folder {
                dir,
                branch: Some(branch),
                repository: Some(_),
                ..
            }) = view.cwd()
        {
            let beside = Beside {
                session: worktree.place.project.listed().clone(),
                view: view.view(),
            };
            return Some(Rebases::View(beside, dir, branch));
        }
        let worktree = self.worktree_row()?;
        worktree.repository.as_ref()?;
        let branch = worktree.branch.as_ref()?;
        Some(Rebases::Worktree(worktree, branch))
    }

    #[must_use]
    pub fn project(&self) -> Option<ProjectRow> {
        self.project_row().cloned()
    }

    #[must_use]
    pub fn worktree_id(&self) -> Option<WorktreeId> {
        self.worktree_row().map(|worktree| worktree.place.worktree)
    }

    #[must_use]
    pub fn arranged(&self) -> Option<Grouped> {
        self.worktree_row().and_then(|worktree| worktree.arranged)
    }

    fn pull_request(&self) -> Option<&PullRequest> {
        match &self.focus {
            Focus::View { worktree, view, .. } => view
                .cwd()
                .and_then(|folder| folder.pull_request.as_ref())
                .or(worktree.pull_request.as_ref()),
            Focus::Worktree { worktree, .. }
            | Focus::Sleeping { worktree, .. }
            | Focus::NonTerminal { worktree, .. } => worktree.pull_request.as_ref(),
            Focus::Machine | Focus::Project(_) => None,
        }
    }

    fn open_pull_target(&self) -> Option<(&PullPage, &Dir)> {
        let (pull_request, dir) = match &self.focus {
            Focus::View { worktree, view, .. } => {
                if let Some(folder) = view.cwd()
                    && let Some(pull_request) = folder.pull_request.as_ref()
                {
                    (pull_request, &folder.dir)
                } else {
                    (worktree.pull_request.as_ref()?, &worktree.folder)
                }
            }
            Focus::Worktree { worktree, .. }
            | Focus::Sleeping { worktree, .. }
            | Focus::NonTerminal { worktree, .. } => {
                (worktree.pull_request.as_ref()?, &worktree.folder)
            }
            Focus::Machine | Focus::Project(_) => return None,
        };
        pull_request.is_open().then_some((&pull_request.page, dir))
    }

    fn issue(&self) -> Option<&Issue> {
        match &self.focus {
            Focus::View { worktree, view, .. } => view
                .cwd()
                .and_then(|folder| folder.issue.as_ref())
                .or(worktree.issue.as_ref()),
            Focus::Worktree { worktree, .. }
            | Focus::Sleeping { worktree, .. }
            | Focus::NonTerminal { worktree, .. } => worktree.issue.as_ref(),
            Focus::Machine | Focus::Project(_) => None,
        }
    }

    pub fn link(&self) -> Result<PageLink, String> {
        let open = self
            .pull_request()
            .filter(|pull_request| !matches!(pull_request.state, State::Closed));
        match (open, self.issue()) {
            (Some(pull_request), issue) => {
                github_pull_link(Some(pull_request)).or_else(|why| match issue {
                    Some(issue) => issue_link(Some(issue)),
                    None => Err(why),
                })
            }
            (None, Some(issue)) => issue_link(Some(issue)),
            (None, None) => Err(NO_LINK.to_owned()),
        }
    }

    fn worktree_flow(&self) -> Option<(WorktreeId, Option<&FlowRow>)> {
        self.worktree_row()
            .map(|worktree| (worktree.place.worktree, worktree.flow.as_deref()))
    }

    #[must_use]
    pub fn cwd(&self) -> Option<&Dir> {
        match &self.focus {
            Focus::View { view, .. } => view.cwd().map(|folder| &folder.dir),
            Focus::Worktree { worktree, .. }
            | Focus::Sleeping { worktree, .. }
            | Focus::NonTerminal { worktree, .. } => Some(&worktree.folder),
            Focus::Machine | Focus::Project(_) => None,
        }
    }

    #[must_use]
    pub fn link_dir(&self) -> Option<Dir> {
        self.cwd().cloned().or_else(|| self.project_dir().cloned())
    }

    fn in_repository(&self) -> Option<(&Dir, &str)> {
        if let Some(row) = self.view_row()
            && let Some(Folder {
                dir,
                repository: Some(repository),
                ..
            }) = row.cwd()
        {
            return Some((dir, repository.as_str()));
        }
        let worktree = self.worktree_row()?;
        Some((&worktree.folder, worktree.repository.as_deref()?))
    }

    fn repository_name(&self) -> &str {
        self.in_repository()
            .map_or("", |(_, home)| prunes::name_of(home))
    }

    #[must_use]
    pub fn repository(&self) -> Option<Repository> {
        let (dir, home) = self.in_repository()?;
        let (on, name) = (self.machine.clone(), prunes::name_of(home).to_owned());
        Some(Repository {
            on,
            dir: dir.clone(),
            home: home.to_owned(),
            name,
        })
    }

    fn merged_in(&self) -> Option<Dir> {
        self.in_repository().map(|(dir, _)| dir.clone())
    }

    #[must_use]
    pub fn branch(&self) -> Option<&str> {
        match &self.focus {
            Focus::View { view, .. } => view.cwd()?.branch.as_ref().map(Said::as_str),
            Focus::Worktree { worktree, .. }
            | Focus::Sleeping { worktree, .. }
            | Focus::NonTerminal { worktree, .. } => worktree.branch.as_ref().map(Said::as_str),
            Focus::Machine | Focus::Project(_) => None,
        }
    }

    fn brief_session(&self) -> Briefed {
        if let Some(project) = self.project_row() {
            return Briefed::Session(
                self.machine.clone(),
                project.listed().name().session().clone(),
            );
        }
        Briefed::Machine(self.machine.clone())
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Origin {
    Sidebar,
    Views,
}

#[must_use]
pub fn spelled(action: Action, origin: Origin) -> String {
    if let Some((code, modifiers)) = action.chord() {
        return Label::Key(code, modifiers).to_string();
    }
    if origin == Origin::Sidebar
        && let Some(key) = action.sidebar_key()
    {
        return key.to_string();
    }
    let (code, modifiers) = actions::LEADER;
    let menu = Label::Key(code, modifiers);
    let sidebar_menu = Label::char(SIDEBAR_MENU);
    match (action.placement(), origin) {
        (Placement::Sidebar(command), _) => command.key().to_string(),
        (Placement::Pasted(key), _) => key.to_string(),
        (Placement::Leaf { domain, .. }, Origin::Sidebar) => {
            format!("{sidebar_menu} {}", domain.key())
        }
        (Placement::Leaf { domain, .. }, Origin::Views) => format!("{menu} {}", domain.key()),
        (Placement::Sub { domain, key, .. }, Origin::Sidebar) => {
            format!("{sidebar_menu} {} {key}", domain.key())
        }
        (Placement::Sub { domain, key, .. }, Origin::Views) => {
            format!("{menu} {} {key}", domain.key())
        }
        (Placement::Scoped(spec), _) => Label::Key(spec.chord.0, spec.chord.1).to_string(),
    }
}

#[must_use]
pub fn spelled_leaf(domain: Domain, action: Action, origin: Origin) -> String {
    if let Some((code, modifiers)) = action.chord() {
        return Label::Key(code, modifiers).to_string();
    }
    if origin == Origin::Sidebar
        && let Some(key) = action.sidebar_key()
    {
        return key.to_string();
    }
    let (code, modifiers) = actions::LEADER;
    let menu = Label::Key(code, modifiers);
    let sidebar_menu = Label::char(SIDEBAR_MENU);
    match origin {
        Origin::Sidebar => format!("{sidebar_menu} {}", domain.key()),
        Origin::Views => format!("{menu} {}", domain.key()),
    }
}

#[must_use]
pub fn whence(work: &Work) -> String {
    match work {
        Work::Link(link) => link.repository(),
        Work::Linear(linear) => linear.workspace().to_owned(),
        Work::File(file) => sidebar::short_cwd(file.path()),
    }
}

fn start_skill(
    harness: Harness,
    on: &Machine,
    place: &Resolves,
    skill: NameRef<'_>,
) -> Result<Done, String> {
    let argv = agents::on_skill(harness, skill, None);
    let opens = Opens::Command(argv.map_err(|why| format!("menu: {skill}: {why}"))?);
    Ok(place.open(on, opens, Placing::Tab))
}

fn started_skill(
    keys: &Keys,
    on: &Machine,
    place: OpenPlace<'_>,
    skill: NameRef<'_>,
) -> Result<Done, String> {
    start_skill(keys.agent.harness(), on, &place.resolves(), skill)
}

fn unstarted(what: impl std::fmt::Display, why: &str) -> Done {
    Done::Wrong(format!("menu: {what}: {why}"))
}

const ASKS_FIRST: [Action; 4] = [
    Action::CloseTerminal,
    Action::CloseWorktree,
    Action::CloseProject,
    Action::DeleteMerged,
];

const _: () = {
    let mut at = 0;
    while at < ASKS_FIRST.len() {
        assert!(
            ASKS_FIRST[at].sub_key().is_some(),
            "an action that asks first is said yes to with its menu sub-key"
        );
        at += 1;
    }
};

fn yes_key(action: Action) -> char {
    assert!(ASKS_FIRST.contains(&action), "{action:?} asks no question");
    action
        .sub_key()
        .expect("an action that asks first has a menu sub-key")
}

#[derive(Clone, Debug, PartialEq, Eq)]
struct Beside {
    session: Listed,
    view: ViewKey,
}

enum Rebases<'t> {
    View(Beside, &'t Dir, &'t Said),
    Worktree(&'t WorktreeRow, &'t Said),
}

#[derive(Clone, Debug, PartialEq, Eq)]
enum Resolves {
    Beside(Beside),
    In(WorktreeId),
}

impl Resolves {
    fn open(&self, on: &Machine, opens: Opens, placing: Placing) -> Done {
        match self {
            Resolves::Beside(Beside { session, view, .. }) => Done::Open {
                on: on.clone(),
                placing,
                session: session.clone(),
                view: *view,
                opens,
            },
            Resolves::In(worktree) => Done::OpenIn {
                on: on.clone(),
                placing,
                worktree: *worktree,
                opens,
            },
        }
    }
}

impl Rebases<'_> {
    fn asked(&self) -> (Resolves, Dir, Said) {
        match self {
            Rebases::View(beside, dir, branch) => (
                Resolves::Beside(beside.clone()),
                (*dir).clone(),
                (*branch).clone(),
            ),
            Rebases::Worktree(row, branch) => (
                Resolves::In(row.place.worktree),
                row.folder.clone(),
                (*branch).clone(),
            ),
        }
    }
}

fn open_pull_page(pull_request: Option<&PullRequest>, subject: &str) -> Result<PullPage, String> {
    let Some(PullRequest { page, state, .. }) = pull_request else {
        return Err(format!(
            "menu: gh has found no pull request of {subject}'s branch"
        ));
    };
    let pull = page.number();
    match state {
        State::Open { .. } => Ok(page.clone()),
        State::Merged => Err(format!("menu: {pull} is merged")),
        State::Closed => Err(format!("menu: {pull} is closed")),
    }
}

fn github_pull_link(pull_request: Option<&PullRequest>) -> Result<PageLink, String> {
    let Some(pull_request) =
        pull_request.filter(|pull_request| !matches!(pull_request.state, State::Closed))
    else {
        return Err("no pull request on this branch".to_owned());
    };
    PageLink::of_pull(&pull_request.page).ok_or_else(|| {
        format!(
            "{}: luned says no link of it on github.com",
            pull_request.page.number()
        )
    })
}

fn issue_link(issue: Option<&Issue>) -> Result<PageLink, String> {
    let Some(issue) = issue else {
        return Err("no issue on this branch".to_owned());
    };
    let page = issue.page();
    PageLink::of_issue(&page)
        .ok_or_else(|| format!("{}: luned says no link of it on github.com", issue.label()))
}

impl ViewRow {
    #[must_use]
    pub fn view(&self) -> ViewKey {
        ViewKey::of(self.key)
    }

    #[must_use]
    pub fn cwd(&self) -> Option<&Folder> {
        self.shelved.as_ref().map(|it| &*it.folder)
    }

    fn folder(&self) -> Result<&Folder, String> {
        let view = view_named(self.view());
        self.cwd().ok_or_else(|| {
            format!("menu: lune does not know yet where {view} works; try again in a moment")
        })
    }
}

pub enum InteractiveDid {
    Interactive(InteractiveMenu, InteractiveWants),
    CheckCloned {
        menu: InteractiveMenu,
        project: ProjectId,
    },
    Waiting(WaitingMenu, WaitingWants),
    Plan(PlanningMenu),
    Pulls(Pulling),
    Unread(Machine, ProjectId, ViewId),
    Section(Showing),
    ToggleHiddenReviews,
    ToggleInboxActivity,
    CycleInboxActivityFilter,
    ClearOvernightOrders,
    Reorder(ReorderKind),
    Closed(Done),
}

pub enum PlannedDid {
    Ask(Box<InteractiveMenu>),
    Closed(Done),
}

pub enum SweptDid {
    Swept(Box<InteractiveMenu>),
    Closed(Done),
}

pub enum PulledDid {
    Ask(Box<InteractiveMenu>),
    Opening(Box<MakingMenu>, MakingWants),
    Closed(Done),
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Watched {
    Shown,
    Behind,
}

#[derive(Debug, PartialEq, Eq)]
pub enum PullWants {
    Pull(Work, Wanted),
    ResolveIssue {
        dir: Dir,
        number: github::IssueNumber,
    },
}

pub struct Pulling {
    making: MakingMenu,
    first: PullWants,
    of: String,
}

impl Pulling {
    #[must_use]
    pub fn number(&self) -> MenuId {
        self.making.number
    }

    #[must_use]
    pub fn context(&self) -> &Context {
        &self.making.context
    }

    #[must_use]
    pub fn of(&self) -> &str {
        &self.of
    }

    #[must_use]
    pub fn pulls(&self) -> &Pulls {
        match &self.making.stage {
            MakingStage::ResolvingIssue { pulls, .. } | MakingStage::Pulling { pulls, .. } => pulls,
            MakingStage::OpeningPulled { .. } => unreachable!("a Pulling has not yet opened"),
        }
    }

    #[must_use]
    pub fn into_parts(self) -> (MakingMenu, PullWants) {
        (self.making, self.first)
    }
}

#[derive(Debug, PartialEq, Eq)]
pub enum InteractiveWants {
    Nothing,
    Keep(Harness),
    KeepLaunch(Harness, LaunchOptions),
    Skills {
        dir: Dir,
        agent: Harness,
        ask: skills::AskId,
    },
    Refind {
        dir: Dir,
        agent: Harness,
        ask: skills::AskId,
    },
}

#[derive(Debug, PartialEq, Eq)]
pub enum WaitingWants {
    Prunes {
        dir: Dir,
    },
    Prune {
        dir: Dir,
        agreed: BTreeSet<prunes::Deleting>,
    },
    Rebase {
        dir: Dir,
        branch: Said,
    },
    Printed {
        session: Listed,
        terminal: TerminalKey,
        ended: Ended,
    },
    Checks {
        page: PullPage,
    },
    Handoff {
        terminal: TerminalKey,
        cwd: Dir,
        pr_page: Option<PullPage>,
    },
}

#[derive(Debug, PartialEq, Eq)]
pub enum MakingWants {
    Make {
        cwd: Dir,
        name: String,
        agent: Option<Argv>,
    },
    MakeAndStartFlow {
        cwd: Dir,
        name: String,
        harness: FlowHarness,
        start: FlowStart,
    },
}

#[derive(Debug, PartialEq, Eq)]
pub enum Done {
    Nothing,
    Wrong(String),
    Go(Machine, Place),
    Act(Machine, Act),
    Brief(Briefed),
    CopySuggestedCommand(Machine, TerminalKey),
    ReadAgentLast(Machine, TerminalKey),
    Ask(Box<Context>),
    FileIssue(Machine),
    AckPull {
        on: Machine,
        page: PullPage,
        dir: Dir,
    },
    PostReviewComments {
        on: Machine,
        page: GitHubPullPage,
        dir: Dir,
    },
    SetReviewHidden {
        on: Machine,
        page: GitHubPullPage,
        hidden: bool,
    },
    UnwatchReview {
        on: Machine,
        page: GitHubPullPage,
    },
    Ssh(Destination),
    Forget(Destination),
    PromoteScratch {
        on: Machine,
        dir: Dir,
        folder: luned::repositories::NewFolder,
    },
    Worktree(Machine, ProjectId, Branch),
    WorktreeAt(Machine, crate::worktrees::Folder, Branch),
    NewWorktreeIn(Machine),
    OpenWorktree(Machine, ProjectRow),
    Browse(PageLink),
    Copy(PageLink),
    Shortcut(Shortcut),
    Pull {
        on: Machine,
        project: Option<ProjectId>,
        target: PullTarget,
        pulls: Pulls,
    },
    Open {
        on: Machine,
        placing: Placing,
        session: Listed,
        view: ViewKey,
        opens: Opens,
    },
    Welcome {
        on: Machine,
        worktree: WorktreeId,
        view: Option<ViewKey>,
    },
    Review {
        on: Machine,
        worktree: WorktreeId,
        view: Option<ViewKey>,
    },
    OpenFindings {
        on: Machine,
        worktree: WorktreeId,
    },
    PastReviews,
    ReviewCommand(ReviewCommand),
    ReviewDiffCommand(ReviewDiffCommand),
    DiffPanel {
        on: Machine,
        worktree: WorktreeId,
    },
    DiffPanelCommand(DiffPanelCommand),
    SourceControl {
        on: Machine,
        worktree: WorktreeId,
        intent: SourceControlIntent,
    },
    Dashboard {
        on: Machine,
        worktree: Option<WorktreeId>,
    },
    DashboardResolveNeed,
    DashboardToggleAutomationPause,
    DashboardRunAutomationNow,
    ResolveNeed(crate::dashboard::NeedTarget),
    RefreshInbox,
    FileCommand(FileCommand),
    ScrollbackCommand(ScrollbackCommand),
    Board {
        on: Machine,
        worktree: Option<WorktreeId>,
        tab: BoardTab,
    },
    ToggleMotion,
    ToggleMute {
        on: Machine,
        within: Within,
    },
    Talk(talk::Asked),
    TalkSpeaks,
    TalkHandsFree,
    TalkInterrupt,
    Arrange {
        on: Machine,
        worktree: WorktreeId,
        view: Option<ViewKey>,
        arranged: Arranged,
    },
    OpenIn {
        on: Machine,
        placing: Placing,
        worktree: WorktreeId,
        opens: Opens,
    },
    StartFlow {
        on: Machine,
        worktree: WorktreeId,
        harness: FlowHarness,
        start: FlowStart,
        go: Option<Place>,
    },
    ControlFlow {
        on: Machine,
        worktree: WorktreeId,
        control: FlowControl,
        harness: Option<FlowHarness>,
    },
    SetFlowHold {
        on: Machine,
        worktree: WorktreeId,
        change: Box<HoldChange>,
    },
    MoveFlow {
        on: Machine,
        asked: FlowMove,
    },
    RemoveOvernightOrder {
        on: Machine,
        issue: GitHubIssuePage,
    },
    RemoveOvernightOrders {
        on: Machine,
        issues: Vec<GitHubIssuePage>,
    },
    PruneOvernightQueues {
        machines: Vec<Machine>,
    },
    Said(String),
    Warned(String),
    Rename(Machine, Rename),
    SleepView(Machine, ViewId),
    WakeView(Machine, ViewId),
    Log(LogCommand),
    PairPhone,
    PairedDevices,
    RevokeDevice,
    Forward,
    Update,
    Quit,
}

#[derive(Debug, PartialEq, Eq)]
pub enum Briefed {
    Every,
    Machine(Machine),
    Session(Machine, SessionName),
    Agent(Machine, SessionName, TerminalKey),
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum LaunchOption {
    Model,
    Effort,
    Mode,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Choice {
    Key(KeyEvent),
    AllKeys,
    Skill(Name),
    Flow(WorktreeId),
    FlowHarness(FlowHarness),
    MenuEntry(char),
    Launch(LaunchOption),
    Pull(Pull),
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct MenuId(NonZeroU64);

impl MenuId {
    #[must_use]
    pub(crate) fn first() -> MenuId {
        MenuId(NonZeroU64::MIN)
    }

    #[must_use]
    pub(crate) fn next(self) -> MenuId {
        MenuId(self.0.checked_add(1).expect("menu ids do not wrap"))
    }

    #[cfg(test)]
    #[must_use]
    pub(crate) fn of(id: u64) -> MenuId {
        MenuId(NonZeroU64::new(id).expect("test menu id is non-zero"))
    }
}

impl fmt::Display for MenuId {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        self.0.fmt(f)
    }
}

pub enum Menu {
    Interactive(InteractiveMenu),
    Waiting(WaitingMenu),
}

pub struct InteractiveMenu {
    number: MenuId,
    context: Context,
    stage: InteractiveStage,
    skills_asked: Option<skills::AskId>,
}

fn next_skills_ask(last: &mut Option<skills::AskId>) -> skills::AskId {
    let next = last.map_or_else(skills::AskId::first, skills::AskId::next);
    *last = Some(next);
    next
}

pub struct PlanningMenu {
    number: MenuId,
    context: Context,
    keys: Keys,
    close: Close,
    agreed: Option<Plan>,
    skills_asked: Option<skills::AskId>,
}

impl PlanningMenu {
    #[must_use]
    pub fn machine(&self) -> &Machine {
        self.context.machine()
    }

    #[must_use]
    pub fn session(&self) -> &Listed {
        &self.close.session
    }

    #[must_use]
    pub fn scope(&self) -> Scope {
        self.close.scope
    }

    #[must_use]
    pub fn planned(self, plan: Result<Plan, String>) -> PlannedDid {
        let PlanningMenu {
            number,
            context,
            keys,
            close,
            agreed,
            skills_asked,
        } = self;
        let plan = match plan {
            Ok(plan) => plan,
            Err(reason) => return PlannedDid::Closed(Done::Wrong(reason)),
        };
        let asks = if agreed.as_ref() == Some(&plan) {
            None
        } else {
            plan.question()
        };
        if let Some(asks) = asks {
            let stage = InteractiveStage::Asking {
                keys,
                close,
                plan,
                asks,
            };
            return PlannedDid::Ask(Box::new(InteractiveMenu {
                number,
                context,
                stage,
                skills_asked,
            }));
        }
        PlannedDid::Closed(Done::Act(context.machine().clone(), plan.into_act()))
    }
}

pub struct WaitingMenu {
    number: MenuId,
    context: Context,
    keys: Keys,
    skills_asked: Option<skills::AskId>,
    wait: Wait,
}

pub struct MakingMenu {
    number: MenuId,
    context: Context,
    stage: MakingStage,
}

pub struct SweepingMenu {
    number: MenuId,
    context: Context,
    keys: Keys,
    dir: Dir,
    skills_asked: Option<skills::AskId>,
}

pub struct PruningMenu {
    number: MenuId,
    context: Context,
    keys: Keys,
    dir: Dir,
    skills_asked: Option<skills::AskId>,
}

pub struct ReadingMenu {
    context: Context,
    keys: Keys,
    last: Last,
    beside: Beside,
    ended: Ended,
}

pub struct FetchingMenu {
    context: Context,
    keys: Keys,
    resolves: Resolves,
    page: PullPage,
}

pub struct RebasingMenu {
    context: Context,
    keys: Keys,
    resolves: Resolves,
    branch: Said,
}

pub struct HandoffMenu {
    context: Context,
    beside: Beside,
    harness: Harness,
    options: LaunchOptions,
}

pub struct ResolvingIssueMenu {
    number: MenuId,
    context: Context,
    issue: github::IssueNumber,
    pulls: Pulls,
}

pub struct PullingMenu {
    number: MenuId,
    context: Context,
    work: Work,
    pulls: Pulls,
}

#[derive(Default)]
struct ModelEdit {
    input: String,
    wrong: Option<String>,
}

impl ModelEdit {
    fn typed(&mut self, typed: impl IntoIterator<Item = char>) {
        self.wrong = None;
        for c in typed.into_iter().filter(|c| !c.is_control()) {
            if self.input.len() > MODEL_BYTES_MAX {
                return;
            }
            self.input.push(c);
        }
    }

    fn shown(&self, columns: usize) -> String {
        let mut shown = self.input.clone();
        while shown.width() > columns && !shown.is_empty() {
            shown.remove(0);
        }
        shown
    }

    fn model(&self) -> Result<Option<ModelName>, String> {
        let typed = self.input.trim();
        if typed.is_empty() {
            return Ok(None);
        }
        typed.parse().map(Some)
    }
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
enum LaunchFocus {
    #[default]
    Submit,
    Agent,
    Model,
    Effort,
    Mode,
}

impl LaunchFocus {
    const ALL: [LaunchFocus; 5] = [
        LaunchFocus::Submit,
        LaunchFocus::Agent,
        LaunchFocus::Model,
        LaunchFocus::Effort,
        LaunchFocus::Mode,
    ];

    fn step(self, forward: bool) -> LaunchFocus {
        let index = LaunchFocus::ALL
            .into_iter()
            .position(|item| item == self)
            .expect("LaunchFocus::ALL contains every variant");
        LaunchFocus::ALL[step_index(index, LaunchFocus::ALL.len(), forward)]
    }

    const fn option(self) -> Option<LaunchOption> {
        match self {
            LaunchFocus::Model => Some(LaunchOption::Model),
            LaunchFocus::Effort => Some(LaunchOption::Effort),
            LaunchFocus::Mode => Some(LaunchOption::Mode),
            LaunchFocus::Submit | LaunchFocus::Agent => None,
        }
    }
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
enum PullFocus {
    #[default]
    First,
    Second,
    Third,
    Agent,
    Option(LaunchOption),
}

impl PullFocus {
    const WITH_LAUNCH: [PullFocus; 7] = [
        PullFocus::First,
        PullFocus::Second,
        PullFocus::Third,
        PullFocus::Agent,
        PullFocus::Option(LaunchOption::Model),
        PullFocus::Option(LaunchOption::Effort),
        PullFocus::Option(LaunchOption::Mode),
    ];
    const WITHOUT_LAUNCH: [PullFocus; 4] = [
        PullFocus::First,
        PullFocus::Second,
        PullFocus::Third,
        PullFocus::Agent,
    ];

    const fn rows(launches_agent: bool) -> &'static [PullFocus] {
        if launches_agent {
            &PullFocus::WITH_LAUNCH
        } else {
            &PullFocus::WITHOUT_LAUNCH
        }
    }

    const fn last(launches_agent: bool) -> PullFocus {
        if launches_agent {
            PullFocus::Option(LaunchOption::Mode)
        } else {
            PullFocus::Agent
        }
    }

    fn step(self, launches_agent: bool, forward: bool) -> PullFocus {
        let rows = PullFocus::rows(launches_agent);
        assert_ne!(rows, []);
        let index = rows
            .iter()
            .position(|&item| item == self)
            .expect("PullFocus is valid for the current work item");
        rows[step_index(index, rows.len(), forward)]
    }

    const fn offer_index(self) -> Option<usize> {
        match self {
            PullFocus::First => Some(0),
            PullFocus::Second => Some(1),
            PullFocus::Third => Some(2),
            PullFocus::Agent | PullFocus::Option(_) => None,
        }
    }

    const fn launch_option(self) -> Option<LaunchOption> {
        match self {
            PullFocus::Option(option) => Some(option),
            PullFocus::First | PullFocus::Second | PullFocus::Third | PullFocus::Agent => None,
        }
    }
}

const fn pull_cursor_active(shortcuts: SingleKeyShortcuts, navigated: bool) -> bool {
    !matches!(shortcuts, SingleKeyShortcuts::Enabled) || navigated
}

struct LaunchForm {
    choices: LaunchChoices,
    editing: Option<ModelEdit>,
}

impl LaunchForm {
    const fn new(choices: LaunchChoices) -> Self {
        LaunchForm {
            choices,
            editing: None,
        }
    }

    const fn editing(&self) -> bool {
        self.editing.is_some()
    }

    fn pick(
        &mut self,
        harness: Harness,
        change: impl FnOnce(&mut LaunchOptions),
    ) -> InteractiveWants {
        let mut options = self.choices.picked(harness).clone();
        change(&mut options);
        self.choices
            .pick(harness, options.clone())
            .expect("the menu picks only what the harness takes");
        InteractiveWants::KeepLaunch(harness, options)
    }

    fn activate(&mut self, harness: Harness, option: LaunchOption) -> InteractiveWants {
        match option {
            LaunchOption::Model => {
                let model = self.choices.picked(harness).model.as_ref();
                self.editing = Some(ModelEdit {
                    input: model.map(ModelName::to_string).unwrap_or_default(),
                    wrong: None,
                });
                InteractiveWants::Nothing
            }
            LaunchOption::Effort => self.pick(harness, |options| {
                options.effort = Effort::next_for_harness(options.effort, harness);
            }),
            LaunchOption::Mode => self.pick(harness, |options| {
                options.permission_mode = PermissionMode::next_of(options.permission_mode);
            }),
        }
    }

    fn key(
        &mut self,
        harness: Harness,
        key: &KeyEvent,
        shortcuts: SingleKeyShortcuts,
    ) -> Option<InteractiveWants> {
        if let Some(edit) = self.editing.take() {
            return Some(self.key_editing(harness, edit, key));
        }
        match PaneKey::of(key, shortcuts) {
            PaneKey::Shortcut('m') => Some(self.activate(harness, LaunchOption::Model)),
            PaneKey::Shortcut('e') => Some(self.activate(harness, LaunchOption::Effort)),
            PaneKey::Shortcut('p') => Some(self.activate(harness, LaunchOption::Mode)),
            _ => None,
        }
    }

    fn key_editing(
        &mut self,
        harness: Harness,
        mut edit: ModelEdit,
        key: &KeyEvent,
    ) -> InteractiveWants {
        if key.kind == KeyEventKind::Release {
            self.editing = Some(edit);
            return InteractiveWants::Nothing;
        }
        if closes(key) {
            if key.kind == KeyEventKind::Press {
                return InteractiveWants::Nothing;
            }
            self.editing = Some(edit);
            return InteractiveWants::Nothing;
        }
        match key.code {
            KeyCode::Enter if key.kind == KeyEventKind::Press => match edit.model() {
                Ok(model) => return self.pick(harness, |options| options.model = model),
                Err(why) => edit.wrong = Some(why),
            },
            KeyCode::Backspace => {
                edit.input.pop();
                edit.wrong = None;
            }
            KeyCode::Char(c)
                if !key
                    .modifiers
                    .intersects(KeyModifiers::CONTROL | KeyModifiers::ALT) =>
            {
                edit.typed([c]);
            }
            _ => {}
        }
        self.editing = Some(edit);
        InteractiveWants::Nothing
    }

    fn paste(&mut self, text: &str) -> bool {
        let Some(edit) = &mut self.editing else {
            return false;
        };
        edit.typed(text.chars());
        true
    }

    fn render_lines(
        &self,
        harness: Harness,
        width: usize,
        shortcuts: SingleKeyShortcuts,
        focused: Option<LaunchOption>,
        body: &mut Vec<Line<'static>>,
        spots: &mut Spots<Choice>,
    ) -> Option<(usize, u16)> {
        let inner = width.saturating_sub(1);
        let options = [
            ('m', LaunchOption::Model, "Model"),
            ('e', LaunchOption::Effort, "Effort"),
            ('p', LaunchOption::Mode, "Mode"),
        ];
        let keys = ['m', 'e', 'p'];
        let focused_index = focused.map(|opt| match opt {
            LaunchOption::Model => 0,
            LaunchOption::Effort => 1,
            LaunchOption::Mode => 2,
        });
        let (key_labels, column) = menu_key_badges(&keys, focused_index, shortcuts);
        let picked = self.choices.picked(harness);
        let default = self.choices.default_of(harness);
        let model = match &self.editing {
            Some(edit) => edit.shown(launch_option_room("Model", column, inner).saturating_sub(1)),
            None => picked_or_default(
                picked.model.as_ref().map(ModelName::as_str),
                default.model.as_ref().map(ModelName::as_str),
                launch_option_room("Model", column, inner),
            ),
        };
        let text_cursor = self.editing.as_ref().map(|_| {
            let column_at = launch_option_lead("Model", column) + model.width();
            (body.len(), u16::try_from(column_at).unwrap_or(u16::MAX))
        });
        let effort = picked_or_default(
            picked.effort.map(Effort::as_str),
            default.effort.map(Effort::as_str),
            launch_option_room("Effort", column, inner),
        );
        let mode = picked_or_default(
            picked.permission_mode.map(PermissionMode::label),
            default.permission_mode.map(PermissionMode::label),
            launch_option_room("Mode", column, inner),
        );
        let values = [model, effort, mode];
        for (((_, option, label), key_label), value) in
            options.into_iter().zip(key_labels).zip(values)
        {
            spots.add(body.len(), 0..width, Choice::Launch(option));
            let mut line = launch_option_line(&key_label, column, label, &value, inner);
            if focused == Some(option) {
                line = line.style(Style::new().bg(BOX_HIGHLIGHT));
            }
            body.push(line);
        }
        if let Some(notice) = self.choices.resolved(harness).permission_notice(harness) {
            body.extend(wrap(&notice, width, Style::new().fg(TAG)));
        }
        if let Some(wrong) = self.editing.as_ref().and_then(|edit| edit.wrong.as_ref()) {
            body.extend(wrap(wrong, width, Style::new().fg(moonlight::RED)));
        }
        text_cursor
    }
}

enum LaunchKeyResult {
    Stay(InteractiveWants),
    Back,
    Close,
    Submit,
}

fn drive_launch_form(
    keys: &mut Keys,
    focus: &mut LaunchFocus,
    key: &KeyEvent,
    shortcuts: SingleKeyShortcuts,
) -> LaunchKeyResult {
    let harness = keys.agent.harness();
    if keys.launch.editing() {
        let wants = keys
            .launch
            .key(harness, key, shortcuts)
            .unwrap_or(InteractiveWants::Nothing);
        return LaunchKeyResult::Stay(wants);
    }
    if closes(key) {
        return LaunchKeyResult::Close;
    }
    if *focus == LaunchFocus::Submit {
        if is_enter_press(key) {
            return LaunchKeyResult::Submit;
        }
    } else if is_activate_key(key) {
        let wants = match *focus {
            LaunchFocus::Submit => unreachable!("Submit handled above"),
            LaunchFocus::Agent => {
                keys.agent = keys.agent.next();
                InteractiveWants::Keep(keys.agent.harness())
            }
            LaunchFocus::Model => keys.launch.activate(harness, LaunchOption::Model),
            LaunchFocus::Effort => keys.launch.activate(harness, LaunchOption::Effort),
            LaunchFocus::Mode => keys.launch.activate(harness, LaunchOption::Mode),
        };
        return LaunchKeyResult::Stay(wants);
    }
    if let Some(wants) = keys.launch.key(harness, key, shortcuts) {
        return LaunchKeyResult::Stay(wants);
    }
    match PaneKey::of(key, shortcuts) {
        PaneKey::Bare(KeyCode::Backspace) => LaunchKeyResult::Back,
        PaneKey::Bare(KeyCode::Tab) => {
            keys.agent = keys.agent.next();
            LaunchKeyResult::Stay(InteractiveWants::Keep(keys.agent.harness()))
        }
        PaneKey::Bare(KeyCode::Down) => {
            *focus = focus.step(true);
            LaunchKeyResult::Stay(InteractiveWants::Nothing)
        }
        PaneKey::Bare(KeyCode::Up) => {
            *focus = focus.step(false);
            LaunchKeyResult::Stay(InteractiveWants::Nothing)
        }
        PaneKey::Bare(KeyCode::Home) => {
            *focus = LaunchFocus::Agent;
            LaunchKeyResult::Stay(InteractiveWants::Nothing)
        }
        PaneKey::Bare(KeyCode::End) => {
            *focus = LaunchFocus::Mode;
            LaunchKeyResult::Stay(InteractiveWants::Nothing)
        }
        _ => LaunchKeyResult::Stay(InteractiveWants::Nothing),
    }
}

struct LaunchRendered {
    body: Vec<Line<'static>>,
    text_cursor: Option<(usize, u16)>,
    footer: Line<'static>,
    footer_keys: Spots<KeyEvent>,
}

fn render_launch_stage(
    keys: &Keys,
    focus: LaunchFocus,
    submit_label: &'static str,
    width: usize,
    shortcuts: SingleKeyShortcuts,
    spots: &mut Spots<Choice>,
) -> LaunchRendered {
    let inner = width.saturating_sub(1);
    let mut body = Vec::new();
    spots.add(
        body.len(),
        0..width,
        Choice::Key(KeyEvent::from(KeyCode::Tab)),
    );
    let mut agent_row = agent_line(keys.agent, inner);
    if focus == LaunchFocus::Agent {
        agent_row = agent_row.style(Style::new().bg(BOX_HIGHLIGHT));
    }
    body.push(agent_row);
    let harness = keys.agent.harness();
    let text_cursor =
        keys.launch
            .render_lines(harness, width, shortcuts, focus.option(), &mut body, spots);
    let cursor_active = shortcuts != SingleKeyShortcuts::Enabled || focus != LaunchFocus::Submit;
    let hints: &[(Hint, &str)] = if keys.launch.editing() {
        &[(Hint::Enter, "Set"), (Hint::Esc, "Cancel")]
    } else if cursor_active && focus != LaunchFocus::Submit {
        &[
            (Hint::Moves, "Move"),
            (Hint::Enter, "Select"),
            (Hint::Backspace, "Back"),
            (Hint::Esc, "Close"),
        ]
    } else if cursor_active {
        &[
            (Hint::Moves, "Move"),
            (Hint::Enter, submit_label),
            (Hint::Backspace, "Back"),
            (Hint::Esc, "Close"),
        ]
    } else {
        &[
            (Hint::Enter, submit_label),
            (Hint::Backspace, "Back"),
            (Hint::Esc, "Close"),
        ]
    };
    let (footer, footer_keys) = keyed(width, hints);
    LaunchRendered {
        body,
        text_cursor,
        footer,
        footer_keys,
    }
}

fn picked_or_default(picked: Option<&str>, default: Option<&str>, room: usize) -> String {
    match (picked, default) {
        (Some(picked), _) => picked.to_owned(),
        (None, Some(default)) => {
            let whole = format!("{default} (default)");
            if whole.width() <= room {
                whole
            } else {
                default.to_owned()
            }
        }
        (None, None) => "default".to_owned(),
    }
}

fn launch_option_lead(label: &str, column: usize) -> usize {
    1 + column + GAP + label.width() + 2
}

fn launch_option_room(label: &str, column: usize, inner: usize) -> usize {
    inner.saturating_sub(launch_option_lead(label, column))
}

fn launch_option_line(
    key_label: &str,
    column: usize,
    label: &str,
    value: &str,
    inner: usize,
) -> Line<'static> {
    let shown = sidebar::cut(value, launch_option_room(label, column, inner));
    let pad = column.saturating_sub(key_label.width()) + GAP;
    Line::from(vec![
        Span::raw(" "),
        Span::styled(key_label.to_owned(), Style::new().fg(ACCENT)),
        Span::raw(" ".repeat(pad)),
        Span::styled(format!("{label}: "), Style::new().fg(NAME)),
        Span::raw(shown),
    ])
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct OvernightConfirm(OvernightConfirmKind);

#[derive(Clone, Debug, PartialEq, Eq)]
enum OvernightConfirmKind {
    Remove {
        on: Machine,
        issue: GitHubIssuePage,
    },
    ClearFiltered {
        on: Machine,
        issues: Vec<GitHubIssuePage>,
        scope: String,
    },
    Prune {
        machines: Vec<Machine>,
        count: NonZeroUsize,
    },
}

fn overnight_remove_prompt(on: &Machine, issue: &GitHubIssuePage) -> String {
    let name = format!("{} #{}", issue.repository(), issue.number().get());
    match on.destination() {
        Some(dest) => format!("Remove {name} from {dest}'s overnight queue?"),
        None => format!("Remove {name} from the overnight queue?"),
    }
}

fn machine_right(on: &Machine) -> String {
    on.destination()
        .map(ToString::to_string)
        .unwrap_or_default()
}

impl OvernightConfirm {
    #[must_use]
    pub fn remove(on: Machine, issue: GitHubIssuePage) -> Self {
        Self(OvernightConfirmKind::Remove { on, issue })
    }

    #[must_use]
    pub fn clear_filtered(
        on: Machine,
        issues: Vec<GitHubIssuePage>,
        scope: String,
    ) -> Option<Self> {
        if issues.is_empty() || scope.trim().is_empty() {
            return None;
        }
        assert!(!issues.is_empty(), "filtered clear has at least one issue");
        assert_ne!(scope.trim(), "", "filtered clear has a non-blank scope");
        Some(Self(OvernightConfirmKind::ClearFiltered {
            on,
            issues,
            scope,
        }))
    }

    #[must_use]
    pub fn prune(machines: BTreeSet<Machine>, count: NonZeroUsize) -> Option<Self> {
        if machines.is_empty() || count.get() < machines.len() {
            return None;
        }
        let machines: Vec<Machine> = machines.into_iter().collect();
        assert!(!machines.is_empty(), "prune confirmation has a machine");
        assert!(count.get() >= machines.len());
        Some(Self(OvernightConfirmKind::Prune { machines, count }))
    }

    #[must_use]
    pub fn context_machine(&self) -> &Machine {
        match &self.0 {
            OvernightConfirmKind::Remove { on, .. }
            | OvernightConfirmKind::ClearFiltered { on, .. } => on,
            OvernightConfirmKind::Prune { machines, .. } => {
                machines.first().expect("prune confirmation has a machine")
            }
        }
    }

    fn title(&self) -> &'static str {
        match &self.0 {
            OvernightConfirmKind::Remove { .. } => "Remove overnight order",
            OvernightConfirmKind::ClearFiltered { .. } | OvernightConfirmKind::Prune { .. } => {
                "Clear overnight orders"
            }
        }
    }

    fn right(&self) -> String {
        match &self.0 {
            OvernightConfirmKind::Remove { on, .. }
            | OvernightConfirmKind::ClearFiltered { on, .. } => machine_right(on),
            OvernightConfirmKind::Prune { machines, .. } => match machines.as_slice() {
                [on] => machine_right(on),
                _ => String::new(),
            },
        }
    }

    fn prompt(&self) -> String {
        match &self.0 {
            OvernightConfirmKind::Remove { on, issue } => overnight_remove_prompt(on, issue),
            OvernightConfirmKind::ClearFiltered { on, issues, scope } => {
                let count = issues.len();
                assert!(count > 0);
                let noun = if count == 1 { "order" } else { "orders" };
                match on.destination() {
                    Some(dest) => {
                        format!(
                            "Clear {count} overnight {noun} that need you in {scope} on {dest}?"
                        )
                    }
                    None => format!("Clear {count} overnight {noun} that need you in {scope}?"),
                }
            }
            OvernightConfirmKind::Prune { machines, count } => {
                let count = count.get();
                assert!(count >= machines.len());
                let noun = if count == 1 { "order" } else { "orders" };
                match machines.as_slice() {
                    [on] => match on.destination() {
                        Some(dest) => {
                            format!("Clear {count} overnight {noun} that need you on {dest}?")
                        }
                        None => format!("Clear {count} overnight {noun} that need you?"),
                    },
                    many => {
                        assert!(many.len() >= 2);
                        format!(
                            "Clear {count} overnight {noun} that need you across {} machines?",
                            many.len()
                        )
                    }
                }
            }
        }
    }

    fn done(self) -> Done {
        match self.0 {
            OvernightConfirmKind::Remove { on, issue } => Done::RemoveOvernightOrder { on, issue },
            OvernightConfirmKind::ClearFiltered { on, issues, .. } => {
                assert!(!issues.is_empty(), "filtered clear has at least one issue");
                Done::RemoveOvernightOrders { on, issues }
            }
            OvernightConfirmKind::Prune { machines, .. } => {
                assert!(!machines.is_empty(), "prune confirmation has a machine");
                Done::PruneOvernightQueues { machines }
            }
        }
    }
}

enum OvernightConfirmStage {
    Direct(OvernightConfirm),
    FromOrder(OvernightOrderEntry),
}

impl OvernightConfirmStage {
    fn from_order(order: OvernightOrderEntry) -> Self {
        assert!(!order.is_starting(), "starting order cannot be removed");
        Self::FromOrder(order)
    }

    fn title(&self) -> &'static str {
        match self {
            OvernightConfirmStage::Direct(confirm) => confirm.title(),
            OvernightConfirmStage::FromOrder(_) => "Remove overnight order",
        }
    }

    fn right(&self) -> String {
        match self {
            OvernightConfirmStage::Direct(confirm) => confirm.right(),
            OvernightConfirmStage::FromOrder(order) => machine_right(&order.on),
        }
    }

    fn prompt(&self) -> String {
        match self {
            OvernightConfirmStage::Direct(confirm) => confirm.prompt(),
            OvernightConfirmStage::FromOrder(order) => {
                overnight_remove_prompt(&order.on, &order.issue)
            }
        }
    }

    fn has_back(&self) -> bool {
        matches!(self, OvernightConfirmStage::FromOrder(_))
    }

    fn done(self) -> Done {
        match self {
            OvernightConfirmStage::Direct(confirm) => confirm.done(),
            OvernightConfirmStage::FromOrder(order) => {
                assert!(!order.is_starting());
                Done::RemoveOvernightOrder {
                    on: order.on,
                    issue: order.issue,
                }
            }
        }
    }
}

#[must_use]
pub fn overnight_issue_link(issue: &GitHubIssuePage) -> PageLink {
    PageLink::GitHub(Link::issue(issue.repository().clone(), issue.number()))
}

enum InteractiveStage {
    Choosing(Keys),
    NewAgent {
        keys: Keys,
        resolves: Resolves,
        focus: LaunchFocus,
    },
    SwitchHarness {
        keys: Keys,
        beside: Beside,
        dir: Dir,
        pr_page: Option<PullPage>,
        focus: LaunchFocus,
    },
    Asking {
        keys: Keys,
        close: Close,
        plan: Plan,
        asks: String,
    },
    Swept {
        keys: Keys,
        dir: Dir,
        plan: prunes::Plan,
    },
    PullChoosing {
        work: Work,
        agent: Harness,
        launch: LaunchForm,
        wrong: Option<String>,
        focus: PullFocus,
        navigated: bool,
    },
    Typing {
        keys: Keys,
        prompt: Prompt,
    },
    Skills {
        keys: Keys,
        skills: SkillsChain,
    },
    FlowHarness {
        keys: Keys,
        worktree: WorktreeId,
        action: FlowHarnessAction,
        state: FlowHarnessState,
        selected: FlowHarness,
    },
    OvernightOrder {
        order: OvernightOrderEntry,
    },
    OvernightConfirm(OvernightConfirmStage),
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum FlowHarnessAction {
    Switch,
    Resume,
    RetryStep,
}

impl FlowHarnessAction {
    const fn control(self) -> FlowControl {
        match self {
            FlowHarnessAction::Switch | FlowHarnessAction::Resume => FlowControl::Resume,
            FlowHarnessAction::RetryStep => FlowControl::RetryStep,
        }
    }

    const fn title(self) -> &'static str {
        match self {
            FlowHarnessAction::Switch => "Switch harness",
            FlowHarnessAction::Resume => "Resume with harness",
            FlowHarnessAction::RetryStep => "Retry step with harness",
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct FlowHarnessState {
    current: Option<Harness>,
    next: Option<FlowHarness>,
    overnight: bool,
}

const _: () = assert!(FlowHarness::ClaudeCode.allowed_for_overnight());

impl FlowHarnessState {
    fn of(flow: &FlowRow) -> Self {
        Self {
            current: flow.harness,
            next: flow.harness_next,
            overnight: flow.overnight,
        }
    }

    const fn allows(self, harness: FlowHarness) -> bool {
        !self.overnight || harness.allowed_for_overnight()
    }

    fn first_allowed(self) -> FlowHarness {
        FlowHarness::ALL
            .into_iter()
            .find(|harness| self.allows(*harness))
            .expect("at least one flow harness is always allowed")
    }

    fn last_allowed(self) -> FlowHarness {
        FlowHarness::ALL
            .into_iter()
            .rev()
            .find(|harness| self.allows(*harness))
            .expect("at least one flow harness is always allowed")
    }

    fn step_allowed(self, selected: FlowHarness, forward: bool) -> FlowHarness {
        let index = FlowHarness::ALL
            .iter()
            .position(|harness| *harness == selected)
            .expect("FlowHarness::ALL contains every variant");
        if forward {
            FlowHarness::ALL[index + 1..]
                .iter()
                .copied()
                .find(|harness| self.allows(*harness))
                .unwrap_or(selected)
        } else {
            FlowHarness::ALL[..index]
                .iter()
                .rev()
                .copied()
                .find(|harness| self.allows(*harness))
                .unwrap_or(selected)
        }
    }
}

enum MakingStage {
    ResolvingIssue {
        dir: Dir,
        number: github::IssueNumber,
        pulls: Pulls,
    },
    Pulling {
        work: Work,
        pulls: Pulls,
    },
    OpeningPulled {
        #[cfg(test)]
        work: Work,
    },
}

impl Menu {
    #[cfg(test)]
    pub fn acting(
        number: MenuId,
        context: &Context,
        action: Action,
        agent: Picked,
        begun: Begun,
    ) -> InteractiveDid {
        Self::acting_with_launch(
            number,
            context,
            action,
            agent,
            begun,
            LaunchChoices::default(),
        )
    }

    pub fn acting_with_launch(
        number: MenuId,
        context: &Context,
        action: Action,
        agent: Picked,
        begun: Begun,
        launch: LaunchChoices,
    ) -> InteractiveDid {
        let acting = context.acting(action);
        let offer = acting
            .own_offer(action)
            .expect("the palette lists only actions its context fits");
        InteractiveMenu::act(
            number,
            &acting,
            Keys::with_launch(context, agent, launch),
            offer,
            begun,
            None,
        )
    }

    #[must_use]
    pub fn number(&self) -> MenuId {
        match self {
            Menu::Interactive(menu) => menu.number(),
            Menu::Waiting(menu) => menu.number(),
        }
    }

    #[must_use]
    pub fn context(&self) -> &Context {
        match self {
            Menu::Interactive(menu) => menu.context(),
            Menu::Waiting(menu) => menu.context(),
        }
    }

    #[must_use]
    pub fn lines(
        &self,
        width: usize,
        room: usize,
        frame: SpinnerFrame,
        shortcuts: SingleKeyShortcuts,
    ) -> MenuLines {
        match self {
            Menu::Interactive(menu) => menu.lines(width, room, frame, shortcuts),
            Menu::Waiting(menu) => menu.lines(width, room, frame, shortcuts),
        }
    }
}

impl InteractiveMenu {
    #[cfg(test)]
    #[must_use]
    pub fn new(number: MenuId, context: Context, agent: Picked) -> InteractiveMenu {
        Self::new_with_launch(number, context, agent, LaunchChoices::default())
    }

    #[must_use]
    pub fn new_with_launch(
        number: MenuId,
        context: Context,
        agent: Picked,
        launch: LaunchChoices,
    ) -> InteractiveMenu {
        let keys = Keys::with_launch(&context, agent, launch);
        InteractiveMenu {
            number,
            context,
            stage: InteractiveStage::Choosing(keys),
            skills_asked: None,
        }
    }

    #[cfg(test)]
    #[must_use]
    pub fn pull(number: MenuId, context: Context, work: Work, agent: Harness) -> InteractiveMenu {
        Self::pull_with_launch(number, context, work, agent, LaunchChoices::default())
    }

    #[must_use]
    pub fn pull_with_launch(
        number: MenuId,
        context: Context,
        work: Work,
        agent: Harness,
        launch: LaunchChoices,
    ) -> InteractiveMenu {
        InteractiveMenu {
            number,
            context,
            stage: InteractiveStage::PullChoosing {
                work,
                agent,
                launch: LaunchForm::new(launch),
                wrong: None,
                focus: PullFocus::First,
                navigated: false,
            },
            skills_asked: None,
        }
    }

    #[must_use]
    pub fn overnight_order(
        number: MenuId,
        context: Context,
        order: OvernightOrderEntry,
    ) -> InteractiveMenu {
        InteractiveMenu {
            number,
            context,
            stage: InteractiveStage::OvernightOrder { order },
            skills_asked: None,
        }
    }

    #[must_use]
    pub fn overnight_confirm(
        number: MenuId,
        context: Context,
        confirm: OvernightConfirm,
    ) -> InteractiveMenu {
        InteractiveMenu {
            number,
            context,
            stage: InteractiveStage::OvernightConfirm(OvernightConfirmStage::Direct(confirm)),
            skills_asked: None,
        }
    }

    #[must_use]
    pub fn choosing_from(mut self, choices: LaunchChoices) -> InteractiveMenu {
        if let InteractiveStage::PullChoosing { launch, .. } = &mut self.stage {
            *launch = LaunchForm::new(choices);
        }
        self
    }

    #[must_use]
    pub fn number(&self) -> MenuId {
        self.number
    }

    #[must_use]
    pub fn context(&self) -> &Context {
        &self.context
    }

    #[must_use]
    pub fn left(&self) -> Option<String> {
        match &self.stage {
            InteractiveStage::PullChoosing {
                work,
                wrong: Some(wrong),
                ..
            } => Some(format!("menu: {wrong} once {} is pasted again", work.tab())),
            InteractiveStage::Swept { .. } => Some(
                "menu: nothing deleted: the menu closed before you said yes; w m asks again"
                    .to_owned(),
            ),
            InteractiveStage::PullChoosing { wrong: None, .. }
            | InteractiveStage::Choosing(_)
            | InteractiveStage::NewAgent { .. }
            | InteractiveStage::SwitchHarness { .. }
            | InteractiveStage::Asking { .. }
            | InteractiveStage::Typing { .. }
            | InteractiveStage::Skills { .. }
            | InteractiveStage::FlowHarness { .. }
            | InteractiveStage::OvernightOrder { .. }
            | InteractiveStage::OvernightConfirm(_) => None,
        }
    }

    #[must_use]
    pub fn wrong(&self) -> Option<&str> {
        match &self.stage {
            InteractiveStage::PullChoosing { wrong, .. } => wrong.as_deref(),
            InteractiveStage::Choosing(_)
            | InteractiveStage::NewAgent { .. }
            | InteractiveStage::SwitchHarness { .. }
            | InteractiveStage::Asking { .. }
            | InteractiveStage::Swept { .. }
            | InteractiveStage::Typing { .. }
            | InteractiveStage::Skills { .. }
            | InteractiveStage::FlowHarness { .. }
            | InteractiveStage::OvernightOrder { .. }
            | InteractiveStage::OvernightConfirm(_) => None,
        }
    }

    #[must_use]
    pub fn light_flow(&mut self, worktree: WorktreeId) -> bool {
        match &mut self.stage {
            InteractiveStage::Typing { prompt, .. } => prompt.light_flow(worktree),
            _ => false,
        }
    }

    pub fn paste(&mut self, text: &str) -> bool {
        match &mut self.stage {
            InteractiveStage::Typing { prompt, .. } => {
                prompt.paste(text);
                true
            }
            InteractiveStage::Skills { skills, .. } => {
                skills.paste(text);
                true
            }
            InteractiveStage::NewAgent { keys, .. }
            | InteractiveStage::SwitchHarness { keys, .. } => keys.launch.paste(text),
            InteractiveStage::PullChoosing { launch, .. } => launch.paste(text),
            InteractiveStage::Choosing(_)
            | InteractiveStage::Asking { .. }
            | InteractiveStage::Swept { .. }
            | InteractiveStage::FlowHarness { .. }
            | InteractiveStage::OvernightOrder { .. }
            | InteractiveStage::OvernightConfirm(_) => false,
        }
    }

    fn act(
        number: MenuId,
        context: &Context,
        keys: Keys,
        offer: Offer<'_>,
        begun: Begun,
        mut skills_asked: Option<skills::AskId>,
    ) -> InteractiveDid {
        let stays = |stage: InteractiveStage,
                     wants: InteractiveWants,
                     skills_asked: Option<skills::AskId>| {
            InteractiveDid::Interactive(
                InteractiveMenu {
                    number,
                    context: context.clone(),
                    stage,
                    skills_asked,
                },
                wants,
            )
        };
        let pending = |keys: Keys, start: StartWait, skills_asked: Option<skills::AskId>| {
            let (wait, wants) = start.into_parts();
            InteractiveDid::Waiting(
                WaitingMenu {
                    number,
                    context: context.clone(),
                    keys,
                    skills_asked,
                    wait,
                },
                wants,
            )
        };
        let closing = |keys: Keys, session: &Listed, scope: Scope| {
            let close = Close {
                session: session.clone(),
                scope,
                begun,
            };
            InteractiveDid::Plan(PlanningMenu {
                number,
                context: context.clone(),
                keys,
                close,
                agreed: None,
                skills_asked,
            })
        };
        let wrong = |reason: String| InteractiveDid::Closed(Done::Wrong(reason));
        match offer {
            Offer::SearchSkills(where_in) => {
                let agent = keys.agent.harness();
                match SkillsChain::new(&where_in, || next_skills_ask(&mut skills_asked), agent) {
                    Ok((skills, dir, ask)) => {
                        let wants = InteractiveWants::Skills { dir, agent, ask };
                        stays(
                            InteractiveStage::Skills { keys, skills },
                            wants,
                            skills_asked,
                        )
                    }
                    Err(reason) => wrong(reason),
                }
            }
            Offer::Skill(place, skill) => {
                match started_skill(&keys, context.machine(), place, skill) {
                    Ok(done) => InteractiveDid::Closed(done),
                    Err(reason) => wrong(reason),
                }
            }
            Offer::Last(row, terminal, ran, last) => match row.ended(terminal, ran) {
                Ok((beside, ended)) => pending(
                    keys,
                    StartWait(StartWaitKind::Reading {
                        last,
                        beside,
                        terminal,
                        ended,
                    }),
                    None,
                ),
                Err(reason) => wrong(reason),
            },
            Offer::FixChecks(where_in) => match resolve_checks(where_in) {
                Ok((resolves, page)) => pending(
                    keys,
                    StartWait(StartWaitKind::Fetching { resolves, page }),
                    None,
                ),
                Err(reason) => wrong(reason),
            },
            Offer::OpenTerminal(place, placing) => InteractiveDid::Closed(place.resolves().open(
                context.machine(),
                Opens::Shell,
                placing,
            )),
            Offer::NewAgent(place) => {
                let resolves = place.resolves();
                stays(
                    InteractiveStage::NewAgent {
                        keys,
                        resolves,
                        focus: LaunchFocus::Submit,
                    },
                    InteractiveWants::Nothing,
                    skills_asked,
                )
            }
            Offer::SwitchHarness(beside, dir, pr_page) => stays(
                InteractiveStage::SwitchHarness {
                    keys,
                    beside,
                    dir,
                    pr_page,
                    focus: LaunchFocus::Submit,
                },
                InteractiveWants::Nothing,
                skills_asked,
            ),
            Offer::SleepView(view) => {
                InteractiveDid::Closed(Done::SleepView(context.machine().clone(), view))
            }
            Offer::WakeView(view) => {
                InteractiveDid::Closed(Done::WakeView(context.machine().clone(), view))
            }
            Offer::NewWelcome(worktree, view) => InteractiveDid::Closed(Done::Welcome {
                on: context.machine().clone(),
                worktree,
                view,
            }),
            Offer::NewReview(worktree, view) => InteractiveDid::Closed(Done::Review {
                on: context.machine().clone(),
                worktree,
                view,
            }),
            Offer::OpenFindings(worktree) => InteractiveDid::Closed(Done::OpenFindings {
                on: context.machine().clone(),
                worktree,
            }),
            Offer::PastReviews => InteractiveDid::Closed(Done::PastReviews),
            Offer::ReviewCommand(command) => InteractiveDid::Closed(Done::ReviewCommand(command)),
            Offer::ReviewDiffCommand(command) => {
                InteractiveDid::Closed(Done::ReviewDiffCommand(command))
            }
            Offer::Dashboard(worktree) => InteractiveDid::Closed(Done::Dashboard {
                on: context.machine().clone(),
                worktree,
            }),
            Offer::DashboardResolveNeed => InteractiveDid::Closed(Done::DashboardResolveNeed),
            Offer::DashboardToggleAutomationPause => {
                InteractiveDid::Closed(Done::DashboardToggleAutomationPause)
            }
            Offer::DashboardRunAutomationNow => {
                InteractiveDid::Closed(Done::DashboardRunAutomationNow)
            }
            Offer::InboxResolveNeed(id) => {
                InteractiveDid::Closed(Done::ResolveNeed(crate::dashboard::NeedTarget {
                    on: context.machine().clone(),
                    id,
                }))
            }
            Offer::InboxRefresh => InteractiveDid::Closed(Done::RefreshInbox),
            Offer::InboxToggleActivity => InteractiveDid::ToggleInboxActivity,
            Offer::InboxCycleActivityFilter => InteractiveDid::CycleInboxActivityFilter,
            Offer::FileCommand(command) => InteractiveDid::Closed(Done::FileCommand(command)),
            Offer::ClearOvernightOrders => InteractiveDid::ClearOvernightOrders,
            Offer::Reorder(kind) => InteractiveDid::Reorder(kind),
            Offer::ScrollbackCommand(command) => {
                InteractiveDid::Closed(Done::ScrollbackCommand(command))
            }
            Offer::Board(worktree, tab) => InteractiveDid::Closed(Done::Board {
                on: context.machine().clone(),
                worktree,
                tab,
            }),
            Offer::Section(showing) => InteractiveDid::Section(showing),
            Offer::ToggleMotion => InteractiveDid::Closed(Done::ToggleMotion),
            Offer::ToggleMute(within) => InteractiveDid::Closed(Done::ToggleMute {
                on: context.machine().clone(),
                within,
            }),
            Offer::Talk(asked) => InteractiveDid::Closed(Done::Talk(asked)),
            Offer::TalkSpeaks => InteractiveDid::Closed(Done::TalkSpeaks),
            Offer::TalkHandsFree => InteractiveDid::Closed(Done::TalkHandsFree),
            Offer::TalkInterrupt => InteractiveDid::Closed(Done::TalkInterrupt),
            Offer::DiffPanel(worktree) => InteractiveDid::Closed(Done::DiffPanel {
                on: context.machine().clone(),
                worktree,
            }),
            Offer::DiffPanelCommand(command) => {
                InteractiveDid::Closed(Done::DiffPanelCommand(command))
            }
            Offer::SourceControl(worktree, intent) => InteractiveDid::Closed(Done::SourceControl {
                on: context.machine().clone(),
                worktree,
                intent,
            }),
            Offer::Arrange(worktree, view, arranged) => InteractiveDid::Closed(Done::Arrange {
                on: context.machine().clone(),
                worktree,
                view,
                arranged,
            }),
            Offer::NewWorktree(project) => InteractiveDid::CheckCloned {
                menu: InteractiveMenu {
                    number,
                    context: context.clone(),
                    stage: InteractiveStage::Typing {
                        keys,
                        prompt: Prompt::branch((*project).clone()),
                    },
                    skills_asked,
                },
                project: project.id(),
            },
            Offer::NewWorktreeIn => {
                InteractiveDid::Closed(Done::NewWorktreeIn(context.machine().clone()))
            }
            Offer::RenameProject(project) => stays(
                InteractiveStage::Typing {
                    keys,
                    prompt: Prompt::rename(Renames::Project(project.id())),
                },
                InteractiveWants::Nothing,
                skills_asked,
            ),
            Offer::PromoteScratch(_, dir) => stays(
                InteractiveStage::Typing {
                    keys,
                    prompt: Prompt::promote_scratch(dir.clone()),
                },
                InteractiveWants::Nothing,
                skills_asked,
            ),
            Offer::RenameWorktree(worktree) => stays(
                InteractiveStage::Typing {
                    keys,
                    prompt: Prompt::rename(Renames::Worktree(worktree.place.worktree)),
                },
                InteractiveWants::Nothing,
                skills_asked,
            ),
            Offer::OpenWorktree(project) => {
                InteractiveDid::Closed(Done::OpenWorktree(context.machine().clone(), project))
            }
            Offer::OpenPull(pull_request) => match github_pull_link(pull_request) {
                Ok(link) => InteractiveDid::Closed(Done::Browse(link)),
                Err(reason) => wrong(reason),
            },
            Offer::YankPull(pull_request) => match github_pull_link(pull_request) {
                Ok(link) => InteractiveDid::Closed(Done::Copy(link)),
                Err(reason) => wrong(reason),
            },
            Offer::OpenIssue(issue) => match issue_link(issue) {
                Ok(link) => InteractiveDid::Closed(Done::Browse(link)),
                Err(reason) => wrong(reason),
            },
            Offer::YankIssue(issue) => match issue_link(issue) {
                Ok(link) => InteractiveDid::Closed(Done::Copy(link)),
                Err(reason) => wrong(reason),
            },
            Offer::AckPull(page, dir) => InteractiveDid::Closed(Done::AckPull {
                on: context.machine().clone(),
                page: page.clone(),
                dir: dir.clone(),
            }),
            Offer::PostReviewComments(page, dir) => {
                InteractiveDid::Closed(Done::PostReviewComments {
                    on: context.machine().clone(),
                    page,
                    dir: dir.clone(),
                })
            }
            Offer::HideReview(page, hidden) => InteractiveDid::Closed(Done::SetReviewHidden {
                on: context.machine().clone(),
                page: page.clone(),
                hidden,
            }),
            Offer::UnwatchReview(page) => InteractiveDid::Closed(Done::UnwatchReview {
                on: context.machine().clone(),
                page: page.clone(),
            }),
            Offer::ToggleHiddenReviews => InteractiveDid::ToggleHiddenReviews,
            Offer::Shortcut(shortcut) => InteractiveDid::Closed(Done::Shortcut(shortcut)),
            Offer::FlowStartPr { worktree, mode } => match FlowHarness::of(keys.agent.harness()) {
                Ok(harness) => InteractiveDid::Closed(Done::StartFlow {
                    on: context.machine().clone(),
                    worktree,
                    harness,
                    start: FlowStart::Ship {
                        mode,
                        prompt: None,
                        skills: ShipReviewSkills::Default,
                        terms: Box::default(),
                    },
                    go: None,
                }),
                Err(why) => wrong(format!("ship: {why}")),
            },
            Offer::FlowControl(worktree, control) => InteractiveDid::Closed(Done::ControlFlow {
                on: context.machine().clone(),
                worktree,
                control,
                harness: None,
            }),
            Offer::FlowClearHold(worktree) => InteractiveDid::Closed(Done::SetFlowHold {
                on: context.machine().clone(),
                worktree,
                change: Box::new(HoldChange::Land(None)),
            }),
            Offer::FlowClearStartAfter(worktree) => InteractiveDid::Closed(Done::SetFlowHold {
                on: context.machine().clone(),
                worktree,
                change: Box::new(HoldChange::Start(None)),
            }),
            Offer::FlowMove(asked) => InteractiveDid::Closed(Done::MoveFlow {
                on: context.machine().clone(),
                asked,
            }),
            Offer::FlowControlHarness(worktree, action, state) => stays(
                InteractiveStage::FlowHarness {
                    keys,
                    worktree,
                    action,
                    selected: state.first_allowed(),
                    state,
                },
                InteractiveWants::Nothing,
                skills_asked,
            ),
            Offer::Typed(typing) => stays(
                InteractiveStage::Typing {
                    keys,
                    prompt: Prompt::new(typing),
                },
                InteractiveWants::Nothing,
                skills_asked,
            ),
            Offer::CloseView(listed, target) => closing(keys, listed, Scope::from(target)),
            Offer::CloseWorktree(row) => {
                let scope = Scope::Worktree(row.place.worktree);
                closing(keys, row.place.project.listed(), scope)
            }
            Offer::CloseProject(listed) => closing(keys, listed, Scope::Project),
            Offer::ForgetMachine(destination) => {
                InteractiveDid::Closed(Done::Forget(destination.clone()))
            }
            Offer::DeleteMerged(dir) => pending(
                keys,
                StartWait(StartWaitKind::Sweeping { dir }),
                skills_asked,
            ),
            Offer::Rebase(rebases) => {
                let (resolves, dir, branch) = rebases.asked();
                pending(
                    keys,
                    StartWait(StartWaitKind::Rebasing {
                        resolves,
                        dir,
                        branch,
                    }),
                    None,
                )
            }
            Offer::Brief(briefed) => InteractiveDid::Closed(Done::Brief(briefed)),
            Offer::CopySuggestedCommand(terminal) => InteractiveDid::Closed(
                Done::CopySuggestedCommand(context.machine().clone(), terminal),
            ),
            Offer::ReadAgentLast(terminal) => {
                InteractiveDid::Closed(Done::ReadAgentLast(context.machine().clone(), terminal))
            }
            Offer::Ask => InteractiveDid::Closed(Done::Ask(Box::new(context.clone()))),
            Offer::PairPhone => InteractiveDid::Closed(Done::PairPhone),
            Offer::PairedDevices => InteractiveDid::Closed(Done::PairedDevices),
            Offer::RevokeDevice => InteractiveDid::Closed(Done::RevokeDevice),
            Offer::Forward => InteractiveDid::Closed(Done::Forward),
            Offer::Update => InteractiveDid::Closed(Done::Update),
            Offer::FileIssue => InteractiveDid::Closed(Done::FileIssue(context.machine().clone())),
            Offer::Log(command) => InteractiveDid::Closed(Done::Log(command)),
            Offer::Unread(project, view) => {
                InteractiveDid::Unread(context.machine().clone(), project, view)
            }
            Offer::Quit => InteractiveDid::Closed(Done::Quit),
        }
    }

    pub fn key(self, key: &KeyEvent, shortcuts: SingleKeyShortcuts) -> InteractiveDid {
        let InteractiveMenu {
            number,
            context,
            stage,
            mut skills_asked,
        } = self;
        let stays = |stage: InteractiveStage,
                     wants: InteractiveWants,
                     skills_asked: Option<skills::AskId>| {
            let context = if matches!(stage, InteractiveStage::Choosing(_)) {
                context.choosing()
            } else {
                context.clone()
            };
            InteractiveDid::Interactive(
                InteractiveMenu {
                    number,
                    context,
                    stage,
                    skills_asked,
                },
                wants,
            )
        };
        let pending = |keys: Keys, start: StartWait, skills_asked: Option<skills::AskId>| {
            let (wait, wants) = start.into_parts();
            InteractiveDid::Waiting(
                WaitingMenu {
                    number,
                    context: context.clone(),
                    keys,
                    skills_asked,
                    wait,
                },
                wants,
            )
        };
        match stage {
            InteractiveStage::Choosing(mut keys) => {
                let pressed = keys.key(key, shortcuts);
                InteractiveMenu::apply_choosing(number, &context, keys, pressed, skills_asked)
            }
            InteractiveStage::Typing { mut keys, prompt } => {
                if key.code == KeyCode::Backspace && prompt.typed().is_empty() {
                    return stays(
                        InteractiveStage::Typing { keys, prompt },
                        InteractiveWants::Nothing,
                        skills_asked,
                    );
                }
                match prompt.key(key, context.machine(), &mut keys.agent) {
                    Prompted::Close => InteractiveDid::Closed(Done::Nothing),
                    Prompted::Back => stays(
                        InteractiveStage::Choosing(keys),
                        InteractiveWants::Nothing,
                        skills_asked,
                    ),
                    Prompted::Typing(prompt) => stays(
                        InteractiveStage::Typing { keys, prompt },
                        InteractiveWants::Nothing,
                        skills_asked,
                    ),
                    Prompted::Switched(prompt, harness) => stays(
                        InteractiveStage::Typing { keys, prompt },
                        InteractiveWants::Keep(harness),
                        skills_asked,
                    ),
                    Prompted::Done(done) => InteractiveDid::Closed(done),
                }
            }
            InteractiveStage::Skills {
                mut keys,
                mut skills,
            } if key.code == KeyCode::Tab && bare(key) => {
                keys.agent = keys.agent.next();
                let harness = keys.agent.harness();
                let (dir, ask) = skills.refind(|| next_skills_ask(&mut skills_asked), harness);
                let wants = InteractiveWants::Refind {
                    dir: dir.clone(),
                    agent: harness,
                    ask,
                };
                stays(
                    InteractiveStage::Skills { keys, skills },
                    wants,
                    skills_asked,
                )
            }
            InteractiveStage::Skills { keys, skills } => {
                match skills.key(key, context.machine(), keys.agent.harness()) {
                    SkillKeyed::Close => InteractiveDid::Closed(Done::Nothing),
                    SkillKeyed::Back => stays(
                        InteractiveStage::Choosing(keys),
                        InteractiveWants::Nothing,
                        skills_asked,
                    ),
                    SkillKeyed::Stays(skills) => stays(
                        InteractiveStage::Skills { keys, skills },
                        InteractiveWants::Nothing,
                        skills_asked,
                    ),
                    SkillKeyed::Done(done) => InteractiveDid::Closed(done),
                }
            }
            InteractiveStage::NewAgent {
                mut keys,
                resolves,
                mut focus,
            } => match drive_launch_form(&mut keys, &mut focus, key, shortcuts) {
                LaunchKeyResult::Close => InteractiveDid::Closed(Done::Nothing),
                LaunchKeyResult::Back => stays(
                    InteractiveStage::Choosing(keys),
                    InteractiveWants::Nothing,
                    skills_asked,
                ),
                LaunchKeyResult::Submit => {
                    let harness = keys.agent.harness();
                    let options = keys.launch.choices.resolved(harness);
                    InteractiveDid::Closed(match Argv::launch(harness, &options, None) {
                        Ok(argv) => {
                            resolves.open(context.machine(), Opens::Command(argv), Placing::Tab)
                        }
                        Err(why) => unstarted(agents::name(harness), &why),
                    })
                }
                LaunchKeyResult::Stay(wants) => stays(
                    InteractiveStage::NewAgent {
                        keys,
                        resolves,
                        focus,
                    },
                    wants,
                    skills_asked,
                ),
            },
            InteractiveStage::SwitchHarness {
                mut keys,
                beside,
                dir,
                pr_page,
                mut focus,
            } => match drive_launch_form(&mut keys, &mut focus, key, shortcuts) {
                LaunchKeyResult::Close => InteractiveDid::Closed(Done::Nothing),
                LaunchKeyResult::Back => stays(
                    InteractiveStage::Choosing(keys),
                    InteractiveWants::Nothing,
                    skills_asked,
                ),
                LaunchKeyResult::Submit => {
                    let harness = keys.agent.harness();
                    let options = keys.launch.choices.resolved(harness);
                    pending(
                        keys,
                        StartWait(StartWaitKind::Handoff {
                            beside,
                            dir,
                            pr_page,
                            harness,
                            options,
                        }),
                        skills_asked,
                    )
                }
                LaunchKeyResult::Stay(wants) => stays(
                    InteractiveStage::SwitchHarness {
                        keys,
                        beside,
                        dir,
                        pr_page,
                        focus,
                    },
                    wants,
                    skills_asked,
                ),
            },
            InteractiveStage::PullChoosing {
                work,
                agent,
                mut launch,
                wrong,
                mut focus,
                mut navigated,
            } => {
                let launches_agent = Pull::launches_agent(&work);
                if launch.editing() {
                    let wants = launch
                        .key(agent, key, shortcuts)
                        .unwrap_or(InteractiveWants::Nothing);
                    return stays(
                        InteractiveStage::PullChoosing {
                            work,
                            agent,
                            launch,
                            wrong,
                            focus,
                            navigated,
                        },
                        wants,
                        skills_asked,
                    );
                }
                if closes(key) {
                    return InteractiveDid::Closed(Done::Nothing);
                }
                let cursor_active = pull_cursor_active(shortcuts, navigated);
                if cursor_active && is_activate_key(key) {
                    match focus {
                        PullFocus::First | PullFocus::Second | PullFocus::Third => {
                            let offer_index = focus
                                .offer_index()
                                .expect("offer variants carry a valid offer index");
                            let (pull, _) = Pull::offered(&work)[offer_index];
                            return match Pulls::of(pull, agent)
                                .map(|it| it.launching(&launch.choices))
                            {
                                Ok(pulls) => InteractiveDid::Pulls(MakingMenu::start_pull(
                                    number,
                                    context.clone(),
                                    work,
                                    pulls,
                                )),
                                Err(why) => InteractiveDid::Closed(unstarted(&work, &why)),
                            };
                        }
                        PullFocus::Agent => {
                            let agent = agents::next(agent);
                            return stays(
                                InteractiveStage::PullChoosing {
                                    work,
                                    agent,
                                    launch,
                                    wrong,
                                    focus,
                                    navigated,
                                },
                                InteractiveWants::Keep(agent),
                                skills_asked,
                            );
                        }
                        PullFocus::Option(option) => {
                            assert!(launches_agent);
                            let wants = launch.activate(agent, option);
                            return stays(
                                InteractiveStage::PullChoosing {
                                    work,
                                    agent,
                                    launch,
                                    wrong,
                                    focus,
                                    navigated,
                                },
                                wants,
                                skills_asked,
                            );
                        }
                    }
                }
                let tuned = if launches_agent {
                    launch.key(agent, key, shortcuts)
                } else {
                    None
                };
                if let Some(wants) = tuned {
                    return stays(
                        InteractiveStage::PullChoosing {
                            work,
                            agent,
                            launch,
                            wrong,
                            focus,
                            navigated,
                        },
                        wants,
                        skills_asked,
                    );
                }
                match PaneKey::of(key, shortcuts) {
                    PaneKey::Bare(KeyCode::Backspace) => InteractiveDid::Closed(Done::Nothing),
                    PaneKey::Bare(KeyCode::Tab) => {
                        let agent = agents::next(agent);
                        stays(
                            InteractiveStage::PullChoosing {
                                work,
                                agent,
                                launch,
                                wrong,
                                focus,
                                navigated,
                            },
                            InteractiveWants::Keep(agent),
                            skills_asked,
                        )
                    }
                    PaneKey::Bare(KeyCode::Down) => {
                        focus = if cursor_active {
                            focus.step(launches_agent, true)
                        } else {
                            PullFocus::First
                        };
                        navigated = true;
                        stays(
                            InteractiveStage::PullChoosing {
                                work,
                                agent,
                                launch,
                                wrong,
                                focus,
                                navigated,
                            },
                            InteractiveWants::Nothing,
                            skills_asked,
                        )
                    }
                    PaneKey::Bare(KeyCode::Up) => {
                        focus = if cursor_active {
                            focus.step(launches_agent, false)
                        } else {
                            PullFocus::last(launches_agent)
                        };
                        navigated = true;
                        stays(
                            InteractiveStage::PullChoosing {
                                work,
                                agent,
                                launch,
                                wrong,
                                focus,
                                navigated,
                            },
                            InteractiveWants::Nothing,
                            skills_asked,
                        )
                    }
                    PaneKey::Bare(KeyCode::Home) => {
                        focus = PullFocus::First;
                        navigated = true;
                        stays(
                            InteractiveStage::PullChoosing {
                                work,
                                agent,
                                launch,
                                wrong,
                                focus,
                                navigated,
                            },
                            InteractiveWants::Nothing,
                            skills_asked,
                        )
                    }
                    PaneKey::Bare(KeyCode::End) => {
                        focus = PullFocus::last(launches_agent);
                        navigated = true;
                        stays(
                            InteractiveStage::PullChoosing {
                                work,
                                agent,
                                launch,
                                wrong,
                                focus,
                                navigated,
                            },
                            InteractiveWants::Nothing,
                            skills_asked,
                        )
                    }
                    _ => match Pull::pressed(key, &work, shortcuts)
                        .map(|pull| Pulls::of(pull, agent).map(|it| it.launching(&launch.choices)))
                    {
                        Some(Ok(pulls)) => InteractiveDid::Pulls(MakingMenu::start_pull(
                            number,
                            context.clone(),
                            work,
                            pulls,
                        )),
                        Some(Err(why)) => InteractiveDid::Closed(unstarted(&work, &why)),
                        None => stays(
                            InteractiveStage::PullChoosing {
                                work,
                                agent,
                                launch,
                                wrong,
                                focus,
                                navigated,
                            },
                            InteractiveWants::Nothing,
                            skills_asked,
                        ),
                    },
                }
            }
            InteractiveStage::Swept { keys, dir, plan } => {
                match answer(key, Some(yes_key(Action::DeleteMerged)), shortcuts) {
                    Answer::Yes if !plan.goes.is_empty() => {
                        let agreed = plan.deletes();
                        let count = NonZeroUsize::new(agreed.len())
                            .expect("non-empty prune plan has at least one deletion");
                        pending(
                            keys,
                            StartWait(StartWaitKind::Pruning {
                                dir,
                                repository: plan.repository_name().to_owned(),
                                agreed,
                                count,
                            }),
                            skills_asked,
                        )
                    }
                    Answer::Back => stays(
                        InteractiveStage::Choosing(keys),
                        InteractiveWants::Nothing,
                        skills_asked,
                    ),
                    Answer::Close => InteractiveDid::Closed(Done::Nothing),
                    Answer::Yes | Answer::Nothing => stays(
                        InteractiveStage::Swept { keys, dir, plan },
                        InteractiveWants::Nothing,
                        skills_asked,
                    ),
                }
            }
            InteractiveStage::Asking {
                keys,
                close,
                plan,
                asks,
            } => match answer(key, close.again(), shortcuts) {
                Answer::Yes => InteractiveDid::Plan(PlanningMenu {
                    number,
                    context,
                    keys,
                    close,
                    agreed: Some(plan),
                    skills_asked,
                }),
                Answer::Back => stays(
                    InteractiveStage::Choosing(keys),
                    InteractiveWants::Nothing,
                    skills_asked,
                ),
                Answer::Close => InteractiveDid::Closed(Done::Nothing),
                Answer::Nothing => stays(
                    InteractiveStage::Asking {
                        keys,
                        close,
                        plan,
                        asks,
                    },
                    InteractiveWants::Nothing,
                    skills_asked,
                ),
            },
            InteractiveStage::FlowHarness {
                keys,
                worktree,
                action,
                state,
                mut selected,
            } => {
                if closes(key) {
                    InteractiveDid::Closed(Done::Nothing)
                } else {
                    match PaneKey::of(key, shortcuts) {
                        PaneKey::Bare(KeyCode::Backspace) => stays(
                            InteractiveStage::Choosing(keys),
                            InteractiveWants::Nothing,
                            skills_asked,
                        ),
                        PaneKey::Bare(KeyCode::Down) | PaneKey::Shortcut('j') => {
                            selected = state.step_allowed(selected, true);
                            stays(
                                InteractiveStage::FlowHarness {
                                    keys,
                                    worktree,
                                    action,
                                    state,
                                    selected,
                                },
                                InteractiveWants::Nothing,
                                skills_asked,
                            )
                        }
                        PaneKey::Bare(KeyCode::Up) | PaneKey::Shortcut('k') => {
                            selected = state.step_allowed(selected, false);
                            stays(
                                InteractiveStage::FlowHarness {
                                    keys,
                                    worktree,
                                    action,
                                    state,
                                    selected,
                                },
                                InteractiveWants::Nothing,
                                skills_asked,
                            )
                        }
                        PaneKey::Bare(KeyCode::Home) => {
                            selected = state.first_allowed();
                            stays(
                                InteractiveStage::FlowHarness {
                                    keys,
                                    worktree,
                                    action,
                                    state,
                                    selected,
                                },
                                InteractiveWants::Nothing,
                                skills_asked,
                            )
                        }
                        PaneKey::Bare(KeyCode::End) => {
                            selected = state.last_allowed();
                            stays(
                                InteractiveStage::FlowHarness {
                                    keys,
                                    worktree,
                                    action,
                                    state,
                                    selected,
                                },
                                InteractiveWants::Nothing,
                                skills_asked,
                            )
                        }
                        PaneKey::Bare(KeyCode::Enter) => {
                            assert!(
                                state.allows(selected),
                                "selected flow harness is always allowed"
                            );
                            InteractiveDid::Closed(Done::ControlFlow {
                                on: context.machine().clone(),
                                worktree,
                                control: action.control(),
                                harness: Some(selected),
                            })
                        }
                        PaneKey::Shortcut(c)
                            if FlowHarness::ALL.into_iter().any(|harness| {
                                flow_harness_key(harness) == c && state.allows(harness)
                            }) =>
                        {
                            let harness = FlowHarness::ALL
                                .into_iter()
                                .find(|harness| flow_harness_key(*harness) == c)
                                .expect("matched allowed harness above");
                            InteractiveDid::Closed(Done::ControlFlow {
                                on: context.machine().clone(),
                                worktree,
                                control: action.control(),
                                harness: Some(harness),
                            })
                        }
                        _ => stays(
                            InteractiveStage::FlowHarness {
                                keys,
                                worktree,
                                action,
                                state,
                                selected,
                            },
                            InteractiveWants::Nothing,
                            skills_asked,
                        ),
                    }
                }
            }
            InteractiveStage::OvernightOrder { order } => {
                if key.kind == KeyEventKind::Repeat {
                    stays(
                        InteractiveStage::OvernightOrder { order },
                        InteractiveWants::Nothing,
                        skills_asked,
                    )
                } else if closes(key) {
                    InteractiveDid::Closed(Done::Nothing)
                } else {
                    match PaneKey::of(key, shortcuts) {
                        PaneKey::Bare(KeyCode::Enter) | PaneKey::Shortcut('o') => {
                            InteractiveDid::Closed(Done::Browse(overnight_issue_link(&order.issue)))
                        }
                        PaneKey::Shortcut('p') if shortcuts == SingleKeyShortcuts::Alt => {
                            InteractiveDid::Closed(Done::Browse(overnight_issue_link(&order.issue)))
                        }
                        PaneKey::Ctrl('y') | PaneKey::Shortcut('y') => {
                            InteractiveDid::Closed(Done::Copy(overnight_issue_link(&order.issue)))
                        }
                        PaneKey::Bare(KeyCode::Delete) | PaneKey::Shortcut('d')
                            if !order.is_starting() =>
                        {
                            stays(
                                InteractiveStage::OvernightConfirm(
                                    OvernightConfirmStage::from_order(order),
                                ),
                                InteractiveWants::Nothing,
                                skills_asked,
                            )
                        }
                        PaneKey::Ctrl('p') | PaneKey::Shortcut('P')
                            if context.pane == ActivePane::WaitingOrders =>
                        {
                            InteractiveDid::ClearOvernightOrders
                        }
                        _ => stays(
                            InteractiveStage::OvernightOrder { order },
                            InteractiveWants::Nothing,
                            skills_asked,
                        ),
                    }
                }
            }
            InteractiveStage::OvernightConfirm(stage) => match answer(key, None, shortcuts) {
                Answer::Yes => InteractiveDid::Closed(stage.done()),
                Answer::Back => match stage {
                    OvernightConfirmStage::FromOrder(order) => stays(
                        InteractiveStage::OvernightOrder { order },
                        InteractiveWants::Nothing,
                        skills_asked,
                    ),
                    OvernightConfirmStage::Direct(_) => InteractiveDid::Closed(Done::Nothing),
                },
                Answer::Close => InteractiveDid::Closed(Done::Nothing),
                Answer::Nothing => stays(
                    InteractiveStage::OvernightConfirm(stage),
                    InteractiveWants::Nothing,
                    skills_asked,
                ),
            },
        }
    }

    pub fn reran(&mut self, ran: Ran) {
        self.context.reran(ran);
    }

    pub fn found(
        &mut self,
        agent: Harness,
        ask: skills::AskId,
        skills: Result<Vec<crate::skills::Skill>, String>,
    ) {
        if let InteractiveStage::Skills {
            keys,
            skills: chain,
        } = &mut self.stage
            && keys.agent.harness() == agent
        {
            chain.found(ask, agent, skills);
        }
    }

    pub fn pick(mut self, name: &Name) -> InteractiveDid {
        if let InteractiveStage::Skills { keys, skills } = &mut self.stage
            && let Some(done) = skills.pick(name, self.context.machine(), keys.agent.harness())
        {
            return InteractiveDid::Closed(done);
        }
        InteractiveDid::Interactive(self, InteractiveWants::Nothing)
    }

    pub fn pick_flow_harness(self, harness: FlowHarness) -> InteractiveDid {
        if let InteractiveStage::FlowHarness {
            worktree,
            action,
            state,
            ..
        } = &self.stage
            && state.allows(harness)
        {
            return InteractiveDid::Closed(Done::ControlFlow {
                on: self.context.machine().clone(),
                worktree: *worktree,
                control: action.control(),
                harness: Some(harness),
            });
        }
        InteractiveDid::Interactive(self, InteractiveWants::Nothing)
    }

    fn apply_choosing(
        number: MenuId,
        context: &Context,
        keys: Keys,
        pressed: Pressed,
        skills_asked: Option<skills::AskId>,
    ) -> InteractiveDid {
        match pressed {
            Pressed::Close => InteractiveDid::Closed(Done::Nothing),
            Pressed::Switched(agent) => InteractiveDid::Interactive(
                InteractiveMenu {
                    number,
                    context: context.choosing(),
                    stage: InteractiveStage::Choosing(keys),
                    skills_asked,
                },
                InteractiveWants::Keep(agent),
            ),
            Pressed::Moved | Pressed::Nothing => InteractiveDid::Interactive(
                InteractiveMenu {
                    number,
                    context: context.choosing(),
                    stage: InteractiveStage::Choosing(keys),
                    skills_asked,
                },
                InteractiveWants::Nothing,
            ),
            Pressed::Act(action) => {
                let acting = context.acting(action);
                match acting.own_offer(action) {
                    Some(offer) => InteractiveMenu::act(
                        number,
                        &acting,
                        keys,
                        offer,
                        Begun::Menu,
                        skills_asked,
                    ),
                    None => InteractiveDid::Interactive(
                        InteractiveMenu {
                            number,
                            context: context.choosing(),
                            stage: InteractiveStage::Choosing(keys),
                            skills_asked,
                        },
                        InteractiveWants::Nothing,
                    ),
                }
            }
        }
    }

    pub fn pick_menu_entry(self, key: char) -> InteractiveDid {
        let InteractiveMenu {
            number,
            context,
            stage,
            skills_asked,
        } = self;
        let InteractiveStage::Choosing(mut keys) = stage else {
            return InteractiveDid::Interactive(
                InteractiveMenu {
                    number,
                    context,
                    stage,
                    skills_asked,
                },
                InteractiveWants::Nothing,
            );
        };
        let pressed = keys.press(key);
        InteractiveMenu::apply_choosing(number, &context, keys, pressed, skills_asked)
    }

    pub fn pick_launch_option(mut self, option: LaunchOption) -> InteractiveDid {
        let wants = match &mut self.stage {
            InteractiveStage::NewAgent { keys, .. }
            | InteractiveStage::SwitchHarness { keys, .. } => {
                let harness = keys.agent.harness();
                keys.launch.activate(harness, option)
            }
            InteractiveStage::PullChoosing {
                work,
                agent,
                launch,
                ..
            } if Pull::launches_agent(work) => launch.activate(*agent, option),
            _ => InteractiveWants::Nothing,
        };
        InteractiveDid::Interactive(self, wants)
    }

    pub fn pick_pull(self, pull: Pull) -> InteractiveDid {
        let InteractiveMenu {
            number,
            context,
            stage,
            skills_asked,
        } = self;
        let InteractiveStage::PullChoosing {
            work,
            agent,
            launch,
            wrong,
            focus,
            navigated,
        } = stage
        else {
            return InteractiveDid::Interactive(
                InteractiveMenu {
                    number,
                    context,
                    stage,
                    skills_asked,
                },
                InteractiveWants::Nothing,
            );
        };
        if !Pull::offered(&work)
            .into_iter()
            .any(|(offered, _)| offered == pull)
        {
            return InteractiveDid::Interactive(
                InteractiveMenu {
                    number,
                    context,
                    stage: InteractiveStage::PullChoosing {
                        work,
                        agent,
                        launch,
                        wrong,
                        focus,
                        navigated,
                    },
                    skills_asked,
                },
                InteractiveWants::Nothing,
            );
        }
        match Pulls::of(pull, agent).map(|it| it.launching(&launch.choices)) {
            Ok(pulls) => {
                InteractiveDid::Pulls(MakingMenu::start_pull(number, context, work, pulls))
            }
            Err(why) => InteractiveDid::Closed(unstarted(&work, &why)),
        }
    }

    pub fn scroll(&mut self, by: isize) {
        if let InteractiveStage::Skills { skills, .. } = &mut self.stage {
            skills.scroll(by);
        }
    }

    #[must_use]
    pub fn lines(
        &self,
        width: usize,
        room: usize,
        frame: SpinnerFrame,
        shortcuts: SingleKeyShortcuts,
    ) -> MenuLines {
        render_lines(
            self.lists().then_some(shortcuts),
            width,
            room,
            self.shown(width, room.saturating_sub(2), frame, shortcuts),
        )
    }

    #[must_use]
    pub fn lists(&self) -> bool {
        matches!(&self.stage, InteractiveStage::Choosing(_))
    }

    pub fn draw(
        &self,
        buffer: &mut Buffer,
        over: Rect,
        wall: SystemTime,
        shortcuts: SingleKeyShortcuts,
    ) -> (Drawn, Cadence, Option<crate::cursor::CursorPlacement>) {
        let frame = sidebar::frame(wall);
        render_draw(
            self.number,
            self.searching(),
            buffer,
            over,
            |width, body| self.shown(width, body, frame, shortcuts),
        )
    }

    fn searching(&self) -> bool {
        match &self.stage {
            InteractiveStage::Typing { .. } | InteractiveStage::Skills { .. } => true,
            InteractiveStage::NewAgent { keys, .. }
            | InteractiveStage::SwitchHarness { keys, .. } => keys.launch.editing(),
            InteractiveStage::PullChoosing { launch, .. } => launch.editing(),
            InteractiveStage::Choosing(_)
            | InteractiveStage::Asking { .. }
            | InteractiveStage::Swept { .. }
            | InteractiveStage::FlowHarness { .. }
            | InteractiveStage::OvernightOrder { .. }
            | InteractiveStage::OvernightConfirm(_) => false,
        }
    }

    fn shown(
        &self,
        width: usize,
        body_room: usize,
        _frame: SpinnerFrame,
        shortcuts: SingleKeyShortcuts,
    ) -> Shown {
        let inner = width.saturating_sub(1);
        let shown_group = match &self.stage {
            InteractiveStage::Choosing(keys) => keys.open_group(),
            _ => None,
        };
        let about = match (shown_group, &self.context.ship) {
            (Some((Domain::Ship, ..)), Some(ship)) => ship,
            _ => &self.context,
        };
        let right = about
            .cwd()
            .map_or_default(|cwd| sidebar::short_cwd(cwd.as_str()));
        let mut spots = Spots::default();
        let mut text_cursor: Option<(usize, u16)> = None;
        let (title, right, body, (footer, keys)) = match &self.stage {
            InteractiveStage::NewAgent { keys, focus, .. } => {
                let rendered =
                    render_launch_stage(keys, *focus, "Launch", width, shortcuts, &mut spots);
                text_cursor = rendered.text_cursor;
                (
                    "New agent".to_owned(),
                    right,
                    rendered.body,
                    (rendered.footer, rendered.footer_keys),
                )
            }
            InteractiveStage::SwitchHarness { keys, focus, .. } => {
                let rendered =
                    render_launch_stage(keys, *focus, "Switch", width, shortcuts, &mut spots);
                text_cursor = rendered.text_cursor;
                (
                    "Switch harness".to_owned(),
                    right,
                    rendered.body,
                    (rendered.footer, rendered.footer_keys),
                )
            }
            InteractiveStage::PullChoosing {
                work,
                agent,
                launch,
                wrong,
                focus,
                navigated,
            } => {
                let offered = Pull::offered(work);
                let cursor_active = pull_cursor_active(shortcuts, *navigated);
                let focused_offer = cursor_active.then(|| focus.offer_index()).flatten();
                let entry_keys: [char; 3] = offered.map(|(_, pasted)| pasted.key());
                let (key_labels, column) = menu_key_badges(&entry_keys, focused_offer, shortcuts);
                let mut body = Vec::with_capacity(offered.len() + 4);
                for (row, ((pull, pasted), key_label)) in
                    offered.into_iter().zip(key_labels).enumerate()
                {
                    spots.add(row, 0..width, Choice::Pull(pull));
                    let mut line = keys_line_of(&key_label, column, pasted.action().name(), inner);
                    if focused_offer == Some(row) {
                        line = line.style(Style::new().bg(BOX_HIGHLIGHT));
                    }
                    body.push(line);
                }
                spots.add(
                    body.len(),
                    0..width,
                    Choice::Key(KeyEvent::from(KeyCode::Tab)),
                );
                let mut agent_row = agent_line(Picked::ByYou(*agent), inner);
                if cursor_active && *focus == PullFocus::Agent {
                    agent_row = agent_row.style(Style::new().bg(BOX_HIGHLIGHT));
                }
                body.push(agent_row);
                if Pull::launches_agent(work) {
                    let focused_option = cursor_active.then(|| focus.launch_option()).flatten();
                    text_cursor = launch.render_lines(
                        *agent,
                        width,
                        shortcuts,
                        focused_option,
                        &mut body,
                        &mut spots,
                    );
                }
                if let Some(wrong) = wrong {
                    body.extend(wrap(wrong, width, Style::new().fg(moonlight::RED)));
                }
                let hints: &[(Hint, &str)] = if launch.editing() {
                    &[(Hint::Enter, "Set"), (Hint::Esc, "Cancel")]
                } else if cursor_active {
                    &[
                        (Hint::Moves, "Move"),
                        (Hint::Enter, "Select"),
                        (Hint::Esc, "Close"),
                    ]
                } else {
                    &[(Hint::Esc, "Close")]
                };
                (work.tab(), whence(work), body, keyed(width, hints))
            }
            InteractiveStage::Choosing(keys) => {
                return shown_keys(keys, true, right, width, shortcuts);
            }
            InteractiveStage::Asking { keys, asks, .. } => {
                let yes = pane_hint('y', shortcuts).unwrap_or(Hint::Ctrl('y'));
                (
                    title(keys),
                    right,
                    wrap(asks, width, Style::new().fg(NAME)),
                    keyed(
                        width,
                        &[
                            (yes, "Yes"),
                            (Hint::Backspace, "Back"),
                            (Hint::Esc, "Close"),
                        ],
                    ),
                )
            }
            InteractiveStage::Swept { keys, plan, .. } => {
                let yes_hint = pane_hint('y', shortcuts).unwrap_or(Hint::Ctrl('y'));
                let back = [(Hint::Backspace, "Back"), (Hint::Esc, "Close")];
                let yes = [(yes_hint, "Yes"), back[0], back[1]];
                let hints: &[(Hint, &str)] = if plan.goes.is_empty() { &back } else { &yes };
                let body = swept_lines(plan, width, body_room);
                (
                    title(keys),
                    plan.repository_name().to_owned(),
                    body,
                    keyed(width, hints),
                )
            }
            InteractiveStage::Typing { keys, prompt } => {
                let (query_line, col) = prompt.typed_row(width);
                text_cursor = Some((0, col));
                let mut body = vec![query_line];
                let harness_error = prompt.harness_error(keys.agent.harness());
                let says = match (prompt.says(), harness_error.as_deref()) {
                    (Says::Wrong(wrong), _) => Says::Wrong(wrong),
                    (_, Some(why)) => Says::Wrong(why),
                    (Says::Hint(hint), None) => Says::Hint(hint),
                };
                body.extend(says_lines(says, width));
                let flows_max = body_room.saturating_sub(body.len()).min(SEARCH_ROWS);
                let (flows, picks) = prompt.flow_lines(width, flows_max);
                spots.extend(picks.map(Choice::Flow).down(body.len()));
                body.extend(flows);
                if prompt.launches_agent() {
                    spots.add(
                        body.len(),
                        0..width,
                        Choice::Key(KeyEvent::from(KeyCode::Tab)),
                    );
                    body.push(agent_line(keys.agent, inner));
                }
                let hints = [(Hint::Enter, prompt.enter()), (Hint::Esc, "Back")];
                (
                    prompt.title().to_owned(),
                    String::new(),
                    body,
                    keyed(width, &hints),
                )
            }
            InteractiveStage::Skills { keys, skills } => {
                let moves = [
                    (Hint::Moves, "Move"),
                    (Hint::Enter, SkillsChain::enter()),
                    (Hint::Esc, "Back"),
                ];
                let (search_rows_max, show_agent) = if body_room > 2 {
                    (body_room - 1, true)
                } else {
                    (body_room, false)
                };
                let (mut body, found, col) = search_lines(skills.search(), width, search_rows_max);
                text_cursor = col.map(|col| (0, col));
                spots = found;
                if show_agent {
                    spots.add(
                        body.len(),
                        0..width,
                        Choice::Key(KeyEvent::from(KeyCode::Tab)),
                    );
                    body.push(agent_line(keys.agent, inner));
                }
                (
                    SkillsChain::title().to_owned(),
                    right,
                    body,
                    keyed(width, &moves),
                )
            }
            InteractiveStage::FlowHarness {
                action,
                state,
                selected,
                ..
            } => {
                let key_labels: Vec<String> = FlowHarness::ALL
                    .into_iter()
                    .map(|harness| {
                        let key = flow_harness_key(harness);
                        match pane_key_label(key, shortcuts) {
                            Some(label) => label,
                            None if harness == *selected => GROUP.to_owned(),
                            None => String::new(),
                        }
                    })
                    .collect();
                let column = key_labels
                    .iter()
                    .map(|label| label.width())
                    .max()
                    .unwrap_or(1)
                    .max(1);
                let mut body = Vec::with_capacity(FlowHarness::ALL.len());
                for (row, (harness, key_label)) in
                    FlowHarness::ALL.into_iter().zip(key_labels).enumerate()
                {
                    let target = harness.harness();
                    let allowed = state.allows(harness);
                    let note = flow_harness_note(*state, harness);
                    let label =
                        format!("{} {}{note}", icons::harness(target), agents::name(target));
                    if allowed {
                        spots.add(row, 0..width, Choice::FlowHarness(harness));
                        let mut line = keys_line_of(&key_label, column, &label, inner);
                        if harness == *selected {
                            line = line.style(Style::new().bg(BOX_HIGHLIGHT));
                        }
                        body.push(line);
                    } else {
                        body.push(muted_keys_line_of(&key_label, column, &label, inner));
                    }
                }
                (
                    action.title().to_owned(),
                    right,
                    body,
                    keyed(
                        width,
                        &[
                            (Hint::Moves, "Move"),
                            (Hint::Enter, "Select"),
                            (Hint::Backspace, "Back"),
                            (Hint::Esc, "Close"),
                        ],
                    ),
                )
            }
            InteractiveStage::OvernightOrder { order } => {
                let mut items: Vec<(String, KeyEvent, &str)> = vec![
                    (
                        pane_key_label('o', shortcuts).unwrap_or_else(|| "Enter".to_owned()),
                        KeyEvent::from(KeyCode::Enter),
                        "Open issue",
                    ),
                    (
                        pane_key_label('y', shortcuts).unwrap_or_else(|| "Ctrl y".to_owned()),
                        KeyEvent::new(KeyCode::Char('y'), KeyModifiers::CONTROL),
                        "Copy issue URL",
                    ),
                ];
                if !order.is_starting() {
                    items.push((
                        pane_key_label('d', shortcuts).unwrap_or_else(|| "Del".to_owned()),
                        KeyEvent::from(KeyCode::Delete),
                        "Remove order",
                    ));
                }
                if self.context.pane == ActivePane::WaitingOrders {
                    items.push((
                        pane_key_label('P', shortcuts).unwrap_or_else(|| "Ctrl p".to_owned()),
                        KeyEvent::new(KeyCode::Char('p'), KeyModifiers::CONTROL),
                        "Clear orders that need you",
                    ));
                }
                let column = items
                    .iter()
                    .map(|(key_label, _, _)| key_label.width())
                    .max()
                    .unwrap_or(1);
                let mut body = Vec::with_capacity(items.len());
                for (row, (key_label, event, label)) in items.into_iter().enumerate() {
                    spots.add(row, 0..width, Choice::Key(event));
                    body.push(keys_line_of(&key_label, column, label, inner));
                }
                let title = format!(
                    "{} #{}",
                    order.issue.repository(),
                    order.issue.number().get()
                );
                let right = order
                    .on
                    .destination()
                    .map(ToString::to_string)
                    .unwrap_or_default();
                (title, right, body, keyed(width, &[(Hint::Esc, "Close")]))
            }
            InteractiveStage::OvernightConfirm(stage) => {
                let yes = pane_hint('y', shortcuts).unwrap_or(Hint::Ctrl('y'));
                let hints: &[(Hint, &str)] = if stage.has_back() {
                    &[
                        (yes, "Yes"),
                        (Hint::Backspace, "Back"),
                        (Hint::Esc, "Cancel"),
                    ]
                } else {
                    &[(yes, "Yes"), (Hint::Esc, "Cancel")]
                };
                (
                    stage.title().to_owned(),
                    stage.right(),
                    wrap(&stage.prompt(), width, Style::new().fg(NAME)),
                    keyed(width, hints),
                )
            }
        };
        Shown {
            title,
            right,
            body,
            spinner: None,
            spots,
            footer,
            keys,
            text_cursor,
        }
    }
}

impl WaitingMenu {
    #[must_use]
    pub fn number(&self) -> MenuId {
        self.number
    }

    #[must_use]
    pub fn context(&self) -> &Context {
        &self.context
    }

    #[cfg(test)]
    #[must_use]
    pub fn pruning(&self) -> bool {
        matches!(self.wait.0, WaitKind::Pruning { .. })
    }

    #[cfg(test)]
    #[must_use]
    pub fn reading(&self) -> bool {
        matches!(self.wait.0, WaitKind::Reading { .. })
    }

    #[cfg(test)]
    #[must_use]
    pub fn rebasing(&self) -> bool {
        matches!(self.wait.0, WaitKind::Rebasing { .. })
    }

    pub fn into_sweeping(self) -> Result<SweepingMenu, Self> {
        match self.wait.0 {
            WaitKind::Sweeping { dir } => Ok(SweepingMenu {
                number: self.number,
                context: self.context,
                keys: self.keys,
                dir,
                skills_asked: self.skills_asked,
            }),
            kind => Err(WaitingMenu {
                wait: Wait(kind),
                ..self
            }),
        }
    }

    pub fn into_pruning(self) -> Result<PruningMenu, Self> {
        match self.wait.0 {
            WaitKind::Pruning { dir, .. } => Ok(PruningMenu {
                number: self.number,
                context: self.context,
                keys: self.keys,
                dir,
                skills_asked: self.skills_asked,
            }),
            kind => Err(WaitingMenu {
                wait: Wait(kind),
                ..self
            }),
        }
    }

    pub fn into_reading(self) -> Result<ReadingMenu, Self> {
        match self.wait.0 {
            WaitKind::Reading {
                last,
                beside,
                ended,
            } => Ok(ReadingMenu {
                context: self.context,
                keys: self.keys,
                last,
                beside,
                ended,
            }),
            kind => Err(WaitingMenu {
                wait: Wait(kind),
                ..self
            }),
        }
    }

    pub fn into_fetching(self) -> Result<FetchingMenu, Self> {
        match self.wait.0 {
            WaitKind::Fetching { resolves, page } => Ok(FetchingMenu {
                context: self.context,
                keys: self.keys,
                resolves,
                page,
            }),
            kind => Err(WaitingMenu {
                wait: Wait(kind),
                ..self
            }),
        }
    }

    pub fn into_rebasing(self) -> Result<RebasingMenu, Self> {
        match self.wait.0 {
            WaitKind::Rebasing { resolves, branch } => Ok(RebasingMenu {
                context: self.context,
                keys: self.keys,
                resolves,
                branch,
            }),
            kind => Err(WaitingMenu {
                wait: Wait(kind),
                ..self
            }),
        }
    }

    pub fn into_handoff(self) -> Result<HandoffMenu, Self> {
        match self.wait.0 {
            WaitKind::Handoff {
                beside,
                harness,
                options,
            } => Ok(HandoffMenu {
                context: self.context,
                beside,
                harness,
                options,
            }),
            kind => Err(WaitingMenu {
                wait: Wait(kind),
                ..self
            }),
        }
    }

    #[must_use]
    pub fn doing(&self) -> String {
        self.wait.doing(&self.context)
    }

    #[must_use]
    pub fn turning(&self) -> bool {
        !matches!(self.wait.0, WaitKind::Reading { .. })
    }

    #[must_use]
    pub fn lines(
        &self,
        width: usize,
        room: usize,
        frame: SpinnerFrame,
        shortcuts: SingleKeyShortcuts,
    ) -> MenuLines {
        render_lines(
            None,
            width,
            room,
            self.shown(width, room.saturating_sub(2), frame, shortcuts),
        )
    }

    pub fn draw(
        &self,
        buffer: &mut Buffer,
        over: Rect,
        wall: SystemTime,
        shortcuts: SingleKeyShortcuts,
    ) -> (Drawn, Cadence, Option<crate::cursor::CursorPlacement>) {
        let frame = sidebar::frame(wall);
        render_draw(self.number, false, buffer, over, |width, body| {
            self.shown(width, body, frame, shortcuts)
        })
    }

    fn shown(
        &self,
        width: usize,
        _body_room: usize,
        frame: SpinnerFrame,
        shortcuts: SingleKeyShortcuts,
    ) -> Shown {
        let right = self
            .context
            .cwd()
            .map_or_default(|cwd| sidebar::short_cwd(cwd.as_str()));
        let (title, right, body, (footer, keys)) = match &self.wait.0 {
            WaitKind::Reading { .. } => {
                return shown_keys(&self.keys, false, right, width, shortcuts);
            }
            WaitKind::Sweeping { .. } | WaitKind::Pruning { .. } => {
                let repository = self
                    .wait
                    .right(&self.context)
                    .unwrap_or_else(|| self.context.repository_name());
                let body = waiting(&self.doing(), width, Style::new().fg(NAME), frame);
                (
                    title(&self.keys),
                    repository.to_owned(),
                    body,
                    keyed(width, &[(Hint::Esc, "Close")]),
                )
            }
            WaitKind::Fetching { .. } | WaitKind::Rebasing { .. } | WaitKind::Handoff { .. } => {
                let body = waiting(&self.doing(), width, Style::new().fg(NAME), frame);
                (
                    title(&self.keys),
                    right,
                    body,
                    keyed(width, &[(Hint::Esc, "Close")]),
                )
            }
        };
        let spinner = (self.turning() && !body.is_empty()).then_some(0);
        Shown {
            title,
            right,
            body,
            spinner,
            spots: Spots::default(),
            footer,
            keys,
            text_cursor: None,
        }
    }
}

impl SweepingMenu {
    #[must_use]
    pub fn swept(self, plan: Result<prunes::Plan, String>) -> SweptDid {
        let SweepingMenu {
            number,
            context,
            keys,
            dir,
            skills_asked,
        } = self;
        let plan = match plan {
            Ok(plan) => plan,
            Err(why) => {
                return SweptDid::Closed(Done::Wrong(format!("menu: nothing deleted: {why}")));
            }
        };
        SweptDid::Swept(Box::new(InteractiveMenu {
            number,
            context,
            stage: InteractiveStage::Swept { keys, dir, plan },
            skills_asked,
        }))
    }
}

impl PruningMenu {
    #[must_use]
    pub fn changed(self, plan: prunes::Plan) -> InteractiveMenu {
        let PruningMenu {
            number,
            context,
            keys,
            dir,
            skills_asked,
        } = self;
        InteractiveMenu {
            number,
            context,
            stage: InteractiveStage::Swept { keys, dir, plan },
            skills_asked,
        }
    }
}

impl ReadingMenu {
    #[must_use]
    pub fn reading_view(&self) -> (&Machine, &Listed, ViewKey) {
        (
            self.context.machine(),
            &self.beside.session,
            self.beside.view,
        )
    }

    #[must_use]
    pub fn printed(self, printed: Result<Printed, String>, current: &Ran) -> Done {
        let ReadingMenu {
            context,
            keys,
            last,
            beside,
            ended,
        } = self;
        finish_printed(
            context.machine(),
            keys.agent.harness(),
            last,
            beside,
            &ended,
            printed,
            current,
        )
    }
}

impl FetchingMenu {
    #[must_use]
    pub fn checked(self, checks: Result<Failing, String>) -> Done {
        let FetchingMenu {
            context,
            keys,
            resolves,
            page,
        } = self;
        finish_checks(
            context.machine(),
            keys.agent.harness(),
            resolves,
            &page,
            checks,
        )
    }
}

impl HandoffMenu {
    #[must_use]
    pub fn handed_off(self, handoff: Result<crate::switch_handoff::KeptHandoff, String>) -> Done {
        let HandoffMenu {
            context,
            beside,
            harness,
            options,
        } = self;
        finish_handoff(context.machine(), beside, harness, &options, handoff)
    }
}

impl RebasingMenu {
    #[must_use]
    pub fn rebased(self, rebased: Result<Rebased, Unrebased>) -> Done {
        let RebasingMenu {
            context,
            keys,
            resolves,
            branch,
        } = self;
        finish_rebased(
            context.machine(),
            keys.agent.harness(),
            resolves,
            &branch,
            rebased,
        )
    }
}

fn finish_handoff(
    on: &Machine,
    Beside { session, view, .. }: Beside,
    harness: Harness,
    options: &LaunchOptions,
    handoff: Result<crate::switch_handoff::KeptHandoff, String>,
) -> Done {
    let kept = match handoff {
        Ok(kept) => kept,
        Err(why) => {
            return Done::Wrong(format!("menu: handoff for terminal {view}: {why}"));
        }
    };
    let files = [kept.path()];
    let prompt = crate::switch_handoff::prompt(&kept);
    let opens =
        match Argv::launch_with_files(harness, options, Some(prompt), &files).or_else(|_| {
            let compact = crate::switch_handoff::compact_prompt(&kept);
            Argv::launch_with_files(harness, options, Some(compact), &files)
        }) {
            Ok(argv) => Opens::Command(argv),
            Err(why) => return unstarted(format!("switch harness from terminal {view}"), &why),
        };
    Done::Open {
        on: on.clone(),
        placing: Placing::Tab,
        session,
        view,
        opens,
    }
}

fn finish_printed(
    on: &Machine,
    harness: Harness,
    last: Last,
    Beside { session, view, .. }: Beside,
    ended: &Ended,
    printed: Result<Printed, String>,
    current: &Ran,
) -> Done {
    let printed = match printed {
        Ok(printed) => printed,
        Err(why) => {
            return Done::Wrong(format!("menu: what terminal {view} printed: {why}"));
        }
    };
    if !matches!(current, Ran::Ended(now) if now == ended) {
        return Done::Wrong(format!(
            "menu: terminal {view}'s shell went on as lune read what `{}` printed; ask again",
            ended.command.as_str()
        ));
    }
    let prompt = printed::prompt(&printed, last.asks(), ended);
    let files: Vec<&str> = printed.file().into_iter().collect();
    let opens =
        match Argv::launch_with_files(harness, &LaunchOptions::default(), Some(prompt), &files) {
            Ok(argv) => Opens::Command(argv),
            Err(why) => return unstarted(format!("what terminal {view} printed"), &why),
        };
    Done::Open {
        on: on.clone(),
        placing: Placing::Tab,
        session,
        view,
        opens,
    }
}

fn finish_checks(
    on: &Machine,
    harness: Harness,
    resolves: Resolves,
    page: &PullPage,
    checks: Result<Failing, String>,
) -> Done {
    let pull = page.number();
    let failing = match checks {
        Ok(failing) => failing,
        Err(why) => {
            return Done::Wrong(format!("menu: the checks of {pull}: {why}"));
        }
    };
    if failing.failed.is_empty() {
        let pending = match failing.pending {
            0 => String::new(),
            1 => ", and one has yet to end".to_owned(),
            pending => format!(", and {pending} have yet to end"),
        };
        return Done::Wrong(format!(
            "menu: no check failed on the head of {pull}{pending}"
        ));
    }
    let prompt = checks::prompt(page, &failing);
    let files = checks::files(&failing);
    let opens =
        match Argv::launch_with_files(harness, &LaunchOptions::default(), Some(prompt), &files) {
            Ok(argv) => Opens::Command(argv),
            Err(why) => return unstarted(format!("the checks of {pull}"), &why),
        };
    let on = on.clone();
    match resolves {
        Resolves::Beside(Beside { session, view, .. }) => Done::Open {
            on,
            placing: Placing::Tab,
            session,
            view,
            opens,
        },
        Resolves::In(worktree) => Done::OpenIn {
            on,
            placing: Placing::Tab,
            worktree,
            opens,
        },
    }
}

fn finish_rebased(
    on: &Machine,
    harness: Harness,
    resolves: Resolves,
    branch: &Said,
    rebased: Result<Rebased, Unrebased>,
) -> Done {
    let rebased = match rebased {
        Ok(rebased) => rebased,
        Err(Unrebased::Refused(why)) => {
            return Done::Wrong(format!("menu: {branch}: {why}"));
        }
        Err(Unrebased::InDoubt(why)) => {
            let why = format!("menu: {branch}: {}: {why}", rebase::IN_DOUBT);
            return Done::Wrong(why);
        }
    };
    let Came::Stopped(stopped) = &rebased.came else {
        return Done::Said(format!("menu: {}", rebase::said(&rebased)));
    };
    let prompt = rebases::prompt(&rebased.branch, &rebased.onto, stopped);
    let command = match Argv::launch(harness, &LaunchOptions::default(), Some(prompt)) {
        Ok(argv) => argv,
        Err(why) => return unstarted(branch.as_str(), &why),
    };
    let on = on.clone();
    match resolves {
        Resolves::Beside(Beside { session, view, .. }) => Done::Open {
            on,
            placing: Placing::Tab,
            session,
            view,
            opens: Opens::Command(command),
        },
        Resolves::In(worktree) => Done::OpenIn {
            on,
            placing: Placing::Tab,
            worktree,
            opens: Opens::Command(command),
        },
    }
}

impl MakingMenu {
    #[must_use]
    pub fn start_pull(number: MenuId, context: Context, work: Work, pulls: Pulls) -> Pulling {
        let wanted = pulls.pull().wanted();
        let of = work.tab();
        let first = PullWants::Pull(work.clone(), wanted);
        let stage = MakingStage::Pulling { work, pulls };
        let making = MakingMenu {
            number,
            context,
            stage,
        };
        Pulling { making, first, of }
    }

    #[must_use]
    pub fn start_resolve_issue(
        number: MenuId,
        context: Context,
        dir: Dir,
        issue: github::IssueNumber,
        pulls: Pulls,
    ) -> Pulling {
        let first = PullWants::ResolveIssue {
            dir: dir.clone(),
            number: issue,
        };
        let stage = MakingStage::ResolvingIssue {
            dir,
            number: issue,
            pulls,
        };
        let making = MakingMenu {
            number,
            context,
            stage,
        };
        let of = issue.to_string();
        Pulling { making, first, of }
    }

    #[must_use]
    pub fn number(&self) -> MenuId {
        self.number
    }

    #[must_use]
    pub fn context(&self) -> &Context {
        &self.context
    }

    #[must_use]
    pub fn opens_pulled(&self) -> bool {
        matches!(self.stage, MakingStage::OpeningPulled { .. })
    }

    #[must_use]
    pub fn flow_link(&self) -> Option<(&Link, Wanted)> {
        match &self.stage {
            MakingStage::Pulling {
                work: Work::Link(link),
                pulls: pulls @ (Pulls::Ship { .. } | Pulls::Review { .. }),
            } => Some((link, pulls.pull().wanted())),
            _ => None,
        }
    }

    pub fn redirect_flow(&mut self, on: Machine) {
        assert!(self.flow_link().is_some());
        self.context = Context::of_machine(on, self.context.origin());
    }

    #[must_use]
    pub fn making(&self) -> Option<&Work> {
        match &self.stage {
            MakingStage::Pulling { work, .. } => Some(work),
            MakingStage::ResolvingIssue { .. } | MakingStage::OpeningPulled { .. } => None,
        }
    }

    #[must_use]
    pub fn resolving(&self) -> Option<(&Dir, github::IssueNumber)> {
        match &self.stage {
            MakingStage::ResolvingIssue { dir, number, .. } => Some((dir, *number)),
            MakingStage::Pulling { .. } | MakingStage::OpeningPulled { .. } => None,
        }
    }

    pub fn into_resolving_issue(self) -> Result<ResolvingIssueMenu, Self> {
        match self.stage {
            MakingStage::ResolvingIssue { number, pulls, .. } => Ok(ResolvingIssueMenu {
                number: self.number,
                context: self.context,
                issue: number,
                pulls,
            }),
            stage => Err(MakingMenu {
                number: self.number,
                context: self.context,
                stage,
            }),
        }
    }

    pub fn into_pulling(self) -> Result<PullingMenu, Self> {
        match self.stage {
            MakingStage::Pulling { work, pulls } => Ok(PullingMenu {
                number: self.number,
                context: self.context,
                work,
                pulls,
            }),
            stage => Err(MakingMenu {
                number: self.number,
                context: self.context,
                stage,
            }),
        }
    }

    #[cfg(test)]
    #[must_use]
    pub fn pulling(&self) -> bool {
        matches!(self.stage, MakingStage::Pulling { .. })
    }

    #[cfg(test)]
    #[must_use]
    pub fn doing(&self) -> String {
        match &self.stage {
            MakingStage::ResolvingIssue { number, .. } => format!("Finding {number}…"),
            MakingStage::Pulling { work, pulls } => match pulls.pull().wanted() {
                Wanted::AtHead => format!("Syncing {}…", work.tab()),
                Wanted::AsItIs => format!("Making a worktree of {}…", work.tab()),
            },
            MakingStage::OpeningPulled { work } => format!("Opening {}…", work.tab()),
        }
    }

    #[cfg(test)]
    #[must_use]
    pub fn turning(&self) -> bool {
        matches!(
            self.stage,
            MakingStage::ResolvingIssue { .. }
                | MakingStage::Pulling { .. }
                | MakingStage::OpeningPulled { .. }
        )
    }

    #[cfg(test)]
    #[must_use]
    pub fn lines(&self, width: usize, room: usize, frame: SpinnerFrame) -> MenuLines {
        let body = waiting(&self.doing(), width, Style::new().fg(NAME), frame);
        let (title, right) = match &self.stage {
            MakingStage::ResolvingIssue { dir, number, .. } => {
                (number.to_string(), sidebar::short_cwd(dir.as_str()))
            }
            MakingStage::Pulling { work, .. } | MakingStage::OpeningPulled { work } => {
                (work.tab(), whence(work))
            }
        };
        let (footer, keys) = keyed(width, &[(Hint::Esc, "Close")]);
        let spinner = (!body.is_empty()).then_some(0);
        render_lines(
            None,
            width,
            room,
            Shown {
                title,
                right,
                body,
                spinner,
                spots: Spots::default(),
                footer,
                keys,
                text_cursor: None,
            },
        )
    }
}

impl ResolvingIssueMenu {
    #[must_use]
    pub fn number(&self) -> MenuId {
        self.number
    }

    #[must_use]
    pub fn issue(&self) -> github::IssueNumber {
        self.issue
    }

    #[must_use]
    pub fn start_pull(self, work: Work) -> Pulling {
        MakingMenu::start_pull(self.number, self.context, work, self.pulls)
    }
}

impl PullingMenu {
    #[must_use]
    pub fn off_branch(&self, found: &Result<Found, String>) -> Option<String> {
        let Pulls::Worktree = self.pulls else {
            return None;
        };
        let Ready {
            moved_off: true,
            branch,
            ..
        } = &found.as_ref().ok()?.ready
        else {
            return None;
        };
        Some(format!(
            "{}'s worktree is {}",
            self.work.tab(),
            self.work.off_branch(branch.as_deref())
        ))
    }

    #[must_use]
    pub fn pulled(self, found: Result<Found, String>, watched: Watched) -> PulledDid {
        let PullingMenu {
            number,
            context,
            work,
            pulls,
        } = self;
        let Found {
            on,
            ready:
                Ready {
                    at,
                    folder,
                    branch,
                    moved_off,
                    head_sha,
                    work: readied,
                },
        } = match found {
            Ok(found) => found,
            Err(why) => return PulledDid::Closed(Done::Wrong(format!("menu: {work}: {why}"))),
        };
        if let (Some(agent), true) = (pulls.agent(), moved_off) {
            let off = work.off_branch(branch.as_deref());
            let wrong = Some(format!(
                "{folder} is {off}, so no agent starts there; w opens it"
            ));
            let stage = InteractiveStage::PullChoosing {
                work,
                agent,
                launch: LaunchForm::new(LaunchChoices::default()),
                wrong,
                focus: PullFocus::First,
                navigated: false,
            };
            return PulledDid::Ask(Box::new(InteractiveMenu {
                number,
                context,
                stage,
                skills_asked: None,
            }));
        }
        let at = match (at, watched, &pulls) {
            (
                At::There(_),
                Watched::Behind,
                Pulls::Agent(_, _) | Pulls::Review { .. } | Pulls::Ship { .. },
            ) => At::Unopened,
            (at, Watched::Shown | Watched::Behind, _) => at,
        };
        let origin = context.origin;
        let flow_start = match &pulls {
            Pulls::Ship { harness, skills } => {
                let prompt = match &readied {
                    Readied::Link(link) => match link.kind() {
                        Kind::Issue => Some(format!("{TACKLE} {}", link.url())),
                        Kind::Pull => None,
                    },
                    Readied::Linear(page) => Some(format!("{TACKLE} {}", page.url())),
                    Readied::File { real } => Some(format!("{TACKLE} {real}")),
                };
                Some((
                    *harness,
                    FlowStart::Ship {
                        mode: FlowMode::Unattended,
                        prompt,
                        skills: skills.clone(),
                        terms: Box::default(),
                    },
                ))
            }
            Pulls::Review { harness, skills } => {
                let pr = match &readied {
                    Readied::Link(link) => link.pull_page(),
                    Readied::Linear(_) | Readied::File { .. } => None,
                };
                let Some(pr) = pr else {
                    return PulledDid::Closed(Done::Wrong(format!(
                        "menu: {work}: not a GitHub pull request link"
                    )));
                };
                Some((
                    *harness,
                    FlowStart::Review {
                        pr: Box::new(pr),
                        expected_head: head_sha,
                        skills: skills.clone(),
                    },
                ))
            }
            Pulls::Worktree | Pulls::Agent(_, _) => None,
        };
        if let Some((harness, start)) = flow_start {
            return match at {
                At::There(place) => {
                    let view = place.view_place();
                    PulledDid::Closed(Done::StartFlow {
                        on,
                        worktree: view.worktree().worktree,
                        harness,
                        start,
                        go: Some(Place::View(view)),
                    })
                }
                At::Unopened => {
                    let wants = MakingWants::MakeAndStartFlow {
                        cwd: folder,
                        name: work.tab(),
                        harness,
                        start,
                    };
                    let stage = MakingStage::OpeningPulled {
                        #[cfg(test)]
                        work,
                    };
                    PulledDid::Opening(
                        Box::new(MakingMenu {
                            number,
                            context: Context::of_machine(on, origin),
                            stage,
                        }),
                        wants,
                    )
                }
            };
        }
        let argv = match (pulls, &readied) {
            (Pulls::Worktree, _) => None,
            (Pulls::Review { .. } | Pulls::Ship { .. }, _) => {
                unreachable!("flow pulls returned early above")
            }
            (Pulls::Agent(agent, options), Readied::Link(link)) => {
                assert_eq!(
                    Asks::of_link(link),
                    Asks::Tackle,
                    "PR links use Pulls::Review rather than Pulls::Agent"
                );
                Some(Argv::launch(
                    agent,
                    &options,
                    Some(format!("{TACKLE} {}", link.url())),
                ))
            }
            (Pulls::Agent(agent, options), Readied::Linear(page)) => Some(Argv::launch(
                agent,
                &options,
                Some(format!("{TACKLE} {}", page.url())),
            )),
            (Pulls::Agent(agent, options), Readied::File { real }) => {
                let words = format!("{TACKLE} {real}");
                Some(Argv::launch(agent, &options, Some(words)))
            }
        };
        let argv = match argv.transpose() {
            Ok(argv) => argv,
            Err(why) => return PulledDid::Closed(unstarted(&work, &why)),
        };
        match (at, argv) {
            (At::There(place), None) => {
                PulledDid::Closed(Done::Go(on, Place::View(place.view_place())))
            }
            (At::There(place), Some(argv)) => PulledDid::Closed(Done::Open {
                on,
                placing: Placing::Tab,
                session: place.listed().clone(),
                view: ViewKey::of(place.terminal()),
                opens: Opens::Command(argv),
            }),
            (At::Unopened, argv) => {
                let wants = MakingWants::Make {
                    cwd: folder,
                    name: work.tab(),
                    agent: argv,
                };
                let stage = MakingStage::OpeningPulled {
                    #[cfg(test)]
                    work,
                };
                PulledDid::Opening(
                    Box::new(MakingMenu {
                        number,
                        context: Context::of_machine(on, origin),
                        stage,
                    }),
                    wants,
                )
            }
        }
    }
}

fn render_lines(
    all_keys: Option<SingleKeyShortcuts>,
    width: usize,
    room: usize,
    mut shown: Shown,
) -> MenuLines {
    let body = room.saturating_sub(2);
    if let Some(shortcuts) = all_keys
        && shown.body.len() > body
        && body > 0
    {
        shown.body.truncate(body - 1);
        shown.spots = shown.spots.first(body - 1);
        shown.spots.add(body - 1, 0..width, Choice::AllKeys);
        shown
            .body
            .push(all_keys_line(width.saturating_sub(1), shortcuts));
    }
    shown.lines(width, room)
}

fn render_draw(
    number: MenuId,
    widest: bool,
    buffer: &mut Buffer,
    over: Rect,
    shown: impl Fn(usize, usize) -> Shown,
) -> (Drawn, Cadence, Option<crate::cursor::CursorPlacement>) {
    let mut cadence = Cadence::default();
    let Some((area, spots, spins, cursor)) = float(buffer, over, widest, shown) else {
        return (Drawn::Nothing, cadence, None);
    };
    if spins {
        cadence.spin();
    }
    (
        Drawn::Menu {
            number,
            area,
            spots,
        },
        cadence,
        cursor,
    )
}

fn shown_keys(
    keys: &Keys,
    choosing: bool,
    right: String,
    width: usize,
    shortcuts: SingleKeyShortcuts,
) -> Shown {
    let inner = width.saturating_sub(1);
    let mut spots = Spots::default();
    let tab = Choice::Key(KeyEvent::from(KeyCode::Tab));
    let cursor_active = choosing && keys.cursor_active(shortcuts);
    let selected = cursor_active.then(|| keys.selected()).flatten();
    let (title, body, (footer, footer_keys)) =
        if let Some((_, _, entries, note)) = keys.open_group() {
            let back: &[(Hint, &str)] = if cursor_active {
                &[
                    (Hint::Moves, "Move"),
                    (Hint::Enter, "Select"),
                    (Hint::Backspace, "Back"),
                    (Hint::Esc, "Close"),
                ]
            } else {
                &[(Hint::Backspace, "Back"), (Hint::Esc, "Close")]
            };
            let entry_keys: Vec<char> = entries.iter().map(|entry| entry.key).collect();
            let (key_labels, column) = menu_key_badges(&entry_keys, selected, shortcuts);
            let mut body: Vec<_> = entries
                .iter()
                .zip(key_labels)
                .enumerate()
                .map(|(row, (entry, key_label))| {
                    let mut line = keys_line_of(&key_label, column, entry.label, inner);
                    if selected == Some(row) {
                        line = line.style(Style::new().bg(BOX_HIGHLIGHT));
                    }
                    line
                })
                .collect();
            if choosing {
                spots = sub_spots(entries, width);
            }
            if let Some(note) = note {
                body.extend(wrap(note, inner, Style::new().fg(TAG)));
            }
            if keys.starts() {
                if choosing {
                    spots.add(body.len(), 0..width, tab);
                }
                body.push(agent_line(keys.agent, inner));
            }
            (title(keys), body, keyed(width, back))
        } else {
            let back: &[(Hint, &str)] = if cursor_active {
                &[
                    (Hint::Moves, "Move"),
                    (Hint::Enter, "Select"),
                    (Hint::Esc, "Close"),
                ]
            } else {
                &[(Hint::Esc, "Close")]
            };
            let entry_keys: Vec<char> = keys.root.iter().map(RootEntry::key).collect();
            let (key_labels, column) = menu_key_badges(&entry_keys, selected, shortcuts);
            let body: Vec<_> = keys
                .root
                .iter()
                .zip(key_labels)
                .enumerate()
                .map(|(row, (entry, key_label))| {
                    let mut line = root_line(entry, &key_label, column, inner);
                    if selected == Some(row) {
                        line = line.style(Style::new().bg(BOX_HIGHLIGHT));
                    }
                    line
                })
                .collect();
            if choosing {
                spots = root_spots(&keys.root, width);
            }
            (title(keys), body, keyed(width, back))
        };
    Shown {
        title,
        right,
        body,
        spinner: None,
        spots,
        footer,
        keys: footer_keys,
        text_cursor: None,
    }
}

#[must_use]
pub fn says_lines(says: Says<'_>, width: usize) -> Vec<Line<'static>> {
    match says {
        Says::Hint(hint) => wrap(hint, width, Style::new().fg(NAME)),
        Says::Wrong(wrong) => wrap(wrong, width, Style::new().fg(moonlight::RED)),
    }
}

pub type MenuLines = (
    Vec<Line<'static>>,
    Spots<Choice>,
    Option<usize>,
    Option<(usize, u16)>,
);

struct Shown {
    title: String,
    right: String,
    body: Vec<Line<'static>>,
    spinner: Option<usize>,
    spots: Spots<Choice>,
    footer: Line<'static>,
    keys: Spots<KeyEvent>,
    text_cursor: Option<(usize, u16)>,
}

impl Shown {
    fn takes(&self) -> usize {
        let lines = self.body.iter().chain([&self.footer]);
        let widest = lines.map(|line| line.width() + 1).max().unwrap_or(0);
        let tail = if self.right.is_empty() {
            0
        } else {
            self.right.width() + 3
        };
        widest.max(4 + self.title.width() + tail)
    }

    fn lines(self, width: usize, room: usize) -> MenuLines {
        let Shown {
            title,
            right,
            body,
            spinner,
            spots,
            footer,
            keys,
            text_cursor,
        } = self;
        let mut lines = Vec::with_capacity(room);
        if room >= 2 {
            lines.push(rule(&title, &right, width));
        }
        let ruled = lines.len();
        lines.extend(body.into_iter().take(room.saturating_sub(2)));
        let shown_body = lines.len() - ruled;
        let spinner = spinner
            .filter(|at| width > 0 && *at < shown_body)
            .map(|at| ruled + at);
        let text_cursor = text_cursor
            .filter(|(row, _)| *row < shown_body)
            .map(|(row, col)| (ruled + row, col));
        let mut spots = spots.first(shown_body).down(ruled);
        if room >= 1 {
            spots.extend(keys.map(Choice::Key).down(lines.len()));
            lines.push(footer);
        }
        (lines, spots, spinner, text_cursor)
    }
}

fn float(
    buffer: &mut Buffer,
    over: Rect,
    widest: bool,
    shown: impl Fn(usize, usize) -> Shown,
) -> Option<(
    Rect,
    Spots<Choice>,
    bool,
    Option<crate::cursor::CursorPlacement>,
)> {
    let (fewest, most) = FLOATING;
    let most = most.min(usize::from(over.width.saturating_sub(2)));
    let room = usize::from(over.height.saturating_sub(1));
    if most == 0 || room < 2 {
        return None;
    }
    let inner = if widest {
        most
    } else {
        shown(most, room - 2).takes().clamp(fewest.min(most), most)
    };
    let (lines, spots, spinner, text_cursor) = shown(inner, room - 2).lines(inner, room);
    let (rule, rest) = lines.split_first()?;
    let width = u16::try_from(inner + 2).unwrap_or(over.width);
    let height = u16::try_from(lines.len() + 1).unwrap_or(over.height);
    let area = Rect::new(over.right() - width, over.bottom() - height, width, height);
    boxed(buffer, area, rule, rest);
    let inside = Rect::new(area.x + 1, area.y, width - 2, height - 1);
    let content_area = crate::cursor::box_content(area);
    let cursor = if let Some((row, col)) = text_cursor {
        crate::cursor::CursorPlacement::text_input_at(inside, row, col)
    } else {
        crate::cursor::navigation_on_row(buffer, content_area, content_area.y)
    };
    Some((area, spots.placed(inside), spinner.is_some(), cursor))
}

pub fn boxed(buffer: &mut Buffer, area: Rect, rule: &Line<'_>, lines: &[Line<'_>]) {
    let lines: Vec<&Line<'_>> = lines.iter().collect();
    boxed_lines(buffer, area, rule, &lines);
}

pub fn boxed_lines(buffer: &mut Buffer, area: Rect, rule: &Line<'_>, lines: &[&Line<'_>]) {
    let (Some(inner), Some(last)) = (area.width.checked_sub(2), area.bottom().checked_sub(1))
    else {
        return;
    };
    let edge = Style::new().fg(BOX_EDGE);
    let plain = Style::reset().fg(moonlight::TEXT).bg(moonlight::LIFTED);
    for row in area.rows() {
        buffer.set_string(row.x, row.y, " ".repeat(usize::from(row.width)), plain);
    }
    let set = border::ROUNDED;
    let mut top = vec![Span::styled(set.top_left, edge)];
    top.extend(rule.spans.iter().cloned());
    top.push(Span::styled(set.top_right, edge));
    buffer.set_line(area.x, area.y, &Line::from(top), area.width);
    let right = area.right() - 1;
    for (&line, y) in lines.iter().zip(area.y + 1..last) {
        buffer.set_string(area.x, y, set.vertical_left, edge);
        let mut x = area.x + 1;
        for span in line {
            if x == right {
                break;
            }
            let style = line.style.patch(span.style);
            let ground = style.bg.unwrap_or(moonlight::LIFTED);
            let foreground = style.fg.unwrap_or(moonlight::TEXT);
            let safe = style.patch(moonlight::on(foreground, ground));
            (x, _) = buffer.set_stringn(x, y, &span.content, usize::from(right - x), safe);
        }
        buffer.set_string(right, y, set.vertical_right, edge);
    }
    buffer.set_string(
        area.x,
        last,
        format!(
            "{}{}{}",
            set.bottom_left,
            set.horizontal_bottom.repeat(usize::from(inner)),
            set.bottom_right
        ),
        edge,
    );
}

pub fn wrap(text: &str, width: usize, style: Style) -> Vec<Line<'static>> {
    wrap_joined(text, width, style)
        .into_iter()
        .map(|(line, _)| line)
        .collect()
}

pub fn wrap_joined(text: &str, width: usize, style: Style) -> Vec<(Line<'static>, Option<Join>)> {
    let room = width.saturating_sub(2).max(1);
    let mut chunks = Vec::new();
    let mut line = String::new();
    for word in text.split(' ') {
        let spaced = usize::from(!line.is_empty());
        if !line.is_empty() && line.width() + spaced + word.width() > room {
            chunks.push(std::mem::take(&mut line));
        }
        if !line.is_empty() {
            line.push(' ');
        }
        line.push_str(word);
    }
    if !line.is_empty() {
        chunks.push(line);
    }
    let mut lines = Vec::new();
    for (chunk_at, chunk) in chunks.into_iter().enumerate() {
        for (part_at, wrapped) in sidebar::wrapped(&chunk, width, style)
            .into_iter()
            .enumerate()
        {
            let join = match (chunk_at, part_at) {
                (0, 0) => None,
                (_, 0) => Some(Join::Space),
                (_, _) => Some(Join::Tight),
            };
            lines.push((wrapped, join));
        }
    }
    assert!(
        lines.first().is_none_or(|(_, join)| join.is_none()),
        "the first wrapped line never joins onto a prior line"
    );
    assert_eq!(
        lines.is_empty(),
        text.trim_matches(' ').is_empty(),
        "non-blank text wraps into at least one line"
    );
    lines
}

fn sweeping(repository: &str) -> String {
    format!("Asking gh about the worktrees of {repository}…")
}

fn pruning(count: NonZeroUsize) -> String {
    format!("Deleting {}…", merged_worktrees(count.get()))
}

fn reading(ended: &Ended) -> String {
    format!("Reading what `{}` printed…", ended.command.as_str())
}

fn fetching(page: &PullPage) -> String {
    format!("Asking gh about the checks of {}…", page.number())
}

fn rebasing(branch: &Said) -> String {
    format!("Rebasing {branch} onto upstream…")
}

pub fn waiting(doing: &str, width: usize, style: Style, frame: SpinnerFrame) -> Vec<Line<'static>> {
    let (spinner, turning) = Mark::Busy.glyph(frame);
    let lines = wrap(doing, width.saturating_sub(2), style)
        .into_iter()
        .enumerate();
    let lines = lines.map(|(at, line)| {
        let before = if at == 0 {
            Span::styled(spinner.clone(), turning)
        } else {
            Span::raw(" ")
        };
        Line::from(vec![
            Span::raw(" "),
            before,
            Span::styled(line.to_string(), style),
        ])
    });
    lines.collect()
}

fn merged_worktrees(count: usize) -> String {
    if count == 1 {
        "1 merged worktree".to_owned()
    } else {
        format!("{count} merged worktrees")
    }
}

fn asked_of(plan: &prunes::Plan) -> String {
    let worktrees = merged_worktrees(plan.goes.len());
    let far = |goes: &&prunes::Goes| matches!(goes.pushed, prunes::Pushed::Goes(_));
    match plan.goes.iter().filter(far).count() {
        0 => format!("Delete {worktrees}?"),
        1 => format!("Delete {worktrees} and 1 remote branch?"),
        count => format!("Delete {worktrees} and {count} remote branches?"),
    }
}

fn swept_lines(plan: &prunes::Plan, width: usize, room: usize) -> Vec<Line<'static>> {
    let style = Style::new().fg(NAME);
    let mut lines = if plan.goes.is_empty() {
        wrap("No merged worktree to delete", width, style)
    } else {
        wrap(&asked_of(plan), width, style)
    };
    lines.push(Line::default());
    let kept = plan
        .kept
        .iter()
        .map(|kept| (&kept.folder, kept.why.as_str()));
    let unasked = plan
        .unasked
        .iter()
        .map(|unasked| (&unasked.folder, "lune could not ask"));
    let keeps: Vec<Vec<Line<'static>>> = kept
        .chain(unasked)
        .map(|(worktree, why)| {
            wrap(
                &format!("Keeps {}: {why}", prunes::name_of(worktree)),
                width,
                style,
            )
        })
        .collect();
    let left = room.saturating_sub(lines.len());
    let keeping: usize = keeps.iter().map(Vec::len).sum();
    let goes_room = left.saturating_sub(keeping.min(left / 2));
    let goes = goes_lines(&plan.goes, width, goes_room);
    let keep_room = left.saturating_sub(goes.len());
    lines.extend(goes);
    let mut used = 0;
    for (at, keep) in keeps.iter().enumerate() {
        let rest = keeps.len() - at;
        let room_for_more = if rest > 1 {
            keep_room.saturating_sub(1)
        } else {
            keep_room
        };
        if used + keep.len() > room_for_more {
            if keep_room > used {
                lines.push(Line::styled(format!(" …and {rest} more stay"), style));
            }
            break;
        }
        lines.extend(keep.iter().cloned());
        used += keep.len();
    }
    lines
}

fn goes_lines(goes: &[prunes::Goes], width: usize, room: usize) -> Vec<Line<'static>> {
    let shown = if goes.len() <= room {
        goes.len()
    } else {
        room.saturating_sub(1)
    };
    let numbers: Vec<String> = goes.iter().map(|goes| goes.number.to_string()).collect();
    let size = |goes: &prunes::Goes| goes.bytes.map_or("?".to_owned(), prune::size);
    let sizes: Vec<String> = goes.iter().map(size).collect();
    let widest = |all: &[String]| {
        all.iter()
            .take(shown)
            .map(|it| it.width())
            .max()
            .unwrap_or(0)
    };
    let (numbers_wide, sizes_wide) = (widest(&numbers), widest(&sizes));
    let names: Vec<&str> = goes
        .iter()
        .map(|goes| prunes::name_of(goes.folder.as_str()))
        .collect();
    let names_room = width.saturating_sub(numbers_wide + sizes_wide + 6);
    let longest = names
        .iter()
        .take(shown)
        .map(|name| name.width())
        .max()
        .unwrap_or(0);
    let names_wide = longest.min(names_room);
    let mut lines = Vec::with_capacity(room);
    for at in 0..shown {
        let name = sidebar::cut(names[at], names_wide);
        let gap = " ".repeat(names_wide.saturating_sub(name.width()));
        let (number, size) = (&numbers[at], &sizes[at]);
        let number_gap = " ".repeat(numbers_wide - number.width());
        let size_gap = " ".repeat(sizes_wide - size.width());
        lines.push(Line::from(vec![
            Span::raw(" "),
            Span::styled(format!("{name}{gap}  "), Style::new().fg(NAME)),
            Span::styled(
                format!("{number}{number_gap}  "),
                Style::new().fg(moonlight::MAUVE),
            ),
            Span::styled(format!("{size_gap}{size}"), Style::new().fg(TAG)),
        ]));
    }
    if shown < goes.len() && room > 0 {
        let more = goes.len() - shown;
        lines.push(Line::styled(
            format!(" …and {more} more"),
            Style::new().fg(NAME),
        ));
    }
    lines
}

fn title(keys: &Keys) -> String {
    keys.open_group()
        .map_or_else(|| TITLE.to_owned(), |(_, name, _, _)| name.to_owned())
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum SidebarHint {
    Work,
    Section,
    Inbox,
    InboxActivity,
}

impl SidebarHint {
    #[must_use]
    pub const fn of(showing: Showing, inbox_mode: crate::inbox::InboxMode) -> Self {
        match showing {
            Showing::Work => SidebarHint::Work,
            Showing::Flows | Showing::Reviews | Showing::Orchestrators => SidebarHint::Section,
            Showing::Inbox => match inbox_mode {
                crate::inbox::InboxMode::Inbox => SidebarHint::Inbox,
                crate::inbox::InboxMode::Activity(_) => SidebarHint::InboxActivity,
            },
        }
    }
}

#[derive(Clone, Copy)]
struct HintItem {
    key: KeyCode,
    key_text: &'static str,
    full: &'static str,
    short: &'static str,
}

#[derive(Clone, Copy)]
enum HintLabels {
    Full,
    Short,
    Focus,
    FocusShort,
    None,
}

impl HintLabels {
    const fn label(self, item: HintItem, at: usize, count: usize) -> Option<&'static str> {
        match self {
            HintLabels::Full => Some(item.full),
            HintLabels::Short => Some(item.short),
            HintLabels::Focus => {
                if at > 0 && at + 1 < count {
                    Some(item.full)
                } else {
                    None
                }
            }
            HintLabels::FocusShort => {
                if at > 0 && at + 1 < count {
                    Some(item.short)
                } else {
                    None
                }
            }
            HintLabels::None => None,
        }
    }
}

pub fn sidebar_hint(
    width: usize,
    target: SidebarHint,
    mode: SingleKeyShortcuts,
) -> (Line<'static>, Spots<KeyEvent>) {
    let (search, help, activity, inbox, filter) = match mode {
        SingleKeyShortcuts::Enabled => (
            ("/", " search", " find"),
            ("?", " keys", " keys"),
            ("t", " activity", " act"),
            ("t", " inbox", " inbox"),
            ("c", " filter", " filter"),
        ),
        SingleKeyShortcuts::Alt => (
            ("Alt /", " search", " find"),
            ("Alt ?", " keys", " keys"),
            ("Alt t", " activity", " act"),
            ("Alt t", " inbox", " inbox"),
            ("Alt c", " filter", " filter"),
        ),
        SingleKeyShortcuts::Disabled => (
            ("Find", "", ""),
            ("Keys", "", ""),
            ("Activity", "", ""),
            ("Inbox", "", ""),
            ("Filter", "", ""),
        ),
    };
    const {
        assert!(SIDEBAR_MENU == ' ');
        assert!(Command::Search.key() == '/');
        assert!(ALL_KEYS == '?');
        assert!(crate::inbox::TOGGLE_ACTIVITY == 't');
        assert!(crate::inbox::CYCLE_FILTER == 'c');
        let mut i = 0;
        while i < ALT_REMAPS.len() {
            let plain = ALT_REMAPS[i].0;
            assert!(plain != Command::Search.key());
            assert!(plain != ALL_KEYS);
            assert!(plain != crate::inbox::TOGGLE_ACTIVITY);
            assert!(plain != crate::inbox::CYCLE_FILTER);
            i += 1;
        }
    }
    let space = HintItem {
        key: KeyCode::Char(SIDEBAR_MENU),
        key_text: "Space",
        full: " commands",
        short: " cmd",
    };
    let help_item = HintItem {
        key: KeyCode::Char(ALL_KEYS),
        key_text: help.0,
        full: help.1,
        short: help.2,
    };
    let (items_buf, count) = match target {
        SidebarHint::Work => (
            [
                space,
                HintItem {
                    key: KeyCode::Char(Command::Search.key()),
                    key_text: search.0,
                    full: search.1,
                    short: search.2,
                },
                help_item,
                help_item,
            ],
            3,
        ),
        SidebarHint::Section => (
            [
                space,
                HintItem {
                    key: KeyCode::Tab,
                    key_text: "Tab",
                    full: " next",
                    short: " next",
                },
                help_item,
                help_item,
            ],
            3,
        ),
        SidebarHint::Inbox => (
            [
                space,
                HintItem {
                    key: KeyCode::Char(crate::inbox::TOGGLE_ACTIVITY),
                    key_text: activity.0,
                    full: activity.1,
                    short: activity.2,
                },
                help_item,
                help_item,
            ],
            3,
        ),
        SidebarHint::InboxActivity => (
            [
                space,
                HintItem {
                    key: KeyCode::Char(crate::inbox::CYCLE_FILTER),
                    key_text: filter.0,
                    full: filter.1,
                    short: filter.2,
                },
                HintItem {
                    key: KeyCode::Char(crate::inbox::TOGGLE_ACTIVITY),
                    key_text: inbox.0,
                    full: inbox.1,
                    short: inbox.2,
                },
                help_item,
            ],
            4,
        ),
    };
    assert!(count >= 3);
    assert!(count <= items_buf.len());
    let items = &items_buf[..count];
    let room = width.saturating_sub(1);
    let dim = Style::new().fg(moonlight::MUTE);
    let accent = Style::new().fg(ACCENT);
    let candidates: &[(&str, HintLabels)] = match target {
        SidebarHint::Work | SidebarHint::Section => &[
            (" · ", HintLabels::Full),
            (" · ", HintLabels::Short),
            (" · ", HintLabels::None),
        ],
        SidebarHint::Inbox | SidebarHint::InboxActivity => &[
            (" · ", HintLabels::Full),
            (" · ", HintLabels::Short),
            (" · ", HintLabels::Focus),
            (" · ", HintLabels::FocusShort),
            (" · ", HintLabels::None),
        ],
    };
    let measure = |(separator, labels): (&str, HintLabels)| -> usize {
        let mut total = 0;
        for (at, item) in items.iter().enumerate() {
            if at > 0 {
                total += separator.width();
            }
            total += item.key_text.width();
            if let Some(label) = labels.label(*item, at, items.len()) {
                total += label.width();
            }
        }
        total
    };
    let (separator, labels) = candidates
        .iter()
        .copied()
        .find(|&candidate| measure(candidate) <= room)
        .unwrap_or((" ", HintLabels::None));
    let mut spans = Vec::with_capacity(1 + items.len() * 3);
    spans.push(Span::raw(" "));
    let mut spots = Spots::default();
    let mut column = 1usize;
    for (at, item) in items.iter().enumerate() {
        if at > 0 {
            spans.push(Span::styled(separator, dim));
            column += separator.width();
        }
        let start = column;
        spans.push(Span::styled(item.key_text, accent));
        column += item.key_text.width();
        if let Some(label) = labels.label(*item, at, items.len())
            && !label.is_empty()
        {
            column += label.width();
            spans.push(Span::styled(label, dim));
        }
        if column <= width {
            spots.add(0, start..column, KeyEvent::from(item.key));
        }
    }
    if measure((separator, labels)) <= room {
        assert!(
            column <= width,
            "chosen sidebar hint fits within requested width"
        );
    }
    (Line::from(spans), spots)
}

pub fn shortcuts(
    title: &str,
    keys: &[(Label, &str)],
    width: usize,
    room: usize,
    mode: SingleKeyShortcuts,
    chord_pending: bool,
) -> (Vec<Line<'static>>, Spots<KeyEvent>) {
    let inner = width.saturating_sub(1);
    let spelled: Vec<String> = keys
        .iter()
        .map(|(label, _)| {
            if chord_pending {
                label.to_string()
            } else {
                single_key_label(*label, mode)
            }
        })
        .collect();
    let column = spelled
        .iter()
        .map(|spelled| spelled.width())
        .max()
        .unwrap_or(0);
    let rows = keys.iter().zip(&spelled).map(|((label, does), spelled)| {
        (keys_line_of(spelled, column, does, inner), label.pressed())
    });
    fitted(title, rows.collect(), width, room, mode)
}

fn fitted(
    title: &str,
    rows: Vec<(Line<'static>, Option<KeyEvent>)>,
    width: usize,
    room: usize,
    mode: SingleKeyShortcuts,
) -> (Vec<Line<'static>>, Spots<KeyEvent>) {
    let mut lines = Vec::with_capacity(room);
    let mut spots = Spots::default();
    if room == 0 {
        return (lines, spots);
    }
    let all = rows.len() < room;
    if all || room >= 2 {
        lines.push(rule(title, "", width));
    }
    let shown = if all {
        rows.len()
    } else {
        room.saturating_sub(2)
    };
    for (line, pressed) in rows.into_iter().take(shown) {
        if let Some(pressed) = pressed {
            spots.add(lines.len(), 0..width, pressed);
        }
        lines.push(line);
    }
    if !all {
        spots.add(
            lines.len(),
            0..width,
            KeyEvent::from(KeyCode::Char(ALL_KEYS)),
        );
        lines.push(all_keys_line(width.saturating_sub(1), mode));
    }
    (lines, spots)
}

#[derive(Debug, Default)]
pub struct AllKeys {
    first: usize,
}

struct KeysRow {
    keys: String,
    does: String,
}

impl KeysRow {
    fn of(action: Action, keys: String) -> KeysRow {
        KeysRow {
            keys,
            does: action.name().to_owned(),
        }
    }
}

const fn mode_chord_covered(action: Action) -> bool {
    matches!(
        action,
        Action::NormalMode
            | Action::LockMode
            | Action::WindowMove
            | Action::ViewLeft
            | Action::ViewDown
            | Action::ViewUp
            | Action::ViewRight
            | Action::Menu
            | Action::Grow
            | Action::Shrink
            | Action::ReadAloud
            | Action::PauseAloud
            | Action::StopAloud
            | Action::Dictate
    )
}

const _: () = {
    assert!(matches!(
        actions::LEFT,
        (KeyCode::Char('h'), KeyModifiers::CONTROL)
    ));
    assert!(matches!(
        actions::DOWN,
        (KeyCode::Char('j'), KeyModifiers::CONTROL)
    ));
    assert!(matches!(
        actions::UP,
        (KeyCode::Char('k'), KeyModifiers::CONTROL)
    ));
    assert!(matches!(
        actions::RIGHT,
        (KeyCode::Char('l'), KeyModifiers::CONTROL)
    ));
    let mut index = 0;
    while index < Action::ALL.len() {
        let action = Action::ALL[index];
        match action.chord_spec() {
            Some(spec) => match spec.scope {
                ChordScope::Anywhere => assert!(
                    !mode_chord_covered(action),
                    "Anywhere chords belong only in the Anywhere section"
                ),
                ChordScope::Unlocked
                | ChordScope::Normal
                | ChordScope::Insert
                | ChordScope::InsertAndLocked => assert!(
                    mode_chord_covered(action),
                    "every mode-scoped chord appears in the Modes section of AllKeys"
                ),
            },
            None => assert!(
                !mode_chord_covered(action),
                "only chorded actions appear in the Modes section of AllKeys"
            ),
        }
        index += 1;
    }
};

const MENU_FALLBACK_LABEL: &str = "Space / palette";

fn format_single_key_label(
    label: Label,
    keys: SingleKeyShortcuts,
    remaps: &[(char, char)],
    disabled_fallback: Option<&str>,
) -> String {
    match (label, keys) {
        (Label::Key(KeyCode::Char(' '), KeyModifiers::NONE), _) => label.to_string(),
        (
            Label::Key(KeyCode::Char(_), KeyModifiers::NONE)
            | Label::Two(_, _)
            | Label::Chord(_, _),
            SingleKeyShortcuts::Disabled,
        ) => disabled_fallback.unwrap_or("off").to_owned(),
        (Label::Key(KeyCode::Char(c), KeyModifiers::NONE), SingleKeyShortcuts::Alt) => {
            format!("Alt {}", alt_char(remaps, c))
        }
        (Label::Two(first, second), SingleKeyShortcuts::Alt) => {
            let first = alt_char(remaps, first.get());
            let second = alt_char(remaps, second.get());
            format!("Alt {first} / Alt {second}")
        }
        (Label::Chord(first, second), SingleKeyShortcuts::Alt) => {
            let first = alt_char(remaps, first.get());
            format!("Alt {first} {second}")
        }
        (Label::Pair(first, second), _) => {
            assert!(
                !matches!(first, (KeyCode::Char(_), KeyModifiers::NONE)),
                "Label::Pair first key is non-character or modified"
            );
            assert!(
                !matches!(second, (KeyCode::Char(_), KeyModifiers::NONE)),
                "Label::Pair second key is non-character or modified"
            );
            label.to_string()
        }
        (
            Label::Key(..) | Label::Two(..) | Label::Chord(..),
            SingleKeyShortcuts::Enabled | SingleKeyShortcuts::Alt | SingleKeyShortcuts::Disabled,
        ) => label.to_string(),
    }
}

pub(crate) fn single_key_label(label: Label, keys: SingleKeyShortcuts) -> String {
    format_single_key_label(label, keys, &ALT_REMAPS, None)
}

fn pane_single_key_label(label: Label, keys: SingleKeyShortcuts) -> String {
    format_single_key_label(label, keys, &PANE_ALT_REMAPS, None)
}

fn normal_key_has_menu_fallback(label: Label) -> bool {
    matches!(
        label,
        Label::Key(
            KeyCode::Char(
                CLEAR_LEFT_ORDERS
                    | HIDE_REVIEW
                    | TOGGLE_HIDDEN_REVIEWS
                    | crate::inbox::RESOLVE_NEED
                    | crate::inbox::REFRESH
                    | crate::inbox::TOGGLE_ACTIVITY
                    | crate::inbox::CYCLE_FILTER
            ),
            KeyModifiers::NONE
        )
    ) || label == Label::char(Command::Reorder.key())
}

fn visual_key_has_menu_fallback(label: Label) -> bool {
    matches!(
        label,
        Label::Two(first, second) if first.get() == 'w' && second.get() == 'b'
    ) || matches!(
        label,
        Label::Chord(first, second) if first.get() == 'g' && second.get() == 'g'
    ) || matches!(
        label,
        Label::Key(
            KeyCode::Char('G' | '/' | 'n' | 'N' | 'v' | 'V' | 'y' | crate::visual::TEXT_FLASH_KEY),
            KeyModifiers::NONE
        )
    )
}

fn dashboard_key_has_menu_fallback(label: Label) -> bool {
    matches!(
        label,
        Label::Key(KeyCode::Char('r' | 'p' | 'x'), KeyModifiers::NONE)
    )
}

fn file_key_has_menu_fallback(label: Label) -> bool {
    matches!(
        label,
        Label::Key(KeyCode::Char('/' | 'e'), KeyModifiers::NONE)
    ) || matches!(
        label,
        Label::Two(first, second) if first.get() == 'n' && second.get() == 'N'
    )
}

impl AllKeys {
    fn groups(keys: SingleKeyShortcuts) -> [(&'static str, Vec<KeysRow>); 16] {
        let named = |entries: &[(Label, &str)]| -> Vec<KeysRow> {
            let row = |(label, does): &(Label, &str)| KeysRow {
                keys: label.to_string(),
                does: (*does).to_owned(),
            };
            entries.iter().map(row).collect()
        };
        let named_normal = |entries: &[(Label, &str)]| -> Vec<KeysRow> {
            let row = |(label, does): &(Label, &str)| {
                let fallback = normal_key_has_menu_fallback(*label).then_some(MENU_FALLBACK_LABEL);
                KeysRow {
                    keys: format_single_key_label(*label, keys, &ALT_REMAPS, fallback),
                    does: (*does).to_owned(),
                }
            };
            entries.iter().map(row).collect()
        };
        let named_pane =
            |entries: &[(Label, &str)], fallback_for: fn(Label) -> bool| -> Vec<KeysRow> {
                let row = |(label, does): &(Label, &str)| {
                    let fallback = fallback_for(*label).then_some(MENU_FALLBACK_LABEL);
                    KeysRow {
                        keys: format_single_key_label(*label, keys, &PANE_ALT_REMAPS, fallback),
                        does: (*does).to_owned(),
                    }
                };
                entries.iter().map(row).collect()
            };
        let chord_row = |(code, modifiers): actions::Chord, does: &str| KeysRow {
            keys: Label::Key(code, modifiers).to_string(),
            does: does.to_owned(),
        };
        let insert_keys = match keys {
            SingleKeyShortcuts::Enabled => "i / a / Enter",
            SingleKeyShortcuts::Disabled => "Enter",
            SingleKeyShortcuts::Alt => "Alt i / Alt a / Enter",
        };
        let window_prefix = Label::Key(actions::WINDOW.0, actions::WINDOW.1);
        let window_row = |then: &str, does: &str| KeysRow {
            keys: format!("{window_prefix} {then}"),
            does: does.to_owned(),
        };
        let modes = vec![
            chord_row(actions::NORMAL, "Normal in sidebar"),
            KeysRow {
                keys: "Esc Esc".to_owned(),
                does: "Send Esc to the program (Insert)".to_owned(),
            },
            chord_row(actions::LOCK, "Insert / Locked (per view)"),
            KeysRow {
                keys: insert_keys.to_owned(),
                does: "Normal on view to Insert (snaps to bottom)".to_owned(),
            },
            KeysRow {
                keys: insert_keys.to_owned(),
                does: "Sidebar row to Insert (or Locked)".to_owned(),
            },
            window_row("h/j/k/l", "Move views or sidebar (Normal)"),
            window_row("z", "Zoom the pane, or back (Normal)"),
            window_row("v/s", "Split right, or down (Normal)"),
            window_row("H/J/K/L", "Swap panes that way (Normal)"),
            window_row(">/<", "Wider, or narrower pane (Normal)"),
            window_row("+/-", "Taller, or shorter pane (Normal)"),
            window_row("Shift ←", "Grow that way, any arrow (Normal)"),
            KeysRow {
                keys: "Ctrl h/j/k/l".to_owned(),
                does: "Move views or sidebar (Normal)".to_owned(),
            },
            chord_row(actions::LEADER, "Commands menu (views, diff, log)"),
            chord_row(actions::GROW, "Layout: Grow (Normal)"),
            chord_row(actions::SHRINK, "Layout: Shrink (Normal)"),
            chord_row(crate::aloud::KEY, "Voice: Read aloud (Normal, Insert)"),
            chord_row(crate::aloud::TOGGLE, "Voice: Pause/resume reading (Normal)"),
            chord_row(crate::aloud::STOPS, "Voice: Stop reading (Normal)"),
            chord_row(crate::dictation::KEY, "Voice: Dictate (Normal, Insert)"),
            chord_row(crate::images::KEY, "Paste image (Insert)"),
        ];
        let visual = named_pane(&VISUAL_KEYS, visual_key_has_menu_fallback);
        let review = named_pane(&REVIEW_KEYS, |_| true);
        let file = named_pane(&FILE_KEYS, file_key_has_menu_fallback);
        let dashboard = named_pane(&DASHBOARD_KEYS, dashboard_key_has_menu_fallback);
        let related = |awaited: &str, waits: &str| {
            [(Relation::AWAITED_BY, awaited), (Relation::WAITS_ON, waits)].map(|(mark, does)| {
                KeysRow {
                    keys: mark.to_owned(),
                    does: does.to_owned(),
                }
            })
        };
        let mut board = named_pane(&BOARD_KEYS, |_| false);
        board.push(KeysRow {
            keys: format!("Space {}", Domain::Ship.key()),
            does: "Ship menu of the card".to_owned(),
        });
        board.extend(related(
            "The selected card waits for it",
            "It waits on the selected card",
        ));
        let sidebar = Command::ALL.into_iter().map(|command| KeysRow {
            keys: single_key_label(Label::char(command.key()), keys),
            does: command.name().to_owned(),
        });
        let mut flows = named_normal(&FLOWS_SECTION_KEYS);
        flows.extend(related(
            "The selected flow waits for it",
            "It waits on the selected flow",
        ));
        let mut commands = Vec::new();
        for domain in Domain::ALL {
            for action in domain.actions() {
                let (keys, does) = match action.placement() {
                    Placement::Leaf { .. } => (domain.key().to_string(), domain.name().to_owned()),
                    Placement::Sub { key, .. } => (
                        format!("{} {key}", domain.key()),
                        format!("{}: {}", domain.name(), action.name()),
                    ),
                    _ => continue,
                };
                commands.push(KeysRow { keys, does });
            }
        }
        commands.extend(named(&MENU_MOVES));
        let pasted = Action::pasted().map(|(action, key)| KeysRow::of(action, key.to_string()));
        let anywhere = Action::anywhere().map(|(action, (code, modifiers))| {
            let does = match action.domain() {
                Some(domain) => format!("{}: {}", domain.name(), action.name()),
                None => action.name().to_owned(),
            };
            KeysRow {
                keys: Label::Key(code, modifiers).to_string(),
                does,
            }
        });
        [
            ("Modes", modes),
            ("Move", named_normal(&MOVES)),
            ("Sections", named_normal(&SECTION_KEYS)),
            ("Flows", flows),
            ("Overnight queue", named_normal(&OVERNIGHT_KEYS)),
            ("Reviews", named_normal(&REVIEWS_SECTION_KEYS)),
            ("Inbox", named_normal(&INBOX_SECTION_KEYS)),
            ("Sidebar", sidebar.collect()),
            ("Visual", visual),
            ("Review", review),
            ("File", file),
            ("Dashboard", dashboard),
            ("Board", board),
            ("Commands", commands),
            ("Pasted link", pasted.collect()),
            ("Anywhere", anywhere.collect()),
        ]
    }

    fn rows(width: usize, keys: SingleKeyShortcuts) -> Vec<Line<'static>> {
        let inner = width.saturating_sub(1);
        let bold = Style::new().add_modifier(Modifier::BOLD);
        let mut rows = Vec::new();
        for (name, keys) in AllKeys::groups(keys) {
            rows.push(Line::from(vec![Span::raw(" "), Span::styled(name, bold)]));
            let column = keys.iter().map(|row| row.keys.width()).max().unwrap_or(0);
            rows.extend(
                keys.iter()
                    .map(|row| keys_line_of(&row.keys, column, &row.does, inner)),
            );
        }
        rows
    }

    pub fn scroll(&mut self, by: isize, room: usize, keys: SingleKeyShortcuts) {
        let body = room.saturating_sub(2);
        let last = AllKeys::rows(0, keys).len().saturating_sub(body);
        self.first = self.first.min(last).saturating_add_signed(by).min(last);
    }

    pub fn lines(
        &self,
        width: usize,
        room: usize,
        keys: SingleKeyShortcuts,
    ) -> (Vec<Line<'static>>, Spots<KeyEvent>) {
        let rows = AllKeys::rows(width, keys);
        let body = room.saturating_sub(2);
        let first = self.first.min(rows.len().saturating_sub(body));
        let shown = rows.len().min(first + body);
        let right = if rows.len() > body {
            format!("{shown}/{}", rows.len())
        } else {
            String::new()
        };
        let mut lines = Vec::with_capacity(room);
        if room >= 2 {
            lines.push(rule(ALL_KEYS_DOES, &right, width));
        }
        lines.extend(rows.into_iter().skip(first).take(body));
        if room == 0 {
            return (lines, Spots::default());
        }
        let (keys, spots) = keyed(width, &[(Hint::Moves, "Scroll"), (Hint::Esc, "Close")]);
        let at = lines.len();
        lines.push(keys);
        (lines, spots.down(at))
    }
}

fn root_spots(entries: &[RootEntry], width: usize) -> Spots<Choice> {
    let mut spots = Spots::default();
    for (line, entry) in entries.iter().enumerate() {
        spots.add(line, 0..width, Choice::MenuEntry(entry.key()));
    }
    spots
}

fn sub_spots(entries: &[SubEntry], width: usize) -> Spots<Choice> {
    let mut spots = Spots::default();
    for (line, entry) in entries.iter().enumerate() {
        spots.add(line, 0..width, Choice::MenuEntry(entry.key));
    }
    spots
}

#[must_use]
pub fn rule_fits(title: &str, right: &str, width: usize) -> bool {
    let head = 2 + 1 + 1;
    let tail = right.width() + 3;
    !right.is_empty() && head + title.width() + tail <= width
}

pub const BOX_HIGHLIGHT: Color = moonlight::SELECTION_BOX;
pub const BOX_EDGE: Color = moonlight::EDGE;

pub fn rule(title: &str, right: &str, width: usize) -> Line<'static> {
    let dim = Style::new().fg(BOX_EDGE);
    let head = 2 + 1 + 1;
    let tail = right.width() + 3;
    let fits = rule_fits(title, right, width);
    let tail = if fits { tail } else { 0 };
    let title = sidebar::cut(title, width.saturating_sub(head + tail));
    let stretch = width.saturating_sub(head - 1 + title.width() + tail);
    let mut spans = vec![
        Span::styled("─ ", dim),
        Span::styled(
            title,
            Style::new()
                .fg(moonlight::TEXT)
                .add_modifier(Modifier::BOLD),
        ),
        Span::raw(" "),
        Span::styled("─".repeat(stretch), dim),
    ];
    if fits {
        spans.push(Span::raw(" "));
        spans.push(Span::styled(
            right.to_owned(),
            Style::new().fg(moonlight::readable_on(TAG, moonlight::LIFTED)),
        ));
        spans.push(Span::raw(" "));
        spans.push(Span::styled("─", dim));
    }
    Line::from(spans)
}

fn root_line(entry: &RootEntry, key_label: &str, column: usize, inner: usize) -> Line<'static> {
    match entry {
        RootEntry::Leaf { label, .. } => keys_line_of(key_label, column, label, inner),
        RootEntry::Group { name, .. } => {
            let room = inner.saturating_sub(column + GAP);
            let pad = column.saturating_sub(key_label.width()) + GAP;
            Line::from(vec![
                Span::raw(" "),
                Span::styled(key_label.to_owned(), Style::new().fg(ACCENT)),
                Span::raw(" ".repeat(pad)),
                Span::raw(sidebar::cut(name, room.saturating_sub(1 + GROUP.width()))),
                Span::raw(" "),
                Span::styled(GROUP, Style::new().fg(TAG)),
            ])
        }
    }
}

const fn flow_harness_key(harness: FlowHarness) -> char {
    match harness {
        FlowHarness::ClaudeCode => 'c',
        FlowHarness::Pi => 'p',
        FlowHarness::Antigravity => 'a',
        FlowHarness::Codex => 'x',
    }
}

const fn flow_harness_note(state: FlowHarnessState, harness: FlowHarness) -> &'static str {
    if !state.allows(harness) {
        return " · unavailable overnight";
    }
    let is_current = match state.current {
        Some(current) => current.is(harness.harness()),
        None => false,
    };
    let is_next = match state.next {
        Some(next) => next.harness().is(harness.harness()),
        None => false,
    };
    if is_current && state.next.is_some() {
        " · current (clears next)"
    } else if is_current {
        " · current"
    } else if is_next {
        " · next"
    } else {
        ""
    }
}

fn keys_line_styled(
    keys: &str,
    column: usize,
    does: &str,
    inner: usize,
    key_style: Style,
    name_style: Style,
) -> Line<'static> {
    let room = inner.saturating_sub(column + GAP);
    let pad = column.saturating_sub(keys.width()) + GAP;
    Line::from(vec![
        Span::raw(" "),
        Span::styled(keys.to_owned(), key_style),
        Span::raw(" ".repeat(pad)),
        Span::styled(sidebar::cut(does, room), name_style),
    ])
}

fn keys_line_of(keys: &str, column: usize, does: &str, inner: usize) -> Line<'static> {
    keys_line_styled(
        keys,
        column,
        does,
        inner,
        Style::new().fg(ACCENT),
        Style::new().fg(NAME),
    )
}

fn muted_keys_line_of(keys: &str, column: usize, does: &str, inner: usize) -> Line<'static> {
    let muted = Style::new().fg(moonlight::MUTE);
    keys_line_styled(keys, column, does, inner, muted, muted)
}

fn all_keys_line(inner: usize, mode: SingleKeyShortcuts) -> Line<'static> {
    let help = single_key_label(Label::char(ALL_KEYS), mode);
    keys_line_of(&help, help.width(), ALL_KEYS_DOES, inner)
}

pub(crate) fn agent_line(agent: Picked, inner: usize) -> Line<'static> {
    let name = agents::name(agent.harness());
    let view = match agent {
        Picked::ByView(_) => Some(VIEW_S),
        Picked::ByYou(_) => None,
    };
    let key = Hint::Tab.label();
    let wide = |(view, does): &(Option<&str>, Option<&str>)| {
        let view = view.map_or(0, UnicodeWidthStr::width);
        let does = does.map_or(0, |does| 1 + does.width());
        icons::WIDTH + 1 + name.width() + view + GAP + key.width() + does
    };
    let does = NEXT_DOES.map(Some);
    let tries = [(view, does[0]), (view, does[1]), (view, None), (None, None)];
    let icon = icons::harness(agent.harness());
    let mut spans = vec![Span::raw(" "), Span::raw(icon), Span::raw(" ")];
    match tries.into_iter().find(|tried| wide(tried) <= inner) {
        Some((view, does)) => {
            spans.push(Span::raw(name));
            spans.extend(view.map(|view| Span::styled(view, Style::new().fg(NAME))));
            spans.push(Span::raw(" ".repeat(GAP)));
            spans.push(Span::styled(key, Style::new().fg(ACCENT)));
            if let Some(does) = does {
                spans.push(Span::raw(" "));
                spans.push(Span::styled(does, Style::new().fg(NAME)));
            }
        }
        None => spans.push(Span::raw(sidebar::cut(
            name,
            inner.saturating_sub(icons::WIDTH + 1),
        ))),
    }
    Line::from(spans)
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Hint {
    Esc,
    Backspace,
    Enter,
    Space,
    Tab,
    Delete,
    Char(char),
    Ctrl(char),
    Alt(char),
    Moves,
    Pages,
    AnyKey,
    AnyOtherKey,
}

impl Hint {
    fn label(self) -> String {
        match self {
            Hint::Esc => "<ESC>".to_owned(),
            Hint::Backspace => "<BS>".to_owned(),
            Hint::Enter => "<ENTER>".to_owned(),
            Hint::Space => "<SPACE>".to_owned(),
            Hint::Tab => "<TAB>".to_owned(),
            Hint::Delete => "<Del>".to_owned(),
            Hint::Char(c) => format!("<{c}>"),
            Hint::Ctrl(c) => format!("<Ctrl {c}>"),
            Hint::Alt(c) => format!("<Alt {c}>"),
            Hint::Moves => "<↓↑>".to_owned(),
            Hint::Pages => "<Pg↑↓>".to_owned(),
            Hint::AnyKey => "<any key>".to_owned(),
            Hint::AnyOtherKey => "<any other key>".to_owned(),
        }
    }

    fn key(self) -> Option<KeyEvent> {
        let (code, modifiers) = match self {
            Hint::Esc => (KeyCode::Esc, KeyModifiers::NONE),
            Hint::Backspace => (KeyCode::Backspace, KeyModifiers::NONE),
            Hint::Enter => (KeyCode::Enter, KeyModifiers::NONE),
            Hint::Space => (KeyCode::Char(' '), KeyModifiers::NONE),
            Hint::Tab => (KeyCode::Tab, KeyModifiers::NONE),
            Hint::Delete => (KeyCode::Delete, KeyModifiers::NONE),
            Hint::Char(c) => (KeyCode::Char(c), KeyModifiers::NONE),
            Hint::Ctrl(c) => (KeyCode::Char(c), KeyModifiers::CONTROL),
            Hint::Alt(c) => (KeyCode::Char(c), KeyModifiers::ALT),
            Hint::Moves | Hint::Pages | Hint::AnyKey | Hint::AnyOtherKey => return None,
        };
        Some(KeyEvent::new(code, modifiers))
    }
}

#[must_use]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum DiscardOutcome {
    Ignore,
    Armed,
    Close,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct DiscardGuard {
    armed: bool,
}

impl DiscardGuard {
    pub const HINT: (Hint, &'static str) = (Hint::Esc, "Press again to discard");

    #[must_use]
    pub const fn new() -> Self {
        Self { armed: false }
    }

    #[must_use]
    pub const fn is_armed(self) -> bool {
        self.armed
    }

    #[must_use]
    pub const fn hint() -> (Hint, &'static str) {
        Self::HINT
    }

    pub fn disarm(&mut self) -> bool {
        std::mem::replace(&mut self.armed, false)
    }

    pub fn on_esc(&mut self, kind: KeyEventKind, dirty: bool) -> DiscardOutcome {
        if kind != KeyEventKind::Press {
            return DiscardOutcome::Ignore;
        }
        if !dirty || self.armed {
            self.armed = false;
            return DiscardOutcome::Close;
        }
        self.armed = true;
        DiscardOutcome::Armed
    }

    pub fn on_non_esc(&mut self, kind: KeyEventKind) {
        if kind != KeyEventKind::Release {
            self.armed = false;
        }
    }
}

pub fn keys_line(width: usize, keys: &[(Hint, &str)]) -> Line<'static> {
    keyed(width, keys).0
}

fn labeled_tight_width<R>(hints: &[(Hint, &str, R)]) -> usize {
    if hints.is_empty() {
        return 0;
    }
    let items: usize = hints
        .iter()
        .map(|(hint, does, _)| hint.label().width() + 1 + does.width())
        .sum();
    items + hints.len() - 1
}

#[must_use]
pub fn fit_hints<R: Ord>(width: usize, mut hints: Vec<(Hint, &str, R)>) -> Vec<(Hint, &str)> {
    let initial_count = hints.len();
    let room = width.saturating_sub(1);
    let mut dropped = 0usize;
    while hints.len() > 1 && labeled_tight_width(&hints) > room {
        assert!(dropped < initial_count);
        let drop_at = hints
            .iter()
            .enumerate()
            .max_by_key(|(index, (_, _, rank))| (rank, *index))
            .map(|(index, _)| index)
            .expect("non-empty hints has a highest drop rank");
        hints.remove(drop_at);
        dropped += 1;
    }
    if hints.len() > 1 {
        assert!(labeled_tight_width(&hints) <= room);
    }
    assert!(hints.len() <= initial_count);
    hints
        .into_iter()
        .map(|(hint, label, _)| (hint, label))
        .collect()
}

pub fn keyed(width: usize, keys: &[(Hint, &str)]) -> (Line<'static>, Spots<KeyEvent>) {
    let labels: Vec<String> = keys.iter().map(|(hint, _)| hint.label()).collect();
    let spelled = |sep: &str| -> Vec<String> {
        let each = labels.iter().zip(keys);
        each.map(|(label, (_, does))| format!("{label}{sep}{does}"))
            .collect()
    };
    let candidates: [(Vec<String>, &str); 4] = [
        (spelled(" - "), ", "),
        (spelled(" "), "  "),
        (spelled(" "), " "),
        (labels.clone(), "/"),
    ];
    let room = width.saturating_sub(1);
    let fits = |(each, joiner): &(Vec<String>, &str)| each.join(joiner).width() <= room;
    let (each, joiner) = candidates
        .into_iter()
        .find(fits)
        .unwrap_or_else(|| (labels.clone(), ""));
    let dim = Style::new().fg(moonlight::MUTE);
    let mut spans = vec![Span::raw(" ")];
    let mut spots = Spots::default();
    let mut column = 1;
    for (at, ((shown, label), (hint, _))) in each.iter().zip(&labels).zip(keys).enumerate() {
        if at > 0 {
            spans.push(Span::styled(joiner.to_owned(), dim));
            column += joiner.width();
        }
        spans.push(Span::styled(label.clone(), Style::new().fg(ACCENT)));
        let words = &shown[label.len()..];
        if !words.is_empty() {
            spans.push(Span::styled(words.to_owned(), dim));
        }
        if let Some(pressed) = hint.key() {
            spots.add(0, column..column + shown.width(), pressed);
        }
        column += shown.width();
    }
    (Line::from(spans), spots)
}

#[must_use]
pub fn skill_list(
    search: &Search,
    width: usize,
    rows_max: usize,
) -> (Vec<Line<'static>>, Spots<Name>) {
    skill_rows(search, None, width, rows_max)
}

#[must_use]
pub fn skill_checklist(
    search: &Search,
    checked: &[lune_domain::flows::SkillName],
    width: usize,
    rows_max: usize,
) -> (Vec<Line<'static>>, Spots<Name>) {
    skill_rows(search, Some(checked), width, rows_max)
}

fn skill_rows(
    search: &Search,
    checked: Option<&[lune_domain::flows::SkillName]>,
    width: usize,
    rows_max: usize,
) -> (Vec<Line<'static>>, Spots<Name>) {
    let mut spots = Spots::default();
    if rows_max == 0 {
        return (Vec::new(), spots);
    }
    let dim = Style::new().fg(moonlight::MUTE);
    let note_line = |note: &str, style: Style| {
        let inner = width.saturating_sub(1);
        let note = Line::styled(format!(" {}", sidebar::cut(note, inner)), style);
        (vec![note], Spots::default())
    };
    let matched = match search.listing() {
        Listing::Finding => return note_line("finding skills…", dim),
        Listing::Failed(why) => return note_line(why, Style::new().fg(moonlight::RED)),
        Listing::Empty => return note_line("no skills here", dim),
        Listing::NoMatch => return note_line("no match", dim),
        Listing::Matched(matched) => matched,
    };
    let selected_index = matched.selected();
    let start_index = (selected_index + 1).saturating_sub(rows_max);
    let shown = matched.iter().enumerate().skip(start_index).take(rows_max);
    let mut lines = Vec::with_capacity(rows_max.min(matched.count()));
    for (at_index, (skill, hits)) in shown {
        spots.add(lines.len(), 0..width, skill.name.clone());
        let is_checked = checked.map(|picked| {
            picked
                .iter()
                .any(|entry| entry.as_str() == skill.name.as_str())
        });
        lines.push(skill_row(
            skill.name.as_str(),
            &skill.description,
            hits,
            is_checked,
            at_index == selected_index,
            width,
        ));
    }
    assert_ne!(lines.len(), 0);
    assert!(lines.len() <= rows_max);
    (lines, spots)
}

fn skill_row(
    name: &str,
    description: &str,
    hits: &[usize],
    checked: Option<bool>,
    selected: bool,
    width: usize,
) -> Line<'static> {
    let (prefix, prefix_style) = match checked {
        None => ("", Style::default()),
        Some(true) => (
            "[x] ",
            Style::new()
                .fg(moonlight::GREEN)
                .add_modifier(Modifier::BOLD),
        ),
        Some(false) => ("[ ] ", Style::new().fg(moonlight::MUTE)),
    };
    let inner = width
        .saturating_sub(moonlight::SELECTION_GUTTER)
        .saturating_sub(prefix.width());
    let name = sidebar::cut(&format!("/{name}"), inner);
    let lit = Style::new().fg(ACCENT).add_modifier(Modifier::BOLD);
    let mut spans = Vec::new();
    if !prefix.is_empty() {
        spans.push(Span::styled(prefix, prefix_style));
    }
    for (at, c) in name.chars().enumerate() {
        let hit = at > 0 && hits.contains(&(at - 1));
        spans.push(Span::styled(
            c.to_string(),
            if hit { lit } else { Style::new().fg(NAME) },
        ));
    }
    let room = inner.saturating_sub(name.width() + GAP);
    if room > 0 && !description.is_empty() {
        spans.push(Span::raw(" ".repeat(GAP)));
        let dim = Style::new().fg(moonlight::MUTE);
        spans.push(Span::styled(sidebar::cut(description, room), dim));
    }
    let state = moonlight::SelectionState::focused_if(selected);
    moonlight::selection_line(Line::from(spans), state, state.box_ground())
}

fn search_lines(
    search: &Search,
    width: usize,
    rows_max: usize,
) -> (Vec<Line<'static>>, Spots<Choice>, Option<u16>) {
    let Some(list_rows_max) = rows_max.checked_sub(1) else {
        return (Vec::new(), Spots::default(), None);
    };
    let list_rows = search.total().clamp(1, SEARCH_ROWS).min(list_rows_max);
    let (body, spots) = skill_list(search, width, list_rows);
    assert!(body.len() <= list_rows);
    let mut lines = Vec::with_capacity(1 + list_rows);
    let (query_line, col) = sidebar::query(search.term(), width);
    lines.push(query_line);
    lines.extend(body);
    lines.resize(1 + list_rows, Line::default());
    assert_eq!(lines.len(), 1 + list_rows);
    (lines, spots.map(Choice::Skill).down(1), Some(col))
}

#[cfg(test)]
mod tests {
    use std::time::{Duration, SystemTime, UNIX_EPOCH};

    use lune_domain::flows::StepAt;
    use lune_domain::projects::Dir;
    use luned::{Direction, Growth};
    use ratatui::layout::Position;

    use super::*;
    use crate::close::Doing;
    use crate::diff_panel::DiffPanelRows;
    use crate::printed::Kept;
    use crate::pull::{At, Found, Link, Readied, Ready, Work};
    use crate::review::{ReviewDiffCursor, ReviewDiffFocus};
    use crate::sidebar::Listed;
    use crate::skills::Skill;
    use crate::spots::Hit;

    const CLAUDE: Harness = Harness::ClaudeCode;
    const PICKED: Picked = Picked::ByYou(CLAUDE);

    fn listed() -> Listed {
        Listed::new_project("lune", 1)
    }

    fn said(text: &str) -> Said {
        Said::new(text.to_owned()).unwrap()
    }

    fn folder() -> Folder {
        Folder {
            dir: main_dir(),
            branch: Said::new("feat/menu".to_owned()),
            repository: Some("/w/lune".to_owned()),
            pull_request: None,
            issue: None,
        }
    }

    fn row_in(folder: Folder) -> ViewRow {
        ViewRow {
            key: at(4),
            ran: Ran::Unhooked,
            shelved: Some(ShelvedTerminal {
                id: terminal(),
                folder: Box::new(folder),
                has_agent: false,
            }),
        }
    }

    fn unshelved_row() -> ViewRow {
        ViewRow {
            key: at(4),
            ran: Ran::Unhooked,
            shelved: None,
        }
    }

    fn row() -> ViewRow {
        row_in(folder())
    }

    fn row_ran(ran: Ran) -> ViewRow {
        let mut row = row();
        row.ran = ran;
        row
    }

    fn view_context_at(
        on: Machine,
        place: WorktreePlace,
        row: ViewRow,
        arranged: Option<Grouped>,
    ) -> Context {
        let folder = row.cwd();
        let worktree = WorktreeRow {
            place,
            name: "main".to_owned(),
            folder: folder.map_or_else(main_dir, |f| f.dir.clone()),
            branch: folder.and_then(|f| f.branch.clone()),
            repository: folder.and_then(|f| f.repository.clone()),
            pull_request: folder.and_then(|f| f.pull_request.clone()),
            issue: folder.and_then(|f| f.issue.clone()),
            arranged,
            flow: None,
        };
        Context::of_view(on, directory("/w/lune"), worktree, row, Origin::Sidebar)
    }

    fn view_context_arranged(on: Machine, row: ViewRow, arranged: Option<Grouped>) -> Context {
        let place = ViewPlace::new_in("lune", 1, 1, 4).worktree().clone();
        view_context_at(on, place, row, arranged)
    }

    fn view_context_of(on: Machine, row: ViewRow) -> Context {
        view_context_arranged(on, row, Some(Grouped::Tabs))
    }

    fn view_row() -> Context {
        view_context_of(Machine::Local, row())
    }

    fn project() -> ProjectRow {
        ProjectRow::of(Listed::new_project("lune", 3))
    }

    fn terminal() -> ViewId {
        ViewId::of(9).unwrap()
    }

    fn own_row() -> ViewRow {
        row()
    }

    fn own_view_on(on: Machine) -> Context {
        let place = ViewPlace::new_in("lune", 3, 1, 4).worktree().clone();
        view_context_at(on, place, own_row(), Some(Grouped::Tabs))
    }

    fn own_view() -> Context {
        own_view_on(Machine::Local)
    }

    fn project_on(on: Machine) -> Context {
        let dir = directory("/w/lune");
        Context::of_project(
            on,
            ProjectTarget {
                project: project(),
                dir,
            },
            Origin::Sidebar,
        )
    }

    fn session_row() -> Context {
        project_on(Machine::Local)
    }

    fn worktree() -> WorktreeId {
        WorktreeId::of(5).unwrap()
    }

    fn worktree_row_data() -> WorktreeRow {
        let place = WorktreePlace {
            project: project(),
            worktree: worktree(),
        };
        WorktreeRow {
            place,
            name: "main".to_owned(),
            folder: main_dir(),
            branch: Said::new("feat/menu".to_owned()),
            repository: Some("/w/lune".to_owned()),
            pull_request: None,
            issue: None,
            arranged: Some(Grouped::Tabs),
            flow: None,
        }
    }

    fn worktree_on(on: Machine) -> Context {
        Context::of_worktree(
            on,
            directory("/w/lune"),
            worktree_row_data(),
            Origin::Sidebar,
        )
    }

    fn char(key: char) -> KeyEvent {
        KeyEvent::from(KeyCode::Char(key))
    }

    fn id() -> MenuId {
        MenuId::of(1)
    }

    fn beside_row(command: Vec<String>) -> Done {
        Done::Open {
            on: Machine::Local,
            placing: Placing::Tab,
            session: listed(),
            view: ViewKey::terminal(4),
            opens: agent(command),
        }
    }

    fn open_menu(context: Context, key: Option<char>, agent: Picked) -> InteractiveDid {
        let menu = InteractiveMenu::new(id(), context, agent);
        match key {
            Some(key) => menu.key(&char(key), luned::keys::SingleKeyShortcuts::Enabled),
            None => InteractiveDid::Interactive(menu, InteractiveWants::Nothing),
        }
    }

    fn opened(context: Context, key: Option<char>) -> InteractiveDid {
        open_menu(context, key, PICKED)
    }

    fn stays(did: InteractiveDid) -> (InteractiveMenu, InteractiveWants) {
        match did {
            InteractiveDid::Interactive(menu, wants) => (menu, wants),
            InteractiveDid::CheckCloned { project, .. } => {
                panic!("the menu checks cloned project {project:?}")
            }
            InteractiveDid::Waiting(_, wants) => {
                panic!("the menu is waiting, wanting {wants:?}")
            }
            InteractiveDid::Plan(_) => panic!("the menu wants a close plan"),
            InteractiveDid::Pulls(pulling) => panic!("the menu pulls {}", pulling.of()),
            InteractiveDid::Unread(on, project, view) => {
                panic!("the menu toggled unread on ({on:?}, {project}, {view})")
            }
            InteractiveDid::Section(showing) => {
                panic!("the menu switched to section {showing:?}")
            }
            InteractiveDid::ToggleHiddenReviews => {
                panic!("the menu toggled hidden reviews")
            }
            InteractiveDid::ToggleInboxActivity => {
                panic!("the menu toggled inbox activity")
            }
            InteractiveDid::CycleInboxActivityFilter => {
                panic!("the menu cycled inbox activity filter")
            }
            InteractiveDid::ClearOvernightOrders => {
                panic!("the menu cleared overnight orders")
            }
            InteractiveDid::Reorder(kind) => {
                panic!("the menu entered reorder mode for {kind:?}")
            }
            InteractiveDid::Closed(done) => panic!("the menu closed, leaving {done:?}"),
        }
    }

    fn check_cloned(did: InteractiveDid) -> (InteractiveMenu, ProjectId) {
        match did {
            InteractiveDid::CheckCloned { menu, project } => (menu, project),
            other => panic!("expected CheckCloned, got {}", did_name(&other)),
        }
    }

    fn planning(did: InteractiveDid) -> PlanningMenu {
        match did {
            InteractiveDid::Plan(menu) => menu,
            other => panic!("expected Plan, got {}", did_name(&other)),
        }
    }

    fn waits(did: InteractiveDid) -> (WaitingMenu, WaitingWants) {
        match did {
            InteractiveDid::Waiting(menu, wants) => (menu, wants),
            other => panic!("expected Waiting, got {}", did_name(&other)),
        }
    }

    fn pulls(did: InteractiveDid) -> (MakingMenu, PullWants) {
        match did {
            InteractiveDid::Pulls(pulling) => pulling.into_parts(),
            other => panic!("expected Pulls, got {}", did_name(&other)),
        }
    }

    fn closed(did: InteractiveDid) -> Done {
        match did {
            InteractiveDid::Closed(done) => done,
            other => panic!("expected Closed, got {}", did_name(&other)),
        }
    }

    fn did_name(did: &InteractiveDid) -> &'static str {
        match did {
            InteractiveDid::Interactive(..) => "Interactive",
            InteractiveDid::CheckCloned { .. } => "CheckCloned",
            InteractiveDid::Waiting(..) => "Waiting",
            InteractiveDid::Plan(_) => "Plan",
            InteractiveDid::Pulls(_) => "Pulls",
            InteractiveDid::Unread(..) => "Unread",
            InteractiveDid::Section(_) => "Section",
            InteractiveDid::ToggleHiddenReviews => "ToggleHiddenReviews",
            InteractiveDid::ToggleInboxActivity => "ToggleInboxActivity",
            InteractiveDid::CycleInboxActivityFilter => "CycleInboxActivityFilter",
            InteractiveDid::ClearOvernightOrders => "ClearOvernightOrders",
            InteractiveDid::Reorder(_) => "Reorder",
            InteractiveDid::Closed(_) => "Closed",
        }
    }

    fn planned_asks(did: PlannedDid) -> InteractiveMenu {
        match did {
            PlannedDid::Ask(menu) => *menu,
            PlannedDid::Closed(done) => panic!("expected Ask, got Closed({done:?})"),
        }
    }

    fn planned_closed(did: PlannedDid) -> Done {
        match did {
            PlannedDid::Closed(done) => done,
            PlannedDid::Ask(_) => panic!("expected Closed, got Ask"),
        }
    }

    fn swept_menu(did: SweptDid) -> InteractiveMenu {
        match did {
            SweptDid::Swept(menu) => *menu,
            SweptDid::Closed(done) => panic!("expected Swept, got Closed({done:?})"),
        }
    }

    fn swept_closed(did: SweptDid) -> Done {
        match did {
            SweptDid::Closed(done) => done,
            SweptDid::Swept(_) => panic!("expected Closed, got Swept"),
        }
    }

    fn pulled_opens(did: PulledDid) -> (MakingMenu, MakingWants) {
        match did {
            PulledDid::Opening(menu, wants) => (*menu, wants),
            PulledDid::Ask(_) => panic!("expected Opening, got Ask"),
            PulledDid::Closed(done) => panic!("expected Opening, got Closed({done:?})"),
        }
    }

    fn pulled_asks(did: PulledDid) -> InteractiveMenu {
        match did {
            PulledDid::Ask(menu) => *menu,
            PulledDid::Opening(_, wants) => panic!("expected Ask, got Opening({wants:?})"),
            PulledDid::Closed(done) => panic!("expected Ask, got Closed({done:?})"),
        }
    }

    fn pulled_closed(did: PulledDid) -> Done {
        match did {
            PulledDid::Closed(done) => done,
            PulledDid::Ask(_) => panic!("expected Closed, got Ask"),
            PulledDid::Opening(_, wants) => panic!("expected Closed, got Opening({wants:?})"),
        }
    }

    fn text(lines: &[Line]) -> Vec<String> {
        lines.iter().map(ToString::to_string).collect()
    }

    #[test]
    fn the_list_of_every_key_names_the_moves_of_the_top() {
        let mut chords = Vec::new();
        let named: Vec<char> = MOVES
            .iter()
            .chain(SECTION_KEYS.iter())
            .flat_map(|(label, _)| match *label {
                Label::Key(KeyCode::Char(c), _) => vec![c],
                Label::Two(first, second) => vec![first.get(), second.get()],
                Label::Chord(lead, follow) => {
                    chords.push((lead, follow));
                    vec![lead.get()]
                }
                Label::Key(..) | Label::Pair(..) => Vec::new(),
            })
            .collect();
        for c in &named {
            assert!(Top::moves(*c).is_some(), "{c:?}");
        }
        for c in (' '..='~').filter(|c| Top::moves(*c).is_some()) {
            assert!(named.contains(&c), "{c:?}");
        }
        let defined: Vec<(GraphicChar, GraphicChar)> = SidebarChord::ALL
            .into_iter()
            .map(|chord| (chord.lead(), chord.follow()))
            .collect();
        assert_eq!(chords.len(), defined.len());
        for pair in &defined {
            assert!(chords.contains(pair), "{pair:?} in {chords:?}");
        }
    }

    #[test]
    fn graphic_char_and_bare_key_reject_invalid_inputs() {
        assert_eq!(GraphicChar::new('z').map(GraphicChar::get), Some('z'));
        assert_eq!(GraphicChar::new(' '), None);
        assert_eq!(GraphicChar::new('\n'), None);
        assert_eq!(GraphicChar::new('\0'), None);
        assert_eq!(GraphicChar::new('é'), None);

        let plain = KeyEvent::new(KeyCode::Char('a'), KeyModifiers::NONE);
        let shifted = KeyEvent::new(KeyCode::Char('A'), KeyModifiers::SHIFT);
        let ctrl = KeyEvent::new(KeyCode::Char('a'), KeyModifiers::CONTROL);
        assert_eq!(
            BareKey::parse(&plain).map(BareKey::code),
            Some(KeyCode::Char('a'))
        );
        assert_eq!(
            BareKey::parse(&shifted).map(BareKey::code),
            Some(KeyCode::Char('A'))
        );
        assert_eq!(BareKey::parse(&ctrl), None);
    }

    #[test]
    fn a_key_opens_its_group_and_a_key_in_it_opens_a_terminal_beside_the_row() {
        let (menu, wants) = stays(opened(own_view(), Some('t')));
        assert_eq!(wants, InteractiveWants::Nothing);
        assert_eq!(
            text(
                &menu
                    .lines(
                        31,
                        12,
                        SpinnerFrame::REST,
                        luned::keys::SingleKeyShortcuts::Enabled
                    )
                    .0
            ),
            [
                "─ Terminal ──────── lune/main ─",
                " s  Split",
                " v  Split right",
                " x  Split down",
                " t  Tab",
                " d  Close",
                " r  Rename…",
                " u  Revive",
                " h  Welcome",
                " m  Unread",
                " <BS> - Back, <ESC> - Close",
            ]
        );
        for (key, placing) in [
            ('s', Placing::Split),
            ('v', Placing::SplitTowards(Towards::Right)),
            ('x', Placing::SplitTowards(Towards::Down)),
            ('t', Placing::Tab),
        ] {
            let (menu, _) = stays(opened(own_view(), Some('t')));
            let done = closed(menu.key(&char(key), luned::keys::SingleKeyShortcuts::Enabled));
            let opens = Opens::Shell;
            let (session, view) = (project().listed().clone(), ViewKey::terminal(4));
            assert_eq!(
                done,
                Done::Open {
                    on: Machine::Local,
                    placing,
                    session,
                    view,
                    opens
                }
            );
        }
        let (menu, _) = stays(opened(own_view(), Some('t')));
        assert_eq!(
            closed(menu.key(
                &KeyEvent::from(KeyCode::Esc),
                luned::keys::SingleKeyShortcuts::Enabled
            )),
            Done::Nothing
        );
    }

    #[test]
    fn w_n_asks_for_a_branch_and_makes_its_worktree_in_the_row_s_project_on_its_machine() {
        let enter = KeyEvent::from(KeyCode::Enter);
        let asked = |context: Context| {
            let (menu, cloned) = check_cloned(
                stays(opened(context, Some('w')))
                    .0
                    .key(&char('n'), luned::keys::SingleKeyShortcuts::Enabled),
            );
            assert_eq!(cloned, project().id());
            menu
        };
        let made = |context: Context, typed: &str| {
            let menu = typed.chars().fold(asked(context), |menu, c| {
                stays(menu.key(&char(c), luned::keys::SingleKeyShortcuts::Enabled)).0
            });
            closed(menu.key(&enter, luned::keys::SingleKeyShortcuts::Enabled))
        };
        let (id, here) = (project().id(), || Machine::Local);
        let branch = || Branch::parse("feat/x").unwrap();
        assert_eq!(
            made(own_view(), "feat/x"),
            Done::Worktree(here(), id, branch())
        );
        assert_eq!(
            made(worktree_on(here()), " feat/x "),
            Done::Worktree(here(), id, branch())
        );
        assert_eq!(
            made(session_row(), "feat/x"),
            Done::Worktree(here(), id, branch())
        );
        let vps = || Machine::Remote("me@vps".parse().unwrap());
        let far = own_view_on(vps());
        assert_eq!(made(far, "feat/x"), Done::Worktree(vps(), id, branch()));
        assert_eq!(
            made(worktree_on(vps()), "feat/x"),
            Done::Worktree(vps(), id, branch())
        );
        assert_eq!(
            made(project_on(vps()), "feat/x"),
            Done::Worktree(vps(), id, branch())
        );
        let menu = asked(own_view());
        assert_eq!(
            text(
                &menu
                    .lines(
                        31,
                        9,
                        SpinnerFrame::REST,
                        luned::keys::SingleKeyShortcuts::Enabled
                    )
                    .0
            )[..3],
            [
                "─ New worktree ────────────────",
                " ",
                " its branch: one git has is",
            ]
        );
        let refused = |typed: &str| {
            let menu = typed.chars().fold(asked(own_view()), |menu, c| {
                stays(menu.key(&char(c), luned::keys::SingleKeyShortcuts::Enabled)).0
            });
            let (menu, _) = stays(menu.key(&enter, luned::keys::SingleKeyShortcuts::Enabled));
            let InteractiveStage::Typing { prompt, .. } = &menu.stage else {
                panic!("{typed:?} keeps the box open, saying why");
            };
            let Says::Wrong(wrong) = prompt.says() else {
                panic!("{typed:?} keeps the box open, saying why");
            };
            (wrong.to_owned(), menu)
        };
        assert_eq!(refused(" ").0, "it names no branch");
        let (wrong, menu) = refused("#12");
        assert_eq!(
            wrong,
            "#12 names an issue or a pull request: paste its link"
        );
        let back = stays(menu.key(
            &KeyEvent::from(KeyCode::Esc),
            luned::keys::SingleKeyShortcuts::Enabled,
        ))
        .0;
        assert!(
            matches!(back.stage, InteractiveStage::Choosing(_)),
            "Esc goes back to the keys"
        );
    }

    #[test]
    fn the_ship_menu_of_a_card_names_and_acts_on_its_worktree_and_back_leaves_the_rest_alone() {
        let worktree_at = |id: u64, folder: &str| {
            let mut row = worktree_row_data();
            row.place.worktree = WorktreeId::of(id).unwrap();
            row.folder = directory(folder);
            Context::of_worktree(Machine::Local, directory("/w/lune"), row, Origin::Sidebar)
        };
        let whole = worktree_at(71, "/w/lune/main").with_ship(worktree_at(72, "/w/lune/card"));
        let title = |menu: &InteractiveMenu| {
            text(
                &menu
                    .lines(
                        40,
                        20,
                        SpinnerFrame::REST,
                        luned::keys::SingleKeyShortcuts::Enabled,
                    )
                    .0,
            )[0]
            .clone()
        };
        let started = |done: Done| match done {
            Done::StartFlow { worktree, .. } => worktree.get(),
            done => panic!("a flow starts: {done:?}"),
        };

        let (menu, _) = stays(opened(whole.clone(), Some('s')));
        assert!(title(&menu).contains(" lune/card "), "{}", title(&menu));
        assert_eq!(
            started(closed(
                menu.key(&char('a'), luned::keys::SingleKeyShortcuts::Enabled)
            )),
            72
        );

        let (menu, _) = stays(opened(whole.clone(), Some('s')));
        let (menu, _) = stays(menu.key(&char('l'), luned::keys::SingleKeyShortcuts::Enabled));
        let (menu, _) = stays(menu.key(
            &KeyEvent::from(KeyCode::Esc),
            luned::keys::SingleKeyShortcuts::Enabled,
        ));
        assert!(title(&menu).contains(" lune/card "), "{}", title(&menu));
        let (menu, _) = stays(menu.key(
            &KeyEvent::from(KeyCode::Backspace),
            luned::keys::SingleKeyShortcuts::Enabled,
        ));
        assert!(title(&menu).contains(" lune/main "), "{}", title(&menu));
        assert_eq!(menu.context(), &whole);
    }

    #[test]
    fn the_first_group_has_all_eighteen_domains_and_backspace_goes_back_to_it() {
        let (menu, _) = stays(opened(own_view(), None));
        assert_eq!(
            text(
                &menu
                    .lines(
                        31,
                        20,
                        SpinnerFrame::REST,
                        luned::keys::SingleKeyShortcuts::Enabled
                    )
                    .0
            ),
            [
                "─ lune ──────────── lune/main ─",
                " t  Terminal ▸",
                " w  Worktree ▸",
                " p  Project ▸",
                " s  Ship ▸",
                " r  Review ▸",
                " a  Ask",
                " k  Talk ▸",
                " i  Issue ▸",
                " c  Agent ▸",
                " b  Brief ▸",
                " m  Machine ▸",
                " f  Forward",
                " u  Update",
                " g  Git ▸",
                " v  Voice ▸",
                " l  Layout ▸",
                " n  Log ▸",
                " q  Quit",
                " <ESC> - Close",
            ]
        );
        let (menu, _) = stays(menu.key(&char('t'), luned::keys::SingleKeyShortcuts::Enabled));
        let (menu, _) = stays(menu.key(
            &KeyEvent::from(KeyCode::Backspace),
            luned::keys::SingleKeyShortcuts::Enabled,
        ));
        assert_eq!(
            text(
                &menu
                    .lines(
                        31,
                        9,
                        SpinnerFrame::REST,
                        luned::keys::SingleKeyShortcuts::Enabled
                    )
                    .0
            )[0],
            "─ lune ──────────── lune/main ─"
        );
        assert_eq!(
            closed(menu.key(
                &KeyEvent::from(KeyCode::Backspace),
                luned::keys::SingleKeyShortcuts::Enabled
            )),
            Done::Nothing
        );
        let (menu, _) = stays(opened(view_row(), None));
        let (menu, wants) = stays(menu.key(&char('x'), luned::keys::SingleKeyShortcuts::Enabled));
        assert_eq!(wants, InteractiveWants::Nothing);
        assert_eq!(
            text(
                &menu
                    .lines(
                        31,
                        9,
                        SpinnerFrame::REST,
                        luned::keys::SingleKeyShortcuts::Enabled
                    )
                    .0
            )[0],
            "─ lune ──────────── lune/main ─"
        );
    }

    #[test]
    fn an_own_session_s_view_opens_its_agents_beside_it() {
        let done = closed(
            stays(opened(own_view(), Some('r')))
                .0
                .key(&char('t'), luned::keys::SingleKeyShortcuts::Enabled),
        );
        let opens = agent(
            ["claude", "/thermo-nuclear-review"]
                .map(str::to_owned)
                .to_vec(),
        );
        let (session, view) = (project().listed().clone(), ViewKey::terminal(4));
        assert_eq!(
            done,
            Done::Open {
                on: Machine::Local,
                placing: Placing::Tab,
                session,
                view,
                opens
            }
        );
    }

    #[test]
    fn sidebar_hint_and_top_keys_stay_compact_and_focused_on_navigation() {
        let sidebar_hint = |width, showing| {
            sidebar_hint(
                width,
                SidebarHint::of(showing, crate::inbox::InboxMode::Inbox),
                SingleKeyShortcuts::Enabled,
            )
        };
        let (hint, spots) = sidebar_hint(40, Showing::Orchestrators);
        let hint = hint.to_string();
        let tab = hint.find("Tab next").unwrap();
        let column = hint[..tab].width().try_into().unwrap();
        assert_eq!(
            spots.at(ratatui::layout::Position::new(column, 0)),
            Some(&KeyEvent::from(KeyCode::Tab))
        );
        assert_eq!(
            sidebar_hint(35, Showing::Work).0.to_string(),
            " Space commands · / search · ? keys"
        );
        assert_eq!(
            sidebar_hint(31, Showing::Work).0.to_string(),
            " Space cmd · / find · ? keys"
        );
        assert_eq!(
            sidebar_hint(16, Showing::Work).0.to_string(),
            " Space · / · ?"
        );
        let (_, narrow_spots) = sidebar_hint(4, Showing::Work);
        assert!(
            narrow_spots
                .at(ratatui::layout::Position::new(4, 0))
                .is_none()
        );
        assert_eq!(Top::of(' '), Some(Top::Menu));
        assert_eq!(Top::of('z'), Some(Top::Chord(SidebarChord::Fold)));
        assert_eq!(Top::of('g'), Some(Top::Chord(SidebarChord::Go)));
        assert_eq!(Top::of('m'), None);
        assert_eq!(Top::of('/'), Some(Top::Command(Command::Search)));
        assert_eq!(Top::of('u'), Some(Top::Command(Command::Unread)));
        assert_eq!(Top::of('n'), Some(Top::Command(Command::NeedsYou)));
        assert_eq!(Top::of('v'), Some(Top::Command(Command::Reorder)));
        assert_eq!(Top::of('?'), Some(Top::AllKeys));
        assert_eq!(Top::of('q'), Some(Top::Command(Command::Quit)));
        assert_eq!(Top::of('o'), Some(Top::Command(Command::OpenFindings)));
        assert_eq!(Top::of('y'), Some(Top::Chord(SidebarChord::Yank)));
        assert_eq!(Top::of('V'), None);
        assert_eq!(Top::of('i'), Some(Top::Insert));
        assert_eq!(Top::of('a'), Some(Top::Insert));
        assert_eq!(Top::of('c'), None);
        assert_eq!(Top::of('r'), None);
        assert_eq!(Top::of('d'), Some(Top::Chord(SidebarChord::Close)));
        assert_eq!(Top::of('b'), None);
    }

    #[test]
    fn sidebar_hint_adapts_to_inbox_mode_shortcuts_and_narrow_widths() {
        let spot_for = |hint: &str, spots: &Spots<KeyEvent>, needle: &str| {
            let offset = hint
                .find(needle)
                .unwrap_or_else(|| panic!("missing {needle:?} in {hint:?}"));
            let column = u16::try_from(hint[..offset].width()).unwrap();
            spots.at(ratatui::layout::Position::new(column, 0)).copied()
        };

        for (mode, activity_label, filter_label, inbox_label) in [
            (
                SingleKeyShortcuts::Enabled,
                "t activity",
                "c filter",
                "t inbox",
            ),
            (
                SingleKeyShortcuts::Alt,
                "Alt t activity",
                "Alt c filter",
                "Alt t inbox",
            ),
            (SingleKeyShortcuts::Disabled, "Activity", "Filter", "Inbox"),
        ] {
            let (inbox_line, inbox_spots) = sidebar_hint(60, SidebarHint::Inbox, mode);
            let inbox_text = inbox_line.to_string();
            assert_eq!(
                spot_for(&inbox_text, &inbox_spots, activity_label),
                Some(KeyEvent::from(KeyCode::Char(crate::inbox::TOGGLE_ACTIVITY)))
            );

            let (activity_line, activity_spots) =
                sidebar_hint(60, SidebarHint::InboxActivity, mode);
            let activity_text = activity_line.to_string();
            assert_eq!(
                spot_for(&activity_text, &activity_spots, filter_label),
                Some(KeyEvent::from(KeyCode::Char(crate::inbox::CYCLE_FILTER)))
            );
            assert_eq!(
                spot_for(&activity_text, &activity_spots, inbox_label),
                Some(KeyEvent::from(KeyCode::Char(crate::inbox::TOGGLE_ACTIVITY)))
            );
        }

        assert_eq!(
            sidebar_hint(20, SidebarHint::Inbox, SingleKeyShortcuts::Enabled)
                .0
                .to_string(),
            " Space · t act · ?"
        );
        assert_eq!(
            sidebar_hint(26, SidebarHint::Inbox, SingleKeyShortcuts::Alt)
                .0
                .to_string(),
            " Space · Alt t act · Alt ?"
        );
        assert_eq!(
            sidebar_hint(32, SidebarHint::InboxActivity, SingleKeyShortcuts::Enabled)
                .0
                .to_string(),
            " Space · c filter · t inbox · ?"
        );
        assert_eq!(
            sidebar_hint(18, SidebarHint::InboxActivity, SingleKeyShortcuts::Enabled)
                .0
                .to_string(),
            " Space · c · t · ?"
        );
        assert_eq!(
            sidebar_hint(12, SidebarHint::InboxActivity, SingleKeyShortcuts::Enabled)
                .0
                .to_string(),
            " Space c t ?"
        );

        for mode in [
            SingleKeyShortcuts::Enabled,
            SingleKeyShortcuts::Alt,
            SingleKeyShortcuts::Disabled,
        ] {
            for target in [SidebarHint::Inbox, SidebarHint::InboxActivity] {
                for width in [4, 8, 12, 16, 20, 24, 30, 35, 40, 60] {
                    let (line, spots) = sidebar_hint(width, target, mode);
                    let text = line.to_string();
                    if width >= 25 {
                        assert!(
                            text.width() <= width,
                            "mode={mode:?} target={target:?} width={width} overflowed: {text:?}"
                        );
                    }
                    assert!(
                        spots
                            .at(ratatui::layout::Position::new(
                                u16::try_from(width).unwrap(),
                                0
                            ))
                            .is_none(),
                        "spot out of bounds for width={width}"
                    );
                }
            }
        }
    }

    #[test]
    fn a_view_s_row_offers_only_the_arrangement_its_worktree_is_not_shown_as() {
        let on = |arranged| view_context_arranged(Machine::Local, row(), arranged);
        let arrange = |arranged| Done::Arrange {
            on: Machine::Local,
            worktree: WorktreeId::of(1).unwrap(),
            view: Some(ViewKey::terminal(4)),
            arranged,
        };
        let (tabs, panes) = (Some(Grouped::Tabs), Some(Grouped::Panes));
        assert_eq!(
            closed(
                stays(opened(on(tabs), Some('l')))
                    .0
                    .key(&char('p'), luned::keys::SingleKeyShortcuts::Enabled)
            ),
            arrange(Arranged::Panes)
        );
        assert_eq!(
            closed(
                stays(opened(on(panes), Some('l')))
                    .0
                    .key(&char('t'), luned::keys::SingleKeyShortcuts::Enabled)
            ),
            arrange(Arranged::Tabs)
        );
        assert!(!on(tabs).fits(Action::ShowTabs));
        assert!(!on(panes).fits(Action::ShowPanes));
        assert!(!on(None).fits(Action::ShowTabs));
        assert!(!on(None).fits(Action::ShowPanes));
        let mixed = Some(Grouped::Mixed);
        assert!(
            on(mixed).fits(Action::ShowTabs) && on(mixed).fits(Action::ShowPanes),
            "tabs that hold splits regroup either way"
        );
        let lone = Some(Grouped::Lone);
        assert!(
            !on(lone).fits(Action::ShowTabs) && !on(lone).fits(Action::ShowPanes),
            "a lone view is shown as tabs and as panes at once"
        );
    }

    #[test]
    fn each_domain_action_is_offered_on_some_context() {
        let vps = Machine::Remote("me@vps".parse().unwrap());
        let mut flowing = worktree_row_data();
        let label = |text: &str| lune_domain::flows::FlowLabel::parse("label", text).unwrap();
        flowing.flow = Some(Box::new(FlowRow {
            harness_reason: None,
            stage_kind: None,
            place: None,
            label: None,
            title: None,
            harness: Some(lune_domain::agent::Harness::ClaudeCode),
            harness_next: None,
            flow_name: label("default"),
            mode: FlowMode::Interactive,
            step: StepAt::of(1, 4).unwrap(),
            stage_label: label("tigerstyle"),
            stage_skills: Some(lune_domain::flows::ReviewSkills::single(
                lune_domain::flows::SkillName::parse("tigerstyle").unwrap(),
            )),
            badge: "paused".to_owned(),
            status: lune_domain::flows::FlowStatus::Paused {
                reason: lune_domain::flows::PauseReason::UserPaused,
                taken_over: false,
                notice_dismissed: false,
            },
            detail: None,
            awaiting_idle: None,
            limit_resets_at: None,
            active_view: None,
            resume_session: None,
            controls: vec![
                FlowControl::Advance,
                FlowControl::AutoRest,
                FlowControl::Pause,
                FlowControl::Resume,
                FlowControl::RetryStep,
                FlowControl::SkipStep,
                FlowControl::TakeOver,
                FlowControl::DismissNotice,
                FlowControl::Abort,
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
        let flowing_ctx = Context::of_worktree(
            Machine::Local,
            directory("/w/lune"),
            flowing,
            Origin::Sidebar,
        );
        let mut active_flowing = worktree_row_data();
        active_flowing.flow = Some(Box::new(FlowRow {
            harness_reason: None,
            stage_kind: None,
            place: None,
            label: None,
            title: None,
            harness: Some(lune_domain::agent::Harness::ClaudeCode),
            harness_next: None,
            flow_name: label("default"),
            mode: FlowMode::Unattended,
            step: StepAt::of(1, 4).unwrap(),
            stage_label: label("implement"),
            stage_skills: None,
            badge: "1/4 implement".to_owned(),
            status: lune_domain::flows::FlowStatus::Running,
            detail: None,
            awaiting_idle: None,
            limit_resets_at: None,
            active_view: None,
            resume_session: None,
            controls: vec![FlowControl::Pause, FlowControl::Abort],
            step_limits: None,
            landing: false,
            overnight: false,
            since: None,
            pending_land_hold: Some("waiting for manual release".to_owned()),
            land_hold_editable: true,
            up_next: None,
            start_after: None,
            land_after: None,
        }));
        let mut waiting = active_flowing.clone();
        let mut dependent = active_flowing.flow.as_deref().unwrap().clone();
        dependent.status = lune_domain::flows::FlowStatus::Queued;
        dependent.up_next = NonZeroU32::new(2);
        dependent.start_after = Some(lune_domain::flows::DependencySummary {
            target: "#7".to_owned(),
            worktree: None,
            pull: None,
        });
        waiting.flow = Some(Box::new(dependent));
        let waiting_ctx = Context::of_worktree(
            Machine::Local,
            directory("/w/lune"),
            waiting,
            Origin::Sidebar,
        );
        let active_flowing_ctx = Context::of_worktree(
            Machine::Local,
            directory("/w/lune"),
            active_flowing,
            Origin::Sidebar,
        );
        let mut agent_row = row();
        agent_row.shelved.as_mut().unwrap().has_agent = true;
        let agent_view = Context::of_view(
            Machine::Local,
            directory("/w/lune"),
            worktree_row_data(),
            agent_row,
            Origin::Sidebar,
        );
        let sleeping_view = Context::of_sleeping(
            Machine::Local,
            directory("/w/lune"),
            worktree_row_data(),
            terminal(),
            Rest::Asleep,
            Origin::Sidebar,
        );
        let mut with_open_pr = worktree_row_data();
        with_open_pr.pull_request = Some(PullRequest {
            page: PullPage::parse("https://github.com/owner/repo/pull/42").unwrap(),
            state: State::Open {
                draft: false,
                checks: None,
                mergeability: None,
            },
            stale: false,
        });
        let open_pr_ctx = Context::of_worktree(
            Machine::Local,
            directory("/w/lune"),
            with_open_pr,
            Origin::Sidebar,
        )
        .with_watched_pr(Some(WatchedPrContext {
            page: GitHubPullPage::parse("https://github.com/owner/repo/pull/42").unwrap(),
            hidden: false,
        }))
        .with_hidden_reviews_toggle(HiddenReviewsToggle::Hidden);
        let contexts = vec![
            own_view(),
            own_view().with_pane_layout(PaneLayout::Split),
            own_view().with_foreign_size(Some(ForeignSize::CanTake { can_type: true })),
            own_view().with_dictation_target(true),
            view_row(),
            agent_view,
            sleeping_view,
            worktree_on(Machine::Local),
            worktree_on(Machine::Local).with_reorder(Some(ReorderKind::Work)),
            worktree_on(Machine::Local)
                .with_pane(ActivePane::Findings(ReviewFindingsContext::OnFinding)),
            worktree_on(Machine::Local).with_pane(full_diff_panel()),
            worktree_on(Machine::Local).with_pane(full_review_diff()),
            worktree_on(Machine::Local).with_pane(ActivePane::DashboardNeed),
            worktree_on(Machine::Local).with_pane(ActivePane::DashboardAutomation),
            worktree_on(Machine::Local).with_pane(ActivePane::File(FilePaneContext::Text {
                has_matches: true,
            })),
            Context::of_machine(Machine::Local, Origin::Sidebar)
                .with_pane(ActivePane::WaitingOrders),
            Context::of_machine(Machine::Local, Origin::Sidebar).with_pane(ActivePane::Inbox(
                InboxPaneContext::Inbox {
                    need: Some(NonZeroU32::new(7).unwrap()),
                },
            )),
            Context::of_machine(Machine::Local, Origin::Sidebar)
                .with_pane(ActivePane::Inbox(InboxPaneContext::Activity)),
            own_view().with_pane(ActivePane::Scrollback(ScrollbackContext {
                selecting: true,
                has_search: true,
            })),
            flowing_ctx,
            active_flowing_ctx,
            waiting_ctx,
            open_pr_ctx,
            project_on(Machine::Local),
            Context::of_project(
                Machine::Local,
                ProjectTarget {
                    project: ProjectRow::new_scratch("quick-note", 99),
                    dir: Dir::parse("/home/u/lune/.scratch/2026-12-26-quick-note").unwrap(),
                },
                Origin::Sidebar,
            ),
            Context::of_machine(vps, Origin::Sidebar),
            Context::of_machine(Machine::Local, Origin::Views).with_aloud_active(true),
            view_context_arranged(Machine::Local, row(), Some(Grouped::Panes)),
        ];
        for action in Action::ALL
            .into_iter()
            .filter(|action| action.domain().is_some())
        {
            assert!(
                contexts.iter().any(|ctx| ctx.offer(action).is_some()),
                "{action:?}"
            );
        }
    }

    #[test]
    fn a_key_of_the_agent_group_starts_an_agent_on_its_skill_in_the_harness_named() {
        let (menu, wants) = stays(opened(view_row(), Some('c')));
        assert_eq!(wants, InteractiveWants::Nothing);
        assert_eq!(
            text(
                &menu
                    .lines(
                        31,
                        12,
                        SpinnerFrame::REST,
                        luned::keys::SingleKeyShortcuts::Enabled,
                    )
                    .0,
            ),
            [
                "─ Agent ─────────── lune/main ─",
                " n  New",
                " s  Switch",
                " h  History",
                " /  Search skills…",
                " m  /make-illegal-states-unrep…",
                " t  /tigerstyle",
                " f  Fix last command",
                " e  Explain last command",
                " y  Copy suggested command",
                " \u{ec82} claude  <TAB> another agent",
                " <BS> - Back, <ESC> - Close",
            ]
        );
        let done = closed(menu.key(&char('t'), luned::keys::SingleKeyShortcuts::Enabled));
        let command = ["claude", "/tigerstyle"].map(str::to_owned);
        assert_eq!(done, beside_row(command.to_vec()));

        let (menu, _) = stays(opened(view_row(), Some('c')));
        let (menu, wants) = stays(menu.key(
            &KeyEvent::from(KeyCode::Tab),
            luned::keys::SingleKeyShortcuts::Enabled,
        ));
        assert_eq!(wants, InteractiveWants::Keep(Harness::Pi));
        let lines = text(
            &menu
                .lines(
                    31,
                    13,
                    SpinnerFrame::REST,
                    luned::keys::SingleKeyShortcuts::Enabled,
                )
                .0,
        );
        assert_eq!(
            [lines[0].as_str(), lines[10].as_str()],
            [
                "─ Agent ─────────── lune/main ─",
                " \u{f03ff} pi  <TAB> another agent",
            ]
        );
        let done = closed(menu.key(&char('t'), luned::keys::SingleKeyShortcuts::Enabled));
        let command = ["pi", "/skill:tigerstyle"].map(str::to_owned);
        assert_eq!(done, beside_row(command.to_vec()));
    }

    #[test]
    fn c_n_opens_the_picked_agent_with_no_words_where_t_o_opens_a_shell() {
        let bare = |program: &str| agent(vec![program.to_owned()]);
        let in_worktree = |opens: Opens| Done::OpenIn {
            on: Machine::Local,
            placing: Placing::Tab,
            worktree: worktree(),
            opens,
        };

        let enter = KeyEvent::from(KeyCode::Enter);
        let (menu, _) = stays(opened(view_row(), Some('c')));
        let (menu, _) = stays(menu.key(&char('n'), luned::keys::SingleKeyShortcuts::Enabled));
        assert_eq!(
            closed(menu.key(&enter, luned::keys::SingleKeyShortcuts::Enabled)),
            beside_row(vec!["claude".to_owned()])
        );
        let (menu, _) = stays(opened(worktree_on(Machine::Local), Some('c')));
        let (menu, _) = stays(menu.key(&char('n'), luned::keys::SingleKeyShortcuts::Enabled));
        assert_eq!(
            closed(menu.key(&enter, luned::keys::SingleKeyShortcuts::Enabled)),
            in_worktree(bare("claude"))
        );

        let (menu, _) = stays(opened(worktree_on(Machine::Local), Some('c')));
        let (menu, wants) = stays(menu.key(
            &KeyEvent::from(KeyCode::Tab),
            luned::keys::SingleKeyShortcuts::Enabled,
        ));
        assert_eq!(wants, InteractiveWants::Keep(Harness::Pi));
        let (menu, _) = stays(menu.key(&char('n'), luned::keys::SingleKeyShortcuts::Enabled));
        assert_eq!(
            closed(menu.key(&enter, luned::keys::SingleKeyShortcuts::Enabled)),
            in_worktree(bare("pi"))
        );

        let codex = Picked::ByYou(Harness::Codex);
        let palette = |context: &Context| {
            let (menu, _) = stays(Menu::acting(
                id(),
                context,
                Action::NewAgent,
                codex,
                Begun::Menu,
            ));
            closed(menu.key(&enter, luned::keys::SingleKeyShortcuts::Enabled))
        };
        assert_eq!(palette(&view_row()), beside_row(vec!["codex".to_owned()]));
        assert_eq!(
            palette(&worktree_on(Machine::Local)),
            in_worktree(bare("codex"))
        );
        assert!(!project_on(Machine::Local).fits(Action::NewAgent));
    }

    #[test]
    fn a_view_whose_folder_is_not_known_yet_still_opens_a_terminal_or_an_agent_beside_it() {
        let opened_by = |group: char, key: char| {
            let unsaid = view_context_of(Machine::Local, unshelved_row());
            let (menu, _) = stays(opened(unsaid, Some(group)));
            closed(menu.key(&char(key), luned::keys::SingleKeyShortcuts::Enabled))
        };
        let unsaid = view_context_of(Machine::Local, unshelved_row());
        let (menu, _) = stays(opened(unsaid, Some('c')));
        let (menu, _) = stays(menu.key(&char('n'), luned::keys::SingleKeyShortcuts::Enabled));
        assert_eq!(
            closed(menu.key(
                &KeyEvent::from(KeyCode::Enter),
                luned::keys::SingleKeyShortcuts::Enabled
            )),
            beside_row(vec!["claude".to_owned()])
        );
        for (key, placing) in [('s', Placing::Split), ('t', Placing::Tab)] {
            assert_eq!(
                opened_by('t', key),
                Done::Open {
                    on: Machine::Local,
                    placing,
                    session: listed(),
                    view: ViewKey::terminal(4),
                    opens: Opens::Shell,
                }
            );
        }
    }

    #[test]
    fn copy_suggested_command_is_offered_on_a_view_and_emits_done() {
        let (menu, _) = stays(opened(view_row(), Some('c')));
        assert_eq!(
            closed(menu.key(&char('y'), luned::keys::SingleKeyShortcuts::Enabled)),
            Done::CopySuggestedCommand(Machine::Local, ViewKey::terminal(4).key())
        );
        assert!(!worktree_on(Machine::Local).fits(Action::CopySuggestedCommand));
        assert!(!project_on(Machine::Local).fits(Action::CopySuggestedCommand));
    }

    #[test]
    fn read_agent_last_is_offered_only_on_agent_rows_and_emits_done() {
        let mut agent_row = view_row();
        assert!(!agent_row.fits(Action::ReadAgentLast));
        let Focus::View { view, .. } = &mut agent_row.focus else {
            panic!("view_row focuses a view");
        };
        view.shelved.as_mut().unwrap().has_agent = true;
        assert!(agent_row.fits(Action::ReadAgentLast));
        let (menu, _) = stays(opened(agent_row, Some('v')));
        assert_eq!(
            closed(menu.key(&char('a'), luned::keys::SingleKeyShortcuts::Enabled)),
            Done::ReadAgentLast(Machine::Local, ViewKey::terminal(4).key())
        );
        assert!(!worktree_on(Machine::Local).fits(Action::ReadAgentLast));
        assert!(!project_on(Machine::Local).fits(Action::ReadAgentLast));
    }

    #[test]
    fn the_agent_line_says_where_the_terminal_s_agent_picked_the_harness() {
        let pi = Picked::ByView(Harness::Pi);
        let (menu, _) = stays(open_menu(view_row(), Some('c'), pi));
        let line = |menu: &InteractiveMenu, width| {
            text(
                &menu
                    .lines(
                        width,
                        13,
                        SpinnerFrame::REST,
                        luned::keys::SingleKeyShortcuts::Enabled,
                    )
                    .0,
            )[10]
                .clone()
        };
        assert_eq!(
            line(&menu, 42),
            " \u{f03ff} pi, the terminal's  <TAB> another agent"
        );
        assert_eq!(
            line(&menu, 41),
            " \u{f03ff} pi, the terminal's  <TAB> another"
        );
        assert_eq!(line(&menu, 31), " \u{f03ff} pi, the terminal's  <TAB>");
        assert_eq!(line(&menu, 23), " \u{f03ff} pi  <TAB>");
        assert_eq!(line(&menu, 11), " \u{f03ff} pi");
        let (menu, wants) = stays(menu.key(
            &KeyEvent::from(KeyCode::Tab),
            luned::keys::SingleKeyShortcuts::Enabled,
        ));
        assert_eq!(wants, InteractiveWants::Keep(Harness::Antigravity));
        assert_eq!(line(&menu, 31), " \u{f1a0} agy  <TAB> another agent");
        let (menu, wants) = stays(menu.key(
            &KeyEvent::from(KeyCode::Tab),
            luned::keys::SingleKeyShortcuts::Enabled,
        ));
        assert_eq!(wants, InteractiveWants::Keep(Harness::Codex));
        assert_eq!(line(&menu, 31), " \u{ec81} codex  <TAB> another agent");
        let (menu, wants) = stays(menu.key(
            &KeyEvent::from(KeyCode::Tab),
            luned::keys::SingleKeyShortcuts::Enabled,
        ));
        assert_eq!(wants, InteractiveWants::Keep(CLAUDE));
        assert_eq!(line(&menu, 31), " \u{ec82} claude  <TAB> another agent");
    }

    #[test]
    fn tab_does_nothing_where_the_menu_starts_no_agent() {
        let (menu, _) = stays(opened(view_row(), None));
        let (menu, wants) = stays(menu.key(
            &KeyEvent::from(KeyCode::Tab),
            luned::keys::SingleKeyShortcuts::Enabled,
        ));
        assert_eq!(wants, InteractiveWants::Nothing);
        let (menu, wants) = stays(menu.key(&char('t'), luned::keys::SingleKeyShortcuts::Enabled));
        assert_eq!(wants, InteractiveWants::Nothing);
        let (_, wants) = stays(menu.key(
            &KeyEvent::from(KeyCode::Tab),
            luned::keys::SingleKeyShortcuts::Enabled,
        ));
        assert_eq!(wants, InteractiveWants::Nothing);
    }

    fn cargo_test() -> Ended {
        let at = SystemTime::UNIX_EPOCH + Duration::from_secs(130);
        Ended {
            command: said("cargo test"),
            ending: Some(Ending::Exited(101)),
            at,
        }
    }

    fn ended_row() -> Context {
        view_context_of(Machine::Local, row_ran(Ran::Ended(cargo_test())))
    }

    #[test]
    fn a_key_for_the_last_command_holds_to_the_run_it_was_pressed_on() {
        let went = |ran: Ran| {
            let (menu, _) = stays(opened(ended_row(), Some('c')));
            let (menu, _) = waits(menu.key(&char('f'), luned::keys::SingleKeyShortcuts::Enabled));
            menu.into_reading()
                .ok()
                .unwrap()
                .printed(Ok(Printed::Nothing), &ran)
        };
        let why =
            "menu: terminal 4's shell went on as lune read what `cargo test` printed; ask again";
        let again = Ended {
            at: cargo_test().at + Duration::from_secs(5),
            ..cargo_test()
        };
        for ran in [
            Ran::Going(Some(said("ls"))),
            Ran::Ended(again),
            Ran::Ready,
            Ran::Unhooked,
        ] {
            assert_eq!(went(ran), Done::Wrong(why.to_owned()));
        }

        let busy = view_context_of(
            Machine::Local,
            row_ran(Ran::Going(Some(said("cargo test")))),
        );
        let (mut menu, _) = stays(opened(busy, Some('c')));
        menu.reran(Ran::Ended(cargo_test()));
        let (_, wants) = waits(menu.key(&char('f'), luned::keys::SingleKeyShortcuts::Enabled));
        assert_eq!(
            wants,
            WaitingWants::Printed {
                session: listed(),
                terminal: at(4),
                ended: cargo_test()
            }
        );
    }

    #[test]
    fn a_key_for_the_last_command_starts_an_agent_on_what_it_printed() {
        let current = Ran::Ended(cargo_test());
        let (menu, _) = stays(opened(ended_row(), Some('c')));
        let (menu, wants) = waits(menu.key(&char('e'), luned::keys::SingleKeyShortcuts::Enabled));
        assert_eq!(
            wants,
            WaitingWants::Printed {
                session: listed(),
                terminal: at(4),
                ended: cargo_test()
            }
        );
        let reading = menu.into_reading().ok().unwrap();
        let file = "/run/lune/printed/1.txt".to_owned();
        let kept = Kept {
            file,
            lines: 3,
            left_out: 0,
        };
        let printed = Printed::After(kept);
        let done = reading.printed(Ok(printed), &current);
        let prompt = "Explain this. In my shell, `cargo test` ended with exit status 101. What it \
                      printed is in /run/lune/printed/1.txt.";
        let read = "Read(//run/lune/printed/1.txt)";
        let command = ["claude", "--allowedTools", read, "--", prompt];
        let command = command.map(str::to_owned).to_vec();
        assert_eq!(done, beside_row(command));

        let pi = Picked::ByView(Harness::Pi);
        let (menu, _) = stays(open_menu(ended_row(), Some('c'), pi));
        let (menu, _) = waits(menu.key(&char('e'), luned::keys::SingleKeyShortcuts::Enabled));
        let kept = Kept {
            file: "/run/lune/printed/1.txt".to_owned(),
            lines: 3,
            left_out: 0,
        };
        let done = menu
            .into_reading()
            .ok()
            .unwrap()
            .printed(Ok(Printed::After(kept)), &current);
        let command = vec!["pi".to_owned(), "--".to_owned(), prompt.to_owned()];
        assert_eq!(done, beside_row(command));

        for (harness, flag) in [(Harness::Antigravity, "-i"), (Harness::Codex, "--")] {
            let picked = Picked::ByView(harness);
            let (menu, _) = stays(open_menu(ended_row(), Some('c'), picked));
            let (menu, _) = waits(menu.key(&char('e'), luned::keys::SingleKeyShortcuts::Enabled));
            let kept = Kept {
                file: "/run/lune/printed/1.txt".to_owned(),
                lines: 3,
                left_out: 0,
            };
            let done = menu
                .into_reading()
                .ok()
                .unwrap()
                .printed(Ok(Printed::After(kept)), &current);
            let command = vec![
                harness.program().to_owned(),
                flag.to_owned(),
                prompt.to_owned(),
            ];
            assert_eq!(done, beside_row(command), "{harness:?}");
        }

        let (menu, _) = stays(opened(ended_row(), Some('c')));
        let (menu, _) = waits(menu.key(&char('f'), luned::keys::SingleKeyShortcuts::Enabled));
        let done = menu
            .into_reading()
            .ok()
            .unwrap()
            .printed(Ok(Printed::Nothing), &current);
        let prompt = "Fix this. In my shell, `cargo test` ended with exit status 101. It printed \
                      nothing.";
        let command = vec!["claude".to_owned(), "--".to_owned(), prompt.to_owned()];
        assert_eq!(done, beside_row(command));

        let (menu, _) = stays(opened(ended_row(), Some('c')));
        let (menu, _) = waits(menu.key(&char('f'), luned::keys::SingleKeyShortcuts::Enabled));
        let done = menu
            .into_reading()
            .ok()
            .unwrap()
            .printed(Err("lune-mux: no such terminal".to_owned()), &current);
        let why = "menu: what terminal 4 printed: lune-mux: no such terminal";
        assert_eq!(done, Done::Wrong(why.to_owned()));
    }

    fn pull_row(state: State) -> Context {
        let pull_request = Some(PullRequest {
            page: PullPage::parse(PULL).unwrap(),
            state,
            stale: false,
        });
        view_context_of(
            Machine::Local,
            row_in(Folder {
                pull_request,
                ..folder()
            }),
        )
    }

    fn open_state(draft: bool) -> State {
        State::Open {
            draft,
            checks: None,
            mergeability: None,
        }
    }

    const PULL: &str = "https://github.com/owner/lune/pull/328";

    fn failing(count: usize, pending: u32) -> Failing {
        let kept = Kept {
            file: "/run/lune/checks/1.log".to_owned(),
            lines: 40,
            left_out: 0,
        };
        let failed = |name: &str, log| checks::Failed {
            name: name.to_owned(),
            link: None,
            log,
        };
        let failed = [
            failed("ci / test", checks::Log::Kept(kept)),
            failed("ext", checks::Log::Unkept("no job".to_owned())),
        ];
        Failing {
            head: "abc".to_owned(),
            failed: failed[..count].to_vec(),
            pending,
            passed: 1,
        }
    }

    #[test]
    fn a_key_for_the_checks_starts_an_agent_on_those_that_failed() {
        let (menu, _) = stays(opened(pull_row(open_state(true)), Some('g')));
        let (menu, wants) = waits(menu.key(&char('c'), luned::keys::SingleKeyShortcuts::Enabled));
        assert_eq!(
            wants,
            WaitingWants::Checks {
                page: PullPage::parse(PULL).unwrap()
            }
        );
        let body = text(
            &menu
                .lines(40, 4, SpinnerFrame::REST, SingleKeyShortcuts::Enabled)
                .0,
        );
        assert!(
            body.iter()
                .any(|line| line.ends_with("Asking gh about the checks of !328…"))
        );
        let done = menu
            .into_fetching()
            .ok()
            .unwrap()
            .checked(Ok(failing(2, 0)));
        let prompt = checks::prompt(&PullPage::parse(PULL).unwrap(), &failing(2, 0));
        let read = "Read(//run/lune/checks/1.log)";
        let command = ["claude", "--allowedTools", read, "--", &prompt];
        let command = command.map(str::to_owned).to_vec();
        assert_eq!(done, beside_row(command));

        let fetched = |checks: Result<Failing, String>| {
            let (menu, _) = stays(opened(pull_row(open_state(false)), Some('g')));
            let (menu, _) = waits(menu.key(&char('c'), luned::keys::SingleKeyShortcuts::Enabled));
            menu.into_fetching().ok().unwrap().checked(checks)
        };
        let wrong = |why: &str| Done::Wrong(why.to_owned());
        assert_eq!(
            fetched(Err("gh: not logged in".to_owned())),
            wrong("menu: the checks of !328: gh: not logged in")
        );
        assert_eq!(
            fetched(Ok(failing(0, 0))),
            wrong("menu: no check failed on the head of !328")
        );
        assert_eq!(
            fetched(Ok(failing(0, 1))),
            wrong("menu: no check failed on the head of !328, and one has yet to end")
        );
        assert_eq!(
            fetched(Ok(failing(0, 3))),
            wrong("menu: no check failed on the head of !328, and 3 have yet to end")
        );
    }

    fn rebased(came: Came) -> Rebased {
        Rebased {
            branch: said("feat/menu"),
            onto: said("origin/main"),
            came,
        }
    }

    fn on_conflicts() -> Came {
        let conflicted = rebases::Conflicted::of(vec!["menu.rs".to_owned()]);
        Came::Stopped(rebases::Stopped {
            at: None,
            conflicted,
        })
    }

    fn rebasing(context: Context) -> WaitingMenu {
        let (menu, _) = stays(opened(context, Some('g')));
        let (menu, wants) = waits(menu.key(&char('r'), luned::keys::SingleKeyShortcuts::Enabled));
        assert_eq!(
            wants,
            WaitingWants::Rebase {
                dir: main_dir(),
                branch: said("feat/menu")
            }
        );
        menu
    }

    #[test]
    fn g_r_rebases_a_view_s_branch_and_says_how_it_came_out() {
        let menu = rebasing(view_row());
        let body = text(
            &menu
                .lines(40, 4, SpinnerFrame::REST, SingleKeyShortcuts::Enabled)
                .0,
        );
        assert!(
            body.iter()
                .any(|line| line.ends_with("Rebasing feat/menu onto upstream…"))
        );
        let clean = "menu: feat/menu is rebased onto origin/main, 2 commits on top";
        let done = menu
            .into_rebasing()
            .ok()
            .unwrap()
            .rebased(Ok(rebased(Came::Clean { ahead: 2 })));
        assert_eq!(done, Done::Said(clean.to_owned()));
        let already = rebasing(view_row())
            .into_rebasing()
            .ok()
            .unwrap()
            .rebased(Ok(rebased(Came::Already)));
        assert_eq!(
            already,
            Done::Said("menu: feat/menu is on origin/main already".to_owned())
        );
        let refused = Err(Unrebased::Refused("git fetch: no route".to_owned()));
        let failed = rebasing(view_row())
            .into_rebasing()
            .ok()
            .unwrap()
            .rebased(refused);
        assert_eq!(
            failed,
            Done::Wrong("menu: feat/menu: git fetch: no route".to_owned())
        );
        let doubt = Err(Unrebased::InDoubt(
            "me@vps: luned said nothing for 1260s".to_owned(),
        ));
        let doubted = rebasing(view_row())
            .into_rebasing()
            .ok()
            .unwrap()
            .rebased(doubt);
        let wrong = "menu: feat/menu: no telling how the rebase ended: me@vps: luned said \
                     nothing for 1260s";
        assert_eq!(
            doubted,
            Done::Wrong(wrong.to_owned()),
            "no agent starts on a rebase in doubt"
        );
    }

    #[test]
    fn a_rebase_stopped_on_conflicts_starts_an_agent_on_them_where_it_was_asked() {
        let Rebased {
            came: Came::Stopped(stopped),
            ..
        } = rebased(on_conflicts())
        else {
            unreachable!("on_conflicts() is a stopped rebase");
        };
        let prompt = rebases::prompt("feat/menu", "origin/main", &stopped);
        let command = vec!["claude".to_owned(), "--".to_owned(), prompt.clone()];

        let done = rebasing(view_row())
            .into_rebasing()
            .ok()
            .unwrap()
            .rebased(Ok(rebased(on_conflicts())));
        assert_eq!(done, beside_row(command.clone()));

        for (harness, flag) in [
            (Harness::Antigravity, "-i"),
            (Harness::Codex, "--"),
            (Harness::Pi, "--"),
        ] {
            let (menu, _) = stays(open_menu(view_row(), Some('g'), Picked::ByView(harness)));
            let (menu, _) = waits(menu.key(&char('r'), luned::keys::SingleKeyShortcuts::Enabled));
            let done = menu
                .into_rebasing()
                .ok()
                .unwrap()
                .rebased(Ok(rebased(on_conflicts())));
            assert_eq!(
                done,
                beside_row(vec![
                    harness.program().to_owned(),
                    flag.to_owned(),
                    prompt.clone(),
                ]),
                "{harness:?}"
            );
        }

        let worktree_row = worktree_on(Machine::Local);
        let done = rebasing(worktree_row)
            .into_rebasing()
            .ok()
            .unwrap()
            .rebased(Ok(rebased(on_conflicts())));
        let opens = Opens::Command(Argv::parse(command).unwrap());
        assert_eq!(
            done,
            Done::OpenIn {
                on: Machine::Local,
                placing: Placing::Tab,
                worktree: worktree(),
                opens,
            }
        );
    }

    #[test]
    fn only_a_view_or_worktree_on_a_branch_of_a_repository_is_rebased() {
        let unbranched = view_context_of(
            Machine::Local,
            row_in(Folder {
                branch: None,
                ..folder()
            }),
        );
        let outside = view_context_of(
            Machine::Local,
            row_in(Folder {
                repository: None,
                ..folder()
            }),
        );
        for context in [
            unbranched,
            outside,
            session_row(),
            Context::of_machine(Machine::Local, Origin::Sidebar),
        ] {
            assert!(!context.fits(Action::Rebase), "{context:?}");
        }
        let far = Machine::Remote("me@vps".parse().unwrap());
        let menu = rebasing(worktree_on(far.clone()));
        assert_eq!(menu.context().machine(), &far);
    }

    #[test]
    fn a_key_for_the_checks_needs_an_open_pull_request() {
        let refused = |context: Context| {
            let (menu, _) = stays(opened(context, Some('g')));
            closed(menu.key(&char('c'), luned::keys::SingleKeyShortcuts::Enabled))
        };
        let wrong = |why: &str| Done::Wrong(why.to_owned());
        let none = "menu: gh has found no pull request of terminal 4's branch";
        assert_eq!(refused(view_row()), wrong(none));
        assert_eq!(
            refused(pull_row(State::Merged)),
            wrong("menu: !328 is merged")
        );
        assert_eq!(
            refused(pull_row(State::Closed)),
            wrong("menu: !328 is closed")
        );
        let unsaid = view_context_of(Machine::Local, unshelved_row());
        assert!(matches!(refused(unsaid), Done::Wrong(_)));
    }

    #[test]
    fn a_key_for_the_last_command_needs_a_shell_at_its_prompt_after_one() {
        let refused = |context: Context| {
            let (menu, _) = stays(opened(context, Some('c')));
            match closed(menu.key(&char('f'), luned::keys::SingleKeyShortcuts::Enabled)) {
                Done::Wrong(why) => why,
                done => panic!("it did {done:?}"),
            }
        };
        let ran = |ran| view_context_of(Machine::Local, row_ran(ran));
        assert_eq!(
            refused(ran(Ran::Going(Some(said("make"))))),
            "menu: terminal 4 runs `make` still, and what it prints is not over"
        );
        assert_eq!(
            refused(ran(Ran::Going(None))),
            "menu: terminal 4 runs a command still, and what it prints is not over"
        );
        assert_eq!(
            refused(ran(Ran::Stopped(Some(said("vim"))))),
            "menu: `vim` is stopped in terminal 4, and not over; bring it back with `fg`"
        );
        assert_eq!(
            refused(ran(Ran::Stopped(None))),
            "menu: a job is stopped in terminal 4, and not over; bring it back with `fg`"
        );
        assert_eq!(
            refused(ran(Ran::EndedUnsaid)),
            "menu: terminal 4's shell said no line of the command it ran last, by which lune \
             finds what it printed"
        );
        assert_eq!(
            refused(ran(Ran::Ready)),
            "menu: terminal 4's shell has run nothing yet"
        );
        assert_eq!(
            refused(ran(Ran::Unhooked)),
            "menu: terminal 4's shell marks none of the commands it runs; a shell that writes OSC \
             133, as fish 4 does, marks them"
        );
        assert_eq!(
            refused(ran(Ran::Unknown)),
            "menu: what terminal 4's shell ran is in words this lune cannot read, as a newer \
             luned's"
        );
    }

    #[test]
    fn a_opens_the_ask_box_for_the_row_the_menu_is_for() {
        for row in [view_row(), session_row()] {
            assert_eq!(
                closed(opened(row.clone(), Some('a'))),
                Done::Ask(Box::new(row.clone()))
            );
            let (menu, _) = stays(opened(row.clone(), None));
            assert_eq!(
                closed(menu.key(&char('a'), luned::keys::SingleKeyShortcuts::Enabled)),
                Done::Ask(Box::new(row))
            );
        }
    }

    #[test]
    fn i_f_opens_the_issue_project_picker_from_any_row() {
        let vps = Machine::Remote("vps".parse().unwrap());
        for on in [Machine::Local, vps] {
            let row = view_context_of(on.clone(), row());
            let (menu, _) = stays(opened(row, Some('i')));
            assert_eq!(
                closed(menu.key(&char('f'), luned::keys::SingleKeyShortcuts::Enabled)),
                Done::FileIssue(on)
            );
        }
        let unrepositoried = view_context_of(
            Machine::Local,
            row_in(Folder {
                repository: None,
                ..folder()
            }),
        );
        let nowhere = view_context_of(Machine::Local, unshelved_row());
        for row in [
            session_row(),
            Context::of_machine(Machine::Local, Origin::Sidebar),
            unrepositoried,
            nowhere,
        ] {
            assert!(row.fits(Action::FileIssue), "{row:?}");
            assert!(matches!(
                Chain::of(&row, Action::FileIssue, CLAUDE, skills::AskId::first),
                ChainOffer::Chain(chain)
                    if *chain == Chain::PickProject(ProjectPurpose::FileIssue)
            ));
            let (menu, _) = stays(opened(row, Some('i')));
            let lines = text(
                &menu
                    .lines(
                        31,
                        12,
                        SpinnerFrame::REST,
                        luned::keys::SingleKeyShortcuts::Enabled,
                    )
                    .0,
            );
            assert!(lines.contains(&" f  File…".to_owned()), "{lines:?}");
            assert_eq!(
                closed(menu.key(&char('f'), luned::keys::SingleKeyShortcuts::Enabled)),
                Done::FileIssue(Machine::Local)
            );
        }
    }

    #[test]
    fn the_brief_group_briefs_you_by_the_row_the_menu_is_for() {
        let (menu, _) = stays(opened(session_row(), Some('b')));
        assert_eq!(
            text(
                &menu
                    .lines(
                        31,
                        9,
                        SpinnerFrame::REST,
                        luned::keys::SingleKeyShortcuts::Enabled
                    )
                    .0
            ),
            [
                "─ Brief ───────────────────────",
                " e  Every session",
                " t  This session",
                " h  Highlighted",
                " <BS> - Back, <ESC> - Close",
            ]
        );
        let lune = || listed().name().session().clone();
        for (row, key, briefed) in [
            (view_row(), 'e', Briefed::Every),
            (view_row(), 't', Briefed::Session(Machine::Local, lune())),
            (
                view_row(),
                'h',
                Briefed::Agent(Machine::Local, lune(), at(4)),
            ),
            (
                session_row(),
                'h',
                Briefed::Session(Machine::Local, project().listed().name().session().clone()),
            ),
        ] {
            let (menu, _) = stays(opened(row, Some('b')));
            assert_eq!(
                closed(menu.key(&char(key), luned::keys::SingleKeyShortcuts::Enabled)),
                Done::Brief(briefed),
                "{key}"
            );
        }
    }

    fn local_header() -> Context {
        Context::of_machine(Machine::Local, Origin::Sidebar)
    }

    fn remote_header() -> Context {
        Context::of_machine(Machine::Remote("me@vps".parse().unwrap()), Origin::Sidebar)
    }

    #[test]
    fn q_quits_lune_from_the_menu_of_any_row_on_any_machine() {
        let vps = Machine::Remote("me@vps".parse().unwrap());
        let rows = [
            own_view(),
            view_context_of(vps.clone(), own_row()),
            worktree_on(vps),
            project_on(Machine::Local),
            local_header(),
            remote_header(),
        ];
        for row in rows {
            assert_eq!(
                closed(opened(row.clone(), Some('q'))),
                Done::Quit,
                "{row:?}"
            );
        }
    }

    #[test]
    fn domain_rename_renames_terminal_worktree_or_project() {
        let vps = || Machine::Remote("me@vps".parse().unwrap());
        let enter = KeyEvent::from(KeyCode::Enter);
        let renamed = |context: Context, domain: char, to: &str| {
            let (menu, _) = stays(opened(context, Some(domain)));
            let (menu, _) = stays(menu.key(&char('r'), luned::keys::SingleKeyShortcuts::Enabled));
            let menu = to.chars().fold(menu, |menu, c| {
                stays(menu.key(&char(c), luned::keys::SingleKeyShortcuts::Enabled)).0
            });
            menu.key(&enter, luned::keys::SingleKeyShortcuts::Enabled)
        };
        let logs = || projects::Name::parse("logs").unwrap();
        let to = || Some(logs());
        let done = closed(renamed(own_view(), 't', "logs"));
        assert_eq!(
            done,
            Done::Rename(Machine::Local, Rename::Terminal(terminal(), to()))
        );
        let done = closed(renamed(view_context_of(vps(), own_row()), 't', ""));
        assert_eq!(
            done,
            Done::Rename(vps(), Rename::Terminal(terminal(), None))
        );
        let done = closed(renamed(worktree_on(vps()), 'w', "logs"));
        assert_eq!(
            done,
            Done::Rename(vps(), Rename::Worktree(worktree(), to()))
        );
        let done = closed(renamed(session_row(), 'p', "logs"));
        let logs = projects::ProjectName::parse("logs").unwrap();
        let project = Rename::Project(project().id(), logs);
        assert_eq!(done, Done::Rename(Machine::Local, project));
        let (menu, _) = stays(renamed(session_row(), 'p', " "));
        assert_eq!(
            text(
                &menu
                    .lines(
                        31,
                        9,
                        SpinnerFrame::REST,
                        luned::keys::SingleKeyShortcuts::Enabled
                    )
                    .0
            )[..3],
            [
                "─ Rename ──────────────────────",
                "  ",
                " a project keeps a name: type",
            ]
        );
        let long = "x".repeat(projects::NAME_CHARS_MAX + 1);
        let (menu, _) = stays(renamed(worktree_on(Machine::Local), 'w', &long));
        let InteractiveStage::Typing { prompt, .. } = &menu.stage else {
            panic!("a name too long keeps its box open, saying why");
        };
        let Says::Wrong(wrong) = prompt.says() else {
            panic!("a name too long keeps its box open, saying why");
        };
        assert_eq!(prompt.typed(), long);
        assert!(wrong.contains("longer than 64 characters"), "{wrong}");
        let (menu, _) = stays(renamed(session_row(), 'p', "api/v2"));
        let InteractiveStage::Typing { prompt, .. } = &menu.stage else {
            panic!("a project's name the sidebar cannot list keeps its box open, saying why");
        };
        let Says::Wrong(wrong) = prompt.says() else {
            panic!("a project's name the sidebar cannot list keeps its box open, saying why");
        };
        assert!(wrong.contains("names no project"), "{wrong}");
        let api = Some(projects::Name::parse("api/v2").unwrap());
        let done = closed(renamed(worktree_on(Machine::Local), 'w', "api/v2"));
        assert_eq!(
            done,
            Done::Rename(Machine::Local, Rename::Worktree(worktree(), api))
        );
        let (menu, _) = stays(opened(worktree_on(Machine::Local), Some('w')));
        let (menu, _) = stays(menu.key(&char('r'), luned::keys::SingleKeyShortcuts::Enabled));
        assert_eq!(
            text(
                &menu
                    .lines(
                        31,
                        9,
                        SpinnerFrame::REST,
                        luned::keys::SingleKeyShortcuts::Enabled
                    )
                    .0
            )[1..3],
            [" ", " its new name; with none, it"]
        );
        let unshelved = view_context_of(Machine::Local, unshelved_row());
        assert!(!unshelved.fits(Action::RenameTerminal));
        assert!(!unshelved.fits(Action::UnreadTerminal));
        assert!(!local_header().fits(Action::RenameTerminal));
        assert!(!remote_header().fits(Action::RenameProject));
    }

    #[test]
    fn m_a_opens_a_box_for_a_machine_s_destination() {
        for context in [view_row(), session_row(), local_header(), remote_header()] {
            let (menu, wants) = stays(opened(context, Some('m')));
            let (menu, _) = stays(menu.key(&char('a'), luned::keys::SingleKeyShortcuts::Enabled));
            assert_eq!(wants, InteractiveWants::Nothing);
            let menu = "me x".chars().fold(menu, |menu, c| {
                stays(menu.key(&char(c), luned::keys::SingleKeyShortcuts::Enabled)).0
            });
            let (menu, _) = stays(menu.key(
                &KeyEvent::from(KeyCode::Enter),
                luned::keys::SingleKeyShortcuts::Enabled,
            ));
            assert_eq!(
                text(
                    &menu
                        .lines(
                            31,
                            9,
                            SpinnerFrame::REST,
                            luned::keys::SingleKeyShortcuts::Enabled
                        )
                        .0
                ),
                [
                    "─ ssh ─────────────────────────",
                    " me x",
                    " not a destination: \"me x\" is",
                    " more than one word",
                    " <ENTER> - Add, <ESC> - Back",
                ]
            );
            let menu = (0..2).fold(menu, |menu, _| {
                stays(menu.key(
                    &KeyEvent::from(KeyCode::Backspace),
                    luned::keys::SingleKeyShortcuts::Enabled,
                ))
                .0
            });
            let (menu, _) = stays(menu.key(&char('@'), luned::keys::SingleKeyShortcuts::Enabled));
            let (menu, _) = stays(menu.key(&char('v'), luned::keys::SingleKeyShortcuts::Enabled));
            let lines = text(
                &menu
                    .lines(
                        31,
                        9,
                        SpinnerFrame::REST,
                        luned::keys::SingleKeyShortcuts::Enabled,
                    )
                    .0,
            );
            assert_eq!(lines[1..3], [" me@v", " what you type ssh to it: a"]);
            let added = closed(menu.key(
                &KeyEvent::from(KeyCode::Enter),
                luned::keys::SingleKeyShortcuts::Enabled,
            ));
            assert_eq!(added, Done::Ssh("me@v".parse().unwrap()));
        }
        let (menu, _) = stays(opened(view_row(), Some('m')));
        let (menu, _) = stays(menu.key(&char('a'), luned::keys::SingleKeyShortcuts::Enabled));
        let (menu, _) = stays(menu.key(
            &KeyEvent::from(KeyCode::Backspace),
            luned::keys::SingleKeyShortcuts::Enabled,
        ));
        assert!(matches!(menu.stage, InteractiveStage::Typing { .. }));
        let (menu, _) = stays(menu.key(
            &KeyEvent::from(KeyCode::Esc),
            luned::keys::SingleKeyShortcuts::Enabled,
        ));
        assert_eq!(
            title(match &menu.stage {
                InteractiveStage::Choosing(keys) => keys,
                _ => panic!("back to the keys"),
            }),
            "Machine"
        );
    }

    #[test]
    fn another_machine_s_row_lists_what_works_there_and_does_it_there() {
        let vps = || Machine::Remote("me@vps".parse().unwrap());
        let view = own_view_on(vps());
        let done = closed(
            stays(opened(view.clone(), Some('r')))
                .0
                .key(&char('t'), luned::keys::SingleKeyShortcuts::Enabled),
        );
        let opens = agent(
            ["claude", "/thermo-nuclear-review"]
                .map(str::to_owned)
                .to_vec(),
        );
        let (session, at) = (project().listed().clone(), ViewKey::terminal(4));
        assert_eq!(
            done,
            Done::Open {
                on: vps(),
                placing: Placing::Tab,
                session,
                view: at,
                opens
            }
        );
        let (menu, _) = stays(opened(view.clone(), Some('t')));
        let plan_view = planning(menu.key(&char('d'), luned::keys::SingleKeyShortcuts::Enabled));
        let (session, scope) = (
            project().listed().clone(),
            Scope::View(ViewKey::terminal(4)),
        );
        assert_eq!((plan_view.session(), plan_view.scope()), (&session, scope));

        let (menu, _) = stays(opened(worktree_on(vps()), Some('w')));
        let plan_worktree =
            planning(menu.key(&char('d'), luned::keys::SingleKeyShortcuts::Enabled));
        let (session, scope) = (project().listed().clone(), Scope::Worktree(worktree()));
        assert_eq!(
            (plan_worktree.session(), plan_worktree.scope()),
            (&session, scope)
        );
        let done = planned_closed(plan_worktree.planned(Ok(worktree_plan(Vec::new()))));
        assert_eq!(done, Done::Act(vps(), worktree_act()));

        let name = || project().listed().name().session().clone();
        for (row, highlighted) in [
            (view, Briefed::Agent(vps(), name(), self::at(4))),
            (project_on(vps()), Briefed::Session(vps(), name())),
        ] {
            for (key, briefed) in [
                ('e', Briefed::Every),
                ('t', Briefed::Session(vps(), name())),
                ('h', highlighted),
            ] {
                let (menu, _) = stays(opened(row.clone(), Some('b')));
                assert_eq!(
                    closed(menu.key(&char(key), luned::keys::SingleKeyShortcuts::Enabled)),
                    Done::Brief(briefed),
                    "{key}"
                );
            }
            assert_eq!(
                closed(opened(row.clone(), Some('a'))),
                Done::Ask(Box::new(row))
            );
        }
    }

    fn main_dir() -> Dir {
        Dir::parse("/w/lune/main").unwrap()
    }

    fn directory(path: &str) -> Dir {
        Dir::parse(path).unwrap()
    }

    fn merged_plan(names: &[(&str, u32, u64)]) -> prunes::Plan {
        let head =
            lune_domain::flows::GitOid::parse("abcabcabcabcabcabcabcabcabcabcabcabcabca").unwrap();
        let goes = names.iter().map(|(name, number, megabytes)| prunes::Goes {
            folder: directory(&format!("/w/lune/{name}")),
            branch: prunes::ShortBranch::parse(name).unwrap(),
            head: head.clone(),
            number: github::PullNumber::of(*number).unwrap(),
            pushed: prunes::Pushed::Nowhere,
            bytes: Some(megabytes * 1024 * 1024),
        });
        prunes::Plan {
            repository: "/w/lune".to_owned(),
            goes: goes.collect(),
            kept: Vec::new(),
            unasked: Vec::new(),
        }
    }

    #[test]
    fn the_merged_worktrees_key_is_on_a_row_in_a_repository_alone() {
        let (menu, _) = stays(opened(view_row(), Some('w')));
        let (menu, wants) = waits(menu.key(&char('m'), luned::keys::SingleKeyShortcuts::Enabled));
        assert_eq!(wants, WaitingWants::Prunes { dir: main_dir() });
        assert!(menu.turning() && menu.into_sweeping().is_ok());

        let outside = view_context_of(
            Machine::Local,
            row_in(Folder {
                repository: None,
                ..folder()
            }),
        );
        let unplaced = view_context_of(Machine::Local, unshelved_row());
        for context in [
            outside,
            unplaced,
            project_on(Machine::Local),
            remote_header(),
        ] {
            assert!(!context.fits(Action::DeleteMerged), "{context:?}");
        }
    }

    #[test]
    fn the_list_says_what_goes_as_far_as_there_is_room_and_why_the_rest_stay() {
        let goes = [
            ("issue-282", 297, 4608),
            ("dev-check", 293, 916),
            ("dev-ci", 303, 6),
        ];
        let mut plan = merged_plan(&goes);
        plan.kept.push(prunes::Kept {
            folder: "/w/lune/issue-308".to_owned(),
            number: github::PullNumber::of(310).unwrap(),
            why: "it has a view".to_owned(),
        });
        let (menu, _) = stays(opened(view_row(), Some('w')));
        let (menu, _) = waits(menu.key(&char('m'), luned::keys::SingleKeyShortcuts::Enabled));
        let menu = swept_menu(menu.into_sweeping().ok().unwrap().swept(Ok(plan)));
        assert_eq!(
            text(
                &menu
                    .lines(
                        33,
                        20,
                        SpinnerFrame::REST,
                        luned::keys::SingleKeyShortcuts::Enabled
                    )
                    .0
            ),
            [
                "─ Worktree ─────────────── lune ─",
                " Delete 3 merged worktrees?",
                "",
                " issue-282  !297  4.5 GB",
                " dev-check  !293  916 MB",
                " dev-ci     !303    6 MB",
                " Keeps issue-308: it has a view",
                " <y> Yes  <BS> Back  <ESC> Close",
            ]
        );
        assert_eq!(
            text(
                &menu
                    .lines(
                        33,
                        7,
                        SpinnerFrame::REST,
                        luned::keys::SingleKeyShortcuts::Enabled
                    )
                    .0
            ),
            [
                "─ Worktree ─────────────── lune ─",
                " Delete 3 merged worktrees?",
                "",
                " issue-282  !297  4.5 GB",
                " …and 2 more",
                " Keeps issue-308: it has a view",
                " <y> Yes  <BS> Back  <ESC> Close",
            ]
        );
        let (menu, _) = stays(opened(view_row(), Some('w')));
        let (menu, _) = waits(menu.key(&char('m'), luned::keys::SingleKeyShortcuts::Enabled));
        let mut plan = merged_plan(&[]);
        for name in ["k1", "k2", "k3"] {
            plan.kept.push(prunes::Kept {
                folder: format!("/w/lune/{name}"),
                number: github::PullNumber::of(1).unwrap(),
                why: "it is locked".to_owned(),
            });
        }
        let menu = swept_menu(menu.into_sweeping().ok().unwrap().swept(Ok(plan)));
        assert_eq!(
            text(
                &menu
                    .lines(
                        33,
                        6,
                        SpinnerFrame::REST,
                        luned::keys::SingleKeyShortcuts::Enabled
                    )
                    .0
            ),
            [
                "─ Worktree ─────────────── lune ─",
                " No merged worktree to delete",
                "",
                " Keeps k1: it is locked",
                " …and 2 more stay",
                " <BS> - Back, <ESC> - Close",
            ]
        );
    }

    #[test]
    fn the_list_goes_ahead_on_yes_with_what_it_listed_alone() {
        let (one, two) = (("one", 1, 5), ("two", 2, 5));
        let (menu, _) = stays(opened(view_row(), Some('w')));
        let (menu, _) = waits(menu.key(&char('m'), luned::keys::SingleKeyShortcuts::Enabled));
        for key in ['y', 'm'] {
            let (asked, _) = stays(opened(view_row(), Some('w')));
            let (asked, _) = waits(asked.key(&char('m'), luned::keys::SingleKeyShortcuts::Enabled));
            let asked = swept_menu(
                asked
                    .into_sweeping()
                    .ok()
                    .unwrap()
                    .swept(Ok(merged_plan(&[one, two]))),
            );
            let (asked, wants) =
                waits(asked.key(&char(key), luned::keys::SingleKeyShortcuts::Enabled));
            let agreed = merged_plan(&[two, one]).deletes();
            assert_eq!(
                wants,
                WaitingWants::Prune {
                    dir: main_dir(),
                    agreed
                }
            );
            assert!(asked.turning());
            assert_eq!(
                text(
                    &asked
                        .lines(40, 9, SpinnerFrame::REST, SingleKeyShortcuts::Enabled)
                        .0
                )[1],
                format!(
                    " {} Deleting 2 merged worktrees…",
                    Mark::Busy.glyph(SpinnerFrame::REST).0
                )
            );
            assert!(asked.into_pruning().is_ok());
        }
        let menu = swept_menu(
            menu.into_sweeping()
                .ok()
                .unwrap()
                .swept(Ok(merged_plan(&[one, two]))),
        );
        let (menu, wants) = stays(menu.key(&char('x'), luned::keys::SingleKeyShortcuts::Enabled));
        assert_eq!(wants, InteractiveWants::Nothing);
        let (menu, _) = waits(menu.key(&char('y'), luned::keys::SingleKeyShortcuts::Enabled));
        let menu = menu
            .into_pruning()
            .ok()
            .unwrap()
            .changed(merged_plan(&[one]));
        assert_eq!(
            text(
                &menu
                    .lines(
                        40,
                        9,
                        SpinnerFrame::REST,
                        luned::keys::SingleKeyShortcuts::Enabled
                    )
                    .0
            )[1],
            " Delete 1 merged worktree?"
        );
        let (menu, _) = stays(menu.key(
            &KeyEvent::from(KeyCode::Backspace),
            luned::keys::SingleKeyShortcuts::Enabled,
        ));
        assert_eq!(
            text(
                &menu
                    .lines(
                        31,
                        9,
                        SpinnerFrame::REST,
                        luned::keys::SingleKeyShortcuts::Enabled
                    )
                    .0
            )[1],
            " s  Switch"
        );
        let (menu, _) = waits(menu.key(&char('m'), luned::keys::SingleKeyShortcuts::Enabled));
        let menu = swept_menu(
            menu.into_sweeping()
                .ok()
                .unwrap()
                .swept(Ok(merged_plan(&[one]))),
        );
        let (menu, _) = stays(menu.key(&char('n'), luned::keys::SingleKeyShortcuts::Enabled));
        assert_eq!(
            text(
                &menu
                    .lines(
                        31,
                        9,
                        SpinnerFrame::REST,
                        luned::keys::SingleKeyShortcuts::Enabled
                    )
                    .0
            )[1],
            " s  Switch"
        );
        let (menu, _) = waits(menu.key(&char('m'), luned::keys::SingleKeyShortcuts::Enabled));
        let menu = swept_menu(
            menu.into_sweeping()
                .ok()
                .unwrap()
                .swept(Ok(merged_plan(&[one]))),
        );
        assert_eq!(
            closed(menu.key(
                &KeyEvent::from(KeyCode::Esc),
                luned::keys::SingleKeyShortcuts::Enabled
            )),
            Done::Nothing
        );
    }

    #[test]
    fn the_list_asks_of_the_branches_that_go_on_a_remote_too() {
        let asked = |plan: prunes::Plan| {
            let (menu, _) = stays(opened(view_row(), Some('w')));
            let (menu, _) = waits(menu.key(&char('m'), luned::keys::SingleKeyShortcuts::Enabled));
            let menu = swept_menu(menu.into_sweeping().ok().unwrap().swept(Ok(plan)));
            text(
                &menu
                    .lines(
                        33,
                        20,
                        SpinnerFrame::REST,
                        luned::keys::SingleKeyShortcuts::Enabled,
                    )
                    .0,
            )[1..3]
                .to_vec()
        };
        let on_origin = |branch: &str| {
            prunes::Pushed::Goes(prunes::RemoteBranch {
                remote: prunes::RemoteName::parse("origin").unwrap(),
                branch: prunes::ShortBranch::parse(branch).unwrap(),
            })
        };
        let mut plan = merged_plan(&[("one", 1, 5), ("two", 2, 5), ("tre", 3, 5)]);
        plan.goes[0].pushed = on_origin("one");
        plan.goes[1].pushed = prunes::Pushed::Stays("someone else wrote it".to_owned());
        assert_eq!(
            asked(plan.clone()),
            [" Delete 3 merged worktrees and 1", " remote branch?"]
        );
        plan.goes[1].pushed = on_origin("two");
        assert_eq!(
            asked(plan),
            [" Delete 3 merged worktrees and 2", " remote branches?"]
        );
    }

    #[test]
    fn nothing_to_delete_asks_nothing() {
        let (menu, _) = stays(opened(view_row(), Some('w')));
        let (waiting, _) = waits(menu.key(&char('m'), luned::keys::SingleKeyShortcuts::Enabled));
        let listed = swept_menu(
            waiting
                .into_sweeping()
                .ok()
                .unwrap()
                .swept(Ok(merged_plan(&[]))),
        );
        assert_eq!(
            text(
                &listed
                    .lines(
                        33,
                        9,
                        SpinnerFrame::REST,
                        luned::keys::SingleKeyShortcuts::Enabled
                    )
                    .0
            ),
            [
                "─ Worktree ─────────────── lune ─",
                " No merged worktree to delete",
                "",
                " <BS> - Back, <ESC> - Close",
            ]
        );
        let (listed, wants) =
            stays(listed.key(&char('y'), luned::keys::SingleKeyShortcuts::Enabled));
        assert_eq!(wants, InteractiveWants::Nothing);
        assert_eq!(
            closed(listed.key(
                &KeyEvent::from(KeyCode::Esc),
                luned::keys::SingleKeyShortcuts::Enabled
            )),
            Done::Nothing
        );

        let (menu, _) = stays(opened(view_row(), Some('w')));
        let (menu, _) = waits(menu.key(&char('m'), luned::keys::SingleKeyShortcuts::Enabled));
        let wrong = swept_closed(
            menu.into_sweeping()
                .ok()
                .unwrap()
                .swept(Err("luned does not answer".to_owned())),
        );
        assert_eq!(
            wrong,
            Done::Wrong("menu: nothing deleted: luned does not answer".to_owned())
        );
    }

    #[test]
    fn a_machine_s_header_has_the_menu_forget_it() {
        let (menu, _) = stays(opened(remote_header(), Some('m')));
        assert_eq!(
            text(
                &menu
                    .lines(
                        31,
                        9,
                        SpinnerFrame::REST,
                        luned::keys::SingleKeyShortcuts::Enabled
                    )
                    .0
            ),
            [
                "─ Machine ─────────────────────",
                " s  Switch…",
                " a  Add…",
                " d  Forget",
                " p  Pair phone…",
                " l  Paired devices…",
                " r  Revoke device…",
                " <BS> - Back, <ESC> - Close",
            ]
        );
        assert_eq!(
            closed(menu.key(&char('d'), luned::keys::SingleKeyShortcuts::Enabled)),
            Done::Forget("me@vps".parse().unwrap())
        );

        let vps = || Machine::Remote("me@vps".parse().unwrap());
        for (header, machine) in [(local_header(), Machine::Local), (remote_header(), vps())] {
            let (menu, _) = stays(opened(header.clone(), Some('b')));
            assert_eq!(
                closed(menu.key(&char('e'), luned::keys::SingleKeyShortcuts::Enabled)),
                Done::Brief(Briefed::Every)
            );
            for key in ['t', 'h'] {
                let (menu, _) = stays(opened(header.clone(), Some('b')));
                let briefed = Briefed::Machine(machine.clone());
                assert_eq!(
                    closed(menu.key(&char(key), luned::keys::SingleKeyShortcuts::Enabled)),
                    Done::Brief(briefed),
                    "{key}"
                );
            }
        }
    }

    #[test]
    fn the_menu_lists_only_the_keys_that_work_on_its_context() {
        let at = |context: Context, group: Option<char>| {
            let (menu, _) = stays(opened(context, group));
            text(
                &menu
                    .lines(
                        40,
                        18,
                        SpinnerFrame::REST,
                        luned::keys::SingleKeyShortcuts::Enabled,
                    )
                    .0,
            )[1..]
                .to_vec()
        };
        assert_eq!(
            at(project_on(Machine::Local), Some('p')),
            [
                " o  Open",
                " f  Filter or clear filter",
                " r  Rename…",
                " d  Close",
                " <BS> - Back, <ESC> - Close",
            ]
        );
        assert_eq!(
            at(session_row(), Some('w')),
            [
                " s  Switch",
                " f  Quick open file…",
                " n  New…",
                " i  New in…",
                " o  Open unopened",
                " l  From link…",
                " <BS> - Back, <ESC> - Close",
            ]
        );
        assert_eq!(
            at(worktree_on(Machine::Local), Some('w')),
            [
                " s  Switch",
                " f  Quick open file…",
                " n  New…",
                " i  New in…",
                " o  Open unopened",
                " l  From link…",
                " r  Rename…",
                " d  Close",
                " m  Delete merged",
                " <BS> - Back, <ESC> - Close",
            ]
        );
        assert_eq!(
            at(local_header(), Some('m')),
            [
                " s  Switch…",
                " a  Add…",
                " p  Pair phone…",
                " l  Paired devices…",
                " r  Revoke device…",
                " <BS> - Back, <ESC> - Close",
            ]
        );
        assert!(!local_header().fits(Action::ForgetMachine));
        assert!(!local_header().fits(Action::NewWorktree));
        assert!(!session_row().fits(Action::SearchSkills));
    }

    #[test]
    fn a_menu_that_cannot_open_beside_its_row_says_why() {
        let unsaid = view_context_of(Machine::Local, unshelved_row());
        let (menu, _) = stays(opened(unsaid, Some('c')));
        let done = closed(menu.key(&char('/'), luned::keys::SingleKeyShortcuts::Enabled));
        assert!(matches!(done, Done::Wrong(why) if why.contains("where terminal 4 works")));
    }

    fn skills(names: &[&str]) -> Vec<Skill> {
        let skill = |name: &&str| Skill {
            name: Name::new((*name).to_owned()).expect("a name"),
            description: format!("{name} it"),
            runs: crate::skills::Runs::ForAnyone,
        };
        names.iter().map(skill).collect()
    }

    #[test]
    fn slash_searches_the_skills_and_enter_starts_an_agent_on_the_one_picked() {
        let first = skills::AskId::first();
        let (menu, _) = stays(opened(view_row(), Some('c')));
        let (mut menu, wants) =
            stays(menu.key(&char('/'), luned::keys::SingleKeyShortcuts::Enabled));
        assert_eq!(
            wants,
            InteractiveWants::Skills {
                dir: main_dir(),
                agent: CLAUDE,
                ask: first,
            }
        );
        assert_eq!(
            text(
                &menu
                    .lines(
                        31,
                        6,
                        SpinnerFrame::REST,
                        luned::keys::SingleKeyShortcuts::Enabled
                    )
                    .0
            )[..3],
            ["─ Skills ────────── lune/main ─", " ", " finding skills…"]
        );
        menu.found(CLAUDE, first, Ok(skills(&["code-review", "tigerstyle"])));
        let lit: Vec<_> = menu
            .lines(
                31,
                6,
                SpinnerFrame::REST,
                luned::keys::SingleKeyShortcuts::Enabled,
            )
            .0[2..4]
            .iter()
            .map(|line| line.style.bg)
            .collect();
        assert_eq!(lit, [Some(BOX_HIGHLIGHT), None]);
        assert_eq!(
            text(
                &menu
                    .lines(
                        31,
                        6,
                        SpinnerFrame::REST,
                        luned::keys::SingleKeyShortcuts::Enabled
                    )
                    .0
            )[4],
            " \u{ec82} claude  <TAB> another agent"
        );
        let (menu, _) = stays(menu.key(
            &KeyEvent::from(KeyCode::Backspace),
            luned::keys::SingleKeyShortcuts::Enabled,
        ));
        assert_eq!(
            text(
                &menu
                    .lines(
                        31,
                        6,
                        SpinnerFrame::REST,
                        luned::keys::SingleKeyShortcuts::Enabled
                    )
                    .0
            )[0],
            "─ Agent ─────────── lune/main ─"
        );
        let second = first.next();
        let (mut menu, wants) =
            stays(menu.key(&char('/'), luned::keys::SingleKeyShortcuts::Enabled));
        assert_eq!(
            wants,
            InteractiveWants::Skills {
                dir: main_dir(),
                agent: CLAUDE,
                ask: second,
            }
        );
        menu.found(CLAUDE, first, Err("stale timeout".to_owned()));
        assert_eq!(
            text(
                &menu
                    .lines(
                        31,
                        6,
                        SpinnerFrame::REST,
                        luned::keys::SingleKeyShortcuts::Enabled
                    )
                    .0
            )[2],
            " finding skills…",
            "stale reply from before Backspace does not fill the reopened search"
        );
        menu.found(CLAUDE, second, Ok(skills(&["code-review", "tigerstyle"])));
        assert!(menu.paste("ti\n"));
        assert_eq!(
            text(
                &menu
                    .lines(
                        31,
                        6,
                        SpinnerFrame::REST,
                        luned::keys::SingleKeyShortcuts::Enabled
                    )
                    .0
            )[..3],
            [
                "─ Skills ────────── lune/main ─".to_owned(),
                " ti".to_owned(),
                "▸ /tigerstyle  tigerstyle it".to_owned(),
            ]
        );
        let done = closed(menu.key(
            &KeyEvent::from(KeyCode::Enter),
            luned::keys::SingleKeyShortcuts::Enabled,
        ));
        let command = agents::on_skill(CLAUDE, NameRef::from_static("tigerstyle"), None)
            .unwrap()
            .words()
            .to_vec();
        assert_eq!(done, beside_row(command));
    }

    #[test]
    fn chain_paste_bounds_typed_input_to_typed_bytes_max() {
        let mut prompt = Prompt::branch(project());
        let oversized = format!("\n{}\t", "x".repeat(TYPED_BYTES_MAX + 64));
        prompt.paste(&oversized);
        assert_eq!(prompt.typed().len(), TYPED_BYTES_MAX);
        let mut agent = Picked::ByYou(CLAUDE);
        let Prompted::Typing(prompt) = prompt.key(&char('z'), &Machine::Local, &mut agent) else {
            panic!("typing past TYPED_BYTES_MAX keeps the prompt open");
        };
        assert_eq!(prompt.typed().len(), TYPED_BYTES_MAX);
    }

    #[test]
    fn tab_in_the_search_finds_the_skills_of_the_other_harness() {
        let first = skills::AskId::first();
        let second = first.next();
        let (menu, _) = stays(opened(view_row(), Some('c')));
        let (mut menu, _) = stays(menu.key(&char('/'), luned::keys::SingleKeyShortcuts::Enabled));
        menu.found(CLAUDE, first, Ok(skills(&["code-review", "tigerstyle"])));
        let (menu, _) = stays(menu.key(&char('t'), luned::keys::SingleKeyShortcuts::Enabled));
        let (mut menu, wants) = stays(menu.key(
            &KeyEvent::from(KeyCode::Tab),
            luned::keys::SingleKeyShortcuts::Enabled,
        ));
        assert_eq!(
            wants,
            InteractiveWants::Refind {
                dir: main_dir(),
                agent: Harness::Pi,
                ask: second,
            }
        );
        assert_eq!(
            text(
                &menu
                    .lines(
                        31,
                        6,
                        SpinnerFrame::REST,
                        luned::keys::SingleKeyShortcuts::Enabled
                    )
                    .0
            )[..3],
            ["─ Skills ────────── lune/main ─", " t", " finding skills…",]
        );
        menu.found(CLAUDE, first, Ok(skills(&["tigerstyle"])));
        assert_eq!(
            text(
                &menu
                    .lines(
                        31,
                        6,
                        SpinnerFrame::REST,
                        luned::keys::SingleKeyShortcuts::Enabled
                    )
                    .0
            )[2],
            " finding skills…"
        );
        menu.found(Harness::Pi, second, Ok(skills(&["tdd", "code-review"])));
        assert_eq!(
            text(
                &menu
                    .lines(
                        31,
                        6,
                        SpinnerFrame::REST,
                        luned::keys::SingleKeyShortcuts::Enabled
                    )
                    .0
            )[2],
            "▸ /tdd  tdd it"
        );
        assert_eq!(
            text(
                &menu
                    .lines(
                        31,
                        6,
                        SpinnerFrame::REST,
                        luned::keys::SingleKeyShortcuts::Enabled
                    )
                    .0
            )[4],
            " \u{f03ff} pi  <TAB> another agent"
        );
        let done = closed(menu.key(
            &KeyEvent::from(KeyCode::Enter),
            luned::keys::SingleKeyShortcuts::Enabled,
        ));
        let command = agents::on_skill(Harness::Pi, NameRef::from_static("tdd"), None)
            .unwrap()
            .words()
            .to_vec();
        assert_eq!(done, beside_row(command));
    }

    #[test]
    fn tab_cycling_back_to_the_same_harness_ignores_stale_skills_replies() {
        let first = skills::AskId::first();
        let (menu, _) = stays(opened(view_row(), Some('c')));
        let (menu, _) = stays(menu.key(&char('/'), luned::keys::SingleKeyShortcuts::Enabled));
        let (menu, _) = stays(menu.key(
            &KeyEvent::from(KeyCode::Tab),
            luned::keys::SingleKeyShortcuts::Enabled,
        ));
        let (menu, _) = stays(menu.key(
            &KeyEvent::from(KeyCode::Tab),
            luned::keys::SingleKeyShortcuts::Enabled,
        ));
        let (menu, _) = stays(menu.key(
            &KeyEvent::from(KeyCode::Tab),
            luned::keys::SingleKeyShortcuts::Enabled,
        ));
        let (mut menu, wants) = stays(menu.key(
            &KeyEvent::from(KeyCode::Tab),
            luned::keys::SingleKeyShortcuts::Enabled,
        ));
        let fifth = skills::AskId::of(5).unwrap();
        assert_eq!(
            wants,
            InteractiveWants::Refind {
                dir: main_dir(),
                agent: CLAUDE,
                ask: fifth,
            }
        );
        menu.found(CLAUDE, first, Err("stale claude reply".to_owned()));
        assert_eq!(
            text(
                &menu
                    .lines(
                        31,
                        6,
                        SpinnerFrame::REST,
                        luned::keys::SingleKeyShortcuts::Enabled
                    )
                    .0
            )[2],
            " finding skills…"
        );
        menu.found(CLAUDE, fifth, Ok(skills(&["tigerstyle"])));
        assert_eq!(
            text(
                &menu
                    .lines(
                        31,
                        6,
                        SpinnerFrame::REST,
                        luned::keys::SingleKeyShortcuts::Enabled
                    )
                    .0
            )[2],
            "▸ /tigerstyle  tigerstyle it"
        );
    }

    #[test]
    fn sweeping_and_pruning_preserve_skills_ask_id_monotonicity() {
        let first = skills::AskId::first();
        let second = first.next();
        let third = second.next();
        let (one, two) = (("one", 1, 5), ("two", 2, 5));

        let (menu, _) = stays(opened(view_row(), Some('c')));
        let (menu, wants) = stays(menu.key(&char('/'), luned::keys::SingleKeyShortcuts::Enabled));
        assert_eq!(
            wants,
            InteractiveWants::Skills {
                dir: main_dir(),
                agent: CLAUDE,
                ask: first,
            }
        );

        let (menu, _) = stays(menu.key(
            &KeyEvent::from(KeyCode::Esc),
            luned::keys::SingleKeyShortcuts::Enabled,
        ));
        let (menu, _) = stays(menu.key(
            &KeyEvent::from(KeyCode::Backspace),
            luned::keys::SingleKeyShortcuts::Enabled,
        ));
        let (menu, _) = stays(menu.key(&char('w'), luned::keys::SingleKeyShortcuts::Enabled));
        let (waiting, _) = waits(menu.key(&char('m'), luned::keys::SingleKeyShortcuts::Enabled));
        let menu = swept_menu(
            waiting
                .into_sweeping()
                .ok()
                .unwrap()
                .swept(Ok(merged_plan(&[one, two]))),
        );
        let (menu, _) = stays(menu.key(
            &KeyEvent::from(KeyCode::Backspace),
            luned::keys::SingleKeyShortcuts::Enabled,
        ));
        let (menu, _) = stays(menu.key(
            &KeyEvent::from(KeyCode::Backspace),
            luned::keys::SingleKeyShortcuts::Enabled,
        ));
        let (menu, _) = stays(menu.key(&char('c'), luned::keys::SingleKeyShortcuts::Enabled));
        let (mut menu, wants) =
            stays(menu.key(&char('/'), luned::keys::SingleKeyShortcuts::Enabled));
        assert_eq!(
            wants,
            InteractiveWants::Skills {
                dir: main_dir(),
                agent: CLAUDE,
                ask: second,
            },
            "swept roundtrip keeps skills_asked monotonic on the same MenuId"
        );
        menu.found(CLAUDE, first, Err("stale before sweep".to_owned()));
        assert_eq!(
            text(
                &menu
                    .lines(
                        31,
                        6,
                        SpinnerFrame::REST,
                        luned::keys::SingleKeyShortcuts::Enabled
                    )
                    .0
            )[2],
            " finding skills…"
        );

        let (menu, _) = stays(menu.key(
            &KeyEvent::from(KeyCode::Esc),
            luned::keys::SingleKeyShortcuts::Enabled,
        ));
        let (menu, _) = stays(menu.key(
            &KeyEvent::from(KeyCode::Backspace),
            luned::keys::SingleKeyShortcuts::Enabled,
        ));
        let (menu, _) = stays(menu.key(&char('w'), luned::keys::SingleKeyShortcuts::Enabled));
        let (waiting, _) = waits(menu.key(&char('m'), luned::keys::SingleKeyShortcuts::Enabled));
        let menu = swept_menu(
            waiting
                .into_sweeping()
                .ok()
                .unwrap()
                .swept(Ok(merged_plan(&[one, two]))),
        );
        let (waiting, _) = waits(menu.key(&char('y'), luned::keys::SingleKeyShortcuts::Enabled));
        let menu = waiting
            .into_pruning()
            .ok()
            .unwrap()
            .changed(merged_plan(&[one]));
        let (menu, _) = stays(menu.key(
            &KeyEvent::from(KeyCode::Backspace),
            luned::keys::SingleKeyShortcuts::Enabled,
        ));
        let (menu, _) = stays(menu.key(
            &KeyEvent::from(KeyCode::Backspace),
            luned::keys::SingleKeyShortcuts::Enabled,
        ));
        let (menu, _) = stays(menu.key(&char('c'), luned::keys::SingleKeyShortcuts::Enabled));
        let (mut menu, wants) =
            stays(menu.key(&char('/'), luned::keys::SingleKeyShortcuts::Enabled));
        assert_eq!(
            wants,
            InteractiveWants::Skills {
                dir: main_dir(),
                agent: CLAUDE,
                ask: third,
            },
            "pruning changed roundtrip keeps skills_asked monotonic on the same MenuId"
        );
        menu.found(CLAUDE, first, Err("stale before prune".to_owned()));
        menu.found(CLAUDE, second, Err("stale from before prune".to_owned()));
        assert_eq!(
            text(
                &menu
                    .lines(
                        31,
                        6,
                        SpinnerFrame::REST,
                        luned::keys::SingleKeyShortcuts::Enabled
                    )
                    .0
            )[2],
            " finding skills…"
        );
        menu.found(CLAUDE, third, Ok(skills(&["tigerstyle"])));
        assert_eq!(
            text(
                &menu
                    .lines(
                        31,
                        6,
                        SpinnerFrame::REST,
                        luned::keys::SingleKeyShortcuts::Enabled
                    )
                    .0
            )[2],
            "▸ /tigerstyle  tigerstyle it"
        );
    }

    #[test]
    fn a_click_on_a_skill_starts_an_agent_on_it_as_enter_does() {
        let first = skills::AskId::first();
        let (menu, _) = stays(opened(view_row(), Some('c')));
        let (mut menu, _) = stays(menu.key(&char('/'), luned::keys::SingleKeyShortcuts::Enabled));
        menu.found(CLAUDE, first, Ok(skills(&["code-review", "tigerstyle"])));
        let skill = |name: &str| Name::new(name.to_owned()).expect("a name");
        let (_, spots, _, _) = menu.lines(
            31,
            6,
            SpinnerFrame::REST,
            luned::keys::SingleKeyShortcuts::Enabled,
        );
        assert_eq!(spots.at(Position::new(4, 1)), None);
        assert_eq!(
            spots.at(Position::new(4, 2)),
            Some(&Choice::Skill(skill("code-review")))
        );
        assert_eq!(
            spots.at(Position::new(30, 3)),
            Some(&Choice::Skill(skill("tigerstyle")))
        );
        menu.scroll(1);
        let lit: Vec<_> = menu
            .lines(
                31,
                6,
                SpinnerFrame::REST,
                luned::keys::SingleKeyShortcuts::Enabled,
            )
            .0[2..4]
            .iter()
            .map(|line| line.style.bg)
            .collect();
        assert_eq!(lit, [None, Some(BOX_HIGHLIGHT)]);
        let (menu, _) = stays(menu.key(&char('g'), luned::keys::SingleKeyShortcuts::Enabled));
        let (menu, wants) = stays(menu.pick(&skill("code-review")));
        assert_eq!(wants, InteractiveWants::Nothing);
        let (menu, _) = stays(menu.key(
            &KeyEvent::from(KeyCode::Backspace),
            luned::keys::SingleKeyShortcuts::Enabled,
        ));
        let done = closed(menu.pick(&skill("code-review")));
        let command = agents::on_skill(CLAUDE, NameRef::from_static("code-review"), None)
            .unwrap()
            .words()
            .to_vec();
        assert_eq!(done, beside_row(command));
    }

    #[test]
    fn a_click_on_a_key_a_line_of_keys_names_presses_it() {
        let keys = [
            (Hint::Moves, "Move"),
            (Hint::Enter, "Start"),
            (Hint::Ctrl('r'), "Rename"),
        ];
        let (line, spots) = keyed(50, &keys);
        assert_eq!(
            line.to_string(),
            " <↓↑> - Move, <ENTER> - Start, <Ctrl r> - Rename"
        );
        let at = |x| spots.at(Position::new(x, 0)).copied();
        assert_eq!(at(1), None);
        assert_eq!([at(14), at(28)], [Some(KeyEvent::from(KeyCode::Enter)); 2]);
        assert_eq!(at(29), None);
        let rename = Some(KeyEvent::new(KeyCode::Char('r'), KeyModifiers::CONTROL));
        assert_eq!([at(31), at(47)], [rename, rename]);
        assert_eq!(at(48), None);
        let yes_or_delete = [(Hint::Char('y'), "Yes"), (Hint::Delete, "Delete")];
        let (line, spots) = keyed(12, &yes_or_delete);
        assert_eq!(line.to_string(), " <y>/<Del>");
        let at = |x| spots.at(Position::new(x, 0)).copied();
        let yes = Some(KeyEvent::from(KeyCode::Char('y')));
        let delete = Some(KeyEvent::from(KeyCode::Delete));
        assert_eq!([at(3), at(4), at(5)], [yes, None, delete]);
        assert_eq!(keyed(9, &yes_or_delete).0.to_string(), " <y><Del>");
        let any = [(Hint::AnyKey, "Close"), (Hint::AnyOtherKey, "No")];
        assert_eq!(
            keyed(40, &any).0.to_string(),
            " <any key> - Close, <any other key> - No"
        );
        assert_eq!(keyed(40, &any).1, Spots::default());
    }

    fn planned(act: Act, agents: Vec<(u32, Doing)>) -> Plan {
        let agents: Vec<_> = agents
            .into_iter()
            .map(|(id, doing)| (at(id), doing))
            .collect();
        Plan::of(act, Ok(&agents))
    }

    fn at(id: u32) -> lune_domain::mux::TerminalKey {
        ViewKey::terminal(id).key()
    }

    fn plan(agents: Vec<(u32, Doing)>) -> Plan {
        planned(Act::View(ViewKey::terminal(4)), agents)
    }

    #[test]
    fn a_close_with_no_agent_at_work_to_end_goes_ahead_at_once() {
        let (menu, _) = stays(opened(view_row(), Some('t')));
        let menu = planning(menu.key(&char('d'), luned::keys::SingleKeyShortcuts::Enabled));
        let scope = Scope::View(ViewKey::terminal(4));
        assert_eq!((menu.session(), menu.scope()), (&listed(), scope));
        let done = planned_closed(menu.planned(Ok(plan(vec![(4, Doing::Idle)]))));
        assert_eq!(
            done,
            Done::Act(Machine::Local, Act::View(ViewKey::terminal(4)))
        );
        let (menu, _) = stays(opened(worktree_on(Machine::Local), Some('w')));
        let menu = planning(menu.key(&char('d'), luned::keys::SingleKeyShortcuts::Enabled));
        let (session, scope) = (project().listed().clone(), Scope::Worktree(worktree()));
        assert_eq!((menu.session(), menu.scope()), (&session, scope));
    }

    #[test]
    fn a_close_that_would_end_an_agent_at_work_asks_first() {
        let busy = || vec![(4, Doing::Busy)];
        let (menu, _) = stays(opened(view_row(), Some('t')));
        let menu = planning(menu.key(&char('d'), luned::keys::SingleKeyShortcuts::Enabled));
        let menu = planned_asks(menu.planned(Ok(plan(busy()))));
        assert_eq!(
            text(
                &menu
                    .lines(
                        31,
                        9,
                        SpinnerFrame::REST,
                        luned::keys::SingleKeyShortcuts::Enabled
                    )
                    .0
            ),
            [
                "─ Terminal ──────── lune/main ─",
                " Close the view? 1 agent, 1",
                " busy",
                " <y> Yes <BS> Back <ESC> Close",
            ]
        );
        let (menu, _) = stays(menu.key(&char('n'), luned::keys::SingleKeyShortcuts::Enabled));
        let menu = planning(menu.key(&char('d'), luned::keys::SingleKeyShortcuts::Enabled));
        let menu = planned_asks(menu.planned(Ok(plan(busy()))));
        let menu = planning(menu.key(&char('d'), luned::keys::SingleKeyShortcuts::Enabled));
        let scope = Scope::View(ViewKey::terminal(4));
        assert_eq!((menu.session(), menu.scope()), (&listed(), scope));
        let waiting = || vec![(4, Doing::Waiting)];
        let menu = planned_asks(menu.planned(Ok(plan(waiting()))));
        let asking = text(
            &menu
                .lines(
                    31,
                    9,
                    SpinnerFrame::REST,
                    luned::keys::SingleKeyShortcuts::Enabled,
                )
                .0,
        );
        assert_eq!(asking[1..3], [" Close the view? 1 agent, 1", " waiting"]);
        let menu = planning(menu.key(&char('y'), luned::keys::SingleKeyShortcuts::Enabled));
        let act = Act::View(ViewKey::terminal(4));
        assert_eq!(
            planned_closed(menu.planned(Ok(plan(waiting())))),
            Done::Act(Machine::Local, act)
        );
    }

    #[test]
    fn a_question_takes_no_held_key_and_one_d_d_asked_takes_y_alone() {
        let busy = || vec![(4, Doing::Busy)];
        let held =
            KeyEvent::new_with_kind(KeyCode::Char('d'), KeyModifiers::NONE, KeyEventKind::Repeat);
        let asking = |begun: Begun| {
            let did = Menu::acting(id(), &view_row(), Action::CloseTerminal, PICKED, begun);
            let menu = planning(did);
            planned_asks(menu.planned(Ok(plan(busy()))))
        };
        let plans = (listed(), Scope::View(ViewKey::terminal(4)));
        for begun in [Begun::Menu, Begun::Chord] {
            let (menu, wants) =
                stays(asking(begun).key(&held, luned::keys::SingleKeyShortcuts::Enabled));
            assert_eq!(wants, InteractiveWants::Nothing, "a held d says no yes");
            let plan_menu =
                planning(menu.key(&char('y'), luned::keys::SingleKeyShortcuts::Enabled));
            assert_eq!(
                (plan_menu.session(), plan_menu.scope()),
                (&plans.0, plans.1),
                "y says yes to {begun:?}"
            );
        }
        let plan_menu =
            planning(asking(Begun::Menu).key(&char('d'), luned::keys::SingleKeyShortcuts::Enabled));
        assert_eq!(
            (plan_menu.session(), plan_menu.scope()),
            (&plans.0, plans.1),
            "Space t d d says yes with the key again"
        );
        let (menu, wants) =
            stays(asking(Begun::Chord).key(&char('d'), luned::keys::SingleKeyShortcuts::Enabled));
        assert_eq!(
            wants,
            InteractiveWants::Nothing,
            "a third d after d d says no yes"
        );
        assert_eq!(
            text(
                &menu
                    .lines(
                        31,
                        9,
                        SpinnerFrame::REST,
                        luned::keys::SingleKeyShortcuts::Enabled
                    )
                    .0
            )[1..3],
            [" Close the view? 1 agent, 1", " busy"],
            "the question stays"
        );
    }

    fn worktree_plan(agents: Vec<(u32, Doing)>) -> Plan {
        planned(worktree_act(), agents)
    }

    fn worktree_act() -> Act {
        let (views, seen) = (vec![at(4), at(5)], worktree_seen());
        Act::Worktree {
            worktree: worktree(),
            views,
            seen,
        }
    }

    fn worktree_seen() -> Vec<ViewId> {
        vec![ViewId::of(4).unwrap(), ViewId::of(5).unwrap()]
    }

    #[test]
    fn a_close_of_a_worktree_whose_terminals_hold_unread_files_asks_first() {
        let (menu, _) = stays(opened(worktree_on(Machine::Local), Some('w')));
        let menu = planning(menu.key(&char('d'), luned::keys::SingleKeyShortcuts::Enabled));
        let menu = planned_asks(menu.planned(Ok(worktree_plan(vec![(5, Doing::Unknown)]))));
        assert_eq!(
            text(
                &menu
                    .lines(
                        31,
                        9,
                        SpinnerFrame::REST,
                        luned::keys::SingleKeyShortcuts::Enabled
                    )
                    .0
            )[1..4],
            [
                " Close the worktree? 1 agent,",
                " 1 unknown",
                " <y> Yes <BS> Back <ESC> Close",
            ]
        );
        let menu = planning(menu.key(&char('d'), luned::keys::SingleKeyShortcuts::Enabled));
        let (session, scope) = (project().listed().clone(), Scope::Worktree(worktree()));
        assert_eq!((menu.session(), menu.scope()), (&session, scope));
        let done = planned_closed(menu.planned(Ok(worktree_plan(vec![(5, Doing::Unknown)]))));
        assert_eq!(done, Done::Act(Machine::Local, worktree_act()));
        let (menu, _) = stays(opened(worktree_on(Machine::Local), Some('w')));
        let menu = planning(menu.key(&char('d'), luned::keys::SingleKeyShortcuts::Enabled));
        let done = planned_closed(menu.planned(Ok(worktree_plan(vec![(9, Doing::Busy)]))));
        assert_eq!(done, Done::Act(Machine::Local, worktree_act()));
    }

    #[test]
    fn p_d_on_a_project_closes_it_with_its_worktrees_always_asking_first() {
        let vps = || Machine::Remote("me@vps".parse().unwrap());
        let act = Act::Project {
            session: project().listed().name().session().clone(),
            project: project().id(),
            worktrees: vec![worktree()],
            seen: worktree_seen(),
        };
        let planned = |agents: Vec<(u32, Doing)>| planned(act.clone(), agents);
        for on in [Machine::Local, vps()] {
            let (menu, _) = stays(opened(project_on(on.clone()), Some('p')));
            let menu = planning(menu.key(&char('d'), luned::keys::SingleKeyShortcuts::Enabled));
            let (session, scope) = (project().listed().clone(), Scope::Project);
            assert_eq!((menu.session(), menu.scope()), (&session, scope));
            let menu = planned_asks(menu.planned(Ok(planned(vec![(4, Doing::Busy)]))));
            assert_eq!(
                text(
                    &menu
                        .lines(
                            31,
                            9,
                            SpinnerFrame::REST,
                            luned::keys::SingleKeyShortcuts::Enabled
                        )
                        .0
                )[1..3],
                [" Close project lune? 1 agent,", " 1 busy",]
            );
            let menu = planning(menu.key(&char('d'), luned::keys::SingleKeyShortcuts::Enabled));
            let done = planned_closed(menu.planned(Ok(planned(vec![(4, Doing::Busy)]))));
            assert_eq!(done, Done::Act(on.clone(), act.clone()));
            let (menu, _) = stays(opened(project_on(on.clone()), Some('p')));
            let menu = planning(menu.key(&char('d'), luned::keys::SingleKeyShortcuts::Enabled));
            let menu = planned_asks(menu.planned(Ok(planned(Vec::new()))));
            let asks = text(
                &menu
                    .lines(
                        31,
                        9,
                        SpinnerFrame::REST,
                        luned::keys::SingleKeyShortcuts::Enabled,
                    )
                    .0,
            )[1..3]
                .to_vec();
            assert_eq!(
                asks,
                [
                    " Close project lune? no agent",
                    " <y> Yes <BS> Back <ESC> Close"
                ]
            );
            let menu = planning(menu.key(&char('d'), luned::keys::SingleKeyShortcuts::Enabled));
            assert_eq!(
                planned_closed(menu.planned(Ok(planned(Vec::new())))),
                Done::Act(on, act.clone())
            );
        }
    }

    fn floated<R>(
        draw: impl FnOnce(&mut Buffer, Rect) -> R,
        width: u16,
        height: u16,
    ) -> Vec<String> {
        const RIGHT_X: u16 = 10;
        let over = Rect::new(RIGHT_X, 0, width, height);
        let mut buffer = Buffer::empty(Rect::new(0, 0, RIGHT_X + width, height));
        for row in over.rows() {
            buffer.set_string(row.x, row.y, "z".repeat(usize::from(width)), Style::new());
        }
        draw(&mut buffer, over);
        let content = buffer.content().iter();
        for cell in content.filter(|cell| !matches!(cell.symbol(), "z" | " ")) {
            assert!(
                moonlight::all().contains(&cell.fg),
                "{:?} in {:?}",
                cell.symbol(),
                cell.fg
            );
        }
        let row = |y| {
            (RIGHT_X..RIGHT_X + width)
                .map(|x| buffer[(x, y)].symbol())
                .collect()
        };
        (0..height).map(row).collect()
    }

    fn drawing(menu: &InteractiveMenu) -> impl FnOnce(&mut Buffer, Rect) -> Drawn + '_ {
        move |buffer, over| {
            menu.draw(
                buffer,
                over,
                UNIX_EPOCH,
                luned::keys::SingleKeyShortcuts::Enabled,
            )
            .0
        }
    }

    #[test]
    fn the_menu_floats_at_the_bottom_right_of_the_view_s_side() {
        let menu = InteractiveMenu::new(id(), view_row(), PICKED);
        let boxed = |inner: &str| format!("{}│{inner:<24}│", "z".repeat(24));
        assert_eq!(
            floated(drawing(&menu), 50, 21),
            [
                format!("{}╭─ lune ───── lune/main ─╮", "z".repeat(24)),
                boxed(" t  Terminal ▸"),
                boxed(" w  Worktree ▸"),
                boxed(" p  Project ▸"),
                boxed(" s  Ship ▸"),
                boxed(" r  Review ▸"),
                boxed(" a  Ask"),
                boxed(" k  Talk ▸"),
                boxed(" i  Issue ▸"),
                boxed(" c  Agent ▸"),
                boxed(" b  Brief ▸"),
                boxed(" m  Machine ▸"),
                boxed(" f  Forward"),
                boxed(" u  Update"),
                boxed(" g  Git ▸"),
                boxed(" v  Voice ▸"),
                boxed(" l  Layout ▸"),
                boxed(" n  Log ▸"),
                boxed(" q  Quit"),
                boxed(" <ESC> - Close"),
                format!("{}╰{}╯", "z".repeat(24), "─".repeat(24)),
            ]
        );

        let (menu, _) = stays(menu.key(&char('c'), luned::keys::SingleKeyShortcuts::Enabled));
        let right = "z".repeat(7);
        let rule = format!("─ Agent {} lune/main ─", "─".repeat(21));
        assert_eq!(
            floated(drawing(&menu), 50, 14)[1..],
            [
                format!("{right}╭{rule}╮"),
                format!("{right}│{:<41}│", " n  New"),
                format!("{right}│{:<41}│", " s  Switch"),
                format!("{right}│{:<41}│", " h  History"),
                format!("{right}│{:<41}│", " /  Search skills…"),
                format!(
                    "{right}│{:<41}│",
                    " m  /make-illegal-states-unrepresentable"
                ),
                format!("{right}│{:<41}│", " t  /tigerstyle"),
                format!("{right}│{:<41}│", " f  Fix last command"),
                format!("{right}│{:<41}│", " e  Explain last command"),
                format!("{right}│{:<41}│", " y  Copy suggested command"),
                format!("{right}│{:<41}│", " \u{ec82} claude  <TAB> another agent"),
                format!("{right}│{:<41}│", " <BS> - Back, <ESC> - Close"),
                format!("{right}╰{}╯", "─".repeat(41)),
            ]
        );
        let narrow = floated(drawing(&menu), 30, 14);
        assert_eq!(narrow[2], format!("│{:<28}│", " n  New"));
    }

    fn drawn_at(buffer: &Buffer, text: &str) -> Option<Position> {
        let area = buffer.area;
        (area.top()..area.bottom()).find_map(|y| {
            let cells = (area.left()..area.right()).map(|x| buffer[(x, y)].symbol());
            let line: String = cells.collect();
            let at = line.find(text)?;
            let x = u16::try_from(line[..at].chars().count()).ok()?;
            Some(Position::new(area.x + x, y))
        })
    }

    fn clicked(menu: &InteractiveMenu, text: &str) -> Option<Choice> {
        let mut buffer = Buffer::empty(Rect::new(0, 0, 60, 20));
        let (drawn, _, _) = menu.draw(
            &mut buffer,
            Rect::new(10, 0, 50, 20),
            UNIX_EPOCH,
            luned::keys::SingleKeyShortcuts::Enabled,
        );
        let at = drawn_at(&buffer, text).expect("drawn");
        assert!(
            drawn.boxed().is_some_and(|area| area.contains(at)),
            "{text:?} is in the box"
        );
        drawn.at(at).map(|hit| match hit {
            Hit::Menu(number, choice) if number == menu.number() => choice,
            hit => panic!("{hit:?} is not the menu's"),
        })
    }

    fn pressed(code: KeyCode) -> Choice {
        Choice::Key(KeyEvent::from(code))
    }

    #[test]
    fn a_click_on_an_entry_or_a_key_of_the_menu_presses_its_key() {
        let menu = InteractiveMenu::new(id(), view_row(), PICKED);
        assert_eq!(clicked(&menu, "Agent ▸"), Some(Choice::MenuEntry('c')));
        assert_eq!(clicked(&menu, " t  Terminal"), Some(Choice::MenuEntry('t')));
        assert_eq!(clicked(&menu, "<ESC>"), Some(pressed(KeyCode::Esc)));
        assert_eq!(clicked(&menu, "- Close"), Some(pressed(KeyCode::Esc)));
        assert_eq!(clicked(&menu, "Ask"), Some(Choice::MenuEntry('a')));
        assert_eq!(clicked(&menu, "─ lune"), None);

        let (menu, _) = stays(menu.key(&char('c'), luned::keys::SingleKeyShortcuts::Enabled));
        assert_eq!(clicked(&menu, "/tigerstyle"), Some(Choice::MenuEntry('t')));
        assert_eq!(
            clicked(&menu, "<BS> - Back"),
            Some(pressed(KeyCode::Backspace))
        );
    }

    #[test]
    fn a_click_on_a_close_asks_first_as_its_key_does() {
        let (menu, _) = stays(opened(view_row(), Some('t')));
        assert_eq!(clicked(&menu, "Close"), Some(Choice::MenuEntry('d')));
        let menu = planning(menu.key(&char('d'), luned::keys::SingleKeyShortcuts::Enabled));
        let busy = vec![(4, Doing::Busy)];
        let menu = planned_asks(menu.planned(Ok(plan(busy))));
        assert_eq!(clicked(&menu, "<y>"), Some(pressed(KeyCode::Char('y'))));
        assert_eq!(clicked(&menu, "Close the view?"), None);
    }

    fn pull_request() -> Link {
        Link::parse("https://github.com/cashubtc/cdk/pull/2736").expect("a link")
    }

    fn link() -> Work {
        Work::Link(pull_request())
    }

    fn pulling_on(row: Context, key: char) -> PullingMenu {
        let (menu, wants) = pulls(
            InteractiveMenu::pull(id(), row, link(), CLAUDE)
                .key(&char(key), luned::keys::SingleKeyShortcuts::Enabled),
        );
        let wanted = if key == 'r' {
            Wanted::AtHead
        } else {
            Wanted::AsItIs
        };
        assert_eq!(wants, PullWants::Pull(link(), wanted));
        assert!(menu.pulling());
        menu.into_pulling().ok().unwrap()
    }

    fn pulling(key: char) -> PullingMenu {
        pulling_on(view_row(), key)
    }

    fn here(ready: Ready) -> Found {
        Found {
            on: Machine::Local,
            ready,
        }
    }

    fn argv(words: Vec<String>) -> Argv {
        Argv::parse(words).expect("an agent's argv")
    }

    fn agent(words: Vec<String>) -> Opens {
        Opens::Command(argv(words))
    }

    #[test]
    fn the_menu_for_a_pull_request_has_a_key_for_a_worktree_and_one_for_a_review() {
        let menu = InteractiveMenu::pull(id(), view_row(), link(), CLAUDE);
        assert_eq!(
            text(
                &menu
                    .lines(
                        31,
                        12,
                        SpinnerFrame::REST,
                        luned::keys::SingleKeyShortcuts::Enabled
                    )
                    .0
            ),
            [
                "─ !2736 ──────── cashubtc/cdk ─",
                " r  Review",
                " s  Ship",
                " w  Worktree",
                " \u{ec82} claude  <TAB> another agent",
                " <ESC> - Close",
            ]
        );
        let (menu, wants) = stays(menu.key(&char('x'), luned::keys::SingleKeyShortcuts::Enabled));
        assert_eq!(wants, InteractiveWants::Nothing);
        let syncing = InteractiveMenu::pull(id(), view_row(), link(), CLAUDE);
        let (syncing, wants) =
            pulls(syncing.key(&char('r'), luned::keys::SingleKeyShortcuts::Enabled));
        assert_eq!(wants, PullWants::Pull(link(), Wanted::AtHead));
        assert_eq!(
            text(&syncing.lines(31, 9, SpinnerFrame::REST).0)[1],
            " ⠋ Syncing !2736…"
        );
        let (menu, wants) = pulls(menu.key(&char('w'), luned::keys::SingleKeyShortcuts::Enabled));
        assert_eq!(wants, PullWants::Pull(link(), Wanted::AsItIs));
        assert_eq!(
            text(&menu.lines(31, 9, SpinnerFrame::REST).0),
            [
                "─ !2736 ──────── cashubtc/cdk ─",
                " ⠋ Making a worktree of !2736…",
                " <ESC> - Close"
            ]
        );
        assert_eq!(
            text(&menu.lines(31, 9, SpinnerFrame::F3).0)[1],
            " ⠸ Making a worktree of !2736…"
        );
        assert!(menu.turning() && menu.pulling());
    }

    #[test]
    fn a_key_for_a_pull_request_opens_where_lune_found_it_goes() {
        let folder = "/w/cdk/feat-x".to_owned();
        let branch = Said::new("feat/x".to_owned());
        let ready = |at| {
            let (folder, branch) = (directory(&folder), branch.clone());
            let work = Readied::Link(pull_request());
            Ok(here(Ready {
                at,
                folder,
                branch,
                moved_off: false,
                head_sha: None,
                work,
            }))
        };
        let pr_page = pull_request().pull_page().unwrap();
        let (menu, wants) = pulled_opens(pulling('w').pulled(ready(At::Unopened), Watched::Shown));
        let (cwd, name) = (directory(&folder), "!2736".to_owned());
        assert_eq!(
            wants,
            MakingWants::Make {
                cwd: cwd.clone(),
                name: name.clone(),
                agent: None,
            }
        );
        assert_eq!(
            menu.context(),
            &Context::of_machine(Machine::Local, Origin::Sidebar),
            "no view is in it"
        );
        assert!(menu.opens_pulled());
        assert_eq!(
            text(&menu.lines(31, 9, SpinnerFrame::REST).0)[1],
            " ⠋ Opening !2736…"
        );
        assert!(menu.turning());

        let (menu, wants) = pulled_opens(pulling('r').pulled(ready(At::Unopened), Watched::Shown));
        assert_eq!(
            wants,
            MakingWants::MakeAndStartFlow {
                cwd,
                name,
                harness: FlowHarness::ClaudeCode,
                start: FlowStart::Review {
                    pr: Box::new(pr_page.clone()),
                    expected_head: None,
                    skills: None,
                },
            }
        );
        assert!(menu.opens_pulled());
        assert!(menu.turning());

        let there = || At::There(sidebar::TerminalPlace::new_in("cdk", 2, 1, 9));
        let place = Place::View(ViewPlace::new_in("cdk", 2, 1, 9));
        assert_eq!(
            pulled_closed(pulling('w').pulled(ready(there()), Watched::Shown)),
            Done::Go(Machine::Local, place.clone())
        );
        let done = pulled_closed(pulling('r').pulled(ready(there()), Watched::Shown));
        assert_eq!(
            done,
            Done::StartFlow {
                on: Machine::Local,
                worktree: WorktreeId::of(1).unwrap(),
                harness: FlowHarness::ClaudeCode,
                start: FlowStart::Review {
                    pr: Box::new(pr_page),
                    expected_head: None,
                    skills: None,
                },
                go: Some(place),
            }
        );
    }

    #[test]
    fn tab_in_the_menu_for_a_pull_request_starts_its_agent_in_the_other_harness() {
        let menu = InteractiveMenu::pull(id(), view_row(), link(), CLAUDE);
        let tab = KeyEvent::from(KeyCode::Tab);
        assert_eq!(
            menu.lines(
                31,
                9,
                SpinnerFrame::REST,
                luned::keys::SingleKeyShortcuts::Enabled
            )
            .1
            .at(Position::new(5, 4)),
            Some(&Choice::Key(tab))
        );
        let (menu, wants) = stays(menu.key(&tab, luned::keys::SingleKeyShortcuts::Enabled));
        assert_eq!(wants, InteractiveWants::Keep(Harness::Pi));
        assert_eq!(
            text(
                &menu
                    .lines(
                        31,
                        9,
                        SpinnerFrame::REST,
                        luned::keys::SingleKeyShortcuts::Enabled
                    )
                    .0
            )[4],
            " \u{f03ff} pi  <TAB> another agent"
        );
        let (menu, _) = pulls(menu.key(&char('r'), luned::keys::SingleKeyShortcuts::Enabled));
        let folder = "/w/cdk/feat-x".to_owned();
        let work = Readied::Link(pull_request());
        let branch = Said::new("feat/x".to_owned());
        let at = At::Unopened;
        let ready = Ready {
            at,
            folder: directory(&folder),
            branch,
            moved_off: false,
            head_sha: None,
            work,
        };
        let (_, wants) = pulled_opens(
            menu.into_pulling()
                .ok()
                .unwrap()
                .pulled(Ok(here(ready)), Watched::Shown),
        );
        let (cwd, name) = (directory(&folder), "!2736".to_owned());
        assert_eq!(
            wants,
            MakingWants::MakeAndStartFlow {
                cwd,
                name,
                harness: FlowHarness::Pi,
                start: FlowStart::Review {
                    pr: Box::new(pull_request().pull_page().unwrap()),
                    expected_head: None,
                    skills: None,
                },
            }
        );
    }

    #[test]
    fn the_menu_for_an_issue_has_a_key_for_a_worktree_and_one_to_tackle_it() {
        let link = Link::parse("https://github.com/cashubtc/cdk/issues/2736").expect("a link");
        let issue = Work::Link(link.clone());
        let menu = InteractiveMenu::pull(id(), view_row(), issue.clone(), CLAUDE);
        assert_eq!(
            text(
                &menu
                    .lines(
                        31,
                        12,
                        SpinnerFrame::REST,
                        luned::keys::SingleKeyShortcuts::Enabled
                    )
                    .0
            ),
            [
                "─ #2736 ──────── cashubtc/cdk ─",
                " t  Tackle",
                " s  Ship",
                " w  Worktree",
                " \u{ec82} claude  <TAB> another agent",
                " m  Model: default",
                " e  Effort: default",
                " p  Mode: default",
                " <ESC> - Close",
            ]
        );
        let (menu, wants) = stays(menu.key(&char('r'), luned::keys::SingleKeyShortcuts::Enabled));
        assert_eq!(wants, InteractiveWants::Nothing);
        let (menu, wants) = pulls(menu.key(&char('t'), luned::keys::SingleKeyShortcuts::Enabled));
        assert_eq!(wants, PullWants::Pull(issue, Wanted::AsItIs));
        let folder = "/w/cdk/issue-2736".to_owned();
        let ready = Ready {
            at: At::Unopened,
            folder: directory(&folder),
            branch: Said::new("issue-2736".to_owned()),
            moved_off: false,
            head_sha: None,
            work: Readied::Link(link),
        };
        let (_, wants) = pulled_opens(
            menu.into_pulling()
                .ok()
                .unwrap()
                .pulled(Ok(here(ready)), Watched::Shown),
        );
        let tackle = [
            "claude",
            "--",
            "Tackle https://github.com/cashubtc/cdk/issues/2736",
        ];
        let agent = Some(argv(tackle.map(str::to_owned).to_vec()));
        let (cwd, name) = (directory(&folder), "#2736".to_owned());
        assert_eq!(wants, MakingWants::Make { cwd, name, agent });

        for (harness, expected) in [
            (
                Harness::Antigravity,
                vec![
                    "agy",
                    "-i",
                    "Tackle https://github.com/cashubtc/cdk/issues/2736",
                ],
            ),
            (
                Harness::Codex,
                vec![
                    "codex",
                    "--",
                    "Tackle https://github.com/cashubtc/cdk/issues/2736",
                ],
            ),
            (
                Harness::Pi,
                vec![
                    "pi",
                    "--",
                    "Tackle https://github.com/cashubtc/cdk/issues/2736",
                ],
            ),
        ] {
            let link = Link::parse("https://github.com/cashubtc/cdk/issues/2736").expect("a link");
            let ready = Ready {
                at: At::Unopened,
                folder: directory(&folder),
                branch: Said::new("issue-2736".to_owned()),
                moved_off: false,
                head_sha: None,
                work: Readied::Link(link.clone()),
            };
            let (menu, _) = pulls(
                InteractiveMenu::pull(id(), view_row(), Work::Link(link), harness)
                    .key(&char('t'), luned::keys::SingleKeyShortcuts::Enabled),
            );
            let (_, wants) = pulled_opens(
                menu.into_pulling()
                    .ok()
                    .unwrap()
                    .pulled(Ok(here(ready)), Watched::Shown),
            );
            assert_eq!(
                wants,
                MakingWants::Make {
                    cwd: directory(&folder),
                    name: "#2736".to_owned(),
                    agent: Some(argv(expected.into_iter().map(str::to_owned).collect())),
                },
                "{harness:?}"
            );
        }
    }

    #[test]
    fn t_on_a_worktree_that_moved_off_stays_open_saying_why_and_w_goes_on_from_there() {
        let link = Link::parse("https://github.com/cashubtc/cdk/issues/2736").expect("a link");
        let issue = Work::Link(link.clone());
        let (menu, _) = pulls(
            InteractiveMenu::pull(id(), view_row(), issue.clone(), CLAUDE)
                .key(&char('t'), luned::keys::SingleKeyShortcuts::Enabled),
        );
        let ready = Ready {
            at: At::Unopened,
            folder: directory("/w/cdk/issue-2736"),
            branch: Said::new("dev-docs".to_owned()),
            moved_off: true,
            head_sha: None,
            work: Readied::Link(link),
        };
        let menu = pulled_asks(
            menu.into_pulling()
                .ok()
                .unwrap()
                .pulled(Ok(here(ready)), Watched::Shown),
        );
        let refused = [
            "─ #2736 ──────── cashubtc/cdk ─",
            " t  Tackle",
            " s  Ship",
            " w  Worktree",
            " \u{ec82} claude  <TAB> another agent",
            " m  Model: default",
            " e  Effort: default",
            " p  Mode: default",
            " /w/cdk/issue-2736 is on",
            " dev-docs, not issue-2736, so",
            " no agent starts there; w",
            " opens it",
            " <ESC> - Close",
        ];
        let (lines, spots, _, _) = menu.lines(
            31,
            14,
            SpinnerFrame::REST,
            luned::keys::SingleKeyShortcuts::Enabled,
        );
        assert_eq!(text(&lines), refused);
        assert_eq!(
            spots.at(Position::new(4, 3)),
            Some(&Choice::Pull(Pull::Worktree))
        );

        let (menu, wants) = stays(menu.key(&char('x'), luned::keys::SingleKeyShortcuts::Enabled));
        assert_eq!(wants, InteractiveWants::Nothing);
        assert_eq!(
            text(
                &menu
                    .lines(
                        31,
                        14,
                        SpinnerFrame::REST,
                        luned::keys::SingleKeyShortcuts::Enabled
                    )
                    .0
            ),
            refused
        );

        let (menu, wants) = pulls(menu.key(&char('w'), luned::keys::SingleKeyShortcuts::Enabled));
        assert_eq!(wants, PullWants::Pull(issue, Wanted::AsItIs));
        assert!(menu.pulling());
    }

    #[test]
    fn r_on_a_pull_request_s_worktree_that_moved_off_stays_open_saying_why_and_w_notes_it() {
        let ready = Ready {
            at: At::Unopened,
            folder: directory("/w/cdk/feat"),
            branch: Said::new("stacked".to_owned()),
            moved_off: true,
            head_sha: None,
            work: Readied::Link(pull_request()),
        };
        let menu = pulled_asks(pulling('r').pulled(Ok(here(ready.clone())), Watched::Shown));
        assert_eq!(
            text(
                &menu
                    .lines(
                        31,
                        15,
                        SpinnerFrame::REST,
                        luned::keys::SingleKeyShortcuts::Enabled
                    )
                    .0
            ),
            [
                "─ !2736 ──────── cashubtc/cdk ─",
                " r  Review",
                " s  Ship",
                " w  Worktree",
                " \u{ec82} claude  <TAB> another agent",
                " /w/cdk/feat is on stacked,",
                " not the pull request's head",
                " branch, so no agent starts",
                " there; w opens it",
                " <ESC> - Close",
            ]
        );

        let (menu, wants) = pulls(menu.key(&char('w'), luned::keys::SingleKeyShortcuts::Enabled));
        assert_eq!(wants, PullWants::Pull(link(), Wanted::AsItIs));
        let menu = menu.into_pulling().ok().unwrap();
        let found = Ok(here(ready));
        let note = "!2736's worktree is on stacked, not the pull request's head branch";
        assert_eq!(menu.off_branch(&found).as_deref(), Some(note));
        let (_, wants) = pulled_opens(menu.pulled(found, Watched::Shown));
        let (cwd, name) = (directory("/w/cdk/feat"), "!2736".to_owned());
        assert_eq!(
            wants,
            MakingWants::Make {
                cwd,
                name,
                agent: None
            }
        );
    }

    #[test]
    fn s_ships_on_the_agent_picked_and_one_that_runs_no_ship_is_refused_before_a_worktree_is_made()
    {
        let ready = |at| Ready {
            at,
            folder: directory("/w/cdk/feat"),
            branch: None,
            moved_off: false,
            head_sha: None,
            work: Readied::Link(pull_request()),
        };
        let shipping = |agent| InteractiveMenu::pull(id(), view_row(), link(), agent);
        let (menu, wants) =
            pulls(shipping(Harness::Pi).key(&char('s'), luned::keys::SingleKeyShortcuts::Enabled));
        assert_eq!(wants, PullWants::Pull(link(), Wanted::AsItIs));
        let (_, wants) = pulled_opens(
            menu.into_pulling()
                .ok()
                .unwrap()
                .pulled(Ok(here(ready(At::Unopened))), Watched::Shown),
        );
        assert_eq!(
            wants,
            MakingWants::MakeAndStartFlow {
                cwd: directory("/w/cdk/feat"),
                name: "!2736".to_owned(),
                harness: FlowHarness::Pi,
                start: FlowStart::Ship {
                    mode: FlowMode::Unattended,
                    prompt: None,
                    skills: ShipReviewSkills::Default,
                    terms: Box::default(),
                },
            }
        );
        let (menu, _) =
            pulls(shipping(Harness::Pi).key(&char('s'), luned::keys::SingleKeyShortcuts::Enabled));
        let there = At::There(sidebar::TerminalPlace::new_in("cdk", 2, 1, 9));
        let done = pulled_closed(
            menu.into_pulling()
                .ok()
                .unwrap()
                .pulled(Ok(here(ready(there))), Watched::Shown),
        );
        let Done::StartFlow { harness, go, .. } = done else {
            panic!("a worktree that is open ships where it is: {done:?}");
        };
        assert_eq!(harness, FlowHarness::Pi);
        assert_eq!(go, Some(Place::View(ViewPlace::new_in("cdk", 2, 1, 9))));
        let (menu, _) =
            pulls(shipping(Harness::Pi).key(&char('s'), luned::keys::SingleKeyShortcuts::Enabled));
        let there = At::There(sidebar::TerminalPlace::new_in("cdk", 2, 1, 9));
        let (_, wants) = pulled_opens(
            menu.into_pulling()
                .ok()
                .unwrap()
                .pulled(Ok(here(ready(there))), Watched::Behind),
        );
        assert!(
            matches!(wants, MakingWants::MakeAndStartFlow { .. }),
            "a worktree open behind another view ships through luned: {wants:?}"
        );

        for flow_key in ['s', 'r'] {
            let (menu, _) = pulls(
                shipping(Harness::Codex)
                    .key(&char(flow_key), luned::keys::SingleKeyShortcuts::Enabled),
            );
            assert!(menu.pulling(), "Codex pulls and starts flow ({flow_key})");
        }
        let (menu, _) = pulls(
            shipping(Harness::Codex).key(&char('w'), luned::keys::SingleKeyShortcuts::Enabled),
        );
        assert!(menu.pulling(), "w asks no flow of Codex");
    }

    #[test]
    fn the_menu_for_a_file_has_a_key_for_a_worktree_and_one_to_tackle_it() {
        let file = || {
            let from = Dir::parse("/w/cdk/main").unwrap();
            Work::parse("docs/plans/sync-rework.md\n", Some(from)).unwrap()
        };
        let menu = InteractiveMenu::pull(id(), view_row(), file(), CLAUDE);
        assert_eq!(
            text(
                &menu
                    .lines(
                        38,
                        12,
                        SpinnerFrame::REST,
                        luned::keys::SingleKeyShortcuts::Enabled
                    )
                    .0
            ),
            [
                "─ sync-rework ─ plans/sync-rework.md ─",
                " t  Tackle",
                " s  Ship",
                " w  Worktree",
                " \u{ec82} claude  <TAB> another agent",
                " m  Model: default",
                " e  Effort: default",
                " p  Mode: default",
                " <ESC> - Close",
            ]
        );
        let (menu, wants) = stays(menu.key(&char('r'), luned::keys::SingleKeyShortcuts::Enabled));
        assert_eq!(wants, InteractiveWants::Nothing);
        let (menu, wants) = pulls(menu.key(&char('t'), luned::keys::SingleKeyShortcuts::Enabled));
        assert_eq!(wants, PullWants::Pull(file(), Wanted::AsItIs));
        assert_eq!(
            text(&menu.lines(38, 9, SpinnerFrame::REST).0)[1],
            " ⠋ Making a worktree of sync-rework…"
        );
        let (folder, real) = (
            "/w/cdk/md-sync-rework",
            "/w/cdk/main/docs/plans/sync-rework.md",
        );
        let ready = || Ready {
            at: At::Unopened,
            folder: directory(folder),
            branch: Said::new("md-sync-rework".to_owned()),
            moved_off: false,
            head_sha: None,
            work: Readied::File {
                real: real.to_owned(),
            },
        };
        let (_, wants) = pulled_opens(
            menu.into_pulling()
                .ok()
                .unwrap()
                .pulled(Ok(here(ready())), Watched::Shown),
        );
        let command = [
            "claude",
            "--",
            "Tackle /w/cdk/main/docs/plans/sync-rework.md",
        ]
        .map(str::to_owned)
        .to_vec();
        let made = |agent| {
            let (cwd, name) = (directory(folder), "sync-rework".to_owned());
            MakingWants::Make { cwd, name, agent }
        };
        assert_eq!(wants, made(Some(argv(command))));

        for (harness, expected) in [
            (
                Harness::Antigravity,
                vec!["agy", "-i", "Tackle /w/cdk/main/docs/plans/sync-rework.md"],
            ),
            (
                Harness::Codex,
                vec![
                    "codex",
                    "--",
                    "Tackle /w/cdk/main/docs/plans/sync-rework.md",
                ],
            ),
            (
                Harness::Pi,
                vec!["pi", "--", "Tackle /w/cdk/main/docs/plans/sync-rework.md"],
            ),
        ] {
            let (menu, _) = pulls(
                InteractiveMenu::pull(id(), view_row(), file(), harness)
                    .key(&char('t'), luned::keys::SingleKeyShortcuts::Enabled),
            );
            let (_, wants) = pulled_opens(
                menu.into_pulling()
                    .ok()
                    .unwrap()
                    .pulled(Ok(here(ready())), Watched::Shown),
            );
            assert_eq!(
                wants,
                made(Some(argv(
                    expected.into_iter().map(str::to_owned).collect()
                ))),
                "{harness:?}"
            );
        }

        let pressed = |key: char| {
            pulls(
                InteractiveMenu::pull(id(), view_row(), file(), CLAUDE)
                    .key(&char(key), luned::keys::SingleKeyShortcuts::Enabled),
            )
            .0
            .into_pulling()
            .ok()
            .unwrap()
        };
        let (_, wants) = pulled_opens(pressed('w').pulled(Ok(here(ready())), Watched::Shown));
        assert_eq!(wants, made(None));

        assert_eq!(
            pulled_closed(pressed('w').pulled(Err("no such file".to_owned()), Watched::Shown)),
            Done::Wrong("menu: docs/plans/sync-rework.md: no such file".to_owned())
        );

        let bell = Readied::File {
            real: "/w/cdk/main/\u{7}.md".to_owned(),
        };
        let bell = Ready {
            work: bell,
            ..ready()
        };
        assert_eq!(
            pulled_closed(pressed('t').pulled(Ok(here(bell)), Watched::Shown)),
            Done::Wrong(
                "menu: docs/plans/sync-rework.md: a command line holds a control character"
                    .to_owned()
            )
        );
    }

    #[test]
    fn the_keys_for_a_link_pasted_on_another_machine_s_row_open_there() {
        let vps = || Machine::Remote("me@vps".parse().unwrap());
        let ready = |at| {
            let work = Readied::Link(pull_request());
            let folder = directory("/w/cdk/feat-x");
            let ready = Ready {
                at,
                folder,
                branch: None,
                moved_off: false,
                head_sha: None,
                work,
            };
            Ok(Found { on: vps(), ready })
        };
        let row = || view_context_of(vps(), row());
        let place = Place::View(ViewPlace::new_in("cdk", 2, 1, 9));
        let there = ready(At::There(sidebar::TerminalPlace::new_in("cdk", 2, 1, 9)));
        assert_eq!(
            pulled_closed(pulling_on(row(), 'w').pulled(there, Watched::Shown)),
            Done::Go(vps(), place)
        );
        for asked in [row(), Context::of_machine(vps(), Origin::Sidebar)] {
            let (menu, wants) =
                pulled_opens(pulling_on(asked, 'w').pulled(ready(At::Unopened), Watched::Shown));
            assert!(matches!(wants, MakingWants::Make { .. }), "{wants:?}");
            assert_eq!(
                menu.context(),
                &Context::of_machine(vps(), Origin::Sidebar),
                "the machine that found it"
            );
        }
    }

    #[test]
    fn what_a_key_found_on_another_machine_opens_there_from_any_row() {
        let vps = || Machine::Remote("me@vps".parse().unwrap());
        let found = |at| {
            let work = Readied::Link(pull_request());
            let folder = directory("/w/cdk/feat-x");
            let ready = Ready {
                at,
                folder,
                branch: None,
                moved_off: false,
                head_sha: None,
                work,
            };
            Ok(Found { on: vps(), ready })
        };
        let rows = [session_row(), view_row(), local_header()];
        for row in rows {
            let place = Place::View(ViewPlace::new_in("cdk", 2, 1, 9));
            let at = At::There(sidebar::TerminalPlace::new_in("cdk", 2, 1, 9));
            let done =
                pulled_closed(pulling_on(row.clone(), 'r').pulled(found(at), Watched::Shown));
            assert!(matches!(
                done,
                Done::StartFlow {
                    on,
                    start: FlowStart::Review { .. },
                    go: Some(ref went),
                    ..
                } if on == vps() && *went == place
            ));

            let at = At::There(sidebar::TerminalPlace::new_in("cdk", 2, 1, 9));
            let goes = pulling_on(row.clone(), 'w').pulled(found(at), Watched::Shown);
            assert_eq!(pulled_closed(goes), Done::Go(vps(), place.clone()));

            let at = At::There(sidebar::TerminalPlace::new_in("cdk", 2, 1, 9));
            let behind = pulling_on(row.clone(), 'r').pulled(found(at), Watched::Behind);
            let (_, wants) = pulled_opens(behind);
            assert!(
                matches!(
                    wants,
                    MakingWants::MakeAndStartFlow {
                        start: FlowStart::Review { .. },
                        ..
                    }
                ),
                "a review behind another view starts through luned: {wants:?}"
            );
            let at = At::There(sidebar::TerminalPlace::new_in("cdk", 2, 1, 9));
            let goes = pulling_on(row.clone(), 'w').pulled(found(at), Watched::Behind);
            assert_eq!(pulled_closed(goes), Done::Go(vps(), place));

            let (menu, wants) =
                pulled_opens(pulling_on(row, 'r').pulled(found(At::Unopened), Watched::Shown));
            assert!(
                matches!(
                    wants,
                    MakingWants::MakeAndStartFlow {
                        start: FlowStart::Review { .. },
                        ..
                    }
                ),
                "{wants:?}"
            );
            assert_eq!(menu.context(), &Context::of_machine(vps(), Origin::Sidebar));
        }
    }

    #[test]
    fn ship_menu_offers_start_when_idle_and_contextual_controls_when_active() {
        let (menu, _) = stays(opened(worktree_on(Machine::Local), Some('s')));
        assert_eq!(
            text(
                &menu
                    .lines(
                        40,
                        12,
                        SpinnerFrame::REST,
                        luned::keys::SingleKeyShortcuts::Enabled
                    )
                    .0
            ),
            [
                "─ Ship ───────────────────── lune/main ─",
                " l  From link…",
                " a  PR (auto)",
                " i  PR (interactive)",
                " H  PR (held)…",
                " p  Prompt (auto)…",
                " w  Prompt (interactive)…",
                " \u{ec82} claude  <TAB> another agent",
                " <BS> - Back, <ESC> - Close",
            ]
        );
        assert_eq!(
            closed(menu.key(&char('a'), luned::keys::SingleKeyShortcuts::Enabled)),
            Done::StartFlow {
                on: Machine::Local,
                worktree: worktree(),
                harness: FlowHarness::ClaudeCode,
                start: FlowStart::Ship {
                    mode: FlowMode::Unattended,
                    prompt: None,
                    skills: ShipReviewSkills::Default,
                    terms: Box::default(),
                },
                go: None,
            }
        );
        let on_codex = Picked::ByYou(Harness::Codex);
        let (menu, _) = stays(open_menu(worktree_on(Machine::Local), Some('s'), on_codex));
        assert_eq!(
            closed(menu.key(&char('a'), luned::keys::SingleKeyShortcuts::Enabled)),
            Done::StartFlow {
                on: Machine::Local,
                worktree: worktree(),
                harness: FlowHarness::Codex,
                start: FlowStart::Ship {
                    mode: FlowMode::Unattended,
                    prompt: None,
                    skills: ShipReviewSkills::Default,
                    terms: Box::default(),
                },
                go: None,
            },
            "Codex starts a ship flow directly from the menu"
        );

        let label = |text: &str| lune_domain::flows::FlowLabel::parse("label", text).unwrap();
        let paused_flow = FlowRow {
            harness_reason: None,
            stage_kind: None,
            place: None,
            label: None,
            title: None,
            harness: Some(lune_domain::agent::Harness::ClaudeCode),
            harness_next: None,
            flow_name: label("default"),
            mode: FlowMode::Unattended,
            step: StepAt::of(2, 4).unwrap(),
            stage_label: label("illegal-states"),
            stage_skills: Some(lune_domain::flows::ReviewSkills::single(
                lune_domain::flows::SkillName::parse("make-illegal-states-unrepresentable")
                    .unwrap(),
            )),
            badge: "paused".to_owned(),
            status: lune_domain::flows::FlowStatus::Paused {
                reason: lune_domain::flows::PauseReason::DirtyTree,
                taken_over: false,
                notice_dismissed: false,
            },
            detail: Some("uncommitted files".to_owned()),
            awaiting_idle: None,
            limit_resets_at: None,
            active_view: None,
            resume_session: Some(lune_domain::flows::SessionId::parse("sess-1").unwrap()),
            controls: vec![
                FlowControl::Resume,
                FlowControl::TakeOver,
                FlowControl::DismissNotice,
                FlowControl::Abort,
            ],
            step_limits: None,
            landing: false,
            overnight: false,
            since: None,
            pending_land_hold: None,
            land_hold_editable: true,
            up_next: None,
            start_after: None,
            land_after: None,
        };
        let mut wt_row = worktree_row_data();
        wt_row.flow = Some(Box::new(paused_flow));
        let paused_target = Context::of_worktree(
            Machine::Local,
            directory("/w/lune"),
            wt_row,
            Origin::Sidebar,
        );
        let (menu, _) = stays(opened(paused_target.clone(), Some('s')));
        assert_eq!(
            text(
                &menu
                    .lines(
                        40,
                        12,
                        SpinnerFrame::REST,
                        luned::keys::SingleKeyShortcuts::Enabled
                    )
                    .0
            ),
            [
                "─ Ship ───────────────────── lune/main ─",
                " l  From link…",
                " m  Hold before land…",
                " L  Land after…",
                " o  Take over",
                " r  Resume",
                " R  Resume with harness…",
                " d  Dismiss notice",
                " x  Abort",
                " \u{ec82} claude  <TAB> another agent",
                " <BS> - Back, <ESC> - Close",
            ]
        );
        assert_eq!(
            closed(menu.key(&char('o'), luned::keys::SingleKeyShortcuts::Enabled)),
            Done::ControlFlow {
                on: Machine::Local,
                worktree: worktree(),
                control: FlowControl::TakeOver,
                harness: None,
            }
        );
        let (menu, _) = stays(opened(paused_target, Some('s')));
        assert_eq!(
            closed(menu.key(&char('d'), luned::keys::SingleKeyShortcuts::Enabled)),
            Done::ControlFlow {
                on: Machine::Local,
                worktree: worktree(),
                control: FlowControl::DismissNotice,
                harness: None,
            }
        );

        let mut settling_wt = worktree_row_data();
        settling_wt.flow = Some(Box::new(FlowRow {
            harness_reason: None,
            stage_kind: None,
            place: None,
            label: None,
            title: None,
            harness: Some(lune_domain::agent::Harness::ClaudeCode),
            harness_next: None,
            flow_name: label("default"),
            mode: FlowMode::Unattended,
            step: StepAt::of(2, 4).unwrap(),
            stage_label: label("implement"),
            stage_skills: None,
            badge: "paused".to_owned(),
            status: lune_domain::flows::FlowStatus::Paused {
                reason: lune_domain::flows::PauseReason::UserPaused,
                taken_over: false,
                notice_dismissed: false,
            },
            detail: Some("paused by user".to_owned()),
            awaiting_idle: Some("current step is still ending".to_owned()),
            limit_resets_at: None,
            active_view: None,
            resume_session: None,
            controls: vec![FlowControl::DismissNotice, FlowControl::Abort],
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
        let settling_target = Context::of_worktree(
            Machine::Local,
            directory("/w/lune"),
            settling_wt,
            Origin::Sidebar,
        );
        let (menu, _) = stays(opened(settling_target, Some('s')));
        let (lines, spots, _, _) = menu.lines(
            56,
            12,
            SpinnerFrame::REST,
            luned::keys::SingleKeyShortcuts::Enabled,
        );
        let rendered = text(&lines);
        assert!(
            rendered
                .iter()
                .any(|line| line.contains("Recovery unavailable: current step is still ending")),
            "{rendered:?}"
        );
        let note_line = rendered
            .iter()
            .position(|line| line.contains("Recovery unavailable:"))
            .unwrap();
        assert!(
            spots
                .at(Position::new(2, u16::try_from(note_line).unwrap()))
                .is_none(),
            "wait note is not clickable"
        );
        let (menu, _) = stays(menu.key(&char('r'), luned::keys::SingleKeyShortcuts::Enabled));
        assert_eq!(
            closed(menu.key(&char('x'), luned::keys::SingleKeyShortcuts::Enabled)),
            Done::ControlFlow {
                on: Machine::Local,
                worktree: worktree(),
                control: FlowControl::Abort,
                harness: None,
            }
        );
    }

    #[test]
    fn flow_pause_is_labeled_cancel_auto_resume_only_for_agent_quota_wait() {
        let label = |text: &str| lune_domain::flows::FlowLabel::parse("label", text).unwrap();
        let context_for = |status| {
            let mut wt_row = worktree_row_data();
            wt_row.flow = Some(Box::new(FlowRow {
                harness_reason: None,
                stage_kind: None,
                place: None,
                label: None,
                title: None,
                harness: Some(lune_domain::agent::Harness::ClaudeCode),
                harness_next: None,
                flow_name: label("default"),
                mode: FlowMode::Unattended,
                step: StepAt::of(2, 4).unwrap(),
                stage_label: label("implement"),
                stage_skills: None,
                badge: "agent quota limit".to_owned(),
                status,
                detail: None,
                awaiting_idle: None,
                limit_resets_at: None,
                active_view: None,
                resume_session: None,
                controls: vec![FlowControl::Pause, FlowControl::Abort],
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
            Context::of_worktree(
                Machine::Local,
                directory("/w/lune"),
                wt_row,
                Origin::Sidebar,
            )
        };
        let quota_ctx = context_for(lune_domain::flows::FlowStatus::Paused {
            reason: lune_domain::flows::PauseReason::AgentQuotaLimited,
            taken_over: false,
            notice_dismissed: false,
        });
        assert_eq!(
            quota_ctx.action_label(Action::FlowPause),
            "Cancel auto-resume"
        );
        let running_ctx = context_for(lune_domain::flows::FlowStatus::Running);
        assert_eq!(running_ctx.action_label(Action::FlowPause), "Pause");
        let queued_ctx = context_for(lune_domain::flows::FlowStatus::Queued);
        assert_eq!(queued_ctx.action_label(Action::FlowPause), "Pause");
    }

    #[test]
    fn flow_advance_is_labeled_release_hold_only_for_held_flows_and_hold_actions_wire_cleanly() {
        let label = |text: &str| lune_domain::flows::FlowLabel::parse("label", text).unwrap();
        let context_for = |status: lune_domain::flows::FlowStatus,
                           pending_land_hold: Option<&str>| {
            let editable = matches!(
                status,
                lune_domain::flows::FlowStatus::Held { .. }
                    | lune_domain::flows::FlowStatus::Running
            );
            let mut wt_row = worktree_row_data();
            wt_row.flow = Some(Box::new(FlowRow {
                harness_reason: None,
                stage_kind: None,
                place: None,
                label: None,
                title: None,
                harness: Some(lune_domain::agent::Harness::ClaudeCode),
                harness_next: None,
                flow_name: label("default"),
                mode: FlowMode::Unattended,
                step: StepAt::of(4, 4).unwrap(),
                stage_label: label("land"),
                stage_skills: None,
                badge: "held".to_owned(),
                status,
                detail: Some("wait for QA".to_owned()),
                awaiting_idle: None,
                limit_resets_at: None,
                active_view: None,
                resume_session: None,
                controls: vec![FlowControl::Advance, FlowControl::Abort],
                step_limits: None,
                landing: false,
                overnight: false,
                since: None,
                pending_land_hold: pending_land_hold.map(str::to_owned),
                land_hold_editable: editable,
                up_next: None,
                start_after: None,
                land_after: None,
            }));
            Context::of_worktree(
                Machine::Local,
                directory("/w/lune"),
                wt_row,
                Origin::Sidebar,
            )
        };

        let held_ctx = context_for(
            lune_domain::flows::FlowStatus::Held {
                notice_dismissed: false,
            },
            None,
        );
        assert_eq!(held_ctx.action_label(Action::FlowAdvance), "Release hold");
        assert_eq!(
            held_ctx.action_label(Action::FlowSetHold),
            "Edit land hold…"
        );
        assert!(held_ctx.offer(Action::FlowClearHold).is_none());

        let waiting_ctx = context_for(lune_domain::flows::FlowStatus::WaitingInteractive, None);
        assert_eq!(waiting_ctx.action_label(Action::FlowAdvance), "Advance");

        let confirm_ctx = context_for(lune_domain::flows::FlowStatus::ConfirmMerge, None);
        assert_eq!(confirm_ctx.action_label(Action::FlowAdvance), "Advance");
        assert!(confirm_ctx.offer(Action::FlowSetHold).is_none());

        let unheld = context_for(lune_domain::flows::FlowStatus::Running, None);
        assert_eq!(
            unheld.action_label(Action::FlowSetHold),
            "Hold before land…"
        );
        let running_with_hold =
            context_for(lune_domain::flows::FlowStatus::Running, Some("wait for QA"));
        assert_eq!(
            running_with_hold.action_label(Action::FlowSetHold),
            "Edit land hold…"
        );
        assert!(running_with_hold.offer(Action::FlowClearHold).is_some());

        let (menu, _) = stays(opened(running_with_hold, Some('s')));
        assert_eq!(
            closed(menu.key(&char('c'), luned::keys::SingleKeyShortcuts::Enabled)),
            Done::SetFlowHold {
                on: Machine::Local,
                worktree: worktree(),
                change: Box::new(HoldChange::Land(None)),
            }
        );
    }

    #[test]
    fn a_waiting_flow_moves_up_and_picks_what_it_starts_after() {
        let label = |text: &str| lune_domain::flows::FlowLabel::parse("label", text).unwrap();
        let other = WorktreeId::of(77).unwrap();
        let context_for = |up_next: Option<u32>, start_after: Option<&str>| {
            let queued = up_next.is_some();
            let mut wt_row = worktree_row_data();
            wt_row.flow = Some(Box::new(FlowRow {
                harness_reason: None,
                stage_kind: None,
                place: None,
                label: None,
                title: None,
                harness: Some(lune_domain::agent::Harness::ClaudeCode),
                harness_next: None,
                flow_name: label("ship"),
                mode: FlowMode::Unattended,
                step: StepAt::of(1, 4).unwrap(),
                stage_label: label("implement"),
                stage_skills: None,
                badge: "1/4 implement".to_owned(),
                status: if queued {
                    lune_domain::flows::FlowStatus::Queued
                } else {
                    lune_domain::flows::FlowStatus::Running
                },
                detail: None,
                awaiting_idle: None,
                limit_resets_at: None,
                active_view: None,
                resume_session: None,
                controls: vec![FlowControl::Pause, FlowControl::Abort],
                step_limits: None,
                landing: false,
                overnight: false,
                since: None,
                pending_land_hold: None,
                land_hold_editable: true,
                up_next: up_next.and_then(NonZeroU32::new),
                start_after: start_after.map(|target| lune_domain::flows::DependencySummary {
                    target: target.to_owned(),
                    worktree: Some(other),
                    pull: None,
                }),
                land_after: None,
            }));
            let flow = |worktree, title: &str| ActiveFlow {
                worktree,
                title: title.to_owned(),
                place: "lune · there".to_owned(),
            };
            Context::of_worktree(
                Machine::Local,
                directory("/w/lune"),
                wt_row,
                Origin::Sidebar,
            )
            .with_active_flows(vec![
                flow(worktree(), "This one"),
                flow(other, "Split the tests check"),
            ])
        };
        let set = |change| Done::SetFlowHold {
            on: Machine::Local,
            worktree: worktree(),
            change: Box::new(change),
        };
        let after_other = || lune_domain::flows::AskedDependency::Worktree(other);

        let first = context_for(Some(1), None);
        assert!(!first.fits(Action::FlowStartNext), "it is first already");
        assert!(first.fits(Action::FlowStartAfter));
        assert!(!first.fits(Action::FlowClearStartAfter));
        let running = context_for(None, None);
        assert!(!running.fits(Action::FlowStartNext));
        assert!(!running.fits(Action::FlowStartAfter));
        assert!(running.fits(Action::FlowLandAfter));

        let second = || stays(opened(context_for(Some(2), Some("#7")), Some('s'))).0;
        assert_eq!(
            closed(second().key(&char('f'), luned::keys::SingleKeyShortcuts::Enabled)),
            Done::MoveFlow {
                on: Machine::Local,
                asked: FlowMove {
                    worktree: worktree(),
                    to: MoveTo::First,
                },
            }
        );
        assert_eq!(
            closed(second().key(&char('C'), luned::keys::SingleKeyShortcuts::Enabled)),
            set(HoldChange::Start(None))
        );

        let (picker, _) = stays(second().key(&char('A'), luned::keys::SingleKeyShortcuts::Enabled));
        let (lines, spots, _, _) = picker.lines(
            56,
            12,
            SpinnerFrame::REST,
            luned::keys::SingleKeyShortcuts::Enabled,
        );
        let shown = text(&lines);
        let at = shown
            .iter()
            .position(|line| line.contains("Split the tests check"))
            .unwrap_or_else(|| panic!("{shown:?}"));
        assert!(!shown.iter().any(|line| line.contains("This one")));
        let at = Position::new(3, u16::try_from(at).unwrap());
        assert_eq!(spots.at(at), Some(&Choice::Flow(other)));
        assert_eq!(
            closed(picker.key(
                &KeyEvent::from(KeyCode::Enter),
                luned::keys::SingleKeyShortcuts::Enabled
            )),
            set(HoldChange::Start(Some(after_other())))
        );

        let (mut lands, _) = stays(opened(running, Some('s')));
        (lands, _) = stays(lands.key(&char('L'), luned::keys::SingleKeyShortcuts::Enabled));
        assert!(lands.paste("#1602"));
        assert_eq!(
            closed(lands.key(
                &KeyEvent::from(KeyCode::Enter),
                luned::keys::SingleKeyShortcuts::Enabled
            )),
            set(HoldChange::Land(Some(StartLandHold::After(
                lune_domain::flows::AskedDependency::PrNumber(NonZeroU32::new(1602).unwrap())
            ))))
        );

        let (mut nothing, _) =
            stays(second().key(&char('A'), luned::keys::SingleKeyShortcuts::Enabled));
        assert!(nothing.paste("no such flow"));
        let (nothing, _) = stays(nothing.key(
            &KeyEvent::from(KeyCode::Enter),
            luned::keys::SingleKeyShortcuts::Enabled,
        ));
        let shown = text(
            &nothing
                .lines(
                    56,
                    12,
                    SpinnerFrame::REST,
                    luned::keys::SingleKeyShortcuts::Enabled,
                )
                .0,
        )
        .join(" ");
        assert!(shown.contains("no active flow matches"), "{shown}");
    }

    #[test]
    fn editing_an_existing_hold_names_it_in_the_prompt_hint() {
        let label = |text: &str| lune_domain::flows::FlowLabel::parse("label", text).unwrap();
        let make_ctx = |status, detail: Option<&str>, pending: Option<&str>| {
            let mut wt_row = worktree_row_data();
            wt_row.flow = Some(Box::new(FlowRow {
                harness_reason: None,
                stage_kind: None,
                place: None,
                label: None,
                title: None,
                harness: Some(lune_domain::agent::Harness::ClaudeCode),
                harness_next: None,
                flow_name: label("ship"),
                mode: FlowMode::Unattended,
                step: StepAt::of(2, 3).unwrap(),
                stage_label: label("review"),
                stage_skills: None,
                badge: "2/3 review".to_owned(),
                status,
                detail: detail.map(str::to_owned),
                awaiting_idle: None,
                limit_resets_at: None,
                active_view: None,
                resume_session: None,
                controls: vec![FlowControl::Pause, FlowControl::Abort],
                step_limits: None,
                landing: false,
                overnight: false,
                since: None,
                pending_land_hold: pending.map(str::to_owned),
                land_hold_editable: true,
                up_next: None,
                start_after: None,
                land_after: None,
            }));
            Context::of_worktree(
                Machine::Local,
                directory("/w/lune"),
                wt_row,
                Origin::Sidebar,
            )
        };

        let pending_ctx = make_ctx(
            lune_domain::flows::FlowStatus::Running,
            None,
            Some("wait for QA"),
        );
        let (menu, _) = stays(opened(pending_ctx, Some('s')));
        let (prompt, _) = stays(menu.key(&char('m'), luned::keys::SingleKeyShortcuts::Enabled));
        let shown = text(
            &prompt
                .lines(
                    80,
                    12,
                    SpinnerFrame::REST,
                    luned::keys::SingleKeyShortcuts::Enabled,
                )
                .0,
        )
        .join("\n");
        assert!(
            shown.contains("replaces current hold: wait for QA"),
            "{shown}"
        );

        let held_ctx = make_ctx(
            lune_domain::flows::FlowStatus::Held {
                notice_dismissed: false,
            },
            Some("lands after #42"),
            Some("lands after #42"),
        );
        let (menu, _) = stays(opened(held_ctx, Some('s')));
        let (prompt, _) = stays(menu.key(&char('m'), luned::keys::SingleKeyShortcuts::Enabled));
        let shown = text(
            &prompt
                .lines(
                    80,
                    12,
                    SpinnerFrame::REST,
                    luned::keys::SingleKeyShortcuts::Enabled,
                )
                .0,
        )
        .join("\n");
        assert!(
            shown.contains("replaces current hold: lands after #42"),
            "{shown}"
        );
    }

    #[test]
    fn held_pr_start_supports_manual_reason_and_land_after_targets() {
        let other = WorktreeId::of(77).unwrap();
        let make_ctx = || {
            Context::of_worktree(
                Machine::Local,
                directory("/w/lune"),
                worktree_row_data(),
                Origin::Sidebar,
            )
            .with_active_flows(vec![ActiveFlow {
                worktree: other,
                title: "Split the tests check".to_owned(),
                place: "lune · issue-1610".to_owned(),
            }])
        };
        let expected = |land_hold| Done::StartFlow {
            on: Machine::Local,
            worktree: worktree(),
            harness: FlowHarness::ClaudeCode,
            start: FlowStart::Ship {
                mode: FlowMode::Unattended,
                prompt: None,
                skills: ShipReviewSkills::Default,
                terms: Box::new(AskedTerms {
                    land_hold: Some(land_hold),
                    ..AskedTerms::default()
                }),
            },
            go: None,
        };

        let (menu, _) = stays(opened(make_ctx(), Some('s')));
        let (mut prompt, _) = stays(menu.key(&char('H'), luned::keys::SingleKeyShortcuts::Enabled));
        assert_eq!(
            closed(prompt.key(
                &KeyEvent::from(KeyCode::Enter),
                luned::keys::SingleKeyShortcuts::Enabled
            )),
            expected(StartLandHold::Manual(None))
        );

        let (menu, _) = stays(opened(make_ctx(), Some('s')));
        (prompt, _) = stays(menu.key(&char('H'), luned::keys::SingleKeyShortcuts::Enabled));
        assert!(prompt.paste("wait for deploy"));
        assert_eq!(
            closed(prompt.key(
                &KeyEvent::from(KeyCode::Enter),
                luned::keys::SingleKeyShortcuts::Enabled
            )),
            expected(StartLandHold::Manual(Some(
                lune_domain::flows::HoldReason::parse("wait for deploy").unwrap()
            )))
        );

        let (menu, _) = stays(opened(make_ctx(), Some('s')));
        (prompt, _) = stays(menu.key(&char('H'), luned::keys::SingleKeyShortcuts::Enabled));
        assert!(prompt.paste("#1606"));
        assert_eq!(
            closed(prompt.key(
                &KeyEvent::from(KeyCode::Enter),
                luned::keys::SingleKeyShortcuts::Enabled
            )),
            expected(StartLandHold::After(
                lune_domain::flows::AskedDependency::PrNumber(NonZeroU32::new(1606).unwrap())
            ))
        );

        let (menu, _) = stays(opened(make_ctx(), Some('s')));
        (prompt, _) = stays(menu.key(&char('H'), luned::keys::SingleKeyShortcuts::Enabled));
        (prompt, _) = stays(prompt.key(
            &KeyEvent::from(KeyCode::Down),
            luned::keys::SingleKeyShortcuts::Enabled,
        ));
        assert_eq!(
            closed(prompt.key(
                &KeyEvent::from(KeyCode::Enter),
                luned::keys::SingleKeyShortcuts::Enabled
            )),
            expected(StartLandHold::After(
                lune_domain::flows::AskedDependency::Worktree(other)
            ))
        );
    }

    #[test]
    fn flow_control_harness_picker_selects_any_flow_harness_for_resume_and_retry() {
        let label = |text: &str| lune_domain::flows::FlowLabel::parse("label", text).unwrap();
        let paused_flow = FlowRow {
            harness_reason: None,
            stage_kind: None,
            place: None,
            label: None,
            title: None,
            harness: Some(lune_domain::agent::Harness::ClaudeCode),
            harness_next: None,
            flow_name: label("default"),
            mode: FlowMode::Unattended,
            step: StepAt::of(2, 4).unwrap(),
            stage_label: label("implement"),
            stage_skills: None,
            badge: "paused".to_owned(),
            status: lune_domain::flows::FlowStatus::Paused {
                reason: lune_domain::flows::PauseReason::StepFailed,
                taken_over: false,
                notice_dismissed: false,
            },
            detail: Some("out of quota. Retry or resume with another harness".to_owned()),
            awaiting_idle: None,
            limit_resets_at: None,
            active_view: None,
            resume_session: None,
            controls: vec![
                FlowControl::RetryStep,
                FlowControl::Resume,
                FlowControl::Abort,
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
        };
        let mut wt_row = worktree_row_data();
        wt_row.flow = Some(Box::new(paused_flow));
        let target = Context::of_worktree(
            Machine::Local,
            directory("/w/lune"),
            wt_row,
            Origin::Sidebar,
        );

        let (menu, _) = stays(opened(target.clone(), Some('s')));
        assert_eq!(
            closed(menu.key(&char('t'), luned::keys::SingleKeyShortcuts::Enabled)),
            Done::ControlFlow {
                on: Machine::Local,
                worktree: worktree(),
                control: FlowControl::RetryStep,
                harness: None,
            }
        );

        for (action_key, control) in [('T', FlowControl::RetryStep), ('R', FlowControl::Resume)] {
            for (harness_key, expected) in [
                ('c', FlowHarness::ClaudeCode),
                ('p', FlowHarness::Pi),
                ('a', FlowHarness::Antigravity),
                ('x', FlowHarness::Codex),
            ] {
                let (menu, _) = stays(opened(target.clone(), Some('s')));
                let (picker, _) =
                    stays(menu.key(&char(action_key), luned::keys::SingleKeyShortcuts::Enabled));
                assert_eq!(
                    closed(
                        picker.key(&char(harness_key), luned::keys::SingleKeyShortcuts::Enabled)
                    ),
                    Done::ControlFlow {
                        on: Machine::Local,
                        worktree: worktree(),
                        control,
                        harness: Some(expected),
                    }
                );
            }
        }
    }

    #[test]
    fn active_flow_switch_harness_offers_annotated_picker_and_blocks_overnight_disallowed() {
        let label = |text: &str| lune_domain::flows::FlowLabel::parse("label", text).unwrap();
        let make_target = |status: lune_domain::flows::FlowStatus,
                           landing: bool,
                           harness_next: Option<FlowHarness>,
                           overnight: bool| {
            let flow = FlowRow {
                harness_reason: None,
                stage_kind: None,
                place: None,
                label: None,
                title: None,
                harness: Some(lune_domain::agent::Harness::ClaudeCode),
                harness_next,
                flow_name: label("default"),
                mode: FlowMode::Unattended,
                step: StepAt::of(1, 4).unwrap(),
                stage_label: label("implement"),
                stage_skills: None,
                badge: "1/4 implement".to_owned(),
                status,
                detail: None,
                awaiting_idle: None,
                limit_resets_at: None,
                active_view: None,
                resume_session: None,
                controls: vec![FlowControl::Pause, FlowControl::Abort],
                step_limits: None,
                landing,
                overnight,
                since: None,
                pending_land_hold: None,
                land_hold_editable: false,
                up_next: None,
                start_after: None,
                land_after: None,
            };
            let mut wt_row = worktree_row_data();
            wt_row.flow = Some(Box::new(flow));
            Context::of_worktree(
                Machine::Local,
                directory("/w/lune"),
                wt_row,
                Origin::Sidebar,
            )
        };

        for (status, landing) in [
            (lune_domain::flows::FlowStatus::Running, false),
            (lune_domain::flows::FlowStatus::Queued, false),
            (lune_domain::flows::FlowStatus::Running, true),
        ] {
            let target = make_target(status, landing, Some(FlowHarness::Codex), false);
            let (menu, _) = stays(opened(target, Some('s')));
            let (picker, _) = stays(menu.key(&char('h'), luned::keys::SingleKeyShortcuts::Enabled));
            let shown = text(
                &picker
                    .lines(
                        56,
                        10,
                        SpinnerFrame::REST,
                        luned::keys::SingleKeyShortcuts::Enabled,
                    )
                    .0,
            );
            assert!(shown[0].contains("Switch harness"), "{shown:?}");
            assert!(
                shown
                    .iter()
                    .any(|line| line.contains("claude · current (clears next)")),
                "{shown:?}"
            );
            assert!(
                shown.iter().any(|line| line.contains("codex · next")),
                "{shown:?}"
            );
            assert_eq!(
                closed(picker.key(&char('c'), luned::keys::SingleKeyShortcuts::Enabled)),
                Done::ControlFlow {
                    on: Machine::Local,
                    worktree: worktree(),
                    control: FlowControl::Resume,
                    harness: Some(FlowHarness::ClaudeCode),
                }
            );
        }

        let overnight = make_target(lune_domain::flows::FlowStatus::Running, false, None, true);
        let (menu, _) = stays(opened(overnight, Some('s')));
        let (picker, _) = stays(menu.key(&char('h'), luned::keys::SingleKeyShortcuts::Enabled));
        let shown = text(
            &picker
                .lines(
                    56,
                    10,
                    SpinnerFrame::REST,
                    luned::keys::SingleKeyShortcuts::Enabled,
                )
                .0,
        );
        assert!(
            shown.iter().any(|line| line.contains("claude · current")),
            "{shown:?}"
        );
        assert!(
            shown
                .iter()
                .any(|line| line.contains("pi · unavailable overnight")),
            "{shown:?}"
        );
        assert!(
            shown
                .iter()
                .any(|line| line.contains("codex · unavailable overnight")),
            "{shown:?}"
        );
        let (picker, _) = stays(picker.key(&char('p'), luned::keys::SingleKeyShortcuts::Enabled));
        let (picker, _) = stays(picker.key(&char('x'), luned::keys::SingleKeyShortcuts::Enabled));
        assert_eq!(
            closed(picker.key(&char('a'), luned::keys::SingleKeyShortcuts::Enabled)),
            Done::ControlFlow {
                on: Machine::Local,
                worktree: worktree(),
                control: FlowControl::Resume,
                harness: Some(FlowHarness::Antigravity),
            }
        );

        let finished = make_target(lune_domain::flows::FlowStatus::Merged, false, None, false);
        assert!(finished.offer(Action::FlowSwitchHarness).is_none());

        let make_with_controls = |status: lune_domain::flows::FlowStatus,
                                  controls: Vec<FlowControl>| {
            let flow = FlowRow {
                harness_reason: None,
                stage_kind: None,
                place: None,
                label: None,
                title: None,
                harness: Some(lune_domain::agent::Harness::ClaudeCode),
                harness_next: None,
                flow_name: label("default"),
                mode: FlowMode::Unattended,
                step: StepAt::of(1, 4).unwrap(),
                stage_label: label("implement"),
                stage_skills: None,
                badge: "1/4 implement".to_owned(),
                status,
                detail: None,
                awaiting_idle: None,
                limit_resets_at: None,
                active_view: None,
                resume_session: None,
                controls,
                step_limits: None,
                landing: false,
                overnight: false,
                since: None,
                pending_land_hold: None,
                land_hold_editable: false,
                up_next: None,
                start_after: None,
                land_after: None,
            };
            let mut wt_row = worktree_row_data();
            wt_row.flow = Some(Box::new(flow));
            Context::of_worktree(
                Machine::Local,
                directory("/w/lune"),
                wt_row,
                Origin::Sidebar,
            )
        };

        for (status, controls) in [
            (
                lune_domain::flows::FlowStatus::WaitingInteractive,
                vec![FlowControl::RetryStep, FlowControl::Abort],
            ),
            (
                lune_domain::flows::FlowStatus::ConfirmMerge,
                vec![FlowControl::Resume, FlowControl::Abort],
            ),
            (
                lune_domain::flows::FlowStatus::Running,
                vec![
                    FlowControl::RetryStep,
                    FlowControl::Pause,
                    FlowControl::Abort,
                ],
            ),
        ] {
            let active = make_with_controls(status, controls);
            assert!(active.offer(Action::FlowSwitchHarness).is_some());
            assert!(active.offer(Action::FlowResumeWithHarness).is_none());
            assert!(active.offer(Action::FlowRetryStepWithHarness).is_none());
        }

        let quota_wait = make_with_controls(
            lune_domain::flows::FlowStatus::Paused {
                reason: lune_domain::flows::PauseReason::AgentQuotaLimited,
                taken_over: false,
                notice_dismissed: false,
            },
            vec![
                FlowControl::Resume,
                FlowControl::RetryStep,
                FlowControl::Pause,
                FlowControl::Abort,
            ],
        );
        assert!(quota_wait.offer(Action::FlowSwitchHarness).is_none());
        assert!(quota_wait.offer(Action::FlowResumeWithHarness).is_some());
        assert!(quota_wait.offer(Action::FlowRetryStepWithHarness).is_some());
    }

    #[test]
    fn from_link_prompts_validate_inline_and_cycle_harness_with_tab() {
        let enter = KeyEvent::from(KeyCode::Enter);
        let tab = KeyEvent::from(KeyCode::Tab);
        let type_in = |mut menu: InteractiveMenu, input: &str| {
            for c in input.chars() {
                menu = stays(menu.key(&char(c), luned::keys::SingleKeyShortcuts::Enabled)).0;
            }
            menu
        };

        for shorthand in ["#42", "!42"] {
            assert_eq!(
                LinkKind::Review.parse(shorthand, Some(main_dir())),
                Err("paste a full GitHub pull request link".to_owned()),
                "Review => From link asks for a full link on {shorthand}"
            );
        }

        let (menu, _) = stays(opened(view_row(), Some('r')));
        let (menu, _) = stays(menu.key(&char('l'), luned::keys::SingleKeyShortcuts::Enabled));
        let menu = type_in(menu, "https://github.com/cashubtc/cdk/issues/42");
        let (menu, _) = stays(menu.key(&enter, luned::keys::SingleKeyShortcuts::Enabled));
        assert!(
            matches!(
                &menu.stage,
                InteractiveStage::Typing { prompt, .. }
                    if matches!(prompt.says(), Says::Wrong(why) if why.contains("pull request link"))
            ),
            "Review => From link rejects an issue link inline"
        );

        let (menu, _) = stays(opened(view_row(), Some('r')));
        let (menu, _) = stays(menu.key(&char('l'), luned::keys::SingleKeyShortcuts::Enabled));
        let (menu, wants) = stays(menu.key(&tab, luned::keys::SingleKeyShortcuts::Enabled));
        assert_eq!(wants, InteractiveWants::Keep(Harness::Pi));
        let menu = type_in(menu, "https://github.com/cashubtc/cdk/pull/2736");
        assert_eq!(
            closed(menu.key(&enter, luned::keys::SingleKeyShortcuts::Enabled)),
            Done::Pull {
                on: Machine::Local,
                project: view_row().project().map(|project| project.id()),
                target: PullTarget::Work(link()),
                pulls: Pulls::review(FlowHarness::Pi, None),
            }
        );

        let (menu, _) = stays(opened(view_row(), Some('i')));
        let (menu, _) = stays(menu.key(&char('l'), luned::keys::SingleKeyShortcuts::Enabled));
        let menu = type_in(menu, "https://github.com/cashubtc/cdk/pull/2736");
        let (menu, _) = stays(menu.key(&enter, luned::keys::SingleKeyShortcuts::Enabled));
        assert!(
            matches!(
                &menu.stage,
                InteractiveStage::Typing { prompt, .. }
                    if matches!(prompt.says(), Says::Wrong(why) if why.contains("issue link"))
            ),
            "Issue => Tackle link rejects a PR link inline"
        );

        let (menu, _) = stays(opened(view_row(), Some('i')));
        let (menu, _) = stays(menu.key(&char('l'), luned::keys::SingleKeyShortcuts::Enabled));
        let menu = type_in(menu, "#892");
        assert_eq!(
            closed(menu.key(&enter, luned::keys::SingleKeyShortcuts::Enabled)),
            Done::Pull {
                on: Machine::Local,
                project: view_row().project().map(|project| project.id()),
                target: PullTarget::Issue {
                    dir: main_dir(),
                    number: github::IssueNumber::of(892).unwrap(),
                },
                pulls: Pulls::Agent(CLAUDE, LaunchOptions::default()),
            }
        );

        let (menu, _) = stays(opened(local_header(), Some('w')));
        let (menu, _) = stays(menu.key(&char('l'), luned::keys::SingleKeyShortcuts::Enabled));
        let menu = type_in(menu, "#892");
        let (menu, _) = stays(menu.key(&enter, luned::keys::SingleKeyShortcuts::Enabled));
        assert!(
            matches!(
                &menu.stage,
                InteractiveStage::Typing { prompt, .. }
                    if matches!(prompt.says(), Says::Wrong(why) if why.contains("no repository in context"))
            ),
            "#issue without repository context asks for a full link inline"
        );

        let (menu, _) = stays(opened(view_row(), Some('s')));
        let (menu, _) = stays(menu.key(&char('l'), luned::keys::SingleKeyShortcuts::Enabled));
        let menu = type_in(menu, "https://github.com/cashubtc/cdk/pull/2736");
        assert_eq!(
            closed(menu.key(&enter, luned::keys::SingleKeyShortcuts::Enabled)),
            Done::Pull {
                on: Machine::Local,
                project: view_row().project().map(|project| project.id()),
                target: PullTarget::Work(link()),
                pulls: Pulls::ship(FlowHarness::ClaudeCode, ShipReviewSkills::Default),
            }
        );
    }

    #[test]
    fn review_from_link_runs_on_codex_and_r_t_stays_lone_skill() {
        let enter = KeyEvent::from(KeyCode::Enter);
        let (menu, _) = stays(open_menu(
            view_row(),
            Some('r'),
            Picked::ByYou(Harness::Codex),
        ));
        let (mut menu, _) = stays(menu.key(&char('l'), luned::keys::SingleKeyShortcuts::Enabled));
        menu.paste("https://github.com/cashubtc/cdk/pull/2736");
        assert_eq!(
            closed(menu.key(&enter, luned::keys::SingleKeyShortcuts::Enabled)),
            Done::Pull {
                on: Machine::Local,
                project: view_row().project().map(|project| project.id()),
                target: PullTarget::Work(link()),
                pulls: Pulls::review(FlowHarness::Codex, None),
            }
        );

        let (menu, _) = stays(open_menu(
            view_row(),
            Some('r'),
            Picked::ByYou(Harness::ClaudeCode),
        ));
        assert_eq!(
            closed(menu.key(&char('t'), luned::keys::SingleKeyShortcuts::Enabled)),
            Done::Open {
                on: Machine::Local,
                placing: Placing::Tab,
                session: listed(),
                view: ViewKey::terminal(4),
                opens: Opens::Command(
                    Argv::parse(
                        ["claude", "/thermo-nuclear-review"]
                            .map(str::to_owned)
                            .to_vec()
                    )
                    .unwrap()
                ),
            },
            "Review => /thermo-nuclear-review (r t) on the current worktree stays unchanged"
        );
    }

    #[test]
    fn ship_from_link_runs_on_codex_and_tab_switches_harness() {
        let enter = KeyEvent::from(KeyCode::Enter);
        let tab = KeyEvent::from(KeyCode::Tab);
        let (menu, _) = stays(open_menu(
            view_row(),
            Some('s'),
            Picked::ByYou(Harness::Codex),
        ));
        let (mut menu, _) = stays(menu.key(&char('l'), luned::keys::SingleKeyShortcuts::Enabled));
        menu.paste("https://github.com/cashubtc/cdk/pull/2736");
        assert_eq!(
            closed(menu.key(&enter, luned::keys::SingleKeyShortcuts::Enabled)),
            Done::Pull {
                on: Machine::Local,
                project: view_row().project().map(|project| project.id()),
                target: PullTarget::Work(link()),
                pulls: Pulls::ship(FlowHarness::Codex, ShipReviewSkills::Default),
            }
        );

        let (menu, _) = stays(open_menu(
            view_row(),
            Some('s'),
            Picked::ByYou(Harness::Codex),
        ));
        let (mut menu, _) = stays(menu.key(&char('l'), luned::keys::SingleKeyShortcuts::Enabled));
        menu.paste("https://github.com/cashubtc/cdk/pull/2736");
        let (menu, wants) = stays(menu.key(&tab, luned::keys::SingleKeyShortcuts::Enabled));
        assert_eq!(wants, InteractiveWants::Keep(Harness::ClaudeCode));
        assert_eq!(
            closed(menu.key(&enter, luned::keys::SingleKeyShortcuts::Enabled)),
            Done::Pull {
                on: Machine::Local,
                project: view_row().project().map(|project| project.id()),
                target: PullTarget::Work(link()),
                pulls: Pulls::ship(FlowHarness::ClaudeCode, ShipReviewSkills::Default),
            }
        );
    }

    #[test]
    fn ship_prompt_and_review_link_allow_codex_and_tab_preserves_input() {
        let tab = KeyEvent::from(KeyCode::Tab);
        let draw_text = |menu: &InteractiveMenu| {
            let area = Rect::new(0, 0, 72, 16);
            let mut buffer = Buffer::empty(area);
            let _ = menu.draw(
                &mut buffer,
                area,
                UNIX_EPOCH,
                luned::keys::SingleKeyShortcuts::Enabled,
            );
            (0..area.height)
                .map(|y| {
                    (0..area.width)
                        .map(|x| buffer[(x, y)].symbol())
                        .collect::<String>()
                })
                .collect::<Vec<_>>()
                .join("\n")
        };
        for (lead, key) in [('s', 'p'), ('s', 'l'), ('r', 'l')] {
            let (menu, _) = stays(open_menu(
                view_row(),
                Some(lead),
                Picked::ByYou(Harness::Codex),
            ));
            let (menu, _) = stays(menu.key(&char(key), luned::keys::SingleKeyShortcuts::Enabled));
            let rendered = draw_text(&menu);
            assert!(
                !rendered.contains("no flow runs on codex"),
                "({lead} {key}) should allow Codex upfront:\n{rendered}"
            );
            let (mut menu, _) =
                stays(menu.key(&char('a'), luned::keys::SingleKeyShortcuts::Enabled));
            menu.paste("bc");
            let (menu, wants) = stays(menu.key(&tab, luned::keys::SingleKeyShortcuts::Enabled));
            assert_eq!(wants, InteractiveWants::Keep(Harness::ClaudeCode));
            assert!(
                matches!(
                    &menu.stage,
                    InteractiveStage::Typing { prompt, .. } if prompt.typed() == "abc"
                ),
                "({lead} {key}) Tab preserves typed input"
            );
        }
    }

    #[test]
    fn new_worktree_in_chains_project_pick_then_branch_and_backs_up_one_step_at_a_time() {
        assert!(local_header().fits(Action::NewWorktreeIn));
        assert!(view_row().fits(Action::NewWorktreeIn));

        let (menu, _) = stays(opened(local_header(), Some('w')));
        assert_eq!(
            closed(menu.key(&char('i'), luned::keys::SingleKeyShortcuts::Enabled)),
            Done::NewWorktreeIn(Machine::Local)
        );

        assert!(matches!(
            Chain::of(
                &view_row(),
                Action::NewWorktreeIn,
                CLAUDE,
                skills::AskId::first
            ),
            ChainOffer::Chain(chain)
                if *chain == Chain::PickProject(ProjectPurpose::NewWorktree)
        ));

        let bs = KeyEvent::from(KeyCode::Backspace);
        let esc = KeyEvent::from(KeyCode::Esc);
        let enter = KeyEvent::from(KeyCode::Enter);

        let mut query = ProjectQuery::default();
        assert_eq!(query.as_str(), "");
        assert_eq!(
            query.edit(&bs),
            QueryKey::Back,
            "Backspace on empty project query leaves step 1"
        );
        assert_eq!(query.edit(&esc), QueryKey::Back, "Esc leaves step 1");
        assert_eq!(query.edit(&char('a')), QueryKey::Changed);
        assert_eq!(query.as_str(), "a");
        assert_eq!(
            query.edit(&esc),
            QueryKey::Back,
            "Esc on non-empty project query leaves step 1"
        );
        assert_eq!(query.edit(&bs), QueryKey::Changed);
        assert_eq!(query.as_str(), "");

        let id = ProjectId::of(7).unwrap();
        let project = ProjectRow::new("alpha", 7);
        let target = WorktreeTarget::Project(project.clone());
        assert_eq!(target.aimed(), ChainTarget::Project(project));
        let branch_step = Prompt::branch_in(target);

        let mut agent = Picked::ByYou(CLAUDE);
        assert_eq!(
            branch_step.clone().key(&bs, &Machine::Local, &mut agent),
            Prompted::Back,
            "Backspace on empty branch backs up"
        );
        let Prompted::Typing(typed) = branch_step.key(&char('f'), &Machine::Local, &mut agent)
        else {
            panic!("typing enters branch name");
        };
        let Prompted::Typing(typed) = typed.key(&char('x'), &Machine::Local, &mut agent) else {
            panic!("typing second char");
        };
        assert_eq!(
            typed.clone().key(&esc, &Machine::Local, &mut agent),
            Prompted::Back,
            "Esc on non-empty branch backs up"
        );
        assert_eq!(
            typed.key(&enter, &Machine::Local, &mut agent),
            Prompted::Done(Done::Worktree(
                Machine::Local,
                id,
                Branch::parse("fx").unwrap()
            ))
        );

        let remote = Machine::Remote("vps".parse().unwrap());
        let folder = crate::worktrees::Folder::typed("/tmp/unkept-clone").unwrap();
        let target = WorktreeTarget::Folder {
            folder: folder.clone(),
            label: "unkept-clone".to_owned(),
        };
        assert_eq!(
            target.aimed(),
            ChainTarget::Named("unkept-clone".to_owned())
        );
        let folder_step = Prompt::branch_in(target);
        let Prompted::Typing(folder_step) = folder_step.key(&char('b'), &remote, &mut agent) else {
            panic!("typing branch for folder");
        };
        assert_eq!(
            folder_step.key(&enter, &remote, &mut agent),
            Prompted::Done(Done::WorktreeAt(
                remote,
                folder,
                Branch::parse("b").unwrap()
            ))
        );
    }

    #[test]
    fn project_query_editing_and_pasting_stay_within_byte_bound() {
        let mut query = ProjectQuery::default();
        let oversized = format!("{}\n{}", "a".repeat(PROJECT_QUERY_BYTES_MAX - 1), "é");
        query.paste(&oversized);
        assert_eq!(
            query.as_str().len(),
            PROJECT_QUERY_BYTES_MAX - 1,
            "multibyte character that would exceed the bound is not split or appended"
        );

        assert_eq!(query.edit(&char('x')), QueryKey::Changed);
        assert_eq!(query.as_str().len(), PROJECT_QUERY_BYTES_MAX);
        assert_eq!(query.edit(&char('b')), QueryKey::Unchanged);
        assert_eq!(query.as_str().len(), PROJECT_QUERY_BYTES_MAX);
        assert_eq!(
            query.edit(&KeyEvent::from(KeyCode::Backspace)),
            QueryKey::Changed
        );
        assert_eq!(query.as_str().len(), PROJECT_QUERY_BYTES_MAX - 1);
    }

    #[test]
    fn a_linear_issue_link_works_in_from_link_prompts_and_starts_tackle_or_ship() {
        let dir = Dir::parse("/w/lune/main").unwrap();
        let url = "https://linear.app/acme/issue/ENG-123/fix-login";
        let expected = PullTarget::Work(Work::Linear(Linear::parse(url, dir.clone()).unwrap()));
        for kind in [LinkKind::Ship, LinkKind::Tackle, LinkKind::Worktree] {
            assert_eq!(kind.parse(url, Some(dir.clone())), Ok(expected.clone()));
            assert_eq!(
                kind.parse(url, None),
                Err(
                    "no repository in context for acme/ENG-123: select a project or worktree first"
                        .to_owned()
                )
            );
        }
        assert_eq!(
            LinkKind::Review.parse(url, Some(dir.clone())),
            Err("that is an issue link: paste a pull request link".to_owned())
        );

        let work = Work::Linear(Linear::parse(url, dir).unwrap());
        assert_eq!(whence(&work), "acme");
        assert_eq!(
            Pull::offered(&work),
            [
                (Pull::Agent, Pasted::Tackle),
                (Pull::Ship, Pasted::Ship),
                (Pull::Worktree, Pasted::Worktree),
            ]
        );
        let page = lune_protocol::linear::LinearIssuePage::parse_link(url).unwrap();
        let found = || {
            Ok(Found {
                on: Machine::Local,
                ready: Ready {
                    at: At::Unopened,
                    folder: Dir::parse("/w/lune/eng-123").unwrap(),
                    branch: Said::new("eng-123".to_owned()),
                    moved_off: false,
                    head_sha: None,
                    work: Readied::Linear(page.clone()),
                },
            })
        };
        for (harness, expected) in [
            (
                Harness::ClaudeCode,
                vec![
                    "claude",
                    "--",
                    "Tackle https://linear.app/acme/issue/ENG-123",
                ],
            ),
            (
                Harness::Antigravity,
                vec!["agy", "-i", "Tackle https://linear.app/acme/issue/ENG-123"],
            ),
            (
                Harness::Codex,
                vec![
                    "codex",
                    "--",
                    "Tackle https://linear.app/acme/issue/ENG-123",
                ],
            ),
            (
                Harness::Pi,
                vec!["pi", "--", "Tackle https://linear.app/acme/issue/ENG-123"],
            ),
        ] {
            let tackle_menu = PullingMenu {
                number: MenuId::of(1),
                context: Context::of_machine(Machine::Local, Origin::Sidebar),
                work: work.clone(),
                pulls: Pulls::Agent(harness, LaunchOptions::default()),
            };
            let PulledDid::Opening(_, MakingWants::Make { name, agent, .. }) =
                tackle_menu.pulled(found(), Watched::Shown)
            else {
                panic!("expected MakingWants::Make for Linear tackle");
            };
            assert_eq!(name, "ENG-123");
            let argv = agent.expect("tackle opens an agent");
            assert_eq!(argv.words(), expected, "{harness:?}");
        }

        let ship_menu = PullingMenu {
            number: MenuId::of(2),
            context: Context::of_machine(Machine::Local, Origin::Sidebar),
            work,
            pulls: Pulls::ship(FlowHarness::ClaudeCode, ShipReviewSkills::Default),
        };
        let PulledDid::Opening(
            _,
            MakingWants::MakeAndStartFlow {
                name,
                start: FlowStart::Ship { prompt, .. },
                ..
            },
        ) = ship_menu.pulled(found(), Watched::Shown)
        else {
            panic!("expected MakingWants::MakeAndStartFlow for Linear ship");
        };
        assert_eq!(name, "ENG-123");
        assert_eq!(
            prompt.as_deref(),
            Some("Tackle https://linear.app/acme/issue/ENG-123")
        );
    }

    #[test]
    fn sleep_and_wake_actions_fit_only_their_matching_contexts() {
        let project_dir = directory("/w/lune");
        let worktree = worktree_row_data();

        let shell_ctx = Context::of_view(
            Machine::Local,
            project_dir.clone(),
            worktree.clone(),
            row(),
            Origin::Sidebar,
        );
        assert!(!shell_ctx.fits(Action::SleepAgent));
        assert!(!shell_ctx.fits(Action::WakeAgent));

        let mut agent_row = row();
        agent_row.shelved.as_mut().unwrap().has_agent = true;
        let agent_ctx = Context::of_view(
            Machine::Local,
            project_dir.clone(),
            worktree.clone(),
            agent_row,
            Origin::Sidebar,
        );
        assert!(agent_ctx.fits(Action::SleepAgent));
        assert!(!agent_ctx.fits(Action::WakeAgent));
        let did = Menu::acting(
            MenuId::first(),
            &agent_ctx,
            Action::SleepAgent,
            Picked::ByView(Harness::ClaudeCode),
            Begun::Menu,
        );
        assert!(matches!(
            did,
            InteractiveDid::Closed(Done::SleepView(Machine::Local, id)) if id == terminal()
        ));

        let sleeping_ctx = Context::of_sleeping(
            Machine::Local,
            project_dir,
            worktree,
            terminal(),
            Rest::Asleep,
            Origin::Sidebar,
        );
        assert!(!sleeping_ctx.fits(Action::SleepAgent));
        assert!(sleeping_ctx.fits(Action::WakeAgent));
        let did = Menu::acting(
            MenuId::first(),
            &sleeping_ctx,
            Action::WakeAgent,
            Picked::ByView(Harness::ClaudeCode),
            Begun::Menu,
        );
        assert!(matches!(
            did,
            InteractiveDid::Closed(Done::WakeView(Machine::Local, id)) if id == terminal()
        ));
    }

    #[test]
    fn every_unchained_palette_action_completes_without_opening_a_menu_box() {
        let project_dir = directory("/w/lune");
        let pr = PullRequest {
            page: PullPage::parse("https://github.com/lorenzolfm/lune/pull/42").unwrap(),
            state: lune_protocol::github::State::Open {
                draft: false,
                checks: None,
                mergeability: None,
            },
            stale: false,
        };
        let mut worktree = worktree_row_data();
        worktree.branch = Some(said("fix"));
        worktree.repository = Some("/w/lune".to_owned());
        worktree.pull_request = Some(pr.clone());

        let mut view = row_ran(Ran::Ended(cargo_test()));
        let shelved = view.shelved.as_mut().unwrap();
        shelved.has_agent = true;
        shelved.folder.branch = Some(said("fix"));
        shelved.folder.repository = Some("/w/lune".to_owned());
        shelved.folder.pull_request = Some(pr);

        let remote = Machine::Remote("me@vps".parse().unwrap());
        let project_target = ProjectTarget {
            project: ProjectRow::new("lune", 1),
            dir: project_dir.clone(),
        };
        let contexts = [
            Context::of_machine(Machine::Local, Origin::Views),
            Context::of_machine(remote, Origin::Sidebar),
            Context::of_project(Machine::Local, project_target, Origin::Views),
            Context::of_worktree(
                Machine::Local,
                project_dir.clone(),
                worktree.clone(),
                Origin::Views,
            ),
            Context::of_view(
                Machine::Local,
                project_dir.clone(),
                worktree.clone(),
                view,
                Origin::Views,
            ),
            Context::of_sleeping(
                Machine::Local,
                project_dir,
                worktree,
                terminal(),
                Rest::Asleep,
                Origin::Sidebar,
            ),
            Context::of_machine(Machine::Local, Origin::Sidebar)
                .with_watched_pr(Some(WatchedPrContext {
                    page: GitHubPullPage::parse("https://github.com/owner/repo/pull/42").unwrap(),
                    hidden: false,
                }))
                .with_hidden_reviews_toggle(HiddenReviewsToggle::Hidden),
            Context::of_machine(Machine::Local, Origin::Sidebar).with_pane(ActivePane::Inbox(
                InboxPaneContext::Inbox {
                    need: Some(NonZeroU32::new(7).unwrap()),
                },
            )),
            Context::of_machine(Machine::Local, Origin::Sidebar)
                .with_pane(ActivePane::Inbox(InboxPaneContext::Activity)),
        ];

        for context in &contexts {
            for action in Action::ALL {
                if !context.fits(action)
                    || action.shortcut().is_some()
                    || matches!(action, Action::NewAgent | Action::SwitchHarness)
                {
                    continue;
                }
                let mut skills_asked = None;
                let offer = Chain::of(context, action, Harness::ClaudeCode, || {
                    skills::AskId::bump(&mut skills_asked)
                });
                if !matches!(offer, ChainOffer::None) {
                    continue;
                }
                let did = Menu::acting(
                    MenuId::first(),
                    context,
                    action,
                    Picked::ByYou(Harness::ClaudeCode),
                    Begun::Menu,
                );
                assert!(
                    matches!(
                        did,
                        InteractiveDid::Closed(_)
                            | InteractiveDid::Unread(..)
                            | InteractiveDid::Section(_)
                            | InteractiveDid::ToggleHiddenReviews
                            | InteractiveDid::ToggleInboxActivity
                            | InteractiveDid::CycleInboxActivityFilter
                            | InteractiveDid::ClearOvernightOrders
                            | InteractiveDid::Reorder(_)
                    ),
                    "palette action {action:?} in {:?} escaped into a menu box",
                    context.focus()
                );
            }
        }
    }

    #[test]
    fn review_ack_is_offered_only_on_a_worktree_with_an_open_pull_request() {
        let project_dir = directory("/w/lune");
        let open_pr = PullRequest {
            page: PullPage::parse("https://github.com/owner/repo/pull/42").unwrap(),
            state: State::Open {
                draft: false,
                checks: None,
                mergeability: None,
            },
            stale: false,
        };
        let merged_pr = PullRequest {
            state: State::Merged,
            ..open_pr.clone()
        };
        let closed_pr = PullRequest {
            state: State::Closed,
            ..open_pr.clone()
        };

        let make_ctx = |pr: Option<PullRequest>| {
            let mut worktree = worktree_row_data();
            worktree.folder = directory("/w/lune/feat");
            worktree.pull_request = pr;
            Context::of_worktree(
                Machine::Local,
                project_dir.clone(),
                worktree,
                Origin::Sidebar,
            )
        };

        assert!(!make_ctx(None).fits(Action::AckPull));
        assert!(!make_ctx(Some(merged_pr.clone())).fits(Action::AckPull));
        assert!(!make_ctx(Some(closed_pr.clone())).fits(Action::AckPull));

        let open_ctx = make_ctx(Some(open_pr.clone()));
        assert!(open_ctx.fits(Action::AckPull));

        let menu = InteractiveMenu::new(
            MenuId::first(),
            open_ctx.clone(),
            Picked::ByYou(Harness::ClaudeCode),
        );
        let InteractiveDid::Interactive(menu, _) =
            menu.key(&char('r'), luned::keys::SingleKeyShortcuts::Enabled)
        else {
            panic!("r opens Review group");
        };
        let did = menu.key(&char('a'), luned::keys::SingleKeyShortcuts::Enabled);
        assert_eq!(
            closed(did),
            Done::AckPull {
                on: Machine::Local,
                page: open_pr.page.clone(),
                dir: directory("/w/lune/feat"),
            }
        );

        let ghe_pr = PullRequest {
            page: PullPage::parse("https://ghe.example.com/owner/repo/pull/42").unwrap(),
            ..open_pr.clone()
        };

        assert!(!make_ctx(None).fits(Action::PostReviewComments));
        assert!(!make_ctx(Some(merged_pr)).fits(Action::PostReviewComments));
        assert!(!make_ctx(Some(closed_pr)).fits(Action::PostReviewComments));
        assert!(!make_ctx(Some(ghe_pr)).fits(Action::PostReviewComments));
        assert!(open_ctx.fits(Action::PostReviewComments));

        let menu = InteractiveMenu::new(
            MenuId::first(),
            open_ctx,
            Picked::ByYou(Harness::ClaudeCode),
        );
        let InteractiveDid::Interactive(menu, _) =
            menu.key(&char('r'), luned::keys::SingleKeyShortcuts::Enabled)
        else {
            panic!("r opens Review group");
        };
        let did = menu.key(&char('c'), luned::keys::SingleKeyShortcuts::Enabled);
        assert_eq!(
            closed(did),
            Done::PostReviewComments {
                on: Machine::Local,
                page: GitHubPullPage::of(open_pr.page.clone()).unwrap(),
                dir: directory("/w/lune/feat"),
            }
        );

        let watched_page = GitHubPullPage::of(open_pr.page).unwrap();
        assert!(!make_ctx(None).fits(Action::UnwatchReview));
        assert!(!make_ctx(None).fits(Action::HideReview));
        let watched_ctx = make_ctx(None).with_watched_pr(Some(WatchedPrContext {
            page: watched_page.clone(),
            hidden: false,
        }));
        assert!(watched_ctx.fits(Action::UnwatchReview));
        assert!(watched_ctx.fits(Action::HideReview));
        assert_eq!(watched_ctx.action_label(Action::HideReview), "Hide");
        let menu = InteractiveMenu::new(
            MenuId::first(),
            watched_ctx.clone(),
            Picked::ByYou(Harness::ClaudeCode),
        );
        let InteractiveDid::Interactive(menu, _) =
            menu.key(&char('r'), luned::keys::SingleKeyShortcuts::Enabled)
        else {
            panic!("r opens Review group");
        };
        let did = menu.key(&char('u'), luned::keys::SingleKeyShortcuts::Enabled);
        assert_eq!(
            closed(did),
            Done::UnwatchReview {
                on: Machine::Local,
                page: watched_page.clone(),
            }
        );

        let menu = InteractiveMenu::new(
            MenuId::first(),
            watched_ctx,
            Picked::ByYou(Harness::ClaudeCode),
        );
        let InteractiveDid::Interactive(menu, _) =
            menu.key(&char('r'), luned::keys::SingleKeyShortcuts::Enabled)
        else {
            panic!("r opens Review group");
        };
        assert_eq!(
            closed(menu.key(&char('H'), luned::keys::SingleKeyShortcuts::Enabled)),
            Done::SetReviewHidden {
                on: Machine::Local,
                page: watched_page.clone(),
                hidden: true,
            }
        );

        let hidden_review_ctx = Context::of_machine(Machine::Local, Origin::Sidebar)
            .with_watched_pr(Some(WatchedPrContext {
                page: watched_page.clone(),
                hidden: true,
            }))
            .with_hidden_reviews_toggle(HiddenReviewsToggle::Shown);
        assert!(hidden_review_ctx.fits(Action::HideReview));
        assert!(hidden_review_ctx.fits(Action::UnwatchReview));
        assert!(hidden_review_ctx.fits(Action::ToggleHiddenReviews));
        assert_eq!(hidden_review_ctx.action_label(Action::HideReview), "Unhide");
        assert_eq!(
            hidden_review_ctx.action_label(Action::ToggleHiddenReviews),
            "Hide hidden reviews"
        );
        let menu = InteractiveMenu::new(
            MenuId::first(),
            hidden_review_ctx.clone(),
            Picked::ByYou(Harness::ClaudeCode),
        );
        let InteractiveDid::Interactive(menu, _) =
            menu.key(&char('r'), luned::keys::SingleKeyShortcuts::Enabled)
        else {
            panic!("r opens Review group");
        };
        assert_eq!(
            closed(menu.key(&char('H'), luned::keys::SingleKeyShortcuts::Enabled)),
            Done::SetReviewHidden {
                on: Machine::Local,
                page: watched_page,
                hidden: false,
            }
        );
        let menu = InteractiveMenu::new(
            MenuId::first(),
            hidden_review_ctx,
            Picked::ByYou(Harness::ClaudeCode),
        );
        let InteractiveDid::Interactive(menu, _) =
            menu.key(&char('r'), luned::keys::SingleKeyShortcuts::Enabled)
        else {
            panic!("r opens Review group");
        };
        assert!(matches!(
            menu.key(&char('v'), luned::keys::SingleKeyShortcuts::Enabled),
            InteractiveDid::ToggleHiddenReviews
        ));

        let alt_hide = BareKey::shortcut(
            &KeyEvent::new(KeyCode::Char(HIDE_REVIEW), KeyModifiers::ALT),
            SingleKeyShortcuts::Alt,
        );
        assert_eq!(
            alt_hide.map(BareKey::code),
            Some(KeyCode::Char(HIDE_REVIEW))
        );
        let alt_toggle = BareKey::shortcut(
            &KeyEvent::new(
                KeyCode::Char(TOGGLE_HIDDEN_REVIEWS),
                KeyModifiers::ALT | KeyModifiers::SHIFT,
            ),
            SingleKeyShortcuts::Alt,
        );
        assert_eq!(
            alt_toggle.map(BareKey::code),
            Some(KeyCode::Char(TOGGLE_HIDDEN_REVIEWS))
        );
    }

    #[test]
    fn review_findings_keys_appear_in_space_r_and_all_keys() {
        let rows = AllKeys::rows(80, SingleKeyShortcuts::Enabled);
        let text: String = rows
            .iter()
            .map(std::string::ToString::to_string)
            .collect::<Vec<_>>()
            .join("\n");
        assert!(text.contains("Review"), "AllKeys has Review group:\n{text}");
        assert!(
            text.contains("Next, previous finding"),
            "AllKeys names finding navigation:\n{text}"
        );
        assert!(
            text.contains("Findings view"),
            "AllKeys names findings view:\n{text}"
        );
        assert!(
            text.contains("Edit note / draft"),
            "AllKeys names draft editing:\n{text}"
        );
        assert!(
            text.contains("Pick / unpick finding"),
            "AllKeys names pick toggle:\n{text}"
        );
        assert!(
            text.contains("Act on picked"),
            "AllKeys names act on picked:\n{text}"
        );
        assert!(
            text.contains("r f") && text.contains("Review: Findings"),
            "AllKeys lists Space r f:\n{text}"
        );
        assert!(
            text.contains("r h") && text.contains("Review: Past reviews"),
            "AllKeys lists Space r h:\n{text}"
        );
        assert!(
            text.contains("r e") && text.contains("Review: Edit note / draft"),
            "AllKeys lists Space r e:\n{text}"
        );
        assert!(
            text.contains("r r") && text.contains("Review: Reload findings"),
            "AllKeys lists Space r r:\n{text}"
        );

        let no_findings = worktree_on(Machine::Local);
        assert!(no_findings.fits(Action::ReviewFindings));
        assert!(no_findings.fits(Action::PastReviews));
        assert!(!no_findings.fits(Action::ReviewEditFinding));
        assert!(!no_findings.fits(Action::ReviewReloadFindings));

        let unavailable_findings = worktree_on(Machine::Local)
            .with_pane(ActivePane::Findings(ReviewFindingsContext::None));
        assert!(unavailable_findings.fits(Action::ReviewReloadFindings));
        assert!(!unavailable_findings.fits(Action::ReviewEditFinding));
        assert!(
            Context::of_machine(Machine::Remote("far".parse().unwrap()), Origin::Views)
                .with_pane(ActivePane::Findings(ReviewFindingsContext::None))
                .fits(Action::ReviewReloadFindings)
        );

        let summary_only = worktree_on(Machine::Local)
            .with_pane(ActivePane::Findings(ReviewFindingsContext::SummaryOnly));
        assert!(summary_only.fits(Action::ReviewFindings));
        assert!(summary_only.fits(Action::ReviewReloadFindings));
        assert!(!summary_only.fits(Action::ReviewNextFinding));
        assert!(!summary_only.fits(Action::ReviewPrevFinding));
        assert!(!summary_only.fits(Action::ReviewEditFinding));
        assert!(!summary_only.fits(Action::ReviewPickFinding));
        assert!(!summary_only.fits(Action::ReviewActOnFindings));

        let with_list_only = worktree_on(Machine::Local)
            .with_pane(ActivePane::Findings(ReviewFindingsContext::Findings));
        assert!(with_list_only.fits(Action::ReviewFindings));
        assert!(with_list_only.fits(Action::ReviewNextFinding));
        assert!(with_list_only.fits(Action::ReviewPrevFinding));
        assert!(with_list_only.fits(Action::ReviewActOnFindings));
        assert!(!with_list_only.fits(Action::ReviewEditFinding));
        assert!(!with_list_only.fits(Action::ReviewPickFinding));

        let on_finding = worktree_on(Machine::Local)
            .with_pane(ActivePane::Findings(ReviewFindingsContext::OnFinding));
        assert!(on_finding.fits(Action::ReviewEditFinding));
        assert!(on_finding.fits(Action::ReviewPickFinding));
        assert!(on_finding.fits(Action::ReviewActOnFindings));
        assert!(on_finding.fits(Action::ReviewFileFollowUp));
        assert!(!summary_only.fits(Action::ReviewFileFollowUp));
        assert!(!with_list_only.fits(Action::ReviewFileFollowUp));
    }

    #[test]
    fn dashboard_keys_appear_in_all_keys() {
        let text: String = AllKeys::rows(80, SingleKeyShortcuts::Enabled)
            .iter()
            .map(std::string::ToString::to_string)
            .collect::<Vec<_>>()
            .join("\n");
        assert!(
            text.contains("Dashboard"),
            "AllKeys has Dashboard group:\n{text}"
        );
        assert!(
            text.contains("PgUp") && text.contains("Scroll section up"),
            "{text}"
        );
        assert!(
            text.contains("PgDn") && text.contains("Scroll section down"),
            "{text}"
        );
        assert!(text.contains("Open item or unfold"), "{text}");
        assert!(text.contains("Resolve open need"), "{text}");
    }

    #[test]
    fn layout_menu_offers_zoom_swap_and_directional_border_resize_shortcuts() {
        for (key, shortcut) in [
            ('s', Shortcut::Swap),
            ('+', Shortcut::Grow),
            ('-', Shortcut::Shrink),
            ('z', Shortcut::ZoomPane),
            ('H', Shortcut::SwapPane(Direction::Left)),
            ('J', Shortcut::SwapPane(Direction::Down)),
            ('K', Shortcut::SwapPane(Direction::Up)),
            ('L', Shortcut::SwapPane(Direction::Right)),
            (
                'h',
                Shortcut::ResizePane {
                    side: Direction::Left,
                    growth: Growth::Grow,
                },
            ),
            (
                'j',
                Shortcut::ResizePane {
                    side: Direction::Down,
                    growth: Growth::Grow,
                },
            ),
            (
                'k',
                Shortcut::ResizePane {
                    side: Direction::Up,
                    growth: Growth::Grow,
                },
            ),
            (
                'l',
                Shortcut::ResizePane {
                    side: Direction::Right,
                    growth: Growth::Grow,
                },
            ),
            (
                '<',
                Shortcut::ResizePane {
                    side: Direction::Left,
                    growth: Growth::Shrink,
                },
            ),
            (
                'v',
                Shortcut::ResizePane {
                    side: Direction::Down,
                    growth: Growth::Shrink,
                },
            ),
            (
                '^',
                Shortcut::ResizePane {
                    side: Direction::Up,
                    growth: Growth::Shrink,
                },
            ),
            (
                '>',
                Shortcut::ResizePane {
                    side: Direction::Right,
                    growth: Growth::Shrink,
                },
            ),
        ] {
            let (menu, _) = stays(opened(
                own_view().with_pane_layout(PaneLayout::Split),
                Some('l'),
            ));
            assert_eq!(
                closed(menu.key(&char(key), luned::keys::SingleKeyShortcuts::Enabled)),
                Done::Shortcut(shortcut),
                "Layout menu key {key:?} maps to {shortcut:?}"
            );
        }
    }

    #[test]
    fn boxed_skill_selection_stays_distinct_with_and_without_colour() {
        let area = Rect::new(0, 0, 30, 6);
        let mut buffer = Buffer::empty(area);
        let lines = [
            skill_row("review", "", &[], None, true, 28),
            skill_row("other", "", &[], None, false, 28),
            skill_row("review", "", &[], Some(true), true, 28),
            skill_row("other", "", &[], Some(true), false, 28),
        ];
        boxed(&mut buffer, area, &rule("Skills", "", 28), &lines);
        for y in [1, 3] {
            assert_ne!(buffer[(7, y)].bg, buffer[(7, y + 1)].bg);
        }
        moonlight::assert_buffer_contrast(&buffer, "skill selection");
        moonlight::Look::Colourless.recolour(&mut buffer);
        for y in [1, 3] {
            assert_eq!(buffer[(1, y)].symbol(), "▸");
            assert_eq!(buffer[(1, y + 1)].symbol(), " ");
            assert!(buffer[(7, y)].modifier.contains(Modifier::REVERSED));
            assert!(!buffer[(7, y + 1)].modifier.contains(Modifier::REVERSED));
        }
    }

    #[test]
    fn skill_list_and_checklist_return_empty_when_rows_max_is_zero() {
        let ask = skills::AskId::first();
        let mut search = Search::new(main_dir(), ask, CLAUDE);
        assert!(search.fill(ask, CLAUDE, Ok(skills(&["review", "lint"]))));
        let checked = [lune_domain::flows::SkillName::parse("review").unwrap()];

        let (list_lines, list_spots) = skill_list(&search, 30, 0);
        assert_eq!(list_lines, Vec::new());
        assert_eq!(list_spots, Spots::default());

        let (check_lines, check_spots) = skill_checklist(&search, &checked, 30, 0);
        assert_eq!(check_lines, Vec::new());
        assert_eq!(check_spots, Spots::default());
    }

    #[test]
    fn skill_list_and_checklist_render_all_non_matched_listing_states() {
        let checked = [lune_domain::flows::SkillName::parse("review").unwrap()];
        let dim = Style::new().fg(moonlight::MUTE);
        let red = Style::new().fg(moonlight::RED);

        let ask = skills::AskId::first();
        let finding = Search::new(main_dir(), ask, CLAUDE);

        let mut failed = Search::new(main_dir(), ask, CLAUDE);
        assert!(failed.fill(ask, CLAUDE, Err("timed out".to_owned())));

        let mut empty = Search::new(main_dir(), ask, CLAUDE);
        assert!(empty.fill(ask, CLAUDE, Ok(Vec::new())));

        let mut no_match = Search::new(main_dir(), ask, CLAUDE);
        assert!(no_match.fill(ask, CLAUDE, Ok(skills(&["review"]))));
        no_match.push_str("zzzz");

        for (search, expected_text, expected_style) in [
            (&finding, " finding skills…", dim),
            (&failed, " timed out", red),
            (&empty, " no skills here", dim),
            (&no_match, " no match", dim),
        ] {
            let (list_lines, list_spots) = skill_list(search, 30, 3);
            assert_eq!(text(&list_lines), [expected_text]);
            assert_eq!(list_lines[0].style, expected_style);
            assert_eq!(list_spots, Spots::default());

            let (check_lines, check_spots) = skill_checklist(search, &checked, 30, 3);
            assert_eq!(text(&check_lines), [expected_text]);
            assert_eq!(check_lines[0].style, expected_style);
            assert_eq!(check_spots, Spots::default());
        }
    }

    #[test]
    fn skill_list_and_checklist_scroll_window_spots_and_checked_prefixes() {
        let ask = skills::AskId::first();
        let mut search = Search::new(main_dir(), ask, CLAUDE);
        assert!(search.fill(
            ask,
            CLAUDE,
            Ok(skills(&["alpha", "beta", "gamma", "delta"]))
        ));
        search.move_by(2);
        let checked = [
            lune_domain::flows::SkillName::parse("beta").unwrap(),
            lune_domain::flows::SkillName::parse("delta").unwrap(),
        ];

        let (list_lines, list_spots) = skill_list(&search, 30, 2);
        assert_eq!(
            text(&list_lines),
            ["  /beta  beta it", "▸ /gamma  gamma it"]
        );
        assert_eq!(list_lines[0].style.bg, None);
        assert_eq!(list_lines[1].style.bg, Some(BOX_HIGHLIGHT));
        assert_eq!(
            list_spots.at(Position::new(0, 0)).map(Name::as_str),
            Some("beta")
        );
        assert_eq!(
            list_spots.at(Position::new(29, 1)).map(Name::as_str),
            Some("gamma")
        );
        assert_eq!(list_spots.at(Position::new(30, 1)), None);

        let (check_lines, check_spots) = skill_checklist(&search, &checked, 30, 2);
        assert_eq!(
            text(&check_lines),
            ["  [x] /beta  beta it", "▸ [ ] /gamma  gamma it"]
        );
        assert_eq!(
            check_lines[0].spans[1].style,
            Style::new()
                .fg(moonlight::GREEN)
                .add_modifier(Modifier::BOLD)
        );
        assert_eq!(check_lines[0].style.bg, None);
        assert_eq!(
            check_lines[1].spans[1].style,
            Style::new().fg(moonlight::MUTE)
        );
        assert_eq!(check_lines[1].style.bg, Some(BOX_HIGHLIGHT));
        assert_eq!(
            check_spots.at(Position::new(0, 0)).map(Name::as_str),
            Some("beta")
        );
        assert_eq!(
            check_spots.at(Position::new(29, 1)).map(Name::as_str),
            Some("gamma")
        );
        assert_eq!(check_spots.at(Position::new(30, 1)), None);
    }

    #[test]
    fn skill_list_and_checklist_preserve_prefixes_at_narrow_widths() {
        let ask = skills::AskId::first();
        let mut search = Search::new(main_dir(), ask, CLAUDE);
        assert!(search.fill(ask, CLAUDE, Ok(skills(&["review", "lint"]))));
        let checked = [lune_domain::flows::SkillName::parse("review").unwrap()];

        let (list_zero, _) = skill_list(&search, 0, 2);
        assert_eq!(text(&list_zero), ["▸ ", "  "]);

        let (list_one, _) = skill_list(&search, 1, 2);
        assert_eq!(text(&list_one), ["▸ ", "  "]);

        let (list_four, _) = skill_list(&search, 4, 2);
        assert_eq!(text(&list_four), ["▸ /…", "  /…"]);

        let (check_four, _) = skill_checklist(&search, &checked, 4, 2);
        assert_eq!(text(&check_four), ["▸ [x] ", "  [ ] "]);

        let (check_five, _) = skill_checklist(&search, &checked, 5, 2);
        assert_eq!(text(&check_five), ["▸ [x] ", "  [ ] "]);

        let (check_eight, _) = skill_checklist(&search, &checked, 8, 2);
        assert_eq!(text(&check_eight), ["▸ [x] /…", "  [ ] /…"]);
    }

    #[test]
    fn boxed_lines_keeps_readable_contrast_in_every_theme() {
        let area = Rect::new(0, 0, 44, 7);
        let mut buffer = Buffer::empty(area);
        let title = rule("Commands", "Space", 42);
        let lines = vec![
            Line::from(vec![
                Span::styled(" r ", Style::new().fg(ACCENT)),
                Span::styled("Review ", Style::new().fg(NAME)),
                Span::styled("secondary", Style::new().fg(moonlight::MUTE)),
            ]),
            Line::from(vec![
                Span::styled(" err ", Style::new().fg(moonlight::RED)),
                Span::styled("link ", Style::new().fg(moonlight::BLUE)),
                Span::styled("tag", Style::new().fg(TAG)),
            ]),
        ];
        boxed(&mut buffer, area, &title, &lines);
        moonlight::assert_buffer_contrast(&buffer, "menu boxed_lines");
    }

    #[test]
    fn talk_hands_free_menu_label_shows_toggle_state() {
        for (on, expected) in [(false, "Hands-free (off)"), (true, "Hands-free (on)")] {
            let context = Context::of_machine(Machine::Local, Origin::Views).with_hands_free(on);
            assert_eq!(context.hands_free(), on);
            let tree = domain_tree(&context);
            let entries = tree
                .iter()
                .find_map(|entry| match entry {
                    RootEntry::Group {
                        domain: Domain::Talk,
                        entries,
                        ..
                    } => Some(entries),
                    _ => None,
                })
                .expect("Talk domain group present");
            let entry = entries
                .iter()
                .find(|entry| entry.action == Action::TalkHandsFree)
                .expect("TalkHandsFree entry present");
            assert_eq!(entry.label, expected);
        }
    }

    #[test]
    fn toggle_menu_labels_show_live_state() {
        use luned::accessibility::ToastScale;

        let label_in = |context: &Context, domain: Domain, action: Action| -> &'static str {
            let tree = domain_tree(context);
            let entries = tree
                .iter()
                .find_map(|entry| match entry {
                    RootEntry::Group {
                        domain: group,
                        entries,
                        ..
                    } if *group == domain => Some(entries),
                    _ => None,
                })
                .expect("domain group present");
            entries
                .iter()
                .find(|entry| entry.action == action)
                .expect("action entry present")
                .label
        };

        for (reduced, expected) in [
            (false, "Reduced motion (off)"),
            (true, "Reduced motion (on)"),
        ] {
            let context =
                Context::of_machine(Machine::Local, Origin::Views).with_reduced_motion(reduced);
            assert_eq!(context.reduced_motion(), reduced);
            assert_eq!(
                label_in(&context, Domain::Layout, Action::ToggleMotion),
                expected
            );
        }

        for (fading, expected) in [
            (Fading::After(ToastScale::DEFAULT), "Pause toasts (off)"),
            (Fading::Paused(ToastScale::DEFAULT), "Pause toasts (on)"),
            (Fading::Never, "Pause toasts (off in config)"),
        ] {
            let context =
                Context::of_machine(Machine::Local, Origin::Views).with_toasts_fading(fading);
            assert_eq!(context.toasts_fading(), fading);
            assert_eq!(
                label_in(&context, Domain::Log, Action::PauseToasts),
                expected
            );
        }

        for (speaks, expected) in [(false, "Speak answers (off)"), (true, "Speak answers (on)")] {
            let context =
                Context::of_machine(Machine::Local, Origin::Views).with_talk_speaks(speaks);
            assert_eq!(context.talk_speaks(), speaks);
            assert_eq!(
                label_in(&context, Domain::Talk, Action::TalkSpeaks),
                expected
            );
        }

        for (interrupts, expected) in [
            (false, "Interrupt reading (off)"),
            (true, "Interrupt reading (on)"),
        ] {
            let context =
                Context::of_machine(Machine::Local, Origin::Views).with_talk_interrupt(interrupts);
            assert_eq!(context.talk_interrupt(), interrupts);
            assert_eq!(
                label_in(&context, Domain::Talk, Action::TalkInterrupt),
                expected
            );
        }

        let project = Context::of_project(
            Machine::Local,
            ProjectTarget {
                project: project(),
                dir: Dir::parse("/tmp/lune").unwrap(),
            },
            Origin::Sidebar,
        );
        let scopes = [
            (
                Context::of_machine(Machine::Local, Origin::Sidebar),
                "machine",
            ),
            (project, "project"),
            (own_view(), "worktree"),
        ];
        for (base, scope) in scopes {
            for (state, expected) in [
                (MuteState::Unmuted, format!("Mute {scope}")),
                (MuteState::Muted, format!("Unmute {scope}")),
                (MuteState::Silenced, format!("Mute {scope} (silenced)")),
                (
                    MuteState::MutedAndSilenced,
                    format!("Unmute {scope} (silenced)"),
                ),
            ] {
                let context = base.clone().with_mute_state(state);
                assert_eq!(context.mute_state(), state);
                assert_eq!(
                    label_in(&context, Domain::Log, Action::ToggleMute),
                    expected
                );
            }
        }
    }

    #[test]
    fn voice_menu_hides_pause_and_stop_when_aloud_is_idle() {
        let idle = Context::of_machine(Machine::Local, Origin::Views);
        assert!(!idle.aloud_active());
        assert!(idle.offer(Action::ReadAloud).is_some());
        assert!(idle.offer(Action::ReadFaster).is_some());
        assert!(idle.offer(Action::ReadSlower).is_some());
        assert!(idle.offer(Action::NormalSpeed).is_some());
        assert!(idle.offer(Action::PauseAloud).is_none());
        assert!(idle.offer(Action::StopAloud).is_none());

        let active = idle.with_aloud_active(true);
        assert!(active.aloud_active());
        assert!(active.offer(Action::PauseAloud).is_some());
        assert!(active.offer(Action::StopAloud).is_some());
    }

    #[test]
    fn all_keys_reflects_single_key_shortcuts_mode() {
        let rendered = |mode: SingleKeyShortcuts| -> String {
            AllKeys::rows(80, mode)
                .iter()
                .map(std::string::ToString::to_string)
                .collect::<Vec<_>>()
                .join("\n")
        };

        let enabled = rendered(SingleKeyShortcuts::Enabled);
        assert!(enabled.contains("i / a / Enter"), "{enabled}");
        assert!(enabled.contains("Flash jump"), "{enabled}");
        assert!(
            enabled.contains("Close the view, worktree or project"),
            "{enabled}"
        );

        let disabled = rendered(SingleKeyShortcuts::Disabled);
        assert!(!disabled.contains("i / a / Enter"), "{disabled}");
        assert!(disabled.contains("Enter"), "{disabled}");
        assert!(disabled.contains("Space"), "{disabled}");
        assert!(disabled.contains("Tab"), "{disabled}");
        assert!(disabled.contains("off"), "{disabled}");

        let alt = rendered(SingleKeyShortcuts::Alt);
        assert!(alt.contains("Alt i / Alt a / Enter"), "{alt}");
        assert!(alt.contains("Alt q"), "{alt}");
        assert!(alt.contains("Alt x"), "{alt}");
        assert!(alt.contains("Alt D"), "{alt}");
        assert!(alt.contains("Alt s"), "{alt}");
        assert!(alt.contains("Alt f"), "{alt}");
        assert!(alt.contains("Alt m"), "{alt}");
        assert!(alt.contains("Alt 1"), "{alt}");
        assert!(alt.contains("Alt ?"), "{alt}");
        assert!(alt.contains("Alt h / Alt l"), "{alt}");
        assert!(alt.contains("Alt g t"), "{alt}");
        assert!(alt.contains("Alt g T"), "{alt}");
        assert!(alt.contains("Alt ) / Alt ("), "{alt}");
        assert!(alt.contains("Alt F"), "{alt}");
        assert!(alt.contains("Alt R"), "{alt}");

        let disabled_groups = AllKeys::groups(SingleKeyShortcuts::Disabled);
        for (group_name, disabled) in [
            ("Visual", "Space / palette"),
            ("Review", "Space / palette"),
            ("File", "off"),
            ("Dashboard", "Space / palette"),
            ("Board", "off"),
        ] {
            let rows = &disabled_groups
                .iter()
                .find(|(name, _)| *name == group_name)
                .expect("group exists")
                .1;
            assert!(
                rows.iter().any(|row| row.keys == disabled),
                "{group_name} shows {disabled} in Disabled mode"
            );
            for row in rows {
                let is_mark = [Relation::AWAITED_BY, Relation::WAITS_ON].contains(&&*row.keys);
                let is_single_char = !is_mark && row.keys.chars().count() == 1;
                assert!(
                    !is_single_char,
                    "{group_name} must not show bare char key {:?} in Disabled mode",
                    row.keys
                );
            }
        }
        let alt_groups = AllKeys::groups(SingleKeyShortcuts::Alt);
        let dashboard_rows = &alt_groups
            .iter()
            .find(|(name, _)| *name == "Dashboard")
            .expect("Dashboard group exists")
            .1;
        assert!(
            dashboard_rows
                .iter()
                .any(|row| row.keys == "Alt R" && row.does == "Resolve open need"),
            "Dashboard Resolve open need remaps to Alt R in Alt mode"
        );
        assert!(
            dashboard_rows
                .iter()
                .any(|row| row.keys == "Alt o" && row.does == "Pause or resume automation"),
            "Alt p reads aloud, so the Dashboard pauses with Alt o in Alt mode"
        );
    }

    #[test]
    fn pane_key_enforces_mode_and_remaps_voice_collisions() {
        use SingleKeyShortcuts::{Alt, Disabled, Enabled};
        const NONE: KeyModifiers = KeyModifiers::NONE;
        const SHIFT: KeyModifiers = KeyModifiers::SHIFT;
        const ALT: KeyModifiers = KeyModifiers::ALT;
        const CONTROL: KeyModifiers = KeyModifiers::CONTROL;
        let release = KeyEvent::new_with_kind(KeyCode::Char('j'), NONE, KeyEventKind::Release);
        assert_eq!(PaneKey::of(&release, Enabled), PaneKey::Other);

        let characters = [
            ('j', NONE, Enabled, PaneKey::Shortcut('j')),
            ('j', SHIFT, Enabled, PaneKey::Other),
            ('G', SHIFT, Enabled, PaneKey::Shortcut('G')),
            ('j', ALT, Enabled, PaneKey::Other),
            ('j', NONE, Alt, PaneKey::Other),
            ('j', ALT, Alt, PaneKey::Shortcut('j')),
            ('G', ALT.union(SHIFT), Alt, PaneKey::Shortcut('G')),
            ('r', ALT, Alt, PaneKey::Other),
            ('R', ALT.union(SHIFT), Alt, PaneKey::Shortcut('r')),
            ('R', ALT, Alt, PaneKey::Shortcut('r')),
            ('u', ALT, Alt, PaneKey::Other),
            ('z', ALT, Alt, PaneKey::Shortcut('u')),
            ('p', ALT, Alt, PaneKey::Other),
            ('o', ALT, Alt, PaneKey::Shortcut('p')),
        ];
        for (character, modifiers, mode, expected) in characters {
            let key = KeyEvent::new(KeyCode::Char(character), modifiers);
            assert_eq!(PaneKey::of(&key, mode), expected, "{key:?} {mode:?}");
        }
        for character in ['j', 'G', 'r', 'u', '?', 'R', 'z'] {
            for modifiers in [NONE, ALT] {
                let key = KeyEvent::new(KeyCode::Char(character), modifiers);
                assert_eq!(PaneKey::of(&key, Disabled), PaneKey::Other, "{key:?}");
            }
        }
        let of = |code, modifiers, mode| PaneKey::of(&KeyEvent::new(code, modifiers), mode);
        for mode in [Enabled, Alt, Disabled] {
            assert_eq!(of(KeyCode::Char('d'), CONTROL, mode), PaneKey::Ctrl('d'));
            assert_eq!(of(KeyCode::Down, NONE, mode), PaneKey::Bare(KeyCode::Down));
            assert_eq!(of(KeyCode::Down, SHIFT, mode), PaneKey::Other);
            assert_eq!(of(KeyCode::Tab, NONE, mode), PaneKey::Bare(KeyCode::Tab));
            for code in [KeyCode::Tab, KeyCode::BackTab] {
                assert_eq!(of(code, SHIFT, mode), PaneKey::Bare(KeyCode::BackTab));
            }
        }
    }

    #[test]
    fn pane_hints_name_the_keys_each_mode_takes() {
        use SingleKeyShortcuts::{Alt, Disabled, Enabled};
        let cases = [
            (
                " j/k move · Enter fold · r reload · D/Esc close",
                " Alt j/k move · Enter fold · Alt R reload · Alt D/Esc close",
                " Enter fold · Esc close",
            ),
            (
                " VISUAL · c comment · / search · dd close",
                " VISUAL · Alt c comment · Alt / search · Alt d d close",
                " VISUAL",
            ),
            (
                " i edit · Del delete ",
                " Alt i edit · Del delete ",
                " Del delete ",
            ),
            (" r · Esc", " Alt R · Esc", " Esc"),
            (" r reload · dd close", " Alt R reload · Alt d d close", ""),
        ];
        for (enabled, alt, disabled) in cases {
            assert_eq!(pane_hints(enabled, Enabled), enabled);
            assert_eq!(pane_hints(enabled, Alt), alt);
            assert_eq!(pane_hints(enabled, Disabled), disabled);
        }

        let presses = [('u', "to undo"), ('F', "to edit")];
        assert_eq!(
            press_hint(&presses, Enabled),
            " — press u to undo, F to edit"
        );
        assert_eq!(
            press_hint(&presses, Alt),
            " — press Alt z to undo, Alt F to edit"
        );
        assert_eq!(press_hint(&presses, Disabled), "");
        for mode in [Enabled, Alt, Disabled] {
            assert_eq!(
                crate::review_findings::comment_deleted_notice(mode),
                format!("comment deleted{}", press_hint(&[('u', "to undo")], mode))
            );
        }
    }

    #[test]
    fn overlay_dismisses_and_dismiss_hint_follow_shortcut_mode() {
        use SingleKeyShortcuts::{Alt, Disabled, Enabled};
        const NONE: KeyModifiers = KeyModifiers::NONE;
        const ALT: KeyModifiers = KeyModifiers::ALT;
        const CONTROL: KeyModifiers = KeyModifiers::CONTROL;
        const SHIFT: KeyModifiers = KeyModifiers::SHIFT;

        let press = |code, modifiers| KeyEvent::new(code, modifiers);
        let release = KeyEvent::new_with_kind(KeyCode::Enter, NONE, KeyEventKind::Release);
        let repeat = KeyEvent::new_with_kind(KeyCode::Enter, NONE, KeyEventKind::Repeat);
        let modifier_only = KeyEvent::new(
            KeyCode::Modifier(crossterm::event::ModifierKeyCode::LeftAlt),
            NONE,
        );

        for mode in [Enabled, Alt, Disabled] {
            for esc in [OverlayEsc::Closes, OverlayEsc::Reserved] {
                let esc_closes = esc == OverlayEsc::Closes;
                assert!(!overlay_dismisses(&release, mode, esc));
                assert!(!overlay_dismisses(&repeat, mode, esc));
                assert!(!overlay_dismisses(&modifier_only, mode, esc));
                assert_eq!(
                    overlay_dismisses(&press(KeyCode::Esc, NONE), mode, esc),
                    esc_closes,
                    "Esc in {mode:?} esc={esc:?}"
                );
                assert_eq!(
                    overlay_dismisses(&press(KeyCode::Esc, SHIFT), mode, esc),
                    esc_closes,
                    "Shift+Esc in {mode:?} esc={esc:?}"
                );
                assert_eq!(
                    overlay_dismisses(&press(KeyCode::Char('c'), CONTROL), mode, esc),
                    esc_closes,
                    "Ctrl+c in {mode:?} esc={esc:?}"
                );
                assert!(
                    overlay_dismisses(&press(KeyCode::Enter, NONE), mode, esc),
                    "Enter in {mode:?} esc={esc:?}"
                );
                assert!(
                    overlay_dismisses(&press(KeyCode::Char(' '), NONE), mode, esc),
                    "Space in {mode:?} esc={esc:?}"
                );
            }
        }

        for dismiss in [
            OverlayDismiss::AnyKey,
            OverlayDismiss::OtherKeys,
            OverlayDismiss::ExceptEsc,
        ] {
            assert!(dismiss.dismisses(&press(KeyCode::Char('j'), NONE), Enabled));
            assert!(dismiss.dismisses(&press(KeyCode::Char('q'), NONE), Enabled));
            assert!(!dismiss.dismisses(&press(KeyCode::Char('j'), NONE), Alt));
            assert!(!dismiss.dismisses(&press(KeyCode::Char('q'), NONE), Alt));
            assert!(dismiss.dismisses(&press(KeyCode::Char('q'), ALT), Alt));
            assert!(!dismiss.dismisses(&press(KeyCode::Char('j'), ALT), Alt));
            assert!(!dismiss.dismisses(&press(KeyCode::Char('j'), NONE), Disabled));
            assert!(!dismiss.dismisses(&press(KeyCode::Char('q'), NONE), Disabled));
            assert!(!dismiss.dismisses(&press(KeyCode::Char('q'), ALT), Disabled));
        }

        assert_eq!(OverlayDismiss::AnyKey.hint(Enabled), Hint::AnyKey);
        assert_eq!(OverlayDismiss::OtherKeys.hint(Enabled), Hint::AnyOtherKey);
        assert_eq!(OverlayDismiss::ExceptEsc.hint(Enabled), Hint::AnyOtherKey);
        for mode in [Alt, Disabled] {
            assert_eq!(OverlayDismiss::AnyKey.hint(mode), Hint::Esc);
            assert_eq!(OverlayDismiss::OtherKeys.hint(mode), Hint::Esc);
            assert_eq!(OverlayDismiss::ExceptEsc.hint(mode), Hint::Enter);
        }
    }

    #[test]
    fn new_agent_and_pull_choosing_edit_and_remember_launch_options_per_harness() {
        let enter = KeyEvent::from(KeyCode::Enter);
        let tab = KeyEvent::from(KeyCode::Tab);

        let (menu, _) = stays(opened(view_row(), Some('c')));
        let (menu, wants) = stays(menu.key(&char('n'), luned::keys::SingleKeyShortcuts::Enabled));
        assert_eq!(wants, InteractiveWants::Nothing);

        let (mut menu, wants) =
            stays(menu.key(&char('m'), luned::keys::SingleKeyShortcuts::Enabled));
        assert_eq!(wants, InteractiveWants::Nothing);
        assert!(menu.searching());
        for ch in "opus".chars() {
            menu = stays(menu.key(&char(ch), luned::keys::SingleKeyShortcuts::Enabled)).0;
        }
        let (menu, wants) = stays(menu.key(&enter, luned::keys::SingleKeyShortcuts::Enabled));
        assert_eq!(
            wants,
            InteractiveWants::KeepLaunch(
                Harness::ClaudeCode,
                LaunchOptions {
                    model: Some("opus".parse().unwrap()),
                    effort: None,
                    permission_mode: None,
                }
            )
        );

        let (menu, wants) = stays(menu.key(&char('e'), luned::keys::SingleKeyShortcuts::Enabled));
        let expected_effort = Effort::next_for_harness(None, Harness::ClaudeCode);
        assert_eq!(
            wants,
            InteractiveWants::KeepLaunch(
                Harness::ClaudeCode,
                LaunchOptions {
                    model: Some("opus".parse().unwrap()),
                    effort: expected_effort,
                    permission_mode: None,
                }
            )
        );

        let (menu, wants) = stays(menu.key(&char('p'), luned::keys::SingleKeyShortcuts::Enabled));
        assert_eq!(
            wants,
            InteractiveWants::KeepLaunch(
                Harness::ClaudeCode,
                LaunchOptions {
                    model: Some("opus".parse().unwrap()),
                    effort: expected_effort,
                    permission_mode: Some(PermissionMode::Supervised),
                }
            )
        );

        let (menu, wants) = stays(menu.key(&tab, luned::keys::SingleKeyShortcuts::Enabled));
        assert_eq!(wants, InteractiveWants::Keep(Harness::Pi));
        let pi_lines = text(
            &menu
                .lines(
                    40,
                    12,
                    SpinnerFrame::REST,
                    luned::keys::SingleKeyShortcuts::Enabled,
                )
                .0,
        );
        assert!(pi_lines.iter().any(|line| line.contains("Model: default")));
        assert!(pi_lines.iter().any(|line| line.contains("Mode: default")));

        let (menu, _) = stays(menu.key(&tab, luned::keys::SingleKeyShortcuts::Enabled));
        let (menu, _) = stays(menu.key(&tab, luned::keys::SingleKeyShortcuts::Enabled));
        let (menu, wants) = stays(menu.key(&tab, luned::keys::SingleKeyShortcuts::Enabled));
        assert_eq!(wants, InteractiveWants::Keep(Harness::ClaudeCode));
        let claude_lines = text(
            &menu
                .lines(
                    40,
                    12,
                    SpinnerFrame::REST,
                    luned::keys::SingleKeyShortcuts::Enabled,
                )
                .0,
        );
        assert!(claude_lines.iter().any(|line| line.contains("Model: opus")));
        assert!(
            claude_lines
                .iter()
                .any(|line| line.contains("Mode: Supervised"))
        );

        let done = closed(menu.key(&enter, luned::keys::SingleKeyShortcuts::Enabled));
        let Done::Open {
            opens: Opens::Command(argv),
            ..
        } = done
        else {
            panic!("expected Done::Open with Command, got {done:?}");
        };
        assert_eq!(
            argv.words(),
            vec![
                "claude",
                "--model",
                "opus",
                "--effort",
                expected_effort.unwrap().as_str(),
                "--permission-mode",
                "default",
            ]
        );

        let high: Effort = "high".parse().unwrap();
        let issue_link = Link::parse("https://github.com/cashubtc/cdk/issues/2736").unwrap();
        let mut choices = LaunchChoices::default();
        choices
            .pick(
                Harness::ClaudeCode,
                LaunchOptions {
                    model: Some("sonnet".parse().unwrap()),
                    effort: Some(high),
                    permission_mode: Some(PermissionMode::Auto),
                },
            )
            .unwrap();
        let pull_menu = InteractiveMenu::pull_with_launch(
            id(),
            view_row(),
            Work::Link(issue_link),
            Harness::ClaudeCode,
            choices,
        );
        let pull_lines = text(
            &pull_menu
                .lines(
                    40,
                    14,
                    SpinnerFrame::REST,
                    luned::keys::SingleKeyShortcuts::Enabled,
                )
                .0,
        );
        assert!(pull_lines.iter().any(|line| line.contains("Model: sonnet")));
        assert!(pull_lines.iter().any(|line| line.contains("Effort: high")));
        assert!(pull_lines.iter().any(|line| line.contains("Mode: Auto")));

        let (pull_menu, wants) =
            stays(pull_menu.key(&char('p'), luned::keys::SingleKeyShortcuts::Enabled));
        assert_eq!(
            wants,
            InteractiveWants::KeepLaunch(
                Harness::ClaudeCode,
                LaunchOptions {
                    model: Some("sonnet".parse().unwrap()),
                    effort: Some(high),
                    permission_mode: Some(PermissionMode::FullAccess),
                }
            )
        );
        let (making, _) =
            pulls(pull_menu.key(&char('t'), luned::keys::SingleKeyShortcuts::Enabled));
        assert!(making.pulling());
    }

    #[test]
    fn a_config_default_is_shown_as_one_and_an_explicit_pick_replaces_it() {
        let mut defaults = lune_domain::agent::LaunchPresets::default();
        let full = LaunchOptions {
            permission_mode: Some(PermissionMode::FullAccess),
            ..LaunchOptions::default()
        };
        defaults.set(Harness::ClaudeCode, full).unwrap();
        let choices = LaunchChoices::new(lune_domain::agent::LaunchPresets::default(), defaults);
        let (menu, _) = stays(Menu::acting_with_launch(
            id(),
            &view_row(),
            Action::NewAgent,
            Picked::ByYou(Harness::ClaudeCode),
            Begun::Menu,
            choices,
        ));
        for (width, shown) in [
            (40, " p  Mode: Full access (default)"),
            (31, " p  Mode: Full access"),
        ] {
            let lines = text(
                &menu
                    .lines(
                        width,
                        12,
                        SpinnerFrame::REST,
                        luned::keys::SingleKeyShortcuts::Enabled,
                    )
                    .0,
            );
            assert!(lines.iter().any(|line| line == shown), "{lines:?}");
        }
        let (menu, wants) = stays(menu.key(&char('p'), luned::keys::SingleKeyShortcuts::Enabled));
        let supervised = LaunchOptions {
            permission_mode: Some(PermissionMode::Supervised),
            ..LaunchOptions::default()
        };
        assert_eq!(
            wants,
            InteractiveWants::KeepLaunch(Harness::ClaudeCode, supervised)
        );
        let Done::Open {
            opens: Opens::Command(argv),
            ..
        } = closed(menu.key(
            &KeyEvent::from(KeyCode::Enter),
            luned::keys::SingleKeyShortcuts::Enabled,
        ))
        else {
            panic!("the agent opens beside the view");
        };
        assert_eq!(argv.words(), ["claude", "--permission-mode", "default"]);
    }

    #[test]
    fn a_pull_request_offers_no_launch_options_as_no_agent_of_yours_starts_on_it() {
        let mut menu = InteractiveMenu::pull(id(), view_row(), link(), CLAUDE);
        for key in ['m', 'e', 'p'] {
            let (next, wants) =
                stays(menu.key(&char(key), luned::keys::SingleKeyShortcuts::Enabled));
            assert_eq!(wants, InteractiveWants::Nothing);
            assert!(!next.searching());
            menu = next;
        }
    }

    #[test]
    fn a_typed_model_places_the_hardware_cursor_after_it() {
        let (menu, _) = stays(opened(view_row(), Some('c')));
        let (menu, _) = stays(menu.key(&char('n'), luned::keys::SingleKeyShortcuts::Enabled));
        let (mut menu, _) = stays(menu.key(&char('m'), luned::keys::SingleKeyShortcuts::Enabled));
        for typed in ["opus", &"x".repeat(80)] {
            assert!(menu.paste(typed));
            let area = Rect::new(0, 0, 60, 20);
            let mut buffer = Buffer::empty(area);
            let (_, _, cursor) = menu.draw(
                &mut buffer,
                area,
                UNIX_EPOCH,
                luned::keys::SingleKeyShortcuts::Enabled,
            );
            let cursor = cursor.expect("a typed model has a caret");
            assert_eq!(cursor.role, crate::cursor::CursorRole::TextInput);
            let Position { x, y } = cursor.position;
            let last = typed.chars().next_back().unwrap().to_string();
            assert_eq!(buffer[(x - 1, y)].symbol(), last);
            assert_eq!(buffer[(x, y)].symbol(), " ");
        }
    }

    #[test]
    fn a_pasted_model_too_long_to_hold_is_refused_and_not_cut() {
        let (menu, _) = stays(opened(view_row(), Some('c')));
        let (menu, _) = stays(menu.key(&char('n'), luned::keys::SingleKeyShortcuts::Enabled));
        let (mut menu, _) = stays(menu.key(&char('m'), luned::keys::SingleKeyShortcuts::Enabled));
        assert!(menu.paste(&"a".repeat(MODEL_BYTES_MAX * 2)));
        let (menu, wants) = stays(menu.key(
            &KeyEvent::from(KeyCode::Enter),
            luned::keys::SingleKeyShortcuts::Enabled,
        ));
        assert_eq!(wants, InteractiveWants::Nothing);
        assert!(menu.searching(), "the name stays to be mended");
        let lines = text(
            &menu
                .lines(
                    60,
                    14,
                    SpinnerFrame::REST,
                    luned::keys::SingleKeyShortcuts::Enabled,
                )
                .0,
        );
        assert!(
            lines.iter().any(|line| line.contains("model exceeds")),
            "{lines:?}"
        );
        let (menu, _) = stays(menu.key(
            &KeyEvent::from(KeyCode::Esc),
            luned::keys::SingleKeyShortcuts::Enabled,
        ));
        assert!(!menu.searching());
    }

    #[test]
    fn what_was_left_unsaid_is_filled_from_the_kept_picks() {
        let full = LaunchOptions {
            permission_mode: Some(PermissionMode::FullAccess),
            ..LaunchOptions::default()
        };
        let mut choices = LaunchChoices::default();
        choices.pick(CLAUDE, full.clone()).unwrap();
        let unsaid = Pulls::of(Pull::Agent, CLAUDE).unwrap();
        assert_eq!(unsaid.launching(&choices), Pulls::Agent(CLAUDE, full));
        let supervised = LaunchOptions {
            permission_mode: Some(PermissionMode::Supervised),
            ..LaunchOptions::default()
        };
        let said = Pulls::Agent(CLAUDE, supervised.clone());
        assert_eq!(said.launching(&choices), Pulls::Agent(CLAUDE, supervised));
    }

    #[test]
    fn filter_clear_hint_adapts_to_single_key_shortcuts_mode() {
        assert_eq!(filter_clear_hint(SingleKeyShortcuts::Enabled), "p clears");
        assert_eq!(filter_clear_hint(SingleKeyShortcuts::Alt), "Alt+f clears");
        assert_eq!(
            filter_clear_hint(SingleKeyShortcuts::Disabled),
            "Space p f clears"
        );
    }

    #[test]
    fn layout_menu_gates_pane_actions_on_multi_pane_and_zoom_state() {
        let pane_mutators = [
            Action::SwapLeft,
            Action::SwapDown,
            Action::SwapUp,
            Action::SwapRight,
            Action::GrowLeft,
            Action::GrowDown,
            Action::GrowUp,
            Action::GrowRight,
            Action::ShrinkLeft,
            Action::ShrinkDown,
            Action::ShrinkUp,
            Action::ShrinkRight,
        ];

        let single = own_view().with_pane_layout(PaneLayout::Single);
        assert!(single.offer(Action::ZoomPane).is_none());
        assert!(single.offer(Action::TakeSize).is_none());
        let nested = single
            .clone()
            .with_foreign_size(Some(ForeignSize::InTerminal));
        assert!(nested.offer(Action::TakeSize).is_none());
        let foreign_terminal = single
            .clone()
            .with_foreign_size(Some(ForeignSize::CanTake { can_type: true }));
        assert!(matches!(
            foreign_terminal.offer(Action::TakeSize),
            Some(Offer::Shortcut(Shortcut::TakeSize))
        ));
        let foreign_non_terminal = single
            .clone()
            .with_foreign_size(Some(ForeignSize::CanTake { can_type: false }));
        assert!(matches!(
            foreign_non_terminal.offer(Action::TakeSize),
            Some(Offer::Shortcut(Shortcut::TakeSize))
        ));
        for action in pane_mutators {
            assert!(
                single.offer(action).is_none(),
                "single-pane tab hides {action:?}"
            );
        }

        let split = own_view().with_pane_layout(PaneLayout::Split);
        assert!(split.offer(Action::ZoomPane).is_some());
        for action in pane_mutators {
            assert!(
                split.offer(action).is_some(),
                "multi-pane unzoomed tab offers {action:?}"
            );
        }

        let zoomed = own_view().with_pane_layout(PaneLayout::Zoomed);
        assert!(
            zoomed.offer(Action::ZoomPane).is_some(),
            "zoomed tab still offers unzoom"
        );
        for action in pane_mutators {
            assert!(
                zoomed.offer(action).is_none(),
                "zoomed tab hides {action:?}"
            );
        }
    }

    #[test]
    fn overnight_confirm_rejects_empty_and_mismatched_bulk_targets() {
        let issue = GitHubIssuePage::parse("https://github.com/o/r/issues/7").unwrap();
        let remote = Machine::Remote("box".parse().unwrap());
        let one = NonZeroUsize::new(1).unwrap();
        let two = NonZeroUsize::new(2).unwrap();

        assert!(
            OvernightConfirm::clear_filtered(Machine::Local, Vec::new(), "lune".to_owned())
                .is_none()
        );
        assert!(
            OvernightConfirm::clear_filtered(Machine::Local, vec![issue.clone()], "  ".to_owned())
                .is_none()
        );
        let filtered =
            OvernightConfirm::clear_filtered(Machine::Local, vec![issue], "lune".to_owned())
                .unwrap();
        assert_eq!(filtered.context_machine(), &Machine::Local);

        assert!(OvernightConfirm::prune(BTreeSet::new(), one).is_none());
        let both = BTreeSet::from([remote.clone(), Machine::Local]);
        assert!(OvernightConfirm::prune(both.clone(), one).is_none());
        let pruned = OvernightConfirm::prune(both, two).unwrap();
        assert_eq!(pruned.context_machine(), &Machine::Local);
        assert!(pruned.prompt().contains("across 2 machines"));
        assert_eq!(
            pruned.done(),
            Done::PruneOvernightQueues {
                machines: vec![Machine::Local, remote],
            }
        );
    }

    #[test]
    fn dictate_is_offered_in_voice_menu_only_when_a_dictation_target_exists() {
        let without_target = view_row();
        assert!(without_target.offer(Action::Dictate).is_none());
        let (menu, _) = stays(opened(without_target, Some('v')));
        let hidden = text(
            &menu
                .lines(
                    40,
                    12,
                    SpinnerFrame::REST,
                    luned::keys::SingleKeyShortcuts::Enabled,
                )
                .0,
        );
        assert!(
            !hidden.iter().any(|line| line.contains(" d  Dictate")),
            "{hidden:?}"
        );

        let context = view_row().with_dictation_target(true);
        assert_eq!(context.action_label(Action::Dictate), "Dictate");
        let (menu, wants) = stays(opened(context, Some('v')));
        assert_eq!(wants, InteractiveWants::Nothing);
        let lines = text(
            &menu
                .lines(
                    40,
                    12,
                    SpinnerFrame::REST,
                    luned::keys::SingleKeyShortcuts::Enabled,
                )
                .0,
        );
        assert!(
            lines.iter().any(|line| line.contains(" d  Dictate")),
            "{lines:?}"
        );
        assert_eq!(
            closed(menu.key(&char('d'), luned::keys::SingleKeyShortcuts::Enabled)),
            Done::Shortcut(Shortcut::Dictate)
        );
    }

    #[test]
    fn a_mute_names_and_reaches_what_the_menu_was_opened_on() {
        let machine = Context::of_machine(Machine::Local, Origin::Views);
        let in_worktree = Within::Worktree(project().id(), WorktreeId::of(1).unwrap());
        for (context, label, within) in [
            (machine, "Mute machine", Within::Machine),
            (
                session_row(),
                "Mute project",
                Within::Project(project().id()),
            ),
            (own_view(), "Mute worktree", in_worktree),
        ] {
            let on = context.machine().clone();
            let (menu, _) = stays(opened(context, Some('n')));
            let lines = text(
                &menu
                    .lines(
                        40,
                        14,
                        SpinnerFrame::REST,
                        luned::keys::SingleKeyShortcuts::Enabled,
                    )
                    .0,
            );
            assert!(
                lines
                    .iter()
                    .any(|line| line.contains(&format!(" m  {label}"))),
                "{lines:?}"
            );
            assert_eq!(
                closed(menu.key(&char('m'), luned::keys::SingleKeyShortcuts::Enabled)),
                Done::ToggleMute { on, within }
            );
        }
    }

    #[test]
    fn git_menu_offers_source_control_inspect_without_changing_other_intents() {
        let context = view_row();
        assert!(context.offer(Action::SourceControl).is_some());
        let (menu, wants) = stays(opened(context, Some('g')));
        assert_eq!(wants, InteractiveWants::Nothing);
        let lines = text(
            &menu
                .lines(
                    40,
                    14,
                    SpinnerFrame::REST,
                    luned::keys::SingleKeyShortcuts::Enabled,
                )
                .0,
        );
        assert!(
            lines.iter().any(|line| line.contains(" s  Source control")),
            "{lines:?}"
        );
        assert!(matches!(
            closed(menu.key(&char('s'), luned::keys::SingleKeyShortcuts::Enabled)),
            Done::SourceControl {
                on: Machine::Local,
                intent: SourceControlIntent::Inspect,
                ..
            }
        ));

        for (key_ch, expected) in [
            ('m', SourceControlIntent::Commit),
            ('u', SourceControlIntent::Push),
            ('n', SourceControlIntent::CreatePull),
        ] {
            let (git_menu, _) = stays(opened(view_row(), Some('g')));
            assert!(matches!(
                closed(git_menu.key(&char(key_ch), luned::keys::SingleKeyShortcuts::Enabled)),
                Done::SourceControl {
                    on: Machine::Local,
                    intent,
                    ..
                } if intent == expected
            ));
        }
    }

    #[test]
    fn prompt_and_project_query_support_mid_line_cursor_editing_and_keep_empty_backspace_open() {
        let left = KeyEvent::from(KeyCode::Left);
        let right = KeyEvent::from(KeyCode::Right);
        let home = KeyEvent::from(KeyCode::Home);
        let end = KeyEvent::from(KeyCode::End);
        let delete = KeyEvent::from(KeyCode::Delete);
        let bs = KeyEvent::from(KeyCode::Backspace);
        let ctrl_a = KeyEvent::new(KeyCode::Char('a'), KeyModifiers::CONTROL);
        let ctrl_e = KeyEvent::new(KeyCode::Char('e'), KeyModifiers::CONTROL);
        let ctrl_k = KeyEvent::new(KeyCode::Char('k'), KeyModifiers::CONTROL);
        let ctrl_u = KeyEvent::new(KeyCode::Char('u'), KeyModifiers::CONTROL);
        let ctrl_w = KeyEvent::new(KeyCode::Char('w'), KeyModifiers::CONTROL);

        let mut query = ProjectQuery::default();
        query.paste("fix typo");
        assert_eq!(query.as_str(), "fix typo");
        assert_eq!(query.edit(&ctrl_w), QueryKey::Changed);
        assert_eq!(query.as_str(), "fix ");
        assert_eq!(query.edit(&ctrl_a), QueryKey::Unchanged);
        assert_eq!(query.edit(&bs), QueryKey::Unchanged);
        assert_eq!(query.edit(&delete), QueryKey::Changed);
        assert_eq!(query.as_str(), "ix ");
        assert_eq!(query.edit(&char('f')), QueryKey::Changed);
        assert_eq!(query.as_str(), "fix ");
        assert_eq!(query.edit(&ctrl_e), QueryKey::Unchanged);
        query.paste("now");
        assert_eq!(query.as_str(), "fix now");
        assert_eq!(query.edit(&left), QueryKey::Unchanged);
        assert_eq!(query.edit(&left), QueryKey::Unchanged);
        assert_eq!(query.edit(&ctrl_k), QueryKey::Changed);
        assert_eq!(query.as_str(), "fix n");
        assert_eq!(query.edit(&ctrl_u), QueryKey::Changed);
        assert_eq!(query.as_str(), "");

        let project = ProjectRow::new("alpha", 7);
        let mut prompt = Prompt::branch(project);
        let mut agent = Picked::ByYou(CLAUDE);
        let step = |prompt: Prompt, key: &KeyEvent, agent: &mut Picked| match prompt.key(
            key,
            &Machine::Local,
            agent,
        ) {
            Prompted::Typing(next) => next,
            other => panic!("expected Prompted::Typing, got {other:?}"),
        };

        prompt.paste("feat/brnch");
        prompt = step(prompt, &left, &mut agent);
        prompt = step(prompt, &left, &mut agent);
        prompt = step(prompt, &left, &mut agent);
        prompt = step(prompt, &char('a'), &mut agent);
        assert_eq!(prompt.typed(), "feat/branch");
        assert_eq!(prompt.typed_row(40).1, 9);

        prompt = step(prompt, &home, &mut agent);
        assert_eq!(prompt.typed_row(40).1, 1);
        prompt = step(prompt, &bs, &mut agent);
        assert_eq!(prompt.typed(), "feat/branch");
        prompt = step(prompt, &right, &mut agent);
        assert_eq!(prompt.typed_row(40).1, 2);
        prompt = step(prompt, &end, &mut agent);
        assert_eq!(prompt.typed_row(40).1, 12);

        let (menu, _) = stays(opened(view_row(), Some('m')));
        let (menu, _) = stays(menu.key(&char('a'), luned::keys::SingleKeyShortcuts::Enabled));
        let (mut menu, _) = stays(menu.key(&bs, luned::keys::SingleKeyShortcuts::Enabled));
        assert!(matches!(menu.stage, InteractiveStage::Typing { .. }));
        assert!(menu.paste("abcdefghijkl"));
        let (lines_end, _, _, cursor_end) = menu.lines(
            10,
            6,
            SpinnerFrame::REST,
            luned::keys::SingleKeyShortcuts::Enabled,
        );
        assert_eq!(text(&lines_end)[1], " efghijkl");
        assert_eq!(cursor_end, Some((1, 9)));

        let (menu, _) = stays(menu.key(&home, luned::keys::SingleKeyShortcuts::Enabled));
        let (lines_home, _, _, cursor_home) = menu.lines(
            10,
            6,
            SpinnerFrame::REST,
            luned::keys::SingleKeyShortcuts::Enabled,
        );
        assert_eq!(text(&lines_home)[1], " abcdefghi");
        assert_eq!(cursor_home, Some((1, 1)));
    }

    #[test]
    fn a_paste_that_adds_nothing_keeps_what_is_wrong_on_screen() {
        let prompt = Prompt::branch(ProjectRow::new("alpha", 7));
        let mut agent = PICKED;
        let Prompted::Typing(mut prompt) =
            prompt.key(&KeyCode::Enter.into(), &Machine::Local, &mut agent)
        else {
            panic!("a branch with no name keeps the prompt open");
        };
        assert!(matches!(prompt.says(), Says::Wrong(_)));
        prompt.paste("\n");
        assert!(matches!(prompt.says(), Says::Wrong(_)));
        prompt.paste("x");
        assert!(matches!(prompt.says(), Says::Hint(_)));
    }

    fn full_diff_panel() -> ActivePane {
        ActivePane::DiffPanel(DiffPanelContext {
            has_comments: true,
            rows: Some(DiffPanelRows {
                on_comment: true,
                can_undo: true,
            }),
        })
    }

    fn review_diff(has_comments: bool, focus: ReviewDiffFocus) -> ActivePane {
        ActivePane::Review {
            findings: ReviewFindingsContext::None,
            diff: ReviewDiffContext {
                has_comments,
                focus,
            },
        }
    }

    fn full_review_diff() -> ActivePane {
        let cursor = ReviewDiffCursor::OnLine {
            has_comment: true,
            can_undo: true,
        };
        review_diff(
            true,
            ReviewDiffFocus::Diff {
                cursor,
                has_excerpt: true,
                has_search: true,
            },
        )
    }

    const DIFF_PANEL_ACTIONS: [Action; 9] = [
        Action::DiffPanelReload,
        Action::DiffPanelNextFile,
        Action::DiffPanelPrevFile,
        Action::DiffPanelToggleSelect,
        Action::DiffPanelAddComment,
        Action::DiffPanelEditComment,
        Action::DiffPanelBrowseComments,
        Action::DiffPanelSendComments,
        Action::DiffPanelUndoDeleteComment,
    ];

    const REVIEW_DIFF_ACTIONS: [Action; 19] = [
        Action::ReviewReloadDiff,
        Action::ReviewAddComment,
        Action::ReviewEditComment,
        Action::ReviewBrowseComments,
        Action::ReviewSendComments,
        Action::ReviewUndoDeleteComment,
        Action::ReviewNextHunk,
        Action::ReviewPrevHunk,
        Action::ReviewNextFile,
        Action::ReviewPrevFile,
        Action::ReviewToggleLayout,
        Action::ReviewToggleFileTree,
        Action::ReviewMarkFileViewed,
        Action::ReviewToggleSelect,
        Action::ReviewSearchDiff,
        Action::ReviewNextMatch,
        Action::ReviewPrevMatch,
        Action::ReviewExplainSelection,
        Action::ReviewAskSelection,
    ];

    const SCROLLBACK_ACTIONS: [Action; 11] = [
        Action::ScrollbackSearch,
        Action::ScrollbackNextMatch,
        Action::ScrollbackPrevMatch,
        Action::ScrollbackSelectChar,
        Action::ScrollbackSelectLine,
        Action::ScrollbackYank,
        Action::ScrollbackTop,
        Action::ScrollbackBottom,
        Action::ScrollbackNextWord,
        Action::ScrollbackPrevWord,
        Action::ScrollbackTextFlash,
    ];

    fn fitting(pane: ActivePane, actions: &[Action]) -> Vec<Action> {
        let context = own_view().with_pane(pane);
        let fits = actions.iter().filter(|action| context.fits(**action));
        fits.copied().collect()
    }

    #[test]
    fn pane_actions_are_gated_by_active_pane_and_state() {
        const DASHBOARD_AUTOMATION_ACTIONS: [Action; 2] = [
            Action::DashboardToggleAutomationPause,
            Action::DashboardRunAutomationNow,
        ];
        const FILE_ACTIONS: [Action; 4] = [
            Action::FileEdit,
            Action::FileSearch,
            Action::FileNextMatch,
            Action::FilePrevMatch,
        ];
        let every: Vec<Action> = [
            &DIFF_PANEL_ACTIONS[..],
            &REVIEW_DIFF_ACTIONS[..],
            &SCROLLBACK_ACTIONS[..],
            &DASHBOARD_AUTOMATION_ACTIONS[..],
            &FILE_ACTIONS[..],
            &[
                Action::DashboardResolveNeed,
                Action::ClearOvernightOrders,
                Action::InboxResolveNeed,
                Action::InboxRefresh,
                Action::InboxToggleActivity,
                Action::InboxCycleActivityFilter,
            ],
        ]
        .concat();
        let full_scrollback = ActivePane::Scrollback(ScrollbackContext {
            selecting: true,
            has_search: true,
        });
        for (pane, owned) in [
            (ActivePane::Plain, &[][..]),
            (
                ActivePane::Findings(ReviewFindingsContext::OnFinding),
                &[][..],
            ),
            (full_diff_panel(), &DIFF_PANEL_ACTIONS[..]),
            (full_review_diff(), &REVIEW_DIFF_ACTIONS[..]),
            (full_scrollback, &SCROLLBACK_ACTIONS[..]),
            (
                ActivePane::DashboardNeed,
                &[Action::DashboardResolveNeed][..],
            ),
            (
                ActivePane::DashboardAutomation,
                &DASHBOARD_AUTOMATION_ACTIONS[..],
            ),
            (
                ActivePane::File(FilePaneContext::NonText),
                &[Action::FileEdit][..],
            ),
            (
                ActivePane::File(FilePaneContext::Text { has_matches: false }),
                &[Action::FileEdit, Action::FileSearch][..],
            ),
            (
                ActivePane::File(FilePaneContext::Text { has_matches: true }),
                &FILE_ACTIONS[..],
            ),
            (
                ActivePane::WaitingOrders,
                &[Action::ClearOvernightOrders][..],
            ),
            (
                ActivePane::Inbox(InboxPaneContext::Inbox { need: None }),
                &[Action::InboxRefresh, Action::InboxToggleActivity][..],
            ),
            (
                ActivePane::Inbox(InboxPaneContext::Inbox {
                    need: Some(NonZeroU32::new(7).unwrap()),
                }),
                &[
                    Action::InboxResolveNeed,
                    Action::InboxRefresh,
                    Action::InboxToggleActivity,
                ][..],
            ),
            (
                ActivePane::Inbox(InboxPaneContext::Activity),
                &[
                    Action::InboxRefresh,
                    Action::InboxToggleActivity,
                    Action::InboxCycleActivityFilter,
                ][..],
            ),
        ] {
            assert_eq!(fitting(pane, &every), owned, "{pane:?}");
        }

        let empty_panel = ActivePane::DiffPanel(DiffPanelContext {
            has_comments: false,
            rows: None,
        });
        assert_eq!(
            fitting(empty_panel, &DIFF_PANEL_ACTIONS),
            [Action::DiffPanelReload]
        );

        let unloaded = review_diff(false, ReviewDiffFocus::Unloaded);
        assert_eq!(
            fitting(unloaded, &REVIEW_DIFF_ACTIONS),
            [Action::ReviewReloadDiff]
        );
        assert_eq!(
            fitting(
                review_diff(true, ReviewDiffFocus::Tree),
                &REVIEW_DIFF_ACTIONS
            ),
            [
                Action::ReviewReloadDiff,
                Action::ReviewBrowseComments,
                Action::ReviewToggleFileTree,
                Action::ReviewMarkFileViewed,
            ]
        );
        let selecting = ReviewDiffFocus::Diff {
            cursor: ReviewDiffCursor::Selecting,
            has_excerpt: true,
            has_search: false,
        };
        let while_selecting = fitting(review_diff(true, selecting), &REVIEW_DIFF_ACTIONS);
        for withheld in [
            Action::ReviewEditComment,
            Action::ReviewUndoDeleteComment,
            Action::ReviewNextMatch,
            Action::ReviewPrevMatch,
        ] {
            assert!(!while_selecting.contains(&withheld), "{withheld:?}");
        }
        assert!(while_selecting.contains(&Action::ReviewExplainSelection));

        let idle = ActivePane::Scrollback(ScrollbackContext {
            selecting: false,
            has_search: false,
        });
        let while_idle = fitting(idle, &SCROLLBACK_ACTIONS);
        for withheld in [
            Action::ScrollbackNextMatch,
            Action::ScrollbackPrevMatch,
            Action::ScrollbackYank,
        ] {
            assert!(!while_idle.contains(&withheld), "{withheld:?}");
        }
        assert_eq!(while_idle.len(), SCROLLBACK_ACTIONS.len() - 3);

        let on_a_review = worktree_on(Machine::Local).with_pane(full_review_diff());
        assert!(on_a_review.fits(Action::ReviewReloadFindings));
    }

    #[test]
    fn disabled_mode_keys_with_a_menu_action_name_the_menu() {
        let disabled_groups = AllKeys::groups(SingleKeyShortcuts::Disabled);
        for (group_name, expected_desc) in [
            ("Flows", "Hold a flow of Up next"),
            ("Overnight queue", "Clear orders that need you"),
            ("Reviews", "Show or hide hidden reviews"),
            ("Inbox", "Mark need done"),
            ("Inbox", "Refresh feed"),
            ("Inbox", "Toggle Activity feed"),
            ("Inbox", "Cycle Activity filter"),
            ("Visual", "Search scrollback"),
            ("Review", "Explain selected lines"),
            ("Dashboard", "Resolve open need"),
            ("Dashboard", "Pause or resume automation"),
            ("Dashboard", "Run automation now"),
            ("File", "Search the file"),
            ("File", "Next match, match before"),
            ("File", "Edit at this line in $EDITOR"),
        ] {
            let rows = &disabled_groups
                .iter()
                .find(|(name, _)| *name == group_name)
                .expect("group exists")
                .1;
            let row = rows
                .iter()
                .find(|row| row.does.contains(expected_desc))
                .unwrap_or_else(|| panic!("missing {expected_desc} in {group_name}"));
            assert_eq!(row.keys, "Space / palette", "{group_name}: {}", row.does);
        }
    }

    #[test]
    fn promote_scratch_checks_project_kind_not_folder_path() {
        let scratch_looking_dir = Dir::parse("/tmp/lune/.scratch/2026-12-26-fake").unwrap();
        let plain = Context::of_project(
            Machine::Local,
            ProjectTarget {
                project: ProjectRow::new("fake", 10),
                dir: scratch_looking_dir.clone(),
            },
            Origin::Sidebar,
        );
        assert!(!plain.fits(Action::PromoteScratch));

        let real_scratch = Context::of_project(
            Machine::Local,
            ProjectTarget {
                project: ProjectRow::new_scratch("real", 11),
                dir: scratch_looking_dir,
            },
            Origin::Sidebar,
        );
        assert!(real_scratch.fits(Action::PromoteScratch));
    }

    #[test]
    fn flow_harness_and_overnight_order_respect_single_key_shortcuts_modes() {
        use crate::sections::OvernightOrderState;
        use luned::keys::SingleKeyShortcuts::{Alt, Disabled, Enabled};

        let label = |text: &str| lune_domain::flows::FlowLabel::parse("label", text).unwrap();
        let mut worktree = worktree_row_data();
        worktree.flow = Some(Box::new(FlowRow {
            harness_reason: None,
            stage_kind: None,
            place: None,
            label: None,
            title: None,
            harness: Some(lune_domain::agent::Harness::ClaudeCode),
            harness_next: None,
            flow_name: label("default"),
            mode: FlowMode::Unattended,
            step: StepAt::of(1, 4).unwrap(),
            stage_label: label("implement"),
            stage_skills: None,
            badge: "1/4 implement".to_owned(),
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
            controls: vec![FlowControl::Resume],
            step_limits: None,
            landing: false,
            overnight: true,
            since: None,
            pending_land_hold: None,
            land_hold_editable: false,
            up_next: None,
            start_after: None,
            land_after: None,
        }));
        let ctx = Context::of_worktree(
            Machine::Local,
            directory("/w/lune"),
            worktree,
            Origin::Sidebar,
        );
        let InteractiveDid::Interactive(menu, _) = Menu::acting(
            MenuId::of(1),
            &ctx,
            Action::FlowResumeWithHarness,
            Picked::ByYou(Harness::ClaudeCode),
            Begun::Menu,
        ) else {
            panic!("expected FlowHarness menu");
        };

        let alt_lines = text(&menu.lines(56, 12, SpinnerFrame::REST, Alt).0).join("\n");
        assert!(alt_lines.contains("Alt c"), "{alt_lines}");
        assert!(alt_lines.contains("Alt o"), "{alt_lines}");
        let (disabled_rendered, disabled_spots, _, _) =
            menu.lines(56, 12, SpinnerFrame::REST, Disabled);
        let disabled_lines = text(&disabled_rendered).join("\n");
        assert!(disabled_lines.contains("<ENTER>"), "{disabled_lines}");
        let agy_row = disabled_rendered
            .iter()
            .position(|line| line.to_string().contains("agy"))
            .expect("agy row rendered");
        let agy_pos = Position::new(4, u16::try_from(agy_row).unwrap());
        assert_eq!(
            disabled_spots.at(agy_pos),
            Some(&Choice::FlowHarness(FlowHarness::Antigravity))
        );
        let pi_row = disabled_rendered
            .iter()
            .position(|line| line.to_string().contains("pi"))
            .expect("pi row rendered");
        let pi_pos = Position::new(4, u16::try_from(pi_row).unwrap());
        assert_eq!(disabled_spots.at(pi_pos), None);

        let (menu, _) = stays(menu.pick_flow_harness(FlowHarness::Pi));
        let (menu, _) = stays(menu.key(&KeyEvent::from(KeyCode::Char('c')), Disabled));
        let (menu, _) = stays(menu.key(&KeyEvent::from(KeyCode::Char('c')), Alt));
        let (menu, _) = stays(menu.key(&KeyEvent::from(KeyCode::Down), Disabled));
        let InteractiveDid::Closed(Done::ControlFlow {
            harness: Some(picked),
            ..
        }) = menu.key(&KeyEvent::from(KeyCode::Enter), Disabled)
        else {
            panic!("Enter picks selected allowed harness in Disabled mode");
        };
        assert_eq!(picked, FlowHarness::Antigravity);
        assert!(picked.allowed_for_overnight());

        let InteractiveDid::Interactive(click_menu, _) = Menu::acting(
            MenuId::of(10),
            &ctx,
            Action::FlowResumeWithHarness,
            Picked::ByYou(Harness::ClaudeCode),
            Begun::Menu,
        ) else {
            panic!("expected FlowHarness menu");
        };
        assert!(matches!(
            click_menu.pick_flow_harness(FlowHarness::Antigravity),
            InteractiveDid::Closed(Done::ControlFlow {
                harness: Some(FlowHarness::Antigravity),
                ..
            })
        ));

        let make_order = || OvernightOrderEntry {
            on: Machine::Local,
            repo: "acme/widget".to_owned(),
            issue: GitHubIssuePage::parse("https://github.com/acme/widget/issues/7").unwrap(),
            night: "2026-04-12".to_owned(),
            state: OvernightOrderState::Left("stopped".to_owned()),
        };
        let waiting_ctx = Context::of_machine(Machine::Local, Origin::Sidebar)
            .with_pane(ActivePane::WaitingOrders);
        let order_menu = InteractiveMenu::overnight_order(MenuId::of(2), waiting_ctx, make_order());

        let disabled_order =
            text(&order_menu.lines(60, 12, SpinnerFrame::REST, Disabled).0).join("\n");
        assert!(disabled_order.contains("Enter"), "{disabled_order}");
        assert!(disabled_order.contains("Ctrl y"), "{disabled_order}");
        assert!(disabled_order.contains("Del"), "{disabled_order}");
        assert!(disabled_order.contains("Ctrl p"), "{disabled_order}");

        let (order_menu, _) = stays(order_menu.key(&KeyEvent::from(KeyCode::Char('o')), Disabled));
        let (order_menu, _) = stays(order_menu.key(&KeyEvent::from(KeyCode::Char('y')), Disabled));
        let (order_menu, _) = stays(order_menu.key(&KeyEvent::from(KeyCode::Char('d')), Disabled));
        let (order_menu, _) = stays(order_menu.key(
            &KeyEvent::new(KeyCode::Char('P'), KeyModifiers::SHIFT),
            Disabled,
        ));
        let (confirm_menu, _) = stays(order_menu.key(&KeyEvent::from(KeyCode::Delete), Disabled));
        let confirm_text =
            text(&confirm_menu.lines(60, 12, SpinnerFrame::REST, Disabled).0).join("\n");
        assert!(confirm_text.contains("<Ctrl y>"), "{confirm_text}");
        let (confirm_menu, _) =
            stays(confirm_menu.key(&KeyEvent::from(KeyCode::Char('y')), Disabled));
        assert!(matches!(
            confirm_menu.key(
                &KeyEvent::new(KeyCode::Char('y'), KeyModifiers::CONTROL),
                Disabled,
            ),
            InteractiveDid::Closed(Done::RemoveOvernightOrder { .. })
        ));

        let alt_menu = InteractiveMenu::overnight_order(
            MenuId::of(3),
            Context::of_machine(Machine::Local, Origin::Sidebar)
                .with_pane(ActivePane::WaitingOrders),
            make_order(),
        );
        assert!(matches!(
            alt_menu.key(&KeyEvent::new(KeyCode::Char('o'), KeyModifiers::ALT), Alt),
            InteractiveDid::Closed(Done::Browse(_))
        ));

        let ctrl_menu = InteractiveMenu::overnight_order(
            MenuId::of(4),
            Context::of_machine(Machine::Local, Origin::Sidebar)
                .with_pane(ActivePane::WaitingOrders),
            make_order(),
        );
        assert!(matches!(
            ctrl_menu.key(
                &KeyEvent::new(KeyCode::Char('p'), KeyModifiers::CONTROL),
                Disabled
            ),
            InteractiveDid::ClearOvernightOrders
        ));
        let _ = Enabled;
    }

    #[test]
    fn inbox_actions_gate_and_dispatch_from_inbox_context() {
        let id = NonZeroU32::new(9).unwrap();
        let remote = Machine::Remote("me@vps".parse().unwrap());
        let plain = Context::of_machine(remote.clone(), Origin::Sidebar);
        assert!(!plain.fits(Action::InboxResolveNeed));
        assert!(!plain.fits(Action::InboxRefresh));
        assert!(!plain.fits(Action::InboxToggleActivity));
        assert!(!plain.fits(Action::InboxCycleActivityFilter));

        let inbox_without_need = plain
            .clone()
            .with_pane(ActivePane::Inbox(InboxPaneContext::Inbox { need: None }));
        assert!(!inbox_without_need.fits(Action::InboxResolveNeed));
        assert!(inbox_without_need.fits(Action::InboxRefresh));
        assert!(inbox_without_need.fits(Action::InboxToggleActivity));
        assert!(!inbox_without_need.fits(Action::InboxCycleActivityFilter));
        assert_eq!(
            inbox_without_need.action_label(Action::InboxToggleActivity),
            "Toggle activity feed"
        );
        assert_eq!(
            closed(Menu::acting(
                MenuId::first(),
                &inbox_without_need,
                Action::InboxRefresh,
                PICKED,
                Begun::Menu,
            )),
            Done::RefreshInbox
        );
        assert!(matches!(
            Menu::acting(
                MenuId::first(),
                &inbox_without_need,
                Action::InboxToggleActivity,
                PICKED,
                Begun::Menu,
            ),
            InteractiveDid::ToggleInboxActivity
        ));

        let inbox_with_need = plain
            .clone()
            .with_pane(ActivePane::Inbox(InboxPaneContext::Inbox {
                need: Some(id),
            }));
        assert!(inbox_with_need.fits(Action::InboxResolveNeed));
        assert!(inbox_with_need.fits(Action::InboxRefresh));
        assert!(inbox_with_need.fits(Action::InboxToggleActivity));
        assert!(!inbox_with_need.fits(Action::InboxCycleActivityFilter));
        assert_eq!(
            closed(Menu::acting(
                MenuId::first(),
                &inbox_with_need,
                Action::InboxResolveNeed,
                PICKED,
                Begun::Menu,
            )),
            Done::ResolveNeed(crate::dashboard::NeedTarget { on: remote, id })
        );
        assert_eq!(
            closed(Menu::acting(
                MenuId::first(),
                &inbox_with_need,
                Action::InboxRefresh,
                PICKED,
                Begun::Menu,
            )),
            Done::RefreshInbox
        );

        let activity = plain.with_pane(ActivePane::Inbox(InboxPaneContext::Activity));
        assert!(!activity.fits(Action::InboxResolveNeed));
        assert!(activity.fits(Action::InboxRefresh));
        assert!(activity.fits(Action::InboxToggleActivity));
        assert!(activity.fits(Action::InboxCycleActivityFilter));
        assert_eq!(
            activity.action_label(Action::InboxToggleActivity),
            "Show inbox"
        );
        assert!(matches!(
            Menu::acting(
                MenuId::first(),
                &activity,
                Action::InboxCycleActivityFilter,
                PICKED,
                Begun::Menu,
            ),
            InteractiveDid::CycleInboxActivityFilter
        ));
    }

    #[test]
    fn switch_harness_is_offered_only_on_agent_views_and_launches_with_handoff_file() {
        let shell_view = view_row();
        assert!(!shell_view.fits(Action::SwitchHarness));
        assert!(!worktree_on(Machine::Local).fits(Action::SwitchHarness));

        let mut agent_row = row();
        agent_row.shelved.as_mut().unwrap().has_agent = true;
        let agent_view = Context::of_view(
            Machine::Local,
            directory("/w/lune"),
            worktree_row_data(),
            agent_row,
            Origin::Sidebar,
        );
        assert!(agent_view.fits(Action::SwitchHarness));

        let InteractiveDid::Interactive(mut menu, _) = Menu::acting(
            MenuId::first(),
            &agent_view,
            Action::SwitchHarness,
            PICKED,
            Begun::Menu,
        ) else {
            panic!("expected SwitchHarness to open harness picker");
        };

        let InteractiveDid::Interactive(next, _) = menu.key(
            &KeyEvent::new(KeyCode::Tab, KeyModifiers::NONE),
            SingleKeyShortcuts::Enabled,
        ) else {
            panic!("expected Tab to cycle target harness");
        };
        menu = next;

        let InteractiveDid::Waiting(waiting, wants) = menu.key(
            &KeyEvent::new(KeyCode::Enter, KeyModifiers::NONE),
            SingleKeyShortcuts::Enabled,
        ) else {
            panic!("expected Enter to request handoff bundle");
        };
        assert!(matches!(wants, WaitingWants::Handoff { .. }));
        let Ok(handoff_menu) = waiting.into_handoff() else {
            panic!("waiting menu should convert into HandoffMenu");
        };

        let kept = crate::switch_handoff::KeptHandoff::of_api(luned::api::KeepHandoffResponse {
            path: "/tmp/lune/handoffs/test-handoff.md".to_owned(),
            estimated_tokens: 512,
            turns_included: 4,
            turns_omitted: 1,
            findings_included: 0,
            has_transcript: true,
            notice: None,
        })
        .unwrap();
        let done = handoff_menu.handed_off(Ok(kept));
        let Done::Open {
            opens: Opens::Command(argv),
            ..
        } = done
        else {
            panic!("expected Done::Open with launched harness command");
        };
        assert!(
            argv.args()
                .iter()
                .any(|arg| arg.contains("/tmp/lune/handoffs/test-handoff.md"))
        );
        assert!(
            argv.args()
                .iter()
                .all(|arg| arg.len() <= lune_domain::projects::LINE_BYTES_MAX)
        );
    }

    #[test]
    fn finish_handoff_falls_back_to_compact_prompt_when_full_argv_exceeds_line_limit() {
        let mut agent_row = row();
        agent_row.shelved.as_mut().unwrap().has_agent = true;
        let agent_view = Context::of_view(
            Machine::Local,
            directory("/w/lune"),
            worktree_row_data(),
            agent_row,
            Origin::Sidebar,
        );
        let InteractiveDid::Interactive(menu, _) = Menu::acting(
            MenuId::first(),
            &agent_view,
            Action::SwitchHarness,
            PICKED,
            Begun::Menu,
        ) else {
            panic!("expected SwitchHarness to open harness picker");
        };
        let InteractiveDid::Waiting(waiting, _) = menu.key(
            &KeyEvent::new(KeyCode::Enter, KeyModifiers::NONE),
            SingleKeyShortcuts::Enabled,
        ) else {
            panic!("expected Enter to request handoff bundle");
        };
        let Ok(handoff_menu) = waiting.into_handoff() else {
            panic!("waiting menu should convert into HandoffMenu");
        };

        let long_path = format!("/tmp/{}/handoff.md", "segment/".repeat(25));
        let quoted_notice = "'".repeat(220);
        let kept = crate::switch_handoff::KeptHandoff::of_api(luned::api::KeepHandoffResponse {
            path: long_path.clone(),
            estimated_tokens: 40,
            turns_included: 0,
            turns_omitted: 0,
            findings_included: 0,
            has_transcript: false,
            notice: Some(quoted_notice),
        })
        .unwrap();
        let done = handoff_menu.handed_off(Ok(kept));
        let Done::Open {
            opens: Opens::Command(argv),
            ..
        } = done
        else {
            panic!("expected compact-prompt fallback to succeed");
        };
        assert!(argv.args().iter().any(|arg| arg.contains(&long_path)));
    }

    #[test]
    fn vertical_shift_accepts_shift_and_alt_arrows_only() {
        assert_eq!(
            vertical_shift(&KeyEvent::new(KeyCode::Up, KeyModifiers::SHIFT)),
            Some(-1)
        );
        assert_eq!(
            vertical_shift(&KeyEvent::new(KeyCode::Down, KeyModifiers::SHIFT)),
            Some(1)
        );
        assert_eq!(
            vertical_shift(&KeyEvent::new(KeyCode::Up, KeyModifiers::ALT)),
            Some(-1)
        );
        assert_eq!(
            vertical_shift(&KeyEvent::new(KeyCode::Down, KeyModifiers::ALT)),
            Some(1)
        );
        assert_eq!(
            vertical_shift(&KeyEvent::new(KeyCode::Up, KeyModifiers::NONE)),
            None
        );
        assert_eq!(
            vertical_shift(&KeyEvent::new(KeyCode::Down, KeyModifiers::CONTROL)),
            None
        );
        assert_eq!(
            vertical_shift(&KeyEvent::new(
                KeyCode::Up,
                KeyModifiers::SHIFT | KeyModifiers::ALT
            )),
            None
        );
        assert_eq!(
            vertical_shift(&KeyEvent::new(KeyCode::Left, KeyModifiers::SHIFT)),
            None
        );
        let release =
            KeyEvent::new_with_kind(KeyCode::Down, KeyModifiers::SHIFT, KeyEventKind::Release);
        assert_eq!(vertical_shift(&release), None);
        assert_eq!(
            BareKey::parse(&KeyEvent::new(KeyCode::Char('J'), KeyModifiers::SHIFT))
                .map(BareKey::code),
            Some(KeyCode::Char('J'))
        );
    }

    #[test]
    fn action_reorder_is_offered_for_reorderable_work_and_flow_contexts_only() {
        let plain = worktree_on(Machine::Local);
        assert!(!plain.fits(Action::Reorder));

        let work = worktree_on(Machine::Local).with_reorder(Some(ReorderKind::Work));
        assert!(work.fits(Action::Reorder));
        assert!(matches!(
            Menu::acting(MenuId::first(), &work, Action::Reorder, PICKED, Begun::Menu),
            InteractiveDid::Reorder(ReorderKind::Work)
        ));
        assert!(
            !work
                .clone()
                .with_pane(ActivePane::Plain)
                .fits(Action::Reorder)
        );
        assert!(
            !work
                .clone()
                .with_origin(Origin::Views)
                .fits(Action::Reorder)
        );

        let flow = worktree_on(Machine::Local)
            .with_pane(ActivePane::WaitingOrders)
            .with_reorder(Some(ReorderKind::Flow));
        assert!(flow.fits(Action::Reorder));
        assert!(flow.fits(Action::ClearOvernightOrders));
        assert!(matches!(
            Menu::acting(MenuId::first(), &flow, Action::Reorder, PICKED, Begun::Menu),
            InteractiveDid::Reorder(ReorderKind::Flow)
        ));
        assert!(!flow.with_pane(full_diff_panel()).fits(Action::Reorder));
    }

    #[test]
    fn reorder_legends_format_correctly_across_all_shortcut_modes() {
        let disabled_keys = [
            (
                Label::pair(
                    (KeyCode::Up, KeyModifiers::NONE),
                    (KeyCode::Down, KeyModifiers::NONE),
                ),
                "Grow",
            ),
            (
                Label::pair(
                    (KeyCode::Up, KeyModifiers::SHIFT),
                    (KeyCode::Down, KeyModifiers::SHIFT),
                ),
                "Move",
            ),
            (Label::code(KeyCode::Tab), "Worktree, then project"),
            (Label::code(KeyCode::Esc), "Done"),
        ];
        let (disabled_lines, _) = shortcuts(
            "Reorder",
            &disabled_keys,
            60,
            10,
            SingleKeyShortcuts::Disabled,
            false,
        );
        let disabled_text: String = disabled_lines
            .iter()
            .map(ToString::to_string)
            .collect::<Vec<_>>()
            .join("\n");
        assert!(disabled_text.contains("Up / Down"), "{disabled_text}");
        assert!(
            disabled_text.contains("Shift Up / Shift Down"),
            "{disabled_text}"
        );
        assert!(disabled_text.contains("Tab"), "{disabled_text}");
        assert!(disabled_text.contains("Esc"), "{disabled_text}");
        assert!(!disabled_text.contains("off"), "{disabled_text}");

        let char_keys = [
            (Label::two('j', 'k'), "Grow"),
            (Label::two('J', 'K'), "Move"),
            (Label::char('v'), "Worktree, then project"),
            (Label::code(KeyCode::Esc), "Done"),
        ];
        let (enabled_lines, _) = shortcuts(
            "Reorder",
            &char_keys,
            60,
            10,
            SingleKeyShortcuts::Enabled,
            false,
        );
        let enabled_text: String = enabled_lines
            .iter()
            .map(ToString::to_string)
            .collect::<Vec<_>>()
            .join("\n");
        assert!(enabled_text.contains("j k"), "{enabled_text}");
        assert!(enabled_text.contains("J K"), "{enabled_text}");
        assert!(enabled_text.contains('v'), "{enabled_text}");

        let (alt_lines, _) = shortcuts(
            "Reorder",
            &char_keys,
            60,
            10,
            SingleKeyShortcuts::Alt,
            false,
        );
        let alt_text: String = alt_lines
            .iter()
            .map(ToString::to_string)
            .collect::<Vec<_>>()
            .join("\n");
        assert!(alt_text.contains("Alt j / Alt k"), "{alt_text}");
        assert!(alt_text.contains("Alt J / Alt K"), "{alt_text}");
        assert!(alt_text.contains("Alt v"), "{alt_text}");
    }

    fn agent_view_context() -> Context {
        let mut agent_row = row();
        agent_row.shelved.as_mut().unwrap().has_agent = true;
        Context::of_view(
            Machine::Local,
            directory("/w/lune"),
            worktree_row_data(),
            agent_row,
            Origin::Sidebar,
        )
    }

    fn issue_work() -> Work {
        Work::Link(Link::parse("https://github.com/cashubtc/cdk/issues/2736").unwrap())
    }

    fn alt_key(c: char) -> KeyEvent {
        KeyEvent::new(KeyCode::Char(c), KeyModifiers::ALT)
    }

    #[test]
    fn choosing_new_agent_switch_harness_and_pull_choosing_ignore_bare_letters_in_alt_and_disabled()
    {
        use luned::keys::SingleKeyShortcuts::{Alt, Disabled};

        for mode in [Alt, Disabled] {
            let menu = InteractiveMenu::new(id(), view_row(), PICKED);
            let (menu, wants) = stays(menu.key(&char('t'), mode));
            assert_eq!(wants, InteractiveWants::Nothing);
            assert!(
                text(&menu.lines(40, 20, SpinnerFrame::REST, mode).0)[0].contains("lune"),
                "bare t must not open Terminal in {mode:?}"
            );
            let (menu, wants) = stays(menu.key(&char('q'), mode));
            assert_eq!(wants, InteractiveWants::Nothing);
            let (menu, _) = stays(menu.pick_menu_entry('t'));
            let (menu, wants) = stays(menu.key(&char('s'), mode));
            assert_eq!(wants, InteractiveWants::Nothing);
            assert!(
                text(&menu.lines(40, 20, SpinnerFrame::REST, mode).0)[0].contains("Terminal"),
                "bare s must not trigger Split in {mode:?}"
            );

            let (mut new_agent, _) = stays(Menu::acting(
                id(),
                &view_row(),
                Action::NewAgent,
                PICKED,
                Begun::Menu,
            ));
            let (mut switch_menu, _) = stays(Menu::acting(
                id(),
                &agent_view_context(),
                Action::SwitchHarness,
                PICKED,
                Begun::Menu,
            ));
            let mut pull_issue = InteractiveMenu::pull(id(), view_row(), issue_work(), CLAUDE);
            for ch in ['m', 'e', 'p'] {
                let (next, wants) = stays(new_agent.key(&char(ch), mode));
                assert_eq!(wants, InteractiveWants::Nothing);
                assert!(!next.searching());
                new_agent = next;
                let (next_switch, wants) = stays(switch_menu.key(&char(ch), mode));
                assert_eq!(wants, InteractiveWants::Nothing);
                assert!(!next_switch.searching());
                switch_menu = next_switch;
                let (next_pull, wants) = stays(pull_issue.key(&char(ch), mode));
                assert_eq!(wants, InteractiveWants::Nothing);
                assert!(!next_pull.searching());
                pull_issue = next_pull;
            }

            let mut pull_pr = InteractiveMenu::pull(id(), view_row(), link(), CLAUDE);
            for ch in ['r', 's', 'w'] {
                let (next, wants) = stays(pull_pr.key(&char(ch), mode));
                assert_eq!(wants, InteractiveWants::Nothing);
                pull_pr = next;
            }
            for ch in ['t', 's', 'w'] {
                let (next, wants) = stays(pull_issue.key(&char(ch), mode));
                assert_eq!(wants, InteractiveWants::Nothing);
                pull_issue = next;
            }
        }
    }

    #[test]
    fn alt_shortcuts_and_labels_work_across_all_four_menu_stages() {
        use luned::keys::SingleKeyShortcuts::Alt;

        let menu = InteractiveMenu::new(id(), view_row(), PICKED);
        let root_text = text(&menu.lines(56, 24, SpinnerFrame::REST, Alt).0).join("\n");
        assert!(root_text.contains("Alt t"), "{root_text}");
        assert!(root_text.contains("Alt o"), "{root_text}");
        assert!(root_text.contains("Alt R"), "{root_text}");

        let (menu, _) = stays(menu.key(&alt_key('t'), Alt));
        let sub_text = text(&menu.lines(56, 24, SpinnerFrame::REST, Alt).0).join("\n");
        assert!(sub_text.contains("Terminal"), "{sub_text}");
        assert!(sub_text.contains("Alt s"), "{sub_text}");
        assert!(sub_text.contains("Alt R"), "{sub_text}");
        assert!(sub_text.contains("Alt z"), "{sub_text}");
        assert!(matches!(
            closed(menu.key(&alt_key('s'), Alt)),
            Done::Open { .. }
        ));

        let log_menu = InteractiveMenu::new(id(), view_row(), PICKED);
        let (log_menu, _) = stays(log_menu.key(&alt_key('n'), Alt));
        let log_lines = text(&log_menu.lines(56, 16, SpinnerFrame::REST, Alt).0);
        let alt_o_count = log_lines.iter().filter(|l| l.contains("Alt o")).count();
        assert!(alt_o_count <= 1, "duplicate Alt o labels: {log_lines:?}");

        let (new_agent, _) = stays(Menu::acting(
            id(),
            &view_row(),
            Action::NewAgent,
            PICKED,
            Begun::Menu,
        ));
        let new_agent_text = text(&new_agent.lines(56, 12, SpinnerFrame::REST, Alt).0).join("\n");
        assert!(new_agent_text.contains("Alt m"), "{new_agent_text}");
        assert!(new_agent_text.contains("Alt e"), "{new_agent_text}");
        assert!(new_agent_text.contains("Alt o"), "{new_agent_text}");

        let (new_agent, wants) = stays(new_agent.key(&alt_key('e'), Alt));
        assert!(matches!(wants, InteractiveWants::KeepLaunch(_, _)));
        let (new_agent, wants) = stays(new_agent.key(&alt_key('o'), Alt));
        assert!(matches!(
            wants,
            InteractiveWants::KeepLaunch(
                Harness::ClaudeCode,
                LaunchOptions {
                    permission_mode: Some(PermissionMode::Supervised),
                    ..
                }
            )
        ));
        let (new_agent, _) = stays(new_agent.key(&alt_key('m'), Alt));
        assert!(new_agent.searching());

        let (switch_menu, _) = stays(Menu::acting(
            id(),
            &agent_view_context(),
            Action::SwitchHarness,
            PICKED,
            Begun::Menu,
        ));
        let (_, wants) = stays(switch_menu.key(&alt_key('o'), Alt));
        assert!(matches!(
            wants,
            InteractiveWants::KeepLaunch(
                Harness::ClaudeCode,
                LaunchOptions {
                    permission_mode: Some(PermissionMode::Supervised),
                    ..
                }
            )
        ));

        let pull_pr = InteractiveMenu::pull(id(), view_row(), link(), CLAUDE);
        let pr_text = text(&pull_pr.lines(56, 12, SpinnerFrame::REST, Alt).0).join("\n");
        assert!(pr_text.contains("Alt R"), "{pr_text}");
        assert!(pr_text.contains("Alt s"), "{pr_text}");
        assert!(pr_text.contains("Alt w"), "{pr_text}");
        let (_, wants) = pulls(pull_pr.key(&alt_key('R'), Alt));
        assert_eq!(wants, PullWants::Pull(link(), Wanted::AtHead));

        let pull_issue = InteractiveMenu::pull(id(), view_row(), issue_work(), CLAUDE);
        let (pull_issue, wants) = stays(pull_issue.key(&alt_key('o'), Alt));
        assert!(matches!(
            wants,
            InteractiveWants::KeepLaunch(
                Harness::ClaudeCode,
                LaunchOptions {
                    permission_mode: Some(PermissionMode::Supervised),
                    ..
                }
            )
        ));
        let (making, _) = pulls(pull_issue.key(&alt_key('t'), Alt));
        assert!(making.pulling());
    }

    #[test]
    fn disabled_mode_cursor_navigation_activates_every_entry_and_preserves_immediate_enter() {
        use luned::keys::SingleKeyShortcuts::Disabled;

        let down = KeyEvent::from(KeyCode::Down);
        let up = KeyEvent::from(KeyCode::Up);
        let home = KeyEvent::from(KeyCode::Home);
        let end = KeyEvent::from(KeyCode::End);
        let enter = KeyEvent::from(KeyCode::Enter);
        let space = KeyEvent::from(KeyCode::Char(' '));
        let bs = KeyEvent::from(KeyCode::Backspace);
        let esc = KeyEvent::from(KeyCode::Esc);

        let menu = InteractiveMenu::new(id(), view_row(), PICKED);
        let rendered = menu.lines(56, 24, SpinnerFrame::REST, Disabled).0;
        assert_eq!(rendered[1].style.bg, Some(BOX_HIGHLIGHT));
        let rendered_text = text(&rendered).join("\n");
        assert!(rendered_text.contains(GROUP), "{rendered_text}");
        assert!(rendered_text.contains("<↓↑>"), "{rendered_text}");
        assert!(rendered_text.contains("<ENTER>"), "{rendered_text}");

        let (menu, _) = stays(menu.key(&end, Disabled));
        assert_eq!(closed(menu.key(&enter, Disabled)), Done::Quit);

        let menu = InteractiveMenu::new(id(), view_row(), PICKED);
        let (menu, _) = stays(menu.key(&down, Disabled));
        let (menu, _) = stays(menu.key(&home, Disabled));
        let (menu, _) = stays(menu.key(&space, Disabled));
        let sub_text = text(&menu.lines(56, 20, SpinnerFrame::REST, Disabled).0).join("\n");
        assert!(sub_text.contains("Terminal"), "{sub_text}");
        let (menu, _) = stays(menu.key(&bs, Disabled));
        assert!(text(&menu.lines(56, 20, SpinnerFrame::REST, Disabled).0)[0].contains("lune"));
        let (menu, _) = stays(menu.key(&enter, Disabled));
        assert!(matches!(
            closed(menu.key(&enter, Disabled)),
            Done::Open { .. }
        ));
        let menu = InteractiveMenu::new(id(), view_row(), PICKED);
        assert_eq!(closed(menu.key(&esc, Disabled)), Done::Nothing);

        let (immediate_new, _) = stays(Menu::acting(
            id(),
            &view_row(),
            Action::NewAgent,
            PICKED,
            Begun::Menu,
        ));
        assert!(matches!(
            closed(immediate_new.key(&enter, Disabled)),
            Done::Open {
                opens: Opens::Command(_),
                ..
            }
        ));

        let (new_agent, _) = stays(Menu::acting(
            id(),
            &view_row(),
            Action::NewAgent,
            PICKED,
            Begun::Menu,
        ));
        let na_text = text(&new_agent.lines(56, 12, SpinnerFrame::REST, Disabled).0).join("\n");
        assert!(na_text.contains("<↓↑>"), "{na_text}");
        assert!(na_text.contains("<ENTER>"), "{na_text}");
        assert!(na_text.contains("Launch"), "{na_text}");

        let (new_agent, _) = stays(new_agent.key(&down, Disabled));
        let (new_agent, wants) = stays(new_agent.key(&space, Disabled));
        assert_eq!(wants, InteractiveWants::Keep(Harness::Pi));
        let (new_agent, _) = stays(new_agent.key(&down, Disabled));
        let (new_agent, _) = stays(new_agent.key(&enter, Disabled));
        assert!(new_agent.searching());
        let (new_agent, _) = stays(new_agent.key(&esc, Disabled));
        assert!(!new_agent.searching());
        let (new_agent, _) = stays(new_agent.key(&down, Disabled));
        let (new_agent, wants) = stays(new_agent.key(&enter, Disabled));
        assert!(matches!(
            wants,
            InteractiveWants::KeepLaunch(Harness::Pi, _)
        ));
        let (new_agent, _) = stays(new_agent.key(&end, Disabled));
        let (new_agent, wants) = stays(new_agent.key(&space, Disabled));
        assert!(matches!(
            wants,
            InteractiveWants::KeepLaunch(
                Harness::Pi,
                LaunchOptions {
                    permission_mode: Some(PermissionMode::Supervised),
                    ..
                }
            )
        ));
        let (new_agent, _) = stays(new_agent.key(&down, Disabled));
        assert!(matches!(
            closed(new_agent.key(&enter, Disabled)),
            Done::Open {
                opens: Opens::Command(_),
                ..
            }
        ));

        let (immediate_switch, _) = stays(Menu::acting(
            id(),
            &agent_view_context(),
            Action::SwitchHarness,
            PICKED,
            Begun::Menu,
        ));
        let (_, wants) = waits(immediate_switch.key(&enter, Disabled));
        assert!(matches!(wants, WaitingWants::Handoff { .. }));

        let (switch_menu, _) = stays(Menu::acting(
            id(),
            &agent_view_context(),
            Action::SwitchHarness,
            PICKED,
            Begun::Menu,
        ));
        let (switch_menu, _) = stays(switch_menu.key(&up, Disabled));
        let (switch_menu, wants) = stays(switch_menu.key(&enter, Disabled));
        assert!(matches!(
            wants,
            InteractiveWants::KeepLaunch(
                Harness::ClaudeCode,
                LaunchOptions {
                    permission_mode: Some(PermissionMode::Supervised),
                    ..
                }
            )
        ));
        let (switch_menu, _) = stays(switch_menu.key(&down, Disabled));
        let (_, wants) = waits(switch_menu.key(&enter, Disabled));
        assert!(matches!(wants, WaitingWants::Handoff { .. }));

        let pull_issue = InteractiveMenu::pull(id(), view_row(), issue_work(), CLAUDE);
        let pull_lines = pull_issue.lines(56, 14, SpinnerFrame::REST, Disabled).0;
        assert_eq!(pull_lines[1].style.bg, Some(BOX_HIGHLIGHT));
        let pull_text = text(&pull_lines).join("\n");
        assert!(pull_text.contains(GROUP), "{pull_text}");
        assert!(pull_text.contains("<↓↑>"), "{pull_text}");
        assert!(pull_text.contains("<ENTER>"), "{pull_text}");

        let (pull_issue, _) = stays(pull_issue.key(&end, Disabled));
        let (pull_issue, wants) = stays(pull_issue.key(&enter, Disabled));
        assert!(matches!(
            wants,
            InteractiveWants::KeepLaunch(
                Harness::ClaudeCode,
                LaunchOptions {
                    permission_mode: Some(PermissionMode::Supervised),
                    ..
                }
            )
        ));
        let (pull_issue, _) = stays(pull_issue.key(&up, Disabled));
        let (pull_issue, wants) = stays(pull_issue.key(&space, Disabled));
        assert!(matches!(
            wants,
            InteractiveWants::KeepLaunch(Harness::ClaudeCode, _)
        ));
        let (pull_issue, _) = stays(pull_issue.key(&home, Disabled));
        let (pull_issue, _) = stays(pull_issue.key(&down, Disabled));
        let (pull_issue, _) = stays(pull_issue.key(&down, Disabled));
        let (making, wants) = pulls(pull_issue.key(&enter, Disabled));
        assert!(making.pulling());
        assert_eq!(wants, PullWants::Pull(issue_work(), Wanted::AsItIs));
    }

    #[test]
    fn launch_form_model_editing_accepts_plain_characters_in_disabled_mode() {
        use luned::keys::SingleKeyShortcuts::Disabled;

        let down = KeyEvent::from(KeyCode::Down);
        let enter = KeyEvent::from(KeyCode::Enter);
        let bs = KeyEvent::from(KeyCode::Backspace);

        let (menu, _) = stays(Menu::acting(
            id(),
            &view_row(),
            Action::NewAgent,
            PICKED,
            Begun::Menu,
        ));
        let (menu, _) = stays(menu.key(&down, Disabled));
        let (menu, _) = stays(menu.key(&down, Disabled));
        let (mut menu, _) = stays(menu.key(&enter, Disabled));
        assert!(menu.searching());
        for ch in "opux".chars() {
            menu = stays(menu.key(&char(ch), Disabled)).0;
        }
        menu = stays(menu.key(&bs, Disabled)).0;
        menu = stays(menu.key(&char('s'), Disabled)).0;
        let (menu, wants) = stays(menu.key(&enter, Disabled));
        assert!(!menu.searching());
        assert_eq!(
            wants,
            InteractiveWants::KeepLaunch(
                Harness::ClaudeCode,
                LaunchOptions {
                    model: Some("opus".parse().unwrap()),
                    effort: None,
                    permission_mode: None,
                }
            )
        );
    }

    #[test]
    fn pointer_click_choices_work_in_enabled_alt_and_disabled_modes() {
        use luned::keys::SingleKeyShortcuts::{Alt, Disabled, Enabled};

        for mode in [Enabled, Alt, Disabled] {
            let menu = InteractiveMenu::new(id(), view_row(), PICKED);
            let (lines, spots, _, _) = menu.lines(56, 24, SpinnerFrame::REST, mode);
            let term_row = lines
                .iter()
                .position(|line| line.to_string().contains("Terminal"))
                .expect("Terminal row");
            let choice = spots
                .at(Position::new(4, u16::try_from(term_row).unwrap()))
                .cloned();
            assert_eq!(choice, Some(Choice::MenuEntry('t')));
            let (menu, _) = stays(menu.pick_menu_entry('t'));
            let (sub_lines, sub_spots, _, _) = menu.lines(56, 24, SpinnerFrame::REST, mode);
            let split_row = sub_lines
                .iter()
                .position(|line| line.to_string().contains("Split"))
                .expect("Split row");
            assert_eq!(
                sub_spots.at(Position::new(4, u16::try_from(split_row).unwrap())),
                Some(&Choice::MenuEntry('s'))
            );
            assert!(matches!(
                closed(menu.pick_menu_entry('s')),
                Done::Open { .. }
            ));

            let (new_agent, _) = stays(Menu::acting(
                id(),
                &view_row(),
                Action::NewAgent,
                PICKED,
                Begun::Menu,
            ));
            let (na_lines, na_spots, _, _) = new_agent.lines(56, 12, SpinnerFrame::REST, mode);
            let mode_row = na_lines
                .iter()
                .position(|line| line.to_string().contains("Mode:"))
                .expect("Mode row");
            assert_eq!(
                na_spots.at(Position::new(4, u16::try_from(mode_row).unwrap())),
                Some(&Choice::Launch(LaunchOption::Mode))
            );
            let (_, wants) = stays(new_agent.pick_launch_option(LaunchOption::Mode));
            assert!(matches!(
                wants,
                InteractiveWants::KeepLaunch(
                    Harness::ClaudeCode,
                    LaunchOptions {
                        permission_mode: Some(PermissionMode::Supervised),
                        ..
                    }
                )
            ));

            let (switch_menu, _) = stays(Menu::acting(
                id(),
                &agent_view_context(),
                Action::SwitchHarness,
                PICKED,
                Begun::Menu,
            ));
            let (sw_lines, sw_spots, _, _) = switch_menu.lines(56, 12, SpinnerFrame::REST, mode);
            let effort_row = sw_lines
                .iter()
                .position(|line| line.to_string().contains("Effort:"))
                .expect("Effort row");
            assert_eq!(
                sw_spots.at(Position::new(4, u16::try_from(effort_row).unwrap())),
                Some(&Choice::Launch(LaunchOption::Effort))
            );
            let (_, wants) = stays(switch_menu.pick_launch_option(LaunchOption::Effort));
            assert!(matches!(wants, InteractiveWants::KeepLaunch(_, _)));

            let pull_issue = InteractiveMenu::pull(id(), view_row(), issue_work(), CLAUDE);
            let (p_lines, p_spots, _, _) = pull_issue.lines(56, 14, SpinnerFrame::REST, mode);
            let worktree_row = p_lines
                .iter()
                .position(|line| line.to_string().contains("Worktree"))
                .expect("Worktree row");
            assert_eq!(
                p_spots.at(Position::new(4, u16::try_from(worktree_row).unwrap())),
                Some(&Choice::Pull(Pull::Worktree))
            );
            let (making, _) = pulls(pull_issue.pick_pull(Pull::Worktree));
            assert!(making.pulling());
        }
    }

    #[test]
    fn repeat_activation_keys_do_not_trigger_menu_actions_or_close_model_edit() {
        use luned::keys::SingleKeyShortcuts::{Alt, Disabled, Enabled};

        let repeat = |code| KeyEvent::new_with_kind(code, KeyModifiers::NONE, KeyEventKind::Repeat);
        let release =
            |code| KeyEvent::new_with_kind(code, KeyModifiers::NONE, KeyEventKind::Release);
        let enter = KeyEvent::from(KeyCode::Enter);
        let down = KeyEvent::from(KeyCode::Down);

        for mode in [Enabled, Alt, Disabled] {
            let menu = InteractiveMenu::new(id(), view_row(), PICKED);
            let (menu, wants) = stays(menu.key(&repeat(KeyCode::Char(' ')), mode));
            assert_eq!(wants, InteractiveWants::Nothing);
            assert!(text(&menu.lines(40, 20, SpinnerFrame::REST, mode).0)[0].contains("lune"));
            let (menu, wants) = stays(menu.key(&repeat(KeyCode::Enter), mode));
            assert_eq!(wants, InteractiveWants::Nothing);
            assert!(text(&menu.lines(40, 20, SpinnerFrame::REST, mode).0)[0].contains("lune"));

            let (new_agent, _) = stays(Menu::acting(
                id(),
                &view_row(),
                Action::NewAgent,
                PICKED,
                Begun::Menu,
            ));
            let (new_agent, wants) = stays(new_agent.key(&repeat(KeyCode::Enter), mode));
            assert_eq!(wants, InteractiveWants::Nothing);
            let (new_agent, _) = stays(new_agent.key(&down, mode));
            let (new_agent, _) = stays(new_agent.key(&down, mode));
            let (new_agent, _) = stays(new_agent.key(&enter, mode));
            assert!(new_agent.searching());
            let (new_agent, _) = stays(new_agent.key(&release(KeyCode::Enter), mode));
            assert!(new_agent.searching());
            let (new_agent, _) = stays(new_agent.key(&repeat(KeyCode::Enter), mode));
            assert!(new_agent.searching());
            let (new_agent, _) = stays(new_agent.key(&repeat(KeyCode::Esc), mode));
            assert!(new_agent.searching());

            let pull_issue = InteractiveMenu::pull(id(), view_row(), issue_work(), CLAUDE);
            let (pull_issue, wants) = stays(pull_issue.key(&repeat(KeyCode::Enter), mode));
            assert_eq!(wants, InteractiveWants::Nothing);
            let (_, wants) = stays(pull_issue.key(&repeat(KeyCode::Char(' ')), mode));
            assert_eq!(wants, InteractiveWants::Nothing);
        }
    }

    #[test]
    fn enabled_mode_requires_cursor_navigation_before_enter_or_space_activates() {
        use luned::keys::SingleKeyShortcuts::Enabled;

        let enter = KeyEvent::from(KeyCode::Enter);
        let space = KeyEvent::from(KeyCode::Char(' '));
        let down = KeyEvent::from(KeyCode::Down);

        let menu = InteractiveMenu::new(id(), view_row(), PICKED);
        let (menu, wants) = stays(menu.key(&space, Enabled));
        assert_eq!(wants, InteractiveWants::Nothing);
        assert!(text(&menu.lines(40, 20, SpinnerFrame::REST, Enabled).0)[0].contains("lune"));
        let (menu, wants) = stays(menu.key(&enter, Enabled));
        assert_eq!(wants, InteractiveWants::Nothing);
        assert!(text(&menu.lines(40, 20, SpinnerFrame::REST, Enabled).0)[0].contains("lune"));

        let (menu, _) = stays(menu.key(&down, Enabled));
        let rendered = menu.lines(40, 20, SpinnerFrame::REST, Enabled).0;
        assert_eq!(rendered[1].style.bg, Some(BOX_HIGHLIGHT));
        let (menu, _) = stays(menu.key(&enter, Enabled));
        assert!(
            text(&menu.lines(40, 20, SpinnerFrame::REST, Enabled).0)[0].contains("Terminal"),
            "first Down in Enabled mode selects row 0 rather than skipping to row 1"
        );

        let pull_pr = InteractiveMenu::pull(id(), view_row(), link(), CLAUDE);
        let (pull_pr, wants) = stays(pull_pr.key(&enter, Enabled));
        assert_eq!(wants, InteractiveWants::Nothing);
        let (pull_pr, wants) = stays(pull_pr.key(&space, Enabled));
        assert_eq!(wants, InteractiveWants::Nothing);
        let (pull_pr, _) = stays(pull_pr.key(&down, Enabled));
        let (_, wants) = pulls(pull_pr.key(&enter, Enabled));
        assert_eq!(wants, PullWants::Pull(link(), Wanted::AtHead));
    }

    #[test]
    fn launch_submit_requires_enter_not_space_and_pr_pull_cycles_four_rows() {
        use luned::keys::SingleKeyShortcuts::{Disabled, Enabled};

        let space = KeyEvent::from(KeyCode::Char(' '));
        let enter = KeyEvent::from(KeyCode::Enter);
        let down = KeyEvent::from(KeyCode::Down);
        let end = KeyEvent::from(KeyCode::End);

        for mode in [Enabled, Disabled] {
            let (new_agent, _) = stays(Menu::acting(
                id(),
                &view_row(),
                Action::NewAgent,
                PICKED,
                Begun::Menu,
            ));
            let (_, wants) = stays(new_agent.key(&space, mode));
            assert_eq!(wants, InteractiveWants::Nothing);

            let (switch_menu, _) = stays(Menu::acting(
                id(),
                &agent_view_context(),
                Action::SwitchHarness,
                PICKED,
                Begun::Menu,
            ));
            let (_, wants) = stays(switch_menu.key(&space, mode));
            assert_eq!(wants, InteractiveWants::Nothing);
        }

        let pull_pr = InteractiveMenu::pull(id(), view_row(), link(), CLAUDE);
        let (pull_pr, _) = stays(pull_pr.key(&end, Disabled));
        let (pull_pr, wants) = stays(pull_pr.key(&enter, Disabled));
        assert_eq!(wants, InteractiveWants::Keep(Harness::Pi));
        let (pull_pr, _) = stays(pull_pr.key(&down, Disabled));
        let (_, wants) = pulls(pull_pr.key(&enter, Disabled));
        assert_eq!(wants, PullWants::Pull(link(), Wanted::AtHead));
    }

    #[test]
    fn waiting_reading_menu_respects_single_key_shortcuts_mode() {
        use luned::keys::SingleKeyShortcuts::{Alt, Disabled};

        let (menu, _) = stays(opened(ended_row(), Some('c')));
        let (waiting, _) = waits(menu.key(&char('f'), SingleKeyShortcuts::Enabled));
        assert!(waiting.reading());

        let alt_text = text(&waiting.lines(56, 20, SpinnerFrame::REST, Alt).0).join("\n");
        assert!(alt_text.contains("Alt n"), "{alt_text}");
        let disabled_text = text(&waiting.lines(56, 20, SpinnerFrame::REST, Disabled).0).join("\n");
        assert!(!disabled_text.contains("Alt "), "{disabled_text}");
        assert!(!disabled_text.contains(" n  New"), "{disabled_text}");
    }

    #[test]
    fn discard_guard_closes_clean_draft_and_ignores_non_press_esc() {
        let mut guard = DiscardGuard::new();
        assert!(!guard.is_armed());
        assert_eq!(DiscardGuard::hint(), (Hint::Esc, "Press again to discard"));
        assert_eq!(
            guard.on_esc(KeyEventKind::Repeat, false),
            DiscardOutcome::Ignore
        );
        assert_eq!(
            guard.on_esc(KeyEventKind::Release, false),
            DiscardOutcome::Ignore
        );
        assert_eq!(
            guard.on_esc(KeyEventKind::Press, false),
            DiscardOutcome::Close
        );
        assert!(!guard.is_armed());
    }

    #[test]
    fn discard_guard_arms_on_dirty_esc_disarms_on_other_press_and_closes_on_second_esc() {
        let mut guard = DiscardGuard::new();
        assert_eq!(
            guard.on_esc(KeyEventKind::Press, true),
            DiscardOutcome::Armed
        );
        assert!(guard.is_armed());
        assert_eq!(
            guard.on_esc(KeyEventKind::Repeat, true),
            DiscardOutcome::Ignore
        );
        assert_eq!(
            guard.on_esc(KeyEventKind::Release, true),
            DiscardOutcome::Ignore
        );
        assert!(guard.is_armed());

        guard.on_non_esc(KeyEventKind::Release);
        assert!(guard.is_armed());
        guard.on_non_esc(KeyEventKind::Repeat);
        assert!(!guard.is_armed());

        assert_eq!(
            guard.on_esc(KeyEventKind::Press, true),
            DiscardOutcome::Armed
        );
        guard.on_non_esc(KeyEventKind::Press);
        assert!(!guard.is_armed());

        assert_eq!(
            guard.on_esc(KeyEventKind::Press, true),
            DiscardOutcome::Armed
        );
        assert!(guard.disarm());
        assert!(!guard.disarm());

        assert_eq!(
            guard.on_esc(KeyEventKind::Press, true),
            DiscardOutcome::Armed
        );
        assert_eq!(
            guard.on_esc(KeyEventKind::Press, true),
            DiscardOutcome::Close
        );
        assert!(!guard.is_armed());
    }

    #[test]
    fn fit_hints_drops_by_tier_then_rightmost_and_never_collapses_multi_hint_footers() {
        #[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
        enum Tier {
            Dismiss,
            Primary,
            Shortcut,
            Navigation,
        }

        let empty: Vec<(Hint, &str, Tier)> = Vec::new();
        assert_eq!(fit_hints(80, empty), Vec::<(Hint, &str)>::new());

        let base = || {
            vec![
                (Hint::Moves, "Move", Tier::Navigation),
                (Hint::Enter, "Run", Tier::Primary),
                (Hint::Ctrl('t'), "Tab", Tier::Shortcut),
                (Hint::Ctrl('y'), "Copy", Tier::Shortcut),
                (Hint::Esc, "Close", Tier::Dismiss),
            ]
        };

        for width in 0usize..=100 {
            let fitted = fit_hints(width, base());
            assert_eq!(fitted.last(), Some(&(Hint::Esc, "Close")));
            let line = keys_line(width, &fitted);
            let rendered: String = line
                .spans
                .iter()
                .map(|span| span.content.as_ref())
                .collect();
            if fitted.len() > 1 {
                assert!(
                    !rendered.contains(">/<"),
                    "width {width} collapsed multi-hint footer: {rendered:?}"
                );
            }
        }

        let without_moves = fit_hints(52, base());
        assert_eq!(
            without_moves,
            vec![
                (Hint::Enter, "Run"),
                (Hint::Ctrl('t'), "Tab"),
                (Hint::Ctrl('y'), "Copy"),
                (Hint::Esc, "Close"),
            ]
        );

        let tie_dropped_rightmost = fit_hints(40, base());
        assert_eq!(
            tie_dropped_rightmost,
            vec![
                (Hint::Enter, "Run"),
                (Hint::Ctrl('t'), "Tab"),
                (Hint::Esc, "Close"),
            ]
        );

        let narrow = fit_hints(1, base());
        assert_eq!(narrow, vec![(Hint::Esc, "Close")]);
    }
}

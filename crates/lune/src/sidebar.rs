use std::collections::{BTreeMap, BTreeSet, HashMap, HashSet};
use std::fmt;
#[cfg(test)]
use std::num::NonZeroU32;
use std::num::NonZeroUsize;
use std::ops::Range;
use std::time::{Duration, Instant, SystemTime};

use crossterm::event::{
    KeyCode, KeyEvent, KeyEventKind, KeyModifiers, MouseButton, MouseEvent, MouseEventKind,
};
use lune_domain::agent::FlowHarness;
#[cfg(test)]
use lune_domain::flows::FlowMode;
use lune_domain::flows::{FlowBadgeKind, FlowControl, FlowStatus};
#[cfg(test)]
use lune_domain::flows::{FlowLabel, PauseReason};
use lune_domain::mux::TerminalKey;
use lune_domain::names::SessionName;
use lune_domain::projects::{self, Argv, Dir, Opens, ProjectId, Used, ViewId};
use lune_domain::projects::{Arranged, Grouped, ProjectName, WorktreeId};
use lune_domain::review_watch::WatchedReviewRow;
use lune_domain::rows::{self, FlowRow, NonTerminalKind, Told};
use lune_protocol::agent_status::AgentStatus;
use lune_protocol::git::{Changed, Changes, GitStatus, Head, ParsedGitStatuses, Upstream};
use lune_protocol::github::{
    self, GitHubPullPage, Issue, IssueKind, IssueState, Mergeability, ParsedIssues,
    ParsedPullRequests, PullRequest, State, Verdict,
};
use lune_protocol::project_colour;
use lune_protocol::said::Said;
use lune_protocol::shell::{Doing, Ending, Front};
use lune_protocol::telemetry::{AgentTelemetry, AgentUsage};
use lune_protocol::unread;
#[cfg(test)]
use luned::api::Status;
#[cfg(test)]
use luned::api::agent::Status as Reported;
use luned::api::remote::unreached::Stopped;
use luned::api::remote::{self, Reached};
use luned::api::{self, Agent, Host, Saying, UnreadFile};
use luned::changes::Unchanged;
use luned::hardware::Use;
use luned::issues::{Filed, Unfiled};
use luned::links::{self, Branch};
use luned::prunes;
use luned::rebases::{Rebased, Unrebased};
use luned::seats::{self, Unread, seated};
use luned::transcripts::SessionId;
use luned::{Destination, Troubles, log};
use ratatui::buffer::Buffer;
use ratatui::layout::{Position, Rect};
use ratatui::style::{Color, Modifier, Style};
use ratatui::text::{Line, Span};
use unicode_segmentation::UnicodeSegmentation;
use unicode_width::{UnicodeWidthChar, UnicodeWidthStr};

use crate::actions::{Action, Command, QUIT, Shortcut};
use crate::agents::{self, Kept};
use crate::alerts::{self, Reach};
use crate::aloud;
use crate::attached::border;
use crate::brief::{Brief, Note, Over, Transcript};
use crate::cadence::Cadence;
use crate::checks;
use crate::clock::Moment;
use crate::close::{self, Act, Plan, Scope, Untold};
use crate::copied::{Copied, Excerpt};
use crate::flash;
use crate::flow::FlowStart;
use crate::folds::{Fold, FoldSet, Folds};
use crate::fuzzy::{Fuzzy, Score, Typos};
use crate::icons;
use crate::ledger::{self, Key};
use crate::live::Lists;
use crate::log_window::LogCommand;
use crate::machines::{self, Machine};
use crate::making::{Making, Shown, Unmade};
use crate::menu::{
    self, AllKeys, BareKey, Begun, Briefed, Choice, Context, Done, Focus, Folder, Hint,
    InteractiveDid, InteractiveMenu, InteractiveWants, Label, MakingMenu, MakingWants, Menu,
    MenuId, Origin, PlannedDid, ProjectTarget, PullTarget, PullWants, PulledDid, Pulling, Pulls,
    Ran, Rename, ShelvedTerminal, SidebarChord, SweptDid, Top, ViewRow, WaitingMenu, WaitingWants,
    Watched, WorktreeRow,
};
use crate::moonlight;
use crate::news::{Dwell, Forgot, News};
use crate::notices::{Level, NOTHING_TO_DISMISS, Notices, Standing};
use crate::peers::Goes;
use crate::picker::{Here, Holds, Housed, Listing, Runs, Seated, Shelved, Worktree};
use crate::printed::Printed;
use crate::prune;
use crate::pull::{
    Asking, Found, Link, Others, PageLink, Progress, Wanted, Work, WorkFrom, Worked,
};
use crate::review::ReviewCommand;
use crate::skills::{Name, Skill};
use crate::spots::{Drawn, Keyed, SidebarBottom, Spots};
use crate::statusbar;
use crate::sweep::{Continuation, CutAt, Join, NonEmptyRect, Page, Sweep, cells};
use crate::toasts;
use crate::told;
use crate::tray;
use crate::viewed::{FocusedView, Placing};

pub const COLUMNS: u16 = 32;

pub const PAUSE: Duration = Duration::from_millis(200);

const GO: &str = "Go";
const GO_KEYS: [(Label, &str); 1] = [(Label::char(SidebarChord::Go.follow().get()), "First row")];
const FOLD: &str = "Fold";
const FOLD_KEYS: [(Label, &str); 1] = [(
    Label::char(SidebarChord::Fold.follow().get()),
    "Fold or unfold",
)];
const CLOSE: &str = "Close";
const CLOSE_VIEW_KEYS: [(Label, &str); 1] =
    [(Label::char(SidebarChord::Close.follow().get()), "This view")];
const CLOSE_WORKTREE_KEYS: [(Label, &str); 1] = [(
    Label::char(SidebarChord::Close.follow().get()),
    "This worktree",
)];

const SELECTED_KEYS: [(Label, &str); 4] = [
    (Label::two('j', 'k'), "Grow"),
    (Label::two('J', 'K'), "Move"),
    (Label::char('v'), "Project, then done"),
    (Label::code(KeyCode::Esc), "Done"),
];

const SELECTED_TERMINAL_KEYS: [(Label, &str); 4] = [
    (Label::two('j', 'k'), "Grow"),
    (Label::two('J', 'K'), "Move"),
    (Label::char('v'), "Worktree, then project"),
    (Label::code(KeyCode::Esc), "Done"),
];

pub const NARROWEST: u16 = 16;

const COLLAPSED_ROWS: u16 = 4;

pub const COLLAPSED: u16 = COLLAPSED_ROWS + 1;

const HERE_MARK: &str = "▌";
const NEW: &str = "•";
const UNFOLDED: &str = "▾";
const FOLDED: &str = "▸";
const RULE: &str = "─";
const MOON: &str = "☾";
const PROJECT_DOT: &str = "●";
const MACHINE_LEAD: usize = 5;
const MISSING: &str = " missing";

const UNMADE: &str = "✗";

const BEING_MADE: &str = " · being made";

const NOT_MADE: &str = " · not made";
const NO_PROJECTS: &str = "no projects";
const COMPUTER: &str = "\u{f108}";
const EDGE: &str = "│";
const INDENT: &str = " ";
pub const SPIN: Duration = Duration::from_millis(100);
pub const SCROLL: Duration = Duration::from_millis(60);
pub const ROWS_MAX: usize = 8192;
const FILING_MAX: usize = 64;
pub(crate) const WORKING_MAX: usize = 64;

const _: () = assert!(WORKING_MAX > 0, "sidebar accepts at least one waiting task");

const MAKINGS_MAX: usize = 8;
const NOTES_SPINNERS_MAX: usize = FILING_MAX + WORKING_MAX + 1;
const NOTES_LINES_MAX: usize = ROWS_MAX;
const TALLIES_MAX: usize = 3;

const _: () = assert!(
    NOTES_SPINNERS_MAX <= NOTES_LINES_MAX,
    "note spinners never exceed note lines"
);
const _: () = assert!(
    SPIN.as_millis() > 0 && SPIN.as_nanos() == SPIN.as_millis() * 1_000_000,
    "spin steps are whole positive milliseconds so frame and next_spin agree"
);

const AGE_MINUTE_SECONDS: u64 = 60;
const AGE_HOUR_SECONDS: u64 = 3600;
const AGE_DAY_SECONDS: u64 = 86_400;
const AGE_WEEK_SECONDS: u64 = 604_800;

pub const ACCENT: Color = moonlight::ACCENT;
pub const NAME: Color = moonlight::TEXT;
pub const TAG: Color = moonlight::YELLOW;
pub const ERROR: Color = moonlight::RED;
pub const LIT: Color = moonlight::LIFTED;
const RESTING: Color = moonlight::SURFACE;

const MARK: usize = 1;

const LABEL: usize = 3 + MARK + 1 + icons::WIDTH + 1;

const WORKTREE: usize = 4;

const _: () = assert!(
    INDENT.len() + 1 + MARK == flash::GUTTER_WIDTH,
    "view row flash badge replaces indent, dot, and mark without shifting columns"
);

const PROJECT: usize = 3;

const _: () = assert!(
    PROJECT == flash::GUTTER_WIDTH,
    "a folded project's flash badge replaces its gutter without shifting its name"
);

const NAME_KEPT: usize = 12;

const LONG: Duration = Duration::from_secs(1);

#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub struct Listed {
    name: ProjectName,
    kept: ledger::Session,
}

#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub struct ProjectRow {
    listed: Listed,
}

impl ProjectRow {
    #[must_use]
    pub fn of(listed: Listed) -> Self {
        ProjectRow { listed }
    }

    #[must_use]
    pub fn listed(&self) -> &Listed {
        &self.listed
    }

    #[must_use]
    pub fn id(&self) -> ProjectId {
        self.listed.project()
    }

    #[cfg(test)]
    pub fn new(name: &str, id: u64) -> Self {
        ProjectRow::of(Listed::new_project(name, id))
    }
}

impl Listed {
    #[must_use]
    pub fn project(&self) -> ProjectId {
        match self.kept {
            ledger::Session::Project(project) => project,
        }
    }

    pub fn name(&self) -> &ProjectName {
        &self.name
    }

    fn key(&self, view: ViewId) -> Key {
        Key {
            session: self.kept,
            view,
        }
    }

    #[cfg(test)]
    pub fn new_project(name: &str, id: u64) -> Self {
        let kept = ledger::Session::Project(lune_domain::projects::ProjectId::of(id).unwrap());
        Listed {
            name: ProjectName::parse(name).unwrap(),
            kept,
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub enum Place {
    Session(Listed),
    Worktree(WorktreePlace),
    View(ViewPlace),
    Sleeping(SleepingPlace),
    NonTerminal(NonTerminalPlace),
}

impl Place {
    pub fn session(&self) -> &str {
        self.listed().name.as_str()
    }

    pub fn listed(&self) -> &Listed {
        match self {
            Place::Session(session) => session,
            Place::Worktree(place) => place.project.listed(),
            Place::View(place) => place.listed(),
            Place::Sleeping(place) => place.worktree.project.listed(),
            Place::NonTerminal(place) => place.worktree.project.listed(),
        }
    }

    #[must_use]
    pub fn same(&self, other: &Place) -> bool {
        match self {
            Place::Session(a) => matches!(other, Place::Session(b) if a.project() == b.project()),
            Place::Worktree(a) => matches!(other, Place::Worktree(b) if a.same(b)),
            Place::View(a) => matches!(other, Place::View(b) if a.same(b)),
            Place::Sleeping(a) => matches!(other, Place::Sleeping(b) if a.same(b)),
            Place::NonTerminal(a) => matches!(other, Place::NonTerminal(b) if a.same(b)),
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub struct NonTerminalPlace {
    pub worktree: WorktreePlace,
    pub view: ViewId,
    pub kind: NonTerminalKind,
}

impl NonTerminalPlace {
    #[must_use]
    pub fn same(&self, other: &NonTerminalPlace) -> bool {
        self.worktree.same(&other.worktree) && self.view == other.view && self.kind == other.kind
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub enum SidebarViewPlace {
    Terminal(ViewPlace),
    NonTerminal(NonTerminalPlace),
}

impl SidebarViewPlace {
    #[must_use]
    pub fn into_place(self) -> Place {
        match self {
            SidebarViewPlace::Terminal(place) => Place::View(place),
            SidebarViewPlace::NonTerminal(place) => Place::NonTerminal(place),
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub struct SleepingPlace {
    pub worktree: WorktreePlace,
    pub view: ViewId,
}

impl SleepingPlace {
    #[must_use]
    pub fn same(&self, other: &SleepingPlace) -> bool {
        self.worktree.same(&other.worktree) && self.view == other.view
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub struct WorktreePlace {
    pub project: ProjectRow,
    pub worktree: WorktreeId,
}

impl WorktreePlace {
    #[must_use]
    pub fn same(&self, other: &WorktreePlace) -> bool {
        self.project.id() == other.project.id() && self.worktree == other.worktree
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub struct ViewPlace {
    worktree: WorktreePlace,
    view: ViewKey,
}

impl ViewPlace {
    #[must_use]
    pub fn of(worktree: &WorktreePlace, view: ViewKey) -> Self {
        ViewPlace {
            worktree: worktree.clone(),
            view,
        }
    }

    #[must_use]
    pub fn worktree(&self) -> &WorktreePlace {
        &self.worktree
    }

    #[must_use]
    pub fn view(&self) -> ViewKey {
        self.view
    }

    #[must_use]
    pub fn listed(&self) -> &Listed {
        self.worktree.project.listed()
    }

    #[must_use]
    pub fn same(&self, other: &ViewPlace) -> bool {
        self.worktree.same(&other.worktree) && self.view == other.view
    }

    #[cfg(test)]
    pub fn new(worktree: WorktreePlace, view: ViewKey) -> Self {
        ViewPlace { worktree, view }
    }

    #[cfg(test)]
    pub fn new_in(name: &str, project: u64, worktree: u64, view: u32) -> Self {
        let worktree = WorktreeId::of(worktree).unwrap();
        let worktree = WorktreePlace {
            project: ProjectRow::new(name, project),
            worktree,
        };
        ViewPlace::new(worktree, ViewKey::terminal(view))
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub struct TerminalPlace {
    worktree: WorktreePlace,
    terminal: TerminalKey,
}

impl TerminalPlace {
    #[must_use]
    pub fn new(worktree: WorktreePlace, terminal: TerminalKey) -> Self {
        TerminalPlace { worktree, terminal }
    }

    fn of(worktree: &WorktreePlace, terminal: TerminalKey) -> Self {
        TerminalPlace {
            worktree: worktree.clone(),
            terminal,
        }
    }

    #[must_use]
    pub fn terminal(&self) -> TerminalKey {
        self.terminal
    }

    #[must_use]
    pub fn listed(&self) -> &Listed {
        self.worktree.project.listed()
    }

    #[must_use]
    pub fn into_parts(self) -> (WorktreePlace, TerminalKey) {
        (self.worktree, self.terminal)
    }

    #[must_use]
    pub fn view_place(&self) -> ViewPlace {
        ViewPlace::of(&self.worktree, ViewKey::of(self.terminal))
    }

    #[must_use]
    pub fn same(&self, other: &TerminalPlace) -> bool {
        self.worktree.same(&other.worktree) && self.terminal == other.terminal
    }

    #[must_use]
    pub fn matches_view(&self, other: &ViewPlace) -> bool {
        self.worktree.same(&other.worktree) && other.view == ViewKey::of(self.terminal)
    }

    #[cfg(test)]
    pub fn new_in(name: &str, project: u64, worktree: u64, terminal: u32) -> Self {
        let worktree = WorktreeId::of(worktree).unwrap();
        let worktree = WorktreePlace {
            project: ProjectRow::new(name, project),
            worktree,
        };
        let made = luned::mux::own::OwnMade::from_nanos(0);
        let terminal = TerminalKey {
            id: NonZeroU32::new(terminal).unwrap(),
            made,
        };
        TerminalPlace { worktree, terminal }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub struct ViewKey(TerminalKey);

impl ViewKey {
    #[must_use]
    pub const fn of(key: TerminalKey) -> ViewKey {
        ViewKey(key)
    }

    #[must_use]
    pub const fn key(self) -> TerminalKey {
        self.0
    }
}

impl ViewKey {
    #[cfg(test)]
    pub fn terminal(id: u32) -> Self {
        let made = luned::mux::own::OwnMade::from_nanos(0);
        ViewKey(TerminalKey {
            id: NonZeroU32::new(id).unwrap(),
            made,
        })
    }
}

impl fmt::Display for ViewKey {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        self.key().id.fmt(f)
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Seat {
    pub on: Machine,
    pub project: ProjectId,
    pub at: Sitting,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum SeatedView {
    Terminal(ViewKey),
    NonTerminal(ViewId),
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum SeatedLayout {
    Unlaid,
    Disconnected(SeatedView),
    Live {
        arranged: Grouped,
        version: Option<api::Version>,
        view: Option<SeatedView>,
    },
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Sitting {
    Home,
    Worktree {
        worktree: WorktreeId,
        layout: SeatedLayout,
    },
}

impl Seat {
    fn worktree(&self) -> Option<WorktreeId> {
        match self.at {
            Sitting::Worktree { worktree, .. } => Some(worktree),
            Sitting::Home => None,
        }
    }

    fn view(&self) -> Option<SeatedView> {
        match self.at {
            Sitting::Worktree {
                layout: SeatedLayout::Live { view, .. },
                ..
            } => view,
            Sitting::Worktree {
                layout: SeatedLayout::Disconnected(view),
                ..
            } => Some(view),
            Sitting::Worktree {
                layout: SeatedLayout::Unlaid,
                ..
            }
            | Sitting::Home => None,
        }
    }

    fn live_arranged(&self) -> Option<(Grouped, Option<api::Version>)> {
        match self.at {
            Sitting::Worktree {
                layout:
                    SeatedLayout::Live {
                        arranged, version, ..
                    },
                ..
            } => Some((arranged, version)),
            Sitting::Worktree {
                layout: SeatedLayout::Unlaid | SeatedLayout::Disconnected(_),
                ..
            }
            | Sitting::Home => None,
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum RightTarget {
    None,
    Home {
        on: Machine,
        project: ProjectId,
    },
    Worktree {
        on: Machine,
        worktree: WorktreeId,
        focused: Option<FocusedView>,
    },
}

impl RightTarget {
    #[must_use]
    pub fn machine(&self) -> &Machine {
        match self {
            RightTarget::None => &Machine::Local,
            RightTarget::Home { on, .. } | RightTarget::Worktree { on, .. } => on,
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct HereAgent {
    pub on: Machine,
    pub session: SessionName,
    pub view: TerminalKey,
    pub dir: Dir,
    pub harness: agents::Harness,
}

#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub enum Spot {
    Machine(Machine),
    Local(Place),
    Remote(Destination, Place),
    Making(Machine, MenuId),
}

impl Spot {
    fn on(machine: &Machine, place: Place) -> Spot {
        match machine {
            Machine::Local => Spot::Local(place),
            Machine::Remote(destination) => Spot::Remote(destination.clone(), place),
        }
    }

    fn machine(&self) -> Machine {
        match self {
            Spot::Machine(machine) | Spot::Making(machine, _) => machine.clone(),
            Spot::Local(_) => Machine::Local,
            Spot::Remote(destination, _) => Machine::Remote(destination.clone()),
        }
    }

    fn is_on(&self, machine: &Machine) -> bool {
        match (self, machine) {
            (Spot::Machine(spot_machine) | Spot::Making(spot_machine, _), machine) => {
                spot_machine == machine
            }
            (Spot::Local(_), Machine::Local) => true,
            (Spot::Remote(destination, _), Machine::Remote(other)) => destination == other,
            (Spot::Local(_), Machine::Remote(_)) | (Spot::Remote(..), Machine::Local) => false,
        }
    }

    fn place(&self) -> Option<&Place> {
        match self {
            Spot::Machine(_) | Spot::Making(..) => None,
            Spot::Local(place) | Spot::Remote(_, place) => Some(place),
        }
    }

    fn same(&self, other: &Spot) -> bool {
        match self {
            Spot::Machine(a) => matches!(other, Spot::Machine(b) if a == b),
            Spot::Local(a) => matches!(other, Spot::Local(b) if a.same(b)),
            Spot::Remote(a_on, a) => {
                matches!(other, Spot::Remote(b_on, b) if a_on == b_on && a.same(b))
            }
            Spot::Making(a_on, a) => {
                matches!(other, Spot::Making(b_on, b) if a_on == b_on && a == b)
            }
        }
    }

    fn worktree(&self) -> Option<Spot> {
        match self.place()? {
            Place::Session(_) => None,
            Place::Worktree(_) => Some(self.clone()),
            Place::View(place) => Some(Spot::on(
                &self.machine(),
                Place::Worktree(place.worktree.clone()),
            )),
            Place::Sleeping(place) => Some(Spot::on(
                &self.machine(),
                Place::Worktree(place.worktree.clone()),
            )),
            Place::NonTerminal(place) => Some(Spot::on(
                &self.machine(),
                Place::Worktree(place.worktree.clone()),
            )),
        }
    }

    fn folding(&self) -> Folding {
        match self.place() {
            None => Folding::Machine,
            Some(Place::Session(session)) => Folding::Project(session.project()),
            Some(Place::Worktree(place)) => Folding::Worktree(place.worktree),
            Some(Place::View(place)) => Folding::Worktree(place.worktree.worktree),
            Some(Place::Sleeping(place)) => Folding::Worktree(place.worktree.worktree),
            Some(Place::NonTerminal(place)) => Folding::Worktree(place.worktree.worktree),
        }
    }

    fn placed(self) -> Option<(Machine, Place)> {
        match self {
            Spot::Machine(_) | Spot::Making(..) => None,
            Spot::Local(place) => Some((Machine::Local, place)),
            Spot::Remote(destination, place) => Some((Machine::Remote(destination), place)),
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum SpinnerFrame {
    F0,
    F1,
    F2,
    F3,
    F4,
    F5,
    F6,
    F7,
    F8,
    F9,
}

impl SpinnerFrame {
    pub const REST: Self = Self::F0;

    const ALL: [Self; 10] = [
        Self::F0,
        Self::F1,
        Self::F2,
        Self::F3,
        Self::F4,
        Self::F5,
        Self::F6,
        Self::F7,
        Self::F8,
        Self::F9,
    ];

    #[must_use]
    pub fn at(wall: SystemTime) -> Self {
        let since = wall
            .duration_since(SystemTime::UNIX_EPOCH)
            .unwrap_or(Duration::ZERO);
        let turns = since.as_millis() / SPIN.as_millis();
        let frames = u128::try_from(Self::ALL.len()).expect("a spinner of ten frames");
        let index = usize::try_from(turns % frames).expect("a frame of the spinner's");
        Self::ALL[index]
    }

    #[must_use]
    pub const fn glyph(self) -> &'static str {
        match self {
            Self::F0 => "⠋",
            Self::F1 => "⠙",
            Self::F2 => "⠹",
            Self::F3 => "⠸",
            Self::F4 => "⠼",
            Self::F5 => "⠴",
            Self::F6 => "⠦",
            Self::F7 => "⠧",
            Self::F8 => "⠇",
            Self::F9 => "⠏",
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum LiveMark {
    Waiting,
    Idle,
    Busy,
    Error,
    Shell,
    Sleeping,
    Other(char),
    Unreported,
}

impl LiveMark {
    fn of(agent: &Agent) -> Self {
        match AgentStatus::of_api(agent) {
            AgentStatus::Blocked { .. } => LiveMark::Waiting,
            AgentStatus::Idle | AgentStatus::Stopped | AgentStatus::Done { .. } => LiveMark::Idle,
            AgentStatus::Working => LiveMark::Busy,
            AgentStatus::Error { .. } => LiveMark::Error,
            AgentStatus::Shell => LiveMark::Shell,
            AgentStatus::Other(word) => {
                initial(word.as_str()).map_or(LiveMark::Unreported, LiveMark::Other)
            }
            AgentStatus::Unreported => LiveMark::Unreported,
        }
    }

    #[must_use]
    pub fn glyph(self, spinner_frame: SpinnerFrame) -> (String, Style) {
        Mark::from(self).glyph(spinner_frame)
    }
}

impl From<LiveMark> for Mark {
    fn from(mark: LiveMark) -> Self {
        match mark {
            LiveMark::Waiting => Mark::Waiting,
            LiveMark::Idle => Mark::Idle,
            LiveMark::Busy => Mark::Busy,
            LiveMark::Error => Mark::Error,
            LiveMark::Shell => Mark::Shell,
            LiveMark::Sleeping => Mark::Sleeping,
            LiveMark::Other(letter) => Mark::Other(letter),
            LiveMark::Unreported => Mark::Unreported,
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Mark {
    Waiting,
    Idle,
    Finished,
    Busy,
    Error,
    Shell,
    Sleeping,
    Other(char),
    Unreported,
    Passed,
    Failed,
    Ran,
}

impl Mark {
    fn of(agent: &Agent) -> Self {
        LiveMark::of(agent).into()
    }

    fn is_news(&self) -> bool {
        matches!(
            self,
            Mark::Finished | Mark::Passed | Mark::Failed | Mark::Ran
        )
    }

    fn needs_you(&self) -> bool {
        matches!(self, Mark::Waiting)
    }

    pub fn glyph(&self, spinner_frame: SpinnerFrame) -> (String, Style) {
        let style = Style::new();
        match self {
            Mark::Waiting => ("●".to_owned(), Look::Waiting.label()),
            Mark::Idle => ("✓".to_owned(), Look::Seen.label()),
            Mark::Finished | Mark::Passed => ("✓".to_owned(), Look::Done.label()),
            Mark::Busy => (spinner_frame.glyph().to_owned(), style.fg(TAG)),
            Mark::Error | Mark::Failed => ("✗".to_owned(), Look::Failed.label()),
            Mark::Shell => ("$".to_owned(), style.add_modifier(Modifier::DIM)),
            Mark::Sleeping => ("☾".to_owned(), Look::Seen.label()),
            Mark::Other(letter) => (letter.to_string(), style.fg(TAG)),
            Mark::Unreported => ("?".to_owned(), style.add_modifier(Modifier::DIM)),
            Mark::Ran => ("$".to_owned(), style),
        }
    }
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, PartialOrd, Ord)]
enum Look {
    #[default]
    Seen,
    Plain,
    Working,
    News,
    Done,
    Failed,
    Waiting,
}

impl Look {
    fn of(mark: Option<&Mark>, unread: bool) -> Self {
        match mark {
            Some(Mark::Waiting) => Look::Waiting,
            Some(Mark::Finished | Mark::Passed) => Look::Done,
            Some(Mark::Failed) => Look::Failed,
            Some(Mark::Ran) => Look::News,
            Some(Mark::Idle) if unread => Look::Done,
            Some(Mark::Error) if unread => Look::Failed,
            Some(Mark::Busy | Mark::Shell | Mark::Other(_) | Mark::Unreported) | None if unread => {
                Look::News
            }
            Some(Mark::Busy) => Look::Working,
            Some(Mark::Shell | Mark::Other(_) | Mark::Unreported) => Look::Plain,
            Some(Mark::Idle | Mark::Error | Mark::Sleeping) | None => Look::Seen,
        }
    }

    fn needs_you(self) -> bool {
        self == Look::Waiting
    }

    fn label(self) -> Style {
        let style = Style::new();
        match self {
            Look::Waiting => style.fg(ACCENT).add_modifier(Modifier::BOLD),
            Look::Failed => style.fg(moonlight::RED).add_modifier(Modifier::BOLD),
            Look::Done => style.fg(moonlight::GREEN).add_modifier(Modifier::BOLD),
            Look::News => style.add_modifier(Modifier::BOLD),
            Look::Working | Look::Plain => style,
            Look::Seen => style.add_modifier(Modifier::DIM),
        }
    }

    fn age(self) -> Style {
        match self {
            Look::Failed | Look::Done | Look::News => self.label(),
            Look::Waiting | Look::Working | Look::Plain | Look::Seen => {
                Style::new().add_modifier(Modifier::DIM)
            }
        }
    }
}

fn initial(word: &str) -> Option<char> {
    let initial = word.chars().next()?.to_uppercase().next()?;
    (initial.width() == Some(MARK)).then_some(initial)
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum ActiveShellMark {
    Busy,
    Waiting,
}

impl From<ActiveShellMark> for LiveMark {
    fn from(mark: ActiveShellMark) -> Self {
        match mark {
            ActiveShellMark::Busy => LiveMark::Busy,
            ActiveShellMark::Waiting => LiveMark::Waiting,
        }
    }
}

impl From<ActiveShellMark> for Mark {
    fn from(mark: ActiveShellMark) -> Self {
        LiveMark::from(mark).into()
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum EndedShellMark {
    Passed,
    Failed,
    Ran,
}

impl From<EndedShellMark> for Mark {
    fn from(mark: EndedShellMark) -> Self {
        match mark {
            EndedShellMark::Passed => Mark::Passed,
            EndedShellMark::Failed => Mark::Failed,
            EndedShellMark::Ran => Mark::Ran,
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum ShellMark {
    Active {
        mark: ActiveShellMark,
        since: SystemTime,
    },
    Ended {
        mark: EndedShellMark,
        at: SystemTime,
    },
}

impl ShellMark {
    fn of_active(
        doing: &Doing,
        now: SystemTime,
    ) -> Option<(ActiveShellMark, SystemTime, Option<String>)> {
        let Doing::Going {
            command,
            since,
            front,
        } = doing
        else {
            return None;
        };
        let since = end_of_second(*since)?;
        if now < since.checked_add(LONG)? {
            return None;
        }
        let mark = match front {
            Front::Working => ActiveShellMark::Busy,
            Front::Asking => ActiveShellMark::Waiting,
            Front::Interactive => return None,
        };
        let command = command.as_ref().map(|command| command.as_str().to_owned());
        Some((mark, since, command))
    }

    fn of(doing: &Doing, now: SystemTime) -> Option<(Self, Option<String>)> {
        if let Some((mark, since, command)) = Self::of_active(doing, now) {
            return Some((Self::Active { mark, since }, command));
        }
        let Doing::Ended {
            command,
            at,
            ending,
            took,
        } = doing
        else {
            return None;
        };
        if *took < LONG {
            return None;
        }
        let mark = match ending {
            Some(Ending::Exited(0)) => EndedShellMark::Passed,
            Some(Ending::Exited(_)) => EndedShellMark::Failed,
            Some(Ending::Resumed) | None => EndedShellMark::Ran,
        };
        let at = end_of_second(*at)?;
        let command = command.as_ref().map(|command| command.as_str().to_owned());
        Some((Self::Ended { mark, at }, command))
    }
}

#[derive(Debug)]
struct InvalidStatusSince;

fn parse_status_since(agent: &Agent) -> Result<Option<SystemTime>, InvalidStatusSince> {
    let Some(at) = agent.status_since else {
        return Ok(None);
    };
    if at.seconds < 0 || !(0..1_000_000_000).contains(&at.nanos) {
        return Err(InvalidStatusSince);
    }
    SystemTime::try_from(at)
        .map(Some)
        .map_err(|_| InvalidStatusSince)
}

#[derive(Clone, Debug, PartialEq, Eq)]
struct Marked {
    mark: Mark,
    since: Option<SystemTime>,
}

impl Marked {
    fn of(agent: &Agent) -> Self {
        let since = parse_status_since(agent).ok().flatten();
        Marked {
            mark: Mark::of(agent),
            since,
        }
    }
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
struct Tally {
    waiting: usize,
    dots: usize,
    loudest: Look,
    busy: usize,
    shell: usize,
}

impl Tally {
    fn of(by_view: &[Shows<'_>], flow: Option<&FlowRow>, watch_ready: bool) -> Tally {
        let marks = || by_view.iter().filter_map(Shows::mark);
        let flow_waits = flow.is_some_and(|flow| flow.status.needs_you());
        Tally {
            waiting: marks().filter(|mark| mark.needs_you()).count() + usize::from(watch_ready),
            dots: by_view.iter().filter(|shows| shows.dotted()).count(),
            loudest: by_view
                .iter()
                .map(Shows::look)
                .chain(flow_waits.then_some(Look::Waiting))
                .chain(watch_ready.then_some(Look::Waiting))
                .max()
                .unwrap_or_default(),
            busy: marks().filter(|mark| **mark == Mark::Busy).count(),
            shell: marks().filter(|mark| **mark == Mark::Shell).count(),
        }
    }

    fn sum(tallies: impl Iterator<Item = Tally>) -> Tally {
        tallies.fold(Tally::default(), |sum, it| Tally {
            waiting: sum.waiting + it.waiting,
            dots: sum.dots + it.dots,
            loudest: sum.loudest.max(it.loudest),
            busy: sum.busy + it.busy,
            shell: sum.shell + it.shell,
        })
    }
}

struct Shows<'a> {
    terminal: &'a FoundTerminal,
    marked: Option<Marked>,
    label: String,
    unread: bool,
}

impl Shows<'_> {
    fn mark(&self) -> Option<&Mark> {
        self.marked.as_ref().map(|marked| &marked.mark)
    }

    fn dotted(&self) -> bool {
        dotted(self.unread, self.marked.as_ref())
    }

    fn look(&self) -> Look {
        Look::of(self.mark(), self.unread)
    }
}

fn dotted(unread: bool, marked: Option<&Marked>) -> bool {
    unread || marked.is_some_and(|marked| marked.mark.is_news())
}

fn dot() -> Span<'static> {
    Span::styled(NEW, Style::new().fg(ACCENT).add_modifier(Modifier::BOLD))
}

fn end_of_second(at: SystemTime) -> Option<SystemTime> {
    at.checked_add(Duration::from_millis(999))
}

fn ran(told: &Told) -> Ran {
    let doing = match told {
        Told::Unhooked => return Ran::Unhooked,
        Told::Unread => return Ran::Unknown,
        Told::Doing(doing) => doing,
    };
    match doing {
        Doing::Going { command, .. } => Ran::Going(command.clone()),
        Doing::Stopped { command, .. } => Ran::Stopped(command.clone()),
        Doing::Ended {
            command: Some(command),
            at,
            ending,
            ..
        } => Ran::Ended(menu::Ended {
            command: command.clone(),
            ending: *ending,
            at: *at,
        }),
        Doing::Ended { command: None, .. } => Ran::EndedUnsaid,
        Doing::Ready => Ran::Ready,
    }
}

fn long_at(doing: &Doing) -> Option<SystemTime> {
    match doing {
        Doing::Going { since, .. } => end_of_second(*since)?.checked_add(LONG),
        Doing::Ended { .. } | Doing::Stopped { .. } | Doing::Ready => None,
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Badge {
    Waiting(NonZeroUsize),
    New,
    Busy,
}

impl Badge {
    fn of(tally: Tally, folded: bool) -> Option<Self> {
        if let Some(waiting) = NonZeroUsize::new(tally.waiting) {
            return Some(Self::Waiting(waiting));
        }
        if folded && tally.dots > 0 {
            return Some(Self::New);
        }
        if folded && tally.busy > 0 {
            return Some(Self::Busy);
        }
        None
    }

    fn span(self, spinner_frame: SpinnerFrame) -> Span<'static> {
        match self {
            Self::Waiting(_) => {
                let (_, style) = Mark::Waiting.glyph(SpinnerFrame::REST);
                Span::styled(self.text(spinner_frame), style)
            }
            Self::New => dot(),
            Self::Busy => {
                let (_, style) = Mark::Busy.glyph(spinner_frame);
                Span::styled(self.text(spinner_frame), style)
            }
        }
    }

    fn text(self, spinner_frame: SpinnerFrame) -> String {
        match self {
            Self::Waiting(waiting) => {
                let (dot, _) = Mark::Waiting.glyph(SpinnerFrame::REST);
                format!("{dot}{waiting}")
            }
            Self::New => NEW.to_owned(),
            Self::Busy => Mark::Busy.glyph(spinner_frame).0,
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
enum Row {
    Machine {
        machine: Machine,
        name: String,
        away: Option<Away>,
        heads: Heads,
    },
    Project {
        machine: Machine,
        project: ProjectRow,
        hits: Vec<usize>,
        under: Under,
        here: bool,
        colour: Color,
        badge: Option<Badge>,
    },
    Worktree {
        machine: Machine,
        place: WorktreePlace,
        named: Named<Checkout>,
        missing: bool,
        hits: Vec<usize>,
        under: Under,
        here: bool,
        colour: Color,
        badge: Option<Badge>,
        tally: Tally,
        flow: Option<Box<FlowRow>>,
        watch_badge: Option<String>,
    },
    View {
        machine: Machine,
        place: ViewPlace,
        view_id: ViewId,
        here: bool,
        unread: bool,
        marked: Option<Marked>,
        icon: Option<&'static str>,
        label: String,
        hits: Vec<usize>,
    },
    Sleeping {
        machine: Machine,
        place: SleepingPlace,
        rest: Rest,
        icon: &'static str,
        label: String,
        since: SystemTime,
        hits: Vec<usize>,
    },
    NonTerminal {
        machine: Machine,
        place: NonTerminalPlace,
        here: bool,
        hits: Vec<usize>,
    },
    Making {
        machine: Machine,
        menu: MenuId,
        of: String,
        failed: bool,
        here: bool,
    },
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Heads {
    Nothing,
    Projects {
        folded: Option<Look>,
        here: bool,
        badge: Option<Badge>,
    },
}

#[derive(Clone, Debug, PartialEq, Eq)]
struct Checkout {
    branch: Said,
    status: String,
    changed: Option<Changed>,
    pull_request: Option<Numbered>,
    issue: Option<Box<IssueNumbered>>,
}

pub use named::{Branched, Named};

mod named {
    use lune_protocol::said::Said;

    use super::Checkout;

    #[derive(Clone, Debug, PartialEq, Eq)]
    pub struct Named<C>(Kind<C>);

    #[derive(Clone, Debug, PartialEq, Eq)]
    enum Kind<C> {
        Unbranched(Said),
        Branch(C),
        Apart { name: Said, checkout: C },
    }

    pub trait Branched {
        fn branch(&self) -> &str;
    }

    impl Branched for Checkout {
        fn branch(&self) -> &str {
            self.branch.as_str()
        }
    }

    impl Branched for Said {
        fn branch(&self) -> &str {
            self.as_str()
        }
    }

    impl<C: Branched> Named<C> {
        #[must_use]
        pub fn of(name: Said, checkout: Option<C>) -> Named<C> {
            Named(match checkout {
                None => Kind::Unbranched(name),
                Some(checkout) if checkout.branch() == name.as_str() => Kind::Branch(checkout),
                Some(checkout) => Kind::Apart { name, checkout },
            })
        }

        #[must_use]
        pub fn name(&self) -> &str {
            match &self.0 {
                Kind::Unbranched(name) | Kind::Apart { name, .. } => name.as_str(),
                Kind::Branch(checkout) => checkout.branch(),
            }
        }

        #[must_use]
        pub fn apart(&self) -> Option<&C> {
            match &self.0 {
                Kind::Apart { checkout, .. } => Some(checkout),
                Kind::Unbranched(_) | Kind::Branch(_) => None,
            }
        }

        #[must_use]
        pub(super) fn same_branch(&self) -> Option<&C> {
            match &self.0 {
                Kind::Branch(checkout) => Some(checkout),
                Kind::Unbranched(_) | Kind::Apart { .. } => None,
            }
        }

        #[must_use]
        pub(super) fn height(&self) -> usize {
            match &self.0 {
                Kind::Unbranched(_) | Kind::Branch(_) => 1,
                Kind::Apart { .. } => 2,
            }
        }
    }
}

fn changed_shown(changed: Changed) -> (Vec<Span<'static>>, usize) {
    let (added, deleted) = (changed.added(), changed.deleted());
    let mut spans = Vec::new();
    if added > 0 {
        spans.push(Span::styled(
            format!("+{added}"),
            Style::new().fg(moonlight::GREEN),
        ));
    }
    if deleted > 0 {
        if added > 0 {
            spans.push(Span::raw(" "));
        }
        spans.push(Span::styled(
            format!("-{deleted}"),
            Style::new().fg(moonlight::RED),
        ));
    }
    let width = spans.iter().map(Span::width).sum();
    (spans, width)
}

#[derive(Clone, Debug, PartialEq, Eq)]
struct Numbered {
    number: Attached<github::PullNumber>,
    state: NumberedState,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum NumberedState {
    Open {
        draft: bool,
        checks: Option<Verdict>,
        conflicting: bool,
        stale: bool,
    },
    Merged,
}

#[derive(Clone, Debug, PartialEq, Eq)]
struct Attached<T> {
    number: T,
    repository: Option<github::NameWithOwner>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
struct IssueNumbered(statusbar::IssueInfo);

impl Attached<github::PullNumber> {
    fn of_pull(page: &github::PullPage) -> Self {
        Attached {
            number: page.number(),
            repository: page.is_on_github().then(|| page.repository().clone()),
        }
    }

    fn link(&self) -> Option<Link> {
        self.repository
            .as_ref()
            .map(|repository| Link::pull(repository.clone(), self.number))
    }
}

pub const LINEAR_ISSUE_COLOUR: Color = moonlight::BLUE;

#[must_use]
pub const fn issue_colour(state: IssueState) -> Color {
    match state {
        IssueState::Open => moonlight::GREEN,
        IssueState::Closed => moonlight::MAUVE,
    }
}

impl IssueNumbered {
    fn of(issue: &Issue) -> IssueNumbered {
        let source = match &issue.kind {
            IssueKind::GitHub { page, state } => statusbar::IssueSource::GitHub {
                number: page.number(),
                repository: page.is_on_github().then(|| page.repository().clone()),
                state: *state,
            },
            IssueKind::Linear(page) => statusbar::IssueSource::Linear(page.clone()),
        };
        IssueNumbered(statusbar::IssueInfo {
            source,
            others: issue.others,
        })
    }

    fn link(&self) -> Option<PageLink> {
        self.0.link()
    }

    fn spans(&self) -> (Span<'static>, Option<Span<'static>>) {
        let shown = Span::styled(self.0.label(), Style::new().fg(self.0.colour()));
        let others = (self.0.others != github::Others::NONE).then(|| {
            let others = format!("+{}", self.0.others.get());
            Span::styled(others, Style::new().fg(moonlight::MUTE))
        });
        (shown, others)
    }
}

impl Numbered {
    fn number(&self) -> github::PullNumber {
        self.number.number
    }

    fn shown(&self) -> String {
        self.number.number.to_string()
    }

    fn link(&self) -> Option<Link> {
        self.number.link()
    }

    fn colour(&self) -> Color {
        match self.state {
            NumberedState::Open { draft: false, .. } => moonlight::GREEN,
            NumberedState::Open { draft: true, .. } => moonlight::MUTE,
            NumberedState::Merged => moonlight::MAUVE,
        }
    }
}

impl Row {
    fn spot(&self) -> Spot {
        match self {
            Row::Machine { machine, .. } => Spot::Machine(machine.clone()),
            Row::Project {
                machine, project, ..
            } => Spot::on(machine, Place::Session(project.listed().clone())),
            Row::Worktree { machine, place, .. } => {
                Spot::on(machine, Place::Worktree(place.clone()))
            }
            Row::View { machine, place, .. } => Spot::on(machine, Place::View(place.clone())),
            Row::Sleeping { machine, place, .. } => {
                Spot::on(machine, Place::Sleeping(place.clone()))
            }
            Row::NonTerminal { machine, place, .. } => {
                Spot::on(machine, Place::NonTerminal(place.clone()))
            }
            Row::Making { machine, menu, .. } => Spot::Making(machine.clone(), *menu),
        }
    }

    fn view_in_worktree(&self) -> Option<(&Machine, ProjectId, WorktreeId, ViewId)> {
        match self {
            Row::View {
                machine,
                place,
                view_id,
                ..
            } => {
                let worktree = place.worktree();
                Some((machine, worktree.project.id(), worktree.worktree, *view_id))
            }
            Row::Sleeping { machine, place, .. } => {
                let worktree = &place.worktree;
                Some((
                    machine,
                    worktree.project.id(),
                    worktree.worktree,
                    place.view,
                ))
            }
            Row::NonTerminal { machine, place, .. } => {
                let worktree = &place.worktree;
                Some((
                    machine,
                    worktree.project.id(),
                    worktree.worktree,
                    place.view,
                ))
            }
            Row::Machine { .. }
            | Row::Project { .. }
            | Row::Worktree { .. }
            | Row::Making { .. } => None,
        }
    }

    fn is_spot(&self, spot: &Spot) -> bool {
        match self {
            Row::Machine { machine, .. } => {
                matches!(spot, Spot::Machine(other) if other == machine)
            }
            Row::Project {
                machine, project, ..
            } => {
                spot.is_on(machine)
                    && matches!(spot.place(), Some(Place::Session(other)) if other.project() == project.id())
            }
            Row::Worktree { machine, place, .. } => {
                spot.is_on(machine)
                    && matches!(spot.place(), Some(Place::Worktree(other)) if other.same(place))
            }
            Row::View { machine, place, .. } => {
                spot.is_on(machine)
                    && matches!(spot.place(), Some(Place::View(other)) if other.same(place))
            }
            Row::Sleeping { machine, place, .. } => {
                spot.is_on(machine)
                    && matches!(spot.place(), Some(Place::Sleeping(other)) if other.same(place))
            }
            Row::NonTerminal { machine, place, .. } => {
                spot.is_on(machine)
                    && matches!(spot.place(), Some(Place::NonTerminal(other)) if other.same(place))
            }
            Row::Making { machine, menu, .. } => {
                matches!(spot, Spot::Making(on, of) if on == machine && of == menu)
            }
        }
    }

    fn own(&self) -> usize {
        match self {
            Row::Worktree {
                named,
                flow,
                watch_badge,
                ..
            } => named.height() + usize::from(flow.is_some()) + usize::from(watch_badge.is_some()),
            Row::Machine { .. }
            | Row::Project { .. }
            | Row::View { .. }
            | Row::Sleeping { .. }
            | Row::NonTerminal { .. }
            | Row::Making { .. } => 1,
        }
    }

    #[cfg(test)]
    fn spinning(&self) -> bool {
        match self {
            Row::Machine {
                heads: Heads::Projects { badge, .. },
                ..
            }
            | Row::Project { badge, .. }
            | Row::Worktree { badge, .. } => matches!(badge, Some(Badge::Busy)),
            Row::Machine {
                heads: Heads::Nothing,
                ..
            }
            | Row::Sleeping { .. }
            | Row::NonTerminal { .. } => false,
            Row::View { marked, .. } => marked
                .as_ref()
                .is_some_and(|marked| marked.mark == Mark::Busy),
            Row::Making { failed, .. } => !failed,
        }
    }

    fn needs_you(&self) -> bool {
        match self {
            Row::Machine {
                heads: Heads::Projects { folded, .. },
                ..
            } => folded.is_some_and(Look::needs_you),
            Row::Machine {
                heads: Heads::Nothing,
                ..
            }
            | Row::Sleeping { .. }
            | Row::NonTerminal { .. } => false,
            Row::Project { under, .. } => under.hidden().is_some_and(Look::needs_you),
            Row::Worktree {
                under,
                flow,
                watch_badge,
                ..
            } => {
                under.hidden().is_some_and(Look::needs_you)
                    || flow.as_ref().is_some_and(|flow| flow.status.needs_you())
                    || watch_badge.is_some()
            }
            Row::View { marked, .. } => marked
                .as_ref()
                .is_some_and(|marked| marked.mark.needs_you()),
            Row::Making { failed, .. } => *failed,
        }
    }

    fn since(&self) -> Option<SystemTime> {
        match self {
            Row::Machine { away, .. } => away.as_ref().and_then(|away| away.said().1),
            Row::View { marked, .. } => marked.as_ref().and_then(|marked| marked.since),
            Row::Sleeping { since, .. } => Some(*since),
            Row::Project { .. }
            | Row::Worktree { .. }
            | Row::NonTerminal { .. }
            | Row::Making { .. } => None,
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Under {
    Rows,
    Folded(Look),
    Empty(Look),
}

impl Under {
    fn hidden(self) -> Option<Look> {
        match self {
            Under::Folded(loudest) | Under::Empty(loudest) => Some(loudest),
            Under::Rows => None,
        }
    }

    fn folded(self) -> bool {
        matches!(self, Under::Folded(_))
    }

    fn folded_look(self) -> Option<Look> {
        match self {
            Under::Folded(loudest) => Some(loudest),
            Under::Rows | Under::Empty(_) => None,
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
enum Away {
    Reaching,
    Here,
    Unreached {
        since: Option<SystemTime>,
        word: &'static str,
        why: String,
        ssh_said: Option<String>,
    },
}

impl Away {
    fn of(unreached: &remote::Unreached) -> Away {
        let word = match unreached.stopped {
            Some(Stopped::Ended(remote::unreached::Ended { code: Some(255) })) => "unreachable",
            Some(Stopped::Ended(remote::unreached::Ended { code: Some(127) })) => "no lune there",
            Some(Stopped::Ended(remote::unreached::Ended { code: Some(1) })) => "lune there failed",
            Some(Stopped::Ended(_)) => "ssh ended",
            Some(Stopped::Unstarted(())) => "ssh did not start",
            Some(Stopped::Said(())) => "its login prints",
            Some(Stopped::Silent(())) => "no answer",
            Some(Stopped::Lost(())) => "lost",
            Some(Stopped::Unwatched(())) => "not watched",
            Some(Stopped::Incompatible(())) => "incompatible",
            None => "unreached",
        };
        let since = unreached.since.and_then(|at| SystemTime::try_from(at).ok());
        let ssh_said = unreached.ssh_said.clone();
        Away::Unreached {
            since,
            word,
            why: unreached.why.clone(),
            ssh_said,
        }
    }

    fn said(&self) -> (&'static str, Option<SystemTime>) {
        match self {
            Away::Reaching => ("reaching…", None),
            Away::Here => ("this machine", None),
            Away::Unreached { since, word, .. } => (word, *since),
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Hash)]
enum Topic {
    Luned,
    Projects(Machine),
    Unlisted,
    Unread,
    UnreadHosts,
    Reach(Destination),
    Flow(Machine, WorktreeId),
    Folds,
    News,
}

impl Topic {
    fn on(&self) -> Option<&Destination> {
        match self {
            Topic::Projects(Machine::Remote(on))
            | Topic::Reach(on)
            | Topic::Flow(Machine::Remote(on), _) => Some(on),
            Topic::Projects(Machine::Local)
            | Topic::Flow(Machine::Local, _)
            | Topic::Luned
            | Topic::Unlisted
            | Topic::Unread
            | Topic::UnreadHosts
            | Topic::Folds
            | Topic::News => None,
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
enum KnownHolds {
    Folder(KnownWorktree),
    Clone {
        worktrees: Vec<KnownWorktree>,
        unopened: rows::Unopened,
    },
}

#[derive(Clone, Debug, PartialEq, Eq)]
struct Known {
    project: ProjectRow,
    dir: Dir,
    holds: KnownHolds,
}

#[derive(Clone, Debug, PartialEq, Eq)]
struct KnownWorktree {
    place: WorktreePlace,
    name: Said,
    folder: Dir,
    seen: projects::Seen,
    used: Option<Used>,
    views: Vec<KnownView>,
    arranged: Option<Grouped>,
    flow: Option<Box<FlowRow>>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
enum KnownView {
    Terminal(KnownTerminal),
    NonTerminal { id: ViewId, kind: NonTerminalKind },
}

impl KnownView {
    fn of<'a>(
        view: &rows::View,
        was_asleep: impl FnOnce(ViewId) -> Option<&'a SleepingTerminal>,
    ) -> Self {
        match view {
            rows::View::Terminal(terminal) => {
                KnownView::Terminal(KnownTerminal::of(terminal, was_asleep))
            }
            rows::View::NonTerminal { id, kind } => KnownView::NonTerminal {
                id: *id,
                kind: *kind,
            },
        }
    }

    fn id(&self) -> ViewId {
        match self {
            KnownView::Terminal(terminal) => terminal.id(),
            KnownView::NonTerminal { id, .. } => *id,
        }
    }

    fn terminal(&self) -> Option<&KnownTerminal> {
        match self {
            KnownView::Terminal(terminal) => Some(terminal),
            KnownView::NonTerminal { .. } => None,
        }
    }
}

impl KnownWorktree {
    fn found(&self) -> impl Iterator<Item = &FoundTerminal> {
        self.views
            .iter()
            .filter_map(KnownView::terminal)
            .filter_map(KnownTerminal::found)
    }

    fn sleeping(&self) -> impl Iterator<Item = &SleepingTerminal> {
        self.views
            .iter()
            .filter_map(KnownView::terminal)
            .filter_map(KnownTerminal::sleeping)
    }

    fn non_terminal(&self, id: ViewId) -> Option<NonTerminalKind> {
        self.views.iter().find_map(|view| match view {
            KnownView::NonTerminal { id: held, kind } if *held == id => Some(*kind),
            KnownView::Terminal(_) | KnownView::NonTerminal { .. } => None,
        })
    }

    fn terminal_ids(&self) -> impl Iterator<Item = ViewId> + '_ {
        self.views
            .iter()
            .filter_map(KnownView::terminal)
            .map(KnownTerminal::id)
    }

    fn view_ids(&self) -> impl Iterator<Item = ViewId> + '_ {
        self.views.iter().map(KnownView::id)
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
enum KnownTerminal {
    Found(FoundTerminal),
    Sleeping(SleepingTerminal),
    Unfound(ViewId),
}

impl KnownTerminal {
    fn of<'a>(
        terminal: &rows::Terminal,
        was_asleep: impl FnOnce(ViewId) -> Option<&'a SleepingTerminal>,
    ) -> Self {
        match &terminal.found {
            rows::Found::Running {
                key,
                command,
                titled,
                told,
            } => KnownTerminal::Found(FoundTerminal {
                id: terminal.id,
                key: *key,
                cwd: terminal.cwd.clone(),
                command: command.as_ref().map(|said| said.as_str().to_owned()),
                topic: titled
                    .as_ref()
                    .and_then(|titled| titled.topic.as_ref())
                    .map(|said| said.as_str().to_owned()),
                told: told.clone(),
                ended: false,
            }),
            rows::Found::Ended { key, titled } => KnownTerminal::Found(FoundTerminal {
                id: terminal.id,
                key: *key,
                cwd: terminal.cwd.clone(),
                command: None,
                topic: titled
                    .as_ref()
                    .and_then(|titled| titled.topic.as_ref())
                    .map(|said| said.as_str().to_owned()),
                told: Told::Unhooked,
                ended: true,
            }),
            rows::Found::Unlisted(key) => KnownTerminal::Found(FoundTerminal {
                id: terminal.id,
                key: *key,
                cwd: terminal.cwd.clone(),
                command: None,
                topic: None,
                told: Told::Unhooked,
                ended: false,
            }),
            rows::Found::Sleeping {
                harness,
                topic,
                since,
            } => KnownTerminal::Sleeping(SleepingTerminal {
                id: terminal.id,
                cwd: terminal.cwd.clone(),
                harness: *harness,
                topic: topic.clone(),
                since: *since,
                rest: Rest::Asleep,
            }),
            rows::Found::Looking => match was_asleep(terminal.id) {
                Some(was) => {
                    assert_eq!(was.id, terminal.id, "a view wakes under its own id");
                    KnownTerminal::Sleeping(SleepingTerminal {
                        rest: Rest::Waking,
                        ..was.clone()
                    })
                }
                None => KnownTerminal::Unfound(terminal.id),
            },
            rows::Found::Lost => KnownTerminal::Unfound(terminal.id),
        }
    }

    fn id(&self) -> ViewId {
        match self {
            KnownTerminal::Found(view) => view.id,
            KnownTerminal::Sleeping(view) => view.id,
            KnownTerminal::Unfound(id) => *id,
        }
    }

    fn found(&self) -> Option<&FoundTerminal> {
        match self {
            KnownTerminal::Found(view) => Some(view),
            KnownTerminal::Sleeping(_) | KnownTerminal::Unfound(_) => None,
        }
    }

    fn sleeping(&self) -> Option<&SleepingTerminal> {
        match self {
            KnownTerminal::Sleeping(view) => Some(view),
            KnownTerminal::Found(_) | KnownTerminal::Unfound(_) => None,
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
struct SleepingTerminal {
    id: ViewId,
    cwd: Dir,
    harness: lune_domain::agent::Harness,
    topic: Option<Said>,
    since: SystemTime,
    rest: Rest,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Rest {
    Asleep,
    Waking,
}

impl Rest {
    fn mark(self) -> Mark {
        match self {
            Rest::Asleep => Mark::Sleeping,
            Rest::Waking => Mark::Busy,
        }
    }
}

impl SleepingTerminal {
    fn label(&self) -> String {
        self.topic.as_ref().map_or_else(
            || self.harness.program().to_owned(),
            |topic| topic.as_str().to_owned(),
        )
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
struct FoundTerminal {
    id: ViewId,
    key: TerminalKey,
    cwd: Dir,
    command: Option<String>,
    topic: Option<String>,
    told: Told,
    ended: bool,
}

impl Known {
    fn of(said: &rows::Project, before: &[Known]) -> Known {
        let was = before.iter().find(|known| known.project.id() == said.id);
        let was_asleep = |id: ViewId| {
            let worktrees = was.map_or_default(Known::worktrees).iter();
            let mut sleeping = worktrees.flat_map(KnownWorktree::sleeping);
            sleeping.find(|sleeping| sleeping.id == id)
        };
        let listed = Listed {
            name: said.name.clone(),
            kept: ledger::Session::Project(said.id),
        };
        let project = ProjectRow::of(listed);
        let known_worktree = |worktree: &rows::Worktree| KnownWorktree {
            place: WorktreePlace {
                project: project.clone(),
                worktree: worktree.id,
            },
            name: worktree.name.clone(),
            folder: worktree.folder.clone(),
            seen: worktree.seen,
            used: worktree.used,
            views: worktree
                .views
                .iter()
                .map(|view| KnownView::of(view, was_asleep))
                .collect(),
            arranged: worktree.arranged,
            flow: worktree.flow.clone(),
        };
        let holds = match &said.holds {
            rows::Holds::Folder(own) => KnownHolds::Folder(known_worktree(own)),
            rows::Holds::Clone {
                worktrees,
                unopened,
            } => KnownHolds::Clone {
                worktrees: worktrees.iter().map(known_worktree).collect(),
                unopened: unopened.clone(),
            },
        };
        Known {
            project,
            dir: said.dir.clone(),
            holds,
        }
    }

    fn worktrees(&self) -> &[KnownWorktree] {
        match &self.holds {
            KnownHolds::Folder(own) => std::slice::from_ref(own),
            KnownHolds::Clone { worktrees, .. } => worktrees,
        }
    }

    fn worktrees_mut(&mut self) -> &mut [KnownWorktree] {
        match &mut self.holds {
            KnownHolds::Folder(own) => std::slice::from_mut(own),
            KnownHolds::Clone { worktrees, .. } => worktrees,
        }
    }

    fn refuses_new_worktree(&self) -> Option<String> {
        match &self.holds {
            KnownHolds::Folder(_) => Some(projects::folder_has_one_worktree(
                self.project.listed().name(),
            )),
            KnownHolds::Clone { .. } => None,
        }
    }

    fn listed(&self) -> &Listed {
        self.project.listed()
    }

    fn order(&self) -> Vec<WorktreeId> {
        self.worktrees()
            .iter()
            .map(|worktree| worktree.place.worktree)
            .collect()
    }

    fn view_ids(&self) -> impl Iterator<Item = ViewId> {
        self.worktrees()
            .iter()
            .flat_map(KnownWorktree::terminal_ids)
    }

    fn terminals(&self) -> impl Iterator<Item = &FoundTerminal> {
        self.worktrees().iter().flat_map(KnownWorktree::found)
    }

    fn placed_terminals(&self) -> impl Iterator<Item = (&WorktreePlace, &FoundTerminal)> {
        let each = self.worktrees().iter();
        each.flat_map(|worktree| worktree.found().map(move |view| (&worktree.place, view)))
    }

    fn terminal(&self, key: TerminalKey) -> Option<&FoundTerminal> {
        self.terminals().find(|view| view.key == key)
    }

    fn has_view(&self, id: ViewId) -> bool {
        self.terminals().any(|view| view.id == id)
    }
}

enum FlashViewPlace<'a> {
    Terminal(&'a ViewPlace),
    NonTerminal(&'a NonTerminalPlace),
}

impl FlashViewPlace<'_> {
    fn to_owned(&self) -> SidebarViewPlace {
        match self {
            FlashViewPlace::Terminal(place) => SidebarViewPlace::Terminal((*place).clone()),
            FlashViewPlace::NonTerminal(place) => SidebarViewPlace::NonTerminal((*place).clone()),
        }
    }
}

enum FlashRow<'a> {
    Project {
        on: &'a Machine,
        project: &'a ProjectRow,
    },
    Worktree {
        on: &'a Machine,
        place: &'a WorktreePlace,
        name: &'a str,
    },
    View {
        on: &'a Machine,
        place: FlashViewPlace<'a>,
        view: ViewId,
        name: &'a str,
    },
}

impl<'a> FlashRow<'a> {
    fn of(row: &'a Row) -> Option<Self> {
        match row {
            Row::Project {
                machine,
                project,
                under: Under::Folded(_),
                ..
            } => Some(FlashRow::Project {
                on: machine,
                project,
            }),
            Row::Worktree {
                machine,
                place,
                named,
                ..
            } => Some(FlashRow::Worktree {
                on: machine,
                place,
                name: named.name(),
            }),
            Row::View {
                machine,
                place,
                view_id,
                label,
                ..
            } => Some(FlashRow::View {
                on: machine,
                place: FlashViewPlace::Terminal(place),
                view: *view_id,
                name: label,
            }),
            Row::NonTerminal { machine, place, .. } => Some(FlashRow::View {
                on: machine,
                place: FlashViewPlace::NonTerminal(place),
                view: place.view,
                name: place.kind.label(),
            }),
            Row::Machine { .. }
            | Row::Project { .. }
            | Row::Sleeping { .. }
            | Row::Making { .. } => None,
        }
    }

    fn id(&self) -> flash::TargetId {
        match self {
            FlashRow::Project { on, project } => {
                flash::TargetId::Project((*on).clone(), project.id())
            }
            FlashRow::Worktree { on, place, .. } => {
                flash::TargetId::Worktree((*on).clone(), place.worktree)
            }
            FlashRow::View { on, view, .. } => flash::TargetId::View((*on).clone(), *view),
        }
    }

    fn name(&self) -> &'a str {
        match self {
            FlashRow::Project { project, .. } => project.listed().name.as_str(),
            FlashRow::Worktree { name, .. } | FlashRow::View { name, .. } => name,
        }
    }

    fn land(&self) -> flash::LandTarget {
        match self {
            FlashRow::Project { on, project } => flash::LandTarget::Project {
                on: (*on).clone(),
                project: project.id(),
            },
            FlashRow::Worktree { on, place, .. } => {
                flash::LandTarget::Focus(flash::FocusTarget::Worktree {
                    on: (*on).clone(),
                    place: (*place).clone(),
                })
            }
            FlashRow::View {
                on, place, view, ..
            } => flash::LandTarget::Focus(flash::FocusTarget::SidebarView {
                on: (*on).clone(),
                place: place.to_owned(),
                view: *view,
            }),
        }
    }
}

fn project_of(spot: &Spot) -> Option<Spot> {
    let listed = spot.place()?.listed().clone();
    Some(Spot::on(&spot.machine(), Place::Session(listed)))
}

fn closed_by(act: &Act, on: &Machine, spot: &Spot) -> bool {
    if spot.machine() != *on {
        return false;
    }
    let Some(place) = spot.place() else {
        return false;
    };
    act.closes(place)
}

fn arranged_for_worktree(
    shelf: &Shelf,
    seat: Option<&Seat>,
    on: &Machine,
    holding: &KnownWorktree,
) -> Option<Grouped> {
    let seated =
        seat.filter(|seat| seat.on == *on && seat.worktree() == Some(holding.place.worktree));
    let live = seated
        .and_then(Seat::live_arranged)
        .and_then(|(arranged, version)| {
            let current = match (version, shelf.version) {
                (Some(seat_version), Some(shelf_version)) => {
                    seat_version.pid == shelf_version.pid && seat_version.seq >= shelf_version.seq
                }
                (None, _) | (_, None) => true,
            };
            current.then_some(arranged)
        });
    live.or(holding.arranged)
}

fn view_id_of(shelves: &[Shelf], on: &Machine, listed: &Listed, view: ViewKey) -> Option<ViewId> {
    let known = shelf(shelves, on)
        .iter()
        .find(|it| it.project.id() == listed.project())?;
    known.terminal(view.key()).map(|view| view.id)
}

fn has_view(shelves: &[Shelf], on: &Machine, project: ProjectId, view_id: ViewId) -> bool {
    shelves
        .iter()
        .find(|shelf| shelf.machine == *on)
        .and_then(|shelf| shelf.known(project))
        .is_some_and(|known| known.has_view(view_id))
}

fn news_key(shelves: &[Shelf], on: &Machine, place: &ViewPlace) -> Option<Key> {
    let listed = place.listed();
    Some(listed.key(view_id_of(shelves, on, listed, place.view)?))
}

#[derive(Debug, Default)]
struct Shelf {
    machine: Machine,
    version: Option<api::Version>,
    shelving: Shelving,
}

#[derive(Debug, Default)]
enum Shelving {
    #[default]
    Unkept,
    Kept(Vec<Known>),
    Refused(String),
}

impl Shelf {
    fn kept(&self) -> Option<&[Known]> {
        match &self.shelving {
            Shelving::Kept(projects) => Some(projects),
            Shelving::Unkept | Shelving::Refused(_) => None,
        }
    }

    fn projects(&self) -> &[Known] {
        self.kept().unwrap_or_default()
    }

    fn projects_mut(&mut self) -> &mut [Known] {
        match &mut self.shelving {
            Shelving::Kept(projects) => projects,
            Shelving::Unkept | Shelving::Refused(_) => &mut [],
        }
    }

    fn refused(&self) -> Option<String> {
        let Shelving::Refused(why) = &self.shelving else {
            return None;
        };
        Some(match &self.machine {
            Machine::Local => format!("luned's projects: {why}"),
            Machine::Remote(destination) => format!("{destination}'s projects: {why}"),
        })
    }

    fn known(&self, project: ProjectId) -> Option<&Known> {
        self.projects()
            .iter()
            .find(|known| known.project.id() == project)
    }

    fn order(&self) -> Vec<ProjectId> {
        self.projects()
            .iter()
            .map(|known| known.project.id())
            .collect()
    }

    fn orders(&self, order: &Order) -> bool {
        match order {
            Order::Projects(order) => permutes(&self.order(), order),
            Order::Worktrees { project, worktrees } => self
                .known(*project)
                .is_some_and(|known| permutes(&known.order(), worktrees)),
            Order::Views { worktree, views } => self
                .known_worktree(*worktree)
                .is_some_and(|known| permutes(&known.view_ids().collect::<Vec<_>>(), views)),
        }
    }

    fn known_worktree(&self, worktree: WorktreeId) -> Option<&KnownWorktree> {
        let mut worktrees = self.projects().iter().flat_map(Known::worktrees);
        worktrees.find(|known| known.place.worktree == worktree)
    }

    fn reorder(&mut self, order: &Order) {
        assert!(self.orders(order), "an order reorders what is kept");
        match order {
            Order::Projects(order) => {
                self.projects_mut()
                    .sort_by_key(|known| position(order, known.project.id()));
            }
            Order::Worktrees { project, worktrees } => {
                let mut known = self.projects_mut().iter_mut();
                let known = known.find(|known| known.project.id() == *project);
                let known = known.expect("the project reordered is shelved");
                let at = |worktree: &KnownWorktree| position(worktrees, worktree.place.worktree);
                known.worktrees_mut().sort_by_key(at);
            }
            Order::Views { worktree, views } => {
                let mut known = self.projects_mut().iter_mut();
                let known = known.find_map(|known| {
                    known
                        .worktrees_mut()
                        .iter_mut()
                        .find(|known| known.place.worktree == *worktree)
                });
                let known = known.expect("the worktree reordered is shelved");
                known.views.sort_by_key(|view| position(views, view.id()));
            }
        }
    }
}

fn position<I: PartialEq + Copy>(order: &[I], id: I) -> usize {
    let at = order.iter().position(|it| *it == id);
    at.expect("an order holds every id it reorders")
}

fn permutes<I: Ord + Copy>(kept: &[I], order: &[I]) -> bool {
    let (mut kept, mut order) = (kept.to_vec(), order.to_vec());
    kept.sort_unstable();
    order.sort_unstable();
    kept == order
}

fn shelved(machine: Machine, projects: Option<&api::Projects>, before: &[Known]) -> Shelf {
    let Some(api::projects::Held::Kept(kept)) = projects.and_then(|it| it.held.as_ref()) else {
        return Shelf {
            machine,
            ..Shelf::default()
        };
    };
    let shelving = match rows::listed(&kept.projects) {
        Ok(listed) => {
            assert_eq!(
                listed.len(),
                kept.projects.len(),
                "a listing read is read whole"
            );
            Shelving::Kept(listed.iter().map(|said| Known::of(said, before)).collect())
        }
        Err(why) => Shelving::Refused(why),
    };
    Shelf {
        machine,
        version: kept.version,
        shelving,
    }
}

fn wanted<I: PartialEq + Copy>(all: &[I], listed: &[I]) -> Vec<I> {
    let mut slots = listed.iter();
    let slot = |id: &I, slots: &mut std::slice::Iter<'_, I>| {
        if listed.contains(id) {
            slots.next().copied().unwrap_or(*id)
        } else {
            *id
        }
    };
    all.iter().map(|id| slot(id, &mut slots)).collect()
}

fn shelves(host: &Host, before: &[Shelf]) -> Vec<Shelf> {
    let here = shelf(before, &Machine::Local);
    let mut shelves = vec![shelved(Machine::Local, host.projects.as_ref(), here)];
    for (remote, destination) in host.remotes.iter().zip(machines::named_once(&host.remotes)) {
        let Some(destination) = destination else {
            continue;
        };
        let projects = match &remote.reached {
            Some(Reached::Host(host)) => host.projects.as_ref(),
            Some(Reached::Unreached(unreached)) => unreached.projects.as_ref(),
            Some(Reached::Reaching(()) | Reached::Here(())) | None => None,
        };
        let machine = Machine::Remote(destination);
        let there = shelf(before, &machine);
        shelves.push(shelved(machine, projects, there));
    }
    shelves
}

fn shelf<'a>(shelves: &'a [Shelf], machine: &Machine) -> &'a [Known] {
    let found = shelves.iter().find(|shelf| shelf.machine == *machine);
    found.map_or(&[], Shelf::projects)
}

struct Seen<'a> {
    projects: &'a [Known],
    agents: &'a [Agent],
    git_statuses: &'a [luned::api::GitStatus],
    pull_requests: &'a [luned::api::PullRequest],
    issues: &'a [luned::api::Issue],
    unread: u32,
    unread_files: &'a [UnreadFile],
    sayings: &'a [Saying],
    watched_reviews: &'a [api::WatchedReview],
}

impl Seen<'_> {
    fn unread_seats(&self) -> Result<Vec<Unread>, unread::Unplaced> {
        seats::unread(self.unread, self.unread_files)
    }

    fn seated(&self) -> HashMap<TerminalKey, &Agent> {
        seated(self.agents)
    }

    fn held_by(&self, listed: &Listed) -> Vec<TerminalKey> {
        let known = self
            .projects
            .iter()
            .filter(|known| known.project.id() == listed.project());
        known
            .flat_map(Known::terminals)
            .map(|view| view.key)
            .collect()
    }

    fn terminals(&self) -> impl Iterator<Item = (&WorktreePlace, &FoundTerminal)> {
        self.projects.iter().flat_map(Known::placed_terminals)
    }
}

struct Machines<'a> {
    here: Seen<'a>,
    others: Vec<(Destination, Result<Seen<'a>, Away>)>,
    left_out: usize,
}

impl<'a> Machines<'a> {
    fn each(self) -> impl Iterator<Item = (Machine, Result<Seen<'a>, Away>)> {
        let others = self.others.into_iter();
        let others = others.map(|(destination, seen)| (Machine::Remote(destination), seen));
        std::iter::once((Machine::Local, Ok(self.here))).chain(others)
    }
}

fn machines<'a>(host: &'a Host, shelves: &'a [Shelf]) -> Machines<'a> {
    let here = Seen {
        projects: shelf(shelves, &Machine::Local),
        agents: &host.agents,
        git_statuses: &host.git_statuses,
        pull_requests: &host.pull_requests,
        issues: &host.issues,
        unread: host.unread,
        unread_files: &host.unread_files,
        sayings: &host.sayings,
        watched_reviews: &host.watched_reviews,
    };
    let mut others = Vec::new();
    let mut named = HashSet::new();
    let mut left_out = 0;
    for remote in &host.remotes {
        let destination = match remote.destination.parse::<Destination>() {
            Ok(destination) if named.insert(destination.clone()) => destination,
            Ok(_) | Err(_) => {
                left_out += 1;
                continue;
            }
        };
        let machine = Machine::Remote(destination.clone());
        let seen = match &remote.reached {
            Some(Reached::Host(host)) => Ok(Seen {
                projects: shelf(shelves, &machine),
                agents: &host.agents,
                git_statuses: &host.git_statuses,
                pull_requests: &host.pull_requests,
                issues: &host.issues,
                unread: host.unread,
                unread_files: &host.unread_files,
                sayings: &host.sayings,
                watched_reviews: &host.watched_reviews,
            }),
            Some(Reached::Reaching(())) => Err(Away::Reaching),
            Some(Reached::Here(())) => Err(Away::Here),
            Some(Reached::Unreached(unreached)) => Err(Away::of(unreached)),
            None => Err(Away::Unreached {
                since: None,
                word: "unreached",
                why: "luned says how it stands in words this lune cannot read, as a newer \
                      luned's"
                    .to_owned(),
                ssh_said: None,
            }),
        };
        others.push((destination, seen));
    }
    Machines {
        here,
        others,
        left_out,
    }
}

#[must_use]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum MakingFocus {
    KeepSidebar,
    TakeRight,
}

#[derive(Debug, PartialEq, Eq)]
pub enum Asked {
    Nothing,
    OpenWorktree {
        on: Machine,
        project: ProjectRow,
    },
    Prunes {
        menu: MenuId,
        on: Machine,
        dir: Dir,
    },
    Prune {
        menu: MenuId,
        on: Machine,
        dir: Dir,
        agreed: BTreeSet<prunes::Deleting>,
    },
    Rebase {
        menu: MenuId,
        on: Machine,
        dir: Dir,
        branch: Said,
    },
    Show {
        on: Machine,
        place: Place,
    },
    Go {
        on: Machine,
        place: Place,
    },
    Flash,
    FocusTile {
        on: Machine,
        worktree: WorktreeId,
        view: ViewId,
        mode: flash::LandMode,
    },
    FlashCancelled,
    Take,
    Copy(PageLink),
    CopyText(Excerpt),
    Log(LogCommand),
    Browse(PageLink),
    Close {
        on: Machine,
        act: Act,
        ticket: u64,
    },
    Open {
        asking: Held,
        on: Machine,
        placing: Placing,
        project: ProjectId,
        beside: ViewKey,
        opens: Opens,
    },
    NewWorktree {
        on: Machine,
        project: ProjectId,
        branch: Branch,
    },
    NewWorktreeAt {
        on: Machine,
        folder: crate::worktrees::Folder,
        branch: Branch,
    },
    NewWorktreeIn {
        on: Machine,
    },
    SleepView {
        on: Machine,
        view: ViewId,
    },
    WakeView {
        on: Machine,
        view: ViewId,
    },
    Welcome {
        asking: Held,
        on: Machine,
        worktree: WorktreeId,
        view: Option<ViewKey>,
    },
    Review {
        asking: Held,
        on: Machine,
        worktree: WorktreeId,
        view: Option<ViewKey>,
    },
    ReviewCommand(ReviewCommand),
    DiffPanel {
        on: Machine,
        worktree: WorktreeId,
    },
    Dashboard {
        on: Machine,
        worktree: Option<WorktreeId>,
    },
    Arrange {
        asking: Held,
        on: Machine,
        worktree: WorktreeId,
        view: Option<ViewKey>,
        arranged: Arranged,
    },
    OpenIn {
        asking: Held,
        on: Machine,
        placing: Placing,
        worktree: WorktreeId,
        opens: Opens,
    },
    Rename {
        on: Machine,
        rename: Rename,
    },
    Make {
        menu: MenuId,
        on: Machine,
        cwd: Dir,
        name: String,
        agent: Option<Argv>,
    },
    MakeAndStartFlow {
        menu: MenuId,
        on: Machine,
        cwd: Dir,
        name: String,
        harness: FlowHarness,
        start: FlowStart,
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
    },
    Pull {
        menu: MenuId,
        on: Machine,
        work: Work,
        wanted: Wanted,
        worked: Vec<Worked>,
        others: Others,
    },
    ResolveIssue {
        menu: MenuId,
        on: Machine,
        dir: Dir,
        number: github::IssueNumber,
    },
    Find {
        menu: MenuId,
        on: Machine,
        dir: Dir,
        agent: agents::Harness,
        ask: crate::skills::AskId,
    },
    Printed {
        menu: MenuId,
        on: Machine,
        session: Listed,
        terminal: TerminalKey,
        ended: menu::Ended,
    },
    Checks {
        menu: MenuId,
        on: Machine,
        page: checks::PullPage,
    },
    Shortcut(Shortcut),
    Brief(Brief),
    Ask(Box<Context>),
    Forward,
    Update,
    FileIssue {
        on: Machine,
    },
    AckPull {
        on: Machine,
        page: checks::PullPage,
        dir: Dir,
    },
    PostReviewComments {
        on: Machine,
        page: lune_protocol::github::GitHubPullPage,
        dir: Dir,
    },
    UnwatchReview {
        on: Machine,
        page: GitHubPullPage,
    },
    OpenFindings {
        on: Machine,
        worktree: WorktreeId,
    },
    OpenFindingsShortcut {
        fallback: Option<(Machine, WorktreeId)>,
    },
    PastReviews,
    Ssh(Destination),
    Forget(Destination),
    Move {
        on: Machine,
        order: Reorder,
        ticket: u64,
    },
    Making {
        menu: MenuId,
        then: MakingFirst,
    },
    ShowMaking {
        menu: MenuId,
        focus: MakingFocus,
    },
    Quit,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Room {
    Free,
    Boxed,
}

#[derive(Debug, PartialEq, Eq)]
pub enum MakingFirst {
    Pull(Asking),
    ResolveIssue {
        on: Machine,
        dir: Dir,
        number: github::IssueNumber,
    },
}

impl MakingFirst {
    fn asked(self, menu: MenuId) -> Asked {
        match self {
            MakingFirst::Pull(Asking {
                on,
                work,
                wanted,
                worked,
                others,
            }) => Asked::Pull {
                menu,
                on,
                work,
                wanted,
                worked,
                others,
            },
            MakingFirst::ResolveIssue { on, dir, number } => Asked::ResolveIssue {
                menu,
                on,
                dir,
                number,
            },
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Held {
    Open,
    Kept,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Placed {
    Sidebar,
    Afloat,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Taken {
    Open(Placed),
    Kept,
}

impl Placed {
    fn of(origin: Origin) -> Placed {
        match origin {
            Origin::Sidebar => Placed::Sidebar,
            Origin::Views => Placed::Afloat,
        }
    }
}

impl Taken {
    fn held(self) -> Held {
        match self {
            Taken::Open(_) => Held::Open,
            Taken::Kept => Held::Kept,
        }
    }
}

struct ActiveMaking {
    making: Making,
    menu: MakingMenu,
}

mod menu_mode {
    use std::collections::{BTreeMap, BTreeSet};
    use std::time::Instant;

    use super::{
        AllKeys, ChordWait, InteractiveMenu, Lead, Menu, MenuId, Movable, Pending, Placed, Search,
        Taken, WaitingMenu,
    };

    #[must_use]
    #[derive(Debug, PartialEq, Eq)]
    pub struct WaitSlot(MenuId);

    impl WaitSlot {
        #[must_use]
        pub fn menu(&self) -> MenuId {
            self.0
        }

        #[cfg(test)]
        pub(crate) fn of(menu: MenuId) -> Self {
            WaitSlot(menu)
        }
    }

    #[derive(Clone, Copy, Debug, PartialEq, Eq)]
    pub struct WaitFull;

    impl WaitFull {
        #[must_use]
        pub fn message(self) -> String {
            self.to_string()
        }
    }

    impl std::fmt::Display for WaitFull {
        fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
            write!(
                f,
                "menu: {} tasks are already running; wait for one to finish",
                super::WORKING_MAX
            )
        }
    }

    pub(super) struct ActiveFlash {
        pub(super) session: crate::flash::Session,
        pub(super) tiles: crate::flash::RightTiles,
    }

    impl ActiveFlash {
        pub(super) fn new(session: crate::flash::Session, tiles: crate::flash::RightTiles) -> Self {
            ActiveFlash { session, tiles }
        }
    }

    pub(super) enum NonMenu {
        Idle,
        Pending(Pending),
        Search(Search),
        Flash(Box<ActiveFlash>),
        Reorder(Movable),
    }

    pub(super) enum Mode {
        Idle,
        Pending(Pending),
        Search(Search),
        Flash(Box<ActiveFlash>),
        Reorder(Movable),
        Menu(Placed, Box<Menu>),
    }

    pub(super) struct OpenSlot(Placed);

    pub(super) struct IdleSlot(());

    impl OpenSlot {
        pub(super) fn taken(self) -> Taken {
            Taken::Open(self.0)
        }
    }

    pub(super) enum TakenSlot {
        Open(OpenSlot),
        Kept,
    }

    impl TakenSlot {
        pub(super) fn taken(self) -> Taken {
            match self {
                TakenSlot::Open(slot) => slot.taken(),
                TakenSlot::Kept => Taken::Kept,
            }
        }
    }

    pub(super) struct ModeStore {
        mode: Mode,
        working: BTreeMap<MenuId, WaitingMenu>,
        reserved: BTreeSet<MenuId>,
        menus: Option<MenuId>,
    }

    impl ModeStore {
        pub(super) fn new() -> Self {
            ModeStore {
                mode: Mode::Idle,
                working: BTreeMap::new(),
                reserved: BTreeSet::new(),
                menus: None,
            }
        }

        pub(super) fn mode(&self) -> &Mode {
            &self.mode
        }

        pub(super) fn is_idle(&self) -> bool {
            matches!(self.mode, Mode::Idle)
        }

        pub(super) fn is_afloat(&self) -> bool {
            matches!(self.mode, Mode::Menu(Placed::Afloat, _))
        }

        pub(super) fn open(&self) -> Option<&Menu> {
            match &self.mode {
                Mode::Menu(_, menu) => Some(menu),
                Mode::Idle
                | Mode::Pending(_)
                | Mode::Search(_)
                | Mode::Flash(_)
                | Mode::Reorder(_) => None,
            }
        }

        pub(super) fn open_mut(&mut self) -> Option<&mut Menu> {
            match &mut self.mode {
                Mode::Menu(_, menu) => Some(menu),
                Mode::Idle
                | Mode::Pending(_)
                | Mode::Search(_)
                | Mode::Flash(_)
                | Mode::Reorder(_) => None,
            }
        }

        pub(super) fn next_menu(&mut self) -> MenuId {
            let next = self.menus.map_or_else(MenuId::first, MenuId::next);
            self.menus = Some(next);
            next
        }

        pub(super) fn enter(&mut self, next: NonMenu) {
            let mode = match next {
                NonMenu::Idle => Mode::Idle,
                NonMenu::Pending(pending) => Mode::Pending(pending),
                NonMenu::Search(search) => Mode::Search(search),
                NonMenu::Flash(flash) => Mode::Flash(flash),
                NonMenu::Reorder(movable) => Mode::Reorder(movable),
            };
            if let Mode::Menu(_, menu) = std::mem::replace(&mut self.mode, mode)
                && let Menu::Waiting(waiting) = *menu
            {
                let replaced = self.working.insert(waiting.number(), waiting);
                assert!(replaced.is_none(), "a menu waits once");
                assert!(
                    self.working.len() <= super::WORKING_MAX,
                    "at most {} waiting menus are kept at once",
                    super::WORKING_MAX
                );
            }
        }

        pub(super) fn open_fresh(
            &mut self,
            placed: Placed,
            make: impl FnOnce(MenuId) -> InteractiveMenu,
        ) -> MenuId {
            let number = self.next_menu();
            self.enter(NonMenu::Idle);
            self.mode = Mode::Menu(placed, Box::new(Menu::Interactive(make(number))));
            number
        }

        pub(super) fn clear_for_menu(&mut self, placed: Placed) -> OpenSlot {
            self.enter(NonMenu::Idle);
            OpenSlot(placed)
        }

        #[expect(
            clippy::needless_pass_by_value,
            reason = "OpenSlot is an affine proof token consumed once when filling the vacated slot"
        )]
        pub(super) fn place_in_slot(&mut self, slot: OpenSlot, menu: InteractiveMenu) {
            assert!(
                matches!(self.mode, Mode::Idle),
                "an open menu applies only when the sidebar mode is idle"
            );
            assert!(
                !self.working.contains_key(&menu.number())
                    && !self.reserved.contains(&menu.number()),
                "an open menu is not also tracked in working or reserved"
            );
            self.mode = Mode::Menu(slot.0, Box::new(Menu::Interactive(menu)));
        }

        #[expect(
            clippy::needless_pass_by_value,
            reason = "OpenSlot is an affine proof token consumed once when filling the vacated slot"
        )]
        pub(super) fn place_waiting(
            &mut self,
            slot: OpenSlot,
            menu: WaitingMenu,
        ) -> Result<(), WaitFull> {
            assert!(
                matches!(self.mode, Mode::Idle),
                "an open menu applies only when the sidebar mode is idle"
            );
            assert!(
                !self.working.contains_key(&menu.number())
                    && !self.reserved.contains(&menu.number()),
                "an open menu is not also tracked in working or reserved"
            );
            if self.waiting_count() >= super::WORKING_MAX {
                return Err(WaitFull);
            }
            self.mode = Mode::Menu(slot.0, Box::new(Menu::Waiting(menu)));
            Ok(())
        }

        pub(super) fn open_when_idle(&mut self, placed: Placed, menu: InteractiveMenu) -> bool {
            if !matches!(self.mode, Mode::Idle)
                || self.working.contains_key(&menu.number())
                || self.reserved.contains(&menu.number())
            {
                return false;
            }
            self.mode = Mode::Menu(placed, Box::new(Menu::Interactive(menu)));
            true
        }

        pub(super) fn close_menu(&mut self) -> bool {
            match &self.mode {
                Mode::Menu(..) => {
                    self.enter(NonMenu::Idle);
                    true
                }
                Mode::Idle
                | Mode::Pending(_)
                | Mode::Search(_)
                | Mode::Flash(_)
                | Mode::Reorder(_) => false,
            }
        }

        #[cfg(test)]
        pub(super) fn drop_menu(&mut self, menu: MenuId) -> bool {
            assert!(
                self.menus.is_some_and(|last| menu <= last),
                "dropped menu {menu} was issued by this sidebar"
            );
            if self.open().is_some_and(|open| open.number() == menu) {
                self.mode = Mode::Idle;
                true
            } else {
                self.working.remove(&menu).is_some()
            }
        }

        pub(super) fn unpend(&mut self) {
            if let Mode::Pending(_) = self.mode {
                self.mode = Mode::Idle;
            }
        }

        pub(super) fn unselect(&mut self) -> Option<IdleSlot> {
            if let Mode::Reorder(_) = self.mode {
                self.mode = Mode::Idle;
                Some(IdleSlot(()))
            } else {
                None
            }
        }

        pub(super) fn idle_slot(&self) -> Option<IdleSlot> {
            matches!(self.mode, Mode::Idle).then_some(IdleSlot(()))
        }

        pub(super) fn assert_idle(&self, _slot: IdleSlot) {
            assert!(
                matches!(self.mode, Mode::Idle),
                "top-level sidebar dispatch runs only when the sidebar mode is idle"
            );
        }

        pub(super) fn clear_to_idle(&mut self) -> IdleSlot {
            self.enter(NonMenu::Idle);
            IdleSlot(())
        }

        pub(super) fn take_chord(&mut self) -> Option<(Lead, IdleSlot)> {
            if !matches!(self.mode, Mode::Pending(Pending::Chord(..))) {
                return None;
            }
            let Mode::Pending(Pending::Chord(lead, _)) =
                std::mem::replace(&mut self.mode, Mode::Idle)
            else {
                unreachable!("matched an active chord mode");
            };
            Some((lead, IdleSlot(())))
        }

        pub(super) fn widen_reorder(&mut self, wider: Movable) {
            if let Mode::Reorder(_) = self.mode {
                self.mode = Mode::Reorder(wider);
            }
        }

        pub(super) fn close_search(&mut self) -> bool {
            if let Mode::Search(_) = self.mode {
                self.mode = Mode::Idle;
                true
            } else {
                false
            }
        }

        pub(super) fn close_flash(&mut self) -> bool {
            if matches!(self.mode, Mode::Flash(_)) {
                self.mode = Mode::Idle;
                true
            } else {
                false
            }
        }

        pub(super) fn flash(&self) -> Option<&ActiveFlash> {
            match &self.mode {
                Mode::Flash(active) => Some(active),
                Mode::Idle
                | Mode::Pending(_)
                | Mode::Search(_)
                | Mode::Reorder(_)
                | Mode::Menu(..) => None,
            }
        }

        pub(super) fn flash_mut(&mut self) -> Option<&mut ActiveFlash> {
            match &mut self.mode {
                Mode::Flash(active) => Some(active),
                Mode::Idle
                | Mode::Pending(_)
                | Mode::Search(_)
                | Mode::Reorder(_)
                | Mode::Menu(..) => None,
            }
        }

        pub(super) fn advance_chord_timer(&mut self, steady: Instant, has_keys: bool) -> bool {
            match &mut self.mode {
                Mode::Pending(Pending::Chord(_, wait @ ChordWait::Until(_))) if has_keys => {
                    if let ChordWait::Until(shows) = *wait
                        && steady >= shows
                    {
                        *wait = ChordWait::Shown;
                        return true;
                    }
                    false
                }
                Mode::Idle
                | Mode::Pending(_)
                | Mode::Search(_)
                | Mode::Flash(_)
                | Mode::Reorder(_)
                | Mode::Menu(..) => false,
            }
        }

        pub(super) fn take_search_seek(&mut self) -> bool {
            match &mut self.mode {
                Mode::Search(search) => search.take_seek(),
                Mode::Idle
                | Mode::Pending(_)
                | Mode::Flash(_)
                | Mode::Reorder(_)
                | Mode::Menu(..) => false,
            }
        }

        pub(super) fn search_mut(&mut self) -> Option<&mut Search> {
            match &mut self.mode {
                Mode::Search(search) => Some(search),
                Mode::Idle
                | Mode::Pending(_)
                | Mode::Flash(_)
                | Mode::Reorder(_)
                | Mode::Menu(..) => None,
            }
        }

        pub(super) fn all_keys_mut(&mut self) -> Option<&mut AllKeys> {
            match &mut self.mode {
                Mode::Pending(Pending::AllKeys(all)) => Some(all),
                Mode::Idle
                | Mode::Pending(Pending::Chord(..))
                | Mode::Search(_)
                | Mode::Flash(_)
                | Mode::Reorder(_)
                | Mode::Menu(..) => None,
            }
        }

        pub(super) fn open_all_keys_from_sidebar_interactive(&mut self) -> bool {
            if let Mode::Menu(Placed::Sidebar, menu) = &self.mode
                && let Menu::Interactive(menu) = menu.as_ref()
                && menu.lists()
            {
                self.mode = Mode::Pending(Pending::AllKeys(AllKeys::default()));
                return true;
            }
            false
        }

        pub(super) fn take_open_interactive(&mut self) -> Option<(InteractiveMenu, OpenSlot)> {
            if !matches!(self.mode, Mode::Menu(_, ref menu) if matches!(menu.as_ref(), Menu::Interactive(_)))
            {
                return None;
            }
            match std::mem::replace(&mut self.mode, Mode::Idle) {
                Mode::Menu(placed, menu) => match *menu {
                    Menu::Interactive(menu) => Some((menu, OpenSlot(placed))),
                    Menu::Waiting(waiting) => {
                        self.mode = Mode::Menu(placed, Box::new(Menu::Waiting(waiting)));
                        None
                    }
                },
                other => {
                    self.mode = other;
                    None
                }
            }
        }

        pub(super) fn take_waiting_into<T>(
            &mut self,
            menu: MenuId,
            extract: impl FnOnce(WaitingMenu) -> Result<T, WaitingMenu>,
        ) -> Option<(T, TakenSlot)> {
            if matches!(
                &self.mode,
                Mode::Menu(_, open) if matches!(open.as_ref(), Menu::Waiting(waiting) if waiting.number() == menu)
            ) {
                let Mode::Menu(placed, open) = std::mem::replace(&mut self.mode, Mode::Idle) else {
                    unreachable!("matched an open waiting menu with the requested id");
                };
                let Menu::Waiting(waiting) = *open else {
                    unreachable!("matched an open waiting menu with the requested id");
                };
                return match extract(waiting) {
                    Ok(extracted) => Some((extracted, TakenSlot::Open(OpenSlot(placed)))),
                    Err(waiting) => {
                        self.mode = Mode::Menu(placed, Box::new(Menu::Waiting(waiting)));
                        None
                    }
                };
            }
            let waiting = self.working.remove(&menu)?;
            match extract(waiting) {
                Ok(extracted) => Some((extracted, TakenSlot::Kept)),
                Err(waiting) => {
                    let replaced = self.working.insert(menu, waiting);
                    assert!(replaced.is_none(), "a menu waits once");
                    None
                }
            }
        }

        pub(super) fn waiting_count(&self) -> usize {
            self.working.len()
                + self.reserved.len()
                + usize::from(matches!(self.open(), Some(Menu::Waiting(_))))
        }

        pub(super) fn reserve_wait(&mut self) -> Result<WaitSlot, WaitFull> {
            if self.waiting_count() >= super::WORKING_MAX {
                return Err(WaitFull);
            }
            let number = self.next_menu();
            let inserted = self.reserved.insert(number);
            assert!(inserted, "a reserved wait menu id is fresh");
            assert!(
                self.waiting_count() <= super::WORKING_MAX,
                "at most {} waiting menus are active at once",
                super::WORKING_MAX
            );
            Ok(WaitSlot(number))
        }

        #[expect(
            clippy::needless_pass_by_value,
            reason = "WaitSlot is an affine proof token consumed once when releasing the wait"
        )]
        pub(super) fn release_wait(&mut self, slot: WaitSlot) {
            let removed = self.reserved.remove(&slot.0);
            assert!(removed, "released wait slot {} was reserved", slot.0);
        }

        #[expect(
            clippy::needless_pass_by_value,
            reason = "WaitSlot is an affine proof token consumed once when tucking the wait"
        )]
        pub(super) fn keep_waiting(&mut self, slot: WaitSlot, waiting: WaitingMenu) {
            assert_eq!(
                waiting.number(),
                slot.0,
                "kept waiting menu {} matches its reserved slot {}",
                waiting.number(),
                slot.0
            );
            let removed = self.reserved.remove(&slot.0);
            assert!(removed, "kept wait slot {} was reserved", slot.0);
            assert!(
                self.open()
                    .is_none_or(|open| open.number() != waiting.number()),
                "a kept waiting menu is not also open"
            );
            let replaced = self.working.insert(waiting.number(), waiting);
            assert!(replaced.is_none(), "a menu waits once");
            assert!(
                self.working.len() <= super::WORKING_MAX,
                "at most {} waiting menus are kept at once",
                super::WORKING_MAX
            );
        }

        pub(super) fn working_values(&self) -> impl Iterator<Item = &WaitingMenu> {
            self.working.values()
        }

        #[cfg(test)]
        pub(super) fn working_is_empty(&self) -> bool {
            self.working.is_empty()
        }

        #[cfg(test)]
        pub(super) fn working_contains(&self, menu: MenuId) -> bool {
            self.working.contains_key(&menu)
        }

        #[cfg(test)]
        pub(super) fn working_len(&self) -> usize {
            self.working.len()
        }

        #[cfg(test)]
        pub(super) fn last_menu(&self) -> Option<MenuId> {
            self.menus
        }
    }
}

use menu_mode::{ActiveFlash, IdleSlot, Mode, ModeStore, NonMenu, OpenSlot, TakenSlot};
pub use menu_mode::{WaitFull, WaitSlot};

enum MakingHere {
    Making(MenuId),
    Unmade(MenuId, Unmade),
}

impl MakingHere {
    fn menu(&self) -> MenuId {
        match self {
            MakingHere::Making(menu) | MakingHere::Unmade(menu, _) => *menu,
        }
    }
}

const HEADER: usize = 2;

const SAID_BY_MENU: &str = "menu: ";

const MAKING_ASKS: &str = "menu: it asks more of you; paste it again";

const OPENING: &str = "opening the worktree";

const OPENING_AGENT: &str = "opening the worktree and starting its agent";

const OPENING_FLOW: &str = "opening the worktree and starting its flow";

const TRAILING: usize = 1;

const TITLE_GAP_MIN: usize = 1;

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum Keys {
    #[default]
    Terminal,
    Sidebar,
    Lent,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum SidebarDisplay {
    Collapsed { area: Rect },
    Expanded { area: Rect, keys: Keys },
}

impl Keys {
    fn held(self) -> bool {
        match self {
            Keys::Sidebar | Keys::Lent => true,
            Keys::Terminal => false,
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Holding {
    Nothing,
    Chord,
    Search,
    Flash,
    Reorder,
    Menu,
    Afloat,
    Press,
}

pub enum Floating<'a> {
    Menu(&'a InteractiveMenu),
    Waiting(&'a WaitingMenu),
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum LeftFloating {
    Stayed,
    Left,
}

impl LeftFloating {
    #[must_use]
    pub fn left(self) -> bool {
        match self {
            LeftFloating::Stayed => false,
            LeftFloating::Left => true,
        }
    }
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
struct Counts {
    projects: usize,
    views: usize,
    waiting: usize,
    new: usize,
    busy: usize,
    shell: usize,
}

#[derive(Debug, PartialEq, Eq)]
pub enum SidebarView {
    Collapsed {
        away: bool,
        tinted: bool,
        tallies: (usize, usize, usize),
        paused: bool,
        title: Option<String>,
    },
    Expanded(Box<ExpandedView>),
}

#[derive(Debug, PartialEq, Eq)]
pub struct ExpandedView {
    framed: bool,
    has_host: bool,
    empty: bool,
    counts: Counts,
    top: usize,
    rows: Vec<(usize, Row)>,
    lit: Option<usize>,
    here: Option<Spot>,
    holding: Holding,
    flash: Option<flash::View>,
    title: Option<String>,
    notes: Vec<Line<'static>>,
}

mod sealed {
    use super::SidebarState;

    pub struct Sidebar {
        state: SidebarState,
    }

    impl Sidebar {
        pub(super) fn from_state(state: SidebarState) -> Self {
            Sidebar { state }
        }

        pub(super) fn state(&self) -> &SidebarState {
            &self.state
        }

        pub(super) fn edit<R>(&mut self, change: impl FnOnce(&mut SidebarState) -> R) -> R {
            let result = change(&mut self.state);
            self.state.relayout();
            self.state.tell();
            result
        }

        pub(super) fn edit_if(&mut self, change: impl FnOnce(&mut SidebarState) -> bool) -> bool {
            let changed = change(&mut self.state);
            if changed {
                self.state.relayout();
                self.state.tell();
            }
            changed
        }

        pub(super) fn edit_without_layout<R>(
            &mut self,
            change: impl FnOnce(&mut SidebarState) -> R,
        ) -> R {
            change(&mut self.state)
        }
    }
}

pub use sealed::Sidebar;

#[derive(PartialEq)]
enum Live {
    Unreached,
    Reached(Lists),
}

impl Live {
    fn lists(&self) -> Option<&Lists> {
        match self {
            Live::Reached(lists) => Some(lists),
            Live::Unreached => None,
        }
    }
}

fn live(host: Option<&Host>, away: bool, shelves: &[Shelf]) -> Live {
    let Some(host) = host.filter(|_| !away) else {
        return Live::Unreached;
    };
    let mut live = Lists::default();
    for (machine, seen) in machines(host, shelves).each() {
        let Ok(seen) = seen else {
            live.unreached(&machine);
            continue;
        };
        let whole = shelves
            .iter()
            .any(|it| it.machine == machine && it.kept().is_some());
        let listed = seen
            .projects
            .iter()
            .map(|known| (known.listed().kept, known.view_ids()));
        live.lists(&machine, listed, whole);
    }
    Live::Reached(live)
}

mod row_list {
    use std::ops::{Deref, Range};

    use super::{ROWS_MAX, Row};

    #[derive(Clone, Debug, Default, PartialEq, Eq)]
    pub(super) struct Rows(Vec<Row>);

    #[derive(Clone, Copy)]
    pub(super) struct PlacedRow<'a> {
        pub(super) index: usize,
        pub(super) at: usize,
        pub(super) row: &'a Row,
        pub(super) start: usize,
        pub(super) first: usize,
        pub(super) end: usize,
    }

    impl PlacedRow<'_> {
        pub(super) fn height(&self) -> usize {
            self.end - self.start
        }
    }

    fn gap(row: &Row, above: Option<&Row>) -> usize {
        match row {
            Row::Machine { .. } => usize::from(above.is_some()),
            Row::Project { under, .. } if under.folded() && above.is_some_and(folded_project) => 0,
            Row::Project { .. } | Row::Making { .. } => 1,
            Row::Worktree { .. }
            | Row::View { .. }
            | Row::Sleeping { .. }
            | Row::NonTerminal { .. } => 0,
        }
    }

    fn folded_project(row: &Row) -> bool {
        matches!(row, Row::Project { under, .. } if under.folded())
    }

    fn height(row: &Row, above: Option<&Row>) -> usize {
        gap(row, above) + row.own()
    }

    impl Rows {
        pub(super) fn from_vec(rows: Vec<Row>) -> Self {
            assert!(
                rows.len() <= ROWS_MAX,
                "sidebar rows stay within their upper bound"
            );
            Rows(rows)
        }

        pub(super) fn retain(&mut self, keep: impl FnMut(&Row) -> bool) {
            self.0.retain(keep);
        }

        pub(super) fn insert(&mut self, index: usize, row: Row) {
            assert!(
                self.0.len() < ROWS_MAX,
                "sidebar rows stay within their upper bound"
            );
            self.0.insert(index, row);
        }

        pub(super) fn placed(&self) -> impl Iterator<Item = PlacedRow<'_>> {
            self.placed_in(None)
        }

        pub(super) fn placed_in<'a>(
            &'a self,
            order: Option<&'a [usize]>,
        ) -> impl Iterator<Item = PlacedRow<'a>> {
            if let Some(order) = order {
                assert_eq!(
                    order.len(),
                    self.0.len(),
                    "reordered rows cover the whole list"
                );
            }
            let count = order.map_or(self.0.len(), <[usize]>::len);
            let mut start = 0;
            let mut above = None;
            (0..count).map(move |index| {
                let at = order.map_or(index, |order| order[index]);
                let row = &self.0[at];
                let row_start = start;
                let first = row_start + gap(row, above);
                let end = first + row.own();
                start = end;
                above = Some(row);
                PlacedRow {
                    index,
                    at,
                    row,
                    start: row_start,
                    first,
                    end,
                }
            })
        }

        pub(super) fn total_lines(&self) -> usize {
            self.total_lines_in(None)
        }

        pub(super) fn total_lines_in(&self, order: Option<&[usize]>) -> usize {
            self.placed_in(order).last().map_or(0, |placed| placed.end)
        }

        fn above(&self, index: usize) -> Option<&Row> {
            index.checked_sub(1).map(|above| &self.0[above])
        }

        #[cfg(test)]
        pub(super) fn gap_at(&self, index: usize) -> usize {
            gap(&self.0[index], self.above(index))
        }

        pub(super) fn gap_below(&self, index: usize, above: Option<usize>) -> usize {
            assert_ne!(above, Some(index), "a row is not above itself");
            gap(&self.0[index], above.map(|above| &self.0[above]))
        }

        pub(super) fn height_at(&self, index: usize) -> usize {
            height(&self.0[index], self.above(index))
        }

        pub(super) fn height_below(&self, index: usize, above: Option<usize>) -> usize {
            self.gap_below(index, above) + self.0[index].own()
        }

        pub(super) fn line_of(&self, index: usize) -> usize {
            self.span_lines(0..index)
        }

        #[cfg(test)]
        pub(super) fn first_line_of(&self, index: usize) -> usize {
            self.line_of(index) + self.gap_at(index)
        }

        pub(super) fn span_lines(&self, span: Range<usize>) -> usize {
            assert!(span.start <= span.end, "row span is ordered");
            assert!(span.end <= self.0.len(), "row span stays within rows");
            span.map(|index| self.height_at(index)).sum()
        }
    }

    impl Deref for Rows {
        type Target = [Row];

        fn deref(&self) -> &[Row] {
            &self.0
        }
    }

    impl<'a> IntoIterator for &'a Rows {
        type Item = &'a Row;
        type IntoIter = std::slice::Iter<'a, Row>;

        fn into_iter(self) -> Self::IntoIter {
            self.0.iter()
        }
    }
}

use row_list::Rows;

pub struct SidebarState {
    host: Option<Host>,
    this: String,
    away: Option<String>,
    seat: Option<Seat>,
    seat_name: Option<String>,
    folds: Folds,
    news: News,
    live_lists: Option<Live>,
    agent: Kept,
    shelves: Vec<Shelf>,
    unheard: Vec<Unheard>,
    tickets: u64,
    here_key: Option<(Machine, Key)>,
    finished: HashMap<(Machine, Key), SystemTime>,
    view_titles: HashMap<Machine, HashMap<WorktreeId, BTreeMap<ViewId, String>>>,
    view_titles_revision: u64,
    rows: Rows,
    counts: Counts,
    keys: Keys,
    here_row: Option<Spot>,
    lit: Option<Lit>,
    modes: ModeStore,
    viewport: Viewport,
    revealed: Option<Spot>,
    notices: Notices,
    told: told::Told<Topic>,
    image_going: Option<Destination>,
    aloud: Option<aloud::Shown>,
    making: BTreeMap<MenuId, ActiveMaking>,
    making_here: Option<MakingHere>,
    filing: BTreeMap<u64, String>,
    due: Option<SystemTime>,
    anomalies: Troubles,
}

#[derive(Debug)]
enum Lit {
    On(Spot),
    AwaitingWorktree {
        spot: Spot,
        on: Machine,
        worktree: WorktreeId,
    },
    Closing {
        spot: Spot,
        ticket: u64,
        landing: Option<Spot>,
    },
}

impl Lit {
    fn spot(&self) -> &Spot {
        match self {
            Lit::On(spot) | Lit::AwaitingWorktree { spot, .. } | Lit::Closing { spot, .. } => spot,
        }
    }
}

struct StopRow(Spot);

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum ChordWait {
    Until(Instant),
    Shown,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Closes {
    View(ViewKey),
    NonTerminal(ViewId),
    Worktree(WorktreeId),
}

#[derive(Clone, Debug, PartialEq, Eq)]
struct Closable {
    spot: Spot,
    closes: Closes,
}

impl Closable {
    fn of(spot: Spot, focus: &Focus) -> Option<Closable> {
        let closes = match focus {
            Focus::View { view, .. } => Closes::View(view.view()),
            Focus::NonTerminal { view, .. } => Closes::NonTerminal(*view),
            Focus::Worktree { worktree, .. } => Closes::Worktree(worktree.place.worktree),
            Focus::Machine | Focus::Project(_) | Focus::Sleeping { .. } => return None,
        };
        Some(Closable { spot, closes })
    }

    fn same(&self, other: &Closable) -> bool {
        self.spot.same(&other.spot) && self.closes == other.closes
    }

    fn action(&self) -> Action {
        let scope = match self.closes {
            Closes::View(view) => Scope::View(view),
            Closes::NonTerminal(view) => Scope::NonTerminal(view),
            Closes::Worktree(worktree) => Scope::Worktree(worktree),
        };
        scope.action()
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
enum Lead {
    Go,
    Fold,
    Close(Closable),
}

impl Lead {
    const fn chord(&self) -> SidebarChord {
        match self {
            Lead::Go => SidebarChord::Go,
            Lead::Fold => SidebarChord::Fold,
            Lead::Close(_) => SidebarChord::Close,
        }
    }

    fn keys(&self) -> (&'static str, &'static [(Label, &'static str)]) {
        match self {
            Lead::Go => (GO, &GO_KEYS),
            Lead::Fold => (FOLD, &FOLD_KEYS),
            Lead::Close(closable) => match closable.closes {
                Closes::View(_) | Closes::NonTerminal(_) => (CLOSE, &CLOSE_VIEW_KEYS),
                Closes::Worktree(_) => (CLOSE, &CLOSE_WORKTREE_KEYS),
            },
        }
    }
}

#[derive(Debug)]
enum Pending {
    Chord(Lead, ChordWait),
    AllKeys(AllKeys),
}

enum SelectedKey {
    Handled(Asked),
    Forward,
}

#[derive(Clone, Copy, Debug)]
enum Came {
    Typed,
    Read,
}

#[derive(Debug)]
enum Pressed {
    Space,
    Row(Spot),
    Movable(Movable),
}

impl Pressed {
    fn spot(&self) -> Option<Spot> {
        match self {
            Pressed::Space => None,
            Pressed::Row(spot) => Some(spot.clone()),
            Pressed::Movable(movable) => Some(movable.spot()),
        }
    }

    fn movable(&self) -> Option<&Movable> {
        match self {
            Pressed::Space | Pressed::Row(_) => None,
            Pressed::Movable(movable) => Some(movable),
        }
    }
}

#[derive(Debug, Default)]
enum Moving {
    #[default]
    Still,
    Down {
        at: Position,
        on: Pressed,
    },
    Lifted(Lift),
    Sweeping(Sweep),
    Swept(Sweep, Layout),
}

static EMPTY_ALOUD_BUTTONS: Spots<aloud::Button> = Spots::empty();

#[derive(Debug)]
enum Viewport {
    Collapsed { area: Rect, top: usize },
    Expanded { laid: Layout, moving: Box<Moving> },
}

impl Viewport {
    fn expanded_area(&self) -> Option<Rect> {
        match self {
            Viewport::Collapsed { .. } => None,
            Viewport::Expanded { laid, .. } => Some(laid.area),
        }
    }

    fn laid(&self) -> Option<&Layout> {
        match self {
            Viewport::Collapsed { .. } => None,
            Viewport::Expanded { laid, .. } => Some(laid),
        }
    }

    fn top(&self) -> usize {
        match self {
            Viewport::Collapsed { top, .. } => *top,
            Viewport::Expanded { laid, .. } => laid.top,
        }
    }

    fn moving(&self) -> Option<&Moving> {
        match self {
            Viewport::Collapsed { .. } => None,
            Viewport::Expanded { moving, .. } => Some(moving),
        }
    }

    fn moving_mut(&mut self) -> Option<&mut Moving> {
        match self {
            Viewport::Collapsed { .. } => None,
            Viewport::Expanded { moving, .. } => Some(moving),
        }
    }
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
struct Layout {
    area: Rect,
    room: usize,
    top: usize,
    rows: Vec<(Spot, usize)>,
    notes_y: u16,
    notes: Vec<String>,
    aloud_buttons: Spots<aloud::Button>,
}

#[derive(Clone, Copy)]
struct NotesGeometry {
    room: usize,
    notes_from: usize,
    notes_y: u16,
}

fn notes_geometry(area: Rect, notes_lines: usize) -> NotesGeometry {
    let height = usize::from(area.height);
    let room = height.saturating_sub(HEADER + notes_lines);
    let notes_from = height.saturating_sub(notes_lines);
    let notes_line = u16::try_from(notes_from).expect("the notes start inside the area");
    let notes_y = area
        .y
        .checked_add(notes_line)
        .expect("an area ends inside the screen");
    NotesGeometry {
        room,
        notes_from,
        notes_y,
    }
}

struct NotesAt {
    notes: Notes,
    bottom: SidebarBottom,
    buttons: Spots<aloud::Button>,
}

struct Rendered {
    lines: Vec<Line<'static>>,
    joins: BTreeMap<usize, Continuation>,
    cuts: Spots<String>,
    drawn: Drawn,
    cadence: Cadence,
}

impl Rendered {
    fn page(self, area: Rect) -> Option<Page> {
        let within = NonEmptyRect::of(inside(area))?;
        Some(Page::new(within, self.lines, self.joins, self.cuts))
    }
}

impl Layout {
    fn keeps(&self, sweep: Sweep, laid: &Layout) -> bool {
        let rows_stay = self.area == laid.area && self.top == laid.top && self.rows == laid.rows;
        let notes_stay = self.notes_y == laid.notes_y && self.notes == laid.notes;
        match (rows_stay, notes_stay) {
            (true, true) => true,
            (true, false) => sweep.last_y() < self.notes_y.min(laid.notes_y),
            (false, _) => false,
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
enum Movable {
    Project(Machine, ProjectRow),
    Worktree(Machine, WorktreePlace),
    View(Machine, MovableView),
}

#[derive(Clone, Debug, PartialEq, Eq)]
enum MovableView {
    Live(ViewPlace),
    Asleep(SleepingPlace),
    NonTerminal(NonTerminalPlace),
}

impl MovableView {
    fn worktree(&self) -> &WorktreePlace {
        match self {
            MovableView::Live(place) => &place.worktree,
            MovableView::Asleep(place) => &place.worktree,
            MovableView::NonTerminal(place) => &place.worktree,
        }
    }

    fn place(&self) -> Place {
        match self {
            MovableView::Live(place) => Place::View(place.clone()),
            MovableView::Asleep(place) => Place::Sleeping(place.clone()),
            MovableView::NonTerminal(place) => Place::NonTerminal(place.clone()),
        }
    }
}

impl Movable {
    fn of(spot: Spot) -> Option<Movable> {
        let machine = spot.machine();
        match spot {
            Spot::Machine(_) | Spot::Making(..) => None,
            Spot::Local(place) | Spot::Remote(_, place) => match place {
                Place::Session(session) => Some(Movable::Project(machine, ProjectRow::of(session))),
                Place::Worktree(place) => Some(Movable::Worktree(machine, place)),
                Place::View(place) => Some(Movable::View(machine, MovableView::Live(place))),
                Place::Sleeping(place) => Some(Movable::View(machine, MovableView::Asleep(place))),
                Place::NonTerminal(place) => {
                    Some(Movable::View(machine, MovableView::NonTerminal(place)))
                }
            },
        }
    }

    fn wider(&self) -> Option<Movable> {
        match self {
            Movable::Project(..) => None,
            Movable::Worktree(machine, place) => {
                Some(Movable::Project(machine.clone(), place.project.clone()))
            }
            Movable::View(machine, row) => {
                Some(Movable::Worktree(machine.clone(), row.worktree().clone()))
            }
        }
    }

    fn spot(&self) -> Spot {
        match self {
            Movable::Project(machine, project) => {
                Spot::on(machine, Place::Session(project.listed().clone()))
            }
            Movable::Worktree(machine, place) => Spot::on(machine, Place::Worktree(place.clone())),
            Movable::View(machine, row) => Spot::on(machine, row.place()),
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
enum Spans {
    Projects(Machine, Vec<(ProjectId, Range<usize>)>),
    Worktrees(Machine, ProjectRow, Vec<(WorktreeId, Range<usize>)>),
    Views(Machine, WorktreePlace, Vec<(ViewId, Range<usize>)>),
}

impl Spans {
    fn len(&self) -> usize {
        match self {
            Spans::Projects(_, projects) => projects.len(),
            Spans::Worktrees(_, _, worktrees) => worktrees.len(),
            Spans::Views(_, _, views) => views.len(),
        }
    }

    fn rows(&self) -> Vec<Range<usize>> {
        match self {
            Spans::Projects(_, projects) => spanned_rows(projects),
            Spans::Worktrees(_, _, worktrees) => spanned_rows(worktrees),
            Spans::Views(_, _, views) => spanned_rows(views),
        }
    }

    fn moved(&self, taken: Range<usize>, to: usize) -> Spans {
        match self {
            Spans::Projects(machine, projects) => {
                Spans::Projects(machine.clone(), moved(projects, taken, to))
            }
            Spans::Worktrees(machine, project, worktrees) => Spans::Worktrees(
                machine.clone(),
                project.clone(),
                moved(worktrees, taken, to),
            ),
            Spans::Views(machine, worktree, views) => {
                Spans::Views(machine.clone(), worktree.clone(), moved(views, taken, to))
            }
        }
    }
}

fn spanned_rows<T>(spans: &[(T, Range<usize>)]) -> Vec<Range<usize>> {
    spans.iter().map(|(_, rows)| rows.clone()).collect()
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Folding {
    Machine,
    Project(ProjectId),
    Worktree(WorktreeId),
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Reorder {
    Projects {
        seen: Vec<ProjectId>,
        wanted: Vec<ProjectId>,
    },
    Worktrees {
        project: ProjectId,
        seen: Vec<WorktreeId>,
        wanted: Vec<WorktreeId>,
    },
    Views {
        worktree: WorktreeId,
        seen: Vec<ViewId>,
        wanted: Vec<ViewId>,
    },
}

impl Reorder {
    fn seen(&self) -> Order {
        match self {
            Reorder::Projects { seen, .. } => Order::Projects(seen.clone()),
            Reorder::Worktrees { project, seen, .. } => Order::Worktrees {
                project: *project,
                worktrees: seen.clone(),
            },
            Reorder::Views { worktree, seen, .. } => Order::Views {
                worktree: *worktree,
                views: seen.clone(),
            },
        }
    }

    fn wanted(&self) -> Order {
        match self {
            Reorder::Projects { wanted, .. } => Order::Projects(wanted.clone()),
            Reorder::Worktrees {
                project, wanted, ..
            } => Order::Worktrees {
                project: *project,
                worktrees: wanted.clone(),
            },
            Reorder::Views {
                worktree, wanted, ..
            } => Order::Views {
                worktree: *worktree,
                views: wanted.clone(),
            },
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
enum Order {
    Projects(Vec<ProjectId>),
    Worktrees {
        project: ProjectId,
        worktrees: Vec<WorktreeId>,
    },
    Views {
        worktree: WorktreeId,
        views: Vec<ViewId>,
    },
}

impl Order {
    fn of(&self) -> Ordered {
        match self {
            Order::Projects(_) => Ordered::Projects,
            Order::Worktrees { project, .. } => Ordered::Worktrees(*project),
            Order::Views { worktree, .. } => Ordered::Views(*worktree),
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Ordered {
    Projects,
    Worktrees(ProjectId),
    Views(WorktreeId),
}

pub const MOVES_MAX: usize = 64;

#[derive(Debug)]
struct Unheard {
    ticket: u64,
    on: Machine,
    shown: Order,
    wait: Wait,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Wait {
    Answers {
        asked: NonZeroUsize,
        landed: Option<api::Version>,
    },
    Watch(api::Version),
}

impl Wait {
    fn asked(self) -> usize {
        match self {
            Wait::Answers { asked, .. } => asked.get(),
            Wait::Watch(_) => 0,
        }
    }

    fn again(self) -> Wait {
        match self {
            Wait::Answers { asked, landed } => {
                let asked = asked
                    .checked_add(1)
                    .expect("fewer than 2^64 moves are asked");
                Wait::Answers { asked, landed }
            }
            Wait::Watch(landed) => Wait::Answers {
                asked: NonZeroUsize::MIN,
                landed: Some(landed),
            },
        }
    }

    fn answered(self, kept: Option<api::Version>) -> Option<Wait> {
        let Wait::Answers { asked, .. } = self else {
            unreachable!("luned answers each move asked once");
        };
        Wait::left(asked, kept)
    }

    fn unasked(self) -> Option<Wait> {
        let Wait::Answers { asked, landed } = self else {
            unreachable!("a move goes unsent right as it is asked");
        };
        Wait::left(asked, landed)
    }

    fn left(asked: NonZeroUsize, landed: Option<api::Version>) -> Option<Wait> {
        match NonZeroUsize::new(asked.get() - 1) {
            Some(asked) => Some(Wait::Answers { asked, landed }),
            None => landed.map(Wait::Watch),
        }
    }

    fn holds(self, heard: Option<&api::Version>) -> bool {
        match self {
            Wait::Answers { .. } => true,
            Wait::Watch(landed) => {
                heard.is_some_and(|heard| heard.pid == landed.pid && heard.seq < landed.seq)
            }
        }
    }
}

#[derive(Debug)]
struct Lift {
    lifted: Movable,
    line: u16,
    over: bool,
    scrolled: Option<Instant>,
}

mod search {
    pub(super) struct SearchTerm(String);

    impl SearchTerm {
        pub(super) fn from_char(c: char) -> Self {
            SearchTerm(String::from(c))
        }

        pub(super) fn as_str(&self) -> &str {
            &self.0
        }

        pub(super) fn push(&mut self, c: char) {
            self.0.push(c);
        }

        pub(super) fn pop(&mut self) -> bool {
            let _ = self.0.pop();
            !self.0.is_empty()
        }
    }

    pub(super) enum SearchPop {
        Updated,
        WasEmpty,
    }

    pub(super) enum Search {
        Empty,
        Typed { term: SearchTerm, seek: bool },
    }

    impl Search {
        pub(super) fn term(&self) -> Option<&SearchTerm> {
            match self {
                Search::Empty => None,
                Search::Typed { term, .. } => Some(term),
            }
        }

        pub(super) fn take_seek(&mut self) -> bool {
            match self {
                Search::Empty => false,
                Search::Typed { seek, .. } => std::mem::take(seek),
            }
        }

        pub(super) fn push(&mut self, c: char) {
            match self {
                Search::Empty => {
                    *self = Search::Typed {
                        term: SearchTerm::from_char(c),
                        seek: true,
                    };
                }
                Search::Typed { term, seek } => {
                    term.push(c);
                    *seek = true;
                }
            }
        }

        pub(super) fn pop(&mut self) -> SearchPop {
            match self {
                Search::Empty => SearchPop::WasEmpty,
                Search::Typed { term, seek } => {
                    if term.pop() {
                        *seek = true;
                    } else {
                        *self = Search::Empty;
                    }
                    SearchPop::Updated
                }
            }
        }
    }
}

use search::{Search, SearchPop, SearchTerm};

#[derive(Debug, PartialEq, Eq)]
enum Rebuilt {
    Done,
    Unfound,
}

#[derive(Clone, Copy)]
enum Highlight {
    Lit(Option<usize>),
    Resting(usize),
    Off,
}

impl Sidebar {
    pub fn kept_harness(&self) -> agents::Harness {
        self.state().agent.harness()
    }

    pub fn new(
        folds: Folds,
        news: News,
        agent: Kept,
        this: String,
        framed: Rect,
        now: Moment,
    ) -> Self {
        Sidebar::from_state(SidebarState::new(folds, news, agent, this, framed, now))
    }

    pub fn place(&mut self, framed: Rect) {
        self.edit_without_layout(|state| state.place_rows(framed_rows(framed)));
    }

    pub fn collapse(&mut self, framed: Rect) {
        self.edit_without_layout(|state| state.collapse_rows(framed_rows(framed)));
    }

    #[must_use]
    pub fn reagent(&mut self) -> bool {
        self.edit_if(SidebarState::reagent)
    }

    #[must_use]
    pub fn refold(&mut self, wall: SystemTime) -> bool {
        self.edit_if(|state| state.refold(wall))
    }

    #[must_use]
    pub fn reread(&mut self, wall: SystemTime) -> bool {
        self.edit_if(|state| state.reread(wall))
    }

    pub fn heard(&mut self, host: Host, wall: SystemTime) {
        self.edit(|state| state.heard(host, wall));
    }

    pub fn moved(&mut self, ticket: u64, kept: Option<api::Version>, wall: SystemTime) {
        self.edit(|state| state.moved(ticket, kept, wall));
    }

    pub fn unsent(&mut self, ticket: u64, order: &Reorder, why: &str, wall: SystemTime) {
        self.edit(|state| state.unsent(ticket, order, why, wall));
    }

    pub fn unmoved(
        &mut self,
        on: &Machine,
        ticket: u64,
        order: &Reorder,
        note: String,
        wall: SystemTime,
    ) {
        self.edit(|state| state.unmoved(on, ticket, order, note, wall));
    }

    #[must_use]
    pub fn ticked(&mut self, now: Moment, watched: bool) -> bool {
        self.edit_if(|state| state.ticked(now, watched))
    }

    #[must_use]
    pub fn lost(&mut self, why: String) -> bool {
        self.edit_if(|state| state.lost(why))
    }

    pub fn focus(&mut self, keys: Keys, wall: SystemTime) {
        self.edit(|state| state.focus(keys, wall));
    }

    pub fn sync_display(&mut self, display: SidebarDisplay, wall: SystemTime) {
        self.edit_without_layout(|state| match display {
            SidebarDisplay::Collapsed { area } => {
                state.collapse_rows(framed_rows(area));
                state.focus(Keys::Terminal, wall);
            }
            SidebarDisplay::Expanded { area, keys } => {
                state.focus(keys, wall);
                state.relayout_at(framed_rows(area));
            }
        });
    }

    pub fn light_place(&mut self, on: &Machine, place: &Place, wall: SystemTime) {
        self.edit(|state| state.light_place(on, place, wall));
    }

    pub fn light_making(&mut self, menu: MenuId) {
        self.edit(|state| state.light_making(menu));
    }

    pub fn holding(&self) -> Holding {
        self.state().holding()
    }

    pub fn floating(&self) -> Option<Floating<'_>> {
        self.state().floating()
    }

    #[must_use]
    pub fn floating_waits(&self) -> bool {
        self.state().floating_waits()
    }

    #[must_use]
    pub fn leave_floating_waiting(&mut self) -> LeftFloating {
        self.edit(SidebarState::leave_floating_waiting)
    }

    pub fn close_menu(&mut self) {
        let _ = self.edit_if(SidebarState::close_menu);
    }

    pub fn sit(&mut self, seat: Seat, now: SystemTime) {
        let _ = self.edit_if(|state| state.sit(seat, now));
    }

    pub fn unseat(&mut self, now: SystemTime) {
        let _ = self.edit_if(|state| state.unseat(now));
    }

    pub fn own_title(&self) -> Option<&str> {
        self.state().own_title()
    }

    #[must_use]
    pub fn view_titles(
        &self,
        on: &Machine,
        worktree: WorktreeId,
    ) -> Option<&BTreeMap<ViewId, String>> {
        self.state().view_titles(on, worktree)
    }

    #[must_use]
    pub fn view_titles_revision(&self) -> u64 {
        self.state().view_titles_revision()
    }

    pub fn on(&self) -> &Machine {
        self.state().on()
    }

    pub fn here_agent(&self) -> Option<HereAgent> {
        self.state().here_agent()
    }

    #[must_use]
    pub fn status_bar(
        &self,
        target: &RightTarget,
        last_usage: Option<&(agents::Harness, AgentUsage)>,
        hardware: Option<Use>,
        focus: statusbar::BarFocus,
        wall: SystemTime,
    ) -> statusbar::Snapshot {
        self.state()
            .status_bar(target, last_usage, hardware, focus, wall)
    }

    #[must_use]
    pub fn focused_subscription_usage(
        &self,
        target: &RightTarget,
        wall: SystemTime,
    ) -> Option<(agents::Harness, AgentUsage)> {
        self.state().focused_subscription_usage(target, wall)
    }

    pub fn on_header(&self) -> Option<Machine> {
        self.state().on_header()
    }

    pub fn lit_machine(&self) -> Option<Machine> {
        self.state().lit_machine()
    }

    pub fn listing(&self) -> Listing {
        self.state().listing()
    }

    #[must_use]
    pub fn tray(&self, wall: SystemTime) -> Vec<tray::Worktree> {
        self.state().tray(wall)
    }

    #[must_use]
    pub fn watched_reviews_ready(&self) -> Vec<(Machine, Option<WorktreeId>, WatchedReviewRow)> {
        self.state().watched_reviews_ready()
    }

    #[must_use]
    pub fn hears_luned(&self) -> bool {
        self.state().host.is_some()
    }

    #[must_use]
    pub fn place_of(&self, going: &Goes) -> Option<Place> {
        self.state().place_of(going)
    }

    pub fn reaches(&self) -> Option<Vec<(Machine, Reach)>> {
        self.state().reaches()
    }

    pub fn whereabouts(&self) -> Option<Here> {
        self.state().whereabouts()
    }

    pub fn far_agent(&self) -> Option<&Destination> {
        self.state().far_agent()
    }

    pub fn sayings(&self) -> Option<Vec<(Machine, Option<Vec<Saying>>)>> {
        self.state().sayings()
    }

    #[must_use]
    pub fn aloud(&mut self, shown: Option<aloud::Shown>) -> bool {
        self.edit_if(|state| state.aloud(shown))
    }

    pub fn aloud_buttons(&self) -> &Spots<aloud::Button> {
        self.state().aloud_buttons()
    }

    pub fn notify(&mut self, level: Level, notice: String) {
        if let Some(notice) = Said::new(notice) {
            self.notify_said(level, notice);
        }
    }

    pub fn notify_said(&mut self, level: Level, notice: Said) {
        self.edit_without_layout(|state| state.notify_said(level, notice));
    }

    pub fn say(&mut self, standing: Standing) {
        self.edit_without_layout(|state| state.say(standing));
    }

    #[must_use]
    pub fn unsay(&mut self, standing: Standing) -> bool {
        self.edit_without_layout(|state| state.unsay(standing))
    }

    pub fn clock(&mut self, now: Moment) {
        self.edit_without_layout(|state| state.notices.clock(now));
    }

    pub fn dismiss_notice(&mut self) {
        self.edit_without_layout(SidebarState::dismiss_notice);
    }

    #[must_use]
    pub fn notices(&self) -> &Notices {
        &self.state().notices
    }

    pub fn filing(&mut self, number: u64, repository: &str) {
        self.edit(|state| state.filing(number, repository));
    }

    pub fn filed(&mut self, number: u64, repository: &str, filed: &Result<Filed, Unfiled>) {
        self.edit(|state| state.filed(number, repository, None, filed));
    }

    pub fn filed_followup(
        &mut self,
        number: u64,
        repository: &str,
        finding_id: &lune_domain::reviews::FindingId,
        filed: &Result<Filed, Unfiled>,
    ) {
        self.edit(|state| state.filed(number, repository, Some(finding_id), filed));
    }

    #[must_use]
    pub fn image_going(&mut self, to: Option<Destination>) -> bool {
        self.edit_if(|state| state.image_going(to))
    }

    #[cfg(test)]
    pub fn turning(&self) -> bool {
        self.state().turning()
    }

    #[cfg(test)]
    pub fn lit_place(&self) -> Option<&Place> {
        self.state().lit_spot().and_then(Spot::place)
    }

    #[cfg(test)]
    pub fn dismiss_every_notice(&mut self) {
        self.edit_without_layout(|state| {
            while state.notices.dismiss() {}
            assert!(
                state.notices.newest().is_none(),
                "every notice is dismissed"
            );
        });
    }

    #[must_use]
    pub fn view(&self) -> SidebarView {
        self.state().view()
    }

    pub fn key(&mut self, key: &KeyEvent, now: Moment) -> Asked {
        self.edit(|state| state.key_from(key, now, Came::Typed))
    }

    #[must_use]
    pub fn due(&self, now: Moment) -> Option<Instant> {
        self.state().due(now)
    }

    pub fn number_clicked(&mut self, link: PageLink) -> Asked {
        self.edit(|state| state.number_clicked(link))
    }

    pub fn copied(&mut self, copied: &Copied) {
        self.edit_without_layout(|state| state.copied(copied));
    }

    pub fn float_menu(&mut self, context: Context) {
        self.edit(|state| state.float_menu(context));
    }

    pub fn open_flash(&mut self, tiles: &flash::RightTiles) -> bool {
        self.edit(|state| state.open_flash(tiles))
    }

    pub fn sync_flash(&mut self, tiles: &flash::RightTiles) {
        self.edit_without_layout(|state| state.sync_flash(tiles));
    }

    #[must_use]
    pub fn flash(&self) -> Option<&flash::Session> {
        self.state().flash()
    }

    #[must_use]
    pub fn row_context(&self) -> Context {
        self.state().row_context()
    }

    #[must_use]
    pub fn view_context(&self) -> Context {
        self.state().view_context()
    }

    #[must_use]
    pub fn sleeping_context(&self, view: ViewId) -> Context {
        self.state().sleeping_context(view)
    }

    #[must_use]
    pub fn worktree_context(&self) -> Context {
        self.state().worktree_context()
    }

    #[must_use]
    pub fn pull_request_for(
        &self,
        machine: &Machine,
        dir: &Dir,
    ) -> Option<lune_protocol::github::PullPage> {
        self.state().pull_request_for(machine, dir)
    }

    #[must_use]
    pub fn home_context(&self, on: &Machine, project: ProjectId) -> Context {
        self.state().home_context(on, project)
    }

    #[must_use]
    pub fn agent_for(&self, context: &Context) -> agents::Picked {
        self.state().agent_for(context)
    }

    pub fn keep_agent(&mut self, harness: agents::Harness) {
        self.edit(|state| state.keep_agent(harness));
    }

    pub fn act_in_menu(
        &mut self,
        context: &Context,
        action: Action,
        agent: agents::Picked,
        wall: SystemTime,
    ) -> Asked {
        self.edit(|state| state.act_in_menu(context, action, agent, Begun::Menu, wall))
    }

    pub fn chained(&mut self, done: Done, origin: Origin) -> Asked {
        self.edit(|state| state.chained(done, origin))
    }

    pub fn reserve_wait(&mut self) -> Result<WaitSlot, WaitFull> {
        self.edit_without_layout(|state| state.modes.reserve_wait())
    }

    pub fn release_wait(&mut self, slot: WaitSlot) {
        self.edit_without_layout(|state| state.modes.release_wait(slot));
    }

    pub fn keep_waiting(&mut self, slot: WaitSlot, waiting: WaitingMenu) {
        self.edit(|state| state.modes.keep_waiting(slot, waiting));
    }

    #[must_use]
    pub fn waiting_wants(number: MenuId, on: Machine, wants: WaitingWants) -> Asked {
        SidebarState::waiting_wants(number, on, wants)
    }

    #[must_use]
    pub fn ran_in(&self, machine: &Machine, session: &Listed, key: TerminalKey) -> Ran {
        self.state().ran_in(machine, session, key)
    }

    #[must_use]
    pub fn paste(&mut self, text: &str, wall: SystemTime) -> Asked {
        self.edit(|state| state.paste(text, wall))
    }

    pub fn pull_in_menu(&mut self, context: Context, work: Work, pulls: Pulls) -> Asked {
        self.edit(|state| state.pull_in_menu(context, work, pulls))
    }

    pub fn chose(&mut self, menu: MenuId, choice: Choice, now: Moment) -> Asked {
        self.edit(|state| state.chose(menu, choice, now))
    }

    pub fn keys_clicked(&mut self, keyed: Keyed, key: &KeyEvent, now: Moment) -> Asked {
        self.edit(|state| state.keys_clicked(keyed, key, now))
    }

    pub fn scroll_menu(&mut self, menu: MenuId, by: isize) {
        let _ = self.edit_if(|state| state.scroll_menu(menu, by));
    }

    pub fn prunes(&mut self, menu: MenuId, plan: Result<prunes::Plan, String>) -> Asked {
        self.edit(|state| state.prunes(menu, plan))
    }

    pub fn pruned(
        &mut self,
        menu: MenuId,
        pruned: Result<prunes::Pruned, prunes::Unpruned>,
    ) -> Asked {
        self.edit(|state| state.pruned(menu, pruned))
    }

    pub fn pulled(&mut self, menu: MenuId, found: Result<Found, String>, room: Room) -> Asked {
        self.edit(|state| state.pulled(menu, found, room))
    }

    pub fn issue_resolved(&mut self, menu: MenuId, resolved: Result<Link, String>) -> Asked {
        self.edit(|state| state.issue_resolved(menu, resolved))
    }

    pub fn printed(&mut self, menu: MenuId, printed: Result<Printed, String>) -> Asked {
        self.edit(|state| state.printed(menu, printed))
    }

    pub fn checks(&mut self, menu: MenuId, checks: Result<checks::Failing, String>) -> Asked {
        self.edit(|state| state.checks(menu, checks))
    }

    pub fn rebased(&mut self, menu: MenuId, rebased: Result<Rebased, Unrebased>) -> Asked {
        self.edit(|state| state.rebased(menu, rebased))
    }

    pub fn plan(&self, on: &Machine, listed: &Listed, scope: Scope) -> Result<Plan, String> {
        self.state().plan(on, listed, scope)
    }

    pub fn unclosed(&mut self, on: &Machine, act: &Act, ticket: u64, unchanged: Unchanged) {
        self.edit(|state| state.unclosed(on, act, ticket, unchanged));
    }

    pub fn ticket(&mut self) -> u64 {
        self.edit_without_layout(SidebarState::ticket)
    }

    pub fn finish_making(&mut self, menu: MenuId) -> Option<String> {
        self.edit(|state| state.finish_making(menu))
    }

    #[must_use]
    pub fn making(&self, menu: MenuId) -> Option<Shown<'_>> {
        let state = self.state();
        match &state.making_here {
            Some(MakingHere::Unmade(at, unmade)) if *at == menu => Some(Shown::Unmade(unmade)),
            Some(MakingHere::Unmade(..) | MakingHere::Making(_)) | None => state
                .making
                .get(&menu)
                .map(|active| Shown::Going(&active.making)),
        }
    }

    pub fn unmade(&mut self, menu: MenuId, why: String) {
        self.edit(|state| state.unmade(menu, why));
    }

    #[must_use]
    pub fn shown_making(&mut self, shown: Option<MenuId>) -> bool {
        self.edit_if(|state| state.shown_making(shown))
    }

    #[must_use]
    pub fn told_doing(&mut self, menu: MenuId, told: Progress) -> bool {
        self.edit_without_layout(|state| state.told_doing(menu, told))
    }

    #[must_use]
    pub fn making_here(&self) -> Option<MenuId> {
        self.state().making_here.as_ref().map(MakingHere::menu)
    }

    #[must_use]
    pub fn found(
        &mut self,
        menu: MenuId,
        agent: agents::Harness,
        ask: crate::skills::AskId,
        skills: Result<Vec<Skill>, String>,
    ) -> bool {
        self.edit_if(|state| state.found(menu, agent, ask, skills))
    }

    pub fn mouse(&mut self, mouse: MouseEvent, wall: SystemTime) -> Asked {
        self.edit(|state| state.mouse(mouse, wall))
    }

    pub fn pressed(&self) -> bool {
        self.state().pressed()
    }

    pub fn unsweep(&mut self) {
        self.edit_without_layout(SidebarState::unsweep);
    }

    pub fn let_go(&mut self) {
        let _ = self.edit_if(SidebarState::let_go);
    }

    #[cfg(test)]
    pub fn scrolling(&self) -> bool {
        self.state().scrolling()
    }

    #[must_use]
    pub fn scroll_due(&self, steady: Instant) -> Option<Instant> {
        self.state().scroll_due(steady)
    }

    pub fn draw(&self, buffer: &mut Buffer, framed: Rect, wall: SystemTime) -> (Drawn, Cadence) {
        self.state().draw(buffer, framed, wall)
    }
}

impl SidebarState {
    fn new(folds: Folds, news: News, agent: Kept, this: String, framed: Rect, now: Moment) -> Self {
        let mut state = SidebarState {
            host: None,
            this,
            away: None,
            seat: None,
            seat_name: None,
            folds,
            news,
            live_lists: None,
            agent,
            shelves: Vec::new(),
            unheard: Vec::new(),
            tickets: 0,
            here_key: None,
            finished: HashMap::new(),
            view_titles: HashMap::new(),
            view_titles_revision: 0,
            rows: Rows::default(),
            counts: Counts::default(),
            keys: Keys::default(),
            here_row: None,
            lit: None,
            modes: ModeStore::new(),
            viewport: Viewport::Collapsed {
                area: Rect::default(),
                top: 0,
            },
            revealed: None,
            notices: Notices::new(now),
            told: told::Told::default(),
            image_going: None,
            aloud: None,
            making: BTreeMap::new(),
            making_here: None,
            filing: BTreeMap::new(),
            due: None,
            anomalies: Troubles::default(),
        };
        state.place_rows(framed_rows(framed));
        state
    }

    fn place_rows(&mut self, area: Rect) {
        if matches!(&self.viewport, Viewport::Expanded { laid, .. } if laid.area == area) {
            return;
        }
        self.relayout_at(area);
    }

    fn collapse_rows(&mut self, area: Rect) {
        self.clear_pending_worktree_focus();
        let top = self.viewport.top();
        self.viewport = Viewport::Collapsed { area, top };
    }

    #[cfg(test)]
    fn set_top(&mut self, top: usize) {
        match &mut self.viewport {
            Viewport::Collapsed { top: saved, .. } => *saved = top,
            Viewport::Expanded { laid, .. } => laid.top = top,
        }
    }

    fn reagent(&mut self) -> bool {
        if let Err(why) = self.agent.reload() {
            self.notify(Level::Warn, format!("agent: {why}"));
            return true;
        }
        false
    }

    fn refold(&mut self, wall: SystemTime) -> bool {
        if self.folds.reload() {
            self.rebuild(wall);
            return true;
        }
        false
    }

    fn reread(&mut self, wall: SystemTime) -> bool {
        if self.news.reload() {
            self.rebuild(wall);
            return true;
        }
        false
    }

    fn heard(&mut self, host: Host, wall: SystemTime) {
        self.shelve(&host);
        for shelf in &self.shelves {
            let Some(projects) = shelf.kept() else {
                continue;
            };
            let machine = &shelf.machine;
            if projects.is_empty() && self.folds.contains(Fold::Machine(machine)) {
                let _ = self.folds.set(Fold::Machine(machine), false);
            }
            let mut live = Vec::new();
            for known in projects {
                live.push(Fold::Project(machine, known.project.id()));
                let worktrees = known.worktrees().iter();
                live.extend(worktrees.map(|it| Fold::Worktree(machine, it.place.worktree)));
            }
            self.folds.listed(machine, &live);
        }
        self.host = Some(host);
        self.away = None;
        self.reran();
        self.rebuild(wall);
    }

    fn shelve(&mut self, host: &Host) {
        self.live_lists = None;
        self.shelves = shelves(host, &self.shelves);
        let shelves = &mut self.shelves;
        self.unheard.retain(|unheard| {
            let on = shelves.iter().find(|shelf| shelf.machine == unheard.on);
            on.is_some_and(|shelf| {
                shelf.orders(&unheard.shown) && unheard.wait.holds(shelf.version.as_ref())
            })
        });
        for unheard in &self.unheard {
            let on = shelves.iter_mut().find(|shelf| shelf.machine == unheard.on);
            on.expect("an unheard order's machine is shelved")
                .reorder(&unheard.shown);
        }
    }

    fn reshelve(&mut self, wall: SystemTime) {
        if let Some(host) = self.host.take() {
            self.shelve(&host);
            self.host = Some(host);
            self.rebuild(wall);
        }
    }

    fn moved(&mut self, ticket: u64, kept: Option<api::Version>, wall: SystemTime) {
        let Some(at) = self
            .unheard
            .iter()
            .position(|unheard| unheard.ticket == ticket)
        else {
            return;
        };
        match self.unheard[at].wait.answered(kept) {
            Some(wait @ Wait::Answers { .. }) => self.unheard[at].wait = wait,
            Some(wait @ Wait::Watch(_)) => {
                self.unheard[at].wait = wait;
                self.reshelve(wall);
            }
            None => {
                self.unheard.remove(at);
                self.reshelve(wall);
            }
        }
    }

    fn unsent(&mut self, ticket: u64, order: &Reorder, why: &str, wall: SystemTime) {
        self.notify(Level::Error, format!("not moved: {why}"));
        let Some(at) = self
            .unheard
            .iter()
            .position(|unheard| unheard.ticket == ticket)
        else {
            return;
        };
        let unheard = &mut self.unheard[at];
        assert_eq!(
            unheard.shown,
            order.wanted(),
            "only the move asked last goes unsent"
        );
        unheard.shown = order.seen();
        match unheard.wait.unasked() {
            Some(wait) => unheard.wait = wait,
            None => {
                self.unheard.remove(at);
            }
        }
        self.reshelve(wall);
    }

    fn unmoved(
        &mut self,
        on: &Machine,
        ticket: u64,
        order: &Reorder,
        note: String,
        wall: SystemTime,
    ) {
        let of = order.wanted().of();
        let mut newer = self
            .unheard
            .iter()
            .filter(|it| it.on == *on && it.shown.of() == of);
        if !newer.any(|it| it.ticket > ticket) {
            self.notify(Level::Error, note);
        }
        let before = self.unheard.len();
        self.unheard.retain(|unheard| unheard.ticket != ticket);
        assert!(
            self.unheard.len() + 1 >= before,
            "no two unheard orders share a ticket"
        );
        if self.unheard.len() < before {
            self.reshelve(wall);
        }
    }

    fn ticked(&mut self, now: Moment, watched: bool) -> bool {
        self.notices.clock(now);
        let mut changed = self.hold(now.steady);
        changed |= self.advance_timers(now.steady);
        changed |= self.notices.fade();
        if self.due.is_some_and(|due| due <= now.system) {
            self.rebuild(now.system);
            changed = true;
        }
        let here = self
            .here_key
            .as_ref()
            .filter(|_| watched)
            .map(|(machine, key)| (machine, *key));
        let finished = &self.finished;
        let Dwell { rows, lost } = self.news.dwell(
            here,
            |machine, key| finished.get(&(machine.clone(), key)).copied(),
            now.system,
            now.steady,
        );
        if rows {
            self.rebuild(now.system);
            changed = true;
        }
        changed |= lost;
        let unlisted = self.live_lists.is_none();
        let listed = self
            .live_lists
            .get_or_insert_with(|| live(self.host.as_ref(), self.away.is_some(), &self.shelves));
        debug_assert!(
            *listed == live(self.host.as_ref(), self.away.is_some(), &self.shelves),
            "the live lists are listed again whenever the host, its shelves or luned's reach change"
        );
        let Forgot { rows, lost } = self.news.list(unlisted, listed.lists(), now.steady);
        if rows {
            self.rebuild(now.system);
            changed = true;
        }
        changed |= lost;
        changed
    }

    fn advance_timers(&mut self, steady: Instant) -> bool {
        let has_keys = self.has_keys();
        self.modes.advance_chord_timer(steady, has_keys)
    }

    fn lost(&mut self, why: String) -> bool {
        if self.away.as_ref() == Some(&why) {
            return false;
        }
        self.away = Some(why);
        self.live_lists = None;
        true
    }

    fn focus(&mut self, keys: Keys, wall: SystemTime) {
        self.clear_pending_worktree_focus();
        if self.modes.is_afloat() {
            self.end_mode();
        }
        let (had, holds) = (self.keys.held(), keys.held());
        self.keys = keys;
        if had == holds {
            return;
        }
        self.unpend();
        if holds {
            if let Some(here) = self.here_row.clone() {
                self.light(here);
            }
        } else {
            self.end_mode();
            if let Some(moving) = self.viewport.moving_mut() {
                *moving = Moving::Still;
            }
        }
        self.rebuild(wall);
    }

    fn holding(&self) -> Holding {
        match (self.modes.mode(), self.pressed()) {
            (Mode::Menu(Placed::Afloat, _), _) => Holding::Afloat,
            (_, true) => Holding::Press,
            (Mode::Idle | Mode::Pending(Pending::AllKeys(_)), false) => Holding::Nothing,
            (Mode::Pending(Pending::Chord(..)), false) => Holding::Chord,
            (Mode::Search(_), false) => Holding::Search,
            (Mode::Flash(_), false) => Holding::Flash,
            (Mode::Reorder(_), false) => Holding::Reorder,
            (Mode::Menu(Placed::Sidebar, _), false) => Holding::Menu,
        }
    }

    fn floating(&self) -> Option<Floating<'_>> {
        match self.modes.mode() {
            Mode::Menu(Placed::Afloat, menu) => match menu.as_ref() {
                Menu::Interactive(menu) => Some(Floating::Menu(menu)),
                Menu::Waiting(menu) => Some(Floating::Waiting(menu)),
            },
            Mode::Idle
            | Mode::Pending(_)
            | Mode::Search(_)
            | Mode::Flash(_)
            | Mode::Reorder(_)
            | Mode::Menu(Placed::Sidebar, _) => None,
        }
    }

    fn floating_waits(&self) -> bool {
        matches!(self.floating(), Some(Floating::Waiting(_)))
    }

    fn leave_floating_waiting(&mut self) -> LeftFloating {
        if !self.floating_waits() {
            return LeftFloating::Stayed;
        }
        self.end_mode();
        LeftFloating::Left
    }

    fn close_menu(&mut self) -> bool {
        self.modes.close_menu()
    }

    #[cfg(test)]
    fn drop_menu(&mut self, menu: MenuId) -> bool {
        self.modes.drop_menu(menu)
    }

    fn open(&self) -> Option<&Menu> {
        self.modes.open()
    }

    fn open_mut(&mut self) -> Option<&mut Menu> {
        self.modes.open_mut()
    }

    fn end_mode(&mut self) {
        self.modes.enter(NonMenu::Idle);
    }

    fn unpend(&mut self) {
        self.modes.unpend();
    }

    fn pend(&mut self, pending: Pending) {
        self.modes.enter(NonMenu::Pending(pending));
    }

    #[cfg(test)]
    fn working_on(&self) -> bool {
        !self.modes.working_is_empty() || !self.making.is_empty()
    }

    fn went_said(place: &Place) -> String {
        let session = place.session();
        match place {
            Place::View(ViewPlace { view, .. }) => {
                format!("menu: {session}:{view} has it; nobody went")
            }
            Place::Sleeping(place) => {
                format!("menu: {session}:{} has it; nobody went", place.view.get())
            }
            Place::NonTerminal(place) => {
                format!("menu: {session}:{} has it; nobody went", place.view.get())
            }
            Place::Session(_) | Place::Worktree(_) => {
                format!("menu: {session} has it; nobody went")
            }
        }
    }

    fn drive_open_interactive(
        &mut self,
        wall: SystemTime,
        drive: impl FnOnce(InteractiveMenu) -> InteractiveDid,
    ) -> Asked {
        let Some((menu, slot)) = self.modes.take_open_interactive() else {
            return Asked::Nothing;
        };
        let did = drive(menu);
        self.apply_open_menu(slot, did, wall)
    }

    fn sit(&mut self, seat: Seat, now: SystemTime) -> bool {
        let was = self
            .seat
            .take()
            .filter(|was| was.on == seat.on && was.project == seat.project);
        let unmoved = was.as_ref() == Some(&seat);
        let (project, worktree, view) = (seat.project, seat.worktree(), seat.view());
        let sitting = seat.at;
        self.seat = Some(seat);
        assert!(self.seat.is_some(), "sit installs a seat");
        if unmoved {
            return false;
        }
        if was.is_none() {
            self.unfold_project(project);
        }
        if let Some(worktree) = worktree
            && was.as_ref().and_then(Seat::worktree) != Some(worktree)
        {
            let on = self.on().clone();
            let _ = self.folds.set(Fold::Worktree(&on, worktree), false);
        }
        let moved = was.as_ref().and_then(Seat::view) != view;
        if moved && let Some(view) = view {
            self.unfold_home(project, view);
        }
        self.rebuild(now);
        self.resolve_worktree_focus_pending(sitting);
        true
    }

    fn resolve_worktree_focus_pending(&mut self, sitting: Sitting) {
        let Some((spot, on, worktree)) = self.take_awaiting_worktree() else {
            return;
        };
        assert!(
            self.has_keys(),
            "pending worktree focus requires sidebar focus"
        );
        if !self.modes.is_idle() {
            self.lit = Some(Lit::On(spot));
            return;
        }
        let resolved = match sitting {
            Sitting::Worktree {
                worktree: seated,
                layout,
            } if *self.on() == on && seated == worktree => match layout {
                SeatedLayout::Unlaid => {
                    self.lit = Some(Lit::AwaitingWorktree { spot, on, worktree });
                    return;
                }
                SeatedLayout::Live { view: Some(_), .. } | SeatedLayout::Disconnected(_) => {
                    self.here_stop_in_worktree(&on, worktree)
                }
                SeatedLayout::Live { view: None, .. } => None,
            },
            Sitting::Worktree { .. } | Sitting::Home => None,
        };
        match resolved {
            Some(stop) => self.light_stop(stop),
            None => self.lit = Some(Lit::On(spot)),
        }
    }

    fn unseat(&mut self, now: SystemTime) -> bool {
        self.clear_pending_worktree_focus();
        let had = self.seat.take().is_some();
        if had {
            self.rebuild(now);
        }
        assert!(
            self.seat.is_none(),
            "lune sits nowhere when it shows no worktree"
        );
        had
    }

    fn unfold_home(&mut self, project: ProjectId, view: SeatedView) {
        let worktree = match view {
            SeatedView::Terminal(view) => self
                .view_place(project, view)
                .map(|place| place.worktree.worktree),
            SeatedView::NonTerminal(view) => self
                .non_terminal_place(project, view)
                .map(|place| place.worktree.worktree),
        };
        if let Some(worktree) = worktree {
            let on = self.on().clone();
            let _ = self.folds.set(Fold::Worktree(&on, worktree), false);
        }
    }

    fn seated_in(&self) -> Option<ProjectId> {
        self.seat.as_ref().map(|seat| seat.project)
    }

    fn seated_on(&self, on: &Machine) -> Option<ProjectId> {
        self.seat
            .as_ref()
            .filter(|seat| seat.on == *on)
            .map(|seat| seat.project)
    }

    fn own_title(&self) -> Option<&str> {
        self.seat_name.as_deref()
    }

    #[must_use]
    fn view_titles(&self, on: &Machine, worktree: WorktreeId) -> Option<&BTreeMap<ViewId, String>> {
        self.view_titles.get(on)?.get(&worktree)
    }

    #[must_use]
    fn view_titles_revision(&self) -> u64 {
        self.view_titles_revision
    }

    fn tray(&self, wall: SystemTime) -> Vec<tray::Worktree> {
        assert!(
            self.folds.is_empty(),
            "the tray reads every row, so nothing is folded"
        );
        assert!(
            !self.typed(),
            "the tray reads every row, so nothing is searched for"
        );
        let mut worktrees: Vec<tray::Worktree> = Vec::new();
        for row in &self.rows {
            match row {
                Row::Machine { .. } | Row::Project { .. } | Row::Making { .. } => {}
                Row::Worktree {
                    machine,
                    place,
                    named,
                    tally,
                    flow,
                    watch_badge,
                    ..
                } => {
                    let tray_flow = watch_badge
                        .as_ref()
                        .map(|badge| format!("● {badge}"))
                        .or_else(|| {
                            flow.as_ref().map(|flow| {
                                let (glyph, _) = flow_glyph(flow.status.kind());
                                format!("{glyph}{}", flow.badge)
                            })
                        });
                    worktrees.push(tray::Worktree {
                        on: machine.clone(),
                        project: place.project.id(),
                        id: place.worktree,
                        name: tray_name(machine, place.project.listed().name(), named.name()),
                        badge: Badge::of(*tally, true).map(|badge| badge.text(SpinnerFrame::REST)),
                        flow: tray_flow,
                        waiting: tally.waiting,
                        needs_you: tally.loudest.needs_you(),
                        folder: self.folder_of(machine, place),
                        views: Vec::new(),
                    });
                }
                Row::View {
                    machine,
                    place,
                    view_id,
                    unread,
                    marked,
                    label,
                    ..
                } => {
                    let worktree = worktrees
                        .last_mut()
                        .expect("a view row comes after its worktree's row");
                    assert_eq!(worktree.on, *machine, "a view row follows its machine's");
                    assert_eq!(
                        worktree.project,
                        place.worktree().project.id(),
                        "a view row follows its project's"
                    );
                    assert_eq!(
                        worktree.id,
                        place.worktree().worktree,
                        "a view row follows its own worktree's row"
                    );
                    worktree.views.push(tray::View {
                        id: *view_id,
                        mark: marked
                            .as_ref()
                            .map(|marked| marked.mark.glyph(SpinnerFrame::REST).0),
                        new: dotted(*unread, marked.as_ref()),
                        label: label.clone(),
                        age: marked
                            .as_ref()
                            .and_then(|marked| marked.since)
                            .map(|since| age(since, wall)),
                    });
                }
                Row::Sleeping {
                    machine,
                    place,
                    rest,
                    label,
                    since,
                    ..
                } => {
                    let worktree = worktrees
                        .last_mut()
                        .expect("a sleeping row comes after its worktree's row");
                    assert_eq!(
                        worktree.on, *machine,
                        "a sleeping row follows its machine's"
                    );
                    assert_eq!(
                        worktree.project,
                        place.worktree.project.id(),
                        "a sleeping row follows its project's"
                    );
                    assert_eq!(
                        worktree.id, place.worktree.worktree,
                        "a sleeping row follows its own worktree's row"
                    );
                    worktree.views.push(tray::View {
                        id: place.view,
                        mark: Some(rest.mark().glyph(SpinnerFrame::REST).0),
                        new: false,
                        label: label.clone(),
                        age: Some(age(*since, wall)),
                    });
                }
                Row::NonTerminal { machine, place, .. } => {
                    let worktree = worktrees
                        .last_mut()
                        .expect("a view row comes after its worktree's row");
                    assert_eq!(worktree.on, *machine, "a view row follows its machine's");
                    assert_eq!(
                        worktree.project,
                        place.worktree.project.id(),
                        "a view row follows its project's"
                    );
                    assert_eq!(
                        worktree.id, place.worktree.worktree,
                        "a view row follows its own worktree's row"
                    );
                    worktree.views.push(tray::View {
                        id: place.view,
                        mark: None,
                        new: false,
                        label: place.kind.label().to_owned(),
                        age: None,
                    });
                }
            }
        }
        let waiting: usize = worktrees.iter().map(|worktree| worktree.waiting).sum();
        assert_eq!(
            waiting, self.counts.waiting,
            "the tray's worktrees hold every view that waits on you"
        );
        worktrees
    }

    fn folder_of(&self, machine: &Machine, place: &WorktreePlace) -> Option<std::path::PathBuf> {
        if *machine != Machine::Local {
            return None;
        }
        let known = shelf(&self.shelves, machine)
            .iter()
            .find(|known| known.project.id() == place.project.id())?;
        let worktree = known
            .worktrees()
            .iter()
            .find(|worktree| worktree.place.same(place))?;
        Some(std::path::PathBuf::from(worktree.folder.as_str()))
    }

    fn place_of(&self, going: &Goes) -> Option<Place> {
        let known = shelf(&self.shelves, &going.on)
            .iter()
            .find(|known| known.project.id() == going.project)?;
        let worktree = known
            .worktrees()
            .iter()
            .find(|worktree| worktree.place.worktree == going.worktree)?;
        let Some(view) = going.view else {
            return Some(Place::Worktree(worktree.place.clone()));
        };
        if let Some(shown) = worktree.found().find(|shown| shown.id == view) {
            return Some(Place::View(ViewPlace::of(
                &worktree.place,
                ViewKey::of(shown.key),
            )));
        }
        if let Some(sleeping) = worktree.sleeping().find(|shown| shown.id == view) {
            return Some(Place::Sleeping(SleepingPlace {
                worktree: worktree.place.clone(),
                view: sleeping.id,
            }));
        }
        let kind = worktree.non_terminal(view)?;
        Some(Place::NonTerminal(NonTerminalPlace {
            worktree: worktree.place.clone(),
            view,
            kind,
        }))
    }

    fn listed_of(&self, project: ProjectId) -> Option<Listed> {
        Some(self.known_of(project)?.listed().clone())
    }

    fn known_of(&self, project: ProjectId) -> Option<&Known> {
        let mut known = shelf(&self.shelves, self.on()).iter();
        known.find(|known| known.project.id() == project)
    }

    fn view_place(&self, project: ProjectId, view: ViewKey) -> Option<ViewPlace> {
        let mut placed = self.known_of(project)?.placed_terminals();
        let (worktree, _) = placed.find(|(_, shown)| ViewKey::of(shown.key) == view)?;
        Some(ViewPlace::of(worktree, view))
    }

    fn non_terminal_place(&self, project: ProjectId, view: ViewId) -> Option<NonTerminalPlace> {
        self.known_of(project)?
            .worktrees()
            .iter()
            .find_map(|worktree| {
                let kind = worktree.non_terminal(view)?;
                Some(NonTerminalPlace {
                    worktree: worktree.place.clone(),
                    view,
                    kind,
                })
            })
    }

    fn here_worktree(&self) -> Option<WorktreePlace> {
        let seat = self.seat.as_ref()?;
        let known = self.known_of(seat.project)?;
        let mut worktrees = known.worktrees().iter();
        let seated = seat.worktree()?;
        let worktree = worktrees.find(|worktree| worktree.place.worktree == seated)?;
        Some(worktree.place.clone())
    }

    fn unfold_project(&mut self, project: ProjectId) {
        if self.known_of(project).is_some() {
            let on = self.on().clone();
            let _ = self.folds.set(Fold::Machine(&on), false);
            let _ = self.folds.set(Fold::Project(&on, project), false);
        }
    }

    fn seats_here(seated: Option<ProjectId>, listed: &Listed) -> bool {
        seated == Some(listed.project())
    }

    fn on(&self) -> &Machine {
        self.seat.as_ref().map_or(&Machine::Local, |seat| &seat.on)
    }

    fn here_place(&self) -> Option<ViewPlace> {
        let seat = self.seat.as_ref()?;
        let SeatedView::Terminal(view) = seat.view()? else {
            return None;
        };
        self.view_place(seat.project, view)
    }

    fn here_non_terminal(&self) -> Option<NonTerminalPlace> {
        let seat = self.seat.as_ref()?;
        let SeatedView::NonTerminal(view) = seat.view()? else {
            return None;
        };
        self.non_terminal_place(seat.project, view)
    }

    fn here_spot(&self) -> Option<Spot> {
        let seat = self.seat.as_ref()?;
        match seat.at {
            Sitting::Home => {
                let listed = self.listed_of(seat.project)?;
                Some(Spot::on(&seat.on, Place::Session(listed)))
            }
            Sitting::Worktree { .. } => self
                .here_place()
                .map(|place| Spot::on(&seat.on, Place::View(place)))
                .or_else(|| {
                    self.here_non_terminal()
                        .map(|place| Spot::on(&seat.on, Place::NonTerminal(place)))
                })
                .or_else(|| {
                    self.here_worktree()
                        .map(|place| Spot::on(&seat.on, Place::Worktree(place)))
                }),
        }
    }

    fn here_agent(&self) -> Option<HereAgent> {
        let place = self.here_place()?;
        let key = place.view.key();
        let seen = self.seen(self.on())?;
        let seated = seen.seated();
        let agent = seated.get(&key)?;
        let view = self.terminal_of(self.on(), place.listed(), key)?;
        let harness = agents::of(agent).filter(|_| agent.at_a_prompt())?;
        let dir = view.cwd.clone();
        Some(HereAgent {
            on: self.on().clone(),
            session: place.listed().name().session().clone(),
            view: key,
            dir,
            harness,
        })
    }

    fn focused_subscription_usage(
        &self,
        target: &RightTarget,
        wall: SystemTime,
    ) -> Option<(agents::Harness, AgentUsage)> {
        let RightTarget::Worktree {
            on,
            worktree,
            focused: Some(FocusedView::Terminal { id, key }),
        } = target
        else {
            return None;
        };
        let seen = self.seen(on)?;
        let seated = seen.seated();
        let terminal = self.find_worktree(on, *worktree).and_then(|(_, wt)| {
            wt.found()
                .find(|term| Some(term.key) == *key || term.id == *id)
        })?;
        let agent = seated.get(&terminal.key)?;
        let harness = agents::of(agent)?;
        let telemetry = agent.parsed_telemetry()?;
        let usage = telemetry.usage()?.clone();
        let runs = usage.running(wall).next().is_some();
        runs.then_some((harness, usage))
    }

    fn find_worktree(
        &self,
        on: &Machine,
        worktree: WorktreeId,
    ) -> Option<(&Known, &KnownWorktree)> {
        for known in shelf(&self.shelves, on) {
            if let Some(wt) = known
                .worktrees()
                .iter()
                .find(|wt| wt.place.worktree == worktree)
            {
                return Some((known, wt));
            }
        }
        None
    }

    fn status_bar(
        &self,
        target: &RightTarget,
        last_usage: Option<&(agents::Harness, AgentUsage)>,
        hardware: Option<Use>,
        focus: statusbar::BarFocus,
        wall: SystemTime,
    ) -> statusbar::Snapshot {
        let tallies = if focus.sidebar_collapsed() {
            statusbar::CollapsedTallies {
                waiting: self.counts.waiting,
                unread: self.counts.new,
                busy: self.counts.busy,
            }
        } else {
            statusbar::CollapsedTallies::default()
        };
        let away = self.away.is_some();
        let (machine, project, worktree, view, taken_over_flow, usage_machine) = match target {
            RightTarget::None => (None, None, None, None, None, &Machine::Local),
            RightTarget::Home {
                on,
                project: project_id,
            } => {
                let project = shelf(&self.shelves, on)
                    .iter()
                    .find(|known| known.project.id() == *project_id)
                    .map(|known| statusbar::ProjectInfo {
                        name: known.listed().name().as_str().to_owned(),
                        colour: colour_of(known.project.id()),
                    });
                (
                    remote_machine_name(on),
                    project,
                    None,
                    Some(statusbar::ViewInfo::plain("home".to_owned())),
                    None,
                    on,
                )
            }
            RightTarget::Worktree {
                on,
                worktree: worktree_id,
                focused,
            } => {
                let seen = self.seen(on);
                let found = self.find_worktree(on, *worktree_id);
                let project = found.map(|(known, _)| statusbar::ProjectInfo {
                    name: known.listed().name().as_str().to_owned(),
                    colour: colour_of(known.project.id()),
                });
                let worktree_info = found.map(|(_, wt)| build_worktree_status(wt, seen.as_ref()));
                let view_info = build_view_status(
                    focused.as_ref(),
                    found.map(|(_, wt)| wt),
                    seen.as_ref(),
                    wall,
                );
                let taken_over_flow = found
                    .and_then(|(_, wt)| wt.flow.as_deref())
                    .filter(|flow| flow.status.is_taken_over())
                    .map(|flow| statusbar::FlowInfo {
                        step: flow.step,
                        stage_label: flow.stage_label.clone(),
                        stage_skills: flow.stage_skills.clone(),
                    });
                (
                    remote_machine_name(on),
                    project,
                    worktree_info,
                    view_info,
                    taken_over_flow,
                    on,
                )
            }
        };
        let has_own_usage = view
            .as_ref()
            .and_then(|info| info.telemetry.as_ref())
            .and_then(AgentTelemetry::usage)
            .is_some();
        let harness = view.as_ref().and_then(|info| info.harness);
        let fallback_usage = if has_own_usage {
            None
        } else {
            self.fallback_subscription_usage(usage_machine, harness, last_usage, wall)
        };
        statusbar::Snapshot {
            focus,
            away,
            tallies,
            machine,
            hardware,
            forwards: Vec::new(),
            update: None,
            project,
            worktree,
            view,
            taken_over_flow,
            fallback_usage,
        }
    }

    fn fallback_subscription_usage(
        &self,
        on: &Machine,
        harness_focused: Option<agents::Harness>,
        last_usage: Option<&(agents::Harness, AgentUsage)>,
        wall: SystemTime,
    ) -> Option<(agents::Harness, AgentUsage)> {
        let preferred = harness_focused.or_else(|| last_usage.map(|(harness, _)| *harness));
        let from_seen = |seen: Seen<'_>| {
            let mut candidates: Vec<(agents::Harness, u32, AgentUsage)> = seen
                .agents
                .iter()
                .filter_map(|agent| {
                    let harness = agents::of(agent)?;
                    if harness_focused.is_some_and(|focused| focused != harness) {
                        return None;
                    }
                    let telemetry = agent.parsed_telemetry()?;
                    let usage = telemetry.usage()?.clone();
                    let runs = usage.running(wall).next().is_some();
                    runs.then_some((harness, agent.pid, usage))
                })
                .collect();
            if candidates.is_empty() {
                return None;
            }
            candidates.sort_by_key(|(harness, pid, _)| {
                let matches_preferred = preferred == Some(*harness);
                let rank = match harness {
                    agents::Harness::ClaudeCode => 0u8,
                    agents::Harness::Antigravity => 1u8,
                    agents::Harness::Pi => 2u8,
                    agents::Harness::Codex => 3u8,
                };
                (!matches_preferred, rank, std::cmp::Reverse(*pid))
            });
            let (harness, _, usage) = candidates.into_iter().next()?;
            Some((harness, usage))
        };
        if harness_focused.is_some() {
            return self.seen(on).and_then(from_seen);
        }
        self.seen(on)
            .and_then(from_seen)
            .or_else(|| {
                if *on == Machine::Local {
                    None
                } else {
                    self.seen(&Machine::Local).and_then(from_seen)
                }
            })
            .or_else(|| last_usage.and_then(|cached| fresh_cached_usage(cached, wall)))
    }

    fn lit_machine(&self) -> Option<Machine> {
        self.lit_spot().map(Spot::machine)
    }

    fn on_header(&self) -> Option<Machine> {
        match self.lit_spot()? {
            Spot::Machine(machine) => Some(machine.clone()),
            Spot::Local(_) | Spot::Remote(..) | Spot::Making(..) => None,
        }
    }

    fn listing(&self) -> Listing {
        let here = self.whereabouts();
        let (away, this) = (self.away.clone(), self.this.clone());
        let mut listing = Listing {
            away,
            this,
            ..Listing::default()
        };
        if let Some(host) = &self.host {
            for (machine, seen) in machines(host, &self.shelves).each() {
                listing.shelves.push(self.shelved(&machine, seen.as_ref()));
                let Ok(seen) = seen else {
                    continue;
                };
                let runs = self.runs(&machine, &seen, here.as_ref());
                match machine {
                    Machine::Local => listing.local = runs,
                    Machine::Remote(destination) => listing.remotes.push((destination, runs)),
                }
            }
        }
        listing.shown = self.here_worktree().map(|place| (self.on().clone(), place));
        listing.here = here;
        listing
    }

    fn shelved(&self, machine: &Machine, seen: Result<&Seen<'_>, &Away>) -> Shelved {
        let heard = seen.ok();
        let statuses = git_statuses(heard.map_or(&[], |seen| seen.git_statuses));
        let picker_worktree = |worktree: &KnownWorktree| {
            let branch = statuses
                .get(worktree.folder.as_str())
                .and_then(|status| Some(checkout(status, None, None)?.branch));
            let terminals = worktree.found().map(|view| view.key);
            Worktree {
                id: worktree.place.worktree,
                named: Named::of(worktree.name.clone(), branch),
                folder: worktree.folder.clone(),
                used: worktree.used,
                terminals: terminals.collect(),
            }
        };
        let mut projects = Vec::new();
        for known in shelf(&self.shelves, machine) {
            let holds = match &known.holds {
                KnownHolds::Folder(own) => Holds::Folder(picker_worktree(own)),
                KnownHolds::Clone {
                    worktrees,
                    unopened,
                } => Holds::Clone {
                    worktrees: worktrees.iter().map(picker_worktree).collect(),
                    unopened: unopened.clone(),
                },
            };
            let (project, dir) = (known.project.clone(), known.dir.clone());
            projects.push(Housed {
                project,
                dir,
                holds,
            });
        }
        let away = seen.err().map(|away| away.said().0);
        Shelved {
            on: machine.clone(),
            away,
            projects,
        }
    }

    fn reaches(&self) -> Option<Vec<(Machine, Reach)>> {
        let host = self.host.as_ref()?;
        let here = self.whereabouts();
        let reach = |machine: &Machine, seen: Result<Seen<'_>, Away>| {
            let Ok(seen) = seen else {
                return Reach::Away;
            };
            let agents = self.runs(machine, &seen, here.as_ref()).agents;
            let listed = seen
                .projects
                .iter()
                .map(|known| known.project.id())
                .collect();
            Reach::Heard {
                agents,
                listed,
                unlisted: Vec::new(),
            }
        };
        let each = machines(host, &self.shelves).each();
        Some(
            each.map(|(machine, seen)| (machine.clone(), reach(&machine, seen)))
                .collect(),
        )
    }

    fn whereabouts(&self) -> Option<Here> {
        let project = self.seated_in()?;
        let on = self.on().clone();
        if let Some(place) = self.here_place() {
            return Some(Here::View { on, place });
        }
        let session = self.listed_of(project)?.name.to_string();
        Some(Here::Session { on, session })
    }

    fn far_agent(&self) -> Option<&Destination> {
        let Machine::Remote(on) = self.on() else {
            return None;
        };
        let Some(Here::View { place, .. }) = self.whereabouts() else {
            return None;
        };
        let key = place.view.key();
        let seen = self.seen(self.on())?;
        seen.seated().contains_key(&key).then_some(on)
    }

    fn runs(&self, machine: &Machine, seen: &Seen<'_>, here: Option<&Here>) -> Runs {
        let here = here.filter(|here| here.on() == machine);
        let placed = here.and_then(Here::view);
        let here_key = placed.and_then(|place| news_key(&self.shelves, machine, place));
        let seated = seen.seated();
        let mut runs = Runs::default();
        for known in seen.projects.iter().rev() {
            let listed = known.listed();
            for (worktree, view) in known.placed_terminals() {
                let Some(agent) = seated.get(&view.key) else {
                    continue;
                };
                let place = TerminalPlace::of(worktree, view.key);
                let key = listed.key(view.id);
                let (marked, _) = agent_marked(&self.news, agent, key, here_key == Some(key));
                runs.agents.push(Seated {
                    place,
                    label: label(Some(agent), view),
                    mark: marked.mark,
                    status: status_word(agent),
                    since: marked.since,
                    dir: short_cwd(view.cwd.as_str()),
                    pid: agent.pid,
                    transcript: transcript(agent).named(),
                    doing: alerts::Doing::of(agent),
                });
            }
        }
        let here = here.map(Here::session);
        runs.agents
            .sort_by_key(|seated| here != Some(seated.place.listed().name().as_str()));
        runs
    }

    fn sayings(&self) -> Option<Vec<(Machine, Option<Vec<Saying>>)>> {
        let each = machines(self.host.as_ref()?, &self.shelves).each();
        Some(
            each.map(|(on, seen)| (on, seen.ok().map(|seen| seen.sayings.to_vec())))
                .collect(),
        )
    }

    fn aloud(&mut self, shown: Option<aloud::Shown>) -> bool {
        if self.aloud == shown {
            return false;
        }
        self.aloud = shown;
        true
    }

    fn aloud_buttons(&self) -> &Spots<aloud::Button> {
        match &self.viewport {
            Viewport::Collapsed { .. } => &EMPTY_ALOUD_BUTTONS,
            Viewport::Expanded { laid, .. } => &laid.aloud_buttons,
        }
    }

    fn notify(&mut self, level: Level, notice: String) {
        if let Some(notice) = Said::new(notice) {
            self.notify_said(level, notice);
        }
    }

    fn notify_said(&mut self, level: Level, notice: Said) {
        let notice = self.notices.push(level, notice);
        log::say_at(notice.text(), notice.at().system);
    }

    fn say(&mut self, standing: Standing) {
        let notice = self.notices.say(standing);
        log::say_at(notice.text(), notice.at().system);
    }

    fn tell(&mut self) {
        let (standing, reaching) = self.standing();
        let unseen = |topic: &Topic| topic.on().is_some_and(|on| reaching.contains(on));
        for (level, said) in self.told.tell(standing, unseen) {
            self.notify_said(level, said);
        }
    }

    fn standing(&self) -> (Vec<(Topic, Level, Said)>, Vec<Destination>) {
        let mut standing = Vec::new();
        let mut reaching = Vec::new();
        if let Some(away) = &self.away {
            says(
                &mut standing,
                Topic::Luned,
                Level::Error,
                format!("luned: {away}"),
            );
        }
        for shelf in &self.shelves {
            if let Some(refused) = shelf.refused() {
                says(
                    &mut standing,
                    Topic::Projects(shelf.machine.clone()),
                    Level::Error,
                    refused,
                );
            }
        }
        if let Some(host) = &self.host {
            let listed = machines(host, &self.shelves);
            if listed.left_out > 0 {
                let count = listed.left_out;
                let machines = if count == 1 { "machine" } else { "machines" };
                let unlisted = format!(
                    "luned: {count} {machines} with a destination lune does not read, or named \
                     twice, not listed"
                );
                says(&mut standing, Topic::Unlisted, Level::Warn, unlisted);
            }
            if let Some(unread) = host.unread_count() {
                says(
                    &mut standing,
                    Topic::Unread,
                    Level::Error,
                    unread.to_string(),
                );
            }
            if host.unread_hosts.is_some_and(|it| it > 0) {
                let unread = "luned could not read all of lune's hosts file: its log says why";
                says(
                    &mut standing,
                    Topic::UnreadHosts,
                    Level::Error,
                    unread.to_owned(),
                );
            }
            for (destination, seen) in listed.others {
                let topic = Topic::Reach(destination.clone());
                match seen {
                    Ok(_) => {}
                    Err(Away::Reaching) => reaching.push(destination),
                    Err(Away::Here) => {
                        let here = format!("{destination}: {}", luned::THIS_MACHINE);
                        says(&mut standing, topic, Level::Info, here);
                    }
                    Err(Away::Unreached { why, ssh_said, .. }) => {
                        let unreached = match ssh_said {
                            Some(said) => format!("{destination}: {why}; ssh said \"{said}\""),
                            None => format!("{destination}: {why}"),
                        };
                        says(&mut standing, topic, Level::Error, unreached);
                    }
                }
            }
        }
        for shelf in &self.shelves {
            for worktree in shelf.projects().iter().flat_map(Known::worktrees) {
                let Some(flow) = worktree.flow.as_deref() else {
                    continue;
                };
                let level = match flow.status {
                    FlowStatus::Paused {
                        notice_dismissed: false,
                        ..
                    } => Level::Warn,
                    FlowStatus::ConfirmMerge => Level::Info,
                    FlowStatus::Paused {
                        notice_dismissed: true,
                        ..
                    }
                    | FlowStatus::Running
                    | FlowStatus::WaitingInteractive
                    | FlowStatus::StoppingForTakeOver
                    | FlowStatus::Merged
                    | FlowStatus::ReadyToMerge
                    | FlowStatus::Reviewed => continue,
                };
                let detail = flow.detail.as_deref().unwrap_or("waiting for you");
                let said = format!("{} {}: {detail}", worktree.name.as_str(), flow.badge);
                let topic = Topic::Flow(shelf.machine.clone(), worktree.place.worktree);
                says(&mut standing, topic, level, said);
            }
        }
        if let Some(lost) = self.folds.lost() {
            says(
                &mut standing,
                Topic::Folds,
                Level::Error,
                format!("folds stay in this lune: {lost}"),
            );
        }
        if let Some(lost) = self.news.lost() {
            says(
                &mut standing,
                Topic::News,
                Level::Error,
                format!("dots stay in this lune: {lost}"),
            );
        }
        (standing, reaching)
    }

    fn dismiss_notice(&mut self) {
        if !self.notices.dismiss() {
            self.notify(Level::Info, NOTHING_TO_DISMISS.to_owned());
        }
    }

    fn unsay(&mut self, standing: Standing) -> bool {
        self.notices.forget(standing)
    }

    fn filing(&mut self, number: u64, repository: &str) {
        self.filing.insert(number, repository.to_owned());
    }

    fn filed(
        &mut self,
        number: u64,
        repository: &str,
        followup: Option<&lune_domain::reviews::FindingId>,
        filed: &Result<Filed, Unfiled>,
    ) {
        self.filing.remove(&number);
        match filed {
            Ok(filed) => {
                log::say(&format!("issue: filed {}", filed.link().url()));
                let (number, title) = (filed.number(), filed.title());
                self.notify(
                    Level::Info,
                    format!("filed {number} in {repository}: {title}; link copied"),
                );
            }
            Err(Unfiled::Refused(why)) => {
                let tail = match followup {
                    Some(id) => format!("press f on {id} to try again"),
                    None => "i has your words again".to_owned(),
                };
                self.notify(
                    Level::Error,
                    format!("issue in {repository}: {why}; {tail}"),
                );
            }
            Err(Unfiled::InDoubt(why)) => {
                let doubt = format!("issue in {repository} may be filed: {why}");
                let tail = match followup {
                    Some(id) => format!("check GitHub before re-filing {id}"),
                    None => "i has your words, look first".to_owned(),
                };
                self.notify(Level::Warn, format!("{doubt}; {tail}"));
            }
        }
    }

    fn image_going(&mut self, to: Option<Destination>) -> bool {
        let changed = self.image_going != to;
        self.image_going = to;
        changed
    }

    #[cfg(test)]
    fn turning(&self) -> bool {
        let menus = matches!(self.open(), Some(Menu::Waiting(menu)) if menu.turning());
        self.row_turning() || menus || self.working_on() || !self.filing.is_empty()
    }

    #[cfg(test)]
    fn row_turning(&self) -> bool {
        let Some(laid) = self.viewport.laid() else {
            return false;
        };
        if laid.room == 0 {
            return false;
        }
        let shown = laid.top..laid.top + laid.room;
        self.rows
            .placed()
            .any(|placed| placed.row.spinning() && shown.contains(&placed.first))
    }

    fn view(&self) -> SidebarView {
        assert!(
            self.rows.len() <= ROWS_MAX,
            "sidebar rows stay within their upper bound"
        );
        let Viewport::Expanded { laid, moving } = &self.viewport else {
            return SidebarView::Collapsed {
                away: self.away.is_some(),
                tinted: self.image_going.is_some(),
                tallies: (self.counts.new, self.counts.busy, self.counts.shell),
                paused: self.aloud.as_ref().is_some_and(aloud::Shown::paused),
                title: self.seat_name.clone(),
            };
        };
        let width = usize::from(laid.area.width.saturating_sub(1));
        let height = usize::from(laid.area.height);
        let NotesAt { mut notes, .. } = self.notes_at(width, height, SpinnerFrame::REST);
        assert_eq!(
            laid.room,
            height.saturating_sub(HEADER + notes.len()),
            "the sidebar's laid-out room matches its state before diffing"
        );
        notes.truncate(height);
        let all = matches!(moving.as_ref(), Moving::Lifted(_) | Moving::Swept(..))
            || matches!(self.modes.mode(), Mode::Reorder(_));
        let top = laid.top;
        let shown = top..top + laid.room;
        let mut rows = Vec::new();
        for placed in self.rows.placed() {
            if all || (placed.start < shown.end && placed.end > shown.start) {
                rows.push((placed.start, placed.row.clone()));
            }
        }
        let (note_lines, _, _) = notes.into_parts();
        SidebarView::Expanded(Box::new(ExpandedView {
            framed: self.has_keys(),
            has_host: self.host.is_some(),
            empty: self.rows.is_empty(),
            counts: self.counts,
            top,
            rows,
            lit: if self.keys.held() {
                self.lit_index()
            } else {
                None
            },
            here: self.here_row.clone(),
            holding: self.holding(),
            flash: self.flash().map(flash::Session::view),
            title: self.seat_name.clone(),
            notes: note_lines,
        }))
    }

    fn rebuild(&mut self, wall: SystemTime) {
        if self.rebuild_with(Typos::None, wall) == Rebuilt::Unfound {
            let rebuilt = self.rebuild_with(Typos::Forgiven, wall);
            assert!(
                rebuilt == Rebuilt::Done,
                "a search forgiving typos rebuilds even unfound"
            );
        }
    }

    fn rebuild_with(&mut self, typos: Typos, now: SystemTime) -> Rebuilt {
        let seat_listed = self.seated_in().and_then(|project| self.listed_of(project));
        if let Some(listed) = seat_listed {
            self.seat_name = Some(listed.name.to_string());
        }
        let here_view = self.here_place();
        let here_non_terminal = self.here_non_terminal();
        let here_worktree = self.here_worktree();
        let Some(host) = &self.host else {
            return Rebuilt::Done;
        };
        let (seated, sits_on) = (self.seated_in(), self.on().clone());
        let here_key = here_view
            .as_ref()
            .and_then(|place| news_key(&self.shelves, &sits_on, place))
            .map(|key| (sits_on.clone(), key));
        let mut due: Option<SystemTime> = None;
        let listed = machines(host, &self.shelves);
        let finder = match self.modes.mode() {
            Mode::Search(search) => search.term().map(|term| Finder::of_term(term, typos)),
            Mode::Idle | Mode::Pending(_) | Mode::Flash(_) | Mode::Reorder(_) | Mode::Menu(..) => {
                None
            }
        };
        let mut finished: HashMap<(Machine, Key), SystemTime> = HashMap::new();
        let mut view_titles: HashMap<Machine, HashMap<WorktreeId, BTreeMap<ViewId, String>>> =
            HashMap::new();
        let mut counts = Counts::default();
        let mut rows = Vec::new();
        let mut best: Option<(Spot, Fit)> = None;
        let mut weigh = |at: Spot, fit: Fit| {
            if best.as_ref().is_none_or(|(_, top)| fit > *top) {
                best = Some((at, fit));
            }
        };
        for (machine, reached) in listed.each() {
            let on = machine == sits_on;
            let name = match &machine {
                Machine::Local => self.this.clone(),
                Machine::Remote(destination) => destination.to_string(),
            };
            let projects = shelf(&self.shelves, &machine);
            let (heard, away) = match reached {
                Ok(heard) => (Some(heard), None),
                Err(away) => (None, Some(away)),
            };
            let parsed_statuses = heard
                .as_ref()
                .map(|heard| ParsedGitStatuses::of_api(heard.git_statuses));
            let parsed_pulls = heard
                .as_ref()
                .map(|heard| ParsedPullRequests::of_api(heard.pull_requests));
            if let Some(why) = parsed_pulls
                .as_ref()
                .and_then(ParsedPullRequests::anomalies)
            {
                self.anomalies.say(anomaly_note(&machine, &why));
            }
            let parsed_issues = heard
                .as_ref()
                .map(|heard| ParsedIssues::of_api(heard.issues));
            if let Some(why) = parsed_issues.as_ref().and_then(ParsedIssues::anomalies) {
                self.anomalies.say(anomaly_note(&machine, &why));
            }
            if let Some(why) = parsed_statuses
                .as_ref()
                .and_then(ParsedGitStatuses::anomalies)
            {
                self.anomalies.say(anomaly_note(&machine, &why));
            }
            if let Some(heard) = &heard {
                let unreadable = heard
                    .agents
                    .iter()
                    .filter(|agent| parse_status_since(agent).is_err())
                    .count();
                if unreadable > 0 {
                    let why = format!("agent status_since dropped: {unreadable} unreadable");
                    self.anomalies.say(anomaly_note(&machine, &why));
                }
            }
            if projects.is_empty() {
                if finder.is_none() {
                    rows.push(Row::Machine {
                        machine,
                        name,
                        away,
                        heads: Heads::Nothing,
                    });
                }
                continue;
            }
            let machine_folded = finder.is_none() && self.folds.contains(Fold::Machine(&machine));
            let mut machine_rows = Vec::new();
            let mut machine_titles: HashMap<WorktreeId, BTreeMap<ViewId, String>> = HashMap::new();
            let (mut machine_tally, mut machine_here) = (Tally::default(), false);
            let agents = heard.as_ref().map_or_default(Seen::seated);
            let statuses = parsed_statuses.map_or_default(|parsed| parsed.by_dir);
            let pull_requests = parsed_pulls.map_or_default(|parsed| parsed.by_dir);
            let issues = parsed_issues.map_or_default(|parsed| parsed.by_dir);
            let watched_reviews: Vec<WatchedReviewRow> = heard
                .as_ref()
                .map(|heard| {
                    heard
                        .watched_reviews
                        .iter()
                        .filter_map(|raw| WatchedReviewRow::of_api(raw).ok())
                        .collect()
                })
                .unwrap_or_default();
            counts.projects += projects.len();
            for known in projects {
                let listed = known.listed();
                let project = known.project.id();
                let folded = self.folds.contains(Fold::Project(&machine, project));
                let colour = colour_of(project);
                let agent = |view: &FoundTerminal| agents.get(&view.key).copied();
                let mut worktrees = Vec::with_capacity(known.worktrees().len());
                for worktree in known.worktrees() {
                    let mut by_view: Vec<Shows<'_>> = Vec::with_capacity(worktree.views.len());
                    for terminal in worktree.found() {
                        counts.views += 1;
                        let key = listed.key(terminal.id);
                        let here = here_key.as_ref().is_some_and(|(at_machine, at_key)| {
                            *at_machine == machine && *at_key == key
                        });
                        let unread = self.news.is_unread(key);
                        if let Some(agent) = agent(terminal) {
                            let (marked, done) = agent_marked(&self.news, agent, key, here);
                            if let Some(done) = done {
                                finished.insert((machine.clone(), key), done);
                            }
                            let label = label(Some(agent), terminal);
                            by_view.push(Shows {
                                terminal,
                                marked: Some(marked),
                                label,
                                unread,
                            });
                            continue;
                        }
                        let Told::Doing(doing) = &terminal.told else {
                            let label = label(None, terminal);
                            by_view.push(Shows {
                                terminal,
                                marked: None,
                                label,
                                unread,
                            });
                            continue;
                        };
                        if let Some(long) = long_at(doing).filter(|long| *long > now) {
                            due = Some(due.map_or(long, |due| due.min(long)));
                        }
                        let shell =
                            ShellMark::of(doing, now).and_then(|(shell, command)| match shell {
                                ShellMark::Active { mark, since } => Some((
                                    Marked {
                                        mark: mark.into(),
                                        since: Some(since),
                                    },
                                    command,
                                )),
                                ShellMark::Ended { mark, at } => {
                                    finished.insert((machine.clone(), key), at);
                                    if here || !self.news.is_new(key, Some(at)) {
                                        None
                                    } else {
                                        Some((
                                            Marked {
                                                mark: mark.into(),
                                                since: Some(at),
                                            },
                                            command,
                                        ))
                                    }
                                }
                            });
                        let (marked, ran) = shell.unzip();
                        let ran = ran.flatten().filter(|command| !command.trim().is_empty());
                        let label = ran.unwrap_or_else(|| label(None, terminal));
                        assert!(!label.trim().is_empty(), "a view label is non-empty");
                        by_view.push(Shows {
                            terminal,
                            marked,
                            label,
                            unread,
                        });
                    }
                    let mut titles = BTreeMap::new();
                    for shows in &by_view {
                        let replaced = titles.insert(shows.terminal.id, shows.label.clone());
                        assert!(
                            replaced.is_none(),
                            "each view in a worktree has a distinct id"
                        );
                    }
                    for sleeping in worktree.sleeping() {
                        counts.views += 1;
                        let replaced = titles.insert(sleeping.id, sleeping.label());
                        assert!(
                            replaced.is_none(),
                            "each view in a worktree has a distinct id"
                        );
                    }
                    counts.views += worktree
                        .views
                        .iter()
                        .filter(|view| matches!(view, KnownView::NonTerminal { .. }))
                        .count();
                    let replaced = machine_titles.insert(worktree.place.worktree, titles);
                    assert!(
                        replaced.is_none(),
                        "each worktree on a machine has a distinct id"
                    );
                    let watch_badge = find_watched_review(
                        &watched_reviews,
                        pull_requests.get(worktree.folder.as_str()),
                        &worktree.folder,
                    )
                    .and_then(|row| row.ready_step().map(|(_, step)| step.sidebar_badge()));
                    let tally =
                        Tally::of(&by_view, worktree.flow.as_deref(), watch_badge.is_some());
                    counts.waiting += tally.waiting;
                    counts.new += tally.dots;
                    counts.busy += tally.busy;
                    counts.shell += tally.shell;
                    worktrees.push((worktree, by_view, tally, watch_badge));
                }
                let tally = Tally::sum(worktrees.iter().map(|(_, _, tally, _)| *tally));
                let project_here = on && Self::seats_here(seated, listed);
                machine_tally = Tally::sum([machine_tally, tally].into_iter());
                machine_here |= project_here;
                if machine_folded {
                    continue;
                }
                let (named, name_hits) = finder
                    .as_ref()
                    .and_then(|finder| finder.session(listed.name.as_str()))
                    .unzip();
                let mut project_rows = Vec::new();
                let mut lead: Option<(Spot, Fit)> = None;
                let mut found_at = |at: Spot, fit: Fit, weigh: &mut dyn FnMut(Spot, Fit)| {
                    weigh(at.clone(), fit);
                    if lead.as_ref().is_none_or(|(_, top)| fit > *top) {
                        lead = Some((at, fit));
                    }
                };
                if finder.is_some() || !folded {
                    for (worktree, by_view, tally, watch_badge) in worktrees {
                        let fold = Fold::Worktree(&machine, worktree.place.worktree);
                        let worktree_folded = finder.is_none() && self.folds.contains(fold);
                        let dir = worktree.folder.as_str();
                        let checkout = statuses.get(dir).and_then(|status| {
                            checkout(status, pull_requests.get(dir), issues.get(dir))
                        });
                        let branch = checkout.as_ref().map(|checkout| checkout.branch.as_str());
                        let (worktree_found, worktree_hits) = finder
                            .as_ref()
                            .and_then(|finder| finder.worktree(&worktree.name, branch, dir))
                            .unzip();
                        let mut shown = Vec::with_capacity(worktree.views.len());
                        let mut by_view = by_view.into_iter();
                        let views = worktree.views.iter();
                        for known in views.filter(|_| !worktree_folded) {
                            match known {
                                KnownView::Terminal(KnownTerminal::Found(live)) => {
                                    let next = by_view.next();
                                    let Shows {
                                        terminal,
                                        marked,
                                        label,
                                        unread,
                                    } = next.expect("each live view has what it shows");
                                    assert_eq!(
                                        terminal.id, live.id,
                                        "live views show in their stored order"
                                    );
                                    let command = terminal.command.as_deref();
                                    let program = agent(terminal)
                                        .and_then(|agent| icons::agent(agent.runs_in()))
                                        .or_else(|| command.and_then(icons::program));
                                    let dir = terminal.cwd.as_str();
                                    let (found, hits) = finder
                                        .as_ref()
                                        .and_then(|finder| {
                                            finder.view(&label, None, &worktree.name, dir)
                                        })
                                        .unzip();
                                    if finder.is_some()
                                        && found.is_none()
                                        && worktree_found.is_none()
                                        && named.is_none()
                                    {
                                        continue;
                                    }
                                    let place =
                                        ViewPlace::of(&worktree.place, ViewKey::of(terminal.key));
                                    let here = on && here_view.as_ref() == Some(&place);
                                    let icon = program.and_then(icons::of);
                                    let found = found.map(|fit| {
                                        (Spot::on(&machine, Place::View(place.clone())), fit)
                                    });
                                    let (machine, view_id) = (machine.clone(), terminal.id);
                                    let row = Row::View {
                                        machine,
                                        place,
                                        view_id,
                                        here,
                                        unread,
                                        marked,
                                        icon,
                                        label,
                                        hits: hits.unwrap_or_default(),
                                    };
                                    shown.push((row, found));
                                }
                                KnownView::Terminal(KnownTerminal::Sleeping(sleeping)) => {
                                    let label = sleeping.label();
                                    let dir = sleeping.cwd.as_str();
                                    let (found, hits) = finder
                                        .as_ref()
                                        .and_then(|finder| {
                                            finder.view(&label, None, &worktree.name, dir)
                                        })
                                        .unzip();
                                    if finder.is_some()
                                        && found.is_none()
                                        && worktree_found.is_none()
                                        && named.is_none()
                                    {
                                        continue;
                                    }
                                    let place = SleepingPlace {
                                        worktree: worktree.place.clone(),
                                        view: sleeping.id,
                                    };
                                    let found = found.map(|fit| {
                                        (Spot::on(&machine, Place::Sleeping(place.clone())), fit)
                                    });
                                    let row = Row::Sleeping {
                                        machine: machine.clone(),
                                        place,
                                        rest: sleeping.rest,
                                        icon: icons::harness(sleeping.harness),
                                        label,
                                        since: sleeping.since,
                                        hits: hits.unwrap_or_default(),
                                    };
                                    shown.push((row, found));
                                }
                                KnownView::Terminal(KnownTerminal::Unfound(_)) => {}
                                KnownView::NonTerminal { id, kind } => {
                                    let label = kind.label();
                                    let (found, hits) = finder
                                        .as_ref()
                                        .and_then(|finder| {
                                            finder.view(label, None, &worktree.name, dir)
                                        })
                                        .unzip();
                                    if finder.is_some()
                                        && found.is_none()
                                        && worktree_found.is_none()
                                        && named.is_none()
                                    {
                                        continue;
                                    }
                                    let place = NonTerminalPlace {
                                        worktree: worktree.place.clone(),
                                        view: *id,
                                        kind: *kind,
                                    };
                                    let here = on && here_non_terminal.as_ref() == Some(&place);
                                    let found = found.map(|fit| {
                                        (Spot::on(&machine, Place::NonTerminal(place.clone())), fit)
                                    });
                                    let row = Row::NonTerminal {
                                        machine: machine.clone(),
                                        place,
                                        here,
                                        hits: hits.unwrap_or_default(),
                                    };
                                    shown.push((row, found));
                                }
                            }
                        }
                        assert!(
                            worktree_folded || by_view.next().is_none(),
                            "every live view of an open worktree is listed"
                        );
                        if finder.is_some()
                            && named.is_none()
                            && worktree_found.is_none()
                            && shown.is_empty()
                        {
                            continue;
                        }
                        let under = if !shown.is_empty() {
                            Under::Rows
                        } else if worktree_folded {
                            Under::Folded(tally.loudest)
                        } else {
                            Under::Empty(tally.loudest)
                        };
                        let here = on && here_worktree.as_ref() == Some(&worktree.place);
                        project_rows.push(Row::Worktree {
                            machine: machine.clone(),
                            place: worktree.place.clone(),
                            named: Named::of(worktree.name.clone(), checkout),
                            missing: worktree.seen == projects::Seen::Missing,
                            hits: worktree_hits.unwrap_or_default(),
                            under,
                            here,
                            colour,
                            badge: Badge::of(tally, under.folded()),
                            tally,
                            flow: worktree.flow.clone(),
                            watch_badge,
                        });
                        if let Some(found) = worktree_found {
                            let at = Spot::on(&machine, Place::Worktree(worktree.place.clone()));
                            found_at(at, found, &mut weigh);
                        }
                        for (row, found) in shown {
                            if let Some((at, found)) = found {
                                found_at(at, found, &mut weigh);
                            }
                            project_rows.push(row);
                        }
                    }
                }
                if finder.is_some() && named.is_none() && project_rows.is_empty() {
                    continue;
                }
                if let Some(named) = named {
                    let project_spot = || Spot::on(&machine, Place::Session(listed.clone()));
                    weigh(lead.map_or_else(project_spot, |(at, _)| at), named);
                }
                let under = if project_rows.is_empty() {
                    if folded {
                        Under::Folded(tally.loudest)
                    } else {
                        Under::Empty(tally.loudest)
                    }
                } else {
                    Under::Rows
                };
                machine_rows.push(Row::Project {
                    machine: machine.clone(),
                    project: known.project.clone(),
                    hits: name_hits.unwrap_or_default(),
                    under,
                    here: project_here,
                    colour,
                    badge: Badge::of(tally, under.folded()),
                });
                machine_rows.append(&mut project_rows);
            }
            let replaced = view_titles.insert(machine.clone(), machine_titles);
            assert!(replaced.is_none(), "each machine appears once in listed");
            if finder.is_some() && machine_rows.is_empty() {
                continue;
            }
            let heads = Heads::Projects {
                folded: machine_folded.then_some(machine_tally.loudest),
                here: machine_here,
                badge: Badge::of(machine_tally, machine_folded),
            };
            rows.push(Row::Machine {
                machine,
                name,
                away,
                heads,
            });
            rows.append(&mut machine_rows);
        }
        self.anomalies.done();
        if finder.is_none() {
            assert!(!rows.is_empty(), "this machine always has a row");
        } else if best.is_none() && typos == Typos::None {
            return Rebuilt::Unfound;
        }
        let seek = self.modes.take_search_seek();
        let truncated = rows.len() > ROWS_MAX;
        if truncated {
            rows.truncate(ROWS_MAX);
        }
        assert!(
            rows.len() <= ROWS_MAX,
            "sidebar rows stay within their upper bound"
        );
        if let Some(kin) = self
            .same_view_of_gone(&rows)
            .or_else(|| self.kin_of_gone(&rows))
        {
            self.lit = Some(Lit::On(kin));
        }
        self.rows = Rows::from_vec(rows);
        if self.view_titles != view_titles {
            self.view_titles = view_titles;
            self.view_titles_revision = self.view_titles_revision.wrapping_add(1);
        }
        self.counts = counts;
        self.here_key = here_key;
        self.finished = finished;
        self.here_row = self.here_spot().and_then(|spot| self.row_for(&spot));
        self.place_making();
        let gone = |spot: Spot| self.row_of(&spot).is_none();
        let reordered_gone =
            matches!(self.modes.mode(), Mode::Reorder(movable) if gone(movable.spot()));
        let lifted_gone = matches!(
            self.viewport.moving(),
            Some(Moving::Lifted(Lift { lifted: movable, .. })) if gone(movable.spot())
        );
        let down_gone = matches!(
            self.viewport.moving(),
            Some(Moving::Down { on, .. }) if on.spot().is_some_and(gone)
        );
        if reordered_gone {
            let _ = self.modes.unselect();
        }
        if let Some(moving) = self.viewport.moving_mut() {
            if lifted_gone {
                *moving = Moving::Still;
            } else if down_gone && let Moving::Down { on, .. } = moving {
                *on = Pressed::Space;
            }
        }
        if let Some(Lit::Closing { spot, landing, .. }) = &self.lit
            && self.row_of(spot).is_none()
        {
            self.lit = landing.clone().map(Lit::On);
        }
        if let Some(Lit::AwaitingWorktree { spot, on, worktree }) = &self.lit {
            let listed = self.rows.iter().any(|row| {
                matches!(
                    row,
                    Row::Worktree { machine, place, .. }
                        if machine == on && place.worktree == *worktree
                )
            });
            if !listed {
                self.lit = Some(Lit::On(spot.clone()));
            }
        }
        self.due = due;
        let best = best.and_then(|(at, _)| {
            let found = self.row_of(&at);
            if !truncated {
                assert!(found.is_some(), "a search's best match has a row");
            }
            found
        });
        self.settle(best, seek);
        Rebuilt::Done
    }

    fn same_view_of_gone(&self, rows: &[Row]) -> Option<Spot> {
        let Some(Lit::On(spot) | Lit::AwaitingWorktree { spot, .. }) = &self.lit else {
            return None;
        };
        if rows.iter().any(|row| row.is_spot(spot)) {
            return None;
        }
        let at = self.row_of(spot)?;
        let gone = self.rows[at].view_in_worktree()?;
        let same = rows.iter().find(|row| row.view_in_worktree() == Some(gone));
        same.map(Row::spot)
    }

    fn kin_of_gone(&self, rows: &[Row]) -> Option<Spot> {
        let Some(Lit::On(spot) | Lit::AwaitingWorktree { spot, .. }) = &self.lit else {
            return None;
        };
        let gone_worktree = match spot.place() {
            Some(Place::View(gone)) => &gone.worktree,
            Some(Place::NonTerminal(gone)) => &gone.worktree,
            _ => return None,
        };
        let listed = |spot: &Spot| rows.iter().any(|row| row.is_spot(spot));
        if listed(spot) {
            return None;
        }
        let at = self.row_of(spot)?;
        let machine = spot.machine();
        let kin = |row: &&Row| match row {
            Row::View {
                machine: of, place, ..
            } => *of == machine && place.worktree.same(gone_worktree),
            Row::NonTerminal {
                machine: of, place, ..
            } => *of == machine && place.worktree.same(gone_worktree),
            Row::Sleeping {
                machine: of, place, ..
            } => *of == machine && place.worktree.same(gone_worktree),
            _ => false,
        };
        let (above, below) = (self.rows[..at].iter().rev(), self.rows[at + 1..].iter());
        below.chain(above).filter(kin).map(Row::spot).find(listed)
    }

    fn row_for(&self, spot: &Spot) -> Option<Spot> {
        let rows = [
            Some(spot.clone()),
            spot.worktree(),
            project_of(spot),
            Some(Spot::Machine(spot.machine())),
        ];
        let listed = |spot: &Spot| self.rows.iter().any(|row| row.is_spot(spot));
        rows.into_iter().flatten().find(listed)
    }

    fn folded(&self, machine: &Machine, folding: Folding) -> bool {
        match folding {
            Folding::Machine => self.folds.contains(Fold::Machine(machine)),
            Folding::Project(project) => self.folds.contains(Fold::Project(machine, project)),
            Folding::Worktree(worktree) => self.folds.contains(Fold::Worktree(machine, worktree)),
        }
    }

    fn row_of(&self, spot: &Spot) -> Option<usize> {
        self.rows.iter().position(|row| row.is_spot(spot))
    }

    fn machine_row(&self, machine: &Machine) -> (&str, Option<&Away>, Heads) {
        let found = self.listed_machine_row(machine);
        found.expect("a machine's rows sit under its own")
    }

    fn listed_machine_row(&self, machine: &Machine) -> Option<(&str, Option<&Away>, Heads)> {
        self.rows.iter().find_map(|row| match row {
            Row::Machine {
                machine: of,
                name,
                away,
                heads,
            } => (of == machine).then_some((name.as_str(), away.as_ref(), *heads)),
            Row::Project { .. }
            | Row::Worktree { .. }
            | Row::View { .. }
            | Row::Sleeping { .. }
            | Row::NonTerminal { .. }
            | Row::Making { .. } => None,
        })
    }

    fn home_row(&self, at: usize) -> Option<usize> {
        let row = &self.rows[at];
        if !matches!(
            row,
            Row::View { .. } | Row::Sleeping { .. } | Row::NonTerminal { .. }
        ) {
            return None;
        }
        let home = self.row_of(&row.spot().worktree()?)?;
        assert!(home < at, "a worktree's row sits above its views");
        Some(home)
    }

    fn settle(&mut self, best: Option<usize>, seek: bool) {
        let held = self
            .lit_spot()
            .and_then(|spot| self.row_of(&self.row_for(spot)?));
        let at = if seek { best.or(held) } else { held.or(best) };
        let at = at.unwrap_or(0);
        let stop = (at..self.rows.len())
            .chain((0..at).rev())
            .find(|index| self.stops(*index));
        match stop {
            Some(index) => {
                let spot = self.rows[index].spot();
                if matches!(
                    &self.lit,
                    Some(Lit::AwaitingWorktree { spot: current, .. }) if *current == spot
                ) {
                    return;
                }
                self.light(spot);
            }
            None => self.lit = None,
        }
    }

    fn stops(&self, at: usize) -> bool {
        let row = &self.rows[at];
        match self.modes.mode() {
            Mode::Reorder(Movable::Project(of, _)) => {
                matches!(row, Row::Project { machine, .. } if machine == of)
            }
            Mode::Reorder(Movable::Worktree(of, held)) => matches!(
                row,
                Row::Worktree { machine, place, .. }
                    if machine == of && place.project.id() == held.project.id()
            ),
            Mode::Reorder(Movable::View(of, held)) => match row {
                Row::View { machine, place, .. } => {
                    machine == of && place.worktree.same(held.worktree())
                }
                Row::Sleeping { machine, place, .. } => {
                    machine == of && place.worktree.same(held.worktree())
                }
                Row::NonTerminal { machine, place, .. } => {
                    machine == of && place.worktree.same(held.worktree())
                }
                _ => false,
            },
            Mode::Idle | Mode::Pending(_) | Mode::Search(_) | Mode::Flash(_) | Mode::Menu(..) => {
                match row {
                    Row::Machine {
                        heads: Heads::Projects { folded, .. },
                        ..
                    } => folded.is_some(),
                    Row::Worktree {
                        under: Under::Rows, ..
                    } => false,
                    Row::Machine {
                        heads: Heads::Nothing,
                        ..
                    }
                    | Row::Project { .. }
                    | Row::Worktree {
                        under: Under::Folded(_) | Under::Empty(_),
                        ..
                    }
                    | Row::View { .. }
                    | Row::Sleeping { .. }
                    | Row::NonTerminal { .. }
                    | Row::Making { .. } => true,
                }
            }
        }
    }

    fn lit_spot(&self) -> Option<&Spot> {
        self.lit.as_ref().map(Lit::spot)
    }

    fn lit_worktree_target(&self) -> Option<(Machine, WorktreeId)> {
        let spot = self.lit_spot()?;
        self.row_of(spot)?;
        let (machine, place) = match spot {
            Spot::Machine(_) | Spot::Making(..) => return None,
            Spot::Local(place) => (Machine::Local, place),
            Spot::Remote(destination, place) => (Machine::Remote(destination.clone()), place),
        };
        let worktree = match place {
            Place::Session(_) => return None,
            Place::Worktree(place) => place.worktree,
            Place::View(place) => place.worktree.worktree,
            Place::Sleeping(place) => place.worktree.worktree,
            Place::NonTerminal(place) => place.worktree.worktree,
        };
        Some((machine, worktree))
    }

    fn stop_at(&self, index: usize) -> Option<StopRow> {
        self.stops(index).then(|| StopRow(self.rows[index].spot()))
    }

    fn light_stop(&mut self, stop: StopRow) {
        self.light(stop.0);
    }

    fn light_awaiting_worktree(&mut self, stop: StopRow, on: Machine, worktree: WorktreeId) {
        self.lit = Some(Lit::AwaitingWorktree {
            spot: stop.0,
            on,
            worktree,
        });
    }

    fn take_awaiting_worktree(&mut self) -> Option<(Spot, Machine, WorktreeId)> {
        match self.lit.take() {
            Some(Lit::AwaitingWorktree { spot, on, worktree }) => Some((spot, on, worktree)),
            other => {
                self.lit = other;
                None
            }
        }
    }

    fn clear_pending_worktree_focus(&mut self) {
        if let Some((spot, _, _)) = self.take_awaiting_worktree() {
            self.lit = Some(Lit::On(spot));
        }
    }

    #[cfg(test)]
    fn pending_worktree_focus(&self) -> Option<(Machine, WorktreeId)> {
        match &self.lit {
            Some(Lit::AwaitingWorktree { on, worktree, .. }) => Some((on.clone(), *worktree)),
            Some(Lit::On(_) | Lit::Closing { .. }) | None => None,
        }
    }

    fn here_stop_in_worktree(&self, on: &Machine, worktree: WorktreeId) -> Option<StopRow> {
        let here = self.here_row.as_ref()?;
        let same_worktree = match here.place()? {
            Place::Worktree(place) => here.machine() == *on && place.worktree == worktree,
            Place::View(place) => here.machine() == *on && place.worktree.worktree == worktree,
            Place::Sleeping(place) => here.machine() == *on && place.worktree.worktree == worktree,
            Place::NonTerminal(place) => {
                here.machine() == *on && place.worktree.worktree == worktree
            }
            Place::Session(_) => false,
        };
        if !same_worktree {
            return None;
        }
        let index = self.row_of(here)?;
        self.stop_at(index)
    }

    fn unfold_ancestors(&mut self, on: &Machine, place: &Place) -> bool {
        let mut changed = self.folds.set(Fold::Machine(on), false) == FoldSet::Changed;
        match place {
            Place::Session(_) => {}
            Place::Worktree(worktree) => {
                changed |= self
                    .folds
                    .set(Fold::Project(on, worktree.project.id()), false)
                    == FoldSet::Changed;
            }
            Place::View(view) => {
                changed |= self
                    .folds
                    .set(Fold::Project(on, view.worktree.project.id()), false)
                    == FoldSet::Changed;
                changed |= self
                    .folds
                    .set(Fold::Worktree(on, view.worktree.worktree), false)
                    == FoldSet::Changed;
            }
            Place::Sleeping(sleeping) => {
                changed |= self
                    .folds
                    .set(Fold::Project(on, sleeping.worktree.project.id()), false)
                    == FoldSet::Changed;
                changed |= self
                    .folds
                    .set(Fold::Worktree(on, sleeping.worktree.worktree), false)
                    == FoldSet::Changed;
            }
            Place::NonTerminal(non_terminal) => {
                changed |= self
                    .folds
                    .set(Fold::Project(on, non_terminal.worktree.project.id()), false)
                    == FoldSet::Changed;
                changed |= self
                    .folds
                    .set(Fold::Worktree(on, non_terminal.worktree.worktree), false)
                    == FoldSet::Changed;
            }
        }
        changed
    }

    fn light_place(&mut self, on: &Machine, place: &Place, wall: SystemTime) {
        assert!(
            self.has_keys(),
            "light_place runs while the sidebar holds keys"
        );
        self.clear_pending_worktree_focus();
        if !self.modes.is_idle() {
            return;
        }
        let spot = Spot::on(on, place.clone());
        let at = if let Some(at) = self.row_of(&spot) {
            at
        } else {
            if !self.unfold_ancestors(on, place) {
                return;
            }
            self.rebuild(wall);
            let Some(at) = self.row_of(&spot) else {
                return;
            };
            at
        };
        if let Some(stop) = self.stop_at(at) {
            self.light_stop(stop);
            return;
        }
        if let Place::Worktree(worktree) = place
            && let Some(here) = self.here_stop_in_worktree(on, worktree.worktree)
        {
            self.light_stop(here);
            return;
        }
        if let Some(stop) = (at + 1..self.rows.len()).find_map(|index| self.stop_at(index)) {
            if let Place::Worktree(worktree) = place
                && self.seat.as_ref().is_some_and(|seat| {
                    seat.on == *on
                        && matches!(
                            seat.at,
                            Sitting::Worktree {
                                worktree: seated,
                                layout: SeatedLayout::Unlaid,
                            } if seated == worktree.worktree
                        )
                })
            {
                self.light_awaiting_worktree(stop, on.clone(), worktree.worktree);
            } else {
                self.light_stop(stop);
            }
        }
    }

    fn light_making(&mut self, menu: MenuId) {
        assert!(
            self.has_keys(),
            "light_making runs while the sidebar holds keys"
        );
        self.clear_pending_worktree_focus();
        if !self.modes.is_idle() {
            return;
        }
        let at = self
            .rows
            .iter()
            .position(|row| matches!(row, Row::Making { menu: listed, .. } if *listed == menu));
        if let Some(stop) = at.and_then(|index| self.stop_at(index)) {
            self.light_stop(stop);
        }
    }

    fn light(&mut self, spot: Spot) {
        match &mut self.lit {
            Some(Lit::Closing { spot: closing, .. }) if closing.same(&spot) => {
                *closing = spot;
            }
            Some(Lit::On(current)) if *current == spot => {}
            Some(Lit::On(_) | Lit::AwaitingWorktree { .. } | Lit::Closing { .. }) | None => {
                self.lit = Some(Lit::On(spot));
            }
        }
        assert!(self.lit.is_some(), "lighting a spot leaves a row lit");
    }

    fn lit_index(&self) -> Option<usize> {
        let spot = self.lit_spot()?;
        Some(self.row_of(spot).expect("the highlight is on a row"))
    }

    fn step(&mut self, by: isize) {
        let stops: Vec<usize> = (0..self.rows.len()).filter(|at| self.stops(*at)).collect();
        let Some(last) = stops.len().checked_sub(1) else {
            return;
        };
        let now = self
            .lit_index()
            .and_then(|at| stops.iter().position(|stop| *stop == at));
        let next = match now {
            Some(now) => now.saturating_add_signed(by).min(last),
            None => 0,
        };
        self.light(self.rows[stops[next]].spot());
    }

    fn end(&mut self, last: bool) {
        let mut stops = (0..self.rows.len()).filter(|at| self.stops(*at));
        let stop = if last {
            stops.next_back()
        } else {
            stops.next()
        };
        if let Some(stop) = stop {
            self.light(self.rows[stop].spot());
        }
    }

    fn light_needs_you(&mut self) {
        let mut stops_needing_you: Vec<usize> = (0..self.rows.len())
            .filter(|at| self.rows[*at].needs_you())
            .filter_map(|at| self.light_needs_you_stop(at))
            .collect();
        stops_needing_you.dedup();
        assert!(
            stops_needing_you.is_sorted_by(|above, below| above < below),
            "the stops that need you are distinct and in row order"
        );
        let lit = self.lit_index();
        let to = match lit {
            Some(lit) if stops_needing_you.contains(&lit) => {
                let below = stops_needing_you.iter().find(|at| **at > lit);
                below.or(stops_needing_you.first()).copied()
            }
            Some(lit) => stops_needing_you
                .iter()
                .min_by_key(|at| (at.abs_diff(lit), **at < lit))
                .copied(),
            None => stops_needing_you.first().copied(),
        };
        match to {
            Some(to) if Some(to) != lit => {
                assert!(self.stops(to), "the highlight moves to a stop");
                self.light(self.rows[to].spot());
            }
            Some(to) => {
                assert_eq!(stops_needing_you, [to], "only the lit row needs you");
                self.notify(Level::Info, "nothing else needs you".to_owned());
            }
            None => {
                assert!(stops_needing_you.is_empty(), "nothing needs you");
                self.notify(Level::Info, "nothing needs you".to_owned());
            }
        }
    }

    fn light_needs_you_stop(&self, at: usize) -> Option<usize> {
        assert!(self.rows[at].needs_you(), "the row needs you");
        let stop = match &self.rows[at] {
            Row::Worktree {
                under: Under::Rows, ..
            } => match self.rows.get(at + 1) {
                Some(Row::View { .. } | Row::Sleeping { .. } | Row::NonTerminal { .. }) => at + 1,
                below => {
                    assert!(
                        below.is_none() && self.rows.len() == ROWS_MAX,
                        "a worktree that lists its views has its first view below it, \
                         unless the row bound cut them"
                    );
                    return None;
                }
            },
            Row::Machine { .. }
            | Row::Project { .. }
            | Row::Worktree { .. }
            | Row::View { .. }
            | Row::Sleeping { .. }
            | Row::NonTerminal { .. }
            | Row::Making { .. } => at,
        };
        assert!(self.stops(stop), "a row that needs you leads to a stop");
        Some(stop)
    }

    fn toggle(&mut self, now: SystemTime) {
        let Some(spot) = self.lit_spot().cloned() else {
            return;
        };
        let folding = spot.folding();
        let folded = self.folded(&spot.machine(), folding);
        self.set_fold(&spot, folding, !folded, now);
    }

    fn fold(&mut self, folded: bool, now: SystemTime) {
        let Some(spot) = self.lit_spot().cloned() else {
            return;
        };
        let folding = spot.folding();
        let lifted = match self.row_of(&spot).map(|at| &self.rows[at]) {
            Some(Row::Worktree { under, .. }) if folded && under.hidden().is_some() => spot
                .place()
                .map(|place| Folding::Project(place.listed().project())),
            Some(Row::Project { under, .. }) if folded && under.hidden().is_some() => {
                Some(Folding::Machine)
            }
            _ => None,
        };
        self.set_fold(&spot, lifted.unwrap_or(folding), folded, now);
    }

    fn set_fold(&mut self, spot: &Spot, folding: Folding, folded: bool, now: SystemTime) {
        if let Spot::Making(..) = spot {
            return;
        }
        let machine = spot.machine();
        if folding == Folding::Machine {
            let (_, _, heads) = self.machine_row(&machine);
            if heads == Heads::Nothing {
                return;
            }
        }
        let header = Spot::Machine(machine.clone());
        let (fold, row) = match folding {
            Folding::Machine => (Fold::Machine(&machine), Some(header)),
            Folding::Project(project) => (Fold::Project(&machine, project), project_of(spot)),
            Folding::Worktree(worktree) => (Fold::Worktree(&machine, worktree), spot.worktree()),
        };
        if !folded {
            self.unfold(fold, now);
            return;
        }
        match self.folds.set(fold, true) {
            FoldSet::Unchanged | FoldSet::SharingLost => return,
            FoldSet::Changed => {}
        }
        match row {
            Some(row) => self.light(row),
            None => self.lit = None,
        }
        self.rebuild(now);
    }

    fn unfold(&mut self, fold: Fold<'_>, now: SystemTime) {
        match self.folds.set(fold, false) {
            FoldSet::Unchanged | FoldSet::SharingLost => {}
            FoldSet::Changed => self.rebuild(now),
        }
    }

    fn key_from(&mut self, key: &KeyEvent, now: Moment, came: Came) -> Asked {
        self.clear_pending_worktree_focus();
        self.notices.clock(now);
        if self.pressed() {
            if key.code == KeyCode::Esc {
                let _ = self.let_go();
            }
            return Asked::Nothing;
        }
        let wait = match came {
            Came::Read => ChordWait::Shown,
            Came::Typed => ChordWait::Until(now.steady + PAUSE),
        };
        match self.modes.mode() {
            Mode::Menu(placed, menu) => match (placed, menu.as_ref()) {
                (Placed::Sidebar, Menu::Waiting(_)) => {
                    self.waiting_sidebar_menu_key(key, now.system, wait)
                }
                (Placed::Afloat, Menu::Waiting(_)) => {
                    if key.kind != KeyEventKind::Repeat && menu::closes(key) {
                        self.end_mode();
                    }
                    Asked::Nothing
                }
                (_, Menu::Interactive(_)) => self.interactive_menu_key(key, now.system),
            },
            Mode::Search(_) => match BareKey::parse(key) {
                Some(bare) => self.search_key(bare, now.system),
                None => Asked::Nothing,
            },
            Mode::Flash(_) => self.flash_key(key, now.system),
            Mode::Pending(Pending::AllKeys(_)) => self.all_keys_key(key, now.system, wait),
            Mode::Pending(Pending::Chord(..)) => {
                let Some((lead, idle)) = self.modes.take_chord() else {
                    unreachable!("matched an active chord mode");
                };
                self.chord_key(lead, idle, key, now.system, wait)
            }
            Mode::Reorder(_) => {
                let Some(bare) = BareKey::parse(key) else {
                    return Asked::Nothing;
                };
                match self.selected_key(bare, now.system) {
                    SelectedKey::Handled(asked) => asked,
                    SelectedKey::Forward => {
                        let Some(idle) = self.unselect() else {
                            unreachable!("matched an active reorder mode");
                        };
                        self.top_key(idle, bare, now.system, wait)
                    }
                }
            }
            Mode::Idle => {
                let Some(bare) = BareKey::parse(key) else {
                    return Asked::Nothing;
                };
                let Some(idle) = self.modes.idle_slot() else {
                    unreachable!("matched idle mode");
                };
                self.top_key(idle, bare, now.system, wait)
            }
        }
    }

    fn waiting_sidebar_menu_key(
        &mut self,
        key: &KeyEvent,
        wall: SystemTime,
        wait: ChordWait,
    ) -> Asked {
        if key.kind == KeyEventKind::Repeat {
            return Asked::Nothing;
        }
        if menu::closes(key) {
            self.end_mode();
            return Asked::Nothing;
        }
        if let Some(bare) = BareKey::parse(key)
            && !matches!(bare.code(), KeyCode::Modifier(_))
        {
            let idle = self.modes.clear_to_idle();
            self.top_key(idle, bare, wall, wait)
        } else {
            Asked::Nothing
        }
    }

    fn interactive_menu_key(&mut self, key: &KeyEvent, wall: SystemTime) -> Asked {
        if key.code == KeyCode::Char(menu::ALL_KEYS)
            && self.modes.open_all_keys_from_sidebar_interactive()
        {
            return Asked::Nothing;
        }
        self.drive_open_interactive(wall, |menu| menu.key(key))
    }

    fn chord_key(
        &mut self,
        lead: Lead,
        idle: IdleSlot,
        key: &KeyEvent,
        wall: SystemTime,
        wait: ChordWait,
    ) -> Asked {
        let Some(bare) = BareKey::parse(key) else {
            return Asked::Nothing;
        };
        match bare.code() {
            KeyCode::Esc => return Asked::Nothing,
            KeyCode::Char(c) if Top::of(c) == Some(Top::Command(Command::Quit)) => {
                return Asked::Nothing;
            }
            _ => {}
        }
        if bare.code() == KeyCode::Char(lead.chord().follow().get()) {
            match lead {
                Lead::Fold => {
                    self.toggle(wall);
                    return Asked::Nothing;
                }
                Lead::Go => {
                    self.end(false);
                    return Asked::Nothing;
                }
                Lead::Close(armed) => {
                    if bare.is_repeat() {
                        return Asked::Nothing;
                    }
                    let Some((lit, context)) = self.lit_closable() else {
                        return Asked::Nothing;
                    };
                    if armed.same(&lit) {
                        let agent = self.agent_for(&context);
                        return self.act_in_menu(&context, lit.action(), agent, Begun::Chord, wall);
                    }
                    self.pend(Pending::Chord(Lead::Close(lit), wait));
                    return Asked::Nothing;
                }
            }
        }
        self.top_key(idle, bare, wall, wait)
    }

    fn top_key(
        &mut self,
        idle: IdleSlot,
        key: BareKey,
        wall: SystemTime,
        wait: ChordWait,
    ) -> Asked {
        self.modes.assert_idle(idle);
        match key.code() {
            KeyCode::Down => self.step(1),
            KeyCode::Up => self.step(-1),
            KeyCode::Home => self.end(false),
            KeyCode::End => self.end(true),
            KeyCode::Left => self.fold(true, wall),
            KeyCode::Right => self.fold(false, wall),
            KeyCode::Enter => return self.enter_lit(wall),
            KeyCode::Esc => return Asked::Nothing,
            KeyCode::Char(c) => match Top::of(c) {
                Some(Top::Move(by)) => self.step(by),
                Some(Top::Last) => self.end(true),
                Some(Top::Chord(SidebarChord::Go)) => self.pend(Pending::Chord(Lead::Go, wait)),
                Some(Top::Chord(SidebarChord::Fold)) => self.pend(Pending::Chord(Lead::Fold, wait)),
                Some(Top::Chord(SidebarChord::Close) | Top::Insert) if key.is_repeat() => {}
                Some(Top::Chord(SidebarChord::Close)) => {
                    if let Some((lit, _)) = self.lit_closable() {
                        self.pend(Pending::Chord(Lead::Close(lit), wait));
                    }
                }
                Some(Top::AllKeys) => self.pend(Pending::AllKeys(AllKeys::default())),
                Some(Top::Flash) => return Asked::Flash,
                Some(Top::Fold(folded)) => self.fold(folded, wall),
                Some(Top::Insert) => return self.go_lit(wall),
                Some(Top::Menu) => return self.open_menu(),
                Some(Top::Command(Command::Search)) => self.open_search(wall),
                Some(Top::Command(Command::Unread)) => self.toggle_unread(wall),
                Some(Top::Command(Command::NeedsYou)) => self.light_needs_you(),
                Some(Top::Command(Command::Reorder)) => self.select(),
                Some(Top::Command(Command::Dismiss)) => self.dismiss_notice(),
                Some(Top::Command(Command::DiffPanel)) => {
                    if let Some((on, worktree)) = self.lit_worktree_target() {
                        return Asked::DiffPanel { on, worktree };
                    }
                }
                Some(Top::Command(Command::OpenFindings)) => {
                    return Asked::OpenFindingsShortcut {
                        fallback: self.lit_worktree_target(),
                    };
                }
                Some(Top::Command(Command::Quit)) => return Asked::Quit,
                Some(Top::Shift(_)) | None => {}
            },
            _ => {}
        }
        Asked::Nothing
    }

    fn due(&self, now: Moment) -> Option<Instant> {
        let shows = match self.modes.mode() {
            Mode::Pending(Pending::Chord(_, ChordWait::Until(shows))) if self.has_keys() => {
                Some(*shows)
            }
            Mode::Idle
            | Mode::Pending(_)
            | Mode::Search(_)
            | Mode::Flash(_)
            | Mode::Reorder(_)
            | Mode::Menu(..) => None,
        };
        if shows.is_some() {
            assert!(
                matches!(self.bottom(), Bottom::Hint | Bottom::Nothing),
                "a paused chord stays hidden while due"
            );
        }
        let shell = self.due.and_then(|at| {
            now.steady
                .checked_add(at.duration_since(now.system).unwrap_or(Duration::ZERO))
        });
        let fades = self.notices.due();
        [shows, shell, fades].into_iter().flatten().min()
    }

    fn all_keys_key(&mut self, key: &KeyEvent, wall: SystemTime, wait: ChordWait) -> Asked {
        let Some(bare) = BareKey::parse(key) else {
            self.end_mode();
            return Asked::Nothing;
        };
        let by = match bare.code() {
            KeyCode::Down | KeyCode::Char('j') => 1,
            KeyCode::Up | KeyCode::Char('k') => -1,
            KeyCode::Esc | KeyCode::Char(menu::ALL_KEYS | QUIT) => {
                self.end_mode();
                return Asked::Nothing;
            }
            _ => {
                let idle = self.modes.clear_to_idle();
                return self.top_key(idle, bare, wall, wait);
            }
        };
        let room = self.bottom_room();
        if let Some(all) = self.modes.all_keys_mut() {
            all.scroll(by, room);
        }
        Asked::Nothing
    }

    fn number_clicked(&mut self, link: PageLink) -> Asked {
        self.unpend();
        Asked::Copy(link)
    }

    fn copied(&mut self, copied: &Copied) {
        self.notify(Level::Info, copied.said(toasts::LINE_MAX));
    }

    fn selected_key(&mut self, key: BareKey, wall: SystemTime) -> SelectedKey {
        match key.code() {
            KeyCode::Down => self.step(1),
            KeyCode::Up => self.step(-1),
            KeyCode::Esc => {
                let _ = self.unselect();
            }
            KeyCode::Char(c) => match Top::of(c) {
                Some(Top::Move(by)) => self.step(by),
                Some(Top::Shift(by)) => return SelectedKey::Handled(self.shift(by, wall)),
                Some(Top::Command(Command::Reorder)) => self.widen(),
                Some(Top::Command(Command::Quit)) => {
                    let _ = self.unselect();
                }
                _ => return SelectedKey::Forward,
            },
            _ => return SelectedKey::Forward,
        }
        SelectedKey::Handled(Asked::Nothing)
    }

    fn select(&mut self) {
        let Some(spot) = self.lit_spot().cloned() else {
            return;
        };
        let Some(movable) = Movable::of(spot) else {
            return;
        };
        let movable = match movable.wider() {
            Some(wider) if self.alone(&movable) => wider,
            _ => movable,
        };
        self.light(movable.spot());
        self.modes.enter(NonMenu::Reorder(movable));
    }

    fn widen(&mut self) {
        let Some(wider) = (match self.modes.mode() {
            Mode::Reorder(held) => held.wider(),
            _ => None,
        }) else {
            let _ = self.unselect();
            return;
        };
        self.light(wider.spot());
        self.modes.widen_reorder(wider);
    }

    fn unselect(&mut self) -> Option<IdleSlot> {
        let idle = self.modes.unselect()?;
        self.settle(None, false);
        Some(idle)
    }

    fn shift(&mut self, by: isize, now: SystemTime) -> Asked {
        let Some((spans, held)) = self.selected() else {
            return Asked::Nothing;
        };
        let to = held
            .start
            .saturating_add_signed(by)
            .min(spans.len() - held.len());
        if to == held.start {
            return Asked::Nothing;
        }
        self.keep(&spans.moved(held, to), now)
    }

    fn selected(&self) -> Option<(Spans, Range<usize>)> {
        let Mode::Reorder(anchor) = self.modes.mode() else {
            return None;
        };
        let spans = self.spans(anchor);
        let rows = spans.rows();
        let index = |at: usize| rows.iter().position(|span| span.contains(&at));
        let (from, to) = (
            index(self.row_of(&anchor.spot())?)?,
            index(self.lit_index()?)?,
        );
        Some((spans, from.min(to)..from.max(to) + 1))
    }

    fn spans(&self, movable: &Movable) -> Spans {
        match movable {
            Movable::Project(machine, _) => {
                let starts = self
                    .rows
                    .iter()
                    .enumerate()
                    .filter_map(|(at, row)| match row {
                        Row::Project {
                            machine: of,
                            project,
                            ..
                        } if of == machine => Some((at, project.id())),
                        _ => None,
                    });
                let starts: Vec<(usize, ProjectId)> = starts.collect();
                let end = |start: usize| {
                    let after = self.rows.iter().enumerate().skip(start + 1);
                    let mut after = after.filter(|(_, row)| match row {
                        Row::Machine { .. } | Row::Project { .. } | Row::Making { .. } => true,
                        Row::Worktree { .. }
                        | Row::View { .. }
                        | Row::Sleeping { .. }
                        | Row::NonTerminal { .. } => false,
                    });
                    after.next().map_or(self.rows.len(), |(at, _)| at)
                };
                let spans = starts
                    .into_iter()
                    .map(|(start, id)| (id, start..end(start)));
                Spans::Projects(machine.clone(), spans.collect())
            }
            Movable::Worktree(machine, held) => {
                let project = Spot::on(machine, Place::Session(held.project.listed().clone()));
                let first = self.row_of(&project).map_or(self.rows.len(), |at| at + 1);
                let rows = self.rows.iter().enumerate().skip(first);
                let rows = rows.take_while(|(_, row)| match row {
                    Row::Worktree { .. }
                    | Row::View { .. }
                    | Row::Sleeping { .. }
                    | Row::NonTerminal { .. } => true,
                    Row::Machine { .. } | Row::Project { .. } | Row::Making { .. } => false,
                });
                let rows: Vec<(usize, &Row)> = rows.collect();
                let end = rows.last().map_or(first, |(at, _)| at + 1);
                let starts: Vec<(usize, WorktreeId)> = rows
                    .iter()
                    .filter_map(|(at, row)| match row {
                        Row::Worktree { place, .. } => Some((*at, place.worktree)),
                        _ => None,
                    })
                    .collect();
                let ends = starts.iter().skip(1).map(|(at, _)| *at).chain([end]);
                let spans = starts
                    .iter()
                    .zip(ends)
                    .map(|((start, id), end)| (*id, *start..end));
                Spans::Worktrees(machine.clone(), held.project.clone(), spans.collect())
            }
            Movable::View(machine, held) => {
                let worktree = held.worktree();
                let rows = self.rows.iter().enumerate();
                let rows = rows.filter_map(|(at, row)| match row {
                    Row::View {
                        machine: of,
                        place,
                        view_id,
                        ..
                    } if of == machine && place.worktree.same(worktree) => {
                        Some((*view_id, at..at + 1))
                    }
                    Row::Sleeping {
                        machine: of, place, ..
                    } if of == machine && place.worktree.same(worktree) => {
                        Some((place.view, at..at + 1))
                    }
                    Row::NonTerminal {
                        machine: of, place, ..
                    } if of == machine && place.worktree.same(worktree) => {
                        Some((place.view, at..at + 1))
                    }
                    _ => None,
                });
                let spans: Vec<(ViewId, Range<usize>)> = rows.collect();
                assert!(
                    spans
                        .windows(2)
                        .all(|pair| pair[0].1.end == pair[1].1.start),
                    "a worktree's views are listed together"
                );
                Spans::Views(machine.clone(), worktree.clone(), spans)
            }
        }
    }

    fn keep(&mut self, spans: &Spans, now: SystemTime) -> Asked {
        let (on, order) = match spans {
            Spans::Projects(machine, spans) => {
                let kept = self.shelves.iter().find(|it| it.machine == *machine);
                let seen = kept.map_or_else(Vec::new, Shelf::order);
                let listed: Vec<ProjectId> = spans.iter().map(|(id, _)| *id).collect();
                let wanted = wanted(&seen, &listed);
                if wanted == seen {
                    return Asked::Nothing;
                }
                (machine.clone(), Reorder::Projects { seen, wanted })
            }
            Spans::Worktrees(machine, project, spans) => {
                let mut known = shelf(&self.shelves, machine).iter();
                let Some(known) = known.find(|known| known.project.id() == project.id()) else {
                    let name = project.listed().name();
                    self.notify(
                        Level::Error,
                        format!("{name} is no longer listed: nothing moved"),
                    );
                    return Asked::Nothing;
                };
                let listed: Vec<WorktreeId> = spans.iter().map(|(id, _)| *id).collect();
                let seen = known.order();
                let wanted = wanted(&seen, &listed);
                if wanted == seen {
                    return Asked::Nothing;
                }
                let project = project.id();
                (
                    machine.clone(),
                    Reorder::Worktrees {
                        project,
                        seen,
                        wanted,
                    },
                )
            }
            Spans::Views(machine, worktree, spans) => {
                let known = shelf(&self.shelves, machine).iter();
                let known = known.flat_map(Known::worktrees);
                let mut known = known.filter(|known| known.place.worktree == worktree.worktree);
                let Some(known) = known.next() else {
                    self.notify(
                        Level::Error,
                        "that worktree is no longer listed: nothing moved".to_owned(),
                    );
                    return Asked::Nothing;
                };
                let listed: Vec<ViewId> = spans.iter().map(|(id, _)| *id).collect();
                let seen: Vec<ViewId> = known.view_ids().collect();
                let wanted = wanted(&seen, &listed);
                if wanted == seen {
                    return Asked::Nothing;
                }
                (
                    machine.clone(),
                    Reorder::Views {
                        worktree: worktree.worktree,
                        seen,
                        wanted,
                    },
                )
            }
        };
        let (seen, wanted) = (order.seen(), order.wanted());
        assert_ne!(seen, wanted, "a move changes the order");
        let on_its_way = self.unheard.iter().filter(|unheard| unheard.on == on);
        if on_its_way
            .map(|unheard| unheard.wait.asked())
            .sum::<usize>()
            >= MOVES_MAX
        {
            self.notify(
                Level::Error,
                format!("not moved: luned has not answered the last {MOVES_MAX} moves"),
            );
            return Asked::Nothing;
        }
        let at = self
            .unheard
            .iter()
            .position(|it| it.on == on && it.shown.of() == wanted.of());
        let kept = self.shelves.iter_mut().find(|shelf| shelf.machine == on);
        kept.expect("the machine moved on is shelved")
            .reorder(&wanted);
        let ticket = if let Some(at) = at {
            let unheard = &mut self.unheard[at];
            assert_eq!(unheard.shown, seen, "the rows show the last order asked");
            unheard.shown = wanted;
            unheard.wait = unheard.wait.again();
            unheard.ticket
        } else {
            let wait = Wait::Answers {
                asked: NonZeroUsize::MIN,
                landed: None,
            };
            let ticket = self.ticket();
            self.unheard.push(Unheard {
                ticket,
                on: on.clone(),
                shown: wanted,
                wait,
            });
            ticket
        };
        self.rebuild(now);
        Asked::Move { on, order, ticket }
    }

    fn landed(&self, spans: &[Range<usize>]) -> Vec<usize> {
        let start = spans.iter().map(|span| span.start).min().unwrap_or(0);
        let end = spans.iter().map(|span| span.end).max().unwrap_or(0);
        let moved = spans.iter().flat_map(Clone::clone);
        (0..start)
            .chain(moved)
            .chain(end..self.rows.len())
            .collect()
    }

    fn landing(
        &self,
        movable: &Movable,
        line: u16,
        over: bool,
        top: usize,
    ) -> Option<(Spans, Range<usize>)> {
        let at = self.row_of(&movable.spot())?;
        let spans = self.spans(movable);
        let rows = spans.rows();
        let from = rows.iter().position(|span| span.contains(&at))?;
        let lifted = rows[from].clone();
        assert_eq!(at, lifted.start, "the grabbed row starts its span");
        if !over {
            return Some((spans, lifted));
        }
        let lines = |span: Range<usize>| self.rows.span_lines(span);
        let pointer = (top + usize::from(line)) as isize - HEADER as isize;
        let mut above = rows[0].start.checked_sub(1);
        let mut end = self.rows.line_of(rows[0].start);
        let mut firsts = Vec::with_capacity(rows.len());
        for (index, span) in rows.iter().enumerate() {
            if index != from {
                firsts.push(end + self.rows.gap_below(lifted.start, above));
                end += self.rows.height_below(span.start, above) + lines(span.start + 1..span.end);
                above = Some(span.end - 1);
            }
        }
        firsts.push(end + self.rows.gap_below(lifted.start, above));
        assert_eq!(
            firsts.len(),
            rows.len(),
            "the lifted span lands in one of its slots"
        );
        let distance = |slot: &usize| {
            (
                (firsts[*slot] as isize - pointer).unsigned_abs(),
                *slot != from,
            )
        };
        let to = (0..firsts.len()).min_by_key(distance).unwrap_or(from);
        Some((spans.moved(from..from + 1, to), lifted))
    }

    fn lifting(&self, at: usize) -> Option<Movable> {
        let movable = Movable::of(self.rows[at].spot())?;
        (!self.alone(&movable)).then_some(movable)
    }

    fn alone(&self, movable: &Movable) -> bool {
        matches!(movable, Movable::View(..)) && self.spans(movable).len() < 2
    }

    fn lit_closable(&self) -> Option<(Closable, Context)> {
        let Some(Lit::On(spot) | Lit::AwaitingWorktree { spot, .. }) = &self.lit else {
            return None;
        };
        let context = self.row_context();
        let closable = Closable::of(spot.clone(), context.focus())?;
        Some((closable, context))
    }

    fn open_menu(&mut self) -> Asked {
        let context = self.row_context();
        self.open_menu_for(context);
        Asked::Nothing
    }

    fn open_menu_for(&mut self, context: Context) {
        let agent = self.agent_for(&context);
        let _ = self.modes.open_fresh(Placed::Sidebar, |number| {
            InteractiveMenu::new(number, context, agent)
        });
    }

    fn keep_agent(&mut self, harness: agents::Harness) {
        if let Err(why) = self.agent.keep(harness) {
            let name = agents::name(harness);
            self.notify(Level::Error, format!("agent: {name} was not kept: {why}"));
        }
    }

    fn agent_for(&self, context: &Context) -> agents::Picked {
        match self.harness_in(context) {
            Some(harness) => agents::Picked::ByView(harness),
            None => agents::Picked::ByYou(self.agent.harness()),
        }
    }

    fn harness_in(&self, context: &Context) -> Option<agents::Harness> {
        let Focus::View { worktree, view, .. } = context.focus() else {
            return None;
        };
        let machine = context.machine();
        let seen = self.seen(machine)?;
        let shown = self.terminal_of(machine, worktree.place.project.listed(), view.key)?;
        seen.seated()
            .get(&shown.key)
            .and_then(|agent| agents::of(agent))
    }

    fn row_context(&self) -> Context {
        let context = self.lit_spot().cloned().and_then(|spot| {
            self.row_of(&spot)?;
            match spot {
                Spot::Machine(machine) | Spot::Making(machine, _) => {
                    Some(Context::of_machine(machine, Origin::Sidebar))
                }
                Spot::Local(place) => self.context_at(&Machine::Local, place, Origin::Sidebar),
                Spot::Remote(destination, place) => {
                    self.context_at(&Machine::Remote(destination), place, Origin::Sidebar)
                }
            }
        });
        context.unwrap_or_else(|| Context::of_machine(Machine::Local, Origin::Sidebar))
    }

    fn view_context(&self) -> Context {
        self.here_place()
            .and_then(|place| self.context_at(self.on(), Place::View(place), Origin::Views))
            .unwrap_or_else(|| self.worktree_context())
    }

    pub(crate) fn sleeping_context(&self, view: ViewId) -> Context {
        self.here_worktree()
            .and_then(|worktree| {
                self.context_at(
                    self.on(),
                    Place::Sleeping(SleepingPlace { worktree, view }),
                    Origin::Views,
                )
            })
            .unwrap_or_else(|| self.worktree_context())
    }

    fn worktree_context(&self) -> Context {
        self.here_worktree()
            .and_then(|place| self.context_at(self.on(), Place::Worktree(place), Origin::Views))
            .unwrap_or_else(|| Context::of_machine(self.on().clone(), Origin::Views))
    }

    fn home_context(&self, on: &Machine, project: ProjectId) -> Context {
        let target = shelf(&self.shelves, on)
            .iter()
            .find(|it| it.project.id() == project)
            .map(|known| ProjectTarget {
                project: known.project.clone(),
                dir: known.dir.clone(),
            });
        match target {
            Some(target) => Context::of_project(on.clone(), target, Origin::Views),
            None => Context::of_machine(on.clone(), Origin::Views),
        }
    }

    fn context_at(&self, machine: &Machine, place: Place, origin: Origin) -> Option<Context> {
        match place {
            Place::Session(session) => {
                let project = self.project_target_of(machine, &session)?;
                Some(Context::of_project(machine.clone(), project, origin))
            }
            Place::Worktree(place) => {
                let project = self.project_target_of(machine, place.project.listed())?;
                let worktree = self.worktree_row_of(machine, &place)?;
                let watched = self.watched_pr_of(machine, &worktree);
                Some(
                    Context::of_worktree(machine.clone(), project.dir, worktree, origin)
                        .with_watched_pr(watched),
                )
            }
            Place::View(place) => {
                let project = self.project_target_of(machine, place.listed())?;
                let worktree = self.worktree_row_of(machine, &place.worktree)?;
                let watched = self.watched_pr_of(machine, &worktree);
                let view = self.view_row_of(machine, &place);
                Some(
                    Context::of_view(machine.clone(), project.dir, worktree, view, origin)
                        .with_watched_pr(watched),
                )
            }
            Place::Sleeping(place) => {
                let project = self.project_target_of(machine, place.worktree.project.listed())?;
                let worktree = self.worktree_row_of(machine, &place.worktree)?;
                let watched = self.watched_pr_of(machine, &worktree);
                Some(
                    Context::of_sleeping(
                        machine.clone(),
                        project.dir,
                        worktree,
                        place.view,
                        origin,
                    )
                    .with_watched_pr(watched),
                )
            }
            Place::NonTerminal(place) => {
                let project = self.project_target_of(machine, place.worktree.project.listed())?;
                let worktree = self.worktree_row_of(machine, &place.worktree)?;
                let watched = self.watched_pr_of(machine, &worktree);
                Some(
                    Context::of_non_terminal(
                        machine.clone(),
                        project.dir,
                        worktree,
                        place.view,
                        place.kind,
                        origin,
                    )
                    .with_watched_pr(watched),
                )
            }
        }
    }

    fn view_row_of(&self, machine: &Machine, place: &ViewPlace) -> ViewRow {
        let (session, key) = (place.listed(), place.view.key());
        let seen = self.seen(machine);
        let has_agent = seen
            .as_ref()
            .is_some_and(|seen| seen.seated().contains_key(&key));
        let folder_of = |dir: Dir| {
            let (branch, repository) = git_in(seen.as_ref(), &dir);
            let pull_request = seen
                .as_ref()
                .and_then(|seen| pull_requests(seen.pull_requests).remove(dir.as_str()));
            let issue = seen
                .as_ref()
                .and_then(|seen| issues(seen.issues).remove(dir.as_str()));
            Box::new(Folder {
                dir,
                branch,
                repository,
                pull_request,
                issue,
            })
        };
        let ran = self.ran_in(machine, session, key);
        let shelved = self
            .terminal_of(machine, session, key)
            .map(|shown| ShelvedTerminal {
                id: shown.id,
                folder: folder_of(shown.cwd.clone()),
                has_agent,
            });
        ViewRow { key, ran, shelved }
    }

    fn project_target_of(&self, machine: &Machine, listed: &Listed) -> Option<ProjectTarget> {
        let mut known = shelf(&self.shelves, machine).iter();
        let known = known.find(|it| it.project.id() == listed.project())?;
        let (project, dir) = (known.project.clone(), known.dir.clone());
        Some(ProjectTarget { project, dir })
    }

    fn worktree_row_of(&self, machine: &Machine, place: &WorktreePlace) -> Option<WorktreeRow> {
        let machine_shelf = self
            .shelves
            .iter()
            .find(|entry| entry.machine == *machine)?;
        let known = machine_shelf
            .projects()
            .iter()
            .find(|it| it.project.id() == place.project.id())?;
        let worktree = known
            .worktrees()
            .iter()
            .find(|worktree| worktree.place.same(place))?;
        assert_eq!(
            worktree.place.project.id(),
            place.project.id(),
            "matched worktree belongs to the requested project"
        );
        assert_eq!(
            worktree.place.worktree, place.worktree,
            "matched worktree keeps the requested id"
        );
        let (name, folder) = (worktree.name.as_str().to_owned(), worktree.folder.clone());
        let seen = self.seen(machine);
        let (branch, repository) = git_in(seen.as_ref(), &folder);
        let pull_request = seen
            .as_ref()
            .and_then(|seen| pull_requests(seen.pull_requests).remove(folder.as_str()));
        let issue = seen
            .as_ref()
            .and_then(|seen| issues(seen.issues).remove(folder.as_str()));
        let arranged = arranged_for_worktree(machine_shelf, self.seat.as_ref(), machine, worktree);
        Some(WorktreeRow {
            place: worktree.place.clone(),
            name,
            folder,
            branch,
            repository,
            pull_request,
            issue,
            arranged,
            flow: worktree.flow.clone(),
        })
    }

    #[must_use]
    pub fn pull_request_for(
        &self,
        machine: &Machine,
        dir: &Dir,
    ) -> Option<lune_protocol::github::PullPage> {
        self.seen(machine).and_then(|seen| {
            seen.pull_requests
                .iter()
                .take(lune_protocol::github::PULL_REQUESTS_MAX)
                .filter(|pr| pr.dir == dir.as_str())
                .find_map(PullRequest::of_api)
                .map(|pr| pr.page)
        })
    }

    fn ran_in(&self, machine: &Machine, session: &Listed, key: TerminalKey) -> Ran {
        self.terminal_of(machine, session, key)
            .map_or(Ran::Unhooked, |shown| ran(&shown.told))
    }

    fn reran(&mut self) {
        let Some(Menu::Interactive(menu)) = self.open() else {
            return;
        };
        let Focus::View { worktree, view, .. } = menu.context().focus() else {
            return;
        };
        let ran = self.ran_in(
            menu.context().machine(),
            worktree.place.project.listed(),
            view.key,
        );
        if let Some(Menu::Interactive(menu)) = self.open_mut() {
            menu.reran(ran);
        }
    }

    fn float_menu(&mut self, context: Context) {
        self.clear_pending_worktree_focus();
        let agent = self.agent_for(&context);
        let _ = self.let_go();
        let _ = self.modes.open_fresh(Placed::Afloat, |number| {
            InteractiveMenu::new(number, context, agent)
        });
    }

    fn act_in_menu(
        &mut self,
        context: &Context,
        action: Action,
        agent: agents::Picked,
        begun: Begun,
        wall: SystemTime,
    ) -> Asked {
        let origin = context.origin();
        if Command::of(action) == Some(Command::Quit) {
            self.end_mode();
            Asked::Quit
        } else {
            let slot = self.modes.clear_for_menu(Placed::of(origin));
            let number = self.modes.next_menu();
            let did = Menu::acting(number, context, action, agent, begun);
            if origin == Origin::Views {
                let _ = self.let_go();
            }
            self.apply_open_menu(slot, did, wall)
        }
    }

    fn chained(&mut self, done: Done, origin: Origin) -> Asked {
        self.menu_closed(Taken::Open(Placed::of(origin)), done)
    }

    fn paste(&mut self, text: &str, wall: SystemTime) -> Asked {
        self.clear_pending_worktree_focus();
        if let Some(Menu::Interactive(menu)) = self.open_mut()
            && menu.paste(text)
        {
            return Asked::Nothing;
        }
        let context = match self.open() {
            Some(menu) => menu.context().clone(),
            None => self.row_context(),
        };
        let Some(work) = Work::parse_in(
            text,
            WorkFrom {
                file: context.cwd().cloned(),
                linear: context.link_dir(),
            },
        ) else {
            if let Some(page) = lune_protocol::linear::LinearIssuePage::parse_link(text) {
                self.notify(
                    Level::Warn,
                    format!("{page}: select a project or worktree first"),
                );
            }
            return Asked::Nothing;
        };
        let menu_afloat = self.modes.is_afloat();
        let was_flash = self.modes.flash().is_some();
        if let Some(notice) = self.on_its_way(&work) {
            self.end_mode();
            self.notify(Level::Info, notice);
            return self.shown_making_of(&work);
        }
        let checked_out = match &work {
            Work::Link(link) => self.checked_out_worktree(link, Some(context.machine())),
            Work::Linear(_) | Work::File(_) => None,
        };
        if let Some((on, place)) = checked_out {
            self.end_mode();
            return self.go_to(on, Place::Worktree(place), wall);
        }
        let placed = if menu_afloat {
            Placed::Afloat
        } else {
            Placed::Sidebar
        };
        let harness = self.agent.harness();
        let _ = self.modes.open_fresh(placed, |number| {
            InteractiveMenu::pull(number, context, work, harness)
        });
        if was_flash {
            Asked::Take
        } else {
            Asked::Nothing
        }
    }

    fn checked_out_worktree(
        &self,
        link: &Link,
        preferred: Option<&Machine>,
    ) -> Option<(Machine, WorktreePlace)> {
        let host = self.host.as_ref()?;
        let reached = machines(host, &self.shelves).each();
        let reached = reached.filter_map(|(machine, seen)| Some((machine, seen.ok()?)));
        let reached: Vec<_> = reached.collect();
        let first = reached
            .iter()
            .filter(|(machine, _)| Some(machine) == preferred);
        let rest = reached
            .iter()
            .filter(|(machine, _)| Some(machine) != preferred);
        for (machine, seen) in first.chain(rest) {
            let pulls = pull_requests(seen.pull_requests);
            let checks_out = |worktree: &&KnownWorktree| {
                let checked_out = pull_request_link(&pulls, worktree.folder.as_str());
                checked_out.is_some_and(|it| it.is(link))
            };
            let worktrees = seen.projects.iter().flat_map(Known::worktrees);
            let mut found = worktrees.filter(checks_out);
            let Some(worktree) = found.next() else {
                continue;
            };
            if found.next().is_some() {
                return None;
            }
            return Some((machine.clone(), worktree.place.clone()));
        }
        None
    }

    fn pull_in_menu(&mut self, context: Context, work: Work, pulls: Pulls) -> Asked {
        let origin = context.origin();
        if let Some(notice) = self.on_its_way(&work) {
            if origin == Origin::Views {
                self.end_mode();
            }
            self.notify(Level::Info, notice);
            return self.shown_making_of(&work);
        }
        self.end_mode();
        let number = self.modes.next_menu();
        let pulling = MakingMenu::start_pull(number, context, work, pulls);
        if origin == Origin::Views {
            let _ = self.let_go();
        }
        self.begin_making(pulling)
    }

    fn start_pull(&mut self, taken: Taken, on: Machine, target: PullTarget, pulls: Pulls) -> Asked {
        let placed = match taken {
            Taken::Open(placed) => placed,
            Taken::Kept => Placed::Sidebar,
        };
        let origin = match placed {
            Placed::Sidebar => Origin::Sidebar,
            Placed::Afloat => Origin::Views,
        };
        let context = Context::of_machine(on, origin);
        let pulling = match target {
            PullTarget::Work(work) => {
                if let Some(notice) = self.on_its_way(&work) {
                    self.notify(Level::Info, notice);
                    return self.shown_making_of(&work);
                }
                let number = self.modes.next_menu();
                MakingMenu::start_pull(number, context, work, pulls)
            }
            PullTarget::Issue { dir, number: issue } => {
                if let Some(notice) = self.resolving_on_its_way(&dir, issue) {
                    self.notify(Level::Info, notice);
                    return self.shown_on_its_way(|it| it.resolving() == Some((&dir, issue)));
                }
                let number = self.modes.next_menu();
                MakingMenu::start_resolve_issue(number, context, dir, issue, pulls)
            }
        };
        if origin == Origin::Views {
            let _ = self.let_go();
        }
        self.begin_making(pulling)
    }

    fn begin_making(&mut self, pulling: Pulling) -> Asked {
        let number = pulling.number();
        let on = pulling.context().machine().clone();
        if self.making.len() == MAKINGS_MAX {
            let of = pulling.of();
            self.notify(
                Level::Warn,
                format!(
                    "menu: {MAKINGS_MAX} worktrees are being made; paste {of} again once one is"
                ),
            );
            return Asked::Nothing;
        }
        let making = Making::new(on.clone(), pulling.of().to_owned());
        let (menu, first) = pulling.into_parts();
        if let Some(MakingHere::Unmade(at, _)) = &self.making_here
            && *at == number
        {
            self.making_here = Some(MakingHere::Making(number));
        }
        let then = match self.making_first(on, first) {
            Ok(then) => then,
            Err(why) => {
                self.fail_in_view_of(number, making, why);
                return Asked::ShowMaking {
                    menu: number,
                    focus: MakingFocus::TakeRight,
                };
            }
        };
        let replaced = self.making.insert(number, ActiveMaking { making, menu });
        assert!(replaced.is_none(), "a menu makes one worktree at a time");
        assert!(
            self.making.len() <= MAKINGS_MAX,
            "a bounded number are made at once"
        );
        Asked::Making { menu: number, then }
    }

    fn making_first(&self, on: Machine, first: PullWants) -> Result<MakingFirst, String> {
        match first {
            PullWants::Pull(work, wanted) => match self.worked(&on) {
                Ok(worked) => {
                    let others = self.others(&on);
                    Ok(MakingFirst::Pull(Asking {
                        on,
                        work,
                        wanted,
                        worked,
                        others,
                    }))
                }
                Err(why) => Err(format!("menu: {work}: {why}")),
            },
            PullWants::ResolveIssue { dir, number } => {
                Ok(MakingFirst::ResolveIssue { on, dir, number })
            }
        }
    }

    fn making_pulled(
        &mut self,
        menu: MenuId,
        mut making: Making,
        did: PulledDid,
        room: Room,
    ) -> Asked {
        let shown = self.making_here() == Some(menu);
        match did {
            PulledDid::Closed(Done::Wrong(why)) => {
                self.fail_making_entry(menu, making, why);
                Asked::Nothing
            }
            PulledDid::Ask(asks) => {
                let floats = shown && self.modes.is_idle() && room == Room::Free;
                match asks.wrong().map(str::to_owned) {
                    Some(wrong) if floats => {
                        self.making_here = Some(MakingHere::Unmade(menu, making.fail(wrong)));
                        let opened = self.modes.open_when_idle(Placed::Afloat, *asks);
                        assert!(opened, "a floating pull choice opens when idle");
                        Asked::Nothing
                    }
                    Some(_) | None => {
                        let why = asks.left().unwrap_or_else(|| MAKING_ASKS.to_owned());
                        self.fail_making_entry(menu, making, why);
                        Asked::Nothing
                    }
                }
            }
            PulledDid::Opening(opening_menu, wants) => {
                assert_eq!(opening_menu.number(), menu, "a making's menu stays its own");
                let opening = match &wants {
                    MakingWants::Make { agent: None, .. } => OPENING,
                    MakingWants::Make { agent: Some(_), .. } => OPENING_AGENT,
                    MakingWants::MakeAndStartFlow { .. } => OPENING_FLOW,
                };
                making.opens(opening);
                let on = opening_menu.context().machine().clone();
                let replaced = self.making.insert(
                    menu,
                    ActiveMaking {
                        making,
                        menu: *opening_menu,
                    },
                );
                assert!(replaced.is_none(), "a menu makes one worktree at a time");
                Self::making_wants(menu, on, wants)
            }
            PulledDid::Closed(Done::Go(on, place)) if shown => {
                self.clear_making_here(menu);
                Asked::Go { on, place }
            }
            PulledDid::Closed(done) => {
                self.clear_making_here(menu);
                self.menu_closed(Taken::Kept, done)
            }
        }
    }

    fn fail_making_entry(&mut self, menu: MenuId, making: Making, why: String) {
        if self.making_here() == Some(menu) {
            self.fail_in_view_of(menu, making, why);
        } else {
            self.notify(Level::Error, why);
        }
    }

    fn fail_in_view_of(&mut self, menu: MenuId, making: Making, why: String) {
        self.notify(Level::Error, why.clone());
        let why = match why.strip_prefix(SAID_BY_MENU) {
            Some(said) => said.to_owned(),
            None => why,
        };
        self.making_here = Some(MakingHere::Unmade(menu, making.fail(why)));
    }

    fn clear_making_here(&mut self, menu: MenuId) {
        if matches!(self.making_here, Some(MakingHere::Making(here)) if here == menu) {
            self.making_here = None;
        }
    }

    fn unmade(&mut self, menu: MenuId, why: String) {
        if let Some(active) = self.making.remove(&menu) {
            self.fail_making_entry(menu, active.making, why);
        } else {
            self.notify(Level::Error, why);
        }
    }

    fn shown_making(&mut self, shown: Option<MenuId>) -> bool {
        if self.making_here() == shown {
            return false;
        }
        self.making_here = shown.map(|menu| {
            assert!(
                self.making.contains_key(&menu),
                "lune shows only a making there is"
            );
            MakingHere::Making(menu)
        });
        true
    }

    fn told_doing(&mut self, menu: MenuId, told: Progress) -> bool {
        self.making
            .get_mut(&menu)
            .is_some_and(|active| active.making.told(told))
    }

    fn place_making(&mut self) {
        let searching = matches!(self.modes.mode(), Mode::Search(_));
        self.rows.retain(|row| !matches!(row, Row::Making { .. }));
        let unmade = match &self.making_here {
            Some(MakingHere::Unmade(menu, unmade)) => {
                assert!(
                    !self.making.contains_key(menu),
                    "a making goes on or is unmade, not both"
                );
                Some((*menu, Shown::Unmade(unmade)))
            }
            Some(MakingHere::Making(_)) | None => None,
        };
        let going = self
            .making
            .iter()
            .map(|(menu, active)| (*menu, Shown::Going(&active.making)));
        let mut makings: Vec<(MenuId, Machine, Row)> = going
            .chain(unmade)
            .map(|(menu, shown)| {
                let row = Row::Making {
                    machine: shown.on().clone(),
                    menu,
                    of: shown.of().to_owned(),
                    failed: matches!(shown, Shown::Unmade(_)),
                    here: self.making_here() == Some(menu),
                };
                (menu, shown.on().clone(), row)
            })
            .collect();
        makings.sort_by_key(|(menu, ..)| *menu);
        let made = makings.len();
        assert!(made <= MAKINGS_MAX + 1, "a bounded number are made at once");
        if !searching {
            for (_, on, row) in makings {
                if self.rows.len() >= ROWS_MAX {
                    break;
                }
                let below = self
                    .rows
                    .iter()
                    .position(|row| matches!(row, Row::Machine { machine, .. } if *machine == on));
                let at = below.map_or(self.rows.len(), |below| {
                    let next = self.rows[below + 1..]
                        .iter()
                        .position(|row| matches!(row, Row::Machine { .. }));
                    next.map_or(self.rows.len(), |next| below + 1 + next)
                });
                self.rows.insert(at, row);
            }
        }
        let shown = self.making_here().and_then(|menu| {
            let on = self.shown_making_on(menu)?;
            let spot = Spot::Making(on.clone(), menu);
            self.row_of(&spot).map(|_| spot)
        });
        match shown {
            Some(spot) => self.here_row = Some(spot),
            None if matches!(self.here_row, Some(Spot::Making(..))) => self.here_row = None,
            None => {}
        }
        let lit_gone = self.lit.as_ref().is_some_and(|lit| {
            matches!(lit.spot(), Spot::Making(..)) && self.row_of(lit.spot()).is_none()
        });
        if lit_gone {
            self.lit = self.here_row.clone().map(Lit::On);
        }
        let rowed = self
            .rows
            .iter()
            .filter(|row| matches!(row, Row::Making { .. }));
        let rowed = rowed.count();
        assert!(rowed <= made, "a making has one row at most");
        if !searching && self.rows.len() < ROWS_MAX {
            assert_eq!(rowed, made, "each making has its row");
        }
        if let Some(Spot::Making(_, menu)) = &self.here_row {
            assert_eq!(
                self.making_here(),
                Some(*menu),
                "the making row lune is on is the making it shows"
            );
        }
    }

    fn shown_making_on(&self, menu: MenuId) -> Option<&Machine> {
        match &self.making_here {
            Some(MakingHere::Unmade(at, unmade)) if *at == menu => Some(unmade.on()),
            Some(MakingHere::Unmade(..) | MakingHere::Making(_)) | None => {
                self.making.get(&menu).map(|active| active.making.on())
            }
        }
    }

    fn making_here(&self) -> Option<MenuId> {
        self.making_here.as_ref().map(MakingHere::menu)
    }

    fn on_its_way(&self, work: &Work) -> Option<String> {
        self.making
            .values()
            .filter_map(|active| active.menu.making())
            .any(|making| making == work)
            .then(|| format!("{} is on its way", work.tab()))
    }

    fn resolving_on_its_way(&self, dir: &Dir, number: github::IssueNumber) -> Option<String> {
        self.making
            .values()
            .filter_map(|active| active.menu.resolving())
            .any(|(at, issue)| at == dir && issue == number)
            .then(|| format!("{number} is on its way"))
    }

    fn shown_on_its_way(&self, is: impl Fn(&MakingMenu) -> bool) -> Asked {
        self.making
            .values()
            .map(|active| &active.menu)
            .find(|menu| is(menu))
            .map_or(Asked::Nothing, |menu| Asked::ShowMaking {
                menu: menu.number(),
                focus: MakingFocus::TakeRight,
            })
    }

    fn shown_making_of(&self, work: &Work) -> Asked {
        self.shown_on_its_way(|it| it.making() == Some(work))
    }

    fn chose(&mut self, menu: MenuId, choice: Choice, now: Moment) -> Asked {
        if self.open().is_none_or(|open| open.number() != menu) {
            return Asked::Nothing;
        }
        match choice {
            Choice::Key(key) => self.key_from(&key, now, Came::Typed),
            Choice::Skill(name) => self.pick(&name, now.system),
        }
    }

    fn keys_clicked(&mut self, keyed: Keyed, key: &KeyEvent, now: Moment) -> Asked {
        let there = match self.bottom() {
            Bottom::Hint | Bottom::Keys(..) | Bottom::AllKeys(_) => Some(Keyed::Legend),
            Bottom::Search(_) => Some(Keyed::Search),
            Bottom::Flash(_) => Some(Keyed::Flash),
            Bottom::Menu(_) | Bottom::Nothing => None,
        };
        if !self.has_keys() || there != Some(keyed) {
            return Asked::Nothing;
        }
        self.key_from(key, now, Came::Read)
    }

    fn pick(&mut self, name: &Name, wall: SystemTime) -> Asked {
        self.unpend();
        self.drive_open_interactive(wall, |menu| menu.pick(name))
    }

    fn scroll_menu(&mut self, menu: MenuId, by: isize) -> bool {
        if let Some(Menu::Interactive(open)) = self.open_mut().filter(|open| open.number() == menu)
        {
            open.scroll(by);
            return true;
        }
        false
    }

    fn has_keys(&self) -> bool {
        self.keys == Keys::Sidebar && !self.modes.is_afloat()
    }

    fn seen(&self, machine: &Machine) -> Option<Seen<'_>> {
        let machines = machines(self.host.as_ref()?, &self.shelves);
        match machine {
            Machine::Local => Some(machines.here),
            Machine::Remote(destination) => machines
                .others
                .into_iter()
                .find(|(other, _)| other == destination)?
                .1
                .ok(),
        }
    }

    fn watched_pr_of(&self, machine: &Machine, worktree: &WorktreeRow) -> Option<GitHubPullPage> {
        let seen = self.seen(machine)?;
        let watched: Vec<WatchedReviewRow> = seen
            .watched_reviews
            .iter()
            .filter_map(|raw| WatchedReviewRow::of_api(raw).ok())
            .collect();
        find_watched_review(&watched, worktree.pull_request.as_ref(), &worktree.folder)
            .map(|row| row.pr.clone())
    }

    fn watched_reviews_ready(&self) -> Vec<(Machine, Option<WorktreeId>, WatchedReviewRow)> {
        let Some(host) = self.host.as_ref() else {
            return Vec::new();
        };
        let mut out = Vec::new();
        for (machine, heard) in machines(host, &self.shelves).each() {
            let Ok(heard) = heard else {
                continue;
            };
            let pulls = ParsedPullRequests::of_api(heard.pull_requests).by_dir;
            for raw in heard.watched_reviews {
                let Ok(row) = WatchedReviewRow::of_api(raw) else {
                    continue;
                };
                if row.ready_step().is_none() {
                    continue;
                }
                let matched_worktree = heard.projects.iter().find_map(|known| {
                    known.worktrees().iter().find_map(|wt| {
                        let matched = match pulls.get(wt.folder.as_str()) {
                            Some(pr) => pr.page.url() == row.pr.url(),
                            None => row.worktree_dir.as_ref() == Some(&wt.folder),
                        };
                        matched.then_some(wt.place.worktree)
                    })
                });
                out.push((machine.clone(), matched_worktree, row));
            }
        }
        out
    }

    fn terminal_of(
        &self,
        machine: &Machine,
        listed: &Listed,
        key: TerminalKey,
    ) -> Option<&FoundTerminal> {
        let mut known = shelf(&self.shelves, machine).iter();
        known
            .find(|known| known.project.id() == listed.project())?
            .terminal(key)
    }

    fn apply_open_menu(&mut self, slot: OpenSlot, did: InteractiveDid, wall: SystemTime) -> Asked {
        match did {
            InteractiveDid::Plan(planning) => {
                let plan = self.plan(planning.machine(), planning.session(), planning.scope());
                match planning.planned(plan) {
                    PlannedDid::Ask(menu) => {
                        self.modes.place_in_slot(slot, *menu);
                        Asked::Nothing
                    }
                    PlannedDid::Closed(done) => self.menu_closed(slot.taken(), done),
                }
            }
            InteractiveDid::CheckCloned { menu, project } => {
                let on = menu.context().machine().clone();
                let mut known = shelf(&self.shelves, &on).iter();
                let known = known.find(|it| it.project.id() == project);
                if let Some(refused) = known.and_then(Known::refuses_new_worktree) {
                    self.notify(Level::Error, format!("menu: {refused}"));
                } else {
                    self.modes.place_in_slot(slot, menu);
                }
                Asked::Nothing
            }
            InteractiveDid::Interactive(menu, wants) => {
                let (number, on) = (menu.number(), menu.context().machine().clone());
                self.modes.place_in_slot(slot, menu);
                self.interactive_wants(number, on, wants)
            }
            InteractiveDid::Waiting(menu, wants) => {
                let (number, on) = (menu.number(), menu.context().machine().clone());
                if let Err(full) = self.modes.place_waiting(slot, menu) {
                    self.notify(Level::Error, full.message());
                    Asked::Nothing
                } else {
                    Self::waiting_wants(number, on, wants)
                }
            }
            InteractiveDid::Pulls(pulling) => self.begin_making(pulling),
            InteractiveDid::Unread(on, project, view) => {
                if has_view(&self.shelves, &on, project, view) {
                    self.toggle_unread_view(&on, project, view, wall);
                } else {
                    self.notify(Level::Error, "menu: that view is gone".to_owned());
                }
                Asked::Nothing
            }
            InteractiveDid::Closed(done) => self.menu_closed(slot.taken(), done),
        }
    }

    fn menu_closed(&mut self, taken: Taken, done: Done) -> Asked {
        match done {
            Done::Nothing => Asked::Nothing,
            Done::Wrong(reason) => {
                self.notify(Level::Error, reason);
                Asked::Nothing
            }
            Done::Worktree(on, project, branch) => Asked::NewWorktree {
                on,
                project,
                branch,
            },
            Done::WorktreeAt(on, folder, branch) => Asked::NewWorktreeAt { on, folder, branch },
            Done::NewWorktreeIn(on) => Asked::NewWorktreeIn { on },
            Done::OpenWorktree(on, project) => Asked::OpenWorktree { on, project },
            Done::Browse(link) => Asked::Browse(link),
            Done::Copy(link) => Asked::Copy(link),
            Done::Shortcut(shortcut) => Asked::Shortcut(shortcut),
            Done::Log(command) => Asked::Log(command),
            Done::Pull { on, target, pulls } => self.start_pull(taken, on, target, pulls),
            Done::Open {
                on,
                placing,
                session,
                view,
                opens,
            } => Asked::Open {
                asking: taken.held(),
                on,
                placing,
                project: session.project(),
                beside: view,
                opens,
            },
            Done::Welcome { on, worktree, view } => Asked::Welcome {
                asking: taken.held(),
                on,
                worktree,
                view,
            },
            Done::Review { on, worktree, view } => Asked::Review {
                asking: taken.held(),
                on,
                worktree,
                view,
            },
            Done::OpenFindings { on, worktree } => Asked::OpenFindings { on, worktree },
            Done::PastReviews => Asked::PastReviews,
            Done::ReviewCommand(command) => Asked::ReviewCommand(command),
            Done::DiffPanel { on, worktree } => Asked::DiffPanel { on, worktree },
            Done::Dashboard { on, worktree } => Asked::Dashboard { on, worktree },
            Done::Arrange {
                on,
                worktree,
                view,
                arranged,
            } => Asked::Arrange {
                asking: taken.held(),
                on,
                worktree,
                view,
                arranged,
            },
            Done::OpenIn {
                on,
                placing,
                worktree,
                opens,
            } => Asked::OpenIn {
                asking: taken.held(),
                on,
                placing,
                worktree,
                opens,
            },
            Done::StartFlow {
                on,
                worktree,
                harness,
                start,
                go,
            } => Asked::StartFlow {
                on,
                worktree,
                harness,
                start,
                go,
            },
            Done::ControlFlow {
                on,
                worktree,
                control,
            } => Asked::ControlFlow {
                on,
                worktree,
                control,
            },
            Done::Said(said) => {
                self.notify(Level::Info, said);
                Asked::Nothing
            }
            Done::Warned(said) => {
                self.notify(Level::Warn, said);
                Asked::Nothing
            }
            Done::Rename(on, rename) => Asked::Rename { on, rename },
            Done::SleepView(on, view) => Asked::SleepView { on, view },
            Done::WakeView(on, view) => Asked::WakeView { on, view },
            Done::Go(on, place) if taken.held() == Held::Open => Asked::Go { on, place },
            Done::Go(_, place) => {
                let said = Self::went_said(&place);
                self.notify(Level::Info, said);
                Asked::Nothing
            }
            Done::Act(on, act) => self.close(on, act),
            Done::Brief(briefed) => self.brief(briefed),
            Done::Ask(context) => Asked::Ask(context),
            Done::Forward => Asked::Forward,
            Done::Update => Asked::Update,
            Done::FileIssue(on) => Asked::FileIssue { on },
            Done::AckPull { on, page, dir } => Asked::AckPull { on, page, dir },
            Done::PostReviewComments { on, page, dir } => {
                Asked::PostReviewComments { on, page, dir }
            }
            Done::UnwatchReview { on, page } => Asked::UnwatchReview { on, page },
            Done::Ssh(destination) => Asked::Ssh(destination),
            Done::Forget(destination) => Asked::Forget(destination),
            Done::Quit => Asked::Quit,
        }
    }

    fn interactive_wants(&mut self, number: MenuId, on: Machine, wants: InteractiveWants) -> Asked {
        match wants {
            InteractiveWants::Nothing => Asked::Nothing,
            InteractiveWants::Keep(harness) => {
                self.keep_agent(harness);
                Asked::Nothing
            }
            InteractiveWants::Skills { dir, agent, ask } => Asked::Find {
                menu: number,
                on,
                dir,
                agent,
                ask,
            },
            InteractiveWants::Refind { dir, agent, ask } => {
                self.keep_agent(agent);
                Asked::Find {
                    menu: number,
                    on,
                    dir,
                    agent,
                    ask,
                }
            }
        }
    }

    fn waiting_wants(number: MenuId, on: Machine, wants: WaitingWants) -> Asked {
        match wants {
            WaitingWants::Printed {
                session,
                terminal,
                ended,
            } => Asked::Printed {
                menu: number,
                on,
                session,
                terminal,
                ended,
            },
            WaitingWants::Checks { page } => Asked::Checks {
                menu: number,
                on,
                page,
            },
            WaitingWants::Prunes { dir } => Asked::Prunes {
                menu: number,
                on,
                dir,
            },
            WaitingWants::Rebase { dir, branch } => Asked::Rebase {
                menu: number,
                on,
                dir,
                branch,
            },
            WaitingWants::Prune { dir, agreed } => Asked::Prune {
                menu: number,
                on,
                dir,
                agreed,
            },
        }
    }

    fn making_wants(number: MenuId, on: Machine, wants: MakingWants) -> Asked {
        match wants {
            MakingWants::Make { cwd, name, agent } => Asked::Make {
                menu: number,
                on,
                cwd,
                name,
                agent,
            },
            MakingWants::MakeAndStartFlow {
                cwd,
                name,
                harness,
                start,
            } => Asked::MakeAndStartFlow {
                menu: number,
                on,
                cwd,
                name,
                harness,
                start,
            },
        }
    }

    fn prunes(&mut self, menu: MenuId, plan: Result<prunes::Plan, String>) -> Asked {
        let Some((sweeping, taken)) = self
            .modes
            .take_waiting_into(menu, WaitingMenu::into_sweeping)
        else {
            return Asked::Nothing;
        };
        if let Ok(plan) = &plan {
            log_unasked(plan);
        }
        match sweeping.swept(plan) {
            SweptDid::Swept(menu) => match taken {
                TakenSlot::Open(slot) => {
                    self.modes.place_in_slot(slot, *menu);
                    Asked::Nothing
                }
                TakenSlot::Kept => {
                    if let Some(said) = menu.left() {
                        self.notify(Level::Warn, said);
                    }
                    Asked::Nothing
                }
            },
            SweptDid::Closed(done) => self.menu_closed(taken.taken(), done),
        }
    }

    fn pruned(&mut self, menu: MenuId, pruned: Result<prunes::Pruned, prunes::Unpruned>) -> Asked {
        let waiting = self
            .modes
            .take_waiting_into(menu, WaitingMenu::into_pruning);
        match pruned {
            Ok(prunes::Pruned::Changed(plan)) => {
                log_unasked(&plan);
                if let Some((pruning, TakenSlot::Open(slot))) = waiting {
                    let menu = pruning.changed(plan);
                    self.modes.place_in_slot(slot, menu);
                } else {
                    self.notify(
                        Level::Warn,
                        "menu: nothing deleted: what would go changed".to_owned(),
                    );
                }
                Asked::Nothing
            }
            Ok(prunes::Pruned::Went(outcomes)) => {
                if let Some(note) = prune::note(&outcomes) {
                    self.notify(Level::Warn, note);
                }
                Asked::Nothing
            }
            Err(prunes::Unpruned::Refused(why)) => {
                self.notify(Level::Error, format!("menu: nothing deleted: {why}"));
                Asked::Nothing
            }
            Err(prunes::Unpruned::InDoubt(why)) => {
                self.notify(
                    Level::Error,
                    format!("menu: it may have deleted some worktrees: {why}"),
                );
                Asked::Nothing
            }
        }
    }

    fn pulled(&mut self, menu: MenuId, found: Result<Found, String>, room: Room) -> Asked {
        let Some(active) = self.making.remove(&menu) else {
            return Asked::Nothing;
        };
        let pulling = match active.menu.into_pulling() {
            Ok(pulling) => pulling,
            Err(other) => {
                let replaced = self.making.insert(
                    menu,
                    ActiveMaking {
                        making: active.making,
                        menu: other,
                    },
                );
                assert!(replaced.is_none(), "a menu makes one worktree at a time");
                return Asked::Nothing;
            }
        };
        if let Some(off_branch) = pulling.off_branch(&found) {
            self.notify(Level::Warn, off_branch);
        }
        let watched = if self.making_here() == Some(menu) {
            Watched::Shown
        } else {
            Watched::Behind
        };
        let did = pulling.pulled(found, watched);
        self.making_pulled(menu, active.making, did, room)
    }

    fn issue_resolved(&mut self, menu: MenuId, resolved: Result<Link, String>) -> Asked {
        let Some(active) = self.making.remove(&menu) else {
            return Asked::Nothing;
        };
        let resolving = match active.menu.into_resolving_issue() {
            Ok(resolving) => resolving,
            Err(other) => {
                let replaced = self.making.insert(
                    menu,
                    ActiveMaking {
                        making: active.making,
                        menu: other,
                    },
                );
                assert!(replaced.is_none(), "a menu makes one worktree at a time");
                return Asked::Nothing;
            }
        };
        let number = resolving.number();
        let issue = resolving.issue();
        let link = match resolved {
            Ok(link) => link,
            Err(why) => {
                self.fail_making_entry(number, active.making, format!("menu: {issue}: {why}"));
                return Asked::Nothing;
            }
        };
        let work = Work::Link(link);
        if let Some(notice) = self.on_its_way(&work) {
            let here = self.making_here() == Some(number);
            self.clear_making_here(number);
            self.notify(Level::Info, notice);
            return match self.shown_making_of(&work) {
                shown @ Asked::ShowMaking { .. } if here => shown,
                _ => Asked::Nothing,
            };
        }
        let pulling = resolving.start_pull(work);
        let on = pulling.context().machine().clone();
        let (pulling_menu, first) = pulling.into_parts();
        match self.making_first(on, first) {
            Ok(then) => {
                let replaced = self.making.insert(
                    number,
                    ActiveMaking {
                        making: active.making,
                        menu: pulling_menu,
                    },
                );
                assert!(replaced.is_none(), "a menu makes one worktree at a time");
                then.asked(number)
            }
            Err(why) => {
                self.fail_making_entry(number, active.making, why);
                Asked::Nothing
            }
        }
    }

    fn printed(&mut self, menu: MenuId, printed: Result<Printed, String>) -> Asked {
        let Some((reading, taken)) = self
            .modes
            .take_waiting_into(menu, WaitingMenu::into_reading)
        else {
            return Asked::Nothing;
        };
        let (machine, session, view) = reading.reading_view();
        let current = self.ran_in(machine, session, view.key());
        let done = reading.printed(printed, &current);
        self.menu_closed(taken.taken(), done)
    }

    fn checks(&mut self, menu: MenuId, checks: Result<checks::Failing, String>) -> Asked {
        let Some((fetching, taken)) = self
            .modes
            .take_waiting_into(menu, WaitingMenu::into_fetching)
        else {
            return Asked::Nothing;
        };
        let done = fetching.checked(checks);
        self.menu_closed(taken.taken(), done)
    }

    fn rebased(&mut self, menu: MenuId, rebased: Result<Rebased, Unrebased>) -> Asked {
        let Some((rebasing, taken)) = self
            .modes
            .take_waiting_into(menu, WaitingMenu::into_rebasing)
        else {
            return Asked::Nothing;
        };
        let done = rebasing.rebased(rebased);
        self.menu_closed(taken.taken(), done)
    }

    fn worked(&self, on: &Machine) -> Result<Vec<Worked>, String> {
        let Some(seen) = self.seen(on) else {
            return match on {
                Machine::Local => Ok(Vec::new()),
                Machine::Remote(destination) => {
                    Err(format!("luned does not reach {destination} now"))
                }
            };
        };
        let pulls = pull_requests(seen.pull_requests);
        let mut worked = Vec::new();
        for (worktree, view) in seen.terminals() {
            let dir = view.cwd.clone();
            let pull = pull_request_link(&pulls, dir.as_str());
            let here = Self::seats_here(self.seated_on(on), worktree.project.listed());
            let place = TerminalPlace::of(worktree, view.key);
            let it = links::Worked { dir, pull, here };
            worked.push(Worked { place, works: it });
        }
        Ok(worked)
    }

    fn others(&self, on: &Machine) -> Others {
        let Some(host) = &self.host else {
            return Vec::new();
        };
        let others = machines(host, &self.shelves)
            .each()
            .map(|(machine, _)| machine);
        others
            .filter(|machine| machine != on)
            .map(|machine| {
                let worked = self.worked(&machine);
                (machine, worked)
            })
            .collect()
    }

    fn plan(&self, on: &Machine, listed: &Listed, scope: Scope) -> Result<Plan, String> {
        if let Some(why) = self.out_of_reach(on) {
            return Err(why);
        }
        let act = match scope {
            Scope::View(view) => Act::View(view),
            Scope::NonTerminal(view) => Act::NonTerminal(view),
            Scope::Worktree(worktree) => self.worktree_closes(on, worktree)?,
            Scope::Project => self.project_closes(on, listed)?,
        };
        let agents = self.agents_in(on, listed);
        Ok(Plan::of(act, agents.as_deref().map_err(|untold| *untold)))
    }

    fn project_closes(&self, on: &Machine, listed: &Listed) -> Result<Act, String> {
        let unlisted = || format!("project {} is no longer listed", listed.name());
        let project = listed.project();
        let known = shelf(&self.shelves, on)
            .iter()
            .find(|known| known.project.id() == project);
        let known = known.ok_or_else(unlisted)?;
        let worktrees = known
            .worktrees()
            .iter()
            .map(|worktree| worktree.place.worktree)
            .collect();
        let seen = known
            .worktrees()
            .iter()
            .flat_map(KnownWorktree::terminal_ids);
        let session = listed.name().session().clone();
        Ok(Act::Project {
            session,
            project,
            worktrees,
            seen: seen.collect(),
        })
    }

    fn worktree_closes(&self, on: &Machine, worktree: WorktreeId) -> Result<Act, String> {
        let worktrees = shelf(&self.shelves, on).iter().flat_map(Known::worktrees);
        let mut held = worktrees.filter(|it| it.place.worktree == worktree);
        let Some(listed) = held.next() else {
            return Err(format!("worktree {worktree} is no longer listed"));
        };
        let views: Vec<TerminalKey> = listed.found().map(|view| view.key).collect();
        let seen: Vec<ViewId> = listed.terminal_ids().collect();
        assert!(
            views.len() <= seen.len(),
            "every keyed terminal is counted among the worktree's terminal ids"
        );
        Ok(Act::Worktree {
            worktree,
            views,
            seen,
        })
    }

    fn out_of_reach(&self, on: &Machine) -> Option<String> {
        match on {
            Machine::Remote(destination) if self.seen(on).is_none() => {
                Some(format!("menu: luned does not reach {destination} now"))
            }
            Machine::Remote(_) | Machine::Local => None,
        }
    }

    fn agents_in(
        &self,
        on: &Machine,
        listed: &Listed,
    ) -> Result<Vec<(TerminalKey, close::Doing)>, Untold> {
        let Some(seen) = self.seen(on).filter(|_| self.away.is_none()) else {
            return Err(Untold::Away);
        };
        seen.unread_seats()
            .map_err(Untold::Unplaced)
            .map(|unread_seats| {
                let (seated, held) = (seen.seated(), seen.held_by(listed));
                let doing = seated.iter().filter(|(key, _)| held.contains(key));
                let doing = doing.map(|(key, agent)| (*key, close::Doing::from(*agent)));
                doing
                    .chain(close::unread_in(&unread_seats, &held))
                    .collect()
            })
    }

    fn brief(&mut self, briefed: Briefed) -> Asked {
        let Some(host) = &self.host else {
            return Asked::Nothing;
        };
        let machines = machines(host, &self.shelves);
        let mut reached = vec![(Machine::Local, machines.here)];
        let mut unknown = Vec::new();
        for (destination, seen) in machines.others {
            match seen {
                Ok(seen) => reached.push((Machine::Remote(destination), seen)),
                Err(away) => unknown.push((destination, away.said().0)),
            }
        }
        let mut every: Vec<(Machine, SessionName)> = Vec::new();
        let mut notes = Vec::new();
        for (machine, seen) in &reached {
            let agents = seen.seated();
            let statuses = git_statuses(seen.git_statuses);
            for known in seen.projects {
                let listed = known.listed();
                every.push((machine.clone(), listed.name.session().clone()));
                for view in known.terminals() {
                    let Some(agent) = agents.get(&view.key) else {
                        continue;
                    };
                    let cwd = view.cwd.as_str();
                    let branch = statuses.get(cwd).and_then(|status| {
                        checkout(status, None, None).map(|checkout| checkout.branch.into())
                    });
                    notes.push(Note {
                        on: machine.clone(),
                        session: listed.name.session().clone(),
                        view: view.key,
                        name: label(Some(agent), view),
                        status: status_word(agent),
                        since: parse_status_since(agent).ok().flatten(),
                        branch,
                        cwd: cwd.to_owned(),
                        transcript: transcript(agent),
                    });
                }
            }
        }
        let on = match &briefed {
            Briefed::Every => None,
            Briefed::Machine(on) | Briefed::Session(on, _) | Briefed::Agent(on, ..) => Some(on),
        };
        if let Some(on @ Machine::Remote(destination)) = on
            && !reached.iter().any(|(machine, _)| machine == on)
        {
            self.notify(
                Level::Error,
                format!("brief: luned does not reach {destination} now"),
            );
            return Asked::Nothing;
        }
        let over = match briefed {
            Briefed::Every => Over::Sessions {
                sessions: every,
                unknown,
            },
            Briefed::Machine(on) => {
                let of = every.into_iter().filter(|(machine, _)| *machine == on);
                let sessions = of.map(|(_, session)| session).collect();
                Over::Machine(on, sessions)
            }
            Briefed::Session(on, session) => Over::Session(on, session),
            Briefed::Agent(on, session, view) => Over::Agent(on, session, view),
        };
        match Brief::new(over, notes) {
            Ok(brief) => Asked::Brief(brief),
            Err(reason) => {
                self.notify(Level::Info, reason);
                Asked::Nothing
            }
        }
    }

    fn close(&mut self, on: Machine, act: Act) -> Asked {
        let ticket = self.ticket();
        let takes = |spot: &Spot| closed_by(&act, &on, spot);
        if let Some(spot) = self.lit_spot().filter(|lit| takes(lit)).cloned() {
            let at = self.row_of(&spot).expect("the highlight is on a row");
            let stays = |index: &usize| self.stops(*index) && !takes(&self.rows[*index].spot());
            let landing = (at..self.rows.len()).chain((0..at).rev()).find(stays);
            let landing = landing.map(|index| self.rows[index].spot());
            self.lit = Some(Lit::Closing {
                spot,
                ticket,
                landing,
            });
        }
        Asked::Close { on, act, ticket }
    }

    fn unclosed(&mut self, on: &Machine, act: &Act, ticket: u64, unchanged: Unchanged) {
        if let Some(Lit::Closing {
            spot,
            ticket: armed,
            ..
        }) = &self.lit
            && *armed == ticket
        {
            let closes = "the close a ticket names closes the row its d d left lit";
            assert!(closed_by(act, on, spot), "{closes}");
            let listed = "a closing row stays listed: rebuild lands past it once it goes";
            assert!(self.row_of(spot).is_some(), "{listed}");
            if let Unchanged::Refused(_) = unchanged {
                self.lit = Some(Lit::On(spot.clone()));
            }
        }
        let in_doubt = format!("the {} may be closed", act.noun());
        self.notify(
            Level::Error,
            format!("menu: {}", unchanged.said("not closed", &in_doubt)),
        );
    }

    fn ticket(&mut self) -> u64 {
        self.tickets += 1;
        self.tickets
    }

    fn finish_making(&mut self, menu: MenuId) -> Option<String> {
        if !self
            .making
            .get(&menu)
            .is_some_and(|active| active.menu.opens_pulled())
        {
            return None;
        }
        let active = self
            .making
            .remove(&menu)
            .expect("checked opening making exists");
        self.clear_making_here(menu);
        Some(active.making.of().to_owned())
    }

    fn found(
        &mut self,
        menu: MenuId,
        agent: agents::Harness,
        ask: crate::skills::AskId,
        skills: Result<Vec<Skill>, String>,
    ) -> bool {
        if let Some(Menu::Interactive(open)) = self.open_mut().filter(|it| it.number() == menu) {
            open.found(agent, ask, skills);
            return true;
        }
        false
    }

    fn view_is_dotted(&self, machine: &Machine, key: Key) -> bool {
        if self.news.is_unread(key) {
            return true;
        }
        let here = self
            .here_key
            .as_ref()
            .is_some_and(|(on, at)| on == machine && *at == key);
        if here {
            return false;
        }
        let finished = self.finished.get(&(machine.clone(), key)).copied();
        self.news.is_new(key, finished)
    }

    fn toggle_unread(&mut self, now: SystemTime) {
        let Some(spot) = self.lit_spot() else {
            return;
        };
        let Some(Row::View {
            machine,
            place,
            view_id,
            unread,
            marked,
            ..
        }) = self.rows.iter().find(|row| row.is_spot(spot))
        else {
            return;
        };
        let (machine, project, view_id) = (machine.clone(), place.listed().project(), *view_id);
        let key = Key {
            session: ledger::Session::Project(project),
            view: view_id,
        };
        let row_dotted = dotted(*unread, marked.as_ref());
        assert_eq!(
            row_dotted,
            self.view_is_dotted(&machine, key),
            "shown row dot agrees with news state"
        );
        self.toggle_unread_view(&machine, project, view_id, now);
    }

    fn toggle_unread_view(
        &mut self,
        machine: &Machine,
        project: ProjectId,
        view_id: ViewId,
        now: SystemTime,
    ) {
        assert!(
            has_view(&self.shelves, machine, project, view_id),
            "unread toggle targets a shelved view"
        );
        let key = Key {
            session: ledger::Session::Project(project),
            view: view_id,
        };
        let finished = self.finished.get(&(machine.clone(), key)).copied();
        if self.view_is_dotted(machine, key) {
            self.news.read(key, finished, now);
            assert!(!self.news.is_unread(key), "reading clears the unread mark");
            assert!(!self.news.is_new(key, finished), "reading clears newness");
        } else {
            self.news.mark_unread(key, now);
            assert!(
                self.news.is_unread(key),
                "marking unread records the unread mark"
            );
        }
        self.rebuild(now);
    }

    fn search_key(&mut self, key: BareKey, wall: SystemTime) -> Asked {
        match key.code() {
            KeyCode::Down => self.step(1),
            KeyCode::Up => self.step(-1),
            KeyCode::Home => self.end(false),
            KeyCode::End => self.end(true),
            KeyCode::Enter => return self.enter_lit(wall),
            KeyCode::Esc => self.close_search(wall),
            KeyCode::Backspace => match self.modes.search_mut().map(Search::pop) {
                Some(SearchPop::WasEmpty) => self.close_search(wall),
                Some(SearchPop::Updated) => self.rebuild(wall),
                None => {}
            },
            KeyCode::Char(c) => {
                if let Some(search) = self.modes.search_mut() {
                    search.push(c);
                    self.rebuild(wall);
                }
            }
            _ => {}
        }
        Asked::Nothing
    }

    #[cfg(test)]
    fn search(&self) -> Option<&str> {
        match self.modes.mode() {
            Mode::Search(search) => Some(search.term().map_or("", SearchTerm::as_str)),
            Mode::Idle | Mode::Pending(_) | Mode::Flash(_) | Mode::Reorder(_) | Mode::Menu(..) => {
                None
            }
        }
    }

    fn flash(&self) -> Option<&flash::Session> {
        self.modes.flash().map(|active| &active.session)
    }

    fn flash_bar_lines(&self, room: usize) -> usize {
        let max_lines = if self.has_keys() { 3 } else { 2 };
        room.min(max_lines)
    }

    fn flash_shown_window(&self) -> Option<Range<usize>> {
        let area = self.viewport.expanded_area()?;
        let width = usize::from(area.width.saturating_sub(1));
        let height = usize::from(area.height);
        let (notes, _) = self.notes_above(width, SpinnerFrame::REST);
        let bottom_room = height
            .saturating_sub(HEADER + 1 + notes.len())
            .min(notes.remaining());
        let notes_lines = notes.len() + self.flash_bar_lines(bottom_room);
        let geometry = notes_geometry(area, notes_lines);
        let mut top = self.viewport.top();
        let lifted = self.lifted_landing_at(top).is_some();
        match self.highlight() {
            Highlight::Lit(at) => {
                if let Some(at) = at
                    && !lifted
                {
                    reveal(&self.rows, &mut top, at, geometry.room);
                }
            }
            Highlight::Resting(at) if self.revealed != self.here_row => {
                reveal(&self.rows, &mut top, at, geometry.room);
            }
            Highlight::Resting(_) | Highlight::Off => {}
        }
        top = top.min(self.rows.total_lines_in(None).saturating_sub(1));
        Some(top..top + geometry.room)
    }

    fn open_flash(&mut self, tiles: &flash::RightTiles) -> bool {
        if !self.has_keys() || self.pressed() {
            return false;
        }
        let Some(shown) = self.flash_shown_window() else {
            return false;
        };
        let targets = self.flash_targets_in(Some(shown), tiles);
        if targets.is_empty() {
            return false;
        }
        let session = flash::Session::open(targets);
        self.clear_pending_worktree_focus();
        self.modes.enter(NonMenu::Flash(Box::new(ActiveFlash::new(
            session,
            tiles.clone(),
        ))));
        assert!(self.flash().is_some(), "open_flash activates flash mode");
        true
    }

    fn sync_flash(&mut self, tiles: &flash::RightTiles) {
        if self.modes.flash().is_none() {
            return;
        }
        let targets = self.flash_targets(tiles);
        let Some(active) = self.modes.flash_mut() else {
            return;
        };
        active.tiles = tiles.clone();
        active.session.sync(targets);
    }

    fn close_flash(&mut self) -> bool {
        self.modes.close_flash()
    }

    fn refresh_flash(&mut self) {
        let Some(active) = self.modes.flash() else {
            return;
        };
        let tiles = active.tiles.clone();
        let targets = self.flash_targets(&tiles);
        let Some(active) = self.modes.flash_mut() else {
            return;
        };
        active.session.sync(targets);
    }

    fn flash_targets(&self, tiles: &flash::RightTiles) -> flash::TargetList {
        let shown = match &self.viewport {
            Viewport::Expanded { laid, .. } => Some(laid.top..laid.top + laid.room),
            Viewport::Collapsed { .. } => None,
        };
        self.flash_targets_in(shown, tiles)
    }

    fn flash_targets_in(
        &self,
        shown: Option<Range<usize>>,
        tiles: &flash::RightTiles,
    ) -> flash::TargetList {
        let mut targets = flash::TargetList::new();
        if let Some(shown) = shown {
            let anchor_line = self
                .lit_index()
                .map_or(shown.start, |at| self.rows.line_of(at));
            for placed in self.rows.placed() {
                if !shown.contains(&placed.first) {
                    continue;
                }
                let distance = placed.first.abs_diff(anchor_line);
                let tie = if placed.first < anchor_line {
                    flash::TieOrder::Above(placed.at)
                } else {
                    flash::TieOrder::Below(placed.at)
                };
                let Some(flash_row) = FlashRow::of(placed.row) else {
                    continue;
                };
                let (distance, tie) = match flash_row {
                    FlashRow::View { on, view, .. } => {
                        let tile_index = tiles
                            .as_slice()
                            .iter()
                            .position(|tile| &tile.machine == on && tile.view == view);
                        match tile_index {
                            Some(_) if distance == 0 => (0, tie),
                            Some(tile_index) => (0, flash::TieOrder::Tile(tile_index)),
                            None => (distance, tie),
                        }
                    }
                    FlashRow::Project { .. } | FlashRow::Worktree { .. } => (distance, tie),
                };
                let pushed = targets.push(flash::Target {
                    name: flash_row.name().to_owned(),
                    distance,
                    tie,
                    land: flash_row.land(),
                });
                if let FlashRow::Project { .. } = flash_row {
                    assert!(pushed, "a folded project is listed once per machine");
                }
            }
        }
        for (tile_index, tile) in tiles.as_slice().iter().enumerate() {
            let _ = targets.push(flash::Target {
                name: tile.title.clone(),
                distance: 0,
                tie: flash::TieOrder::Tile(tile_index),
                land: flash::LandTarget::Focus(flash::FocusTarget::Tile {
                    on: tile.machine.clone(),
                    worktree: tile.worktree,
                    view: tile.view,
                }),
            });
        }
        targets
    }

    fn flash_key(&mut self, key: &KeyEvent, now: SystemTime) -> Asked {
        let Some(active) = self.modes.flash_mut() else {
            return Asked::Nothing;
        };
        match active.session.key(key) {
            flash::Outcome::Stay => Asked::Nothing,
            flash::Outcome::Cancel => {
                self.end_mode();
                assert_eq!(
                    self.holding(),
                    Holding::Nothing,
                    "cancelling flash clears sidebar holding"
                );
                assert!(
                    self.flash().is_none(),
                    "cancelling flash closes the flash session"
                );
                Asked::FlashCancelled
            }
            flash::Outcome::Land(land) => {
                self.end_mode();
                assert_eq!(
                    self.holding(),
                    Holding::Nothing,
                    "landing flash clears sidebar holding"
                );
                assert!(
                    self.flash().is_none(),
                    "landing flash closes the flash session"
                );
                match land {
                    flash::Land::UnfoldProject { on, project } => {
                        self.light_project_row(&on, project);
                        self.unfold(Fold::Project(&on, project), now);
                        Asked::Take
                    }
                    flash::Land::Focus {
                        target: flash::FocusTarget::Worktree { on, place },
                        mode: flash::LandMode::Normal,
                    } => Asked::Show {
                        on,
                        place: Place::Worktree(place),
                    },
                    flash::Land::Focus {
                        target: flash::FocusTarget::SidebarView { on, place, .. },
                        mode: flash::LandMode::Normal,
                    } => Asked::Show {
                        on,
                        place: place.into_place(),
                    },
                    flash::Land::Focus {
                        target: flash::FocusTarget::Worktree { on, place },
                        mode: flash::LandMode::Insert,
                    } => Asked::Go {
                        on,
                        place: Place::Worktree(place),
                    },
                    flash::Land::Focus {
                        target: flash::FocusTarget::SidebarView { on, place, .. },
                        mode: flash::LandMode::Insert,
                    } => Asked::Go {
                        on,
                        place: place.into_place(),
                    },
                    flash::Land::Focus {
                        target: flash::FocusTarget::Tile { on, worktree, view },
                        mode,
                    } => Asked::FocusTile {
                        on,
                        worktree,
                        view,
                        mode,
                    },
                }
            }
        }
    }

    fn project_row_of(&self, on: &Machine, project: ProjectId) -> Option<usize> {
        self.rows.iter().position(|row| {
            matches!(
                row,
                Row::Project { machine, project: shown, .. }
                    if machine == on && shown.id() == project
            )
        })
    }

    fn light_project_row(&mut self, on: &Machine, project: ProjectId) {
        if let Some(at) = self.project_row_of(on, project) {
            assert!(self.stops(at), "a project row is a stop once flash ends");
            self.light(self.rows[at].spot());
        }
    }

    fn typed(&self) -> bool {
        matches!(self.modes.mode(), Mode::Search(search) if search.term().is_some())
    }

    fn open_search(&mut self, now: SystemTime) {
        self.modes.enter(NonMenu::Search(Search::Empty));
        self.rebuild(now);
    }

    fn close_search(&mut self, now: SystemTime) {
        if self.modes.close_search() {
            self.rebuild(now);
        }
    }

    fn enter_lit(&mut self, now: SystemTime) -> Asked {
        let Some(spot) = self.lit_spot().cloned() else {
            return Asked::Nothing;
        };
        if let Spot::Making(_, menu) = spot {
            self.close_search(now);
            assert!(
                !matches!(self.modes.mode(), Mode::Search(_)),
                "Enter closes search before showing making"
            );
            return Asked::ShowMaking {
                menu,
                focus: MakingFocus::TakeRight,
            };
        }
        let Some((on, place)) = spot.placed() else {
            self.toggle(now);
            return Asked::Nothing;
        };
        let asked = self.go_to(on, place, now);
        assert!(
            !matches!(self.modes.mode(), Mode::Search(_)),
            "Enter closes search before leaving sidebar"
        );
        asked
    }

    fn go_lit(&mut self, now: SystemTime) -> Asked {
        let Some(spot) = self.lit_spot().cloned() else {
            return Asked::Nothing;
        };
        match spot {
            Spot::Machine(_) | Spot::Making(..) => Asked::Nothing,
            Spot::Local(place) => self.go_to(Machine::Local, place, now),
            Spot::Remote(destination, place) => {
                self.go_to(Machine::Remote(destination), place, now)
            }
        }
    }

    fn show(&mut self, on: Machine, place: Place, now: SystemTime) -> Asked {
        self.close_search(now);
        Asked::Show { on, place }
    }

    fn go_to(&mut self, on: Machine, place: Place, now: SystemTime) -> Asked {
        self.close_search(now);
        Asked::Go { on, place }
    }

    fn mouse(&mut self, mouse: MouseEvent, wall: SystemTime) -> Asked {
        let Some(area) = self.viewport.expanded_area() else {
            return Asked::Nothing;
        };
        self.mouse_in(mouse, area, wall)
    }

    fn mouse_in(&mut self, mouse: MouseEvent, area: Rect, wall: SystemTime) -> Asked {
        if matches!(
            mouse.kind,
            MouseEventKind::Down(_) | MouseEventKind::ScrollDown | MouseEventKind::ScrollUp
        ) {
            self.unpend();
        }
        if matches!(mouse.kind, MouseEventKind::Down(_)) {
            self.clear_pending_worktree_focus();
        }
        match mouse.kind {
            MouseEventKind::ScrollDown => {
                let max = self.lines().saturating_sub(1);
                if let Viewport::Expanded { laid, .. } = &mut self.viewport {
                    laid.top = (laid.top + 3).min(max);
                }
                Asked::Nothing
            }
            MouseEventKind::ScrollUp => {
                if let Viewport::Expanded { laid, .. } = &mut self.viewport {
                    laid.top = laid.top.saturating_sub(3);
                }
                Asked::Nothing
            }
            MouseEventKind::Down(MouseButton::Left) => {
                let on = match self
                    .line_of(mouse.row, area)
                    .and_then(|line| self.row_at(line))
                {
                    None => Pressed::Space,
                    Some(at) => match self.lifting(at) {
                        Some(movable) => Pressed::Movable(movable),
                        None => Pressed::Row(self.rows[at].spot()),
                    },
                };
                let _ = self.close_menu();
                let closed_flash = self.close_flash();
                self.unselect();
                let at = Position::new(mouse.column, mouse.row);
                self.set_moving(Moving::Down { at, on });
                if closed_flash {
                    Asked::Take
                } else {
                    Asked::Nothing
                }
            }
            MouseEventKind::Down(_) => {
                let _ = self.close_flash();
                Asked::Take
            }
            MouseEventKind::Drag(MouseButton::Left) => self.drag(mouse, area),
            MouseEventKind::Up(MouseButton::Left) => self.release(mouse, area, wall),
            MouseEventKind::Moved => {
                let _ = self.let_go();
                Asked::Nothing
            }
            _ => Asked::Nothing,
        }
    }

    fn set_moving(&mut self, next: Moving) {
        let Viewport::Expanded { moving, .. } = &mut self.viewport else {
            unreachable!("only an expanded sidebar holds pointer motion");
        };
        **moving = next;
    }

    fn drag(&mut self, mouse: MouseEvent, area: Rect) -> Asked {
        let line = mouse.row.saturating_sub(area.y);
        let over = (area.left()..area.right()).contains(&mouse.column);
        let pointer = Position::new(mouse.column, mouse.row);
        let (from, lifts) = match self.viewport.moving_mut() {
            Some(Moving::Lifted(lift)) => {
                lift.line = line;
                lift.over = over;
                return Asked::Nothing;
            }
            Some(Moving::Sweeping(sweep)) => {
                if let Some(within) = NonEmptyRect::of(inside(area)) {
                    sweep.reach(pointer, within);
                }
                return Asked::Nothing;
            }
            Some(Moving::Down { at, on }) => {
                (*at, on.movable().cloned().filter(|_| mouse.row != at.y))
            }
            Some(Moving::Swept(..) | Moving::Still) | None => {
                return Asked::Nothing;
            }
        };
        let typed = self.typed();
        let lifts = lifts.filter(|lifts| {
            assert!(
                self.row_of(&lifts.spot()).is_some(),
                "a pressed movable stays listed"
            );
            !typed
        });
        if let Some(lifted) = lifts {
            self.set_moving(Moving::Lifted(Lift {
                lifted,
                line,
                over,
                scrolled: None,
            }));
            return Asked::Take;
        }
        if let Some(within) = NonEmptyRect::of(inside(area))
            && (from.x.abs_diff(pointer.x) > 1 || from.y.abs_diff(pointer.y) > 1)
        {
            self.set_moving(Moving::Sweeping(Sweep::new(from, pointer, within)));
        }
        Asked::Nothing
    }

    fn release(&mut self, mouse: MouseEvent, area: Rect, wall: SystemTime) -> Asked {
        let over = (area.left()..area.right()).contains(&mouse.column);
        let Some(moving) = self.viewport.moving_mut() else {
            return Asked::Nothing;
        };
        match std::mem::take(moving) {
            Moving::Down { at, on } if over && mouse.row == at.y => self.click(at, &on, area, wall),
            Moving::Lifted(Lift {
                lifted: movable, ..
            }) => {
                let line = mouse.row.saturating_sub(area.y);
                self.light(movable.spot());
                let spans = self.spans(&movable);
                match self.landing(&movable, line, over, self.viewport.top()) {
                    Some((landed, _)) if landed != spans => self.keep(&landed, wall),
                    _ => {
                        self.settle(None, false);
                        Asked::Nothing
                    }
                }
            }
            Moving::Sweeping(mut sweep) => {
                let Viewport::Expanded { laid, .. } = &self.viewport else {
                    unreachable!("a sweeping sidebar is expanded");
                };
                let Some(page) = self.rendered(laid, &Moving::Still, wall).page(laid.area) else {
                    return Asked::Nothing;
                };
                sweep.reach(Position::new(mouse.column, mouse.row), page.area());
                let Some(excerpt) = Excerpt::of(sweep.text(&page)) else {
                    return Asked::Nothing;
                };
                let under = laid.clone();
                self.set_moving(Moving::Swept(sweep, under));
                Asked::CopyText(excerpt)
            }
            kept @ Moving::Swept(..) => {
                self.set_moving(kept);
                Asked::Nothing
            }
            Moving::Down { .. } | Moving::Still => Asked::Nothing,
        }
    }

    fn click(&mut self, at: Position, on: &Pressed, area: Rect, wall: SystemTime) -> Asked {
        let Some(spot) = on.spot() else {
            return Asked::Take;
        };
        let index = self.row_of(&spot).expect("a pressed row stays listed");
        let row = &self.rows[index];
        let triangle = match row {
            Row::Project { .. } => Some(2),
            Row::Worktree { .. } => Some(3),
            Row::Machine { .. }
            | Row::View { .. }
            | Row::Sleeping { .. }
            | Row::NonTerminal { .. }
            | Row::Making { .. } => None,
        };
        if let Spot::Making(_, menu) = spot {
            self.close_search(wall);
            return Asked::ShowMaking {
                menu,
                focus: MakingFocus::KeepSidebar,
            };
        }
        let typed = self.typed();
        let Some((on, place)) = spot.clone().placed() else {
            if !typed {
                self.light(spot);
                self.toggle(wall);
            }
            return Asked::Take;
        };
        let on_triangle = triangle.is_some_and(|triangle| at.x.saturating_sub(area.x) <= triangle);
        if on_triangle && !typed {
            self.light(spot);
            self.toggle(wall);
            return Asked::Take;
        }
        self.show(on, place, wall)
    }

    fn line_of(&self, y: u16, area: Rect) -> Option<usize> {
        let laid = self.viewport.laid()?;
        let line = usize::from(y.checked_sub(area.y)?);
        let shown = line.checked_sub(HEADER).filter(|line| *line < laid.room)?;
        Some(laid.top + shown)
    }

    fn pressed(&self) -> bool {
        matches!(
            self.viewport.moving(),
            Some(Moving::Down { .. } | Moving::Lifted(_) | Moving::Sweeping(_))
        )
    }

    fn unsweep(&mut self) {
        if let Some(moving @ Moving::Swept(..)) = self.viewport.moving_mut() {
            *moving = Moving::Still;
        }
    }

    fn let_go(&mut self) -> bool {
        if !self.pressed() {
            return false;
        }
        if let Some(moving) = self.viewport.moving_mut() {
            *moving = Moving::Still;
        }
        true
    }

    #[cfg(test)]
    fn scrolling(&self) -> bool {
        self.pull() != 0
    }

    fn scroll_due(&self, steady: Instant) -> Option<Instant> {
        if self.pull() == 0 {
            return None;
        }
        let Some(Moving::Lifted(lift)) = self.viewport.moving() else {
            return None;
        };
        Some(lift.scrolled.map_or(steady, |then| then + SCROLL))
    }

    fn pull(&self) -> isize {
        let Viewport::Expanded { laid, moving } = &self.viewport else {
            return 0;
        };
        let Moving::Lifted(lift) = moving.as_ref() else {
            return 0;
        };
        if !lift.over {
            return 0;
        }
        let room = laid.room;
        let line = usize::from(lift.line);
        let up = line <= HEADER && laid.top > 0;
        let down = line + 1 >= HEADER + room && laid.top + room < self.lines();
        isize::from(down) - isize::from(up)
    }

    fn hold(&mut self, at: Instant) -> bool {
        let by = self.pull();
        let Viewport::Expanded { laid, moving } = &mut self.viewport else {
            return false;
        };
        let Moving::Lifted(lift) = moving.as_mut() else {
            return false;
        };
        if by == 0 {
            lift.scrolled = None;
            return false;
        }
        if lift
            .scrolled
            .is_some_and(|then| at.saturating_duration_since(then) < SCROLL)
        {
            return false;
        }
        lift.scrolled = Some(at);
        let was = laid.top;
        laid.top = laid.top.saturating_add_signed(by);
        laid.top != was
    }

    fn lines(&self) -> usize {
        self.rows.total_lines()
    }

    fn row_at(&self, line: usize) -> Option<usize> {
        for placed in self.rows.placed() {
            if line < placed.first {
                return None;
            }
            if line < placed.end {
                return Some(placed.at);
            }
        }
        None
    }

    fn highlight(&self) -> Highlight {
        if self.keys.held() {
            return Highlight::Lit(self.lit_index());
        }
        let row = self.here_row.as_ref().and_then(|spot| self.row_of(spot));
        row.map_or(Highlight::Off, Highlight::Resting)
    }

    fn lifted_landing_at(&self, top: usize) -> Option<(Spans, Range<usize>)> {
        match self.viewport.moving() {
            Some(Moving::Lifted(Lift {
                lifted, line, over, ..
            })) => self.landing(lifted, *line, *over, top),
            Some(Moving::Still | Moving::Down { .. } | Moving::Sweeping(_) | Moving::Swept(..))
            | None => None,
        }
    }

    fn layout_with(
        &self,
        area: Rect,
        top: usize,
        geometry: NotesGeometry,
        landed: Option<&[usize]>,
        notes: Notes,
        buttons: Spots<aloud::Button>,
    ) -> Layout {
        assert!(
            self.rows.len() <= ROWS_MAX,
            "sidebar rows stay within their upper bound"
        );
        let rows = self
            .rows
            .placed_in(landed)
            .map(|placed| (placed.row.spot(), placed.height()))
            .collect();
        let aloud_buttons = buttons.down(geometry.notes_from).placed(inside(area));
        Layout {
            area,
            room: geometry.room,
            top,
            rows,
            notes_y: geometry.notes_y,
            notes: notes.into_parts().2,
            aloud_buttons,
        }
    }

    fn relayout(&mut self) {
        self.place_making();
        if let Some(area) = self.viewport.expanded_area() {
            self.relayout_at(area);
        }
    }

    fn relayout_at(&mut self, area: Rect) {
        assert!(
            self.rows.len() <= ROWS_MAX,
            "sidebar rows stay within their upper bound"
        );
        let width = usize::from(area.width.saturating_sub(1));
        let height = usize::from(area.height);
        let NotesAt { notes, buttons, .. } = self.notes_at(width, height, SpinnerFrame::REST);
        let geometry = notes_geometry(area, notes.len());
        let mut top = self.viewport.top();
        let top_before = top;
        let mut landing = self.lifted_landing_at(top);
        let lifted = landing.is_some();
        match self.highlight() {
            Highlight::Lit(at) => {
                if let Some(at) = at
                    && !lifted
                {
                    reveal(&self.rows, &mut top, at, geometry.room);
                }
                self.revealed = None;
            }
            Highlight::Resting(at) if self.revealed != self.here_row => {
                reveal(&self.rows, &mut top, at, geometry.room);
                self.revealed.clone_from(&self.here_row);
            }
            Highlight::Resting(_) | Highlight::Off => {}
        }
        let mut landed = landing
            .as_ref()
            .map(|(spans, _)| self.landed(&spans.rows()));
        top = top.min(
            self.rows
                .total_lines_in(landed.as_deref())
                .saturating_sub(1),
        );
        if top != top_before && lifted {
            landing = self.lifted_landing_at(top);
            landed = landing
                .as_ref()
                .map(|(spans, _)| self.landed(&spans.rows()));
            top = top.min(
                self.rows
                    .total_lines_in(landed.as_deref())
                    .saturating_sub(1),
            );
        }
        let laid = self.layout_with(area, top, geometry, landed.as_deref(), notes, buttons);
        let mut moving = match &mut self.viewport {
            Viewport::Collapsed { .. } => Box::new(Moving::Still),
            Viewport::Expanded { moving, .. } => std::mem::take(moving),
        };
        if matches!(moving.as_ref(), Moving::Swept(sweep, under) if !under.keeps(*sweep, &laid)) {
            *moving = Moving::Still;
        }
        assert_eq!(laid.area, area, "relayout keeps the requested area");
        assert!(
            !matches!(moving.as_ref(), Moving::Swept(sweep, under) if !under.keeps(*sweep, &laid)),
            "relayout clears any stale sweep"
        );
        self.viewport = Viewport::Expanded { laid, moving };
        self.refresh_flash();
    }

    fn draw(&self, buffer: &mut Buffer, framed: Rect, wall: SystemTime) -> (Drawn, Cadence) {
        let area = framed_rows(framed);
        let drawn = match &self.viewport {
            Viewport::Collapsed {
                area: collapsed, ..
            } => {
                assert_eq!(
                    *collapsed, area,
                    "the sidebar is collapsed for the area it draws into"
                );
                self.draw_collapsed_rows(buffer, area);
                (Drawn::Nothing, Cadence::default())
            }
            Viewport::Expanded { laid, moving } => {
                assert_eq!(
                    laid.area, area,
                    "the sidebar is placed for the area it draws into"
                );
                self.draw_rows_painted(buffer, laid, moving, wall)
            }
        };
        self.frame(buffer, framed);
        drawn
    }

    #[cfg(test)]
    fn draw_rows(&self, buffer: &mut Buffer, area: Rect, wall: SystemTime) -> Drawn {
        let Viewport::Expanded { laid, moving } = &self.viewport else {
            unreachable!("an expanded sidebar is placed before draw_rows");
        };
        assert_eq!(
            laid.area, area,
            "the sidebar is placed for the area it draws into"
        );
        self.draw_rows_painted(buffer, laid, moving, wall).0
    }

    fn rendered(&self, laid: &Layout, moving: &Moving, wall: SystemTime) -> Rendered {
        assert!(
            self.rows.len() <= ROWS_MAX,
            "sidebar rows stay within their upper bound"
        );
        let area = laid.area;
        let top = laid.top;
        let width = usize::from(area.width.saturating_sub(1));
        let height = usize::from(area.height);
        let spinner_frame = SpinnerFrame::at(wall);
        let NotesAt {
            notes,
            bottom: spotted,
            buttons,
        } = self.notes_at(width, height, spinner_frame);
        let geometry = notes_geometry(area, notes.len());
        let room = geometry.room;
        let highlight = self.highlight();
        let landing = match moving {
            Moving::Lifted(Lift {
                lifted, line, over, ..
            }) => self.landing(lifted, *line, *over, top),
            Moving::Still | Moving::Down { .. } | Moving::Sweeping(_) | Moving::Swept(..) => None,
        };
        let lifted = landing.is_some();
        let lit = match (&landing, highlight) {
            (Some((_, lifted)), _) => Some((lifted.clone(), None, LIT)),
            (None, Highlight::Lit(at)) => {
                let held = self.selected().map(|(spans, held)| {
                    let rows = spans.rows();
                    (rows[held.start].start..rows[held.end - 1].end, None)
                });
                let one = at.map(|at| (at..at + 1, self.home_row(at)));
                held.or(one).map(|(rows, home)| (rows, home, LIT))
            }
            (None, Highlight::Resting(at)) => Some((at..at + 1, self.home_row(at), RESTING)),
            (None, Highlight::Off) => None,
        };
        let landed = landing
            .as_ref()
            .map(|(spans, _)| self.landed(&spans.rows()));
        let count = landed.as_ref().map_or(self.rows.len(), Vec::len);
        assert_eq!(
            laid.rows.len(),
            count,
            "the sidebar's laid-out row count matches its state before drawing"
        );
        let inside = inside(area);
        assert_eq!(
            laid.room, room,
            "the sidebar's laid-out room matches its state before drawing"
        );
        let shown = top..top + room;
        let mut drawn: Vec<Line<'static>> = Vec::with_capacity(room);
        let mut numbers = Vec::new();
        let mut cuts = Vec::new();
        let mut marks = Vec::with_capacity(count);
        let mut end = 0;
        for placed in self.rows.placed_in(landed.as_deref()) {
            let at = placed.at;
            let row = placed.row;
            let (laid_spot, laid_height) = &laid.rows[placed.index];
            assert!(
                row.is_spot(laid_spot),
                "each rendered row matches its laid-out spot"
            );
            assert_eq!(
                *laid_height,
                placed.height(),
                "each rendered row matches its laid-out height"
            );
            let first = placed.first;
            end = placed.end;
            if end <= shown.start {
                continue;
            }
            if first >= shown.end {
                continue;
            }
            let lights = |(rows, home, _): &&(Range<usize>, Option<usize>, Color)| {
                rows.contains(&at) || *home == Some(at)
            };
            let on = lit.as_ref().filter(lights);
            let background = on.map(|(_, _, background)| *background);
            let row_flash = self.flash().map(|session| match FlashRow::of(row) {
                Some(flash_row) => session.row_lookup(&flash_row.id()),
                None => flash::RowLookup::Dimmed,
            });
            let RowLines {
                lines: row_drawn,
                numbers: row_numbers,
                cuts: row_cuts,
                spinner_visible,
            } = row_lines(row, width, spinner_frame, wall, row_flash);
            assert_eq!(row_drawn.len(), row.own(), "a row draws the lines it takes");
            if !lifted {
                numbers.extend(row_numbers.into_iter().map(|number| NumberAt {
                    line: first + number.line,
                    ..number
                }));
            }
            let since = row.since();
            if spinner_visible || since.is_some() {
                marks.push(RowMark {
                    line: first,
                    spinning: spinner_visible,
                    since,
                });
            }
            cuts.extend(row_cuts.into_iter().map(|cut| CutAt {
                line: first + cut.line,
                ..cut
            }));
            let from = first.max(shown.start);
            assert!(
                drawn.len() <= from - shown.start,
                "rows are drawn top to bottom"
            );
            drawn.resize(from - shown.start, Line::default());
            let on_screen = row_drawn
                .into_iter()
                .skip(from - first)
                .take(shown.end - from);
            for mut drawn_line in on_screen {
                if let Some(background) = background {
                    drawn_line = drawn_line.patch_style(Style::new().bg(background));
                }
                drawn.push(drawn_line);
            }
            assert!(drawn.len() <= room, "only the lines in room are drawn");
        }
        assert_eq!(
            top,
            top.min(end.saturating_sub(1)),
            "the scroll offset is clamped before drawing"
        );
        assert_eq!(
            laid.notes_y, geometry.notes_y,
            "the sidebar's laid-out notes row matches its state before drawing"
        );
        assert_eq!(
            laid.notes,
            notes.said(),
            "the sidebar's laid-out notes match its state before drawing"
        );
        assert_eq!(
            laid.aloud_buttons,
            buttons.down(geometry.notes_from).placed(inside),
            "the sidebar's laid-out aloud buttons match its state before drawing"
        );
        assert!(
            !matches!(moving, Moving::Swept(sweep, under) if !under.keeps(*sweep, laid)),
            "a stale sweep is cleared before drawing"
        );
        let notes_visible = height - geometry.notes_from;
        let cadence = if width == 0 {
            Cadence::default()
        } else {
            draw_rows_painted_cadence(&CadenceInput {
                marks: &marks,
                shown: &shown,
                notes_spinners: notes.spinners(),
                notes_visible,
                wall,
            })
        };
        let (note_lines, note_goes_on, _) = notes.into_parts();
        let title_spinner_frame = if cadence.spinning() {
            spinner_frame
        } else {
            SpinnerFrame::REST
        };
        let mut lines: Vec<Line<'static>> = Vec::with_capacity(height);
        lines.extend(self.top(width, title_spinner_frame));
        if self.host.is_none() {
            let waiting = if self.away.is_some() {
                ""
            } else {
                "asking luned…"
            };
            lines.push(Line::styled(
                format!(" {waiting}"),
                Style::new().add_modifier(Modifier::DIM),
            ));
        } else if self.rows.is_empty() {
            assert!(self.typed(), "only a search hides this machine's row");
            lines.push(Line::styled(
                " no match",
                Style::new().add_modifier(Modifier::DIM),
            ));
        }
        lines.extend(drawn);
        lines.resize(geometry.notes_from, Line::default());
        let joins = note_goes_on
            .iter()
            .map(|line| {
                (
                    geometry.notes_from + line,
                    Continuation {
                        join: Join::Tight,
                        indent: 1,
                    },
                )
            })
            .collect();
        lines.extend(note_lines);
        let mut spots = Spots::default();
        let mut cut_spots = Spots::default();
        for NumberAt {
            line,
            columns,
            link,
        } in numbers
        {
            if shown.contains(&line) {
                spots.add(HEADER + line - top, columns, link);
            }
        }
        for CutAt { line, column, took } in cuts {
            if shown.contains(&line) {
                cut_spots.add(HEADER + line - top, column..column + 1, took);
            }
        }
        let drawn = Drawn::Sidebar {
            numbers: spots.placed(inside),
            bottom: spotted.placed(geometry.notes_from, inside),
        };
        Rendered {
            lines,
            joins,
            cuts: cut_spots,
            drawn,
            cadence,
        }
    }

    fn draw_rows_painted(
        &self,
        buffer: &mut Buffer,
        laid: &Layout,
        moving: &Moving,
        wall: SystemTime,
    ) -> (Drawn, Cadence) {
        let area = laid.area;
        let rendered = self.rendered(laid, moving, wall);
        put(buffer, area, &rendered.lines, self.framing());
        if let Some(within) = NonEmptyRect::of(inside(area))
            && let Moving::Sweeping(sweep) | Moving::Swept(sweep, _) = moving
        {
            sweep.draw(buffer, within);
        }
        (rendered.drawn, rendered.cadence)
    }

    fn draw_collapsed_rows(&self, buffer: &mut Buffer, area: Rect) {
        assert!(
            matches!(self.viewport, Viewport::Collapsed { area: collapsed, .. } if collapsed == area),
            "a collapsed sidebar is collapsed for the area it draws into"
        );
        let width = usize::from(area.width.saturating_sub(1));
        let rule = if self.away.is_some() {
            Style::new().fg(ERROR)
        } else if self.image_going.is_some() {
            Style::new().fg(NAME)
        } else {
            Style::new().fg(moonlight::MUTE)
        };
        let mut lines = vec![Line::styled(RULE.repeat(width), rule), Line::default()];
        for (count, (glyph, style)) in tallies(self.counts, SpinnerFrame::REST) {
            if count == 0 {
                continue;
            }
            let count = cut(&count.to_string(), width.saturating_sub(glyph.width()));
            lines.push(Line::from(vec![
                Span::styled(glyph, style),
                Span::styled(count, style),
            ]));
        }
        if self.aloud.as_ref().is_some_and(aloud::Shown::paused) {
            lines.push(Line::styled(aloud::PLAY, Style::new().fg(ACCENT)));
        }
        assert!(
            lines.len() <= HEADER + TALLIES_MAX + 1,
            "collapsed sidebar lines fit header, tallies, and play mark"
        );
        put(buffer, area, &lines, self.framing());
    }

    fn top(&self, width: usize, spinner_frame: SpinnerFrame) -> [Line<'static>; HEADER] {
        [self.title(width, spinner_frame), Line::default()]
    }

    fn frame(&self, buffer: &mut Buffer, framed: Rect) {
        let inside = buffer.area.intersection(framed);
        assert_eq!(inside, framed, "the sidebar is framed inside the buffer");
        let framing = self.framing();
        border(buffer, framed, framed, "", framing, framing);
    }

    fn framing(&self) -> Style {
        if self.has_keys() {
            Style::new().fg(ACCENT)
        } else {
            Style::new().fg(moonlight::LIFTED)
        }
    }

    fn title(&self, width: usize, spinner_frame: SpinnerFrame) -> Line<'static> {
        let focused = self.has_keys();
        let dim = Style::new().fg(moonlight::MUTE);
        let moon = if self.away.is_some() {
            Style::new().fg(ERROR)
        } else if focused {
            Style::new().fg(ACCENT)
        } else {
            dim
        };
        let name = if focused {
            Style::new().fg(moonlight::TEXT)
        } else {
            dim
        };
        let Counts {
            projects, waiting, ..
        } = self.counts;
        let mut counts: Vec<Span<'static>> = Vec::new();
        let waits = (waiting, Mark::Waiting.glyph(SpinnerFrame::REST));
        for (count, (glyph, style)) in
            std::iter::once(waits).chain(tallies(self.counts, spinner_frame))
        {
            if count == 0 {
                continue;
            }
            if !counts.is_empty() {
                counts.push(Span::raw("  "));
            }
            counts.push(Span::styled(glyph, style));
            counts.push(Span::styled(count.to_string(), style));
        }
        let counted: usize = counts.iter().map(|span| span.content.width()).sum();
        let lead = format!(" {MOON} ");
        let named = lead.width() + menu::TITLE.width();
        let word = match projects {
            0 => String::new(),
            1 => "  1 project".to_owned(),
            n => format!("  {n} projects"),
        };
        let fits = named + word.width() + TITLE_GAP_MIN + counted + TRAILING <= width;
        let word = if fits { word } else { String::new() };
        let used = named + word.width() + counted;
        let gap = width.saturating_sub(used + TRAILING);
        let mut spans = vec![
            Span::styled(lead, moon),
            Span::styled(menu::TITLE, name.add_modifier(Modifier::BOLD)),
            Span::styled(word, dim),
            Span::raw(" ".repeat(gap)),
        ];
        spans.extend(counts);
        let line = Line::from(spans);
        if used + TRAILING <= width {
            assert_eq!(
                line.width(),
                width - TRAILING,
                "the title fills its row to the margin"
            );
        }
        line
    }

    fn notes_above(
        &self,
        width: usize,
        spinner_frame: SpinnerFrame,
    ) -> (Notes, Spots<aloud::Button>) {
        let mut notes = Notes::default();
        for repository in self.filing.values().take(FILING_MAX) {
            let filing = format!("Filing an issue in {repository}…");
            notes.wait(&filing, width, Style::new().fg(NAME), spinner_frame);
        }
        let extra_filing = self.filing.len().saturating_sub(FILING_MAX);
        if extra_filing > 0 {
            let noun = if extra_filing == 1 { "issue" } else { "issues" };
            let more = format!("…and {extra_filing} more {noun} filing");
            notes.say(&more, width, Style::new().fg(NAME));
        }
        if let Some(to) = &self.image_going {
            let going = format!("image on its way to {to}");
            notes.say(&going, width, Style::new().fg(NAME));
        }
        for working in self.modes.working_values() {
            notes.wait(
                &working.doing(),
                width,
                Style::new().fg(NAME),
                spinner_frame,
            );
        }
        let mut buttons = Spots::default();
        if let Some(aloud) = &self.aloud
            && notes.remaining() > 0
        {
            let (line, spots) = aloud.line(width);
            if let Some(at) = notes.push_line(line) {
                buttons = spots.down(at);
            }
        }
        (notes, buttons)
    }

    fn bottom_room(&self) -> usize {
        let Some(area) = self.viewport.expanded_area() else {
            return 0;
        };
        let width = usize::from(area.width.saturating_sub(1));
        let height = usize::from(area.height);
        let (notes, _) = self.notes_above(width, SpinnerFrame::REST);
        height
            .saturating_sub(HEADER + 1 + notes.len())
            .min(notes.remaining())
    }

    fn notes_at(&self, width: usize, height: usize, spinner_frame: SpinnerFrame) -> NotesAt {
        let (mut notes, buttons) = self.notes_above(width, spinner_frame);
        let room = height
            .saturating_sub(HEADER + 1 + notes.len())
            .min(notes.remaining());
        let above = notes.len();
        let spotted = match self.bottom() {
            Bottom::Menu(menu) => {
                let (lines, spots, spinner) = menu.lines(width, room, spinner_frame);
                let added = notes.extend_bottom(lines, spinner, width);
                SidebarBottom::Menu {
                    number: menu.number(),
                    spots: spots.first(added).down(above),
                }
            }
            Bottom::Search(search) => {
                let (lines, spots) = self.searching(search, width, room);
                let added = notes.extend_bottom(lines, None, width);
                SidebarBottom::Keys(Keyed::Search, spots.first(added).down(above))
            }
            Bottom::Flash(session) => {
                let (lines, spots) = self.flashing(session, width, room);
                let added = notes.extend_bottom(lines, None, width);
                SidebarBottom::Keys(Keyed::Flash, spots.first(added).down(above))
            }
            Bottom::Hint => {
                if room >= 1 {
                    let (line, spots) = menu::sidebar_hint(width);
                    let added = notes.extend_bottom(vec![line], None, width);
                    SidebarBottom::Keys(Keyed::Legend, spots.first(added).down(above))
                } else {
                    SidebarBottom::Nothing
                }
            }
            Bottom::Keys(title, keys) => {
                let (lines, spots) = menu::shortcuts(title, keys, width, room);
                let added = notes.extend_bottom(lines, None, width);
                SidebarBottom::Keys(Keyed::Legend, spots.first(added).down(above))
            }
            Bottom::AllKeys(all) => {
                let (lines, spots) = all.lines(width, room);
                let added = notes.extend_bottom(lines, None, width);
                SidebarBottom::Keys(Keyed::Legend, spots.first(added).down(above))
            }
            Bottom::Nothing => SidebarBottom::Nothing,
        };
        NotesAt {
            notes,
            bottom: spotted,
            buttons,
        }
    }

    fn searching(
        &self,
        search: &Search,
        width: usize,
        room: usize,
    ) -> (Vec<Line<'static>>, Spots<KeyEvent>) {
        let (term, counted) = match search.term() {
            None => ("", String::new()),
            Some(term) => {
                let found = self.rows.iter().filter(|row| {
                    matches!(
                        row,
                        Row::View { .. } | Row::Sleeping { .. } | Row::NonTerminal { .. }
                    )
                });
                (
                    term.as_str(),
                    format!("{}/{}", found.count(), self.counts.views),
                )
            }
        };
        let mut lines = Vec::with_capacity(3);
        if room >= 2 {
            lines.push(menu::rule(Action::Search.name(), &counted, width));
        }
        lines.extend((room >= 1).then(|| query(term, width)));
        if room < 3 || !self.has_keys() {
            return (lines, Spots::default());
        }
        let (keys, spots) = menu::keyed(width, &[(Hint::Enter, "Go"), (Hint::Esc, "Close")]);
        let at = lines.len();
        lines.push(keys);
        (lines, spots.down(at))
    }

    fn flashing(
        &self,
        session: &flash::Session,
        width: usize,
        room: usize,
    ) -> (Vec<Line<'static>>, Spots<KeyEvent>) {
        let matched = session.matched_count();
        let total = session.total_count();
        let counted = if session.typed().is_empty() && session.lead().is_none() {
            total.to_string()
        } else {
            format!("{matched}/{total}")
        };
        let mut lines = Vec::with_capacity(3);
        if room >= 2 {
            lines.push(menu::rule("Flash", &counted, width));
        }
        if room >= 1 {
            let prompt = match session.lead() {
                Some(lead) if session.typed().is_empty() => format!("[{lead}…]"),
                Some(lead) => format!("{} [{lead}…]", session.typed()),
                None => session.typed().to_owned(),
            };
            lines.push(query(&prompt, width));
        }
        if room < 3 || !self.has_keys() {
            assert!(lines.len() <= room.min(3));
            return (lines, Spots::default());
        }
        let (keys, spots) = flash_hint_line(width);
        let at = lines.len();
        lines.push(keys);
        assert!(lines.len() <= room.min(3));
        (lines, spots.down(at))
    }

    fn bottom(&self) -> Bottom<'_> {
        match self.modes.mode() {
            Mode::Menu(Placed::Sidebar, menu) => Bottom::Menu(menu),
            Mode::Search(search) => Bottom::Search(search),
            Mode::Flash(active) => Bottom::Flash(&active.session),
            _ if !self.has_keys() => Bottom::Nothing,
            Mode::Pending(Pending::AllKeys(all)) => Bottom::AllKeys(all),
            Mode::Pending(Pending::Chord(lead, ChordWait::Shown)) => {
                let (title, keys) = lead.keys();
                Bottom::Keys(title, keys)
            }
            Mode::Reorder(Movable::View(..)) => {
                Bottom::Keys(Action::Reorder.name(), &SELECTED_TERMINAL_KEYS)
            }
            Mode::Reorder(Movable::Project(..) | Movable::Worktree(..)) => {
                Bottom::Keys(Action::Reorder.name(), &SELECTED_KEYS)
            }
            Mode::Idle | Mode::Pending(Pending::Chord(_, ChordWait::Until(_))) => Bottom::Hint,
            Mode::Menu(Placed::Afloat, _) => Bottom::Nothing,
        }
    }
}

fn says(standing: &mut Vec<(Topic, Level, Said)>, topic: Topic, level: Level, text: String) {
    if let Some(text) = Said::new(text) {
        standing.push((topic, level, text));
    }
}

fn reveal(rows: &Rows, top: &mut usize, at: usize, room: usize) {
    let start = rows.line_of(at);
    let end = start + rows.height_at(at);
    if end - start > room {
        *top = end.saturating_sub(room);
    } else if start < *top {
        *top = start;
    } else if end > *top + room {
        *top = end.saturating_sub(room);
    }
    if end - start <= room {
        assert!(*top <= start);
        assert!(end <= *top + room);
    }
}

enum Bottom<'a> {
    Menu(&'a Menu),
    Search(&'a Search),
    Flash(&'a flash::Session),
    Hint,
    Keys(&'static str, &'static [(Label, &'static str)]),
    AllKeys(&'a AllKeys),
    Nothing,
}

struct RowMark {
    line: usize,
    spinning: bool,
    since: Option<SystemTime>,
}

struct CadenceInput<'a> {
    marks: &'a [RowMark],
    shown: &'a Range<usize>,
    notes_spinners: &'a [usize],
    notes_visible: usize,
    wall: SystemTime,
}

fn draw_rows_painted_cadence(input: &CadenceInput<'_>) -> Cadence {
    assert!(
        input.marks.len() <= ROWS_MAX,
        "sidebar cadence marks stay within ROWS_MAX"
    );
    assert!(
        input.notes_spinners.len() <= NOTES_SPINNERS_MAX,
        "note spinners stay within NOTES_SPINNERS_MAX"
    );
    let mut cadence = Cadence::default();
    for mark in input.marks {
        if input.shown.contains(&mark.line) {
            if mark.spinning {
                cadence.spin();
            }
            if let Some(since) = mark.since {
                cadence.age(since, input.wall);
            }
        }
    }
    if input
        .notes_spinners
        .iter()
        .any(|&line| line < input.notes_visible)
    {
        cadence.spin();
    }
    cadence
}

fn tallies(counts: Counts, spinner_frame: SpinnerFrame) -> [(usize, (String, Style)); TALLIES_MAX] {
    let dot = dot();
    [
        (counts.new, (dot.content.into_owned(), dot.style)),
        (counts.busy, Mark::Busy.glyph(spinner_frame)),
        (counts.shell, Mark::Shell.glyph(SpinnerFrame::REST)),
    ]
}

fn framed_rows(framed: Rect) -> Rect {
    let x = framed.x.saturating_add(1).min(framed.right());
    let y = framed.y.saturating_add(1).min(framed.bottom());
    let width = framed.right() - x;
    let height = framed.bottom().saturating_sub(1).max(y) - y;
    let rows = Rect {
        x,
        y,
        width,
        height,
    };
    assert_eq!(
        rows.right(),
        framed.right(),
        "the rows share the frame's right column"
    );
    let height = framed.height.saturating_sub(2);
    assert_eq!(rows.height, height, "the frame takes a row above and below");
    assert!(
        framed.y <= rows.y && rows.bottom() <= framed.bottom(),
        "the rows are in the frame"
    );
    rows
}

pub fn edge(area: Rect) -> Option<u16> {
    area.width.checked_sub(1).map(|last| area.x + last)
}

fn inside(area: Rect) -> Rect {
    Rect {
        width: area.width.saturating_sub(1),
        ..area
    }
}

fn put(buffer: &mut Buffer, area: Rect, lines: &[Line<'static>], framing: Style) {
    buffer.set_style(area, Style::reset().fg(moonlight::TEXT));
    for (line, y) in lines.iter().zip(area.top()..area.bottom()) {
        buffer.set_line(area.x, y, line, area.width.saturating_sub(1));
    }
    if let Some(x) = edge(area) {
        for y in area.top()..area.bottom() {
            buffer.set_string(x, y, EDGE, framing);
        }
    }
}

pub fn query(term: &str, width: usize) -> Line<'static> {
    let typed = tail(&format!("{term}_"), width.saturating_sub(1));
    Line::from(vec![
        Span::raw(" "),
        Span::styled(typed, Style::new().fg(ACCENT)),
    ])
}

fn flash_hint_line(width: usize) -> (Line<'static>, Spots<KeyEvent>) {
    let room = width.saturating_sub(1);
    let dim = Style::new().add_modifier(Modifier::DIM);
    let accent = Style::new().fg(ACCENT);
    let esc_event = KeyEvent::new(KeyCode::Esc, KeyModifiers::NONE);
    let candidates: [&[(&str, &str, bool)]; 4] = [
        &[
            ("a-z", " Show", false),
            ("A-Z", " Insert", false),
            ("Esc", " Close", true),
        ],
        &[("a-z", " Show", false), ("Esc", " Close", true)],
        &[("Esc", " Close", true)],
        &[("Esc", "", true)],
    ];
    let separator = " · ";
    let measure = |items: &[(&str, &str, bool)]| -> usize {
        items
            .iter()
            .enumerate()
            .map(|(at, (key, description, _))| {
                (if at > 0 { separator.width() } else { 0 }) + key.width() + description.width()
            })
            .sum()
    };
    let chosen = candidates
        .into_iter()
        .find(|items| measure(items) <= room)
        .unwrap_or(candidates[3]);
    assert_ne!(chosen, []);
    let mut spans = vec![Span::raw(" ")];
    let mut spots = Spots::default();
    let mut column = 1usize;
    for (at, (key, description, clickable)) in chosen.iter().enumerate() {
        if at > 0 {
            spans.push(Span::styled(separator, dim));
            column += separator.width();
        }
        let start = column;
        spans.push(Span::styled((*key).to_owned(), accent));
        column += key.width();
        if !description.is_empty() {
            spans.push(Span::styled((*description).to_owned(), dim));
            column += description.width();
        }
        if *clickable {
            assert!(start < column);
            spots.add(0, start..column, esc_event);
        }
    }
    (Line::from(spans), spots)
}

fn pull_requests(pull_requests: &[luned::api::PullRequest]) -> HashMap<&str, PullRequest> {
    ParsedPullRequests::of_api(pull_requests).by_dir
}

fn issues(issues: &[luned::api::Issue]) -> HashMap<&str, Issue> {
    ParsedIssues::of_api(issues).by_dir
}

fn git_statuses(statuses: &[luned::api::GitStatus]) -> HashMap<&str, GitStatus> {
    ParsedGitStatuses::of_api(statuses).by_dir
}

fn anomaly_note(machine: &Machine, why: &str) -> String {
    match machine {
        Machine::Local => format!("local: {why}"),
        Machine::Remote(destination) => format!("{destination}: {why}"),
    }
}

fn pull_request_link(pulls: &HashMap<&str, PullRequest>, dir: &str) -> Option<Link> {
    Link::of_pull(&pulls.get(dir)?.page)
}

fn moved<T: Clone>(items: &[T], taken: Range<usize>, to: usize) -> Vec<T> {
    let left = items
        .iter()
        .enumerate()
        .filter(|(at, _)| !taken.contains(at));
    let mut moved: Vec<T> = left.map(|(_, item)| item.clone()).collect();
    moved.splice(to..to, items[taken].iter().cloned());
    moved
}

fn transcript(agent: &Agent) -> Transcript {
    let Some(harness) = agents::of(agent) else {
        return Transcript::NotRead("it runs in a harness this lune does not know");
    };
    if let Some(why) = harness.topics().unread_why() {
        return Transcript::NotRead(why);
    }
    agent
        .session_id
        .as_deref()
        .and_then(SessionId::parse)
        .map_or(Transcript::Unnamed, Transcript::Named)
}

fn remote_machine_name(machine: &Machine) -> Option<String> {
    match machine {
        Machine::Local => None,
        Machine::Remote(destination) => Some(destination.to_string()),
    }
}

fn fresh_cached_usage(
    (harness, usage): &(agents::Harness, AgentUsage),
    wall: SystemTime,
) -> Option<(agents::Harness, AgentUsage)> {
    let windows: Vec<_> = usage.running(wall).cloned().collect();
    AgentUsage::new(windows, None).map(|usage| (*harness, usage))
}

fn build_worktree_status(
    worktree: &KnownWorktree,
    seen: Option<&Seen<'_>>,
) -> statusbar::WorktreeInfo {
    let dir = worktree.folder.as_str();
    let statuses = seen
        .map(|s| git_statuses(s.git_statuses))
        .unwrap_or_default();
    let pulls = seen
        .map(|s| pull_requests(s.pull_requests))
        .unwrap_or_default();
    let issues = seen.map(|s| issues(s.issues)).unwrap_or_default();
    let co = statuses
        .get(dir)
        .and_then(|status| checkout(status, pulls.get(dir), issues.get(dir)));
    let branch = co
        .as_ref()
        .filter(|checkout| checkout.branch != worktree.name)
        .map(|checkout| checkout.branch.as_str().to_owned());
    let git_status = co
        .as_ref()
        .map(|checkout| checkout.status.clone())
        .unwrap_or_default();
    let changed = co.as_ref().and_then(|checkout| checkout.changed);
    let pull_request = co
        .as_ref()
        .and_then(|checkout| checkout.pull_request.as_ref())
        .map(|pr| {
            let (verdict, conflicting, stale) = match pr.state {
                NumberedState::Open {
                    checks,
                    conflicting,
                    stale,
                    ..
                } => (checks, conflicting, stale),
                NumberedState::Merged => (None, false, false),
            };
            statusbar::PullRequestInfo {
                number: pr.number(),
                link: pr.link(),
                colour: pr.colour(),
                verdict,
                conflicting,
                stale,
            }
        });
    let issue = co
        .as_ref()
        .and_then(|checkout| checkout.issue.as_ref())
        .map(|issue| issue.0.clone());
    statusbar::WorktreeInfo {
        name: worktree.name.as_str().to_owned(),
        branch,
        git_status,
        changed,
        pull_request,
        issue,
        missing: worktree.seen == projects::Seen::Missing,
    }
}

fn build_view_status(
    focused: Option<&FocusedView>,
    worktree: Option<&KnownWorktree>,
    seen: Option<&Seen<'_>>,
    wall: SystemTime,
) -> Option<statusbar::ViewInfo> {
    let focused = focused?;
    match focused {
        FocusedView::Welcome => Some(statusbar::ViewInfo::plain("welcome".to_owned())),
        FocusedView::Dashboard => Some(statusbar::ViewInfo::labeled(
            Some(icons::DASHBOARD),
            crate::dashboard::TAB.to_owned(),
        )),
        FocusedView::Review { title } | FocusedView::Findings { title } => Some(
            statusbar::ViewInfo::labeled(Some(icons::GIT), title.clone()),
        ),
        FocusedView::Sleeping { id, harness } => {
            let sleeping = worktree?.sleeping().find(|term| term.id == *id);
            let label =
                sleeping.map_or_else(|| harness.program().to_owned(), SleepingTerminal::label);
            let since = sleeping.map(|term| term.since);
            Some(statusbar::ViewInfo {
                marked: Some(statusbar::ViewMarked {
                    mark: LiveMark::Sleeping,
                    since,
                }),
                icon: Some(icons::harness(*harness)),
                label,
                harness: Some(*harness),
                telemetry: None,
            })
        }
        FocusedView::Terminal { id, key } => {
            let terminal = worktree?
                .found()
                .find(|term| key.is_some_and(|key| term.key == key) || term.id == *id)?;
            let seated = seen.map(Seen::seated).unwrap_or_default();
            if let Some(agent) = seated.get(&terminal.key).copied() {
                let harness = agents::of(agent);
                let icon = icons::agent(agent.runs_in()).and_then(icons::of);
                let view_label = label(Some(agent), terminal);
                let telemetry = agent.parsed_telemetry();
                return Some(statusbar::ViewInfo {
                    marked: Some(statusbar::ViewMarked {
                        mark: LiveMark::of(agent),
                        since: parse_status_since(agent).ok().flatten(),
                    }),
                    icon,
                    label: view_label,
                    harness,
                    telemetry,
                });
            }
            let shell = match &terminal.told {
                Told::Doing(doing) => ShellMark::of_active(doing, wall),
                Told::Unhooked | Told::Unread => None,
            };
            let (marked, ran) = match shell {
                Some((mark, since, ran)) => (
                    Some(statusbar::ViewMarked {
                        mark: mark.into(),
                        since: Some(since),
                    }),
                    ran,
                ),
                None => (None, None),
            };
            let ran = ran.filter(|cmd| !cmd.trim().is_empty());
            let view_label = ran.unwrap_or_else(|| label(None, terminal));
            let icon = terminal
                .command
                .as_deref()
                .and_then(icons::program)
                .and_then(icons::of);
            Some(statusbar::ViewInfo {
                marked,
                icon,
                label: view_label,
                harness: None,
                telemetry: None,
            })
        }
    }
}

fn tray_name(machine: &Machine, project: &ProjectName, worktree: &str) -> String {
    let named = if worktree == project.as_str() {
        project.to_string()
    } else {
        format!("{project}/{worktree}")
    };
    match machine {
        Machine::Local => named,
        Machine::Remote(destination) => format!("{destination}: {named}"),
    }
}

fn label(agent: Option<&Agent>, view: &FoundTerminal) -> String {
    let view_topic = view
        .topic
        .as_deref()
        .map(str::trim)
        .filter(|topic| !topic.is_empty());
    let label = if let Some(agent) = agent {
        let uses_terminal_title =
            agents::of(agent).is_some_and(|harness| harness.topics().has_terminal_title());
        let view_topic = view_topic.filter(|_| uses_terminal_title);
        let topic = agent
            .live_topic()
            .or(view_topic)
            .or_else(|| auto_name(agent));
        let name = given_name(agent).or(topic);
        name.map_or_else(|| cwd_label(&view.cwd), str::to_owned)
    } else if view.ended {
        view_topic.map_or_else(|| cwd_label(&view.cwd), str::to_owned)
    } else {
        let mut words = view
            .command
            .iter()
            .flat_map(|command| command.split_whitespace());
        let program = words
            .next()
            .map(|program| {
                let program = program.rsplit('/').next().unwrap_or(program);
                program.strip_prefix('-').unwrap_or(program)
            })
            .filter(|program| !program.is_empty());
        let uses_terminal_title = program
            .and_then(agents::Harness::from_program)
            .is_some_and(|harness| harness.topics().has_terminal_title());
        if uses_terminal_title && let Some(topic) = view_topic {
            topic.to_owned()
        } else {
            match program {
                Some(program) if !icons::SHELLS.contains(&program) => [program]
                    .into_iter()
                    .chain(words)
                    .collect::<Vec<_>>()
                    .join(" "),
                _ => cwd_label(&view.cwd),
            }
        }
    };
    assert!(!label.trim().is_empty(), "a view label is non-empty");
    label
}

fn cwd_label(cwd: &Dir) -> String {
    let short = short_cwd(cwd.as_str());
    let label = if short.trim().is_empty() {
        cwd.as_str().to_owned()
    } else {
        short
    };
    assert!(!label.trim().is_empty(), "a cwd label is non-empty");
    label
}

fn agent_marked(news: &News, agent: &Agent, key: Key, here: bool) -> (Marked, Option<SystemTime>) {
    let mut marked = Marked::of(agent);
    let done = marked
        .since
        .filter(|_| agent.is_finished_turn() || marked.mark == Mark::Error);
    if !here && news.is_new(key, done) {
        marked.mark = if marked.mark == Mark::Error {
            Mark::Failed
        } else {
            Mark::Finished
        };
    }
    (marked, done)
}

fn status_word(agent: &Agent) -> String {
    match AgentStatus::of_api(agent) {
        AgentStatus::Blocked { .. } => "waiting".to_owned(),
        AgentStatus::Idle => "idle".to_owned(),
        AgentStatus::Stopped => "stopped".to_owned(),
        AgentStatus::Done { .. } => "done".to_owned(),
        AgentStatus::Working => "busy".to_owned(),
        AgentStatus::Error { .. } => "error".to_owned(),
        AgentStatus::Shell => "shell".to_owned(),
        AgentStatus::Other(word) => word.into(),
        AgentStatus::Unreported => "unreported".to_owned(),
    }
}

fn given_name(agent: &Agent) -> Option<&str> {
    agent.name.as_ref()?.given()
}

fn auto_name(agent: &Agent) -> Option<&str> {
    agent.name.as_ref()?.auto()
}

pub fn short_cwd(path: &str) -> String {
    let parts: Vec<&str> = path.split('/').filter(|part| !part.is_empty()).collect();
    match parts.as_slice() {
        [] => path.to_owned(),
        [only] => (*only).to_owned(),
        [.., parent, base] => format!("{parent}/{base}"),
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub struct Fit {
    exact: bool,
    score: Score,
}

pub struct Finder {
    fuzzy: Fuzzy,
    anywhere: Fuzzy,
    lower: String,
}

impl Finder {
    #[must_use]
    pub fn of(typed: &str, typos: Typos) -> Option<Self> {
        (!typed.is_empty()).then(|| Finder {
            fuzzy: Fuzzy::new(typed, typos),
            anywhere: Fuzzy::anywhere(typed, typos),
            lower: typed.to_lowercase(),
        })
    }

    #[must_use]
    fn of_term(term: &SearchTerm, typos: Typos) -> Self {
        let typed = term.as_str();
        Finder {
            fuzzy: Fuzzy::new(typed, typos),
            anywhere: Fuzzy::anywhere(typed, typos),
            lower: typed.to_lowercase(),
        }
    }

    #[must_use]
    pub fn term(&self) -> &str {
        &self.lower
    }

    fn session(&self, name: &str) -> Option<(Fit, Vec<usize>)> {
        self.find(name, &[])
    }

    fn worktree(
        &self,
        name: &str,
        branch: Option<&str>,
        folder: &str,
    ) -> Option<(Fit, Vec<usize>)> {
        let folder = short_cwd(folder);
        self.find(name, &[branch, Some(folder.as_str())])
    }

    fn view(
        &self,
        label: &str,
        branch: Option<&str>,
        worktree: &str,
        cwd: &str,
    ) -> Option<(Fit, Vec<usize>)> {
        let cwd = short_cwd(cwd);
        self.find(label, &[branch, Some(worktree), Some(cwd.as_str())])
    }

    #[must_use]
    pub fn find(&self, shown: &str, also: &[Option<&str>]) -> Option<(Fit, Vec<usize>)> {
        self.find_own(shown, None, also)
    }

    #[must_use]
    pub fn find_own(
        &self,
        shown: &str,
        own: Option<&str>,
        also: &[Option<&str>],
    ) -> Option<(Fit, Vec<usize>)> {
        assert!(
            own.is_none_or(|own| shown.ends_with(own)),
            "own name is a suffix of shown"
        );
        let own = own.filter(|own| *own != shown);
        let best = |fuzzy: &Fuzzy| {
            also.iter()
                .flatten()
                .filter_map(|text| fuzzy.score(text))
                .max()
        };
        let other = best(&self.fuzzy);
        let Some((score, hits)) = self.fuzzy.hits(shown) else {
            return Some((
                Fit {
                    exact: false,
                    score: other?,
                },
                Vec::new(),
            ));
        };
        let exact = shown.to_lowercase() == self.lower
            || own.is_some_and(|own| own.to_lowercase() == self.lower);
        let shown_score = own
            .and_then(|own| self.fuzzy.score(own))
            .map_or(score, |own| score.max(own));
        let fits = |score: Score, other: Option<Score>| other.is_none_or(|other| score >= other);
        let anywhere = || {
            let shown = self.anywhere.score(shown);
            let own = own.and_then(|own| self.anywhere.score(own));
            match (shown, own) {
                (Some(shown), Some(own)) => Some(shown.max(own)),
                (shown, own) => shown.or(own),
            }
        };
        let lit = exact
            || fits(shown_score, other)
            || anywhere().is_some_and(|anywhere| fits(anywhere, best(&self.anywhere)));
        let score = other.map_or(shown_score, |other| shown_score.max(other));
        Some((Fit { exact, score }, if lit { hits } else { Vec::new() }))
    }
}

pub(crate) fn log_unasked(plan: &prunes::Plan) {
    for unasked in &plan.unasked {
        log::say(&format!("{}: {}", unasked.folder, unasked.why));
    }
}

fn git_in(seen: Option<&Seen<'_>>, dir: &Dir) -> (Option<Said>, Option<String>) {
    let Some(status) = seen.and_then(|seen| git_statuses(seen.git_statuses).remove(dir.as_str()))
    else {
        return (None, None);
    };
    let branch = checkout(&status, None, None).map(|checkout| checkout.branch);
    (branch, repository_of(&status))
}

fn repository_of(status: &GitStatus) -> Option<String> {
    match status {
        GitStatus::NoCheckout { repository }
        | GitStatus::Checkout {
            repository: Some(repository),
            ..
        } => Some(repository.as_str().to_owned()),
        GitStatus::Outside
        | GitStatus::Checkout {
            repository: None, ..
        } => None,
    }
}

fn checkout(
    status: &GitStatus,
    pull_request: Option<&PullRequest>,
    issue: Option<&Issue>,
) -> Option<Checkout> {
    let GitStatus::Checkout {
        head,
        changes,
        stashes,
        ..
    } = status
    else {
        return None;
    };
    let (name, status) = match head {
        Head::Branch { name, upstream, .. } => (name, glyphs(changes, *stashes, *upstream)),
        Head::Rebasing { name, .. } => (
            name,
            format!("{REBASING}{}", glyphs(changes, *stashes, None)),
        ),
        Head::Detached => return None,
    };
    Some(Checkout {
        branch: name.clone(),
        status,
        changed: head.changed(),
        pull_request: pull_request.and_then(numbered),
        issue: issue.map(|issue| Box::new(IssueNumbered::of(issue))),
    })
}

fn numbered(pull_request: &PullRequest) -> Option<Numbered> {
    let state = match pull_request.state {
        State::Open {
            draft,
            checks,
            mergeability,
        } => NumberedState::Open {
            draft,
            checks: checks.and_then(|it| it.verdict()),
            conflicting: mergeability.is_some_and(Mergeability::is_conflicting),
            stale: pull_request.stale,
        },
        State::Merged => NumberedState::Merged,
        State::Closed => return None,
    };
    let number = Attached::of_pull(&pull_request.page);
    Some(Numbered { number, state })
}

fn verdict_mark(verdict: Verdict, stale: bool) -> Span<'static> {
    let (mark, colour) = match verdict {
        Verdict::Failing => ("✗", moonlight::RED),
        Verdict::Pending => ("●", moonlight::YELLOW),
        Verdict::Passing => ("✓", moonlight::GREEN),
    };
    let colour = if stale { moonlight::MUTE } else { colour };
    Span::styled(mark, Style::new().fg(colour))
}

fn conflict_mark(stale: bool) -> Span<'static> {
    let colour = if stale {
        moonlight::MUTE
    } else {
        moonlight::RED
    };
    Span::styled("≠", Style::new().fg(colour))
}

const REBASING: char = '↻';

fn glyphs(changes: &Changes, stashes: u32, upstream: Option<Upstream>) -> String {
    let kinds = [
        (changes.conflicted, '='),
        (stashes, '$'),
        (changes.deleted, '✘'),
        (changes.renamed, '»'),
        (changes.modified, '!'),
        (changes.staged, '+'),
        (changes.untracked, '?'),
    ];
    let mut glyphs: String = kinds
        .iter()
        .filter(|(count, _)| *count > 0)
        .map(|(_, glyph)| *glyph)
        .collect();
    match upstream.map(|upstream| (upstream.ahead, upstream.behind)) {
        Some((ahead, behind)) if ahead > 0 && behind > 0 => glyphs.push('⇕'),
        Some((ahead, _)) if ahead > 0 => glyphs.push('⇡'),
        Some((_, behind)) if behind > 0 => glyphs.push('⇣'),
        _ => {}
    }
    glyphs
}

fn age_unit(seconds: u64) -> (u64, char) {
    match seconds {
        0..AGE_MINUTE_SECONDS => (1, 's'),
        AGE_MINUTE_SECONDS..AGE_HOUR_SECONDS => (AGE_MINUTE_SECONDS, 'm'),
        AGE_HOUR_SECONDS..AGE_DAY_SECONDS => (AGE_HOUR_SECONDS, 'h'),
        AGE_DAY_SECONDS..AGE_WEEK_SECONDS => (AGE_DAY_SECONDS, 'd'),
        AGE_WEEK_SECONDS.. => (AGE_WEEK_SECONDS, 'w'),
    }
}

pub fn age(since: SystemTime, wall: SystemTime) -> String {
    let seconds = wall
        .duration_since(since)
        .unwrap_or(Duration::ZERO)
        .as_secs();
    let (step, unit) = age_unit(seconds);
    assert!(step > 0, "an age unit spans at least one second");
    format!("{}{unit}", seconds / step)
}

#[must_use]
pub fn next_age(since: SystemTime, wall: SystemTime) -> Option<SystemTime> {
    let seconds = wall
        .duration_since(since)
        .unwrap_or(Duration::ZERO)
        .as_secs();
    let (step, _) = age_unit(seconds);
    assert!(step > 0, "an age unit spans at least one second");
    let floored = seconds - (seconds % step);
    let next = floored.checked_add(step)?;
    let at = since.checked_add(Duration::from_secs(next))?;
    assert!(
        at > wall,
        "the next age tick lands strictly after wall time"
    );
    Some(at)
}

#[must_use]
pub fn frame(wall: SystemTime) -> SpinnerFrame {
    SpinnerFrame::at(wall)
}

#[must_use]
pub fn next_spin(wall: SystemTime) -> Duration {
    let Ok(since) = wall.duration_since(SystemTime::UNIX_EPOCH) else {
        return SPIN;
    };
    let step = SPIN.as_nanos();
    let left = step - (since.as_nanos() % step);
    let left = u64::try_from(left).expect("a spin step fits in nanoseconds of u64");
    let wait = Duration::from_nanos(left);
    assert!(
        wait > Duration::ZERO,
        "the next spinner frame is in the future"
    );
    assert!(
        wait <= SPIN,
        "the next spinner frame is within one spin step"
    );
    wait
}

struct NumberAt {
    line: usize,
    columns: Range<usize>,
    link: PageLink,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Elided {
    pub cell_offset: usize,
    pub took: String,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct CutTail {
    pub shown: String,
    pub elided: Option<Elided>,
}

pub fn cut_tail(text: &str, room: usize) -> CutTail {
    let shown = cut(text, room);
    assert!(
        cells(&shown) <= room,
        "cut text fits within its column room"
    );
    if shown == text {
        return CutTail {
            shown,
            elided: None,
        };
    }
    let Some(kept) = shown.strip_suffix('…') else {
        assert_eq!(room, 0, "only zero room drops the ellipsis on cut text");
        return CutTail {
            shown,
            elided: None,
        };
    };
    let rest = text
        .strip_prefix(kept)
        .expect("cut keeps a prefix of its input");
    let took = rest.chars().filter(|c| !c.is_control()).collect();
    let cell_offset = cells(kept);
    assert!(
        cell_offset < room,
        "the ellipsis lands inside the column room"
    );
    CutTail {
        shown,
        elided: Some(Elided { cell_offset, took }),
    }
}

fn cut_at(line: usize, column: usize, text: &str, room: usize) -> Option<CutAt> {
    let elided = cut_tail(text, room).elided?;
    Some(CutAt {
        line,
        column: column + elided.cell_offset,
        took: elided.took,
    })
}

fn machine_label(name: &str, shown: &str) -> String {
    let Some(rest) = shown.strip_prefix(name) else {
        return shown.to_owned();
    };
    let label = format!("{}{rest}", name.to_ascii_uppercase());
    assert_eq!(
        cells(&label),
        cells(shown),
        "uppercasing keeps a machine's width"
    );
    label
}

const fn non_terminal_icon(kind: NonTerminalKind) -> Option<&'static str> {
    match kind {
        NonTerminalKind::Welcome => None,
        NonTerminalKind::Review | NonTerminalKind::Findings => Some(icons::GIT),
        NonTerminalKind::Dashboard => Some(icons::DASHBOARD),
    }
}

struct RowLines {
    lines: Vec<Line<'static>>,
    numbers: Vec<NumberAt>,
    cuts: Vec<CutAt>,
    spinner_visible: bool,
}

fn row_lines(
    row: &Row,
    width: usize,
    spinner_frame: SpinnerFrame,
    now: SystemTime,
    flash: Option<flash::RowLookup>,
) -> RowLines {
    let flash_badge = match flash {
        Some(flash::RowLookup::Matched { badge, .. }) => badge,
        Some(flash::RowLookup::Dimmed) | None => None,
    };
    let flash_hits: Option<Vec<usize>> = match flash {
        Some(flash::RowLookup::Matched { hits, .. }) => {
            if hits.is_empty() {
                Some(Vec::new())
            } else {
                Some(hits.range().collect())
            }
        }
        Some(flash::RowLookup::Dimmed) => Some(Vec::new()),
        None => None,
    };
    let dim = Style::new().add_modifier(Modifier::DIM);
    let mut built = match row {
        Row::Machine {
            machine,
            name,
            away,
            heads: Heads::Nothing,
        } => {
            let (word, since) = away.as_ref().map_or((NO_PROJECTS, None), Away::said);
            let age = since.map_or_default(|since| age(since, now));
            let reserve = if age.is_empty() { 0 } else { age.width() + 1 };
            let room = width.saturating_sub(MACHINE_LEAD + reserve + 1);
            let word = format!(" · {word}");
            let (text, word) = match machine {
                Machine::Local => (name.clone(), word),
                Machine::Remote(_) => (format!("{name}{word}"), String::new()),
            };
            let named = room.saturating_sub(cells(&word)).max(room.min(1));
            let shown = cut(&text, named);
            let worded = room - cells(&shown);
            let said = format!("{}{}", machine_label(name, &shown), cut(&word, worded));
            assert!(
                cells(&said) <= room,
                "a machine's name and word fit their room"
            );
            let gap = width.saturating_sub(MACHINE_LEAD + cells(&said) + age.width() + 1);
            let line = Line::from(vec![
                Span::raw(" "),
                Span::styled(FOLDED, dim),
                Span::raw(" "),
                Span::styled(COMPUTER, dim),
                Span::raw(" "),
                Span::styled(said, dim),
                Span::raw(" ".repeat(gap)),
                Span::styled(age, dim),
            ]);
            let cuts = [
                cut_at(0, MACHINE_LEAD, &text, named),
                cut_at(0, MACHINE_LEAD + cells(&shown), &word, worded),
            ];
            let cuts = cuts.into_iter().flatten().collect();
            RowLines {
                lines: vec![line],
                numbers: Vec::new(),
                cuts,
                spinner_visible: false,
            }
        }
        Row::Machine {
            name,
            away,
            heads:
                Heads::Projects {
                    folded,
                    here,
                    badge,
                    ..
                },
            ..
        } => {
            let badge_span = badge.map(|badge| badge.span(spinner_frame));
            let reserve = badge_span
                .as_ref()
                .map_or(0, |badge| badge.content.width() + 1);
            let (word, since) = away.as_ref().map(Away::said).unzip();
            let word = word.map_or_default(|word| format!(" · {word}"));
            let age = since.flatten().map_or_default(|since| age(since, now));
            let aged = if age.is_empty() { 0 } else { age.width() + 1 };
            let room = width.saturating_sub(MACHINE_LEAD + 1 + aged + reserve + 1);
            let cuts = cut_at(0, MACHINE_LEAD, name, room).into_iter().collect();
            let shown = machine_label(name, &cut(name, room));
            let word = cut(&word, room.saturating_sub(cells(&shown)));
            let said = cells(&shown) + cells(&word);
            assert!(said <= room, "a machine's name and word fit their room");
            let gap = room - said;
            let folded = folded.is_some();
            let colour = if *here && folded {
                ACCENT
            } else {
                moonlight::MUTE
            };
            let label = Style::new().fg(colour).add_modifier(Modifier::BOLD);
            let mut spans = vec![
                Span::raw(" "),
                Span::styled(if folded { FOLDED } else { UNFOLDED }, dim),
                Span::raw(" "),
                Span::styled(COMPUTER, label),
                Span::raw(" "),
                Span::styled(shown, label),
                Span::styled(word, Style::new().fg(ERROR)),
                Span::raw(" "),
                Span::raw(" ".repeat(gap)),
            ];
            if !age.is_empty() {
                spans.push(Span::raw(" "));
                spans.push(Span::styled(age, dim));
            }
            let mut spinner_visible = false;
            if let Some(badge_span) = badge_span {
                spans.push(Span::raw(" "));
                let column: usize = spans.iter().map(Span::width).sum();
                spinner_visible = matches!(badge, Some(Badge::Busy)) && column < width;
                spans.push(badge_span);
            }
            RowLines {
                lines: vec![Line::from(spans)],
                numbers: Vec::new(),
                cuts,
                spinner_visible,
            }
        }
        Row::Project {
            project,
            hits,
            under,
            here,
            colour,
            badge,
            ..
        } => {
            let session = project.listed();
            let folded = under.folded();
            let badge_span = badge.map(|badge| badge.span(spinner_frame));
            let reserve = badge_span
                .as_ref()
                .map_or(0, |badge| badge.content.width() + 1);
            let fixed = PROJECT + reserve + 1;
            let room = width.saturating_sub(fixed);
            let coloured = Style::new().fg(*colour);
            let name_style = if under.folded_look() == Some(Look::Seen) {
                coloured.add_modifier(Modifier::DIM)
            } else {
                coloured.add_modifier(Modifier::BOLD)
            };
            let active_hits = flash_hits.as_deref().unwrap_or(hits.as_slice());
            let (name, named) = lit(
                session.name.as_str(),
                room,
                Keep::Start,
                active_hits,
                name_style,
            );
            let cuts = cut_at(0, PROJECT, session.name.as_str(), room)
                .into_iter()
                .collect();
            let gap = room.saturating_sub(named);
            let glyph = if folded { FOLDED } else { PROJECT_DOT };
            let glyph_style = if *here && folded {
                Style::new().fg(ACCENT)
            } else {
                name_style
            };
            let mut spans = match flash_badge {
                Some(badge) => flash::gutter_spans(badge),
                None => vec![
                    Span::raw(" "),
                    Span::styled(glyph, glyph_style),
                    Span::raw(" "),
                ],
            };
            spans.extend(name);
            spans.push(Span::raw(" ".repeat(gap)));
            let mut spinner_visible = false;
            if let Some(badge_span) = badge_span {
                spans.push(Span::raw(" "));
                let column: usize = spans.iter().map(Span::width).sum();
                spinner_visible = matches!(badge, Some(Badge::Busy)) && column < width;
                spans.push(badge_span);
            }
            RowLines {
                lines: vec![Line::from(spans)],
                numbers: Vec::new(),
                cuts,
                spinner_visible,
            }
        }
        Row::Worktree {
            named,
            missing,
            hits,
            under,
            here,
            colour,
            badge,
            flow,
            watch_badge,
            ..
        } => {
            let folded = under.folded();
            let badge_span = badge.map(|badge| badge.span(spinner_frame));
            let reserve = badge_span
                .as_ref()
                .map_or(0, |badge| badge.content.width() + 1);
            let gone = if *missing { MISSING } else { "" };
            let name = named.name();
            let line_room = width.saturating_sub(WORKTREE + gone.width() + reserve + 1);
            let beside = named
                .same_branch()
                .map(|checkout| Beside::fitting(checkout, name, line_room));
            let held = beside.as_ref().map_or(0, Beside::width);
            let status = beside.as_ref().map_or("", |beside| beside.status.as_str());
            let room = line_room.saturating_sub(beside.as_ref().map_or(0, Beside::taken));
            let look = under.folded_look();
            let style = match look {
                Some(look) => Style::new().fg(moonlight::TEXT).patch(look.label()),
                None => Style::new().fg(moonlight::TEXT),
            };
            let style = if *here && look != Some(Look::Seen) {
                style.add_modifier(Modifier::BOLD)
            } else {
                style
            };
            let active_hits = flash_hits.as_deref().unwrap_or(hits.as_slice());
            let (shown, wide) = lit(name, room, Keep::Start, active_hits, style);
            let mut cuts: Vec<CutAt> = cut_at(0, WORKTREE, name, room).into_iter().collect();
            let taken = WORKTREE + wide + gone.width() + held + status.width() + reserve + 1;
            let gap = width.saturating_sub(taken);
            let mut spans = vec![margin(*here)];
            if let Some(badge) = flash_badge {
                spans.extend(flash::gutter_spans(badge));
            } else {
                spans.push(Span::raw(" "));
                spans.push(Span::styled(
                    if folded { FOLDED } else { UNFOLDED },
                    Style::new().fg(*colour),
                ));
                spans.push(Span::raw(" "));
            }
            let prefix_width: usize = spans.iter().map(Span::width).sum();
            assert_eq!(
                prefix_width, WORKTREE,
                "worktree row prefix matches WORKTREE column"
            );
            spans.extend(shown);
            spans.push(Span::styled(gone, Style::new().fg(ERROR)));
            let mut numbers = Vec::new();
            if let Some(beside) = beside {
                let start: usize = spans.iter().map(Span::width).sum();
                numbers.extend(beside.numbers_at(0, start));
                spans.extend(beside.spans);
                spans.push(Span::raw(" ".repeat(gap)));
                spans.push(Span::styled(
                    beside.status,
                    Style::new().fg(moonlight::PEACH),
                ));
            } else {
                spans.push(Span::raw(" ".repeat(gap)));
            }
            let mut spinner_visible = false;
            if let Some(badge_span) = badge_span {
                spans.push(Span::raw(" "));
                let column: usize = spans.iter().map(Span::width).sum();
                spinner_visible = matches!(badge, Some(Badge::Busy)) && column < width;
                spans.push(badge_span);
            }
            let mut lines = vec![Line::from(spans)];
            if let Some(checkout) = named.apart() {
                let at = lines.len();
                let (drawn, numbered, branch_room) = checkout_line(*here, checkout, at, width);
                lines.push(drawn);
                cuts.extend(cut_at(at, LABEL, checkout.branch.as_str(), branch_room));
                numbers = numbered;
            }
            if let Some(flow) = flow {
                lines.push(flow_line(*here, flow, width));
            }
            if let Some(watch_badge) = watch_badge {
                lines.push(watch_line(*here, watch_badge, width));
            }
            RowLines {
                lines,
                numbers,
                cuts,
                spinner_visible,
            }
        }
        Row::View {
            here,
            unread,
            marked,
            icon,
            label,
            hits,
            ..
        } => {
            let mark = marked.as_ref().map(|marked| &marked.mark);
            let since = marked.as_ref().and_then(|marked| marked.since);
            let age = since.map_or_default(|since| age(since, now));
            let reserve = if age.is_empty() { 0 } else { age.width() + 1 };
            let dotted = dotted(*unread, marked.as_ref());
            let look = Look::of(mark, *unread);
            let label_style = look.label();
            let mut spans = vec![margin(*here)];
            let mut spinner_visible = false;
            if let Some(badge) = flash_badge {
                spans.extend(flash::gutter_spans(badge));
            } else {
                spans.push(Span::raw(INDENT));
                spans.push(if dotted { dot() } else { Span::raw(" ") });
                match mark {
                    Some(mark) => {
                        let column: usize = spans.iter().map(Span::width).sum();
                        spinner_visible = *mark == Mark::Busy && column < width;
                        let (glyph, style) = mark.glyph(spinner_frame);
                        let style = if *mark == Mark::Idle {
                            look.label()
                        } else {
                            style
                        };
                        spans.push(Span::styled(glyph, style));
                    }
                    None => spans.push(Span::raw(" ".repeat(MARK))),
                }
            }
            spans.push(Span::raw(" "));
            match icon {
                Some(icon) => spans.push(Span::styled(*icon, label_style)),
                None => spans.push(Span::raw(" ".repeat(icons::WIDTH))),
            }
            spans.push(Span::raw(" "));
            let prefix_width: usize = spans.iter().map(Span::width).sum();
            assert_eq!(prefix_width, LABEL, "view row prefix matches LABEL column");
            let room = width.saturating_sub(LABEL + reserve + 1);
            let active_hits = flash_hits.as_deref().unwrap_or(hits.as_slice());
            let (shown, wide) = lit(label, room, Keep::Start, active_hits, label_style);
            let cuts: Vec<CutAt> = cut_at(0, LABEL, label, room).into_iter().collect();
            let gap = width.saturating_sub(LABEL + wide + age.width() + 1);
            spans.extend(shown);
            spans.push(Span::raw(" ".repeat(gap)));
            spans.push(Span::styled(age, look.age()));
            RowLines {
                lines: vec![Line::from(spans)],
                numbers: Vec::new(),
                cuts,
                spinner_visible,
            }
        }
        Row::Sleeping {
            rest,
            icon,
            label,
            since,
            hits,
            ..
        } => {
            let age = age(*since, now);
            let reserve = if age.is_empty() { 0 } else { age.width() + 1 };
            let look = Look::Seen;
            let label_style = look.label();
            let mark = rest.mark();
            let (glyph, glyph_style) = mark.glyph(spinner_frame);
            let mut spans = vec![margin(false), Span::raw(INDENT), Span::raw(" ")];
            let column: usize = spans.iter().map(Span::width).sum();
            let spinner_visible = mark == Mark::Busy && column < width;
            spans.extend([
                Span::styled(glyph, glyph_style),
                Span::raw(" "),
                Span::styled(*icon, label_style),
                Span::raw(" "),
            ]);
            let room = width.saturating_sub(LABEL + reserve + 1);
            let (shown, wide) = lit(label, room, Keep::Start, hits, label_style);
            let cuts: Vec<CutAt> = cut_at(0, LABEL, label, room).into_iter().collect();
            let gap = width.saturating_sub(LABEL + wide + age.width() + 1);
            spans.extend(shown);
            spans.push(Span::raw(" ".repeat(gap)));
            spans.push(Span::styled(age, look.age()));
            RowLines {
                lines: vec![Line::from(spans)],
                numbers: Vec::new(),
                cuts,
                spinner_visible,
            }
        }
        Row::NonTerminal {
            place, here, hits, ..
        } => {
            let kind = place.kind;
            let label = kind.label();
            let label_style = Look::Plain.label();
            let mut spans = vec![margin(*here)];
            if let Some(badge) = flash_badge {
                spans.extend(flash::gutter_spans(badge));
            } else {
                spans.push(Span::raw(INDENT));
                spans.push(Span::raw(" "));
                spans.push(Span::raw(" ".repeat(MARK)));
            }
            spans.push(Span::raw(" "));
            match non_terminal_icon(kind) {
                Some(icon) => spans.push(Span::styled(icon, label_style)),
                None => spans.push(Span::raw(" ".repeat(icons::WIDTH))),
            }
            spans.push(Span::raw(" "));
            let prefix_width: usize = spans.iter().map(Span::width).sum();
            assert_eq!(
                prefix_width, LABEL,
                "non-terminal view row prefix matches LABEL column"
            );
            let room = width.saturating_sub(LABEL + 1);
            let active_hits = flash_hits.as_deref().unwrap_or(hits.as_slice());
            let (shown, _wide) = lit(label, room, Keep::Start, active_hits, label_style);
            let cuts: Vec<CutAt> = cut_at(0, LABEL, label, room).into_iter().collect();
            spans.extend(shown);
            RowLines {
                lines: vec![Line::from(spans)],
                numbers: Vec::new(),
                cuts,
                spinner_visible: false,
            }
        }
        Row::Making {
            of, failed, here, ..
        } => {
            let (glyph, glyph_style, word, word_style) = if *failed {
                let red = Style::new().fg(ERROR);
                (UNMADE.to_owned(), red, NOT_MADE, red)
            } else {
                let (glyph, style) = Mark::Busy.glyph(spinner_frame);
                (glyph, style, BEING_MADE, dim)
            };
            let style = Style::new().fg(moonlight::TEXT);
            let style = if *here {
                style.add_modifier(Modifier::BOLD)
            } else {
                style
            };
            let room = width.saturating_sub(WORKTREE + 1);
            let named = cells(of).min(room);
            let shown = cut(of, room);
            let worded = if named + cells(word) <= room {
                word
            } else {
                ""
            };
            let cuts = cut_at(0, WORKTREE, of, room).into_iter().collect();
            let spans = vec![
                margin(*here),
                Span::raw(" "),
                Span::styled(glyph, glyph_style),
                Span::raw(" "),
                Span::styled(shown, style),
                Span::styled(worded, word_style),
            ];
            RowLines {
                lines: vec![Line::from(spans)],
                numbers: Vec::new(),
                cuts,
                spinner_visible: !failed && WORKTREE < width,
            }
        }
    };
    if matches!(flash, Some(flash::RowLookup::Dimmed)) {
        for line in &mut built.lines {
            for span in &mut line.spans {
                span.style = span.style.add_modifier(Modifier::DIM);
            }
        }
    }
    built
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Keep {
    Start,
    End,
}

pub fn lit(
    text: &str,
    room: usize,
    keep: Keep,
    hits: &[usize],
    style: Style,
) -> (Vec<Span<'static>>, usize) {
    let shown = match keep {
        Keep::Start => cut(text, room),
        Keep::End => tail(text, room),
    };
    let hit = if style.fg == Some(ACCENT) || style.bg.is_some() {
        style.add_modifier(Modifier::UNDERLINED)
    } else {
        Style::new().fg(ACCENT).add_modifier(Modifier::BOLD)
    };
    let (whole, count, all) = (shown == text, shown.chars().count(), text.chars().count());
    let place = |at: usize| match keep {
        _ if whole => Some(at),
        Keep::Start => (at + 1 < count).then_some(at),
        Keep::End => (at > 0).then(|| all - count + at),
    };
    let mut spans: Vec<Span<'static>> = Vec::new();
    for (at, c) in shown.chars().enumerate() {
        let found = place(at).is_some_and(|place| hits.contains(&place));
        let style = if found { hit } else { style };
        match spans.last_mut() {
            Some(last) if last.style == style => last.content.to_mut().push(c),
            _ => spans.push(Span::styled(c.to_string(), style)),
        }
    }
    (spans, cells(&shown))
}

pub(crate) fn colour_of(project: ProjectId) -> Color {
    moonlight::colour_of(project_colour::of(project.get()))
}

fn margin(here: bool) -> Span<'static> {
    if here {
        Span::styled(
            HERE_MARK,
            Style::new().fg(ACCENT).add_modifier(Modifier::BOLD),
        )
    } else {
        Span::raw(" ")
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Keeps {
    All,
    AllButIssue,
    NumbersAndStatus,
    PullAndStatus,
    Pull,
    Nothing,
}

impl Keeps {
    const WIDEST_FIRST: [Keeps; 5] = [
        Keeps::All,
        Keeps::NumbersAndStatus,
        Keeps::PullAndStatus,
        Keeps::Pull,
        Keeps::Nothing,
    ];

    const UNDER_A_LABEL: [Keeps; 2] = [Keeps::All, Keeps::AllButIssue];

    fn changed(self) -> bool {
        match self {
            Keeps::All | Keeps::AllButIssue => true,
            Keeps::NumbersAndStatus | Keeps::PullAndStatus | Keeps::Pull | Keeps::Nothing => false,
        }
    }

    fn pull(self) -> bool {
        match self {
            Keeps::All
            | Keeps::AllButIssue
            | Keeps::NumbersAndStatus
            | Keeps::PullAndStatus
            | Keeps::Pull => true,
            Keeps::Nothing => false,
        }
    }

    fn issue(self) -> bool {
        match self {
            Keeps::All | Keeps::NumbersAndStatus => true,
            Keeps::AllButIssue | Keeps::PullAndStatus | Keeps::Pull | Keeps::Nothing => false,
        }
    }

    fn status(self) -> bool {
        match self {
            Keeps::All | Keeps::AllButIssue | Keeps::NumbersAndStatus | Keeps::PullAndStatus => {
                true
            }
            Keeps::Pull | Keeps::Nothing => false,
        }
    }
}

struct Beside {
    spans: Vec<Span<'static>>,
    numbers: Vec<(Range<usize>, PageLink)>,
    status: String,
}

impl Beside {
    fn of(checkout: &Checkout, keeps: Keeps) -> Beside {
        let mut spans = Vec::new();
        if let Some(changed) = checkout.changed.filter(|_| keeps.changed()) {
            spans.push(Span::raw(" "));
            spans.extend(changed_shown(changed).0);
        }
        let mut numbers = Vec::new();
        if let Some(numbered) = checkout.pull_request.as_ref().filter(|_| keeps.pull()) {
            spans.push(Span::raw(" "));
            let start: usize = spans.iter().map(Span::width).sum();
            let shown = Span::styled(numbered.shown(), Style::new().fg(numbered.colour()));
            let columns = start..start + shown.width();
            numbers.extend(numbered.link().map(|link| (columns, PageLink::from(link))));
            spans.push(shown);
            if let NumberedState::Open {
                checks,
                conflicting,
                stale,
                ..
            } = numbered.state
            {
                spans.extend(checks.map(|checks| verdict_mark(checks, stale)));
                if conflicting {
                    spans.push(conflict_mark(stale));
                }
            }
        }
        if let Some(issue) = checkout.issue.as_ref().filter(|_| keeps.issue()) {
            spans.push(Span::raw(" "));
            let start: usize = spans.iter().map(Span::width).sum();
            let (shown, others) = issue.spans();
            let columns = start..start + shown.width();
            numbers.extend(issue.link().map(|link| (columns, link)));
            spans.push(shown);
            spans.extend(others);
        }
        let status = if keeps.status() {
            checkout.status.clone()
        } else {
            String::new()
        };
        Beside {
            spans,
            numbers,
            status,
        }
    }

    fn fitting(checkout: &Checkout, name: &str, room: usize) -> Beside {
        Beside::first_fitting(checkout, name, room, &Keeps::WIDEST_FIRST)
    }

    fn first_fitting(
        checkout: &Checkout,
        name: &str,
        room: usize,
        widest_first: &[Keeps],
    ) -> Beside {
        let kept = name.width().min(NAME_KEPT);
        let (&narrowest, _) = widest_first
            .split_last()
            .expect("a row has a narrowest layout to fall back on");
        let fits = |keeps: &&Keeps| Beside::of(checkout, **keeps).taken() + kept <= room;
        let keeps = widest_first.iter().find(fits).copied();
        Beside::of(checkout, keeps.unwrap_or(narrowest))
    }

    fn width(&self) -> usize {
        self.spans.iter().map(Span::width).sum()
    }

    fn taken(&self) -> usize {
        let status = if self.status.is_empty() {
            0
        } else {
            self.status.width() + 1
        };
        self.width() + status
    }

    fn numbers_at(&self, at: usize, start: usize) -> impl Iterator<Item = NumberAt> + '_ {
        self.numbers.iter().map(move |(columns, link)| NumberAt {
            line: at,
            columns: start + columns.start..start + columns.end,
            link: link.clone(),
        })
    }
}

fn checkout_line(
    here: bool,
    checkout: &Checkout,
    at: usize,
    width: usize,
) -> (Line<'static>, Vec<NumberAt>, usize) {
    let line_room = width.saturating_sub(LABEL + 1);
    let branch = checkout.branch.as_str();
    let beside = Beside::first_fitting(checkout, branch, line_room, &Keeps::UNDER_A_LABEL);
    let held = beside.width();
    let room = line_room.saturating_sub(beside.taken());
    let branch = cut(checkout.branch.as_str(), room);
    let gap = width.saturating_sub(LABEL + cells(&branch) + held + beside.status.width() + 1);
    let mut spans = vec![
        margin(here),
        Span::raw(" ".repeat(LABEL - 1)),
        Span::styled(branch, Style::new().fg(moonlight::MUTE)),
    ];
    let start: usize = spans.iter().map(Span::width).sum();
    let numbers = beside.numbers_at(at, start).collect();
    spans.extend(beside.spans);
    spans.push(Span::raw(" ".repeat(gap)));
    spans.push(Span::styled(
        beside.status,
        Style::new().fg(moonlight::PEACH),
    ));
    (Line::from(spans), numbers, room)
}

fn flow_glyph(kind: FlowBadgeKind) -> (&'static str, bool) {
    match kind {
        FlowBadgeKind::Running => ("▸ ", false),
        FlowBadgeKind::WaitingInteractive => ("◈ ", false),
        FlowBadgeKind::ConfirmMerge => ("⇡ ", true),
        FlowBadgeKind::Paused => ("⏸ ", true),
        FlowBadgeKind::Merged => ("✓ ", false),
        FlowBadgeKind::ReadyToMerge => ("✓ ", true),
    }
}

fn flow_line_text(flow: &FlowRow) -> String {
    if flow.status.is_taken_over() {
        match flow.stage_skills.as_ref() {
            Some(skills) if skills.is_single() => {
                format!(
                    "{} {} · skill {}",
                    flow.step,
                    flow.stage_label,
                    skills.primary()
                )
            }
            Some(skills) => format!(
                "{} {} · skills {}",
                flow.step,
                flow.stage_label,
                skills.comma_separated()
            ),
            None => format!("{} {}", flow.step, flow.stage_label),
        }
    } else {
        flow.badge.clone()
    }
}

fn find_watched_review<'a>(
    watched: &'a [WatchedReviewRow],
    pull_request: Option<&PullRequest>,
    folder: &Dir,
) -> Option<&'a WatchedReviewRow> {
    match pull_request {
        Some(pr) => watched.iter().find(|row| row.pr.url() == pr.page.url()),
        None => watched
            .iter()
            .find(|row| row.worktree_dir.as_ref() == Some(folder)),
    }
}

fn watch_line(here: bool, badge: &str, width: usize) -> Line<'static> {
    let glyph = "● ";
    let style = Style::new()
        .fg(moonlight::GREEN)
        .add_modifier(Modifier::BOLD);
    let room = width.saturating_sub(LABEL + glyph.width() + 1);
    let shown = cut(badge, room);
    Line::from(vec![
        margin(here),
        Span::raw(" ".repeat(LABEL - 1)),
        Span::styled(glyph, style),
        Span::styled(shown, style),
    ])
}

fn flow_line(here: bool, flow: &FlowRow, width: usize) -> Line<'static> {
    let (glyph, bold) = flow_glyph(flow.status.kind());
    let weight = if bold && !flow.status.is_notice_dismissed() {
        Modifier::BOLD
    } else {
        Modifier::empty()
    };
    let style = Style::new()
        .fg(moonlight::colour_of(flow.status.hue()))
        .add_modifier(weight);
    let room = width.saturating_sub(LABEL + glyph.width() + 1);
    let badge = cut(&flow_line_text(flow), room);
    Line::from(vec![
        margin(here),
        Span::raw(" ".repeat(LABEL - 1)),
        Span::styled(glyph, style),
        Span::styled(badge, style),
    ])
}

pub fn cut(text: &str, room: usize) -> String {
    if cells(text) <= room {
        return text.to_owned();
    }
    let mut kept = String::new();
    let mut taken = 0;
    for shown in text.graphemes(true) {
        let width = cells(shown);
        if taken + width + 1 > room {
            break;
        }
        kept.push_str(shown);
        taken += width;
    }
    if room > 0 {
        kept.push('…');
    }
    kept
}

pub fn tail(text: &str, room: usize) -> String {
    if cells(text) <= room {
        return text.to_owned();
    }
    let mut start = text.len();
    let mut taken = 0;
    for (at, shown) in text.grapheme_indices(true).rev() {
        let width = cells(shown);
        if taken + width + 1 > room {
            break;
        }
        start = at;
        taken += width;
    }
    if room == 0 {
        return String::new();
    }
    format!("…{}", &text[start..])
}

mod notes {
    use ratatui::style::Style;
    use ratatui::text::Line;

    use crate::menu;

    use super::{NOTES_LINES_MAX, NOTES_SPINNERS_MAX, SpinnerFrame, wrapped};

    #[derive(Debug, Default)]
    pub(super) struct Notes {
        lines: Vec<Line<'static>>,
        goes_on: Vec<usize>,
        said: Vec<String>,
        spinners: Vec<usize>,
    }

    impl Notes {
        pub(super) fn len(&self) -> usize {
            self.lines.len()
        }

        pub(super) fn remaining(&self) -> usize {
            NOTES_LINES_MAX - self.lines.len()
        }

        pub(super) fn spinners(&self) -> &[usize] {
            &self.spinners
        }

        #[cfg(test)]
        pub(super) fn lines(&self) -> &[Line<'static>] {
            &self.lines
        }

        #[cfg(test)]
        pub(super) fn goes_on(&self) -> &[usize] {
            &self.goes_on
        }

        pub(super) fn said(&self) -> &[String] {
            &self.said
        }

        pub(super) fn say(&mut self, text: &str, width: usize, style: Style) {
            let remaining = self.remaining();
            if remaining == 0 {
                return;
            }
            let mut lines = wrapped(text, width, style);
            if lines.len() > remaining {
                lines.truncate(remaining);
            }
            if lines.is_empty() {
                return;
            }
            let start = self.lines.len();
            self.goes_on.extend(start + 1..start + lines.len());
            self.lines.extend(lines);
            self.said.push(text.to_owned());
        }

        pub(super) fn wait(
            &mut self,
            text: &str,
            width: usize,
            style: Style,
            spinner_frame: SpinnerFrame,
        ) {
            let remaining = self.remaining();
            if remaining == 0 {
                return;
            }
            let mut lines = menu::waiting(text, width, style, spinner_frame);
            if lines.len() > remaining {
                lines.truncate(remaining);
            }
            let start = self.lines.len();
            self.lines.extend(lines);
            if start < self.lines.len() && width > 1 && self.spinners.len() < NOTES_SPINNERS_MAX {
                self.spinners.push(start);
            }
        }

        pub(super) fn push_line(&mut self, line: Line<'static>) -> Option<usize> {
            if self.remaining() == 0 {
                return None;
            }
            let at = self.lines.len();
            self.lines.push(line);
            Some(at)
        }

        pub(super) fn extend_bottom(
            &mut self,
            mut lines: Vec<Line<'static>>,
            spinner: Option<usize>,
            width: usize,
        ) -> usize {
            let remaining = self.remaining();
            if lines.len() > remaining {
                lines.truncate(remaining);
            }
            let start = self.lines.len();
            let added = lines.len();
            self.lines.extend(lines);
            if let Some(at) = spinner
                && at < added
                && width > 1
                && self.spinners.len() < NOTES_SPINNERS_MAX
            {
                self.spinners.push(start + at);
            }
            added
        }

        pub(super) fn truncate(&mut self, max: usize) {
            let keep = max.min(self.lines.len());
            self.lines.truncate(keep);
            self.goes_on.retain(|line| *line < keep);
            self.spinners.retain(|line| *line < keep);
        }

        pub(super) fn into_parts(self) -> (Vec<Line<'static>>, Vec<usize>, Vec<String>) {
            (self.lines, self.goes_on, self.said)
        }
    }
}

use notes::Notes;

fn note_room(width: usize) -> usize {
    width.saturating_sub(2).max(1)
}

pub fn wrapped(text: &str, width: usize, style: Style) -> Vec<Line<'static>> {
    let room = note_room(width);
    let mut lines = Vec::new();
    let mut line = String::new();
    let mut taken = 0;
    for shown in text.graphemes(true) {
        let width = cells(shown);
        if taken + width > room {
            lines.push(Line::styled(format!(" {line}"), style));
            line.clear();
            taken = 0;
        }
        line.push_str(shown);
        taken += width;
    }
    if !line.is_empty() {
        lines.push(Line::styled(format!(" {line}"), style));
    }
    lines
}

#[cfg(test)]
mod tests {
    use std::hash::{DefaultHasher, Hash as _, Hasher as _};
    use std::sync::LazyLock;

    use lune_domain::flows::StepAt;
    use lune_protocol::github::PullPage;
    use lune_protocol::said::Said;
    use luned::api::shell::{Doing, Ended, Going, Stopped, ended};
    use luned::api::{self, Front, Harness, NameSource, Shell, UnreadFile, Version};
    use prost_types::Timestamp;
    use ratatui::buffer::Cell;

    use super::*;
    use crate::live::GONE;
    use crate::pull::{At, Readied, Ready};
    use crate::spots::Hit;
    use luned::rebases;

    impl std::ops::Deref for Sidebar {
        type Target = SidebarState;

        fn deref(&self) -> &SidebarState {
            self.state()
        }
    }

    impl Sidebar {
        fn light(&mut self, spot: Spot) {
            self.edit(|state| state.light(spot));
        }

        fn step(&mut self, by: isize) {
            self.edit(|state| state.step(by));
        }

        fn end(&mut self, last: bool) {
            self.edit(|state| state.end(last));
        }

        fn rebuild(&mut self, wall: SystemTime) {
            self.edit(|state| state.rebuild(wall));
        }

        fn place_rows(&mut self, area: Rect) {
            self.edit_without_layout(|state| state.place_rows(area));
        }

        fn collapse_rows(&mut self, area: Rect) {
            self.edit_without_layout(|state| state.collapse_rows(area));
        }

        fn mouse_rows(&mut self, mouse: MouseEvent, area: Rect, wall: SystemTime) -> Asked {
            self.edit(|state| {
                state.place_rows(area);
                state.mouse_in(mouse, area, wall)
            })
        }

        fn draw_rows(&self, buffer: &mut Buffer, area: Rect, wall: SystemTime) -> Drawn {
            self.state().draw_rows(buffer, area, wall)
        }

        fn draw_collapsed_rows(&self, buffer: &mut Buffer, area: Rect) {
            self.state().draw_collapsed_rows(buffer, area);
        }

        fn set_top(&mut self, top: usize) {
            self.edit(|state| state.set_top(top));
        }
    }

    fn unmade_why(sidebar: &Sidebar, menu: MenuId) -> Option<String> {
        let Some(Shown::Unmade(unmade)) = sidebar.making(menu) else {
            return None;
        };
        let area = Rect::new(0, 0, 120, 12);
        let mut buffer = Buffer::empty(area);
        let _ = unmade.draw(&mut buffer, area, SpinnerFrame::REST);
        (0..area.height).find_map(|y| {
            let line: String = (0..area.width).map(|x| buffer[(x, y)].symbol()).collect();
            line.trim().strip_prefix("✗ ").map(str::to_owned)
        })
    }

    fn directory(path: &str) -> Dir {
        Dir::parse(path).unwrap()
    }

    #[derive(Clone, Debug)]
    struct View {
        id: u32,
        tab: u32,
        tab_name: String,
        cwd: String,
        command: Option<String>,
        titled: Option<api::Titled>,
        shell: Option<Shell>,
        held: bool,
    }

    fn view(id: u32, tab: u32, cwd: &str, command: &str) -> View {
        View {
            id,
            tab,
            tab_name: format!("Tab #{}", tab + 1),
            cwd: cwd.to_owned(),
            command: Some(command.to_owned()),
            titled: None,
            shell: None,
            held: false,
        }
    }

    #[derive(Clone, Debug)]
    struct Session {
        name: String,
        views: Vec<View>,
        id: u64,
        made: Timestamp,
    }

    fn session(name: &str, started: i64, views: Vec<View>) -> Session {
        let id = u64::try_from(started).unwrap();
        made(
            name,
            id,
            Timestamp {
                seconds: started,
                nanos: 0,
            },
            views,
        )
    }

    fn own_session(name: &str, id: u64, views: Vec<View>) -> Session {
        made(name, id, Timestamp::default(), views)
    }

    fn known(view: &View) -> FoundTerminal {
        FoundTerminal {
            id: ViewId::of(u64::from(view.id)).unwrap(),
            key: TerminalKey::of(&key_in(1, view.id)).unwrap(),
            cwd: Dir::parse(&view.cwd).unwrap(),
            command: view.command.clone(),
            topic: view.titled.as_ref().and_then(|titled| titled.topic.clone()),
            told: Told::of(view.shell.as_ref()),
            ended: view.held,
        }
    }

    fn made(name: &str, id: u64, made: Timestamp, views: Vec<View>) -> Session {
        Session {
            name: name.to_owned(),
            views,
            id,
            made,
        }
    }

    fn key_in(project: u64, view: u32) -> api::TerminalKey {
        let made_at = Some(Timestamp {
            seconds: i64::try_from(project).unwrap(),
            nanos: 0,
        });
        api::TerminalKey { id: view, made_at }
    }

    fn terminal_key(project: u64, view: u32) -> TerminalKey {
        TerminalKey::of(&key_in(project, view)).unwrap()
    }

    fn view_key(project: u64, view: u32) -> ViewKey {
        ViewKey::of(terminal_key(project, view))
    }

    fn named(session: &str) -> i32 {
        let mut hasher = DefaultHasher::new();
        session.hash(&mut hasher);
        i32::try_from(hasher.finish() % 1_000_000_000).unwrap()
    }

    fn in_named(session: &str, view: u32) -> api::TerminalKey {
        let made_at = Some(Timestamp {
            seconds: -1,
            nanos: named(session),
        });
        api::TerminalKey { id: view, made_at }
    }

    fn in_own(agent: Agent, id: u64, view: u32) -> Agent {
        Agent {
            terminal: Some(key_in(id, view)),
            ..agent
        }
    }

    fn listed(name: &str, started: u64) -> Listed {
        Listed::new_project(name, started)
    }

    fn view_of(name: &str, started: u64, view: u32) -> Place {
        Place::View(view_place(name, started, 0, view))
    }

    fn tab_view_of(name: &str, started: u64, tab: u32, view: u32) -> Place {
        Place::View(view_place(name, started, tab, view))
    }

    fn terminal_place(name: &str, project: u64, tab: u32, view: u32) -> TerminalPlace {
        let worktree = WorktreePlace {
            project: project_row(name, project),
            worktree: tab_of(project, tab),
        };
        TerminalPlace::new(worktree, terminal_key(project, view))
    }

    fn view_place(name: &str, project: u64, tab: u32, view: u32) -> ViewPlace {
        terminal_place(name, project, tab, view).view_place()
    }

    fn own_listed(name: &str, id: u64) -> Listed {
        Listed::new_project(name, id)
    }

    fn own_view_of(name: &str, id: u64, view: u32) -> Place {
        view_of(name, id, view)
    }

    fn session_name(name: &str) -> SessionName {
        SessionName::parse(name).unwrap()
    }

    fn close_here(act: Act, ticket: u64) -> Asked {
        Asked::Close {
            on: Machine::Local,
            act,
            ticket,
        }
    }

    fn project_closed(name: &str, id: u64, worktrees: &[u64], seen: &[u64]) -> Act {
        let (project, worktrees) = (ProjectId::of(id).unwrap(), worktrees.iter());
        let worktrees = worktrees.map(|it| WorktreeId::of(*it).unwrap()).collect();
        let seen = seen.iter().map(|it| ViewId::of(*it).unwrap()).collect();
        Act::Project {
            session: session_name(name),
            project,
            worktrees,
            seen,
        }
    }

    fn show_here(place: Place) -> Asked {
        Asked::Show {
            on: Machine::Local,
            place,
        }
    }

    fn go_here(place: Place) -> Asked {
        Asked::Go {
            on: Machine::Local,
            place,
        }
    }

    fn test_wall() -> SystemTime {
        moment(160_000).system
    }

    fn toasted(sidebar: &Sidebar) -> Vec<(Level, String)> {
        let toasts = sidebar.notices().toasts();
        toasts
            .map(|toast| (toast.level(), toast.text().to_owned()))
            .collect()
    }

    fn drawn_whole(sidebar: &mut Sidebar, width: u16, height: u16) -> String {
        screen(sidebar, true, width, height).join("\n")
    }

    fn fresh() -> Sidebar {
        Sidebar::new(
            Folds::default(),
            News::default(),
            Kept::default(),
            "mac".to_owned(),
            Rect::new(0, 0, COLUMNS, 24),
            moment(0),
        )
    }

    fn lit_place(sidebar: &Sidebar) -> Option<Place> {
        match sidebar.lit_spot()? {
            Spot::Local(place) => Some(place.clone()),
            Spot::Machine(_) | Spot::Remote(..) | Spot::Making(..) => None,
        }
    }

    fn step_onto_its_first_view(sidebar: &mut Sidebar) {
        let project = lit_place(sidebar).expect("the highlight is on a row of this machine");
        assert!(
            matches!(project, Place::Session(_)),
            "it starts on a project's row: {project:?}"
        );
        sidebar.step(1);
        let view = lit_place(sidebar).expect("a step keeps the highlight on this machine");
        assert!(
            matches!(view, Place::View(_)),
            "one step down lands on a view: {view:?}"
        );
        assert_eq!(
            view.listed(),
            project.listed(),
            "the view is the project's own"
        );
    }

    fn folded(sidebar: &Sidebar, name: &str) -> bool {
        sidebar
            .folds
            .contains(Fold::Project(&Machine::Local, project_named(sidebar, name)))
    }

    fn fold(sidebar: &mut Sidebar, name: &str) {
        let project = project_named(sidebar, name);
        sidebar.edit(|state| {
            let _ = state
                .folds
                .set(Fold::Project(&Machine::Local, project), true);
        });
    }

    fn project_row(name: &str, id: u64) -> ProjectRow {
        ProjectRow::of(listed(name, id))
    }

    fn projects(seen: &[u64], wanted: &[u64]) -> Reorder {
        let ids = |ids: &[u64]| ids.iter().map(|id| ProjectId::of(*id).unwrap()).collect();
        Reorder::Projects {
            seen: ids(seen),
            wanted: ids(wanted),
        }
    }

    fn project_named(sidebar: &Sidebar, name: &str) -> ProjectId {
        let mut known = shelf(&sidebar.shelves, &Machine::Local).iter();
        let known = known
            .find(|known| known.listed().name.as_str() == name)
            .expect("a project");
        known.listed().project()
    }

    fn agent(session: &str, view: u32, status: Status, name: Option<&str>) -> Agent {
        Agent {
            pid: view,
            harness: Some(Harness::ClaudeCode.into()),
            session_id: Some(format!("id-{view}")),
            cwd: "/w/lune/main".to_owned(),
            status: Some(Reported::KnownStatus(status.into())),
            status_since: Some(Timestamp {
                seconds: 100,
                nanos: 0,
            }),
            started_at: Some(Timestamp {
                seconds: 50,
                nanos: 0,
            }),
            name: name.map(|text| api::Name {
                text: text.to_owned(),
                source: None,
            }),
            entrypoint: Some("cli".to_owned()),
            terminal: Some(in_named(session, view)),
            waiting_for: None,
            topic: None,
            ..Agent::default()
        }
    }

    trait Hears {
        fn hear(&mut self, host: Host);
    }

    impl Hears for Sidebar {
        fn hear(&mut self, mut host: Host) {
            let projects = host
                .projects
                .get_or_insert_with(|| projects_of(Vec::new()))
                .clone();
            seat(&projects, &mut host.agents, &mut host.unread_files);
            for remote in &mut host.remotes {
                if let Some(Reached::Host(far)) = &mut remote.reached {
                    let projects = far
                        .projects
                        .get_or_insert_with(|| projects_of(Vec::new()))
                        .clone();
                    seat(&projects, &mut far.agents, &mut far.unread_files);
                }
            }
            self.heard(host, test_wall());
        }
    }

    fn tab_of(project: u64, tab: u32) -> WorktreeId {
        WorktreeId::of(project * 1000 + u64::from(tab)).unwrap()
    }

    fn view_id_in(project: u64, view: u32) -> ViewId {
        ViewId::of(project * 1_000_000 + u64::from(view)).unwrap()
    }

    fn placed(projects: &api::Projects, key: &mut api::TerminalKey) {
        let Some(asked) = key.made_at.filter(|it| it.seconds == -1) else {
            return;
        };
        let Some(api::projects::Held::Kept(kept)) = &projects.held else {
            return;
        };
        if let Some(project) = kept
            .projects
            .iter()
            .find(|it| named(&it.name) == asked.nanos)
        {
            *key = key_in(project.id, key.id);
        }
    }

    fn seat(projects: &api::Projects, agents: &mut [Agent], files: &mut [UnreadFile]) {
        let in_agents = agents
            .iter_mut()
            .filter_map(|agent| agent.terminal.as_mut());
        let in_files = files.iter_mut().filter_map(|file| file.terminal.as_mut());
        for key in in_agents.chain(in_files) {
            placed(projects, key);
        }
    }

    fn projects_of(mut sessions: Vec<Session>) -> api::Projects {
        sessions.sort_by_key(|session| (session.made.seconds, session.name.clone()));
        let project = |session: &Session| {
            let mut worktrees: Vec<api::Worktree> = Vec::new();
            let mut views: Vec<&View> = session.views.iter().collect();
            views.sort_by_key(|view| (view.tab, view.id));
            for view in views {
                let terminal = api::Terminal {
                    id: view_id_in(session.id, view.id).get(),
                    found: Some(api::terminal::Found::Key(key_in(session.id, view.id))),
                    folder: view.cwd.clone(),
                    command: view.command.clone(),
                    titled: view.titled.clone(),
                    shell: view.shell.clone(),
                    held: view.held,
                    name: None,
                    state: None,
                };
                let id = tab_of(session.id, view.tab).get();
                let tab = api::ListedTab {
                    views: vec![terminal.id],
                };
                match worktrees.iter_mut().find(|it| it.id == id) {
                    Some(worktree) => {
                        worktree.terminals.push(terminal);
                        worktree.tabs.push(tab);
                    }
                    None => worktrees.push(api::Worktree {
                        id,
                        name: view.tab_name.clone(),
                        folder: view.cwd.clone(),
                        seen: Some(api::worktree::Seen::Unread(())),
                        terminals: vec![terminal],
                        tabs: vec![tab],
                        ..api::Worktree::default()
                    }),
                }
            }
            api::Project {
                id: session.id,
                name: session.name.clone(),
                dir: "/w".to_owned(),
                missing: false,
                holds: Some(api::project::Holds::Clone(clone_of(worktrees))),
            }
        };
        let projects = sessions.iter().map(project).collect();
        let kept = api::projects::Kept {
            projects,
            version: None,
        };
        api::Projects {
            held: Some(api::projects::Held::Kept(kept)),
        }
    }

    fn host(sessions: Vec<Session>, agents: Vec<Agent>) -> Host {
        Host {
            version: Some(Version { pid: 1, seq: 1 }),
            git_statuses: Vec::new(),
            agents,
            unread: 0,
            pull_requests: Vec::new(),
            issues: Vec::new(),
            unread_files: Vec::new(),
            remotes: Vec::new(),
            unread_hosts: Some(0),
            sayings: Vec::new(),
            projects: Some(projects_of(sessions)),
            id: 0,
            forwards: Vec::new(),
            watched_reviews: Vec::new(),
        }
    }

    fn drawn(sidebar: &mut Sidebar, focused: bool, width: u16, height: u16) -> Buffer {
        let now = moment(160_000);
        drawn_at(sidebar, focused, width, height, now)
    }

    fn drawn_at(
        sidebar: &mut Sidebar,
        focused: bool,
        width: u16,
        height: u16,
        now: Moment,
    ) -> Buffer {
        let area = Rect::new(0, 0, width, height);
        let mut buffer = Buffer::empty(area);
        sidebar.place_rows(area);
        sidebar.focus(
            if focused {
                Keys::Sidebar
            } else {
                Keys::Terminal
            },
            now.system,
        );
        sidebar.draw_rows(&mut buffer, area, now.system);
        let lit: &[Color] = if focused { &[LIT, RESTING] } else { &[RESTING] };
        in_moonlight(&buffer, &[&[Color::Reset], lit].concat());
        buffer
    }

    fn collapsed(sidebar: &mut Sidebar, height: u16, _now: Moment) -> Buffer {
        let area = Rect::new(0, 0, COLLAPSED_ROWS, height);
        let mut buffer = Buffer::empty(area);
        sidebar.collapse_rows(area);
        sidebar.draw_collapsed_rows(&mut buffer, area);
        in_moonlight(&buffer, &[Color::Reset]);
        buffer
    }

    fn in_moonlight(buffer: &Buffer, backgrounds: &[Color]) {
        for cell in buffer.content() {
            assert!(
                moonlight::all().contains(&cell.fg),
                "{:?} in {:?}",
                cell.symbol(),
                cell.fg
            );
            let named = project_colour::ALL
                .map(moonlight::colour_of)
                .contains(&cell.bg)
                && cell.fg == moonlight::INK;
            let on = backgrounds.contains(&cell.bg) || named;
            assert!(on, "{:?} on {:?}", cell.symbol(), cell.bg);
        }
    }

    fn screen(sidebar: &mut Sidebar, focused: bool, width: u16, height: u16) -> Vec<String> {
        seen(sidebar, focused, width, height).0
    }

    fn seen(
        sidebar: &mut Sidebar,
        focused: bool,
        width: u16,
        height: u16,
    ) -> (Vec<String>, Vec<u16>) {
        let now = moment(160_000);
        seen_at(sidebar, focused, width, height, now)
    }

    fn seen_at(
        sidebar: &mut Sidebar,
        focused: bool,
        width: u16,
        height: u16,
        now: Moment,
    ) -> (Vec<String>, Vec<u16>) {
        let buffer = drawn_at(sidebar, focused, width, height, now);
        let lines = (0..height)
            .map(|y| {
                let line: String = (0..width - 1).map(|x| buffer[(x, y)].symbol()).collect();
                line.trim_end().to_owned()
            })
            .collect();
        let lit = (0..height)
            .filter(|y| buffer[(0, *y)].bg != Color::Reset)
            .collect();
        (lines, lit)
    }

    fn two_sessions() -> Sidebar {
        let mut sidebar = fresh();
        sidebar.hear(with_nvim());
        sidebar
    }

    fn with_nvim() -> Host {
        host(
            vec![
                session("newer", 20, vec![view(1, 0, "/w/b", "fish")]),
                session(
                    "older",
                    10,
                    vec![
                        view(2, 1, "/w/c", "nvim src/main.rs"),
                        view(1, 0, "/w/lune/main", "claude"),
                    ],
                ),
            ],
            vec![agent("older", 1, Status::Waiting, Some("fold"))],
        )
    }

    fn own_two_sessions() -> Sidebar {
        let mut sidebar = fresh();
        sidebar.hear(host(
            vec![
                own_session("young", 2, vec![view(1, 0, "/w/b", "fish")]),
                own_session(
                    "older",
                    1,
                    vec![
                        view(2, 1, "/w/c", "nvim src/main.rs"),
                        view(1, 0, "/w/lune/main", "claude"),
                    ],
                ),
            ],
            vec![in_own(
                agent("older", 1, Status::Waiting, Some("fold")),
                1,
                1,
            )],
        ));
        sidebar
    }

    fn owned(sessions: Vec<Session>) -> Vec<Session> {
        let each = sessions.into_iter().zip(1..);
        each.map(|(session, id)| own_session(&session.name, id, session.views))
            .collect()
    }

    fn floating_menu(sidebar: &Sidebar) -> Option<&InteractiveMenu> {
        match sidebar.floating() {
            Some(Floating::Menu(menu)) => Some(menu),
            Some(Floating::Waiting(_)) | None => None,
        }
    }

    fn making_then(asked: Asked) -> Asked {
        let Asked::Making { menu, then } = asked else {
            panic!("a pull makes a worktree: {asked:?}");
        };
        then.asked(menu)
    }

    fn open_waiting(sidebar: &Sidebar) -> Option<&WaitingMenu> {
        match sidebar.open() {
            Some(Menu::Waiting(menu)) => Some(menu),
            Some(Menu::Interactive(_)) | None => None,
        }
    }

    fn float_a_menu(sidebar: &mut Sidebar) {
        let context = sidebar.view_context();
        sidebar.float_menu(context);
        assert!(floating_menu(sidebar).is_some(), "the menu floats");
    }

    fn sit(sidebar: &mut Sidebar, place: &Place) {
        let Place::View(ViewPlace { worktree, view }) = place else {
            panic!("lune sits on a view: {place:?}");
        };
        let project = worktree.project.id();
        let at = Sitting::Worktree {
            worktree: worktree.worktree,
            layout: SeatedLayout::Disconnected(SeatedView::Terminal(*view)),
        };
        sidebar.sit(
            Seat {
                on: Machine::Local,
                project,
                at,
            },
            test_wall(),
        );
    }

    fn seat_in(project: u64, view: Option<u32>) -> Seat {
        let layout = view.map_or(SeatedLayout::Unlaid, |view| {
            SeatedLayout::Disconnected(SeatedView::Terminal(view_key(project, view)))
        });
        let (worktree, project) = (tab_of(project, 0), ProjectId::of(project).unwrap());
        let at = Sitting::Worktree { worktree, layout };
        Seat {
            on: Machine::Local,
            project,
            at,
        }
    }

    fn kept(projects: Vec<api::Project>) -> api::Projects {
        let kept = api::projects::Kept {
            projects,
            version: None,
        };
        api::Projects {
            held: Some(api::projects::Held::Kept(kept)),
        }
    }

    fn worktree_of(id: u64, name: &str, folder: &str, views: &[u32]) -> api::Worktree {
        let made_at = Some(Timestamp::default());
        let terminal = |id: &u32| api::Terminal {
            id: u64::from(*id),
            found: Some(api::terminal::Found::Key(api::TerminalKey {
                id: *id,
                made_at,
            })),
            folder: folder.to_owned(),
            command: Some("fish".to_owned()),
            ..api::Terminal::default()
        };
        api::Worktree {
            id,
            name: name.to_owned(),
            folder: folder.to_owned(),
            seen: Some(api::worktree::Seen::Unread(())),
            terminals: views.iter().map(terminal).collect(),
            tabs: views
                .iter()
                .map(|view| api::ListedTab {
                    views: vec![u64::from(*view)],
                })
                .collect(),
            ..api::Worktree::default()
        }
    }

    fn clone_of(worktrees: Vec<api::Worktree>) -> api::project::Clone {
        api::project::Clone {
            worktrees,
            listing: None,
        }
    }

    fn a_project(id: u64, name: &str, worktrees: Vec<api::Worktree>) -> api::Project {
        let (name, dir) = (name.to_owned(), "/w".to_owned());
        let holds = Some(api::project::Holds::Clone(clone_of(worktrees)));
        api::Project {
            id,
            name,
            dir,
            missing: false,
            holds,
        }
    }

    #[test]
    fn an_empty_project_is_one_row_and_an_empty_worktree_is_one_to_go_to() {
        let mut sidebar = fresh();
        let fresh_one = worktree_of(31, "fresh", "/w/solo", &[]);
        let projects = vec![
            a_project(7, "empty", Vec::new()),
            a_project(8, "solo", vec![fresh_one]),
        ];
        sidebar.heard(
            Host {
                projects: Some(kept(projects)),
                ..host(Vec::new(), Vec::new())
            },
            SystemTime::UNIX_EPOCH,
        );
        assert_eq!(
            rows_shown(&mut sidebar),
            [" ● empty", "", " ● solo", "  ▾ fresh"]
        );
        sidebar.focus(Keys::Sidebar, test_wall());
        let empty = Place::Session(listed("empty", 7));
        assert_eq!(lit_place(&sidebar), Some(empty.clone()));
        let enter = KeyEvent::new(KeyCode::Enter, KeyModifiers::NONE);
        assert_eq!(sidebar.key(&enter, moment(160_000)), go_here(empty));
        type_in(&mut sidebar, "jj");
        let worktree = WorktreeId::of(31).unwrap();
        let solo = project_row("solo", 8);
        let place = Place::Worktree(WorktreePlace {
            project: solo,
            worktree,
        });
        assert_eq!(sidebar.key(&enter, moment(160_000)), go_here(place));
    }

    #[test]
    fn za_or_a_click_folds_an_empty_row_itself_and_h_folds_what_holds_it() {
        let mut sidebar = fresh();
        let solo = a_project(8, "solo", vec![worktree_of(31, "fresh", "/w/solo", &[])]);
        let projects = vec![a_project(7, "empty", Vec::new()), solo];
        sidebar.heard(
            Host {
                projects: Some(kept(projects)),
                ..host(Vec::new(), Vec::new())
            },
            SystemTime::UNIX_EPOCH,
        );
        sidebar.focus(Keys::Sidebar, test_wall());
        let (empty, tab) = (ProjectId::of(7).unwrap(), WorktreeId::of(31).unwrap());
        let folded = |sidebar: &Sidebar| {
            let on = &Machine::Local;
            [
                Fold::Machine(on),
                Fold::Project(on, empty),
                Fold::Worktree(on, tab),
            ]
            .map(|fold| sidebar.folds.contains(fold))
        };
        type_in(&mut sidebar, "za");
        assert_eq!(folded(&sidebar), [false, true, false]);
        type_in(&mut sidebar, "zajjza");
        assert_eq!(folded(&sidebar), [false, false, true]);
        let area = Rect::new(0, 0, 32, 10);
        screen(&mut sidebar, true, area.width, area.height);
        assert_eq!(click(&mut sidebar, 1, 4, area), Asked::Take);
        assert_eq!(folded(&sidebar), [false, true, true]);
        type_in(&mut sidebar, "h");
        assert_eq!(folded(&sidebar), [true, true, true]);
    }

    #[test]
    fn a_click_on_a_worktree_with_views_goes_to_it_and_on_its_triangle_folds_it() {
        let mut sidebar = fresh();
        let fix = worktree_of(31, "fix", "/w/fix", &[1, 2]);
        let main = worktree_of(32, "main", "/w/main", &[3]);
        let projects = vec![a_project(7, "lune", vec![fix, main])];
        sidebar.heard(
            Host {
                projects: Some(kept(projects)),
                ..host(Vec::new(), Vec::new())
            },
            SystemTime::UNIX_EPOCH,
        );
        let area = Rect::new(0, 0, 32, 12);
        let lines = screen(&mut sidebar, false, area.width, area.height);
        let fix = ["  ▾ fix", "     \u{e795} w/fix", "     \u{e795} w/fix"];
        assert_eq!(
            lines[5..10],
            [&fix[..], &["  ▾ main", "     \u{e795} w/main"]].concat()
        );
        let project = project_row("lune", 7);
        let worktree = |id| {
            let worktree = WorktreeId::of(id).unwrap();
            show_here(Place::Worktree(WorktreePlace {
                project: project.clone(),
                worktree,
            }))
        };
        assert_eq!(click(&mut sidebar, 10, 8, area), worktree(32));
        assert_eq!(click(&mut sidebar, 10, 5, area), worktree(31));
        assert_eq!(click(&mut sidebar, 2, 8, area), Asked::Take);
        let main = Fold::Worktree(&Machine::Local, WorktreeId::of(32).unwrap());
        assert!(sidebar.folds.contains(main));
        screen(&mut sidebar, false, area.width, area.height);
        assert_eq!(click(&mut sidebar, 10, 8, area), worktree(32));
    }

    #[test]
    fn the_blank_line_above_a_project_is_no_row_s() {
        let mut sidebar = two_sessions();
        let area = Rect::new(0, 0, 32, 12);
        let lines = screen(&mut sidebar, false, area.width, area.height);
        assert_eq!(lines[9..11], ["", " ● newer"]);
        let newer = Fold::Project(&Machine::Local, ProjectId::of(20).unwrap());
        for column in [1, 10] {
            assert_eq!(
                click(&mut sidebar, column, 9, area),
                Asked::Take,
                "{column}"
            );
            assert!(!sidebar.folds.contains(newer), "{column}");
        }
        let down = mouse(MouseEventKind::Down(MouseButton::Left), 10, 9);
        sidebar.mouse_rows(down, area, test_wall());
        let drag = mouse(MouseEventKind::Drag(MouseButton::Left), 10, 4);
        assert_eq!(
            sidebar.mouse_rows(drag, area, test_wall()),
            Asked::Nothing,
            "the gap lifts no row"
        );
        sidebar.let_go();
        assert_eq!(
            click(&mut sidebar, 10, 10, area),
            show_here(Place::Session(listed("newer", 20)))
        );
    }

    #[test]
    fn folded_projects_stack_and_an_open_project_keeps_its_blank_line() {
        let mut sidebar = searched();
        fold(&mut sidebar, "bipa");
        fold(&mut sidebar, "notes");
        sidebar.rebuild(test_wall());
        assert_eq!(
            rows_shown(&mut sidebar),
            [
                " ▸ bipa",
                " ▸ notes",
                "",
                " ● zed",
                "  ▾ Tab #1",
                "     \u{eb31} htop",
                "  ▾ Tab #2",
                "       z-e-d",
                "  ▾ Tab #3",
                "       less logs",
            ]
        );
        fold(&mut sidebar, "zed");
        sidebar.rebuild(test_wall());
        assert_eq!(rows_shown(&mut sidebar), [" ▸ bipa", " ▸ notes", " ▸ zed"]);
    }

    #[test]
    fn folding_a_project_moves_the_rows_below_it_and_keeps_the_cursor() {
        let mut sidebar = searched();
        sidebar.focus(Keys::Sidebar, test_wall());
        fold(&mut sidebar, "bipa");
        fold(&mut sidebar, "zed");
        sidebar.rebuild(test_wall());
        let zed = Spot::Local(Place::Session(listed("zed", 30)));
        sidebar.light(zed.clone());
        let area = Rect::new(0, 0, 32, 28);
        let zed_line = |sidebar: &mut Sidebar| {
            let lines = screen(sidebar, true, area.width, area.height);
            lines
                .iter()
                .position(|line| line.starts_with(" ▸ zed"))
                .unwrap()
        };
        let open = zed_line(&mut sidebar);
        let shown = rows_shown(&mut sidebar);
        assert_eq!(shown[..3], [" ▸ bipa", "", " ● notes"]);
        let below_notes = shown.iter().position(|row| row == " ▸ zed").unwrap();
        assert_eq!(
            shown[below_notes - 1],
            "",
            "an open project keeps the next one apart"
        );

        fold(&mut sidebar, "notes");
        sidebar.rebuild(test_wall());
        assert_eq!(
            zed_line(&mut sidebar),
            open - 4,
            "notes' tab, view and blank line go"
        );
        assert_eq!(sidebar.lit_spot(), Some(&zed));
        let buffer = drawn(&mut sidebar, true, area.width, area.height);
        let y = u16::try_from(open - 4).unwrap();
        assert_eq!(buffer[(1, y)].bg, LIT);

        let notes = Fold::Project(&Machine::Local, ProjectId::of(20).unwrap());
        sidebar.edit(|state| {
            let _ = state.folds.set(notes, false);
        });
        sidebar.rebuild(test_wall());
        assert_eq!(zed_line(&mut sidebar), open);
        assert_eq!(sidebar.lit_spot(), Some(&zed));
    }

    fn two_worktrees() -> Sidebar {
        let mut sidebar = fresh();
        let fix = worktree_of(31, "fix", "/w/fix", &[1, 2]);
        let main = worktree_of(32, "main", "/w/main", &[3]);
        let projects = vec![a_project(7, "lune", vec![fix, main])];
        sidebar.heard(
            Host {
                projects: Some(kept(projects)),
                ..host(Vec::new(), Vec::new())
            },
            SystemTime::UNIX_EPOCH,
        );
        sidebar.focus(Keys::Sidebar, test_wall());
        sidebar
    }

    fn lune_worktree(id: u64) -> WorktreePlace {
        WorktreePlace {
            project: project_row("lune", 7),
            worktree: WorktreeId::of(id).unwrap(),
        }
    }

    #[test]
    fn a_worktree_s_row_closes_the_worktree_with_its_views() {
        let mut sidebar = two_worktrees();
        let worktree = WorktreeId::of(31).unwrap();
        sidebar.light(Spot::Local(Place::Worktree(lune_worktree(31))));
        type_in(&mut sidebar, " w");
        let seen = [1, 2].map(|id| ViewId::of(id).unwrap()).to_vec();
        let views = [1, 2].map(|id| ViewKey::terminal(id).key()).to_vec();
        let act = Act::Worktree {
            worktree,
            views,
            seen,
        };
        let asked = sidebar.key(&char('d'), moment(160_000));
        assert_eq!(asked, close_here(act, 1));
        let landing = match &sidebar.lit {
            Some(Lit::Closing { landing, .. }) => landing.clone(),
            Some(Lit::On(_) | Lit::AwaitingWorktree { .. }) | None => None,
        };
        let past = "the highlight lands past the worktree's views";
        let next = ViewPlace::new(lune_worktree(32), ViewKey::terminal(3));
        assert_eq!(landing, Some(Spot::Local(Place::View(next))), "{past}");
    }

    #[test]
    fn d_d_closes_the_highlighted_view_or_worktree() {
        let mut sidebar = two_worktrees();
        let view = ViewKey::terminal(1);
        let place = Place::View(ViewPlace::new(lune_worktree(31), view));
        sidebar.light(Spot::Local(place));
        assert_eq!(sidebar.key(&char('d'), moment(160_000)), Asked::Nothing);
        let held =
            KeyEvent::new_with_kind(KeyCode::Char('d'), KeyModifiers::NONE, KeyEventKind::Repeat);
        for _ in 0..3 {
            assert_eq!(sidebar.key(&held, moment(160_000)), Asked::Nothing);
        }
        assert_eq!(
            sidebar.holding(),
            Holding::Nothing,
            "a held d closes nothing"
        );
        assert_eq!(sidebar.key(&char('d'), moment(160_000)), Asked::Nothing);
        let asked = sidebar.key(&char('d'), moment(160_000));
        assert_eq!(asked, close_here(Act::View(view), 1));

        sidebar.light(Spot::Local(Place::Worktree(lune_worktree(32))));
        assert_eq!(sidebar.key(&char('d'), moment(160_000)), Asked::Nothing);
        let act = Act::Worktree {
            worktree: WorktreeId::of(32).unwrap(),
            views: vec![ViewKey::terminal(3).key()],
            seen: vec![ViewId::of(3).unwrap()],
        };
        let asked = sidebar.key(&char('d'), moment(160_000));
        assert_eq!(asked, close_here(act, 2));
    }

    #[test]
    fn a_d_waits_on_its_row_and_a_moved_highlight_waits_again() {
        let mut sidebar = two_worktrees();
        let gone = Place::View(ViewPlace::new(lune_worktree(31), ViewKey::terminal(1)));
        sidebar.light(Spot::Local(gone.clone()));
        assert_eq!(sidebar.key(&char('d'), moment(160_000)), Asked::Nothing);
        assert_eq!(sidebar.holding(), Holding::Chord);
        let fix = worktree_of(31, "fix", "/w/fix", &[2]);
        let main = worktree_of(32, "main", "/w/main", &[3]);
        sidebar.heard(
            Host {
                projects: Some(kept(vec![a_project(7, "lune", vec![fix, main])])),
                ..host(Vec::new(), Vec::new())
            },
            SystemTime::UNIX_EPOCH,
        );
        let moved = lit_place(&sidebar).expect("the highlight stays on this machine");
        assert_ne!(moved, gone, "the closed view's row is gone");
        assert_eq!(sidebar.holding(), Holding::Chord, "the first d still waits");
        assert_eq!(
            sidebar.key(&char('d'), moment(160_000)),
            Asked::Nothing,
            "a d on a row the first d never saw closes nothing"
        );
        assert_eq!(sidebar.holding(), Holding::Chord, "it waits on the new row");
        assert_eq!(lit_place(&sidebar), Some(moved));
        assert!(matches!(
            sidebar.key(&char('d'), moment(160_000)),
            Asked::Close { .. }
        ));
    }

    #[test]
    fn a_row_already_closing_waits_for_no_d() {
        let mut sidebar = two_worktrees();
        let first = ViewKey::terminal(1);
        let place = Place::View(ViewPlace::new(lune_worktree(31), first));
        sidebar.light(Spot::Local(place));
        assert_eq!(sidebar.key(&char('d'), moment(160_000)), Asked::Nothing);
        let asked = sidebar.key(&char('d'), moment(160_000));
        assert_eq!(asked, close_here(Act::View(first), 1));
        for _ in 0..2 {
            assert_eq!(
                sidebar.key(&char('d'), moment(160_000)),
                Asked::Nothing,
                "d d closes a closing row only once"
            );
            assert_eq!(sidebar.holding(), Holding::Nothing);
        }

        let fix = worktree_of(31, "fix", "/w/fix", &[2]);
        let main = worktree_of(32, "main", "/w/main", &[3]);
        sidebar.heard(
            Host {
                projects: Some(kept(vec![a_project(7, "lune", vec![fix, main])])),
                ..host(Vec::new(), Vec::new())
            },
            SystemTime::UNIX_EPOCH,
        );
        let second = ViewKey::terminal(2);
        let landed = Place::View(ViewPlace::new(lune_worktree(31), second));
        assert_eq!(lit_place(&sidebar), Some(landed));
        assert_eq!(sidebar.key(&char('d'), moment(160_000)), Asked::Nothing);
        let asked = sidebar.key(&char('d'), moment(160_000));
        assert_eq!(asked, close_here(Act::View(second), 2));
    }

    #[test]
    fn d_names_what_a_second_d_closes_and_any_other_key_lets_it_go() {
        let mut sidebar = two_worktrees();
        let view = Place::View(ViewPlace::new(lune_worktree(31), ViewKey::terminal(1)));
        sidebar.light(Spot::Local(view));
        let pressed = moment(160_000);
        sidebar.key(&char('d'), pressed);
        assert_eq!(sidebar.holding(), Holding::Chord);
        assert!(matches!(sidebar.bottom(), Bottom::Hint));
        assert!(sidebar.ticked(pressed + PAUSE, true));
        assert!(
            matches!(sidebar.bottom(), Bottom::Keys(CLOSE, keys) if *keys == CLOSE_VIEW_KEYS),
            "a paused d names the view it closes"
        );
        assert_eq!(sidebar.key(&char('j'), pressed), Asked::Nothing);
        assert_eq!(sidebar.holding(), Holding::Nothing);
        let next = Place::View(ViewPlace::new(lune_worktree(31), ViewKey::terminal(2)));
        assert_eq!(lit_place(&sidebar), Some(next));
        let worktree = Some(Place::Worktree(lune_worktree(32)));
        sidebar.light(Spot::Local(Place::Worktree(lune_worktree(32))));
        sidebar.key(&char('d'), pressed);
        assert!(sidebar.ticked(pressed + PAUSE, true));
        assert!(
            matches!(sidebar.bottom(), Bottom::Keys(CLOSE, keys) if *keys == CLOSE_WORKTREE_KEYS),
            "on a worktree's row it names the worktree"
        );
        assert_eq!(sidebar.key(&char('g'), pressed), Asked::Nothing);
        assert_eq!(sidebar.key(&char('d'), pressed), Asked::Nothing);
        assert_eq!(
            sidebar.key(&KeyEvent::from(KeyCode::Esc), pressed),
            Asked::Nothing
        );
        assert_eq!(lit_place(&sidebar), worktree, "Esc lets the d go and stays");
        assert!(sidebar.open().is_none());

        let project = Place::Session(Listed::new_project("lune", 7));
        sidebar.light(Spot::Local(project.clone()));
        assert_eq!(sidebar.key(&char('d'), pressed), Asked::Nothing);
        assert_eq!(
            sidebar.holding(),
            Holding::Nothing,
            "a project's row waits for no d"
        );
        assert_eq!(sidebar.key(&char('d'), pressed), Asked::Nothing);
        assert_eq!(lit_place(&sidebar), Some(project));
        assert!(sidebar.open().is_none());
    }

    #[test]
    fn z_waits_for_a_to_toggle_fold_and_space_opens_the_menu() {
        let mut sidebar = two_sessions();
        sidebar.focus(Keys::Sidebar, test_wall());
        let newer = Spot::Local(Place::Session(listed("newer", 20)));
        sidebar.light(newer);
        let pressed = moment(160_000);

        assert_eq!(
            sidebar.key(&char('a'), pressed),
            go_here(Place::Session(listed("newer", 20)))
        );
        assert!(!folded(&sidebar, "newer"), "bare a does not fold");

        assert_eq!(sidebar.key(&char('z'), pressed), Asked::Nothing);
        assert_eq!(sidebar.holding(), Holding::Chord);
        assert!(matches!(sidebar.bottom(), Bottom::Hint));
        assert!(sidebar.ticked(pressed + PAUSE, true));
        assert!(
            matches!(sidebar.bottom(), Bottom::Keys(FOLD, keys) if *keys == FOLD_KEYS),
            "a paused z offers a to toggle fold"
        );
        assert!(!folded(&sidebar, "newer"));

        assert_eq!(sidebar.key(&char('a'), pressed), Asked::Nothing);
        assert_eq!(sidebar.holding(), Holding::Nothing);
        assert!(folded(&sidebar, "newer"), "za folds the selected row");

        assert_eq!(sidebar.key(&char('z'), pressed), Asked::Nothing);
        assert_eq!(
            sidebar.key(&KeyEvent::from(KeyCode::Esc), pressed),
            Asked::Nothing
        );
        assert_eq!(sidebar.holding(), Holding::Nothing);
        assert!(folded(&sidebar, "newer"), "Esc drops z without toggling");

        assert_eq!(sidebar.key(&char('g'), pressed), Asked::Nothing);
        assert_eq!(
            sidebar.key(&char('a'), pressed),
            go_here(Place::Session(listed("newer", 20)))
        );
        assert!(folded(&sidebar, "newer"), "g a does not toggle fold");

        assert_eq!(sidebar.key(&char('z'), pressed), Asked::Nothing);
        assert_eq!(sidebar.key(&char('a'), pressed), Asked::Nothing);
        assert!(!folded(&sidebar, "newer"), "za unfolds the selected row");

        assert_eq!(sidebar.key(&char('z'), pressed), Asked::Nothing);
        assert_eq!(sidebar.key(&char(' '), pressed), Asked::Nothing);
        assert!(
            sidebar.open().is_some(),
            "z Space drops z and opens the commands menu"
        );
        assert_eq!(
            sidebar.key(&KeyEvent::from(KeyCode::Esc), pressed),
            Asked::Nothing
        );
        assert!(sidebar.open().is_none());

        assert_eq!(sidebar.key(&char('m'), pressed), Asked::Nothing);
        assert!(sidebar.open().is_none(), "m opens nothing in the sidebar");
        assert_eq!(sidebar.holding(), Holding::Nothing);
    }

    #[test]
    fn the_fold_of_a_worktree_luned_no_longer_keeps_goes_with_it() {
        let mut sidebar = two_sessions();
        let (kept, gone) = (tab_of(10, 0), tab_of(10, 1));
        for tab in [kept, gone] {
            sidebar.edit(|state| {
                let _ = state.folds.set(Fold::Worktree(&Machine::Local, tab), true);
            });
        }
        let older = session("older", 10, vec![view(1, 0, "/w/lune/main", "claude")]);
        let newer = session("newer", 20, vec![view(1, 0, "/w/b", "fish")]);
        sidebar.hear(host(vec![newer, older], Vec::new()));
        assert!(
            sidebar
                .folds
                .contains(Fold::Worktree(&Machine::Local, kept))
        );
        assert!(
            !sidebar
                .folds
                .contains(Fold::Worktree(&Machine::Local, gone))
        );
        let unkept = api::projects::Held::Unkept("its file does not read".to_owned());
        let projects = Some(api::Projects { held: Some(unkept) });
        sidebar.hear(Host {
            projects,
            ..host(Vec::new(), Vec::new())
        });
        let still = sidebar
            .folds
            .contains(Fold::Worktree(&Machine::Local, kept));
        assert!(still, "nor on a list cut short");
    }

    #[test]
    fn a_worktree_whose_folder_is_gone_says_so() {
        let mut sidebar = fresh();
        let mut gone = worktree_of(31, "fix", "/w/fix", &[1]);
        gone.seen = Some(api::worktree::Seen::Missing(()));
        let main = worktree_of(32, "main", "/w", &[2]);
        let projects = vec![a_project(7, "lune", vec![gone, main])];
        sidebar.heard(
            Host {
                projects: Some(kept(projects)),
                ..host(Vec::new(), Vec::new())
            },
            SystemTime::UNIX_EPOCH,
        );
        let rows = rows_shown(&mut sidebar);
        assert_eq!(
            [rows[1].as_str(), rows[3].as_str()],
            ["  ▾ fix missing", "  ▾ main"]
        );
        let buffer = drawn(&mut sidebar, false, 32, 10);
        let missing = (0..32).find(|x| buffer[(*x, 5)].symbol() == "m").unwrap();
        assert_eq!(buffer[(missing + 1, 5)].fg, ERROR);
    }

    #[test]
    fn an_unreached_machine_shows_the_projects_luned_last_heard_marked() {
        let mut sidebar = fresh();
        let main = a_project(20, "main", vec![worktree_of(31, "fix", "/w/b", &[1])]);
        let mut unreached = down(100);
        if let Reached::Unreached(it) = &mut unreached {
            it.projects = Some(kept(vec![main]));
        }
        let here = session("here", 10, vec![view(1, 0, "/w/a", "fish")]);
        let mut host = host(vec![here], Vec::new());
        host.remotes = vec![
            remote("nixos", unreached),
            remote("pi", Reached::Reaching(())),
        ];
        sidebar.hear(host);
        let lines = screen(&mut sidebar, false, 32, 15);
        assert_eq!(
            lines[2..15],
            [
                " ▾ \u{f108} MAC",
                "",
                " ● here",
                "  ▾ Tab #1",
                "     \u{e795} w/a",
                "",
                " ▾ \u{f108} NIXOS · unreachable    1m",
                "",
                " ● main",
                "  ▾ fix",
                "     \u{e795} w/b",
                "",
                " ▸ \u{f108} PI · reaching…",
            ]
        );
        let buffer = drawn(&mut sidebar, false, 32, 15);
        assert_eq!([buffer[(10, 8)].fg, buffer[(13, 8)].fg], [ERROR, ERROR]);
        let why = "it ended before it reached luned (exit status: 255)";
        let said = format!("nixos: {why}; ssh said \"ssh: Could not resolve hostname vps\"");
        assert_eq!(toasted(&sidebar), [(Level::Error, said)]);
        sidebar.focus(Keys::Sidebar, test_wall());
        for spot in [
            Spot::Machine(Machine::Remote(nixos())),
            Spot::Remote(nixos(), Place::Session(listed("main", 20))),
        ] {
            sidebar.light(spot);
            let drawn = drawn_whole(&mut sidebar, 80, 24);
            assert!(
                !drawn.contains("ssh said") && !drawn.contains(why),
                "{drawn}"
            );
        }
        assert_eq!(sidebar.notices().log().len(), 1, "a reason is told once");
    }

    #[test]
    fn projects_hold_their_worktrees_and_those_their_views() {
        let mut sidebar = two_sessions();
        assert_eq!(
            screen(&mut sidebar, false, 32, 11),
            [
                " ☾ lune  2 projects         ●1",
                "",
                " ▾ \u{f108} MAC                    ●1",
                "",
                " ● older                    ●1",
                "  ▾ Tab #1                  ●1",
                "   ● \u{ec82} fold                 1m",
                "  ▾ Tab #2",
                "     \u{e6ae} nvim src/main.rs",
                "",
                " ● newer",
            ]
        );
    }

    #[test]
    fn a_project_s_colour_comes_from_its_id() {
        let chip = |buffer: &Buffer, y: u16| buffer[(3, y)].fg;
        let listing = |named: &[(&str, i64)]| {
            let shared = || vec![view(1, 0, "/w/a", "less"), view(2, 0, "/w/a", "less")];
            let sessions = named.iter().map(|(name, at)| session(name, *at, shared()));
            host(sessions.collect(), Vec::new())
        };
        let mut sidebar = fresh();
        sidebar.hear(listing(&[("a", 1), ("b", 2), ("c", 9)]));
        let buffer = drawn(&mut sidebar, false, 32, 17);
        let (y, p, a) = (moonlight::YELLOW, moonlight::MAUVE, moonlight::CYAN);
        assert_eq!(
            [chip(&buffer, 4), chip(&buffer, 9), chip(&buffer, 14)],
            [y, p, a]
        );
        assert_eq!(buffer[(1, 4)].symbol(), PROJECT_DOT);
        assert_eq!(buffer[(1, 4)].fg, y);

        let mut there = fresh();
        there.hear(listing(&[("e", 4), ("c", 9)]));
        let buffer = drawn(&mut there, false, 32, 17);
        assert_eq!([chip(&buffer, 4), chip(&buffer, 9)], [moonlight::PEACH, a]);
    }

    #[test]
    fn the_title_is_in_the_accent_while_the_sidebar_has_the_keys() {
        let mut sidebar = two_sessions();
        let look = |buffer: &Buffer, x: u16| {
            let cell = &buffer[(x, 0)];
            let has = |modifier| cell.modifier.contains(modifier);
            (cell.fg, has(Modifier::DIM), has(Modifier::BOLD))
        };
        let dim = [
            (moonlight::MUTE, false, false),
            (moonlight::MUTE, false, true),
        ];
        let lit = [(ACCENT, false, false), (moonlight::TEXT, false, true)];
        for (focused, looks) in [(false, dim), (true, lit), (false, dim)] {
            assert_eq!(
                screen(&mut sidebar, focused, 32, 3)[0],
                " ☾ lune  2 projects         ●1"
            );
            let buffer = drawn(&mut sidebar, focused, 32, 3);
            assert_eq!([1, 3].map(|x| look(&buffer, x)), looks, "{focused}");
        }
    }

    #[test]
    fn a_brief_lent_the_keys_dims_the_title_and_keeps_the_highlight() {
        let mut sidebar = two_sessions();
        let area = Rect::new(0, 0, 32, 12);
        let draw = |sidebar: &mut Sidebar| {
            let mut buffer = Buffer::empty(area);
            sidebar.place_rows(area);
            sidebar.draw_rows(&mut buffer, area, test_wall());
            in_moonlight(&buffer, &[Color::Reset, LIT]);
            let start = |y: u16| (0..7).map(|x| buffer[(x, y)].symbol()).collect::<String>();
            let titled = (0..area.height)
                .filter(|y| matches!(start(*y).as_str(), "─ All k" | " ☾ lune"))
                .count();
            let lit: Vec<u16> = (0..area.height)
                .filter(|y| buffer[(0, *y)].bg != Color::Reset)
                .collect();
            let word = &buffer[(1, 0)];
            (titled, lit, word.fg, word.modifier.contains(Modifier::DIM))
        };
        sidebar.focus(Keys::Sidebar, test_wall());
        sidebar.key(
            &KeyEvent::new(KeyCode::Char('j'), KeyModifiers::NONE),
            moment(160_000),
        );
        sidebar.key(
            &KeyEvent::new(KeyCode::Char('?'), KeyModifiers::NONE),
            moment(160_000),
        );
        let cursor = sidebar.lit_spot().cloned();
        let (titled, lit, fg, dim) = draw(&mut sidebar);
        assert_eq!((titled, fg, dim, lit.is_empty()), (2, ACCENT, false, false));
        sidebar.focus(Keys::Lent, test_wall());
        assert_eq!(draw(&mut sidebar), (1, lit.clone(), moonlight::MUTE, false));
        sidebar.focus(Keys::Sidebar, test_wall());
        assert_eq!(draw(&mut sidebar), (2, lit, ACCENT, false));
        assert_eq!(sidebar.lit_spot().cloned(), cursor);
    }

    #[test]
    fn the_title_counts_the_agents_the_rows_hold() {
        let mut sidebar = fresh();
        let mut outside = agent("s", 4, Status::Waiting, None);
        outside.terminal = None;
        let views = (1..=3).map(|id| view(id, 0, "/w/a", "claude")).collect();
        sidebar.hear(host(
            vec![session("s", 10, views)],
            vec![
                agent("s", 1, Status::Busy, None),
                agent("s", 2, Status::Shell, None),
                agent("s", 3, Status::Shell, None),
                outside,
            ],
        ));
        sidebar.key(
            &KeyEvent::new(KeyCode::Char('h'), KeyModifiers::NONE),
            moment(160_000),
        );
        let title = screen(&mut sidebar, false, 32, 4)[0].clone();
        assert_eq!(
            (title.as_str(), sidebar.turning()),
            (" ☾ lune  1 project      ⠋1  $2", false)
        );
        let buffer = drawn(&mut sidebar, false, 32, 5);
        assert!(sidebar.turning());
        let at = |glyph: char| {
            title
                .chars()
                .position(|c| c == glyph)
                .expect("on the title") as u16
        };
        let dim = |x: u16| buffer[(x, 0)].modifier.contains(Modifier::DIM);
        let (spinner, dollar) = (at('⠋'), at('$'));
        assert_eq!(
            [spinner, spinner + 1, dollar, dollar + 1].map(dim),
            [false, false, true, true]
        );
    }

    #[test]
    fn collapsed_the_sidebar_keeps_the_dots_the_work_and_the_shells() {
        let mut sidebar = fresh();
        let per_tab = u32::try_from(projects::LAYOUT_VIEWS_MAX).unwrap();
        let mut views: Vec<View> = (1..=103)
            .map(|id| view(id, (id - 1) / per_tab, "/w/a", "claude"))
            .collect();
        let mut shell = in_shell(104, going("make", 159, Front::Working));
        shell.tab = 103 / per_tab;
        views.push(shell);
        let mut agents = vec![
            agent("s", 1, Status::Idle, None),
            agent("s", 2, Status::Waiting, None),
        ];
        agents.extend((3..=103).map(|id| agent("s", id, Status::Shell, None)));
        sidebar.hear(host(vec![session("s", 10, views)], agents));
        let strip = |sidebar: &mut Sidebar, now| {
            let _ = sidebar.ticked(now, false);
            let buffer = collapsed(sidebar, 6, now);
            let line = |y| {
                (0..COLLAPSED_ROWS - 1)
                    .map(|x| buffer[(x, y)].symbol())
                    .collect::<String>()
            };
            (0..6)
                .map(|y| line(y).trim_end().to_owned())
                .collect::<Vec<_>>()
        };
        assert_eq!(
            strip(&mut sidebar, moment(160_500)),
            ["───", "", "•1", "$1…", "", ""]
        );
        assert_eq!(
            strip(&mut sidebar, moment(161_000)),
            ["───", "", "•1", "⠋1", "$1…", ""]
        );
    }

    #[test]
    fn while_luned_does_not_answer_the_moon_and_the_rule_redden_and_a_toast_says_why() {
        let mut sidebar = fresh();
        sidebar.hear(idle_agent());
        let look = |buffer: &Buffer, x: u16, y: u16| {
            let cell = &buffer[(x, y)];
            (cell.fg, cell.modifier.contains(Modifier::DIM))
        };
        let rule = |sidebar: &mut Sidebar| look(&collapsed(sidebar, 3, moment(160_000)), 0, 0);
        let moon = |sidebar: &mut Sidebar| look(&drawn(sidebar, false, COLUMNS, 6), 1, 0);
        let open = moon(&mut sidebar);
        assert_eq!(rule(&mut sidebar), open);
        assert!(sidebar.lost("gone".to_owned()));
        assert!(!sidebar.lost("gone".to_owned()));
        assert_eq!(moon(&mut sidebar), (ERROR, false));
        assert_eq!(rule(&mut sidebar), (ERROR, false));
        assert_eq!(
            toasted(&sidebar),
            [(Level::Error, "luned: gone".to_owned())]
        );
        let drawn = drawn_whole(&mut sidebar, COLUMNS, 12);
        assert!(!drawn.contains("gone"), "{drawn}");
        sidebar.hear(idle_agent());
        assert_eq!(rule(&mut sidebar), open);
        assert_eq!(moon(&mut sidebar), open);
        assert!(sidebar.lost("gone".to_owned()));
        let told = toasted(&sidebar);
        assert_eq!(
            told.len(),
            1,
            "luned lost again moves its toast up: {told:?}"
        );
        assert_eq!(sidebar.notices().log().len(), 2, "each loss is logged");
    }

    #[test]
    fn collapsed_the_sidebar_tints_its_rule_while_an_image_goes() {
        let mut sidebar = fresh();
        sidebar.hear(idle_agent());
        let look = |buffer: &Buffer, x: u16, y: u16| {
            let cell = &buffer[(x, y)];
            (cell.fg, cell.modifier.contains(Modifier::DIM))
        };
        let rule = |sidebar: &mut Sidebar| look(&collapsed(sidebar, 3, moment(160_000)), 0, 0);
        let open = look(&drawn(&mut sidebar, false, COLUMNS, 6), 1, 0);
        assert_eq!(rule(&mut sidebar), open);
        let _ = sidebar.image_going(Some("far".parse().unwrap()));
        let buffer = drawn(&mut sidebar, false, COLUMNS, 6);
        assert_eq!(buffer[(1, 5)].symbol(), "i");
        let note = look(&buffer, 1, 5);
        assert_ne!(note, open);
        assert_eq!(rule(&mut sidebar), note);
        let _ = sidebar.lost("gone".to_owned());
        assert_eq!(rule(&mut sidebar).0, ERROR);
        sidebar.hear(idle_agent());
        let _ = sidebar.image_going(None);
        assert_eq!(rule(&mut sidebar), open);
    }

    #[test]
    fn a_copy_is_said_in_an_info_toast_and_not_in_the_sidebar() {
        let mut sidebar = fresh();
        sidebar.hear(idle_agent());
        let now = moment(160_000);
        let rule = |sidebar: &mut Sidebar, at| {
            let buffer = collapsed(sidebar, 3, at);
            let cell = &buffer[(0, 0)];
            (cell.fg, cell.modifier.contains(Modifier::DIM))
        };
        let resting = rule(&mut sidebar, now);
        sidebar.copied(&Copied::text(&excerpt("cargo")));
        assert_eq!(rule(&mut sidebar, now), resting);
        assert_eq!(
            toasted(&sidebar),
            [(Level::Info, "copied \"cargo\"".to_owned())]
        );
        let drawn = drawn_whole(&mut sidebar, COLUMNS, 12);
        assert!(!drawn.contains("copied"), "{drawn}");
    }

    #[test]
    fn the_sidebar_ends_in_an_edge_in_the_accent_while_it_has_the_keys() {
        let mut sidebar = two_sessions();
        let edge = |buffer: &Buffer| {
            let x = buffer.area.width - 1;
            let look = |y| {
                let cell = &buffer[(x, y)];
                (cell.symbol().to_owned(), cell.fg, cell.bg, cell.modifier)
            };
            (0..buffer.area.height).map(look).collect::<Vec<_>>()
        };
        let accent = ("│".to_owned(), ACCENT, Color::Reset, Modifier::empty());
        let dim = (
            "│".to_owned(),
            moonlight::LIFTED,
            Color::Reset,
            Modifier::empty(),
        );
        let open = drawn(&mut sidebar, true, COLUMNS, 10);
        assert!((0..10).any(|y| open[(0, y)].bg == LIT), "a row is lit");
        assert_eq!(edge(&open), vec![accent; 10]);
        sidebar.focus(Keys::Lent, test_wall());
        let area = Rect::new(0, 0, COLUMNS, 10);
        let mut lent = Buffer::empty(area);
        sidebar.place_rows(area);
        sidebar.draw_rows(&mut lent, area, test_wall());
        assert_eq!(edge(&lent), vec![dim.clone(); 10]);
        assert_eq!(
            edge(&drawn(&mut sidebar, false, COLUMNS, 10)),
            vec![dim.clone(); 10]
        );
        assert_eq!(
            edge(&collapsed(&mut sidebar, 10, moment(160_000))),
            vec![dim; 10]
        );
    }

    #[test]
    fn the_sidebar_is_a_rounded_box_round_its_rows() {
        let mut sidebar = two_sessions();
        let framed = Rect::new(0, 0, COLUMNS, 10);
        let rows = framed_rows(framed);
        assert_eq!(rows, Rect::new(1, 1, COLUMNS - 1, 8));
        assert_eq!(edge(rows), edge(framed));
        let mut buffer = Buffer::empty(framed);
        sidebar.focus(Keys::Sidebar, test_wall());
        sidebar.place(framed);
        let _ = sidebar.draw(&mut buffer, framed, test_wall());
        let (right, bottom) = (COLUMNS - 1, 9);
        let at = |x, y| (buffer[(x, y)].symbol().to_owned(), buffer[(x, y)].fg);
        let accent = |symbol: &str| (symbol.to_owned(), ACCENT);
        assert_eq!(at(0, 0), accent("╭"));
        assert_eq!(at(right, 0), accent("╮"));
        assert_eq!(at(0, bottom), accent("╰"));
        assert_eq!(at(right, bottom), accent("╯"));
        assert!((1..right).all(|x| at(x, 0) == accent("─") && at(x, bottom) == accent("─")));
        assert!((1..bottom).all(|y| at(0, y) == accent("│") && at(right, y) == accent("│")));
        assert_eq!(framed_rows(Rect::new(3, 2, 1, 1)), Rect::new(4, 3, 0, 0));
    }

    fn kept_mut(projects: Option<&mut api::Projects>) -> &mut Vec<api::Project> {
        let held = projects.and_then(|projects| projects.held.as_mut());
        let Some(api::projects::Held::Kept(kept)) = held else {
            panic!("kept projects");
        };
        &mut kept.projects
    }

    fn rows_mut(project: &mut api::Project) -> &mut Vec<api::Worktree> {
        let Some(api::project::Holds::Clone(clone)) = &mut project.holds else {
            panic!("a clone");
        };
        &mut clone.worktrees
    }

    #[test]
    fn a_listing_with_an_id_of_0_shows_none_of_its_projects_and_says_why() {
        type Zero = fn(&mut api::Project);
        let zeroed: [(Zero, &str); 3] = [
            (|project| project.id = 0, "project y has id 0"),
            (
                |project| rows_mut(project)[0].id = 0,
                "worktree Tab #1 of project y has id 0",
            ),
            (
                |project| rows_mut(project)[0].terminals[0].id = 0,
                "a terminal of worktree Tab #1 has id 0",
            ),
        ];
        let listing = || {
            let x = session("x", 10, vec![view(1, 0, "/w/a", "fish")]);
            vec![x, session("y", 20, vec![view(1, 0, "/w/b", "fish")])]
        };
        for (zero, why) in zeroed {
            let mut sidebar = fresh();
            let mut here = host(listing(), Vec::new());
            zero(&mut kept_mut(here.projects.as_mut())[1]);
            let mut nixos = up(listing(), Vec::new());
            let Reached::Host(far) = &mut nixos else {
                panic!("nixos is up");
            };
            zero(&mut kept_mut(far.projects.as_mut())[1]);
            here.remotes = vec![remote("nixos", nixos)];
            sidebar.hear(here);
            let lines = screen(&mut sidebar, false, 80, 9);
            let rows = [
                " ▸ \u{f108} MAC · no projects",
                "",
                " ▸ \u{f108} NIXOS · no projects",
            ];
            assert_eq!(lines[2..5], rows);
            assert!(!lines.iter().any(|line| line.contains(why)), "{lines:#?}");
            let refused = |on: &str| (Level::Error, format!("{on}'s projects: {why}"));
            assert_eq!(toasted(&sidebar), [refused("nixos"), refused("luned")]);
        }
    }

    #[test]
    fn the_highlight_rests_on_your_view_until_the_sidebar_has_the_focus() {
        let mut sidebar = fresh();
        let mut host = host(
            vec![
                own_session("young", 1, vec![view(1, 0, "/w/b", "fish")]),
                own_session(
                    "older",
                    2,
                    vec![
                        view(2, 1, "/w/c", "nvim src/main.rs"),
                        view(1, 0, "/w/a", "fish"),
                    ],
                ),
            ],
            Vec::new(),
        );
        let changes = Some(api::Changes::default());
        let head = Some(api::checkout::Head::Branch(api::Branch {
            name: "main".to_owned(),
            upstream: None,
            changed: None,
        }));
        let checkout = api::Checkout {
            head,
            changes,
            stashes: 0,
            repository: None,
        };
        host.git_statuses = vec![api::GitStatus {
            dir: "/w/c".to_owned(),
            stands: Some(api::git_status::Stands::Checkout(checkout)),
        }];
        sidebar.hear(host);
        sit(&mut sidebar, &tab_view_of("older", 2, 1, 2));

        let nvim = "▌    \u{e6ae} nvim src/main.rs";
        let (lines, lit) = seen(&mut sidebar, false, 32, 13);
        assert_eq!(lines[7..10], ["▌ ▾ Tab #2", "▌      main", nvim]);
        assert_eq!(lit, [7, 8, 9]);
        let (_, lit) = seen(&mut sidebar, true, 32, 8);
        assert_eq!(lit, [4, 5, 6]);
        sidebar.key(
            &KeyEvent::new(KeyCode::Char('k'), KeyModifiers::NONE),
            moment(160_000),
        );
        let (lines, lit) = seen(&mut sidebar, true, 32, 8);
        assert_eq!((lines[6].as_str(), lit.as_slice()), (nvim, &[2, 3][..]));
        let (_, lit) = seen(&mut sidebar, false, 32, 14);
        assert_eq!(lit, [4, 5, 6]);
        let fish = own_view_of("older", 2, 1);
        assert_eq!(
            click(&mut sidebar, 10, 3, Rect::new(0, 0, 32, 14)),
            show_here(fish)
        );
        let (_, lit) = seen(&mut sidebar, false, 32, 14);
        assert_eq!(lit, [4, 5, 6]);
    }

    #[test]
    fn the_highlight_stops_on_a_project_s_row_and_goes_no_further_than_the_ends() {
        let mut sidebar = two_sessions();
        let older = Some(Place::Session(listed("older", 10)));
        let fold = Some(view_of("older", 10, 1));
        let nvim = Some(tab_view_of("older", 10, 1, 2));
        let newer = Some(Place::Session(listed("newer", 20)));
        let shell = Some(view_of("newer", 20, 1));
        assert_eq!(lit_place(&sidebar), older);
        let mut went = Vec::new();
        for _ in 0..5 {
            sidebar.step(1);
            went.push(lit_place(&sidebar));
        }
        assert_eq!(went, [fold, nvim, newer, shell.clone(), shell]);
        sidebar.step(-9);
        assert_eq!(lit_place(&sidebar), older);
    }

    #[test]
    fn h_folds_a_project_from_its_row_and_l_or_za_unfolds_it() {
        let mut sidebar = two_sessions();
        sidebar.focus(Keys::Sidebar, test_wall());
        let newer = Some(Place::Session(listed("newer", 20)));
        sidebar.light(Spot::Local(tab_view_of("older", 10, 1, 2)));
        type_in(&mut sidebar, "j");
        let (lines, lit) = seen(&mut sidebar, true, 32, 24);
        let lit: Vec<&str> = lit
            .iter()
            .map(|y| lines[usize::from(*y)].as_str())
            .collect();
        assert_eq!(lit.len(), 1, "{lit:?}");
        assert_eq!(lit[0], " ● newer");
        type_in(&mut sidebar, "h");
        assert_eq!(lit_place(&sidebar), newer);
        assert!(folded(&sidebar, "newer"));
        assert!(!folded(&sidebar, "older"));
        assert!(!sidebar.folds.contains(Fold::Machine(&Machine::Local)));
        let tab = tab_of(20, 0);
        assert!(!sidebar.folds.contains(Fold::Worktree(&Machine::Local, tab)));
        assert_eq!(
            rows_shown(&mut sidebar).last().map(String::as_str),
            Some(" ▸ newer")
        );
        type_in(&mut sidebar, "l");
        assert!(!folded(&sidebar, "newer"));
        assert_eq!(lit_place(&sidebar), newer);
        type_in(&mut sidebar, "zaza");
        assert!(!folded(&sidebar, "newer"));
        type_in(&mut sidebar, "za");
        assert!(folded(&sidebar, "newer"));
    }

    #[test]
    fn g_and_end_go_to_the_last_row_and_gg_and_home_to_the_first() {
        let mut sidebar = two_sessions();
        sidebar.focus(Keys::Sidebar, test_wall());
        let first = Some(Place::Session(listed("older", 10)));
        let second = Some(Place::Session(listed("newer", 20)));
        let last = Some(view_of("newer", 20, 1));
        let key = |code| KeyEvent::new(code, KeyModifiers::NONE);
        let shift_g = KeyEvent::new(KeyCode::Char('G'), KeyModifiers::SHIFT);
        let g = key(KeyCode::Char('g'));
        sidebar.key(&shift_g, moment(160_000));
        assert_eq!(lit_place(&sidebar), last);
        sidebar.key(&g, moment(160_000));
        assert_eq!(lit_place(&sidebar), last);
        sidebar.key(&g, moment(160_000));
        assert_eq!(lit_place(&sidebar), first);
        sidebar.key(&key(KeyCode::End), moment(160_000));
        assert_eq!(lit_place(&sidebar), last);
        sidebar.key(&key(KeyCode::Home), moment(160_000));
        assert_eq!(lit_place(&sidebar), first);
        let ctrl_x = KeyEvent::new(KeyCode::Char('x'), KeyModifiers::CONTROL);
        for pressed in [key(KeyCode::End), g, key(KeyCode::Char('k')), g, ctrl_x, g] {
            sidebar.key(&pressed, moment(160_000));
        }
        assert_eq!(lit_place(&sidebar), second);
        let area = Rect::new(0, 0, 32, 12);
        screen(&mut sidebar, true, area.width, area.height);
        sidebar.mouse_rows(mouse(MouseEventKind::ScrollUp, 0, 0), area, test_wall());
        sidebar.key(&g, moment(160_000));
        assert_eq!(lit_place(&sidebar), second);
        sidebar.mouse_rows(mouse(MouseEventKind::Moved, 0, 0), area, test_wall());
        sidebar.key(&g, moment(160_000));
        assert_eq!(lit_place(&sidebar), first);
        sidebar.key(&g, moment(160_000));
        assert_eq!(click(&mut sidebar, 1, 10, area), Asked::Take);
        let folded = Some(Place::Session(listed("newer", 20)));
        sidebar.key(&g, moment(160_000));
        assert_eq!(lit_place(&sidebar), folded);
        sidebar.focus(Keys::Terminal, test_wall());
        sidebar.focus(Keys::Sidebar, test_wall());
        sidebar.key(&g, moment(160_000));
        assert_eq!(lit_place(&sidebar), folded);
        let esc = key(KeyCode::Esc);
        assert_eq!(sidebar.key(&esc, moment(160_000)), Asked::Nothing);
        assert_eq!(sidebar.key(&esc, moment(160_000)), Asked::Nothing);
    }

    #[test]
    fn the_highlight_goes_on_past_a_second_session_of_a_name() {
        let mut sidebar = fresh();
        sidebar.hear(host(
            vec![
                session("x", 10, vec![]),
                session("y", 20, vec![view(1, 0, "/w/y", "fish")]),
                session("x", 30, vec![]),
                session("z", 40, vec![]),
            ],
            Vec::new(),
        ));
        let down = KeyEvent::new(KeyCode::Char('j'), KeyModifiers::NONE);
        for _ in 0..4 {
            sidebar.key(&down, moment(160_000));
        }
        let enter = KeyEvent::new(KeyCode::Enter, KeyModifiers::NONE);
        let z = Place::Session(listed("z", 40));
        assert_eq!(sidebar.key(&enter, moment(160_000)), go_here(z));
    }

    #[test]
    fn folding_a_view_s_worktree_then_its_project_stops_the_highlight_on_its_row() {
        let mut sidebar = two_sessions();
        let enter = KeyEvent::new(KeyCode::Enter, KeyModifiers::NONE);
        step_onto_its_first_view(&mut sidebar);
        type_in(&mut sidebar, "hh");
        let older = Place::Session(listed("older", 10));
        assert_eq!(lit_place(&sidebar), Some(older.clone()));
        assert_eq!(sidebar.key(&enter, moment(160_000)), go_here(older));
        let lines = screen(&mut sidebar, false, 32, 7);
        assert!(lines[4].starts_with(" ▸ older"), "{lines:?}");
        assert_eq!(lines[5..7], ["", " ● newer"], "{lines:?}");
        type_in(&mut sidebar, "za");
        assert_eq!(
            sidebar.rows.len(),
            8,
            "the worktree folded first stays folded"
        );
    }

    #[test]
    fn the_title_keeps_the_name_of_the_last_session_listed_where_lune_sits() {
        let mut sidebar = own_two_sessions();
        assert_eq!(sidebar.own_title(), None);
        sit(&mut sidebar, &own_view_of("older", 1, 1));
        assert_eq!(sidebar.own_title(), Some("older"));
        sidebar.sit(seat_in(3, None), test_wall());
        assert_eq!(sidebar.own_title(), Some("older"));
        sit(&mut sidebar, &own_view_of("young", 2, 1));
        assert_eq!(sidebar.own_title(), Some("young"));
    }

    #[test]
    fn lune_shown_another_worktree_of_its_project_is_on_no_view_until_it_focuses_one() {
        let mut sidebar = own_two_sessions();
        let older = |view| view_place("older", 1, u32::from(view == 2), view);
        sit(&mut sidebar, &Place::View(older(1)));
        assert_eq!(sidebar.here_place(), Some(older(1)));
        let at = Sitting::Worktree {
            worktree: tab_of(1, 1),
            layout: SeatedLayout::Unlaid,
        };
        sidebar.sit(
            Seat {
                at,
                ..seat_in(1, None)
            },
            test_wall(),
        );
        assert_eq!(
            sidebar.here_place(),
            None,
            "not the view of the worktree left"
        );
        sit(&mut sidebar, &Place::View(older(2)));
        assert_eq!(sidebar.here_place(), Some(older(2)));
    }

    #[test]
    fn going_to_a_folded_session_unfolds_it() {
        let older = |view| own_view_of("older", 1, view);
        let away = || {
            let mut sidebar = own_two_sessions();
            fold(&mut sidebar, "older");
            sidebar
        };
        let mut sidebar = away();
        sit(&mut sidebar, &own_view_of("young", 2, 1));
        assert!(folded(&sidebar, "older"));
        sit(&mut sidebar, &older(1));
        assert!(!folded(&sidebar, "older"));
        let mut sidebar = away();
        sidebar.sit(seat_in(1, None), test_wall());
        assert!(!folded(&sidebar, "older"));
    }

    #[test]
    fn going_into_a_project_on_a_folded_machine_unfolds_the_machine() {
        let mut sidebar = own_two_sessions();
        sidebar.edit(|state| {
            let _ = state.folds.set(Fold::Machine(&Machine::Local), true);
        });
        sidebar.rebuild(test_wall());
        let folded = " ▸ \u{f108} MAC                    ●1";
        assert_eq!(screen(&mut sidebar, false, 32, 5)[2], folded);
        let view = own_view_of("older", 1, 1);
        sit(&mut sidebar, &view);
        assert!(!sidebar.folds.contains(Fold::Machine(&Machine::Local)));
        assert_eq!(sidebar.here_row, Some(Spot::Local(view)));
    }

    #[test]
    fn a_gone_view_leaves_the_highlight_in_its_session() {
        let mut sidebar = two_sessions();
        sidebar.step(2);
        assert_eq!(lit_place(&sidebar), Some(tab_view_of("older", 10, 1, 2)));
        sidebar.hear(host(
            vec![session(
                "older",
                10,
                vec![view(1, 0, "/w/lune/main", "claude")],
            )],
            Vec::new(),
        ));
        assert_eq!(
            lit_place(&sidebar),
            Some(Place::Session(listed("older", 10)))
        );
    }

    #[test]
    fn a_view_gone_by_itself_leaves_the_highlight_on_the_next_view_of_its_worktree() {
        let mut sidebar = fresh();
        let hear = |sidebar: &mut Sidebar, fix: &[u32]| {
            let fix = worktree_of(31, "fix", "/w/fix", fix);
            let main = worktree_of(32, "main", "/w/main", &[4]);
            let projects = vec![a_project(7, "lune", vec![fix, main])];
            sidebar.heard(
                Host {
                    projects: Some(kept(projects)),
                    ..host(Vec::new(), Vec::new())
                },
                SystemTime::UNIX_EPOCH,
            );
        };
        let worktree = WorktreeId::of(31).unwrap();
        let fix = WorktreePlace {
            project: project_row("lune", 7),
            worktree,
        };
        let view = |id| {
            Some(Place::View(ViewPlace::new(
                fix.clone(),
                ViewKey::terminal(id),
            )))
        };
        hear(&mut sidebar, &[1, 2, 3]);
        sidebar.light(Spot::Local(view(2).unwrap()));
        hear(&mut sidebar, &[1, 3]);
        assert_eq!(
            lit_place(&sidebar),
            view(3),
            "the view below it in its worktree"
        );
        hear(&mut sidebar, &[1]);
        let above = "the last of its worktree's views leaves it on the one above, not below it";
        assert_eq!(lit_place(&sidebar), view(1), "{above}");
        hear(&mut sidebar, &[]);
        let home = "the last view of all leaves it on its worktree's row";
        assert_eq!(
            lit_place(&sidebar),
            Some(Place::Worktree(fix.clone())),
            "{home}"
        );
    }

    #[test]
    fn the_rows_scroll_to_keep_the_highlight_on_screen() {
        let mut sidebar = two_sessions();
        let down = KeyEvent::new(KeyCode::Char('j'), KeyModifiers::NONE);
        let up = KeyEvent::new(KeyCode::Char('k'), KeyModifiers::NONE);
        let shown = |sidebar: &mut Sidebar| screen(sidebar, true, 32, 6)[HEADER..5].to_vec();
        let older = " ● older                    ●1";
        assert_eq!(
            shown(&mut sidebar),
            [" ▾ \u{f108} MAC                    ●1", "", older]
        );
        sidebar.key(&down, moment(160_000));
        assert_eq!(
            shown(&mut sidebar),
            [
                older,
                "  ▾ Tab #1                  ●1",
                "   ● \u{ec82} fold                 1m"
            ]
        );
        for _ in 0..3 {
            sidebar.key(&down, moment(160_000));
        }
        assert_eq!(
            shown(&mut sidebar),
            [" ● newer", "  ▾ Tab #1", "     \u{e795} w/b"]
        );
        sidebar.key(&up, moment(160_000));
        sidebar.key(&up, moment(160_000));
        assert_eq!(
            shown(&mut sidebar),
            ["     \u{e6ae} nvim src/main.rs", "", " ● newer"]
        );
    }

    fn mouse(kind: MouseEventKind, column: u16, row: u16) -> MouseEvent {
        MouseEvent {
            kind,
            column,
            row,
            modifiers: KeyModifiers::NONE,
        }
    }

    fn click(sidebar: &mut Sidebar, column: u16, row: u16, area: Rect) -> Asked {
        let down = mouse(MouseEventKind::Down(MouseButton::Left), column, row);
        assert_eq!(sidebar.mouse_rows(down, area, test_wall()), Asked::Nothing);
        sidebar.mouse_rows(
            mouse(MouseEventKind::Up(MouseButton::Left), column, row),
            area,
            test_wall(),
        )
    }

    #[test]
    fn a_click_goes_to_a_view_and_folds_on_the_triangle() {
        let mut sidebar = two_sessions();
        let area = Rect::new(0, 0, 32, 11);
        screen(&mut sidebar, false, area.width, area.height);
        let view = tab_view_of("older", 10, 1, 2);
        assert_eq!(click(&mut sidebar, 10, 8, area), show_here(view));
        let older = Place::Session(listed("older", 10));
        assert_eq!(click(&mut sidebar, 10, 4, area), show_here(older.clone()));
        assert!(!folded(&sidebar, "older"));
        assert_eq!(click(&mut sidebar, 1, 4, area), Asked::Take);
        assert!(folded(&sidebar, "older"));
        assert_eq!(click(&mut sidebar, 10, 4, area), show_here(older));
    }

    #[test]
    fn a_click_on_the_triangle_folds_until_a_search_is_typed() {
        let mut sidebar = two_sessions();
        let area = Rect::new(0, 0, 32, 11);
        sidebar.key(
            &KeyEvent::new(KeyCode::Char('/'), KeyModifiers::NONE),
            moment(160_000),
        );
        screen(&mut sidebar, true, area.width, area.height);
        assert_eq!(click(&mut sidebar, 1, 4, area), Asked::Take);
        assert!(folded(&sidebar, "older"));
        assert_eq!(click(&mut sidebar, 1, 4, area), Asked::Take);
        assert!(!folded(&sidebar, "older"));
        assert!(sidebar.search().is_some());
        type_in(&mut sidebar, "older");
        screen(&mut sidebar, true, area.width, area.height);
        let older = show_here(Place::Session(listed("older", 10)));
        assert_eq!(
            click(&mut sidebar, 1, 4, area),
            older,
            "a typed search folds nothing"
        );
        assert!(!folded(&sidebar, "older"));
    }

    #[test]
    fn a_click_on_a_session_with_no_views_goes_there() {
        let mut sidebar = fresh();
        sidebar.hear(host(vec![session("x", 10, Vec::new())], Vec::new()));
        let area = Rect::new(0, 0, 32, 6);
        screen(&mut sidebar, false, area.width, area.height);
        let x = Place::Session(listed("x", 10));
        assert_eq!(click(&mut sidebar, 10, 4, area), show_here(x.clone()));
        let enter = KeyEvent::new(KeyCode::Enter, KeyModifiers::NONE);
        assert_eq!(sidebar.key(&enter, moment(160_000)), go_here(x));
    }

    #[test]
    fn a_click_on_the_notes_goes_nowhere() {
        let mut sidebar = two_sessions();
        let _ = sidebar.image_going(Some("far".parse().unwrap()));
        let area = Rect::new(0, 0, 32, 7);
        let lines = screen(&mut sidebar, true, area.width, area.height);
        let at = |said: &str| {
            let at = lines.iter().position(|line| line.contains(said));
            u16::try_from(at.expect("drawn")).unwrap()
        };
        let going = "image on its way to far";
        assert_eq!(
            lines[usize::from(at(going))],
            format!(" {going}"),
            "{lines:?}"
        );
        assert_eq!(click(&mut sidebar, 10, at(going), area), Asked::Take);
        let older = Place::Session(listed("older", 10));
        assert_eq!(click(&mut sidebar, 10, at("older"), area), show_here(older));
    }

    #[test]
    fn a_view_is_named_for_what_runs_in_it() {
        let named = |command: &str| label(None, &known(&view(3, 0, "/w/lune/main", command)));
        assert_eq!(named("-fish"), "lune/main");
        assert_eq!(named("/bin/zsh -l"), "lune/main");
        assert_eq!(named("cargo test"), "cargo test");
        assert_eq!(
            named("/nix/store/a1p5-neovim/bin/nvim --clean"),
            "nvim --clean"
        );
    }

    #[test]
    fn an_agent_goes_by_its_name_then_its_topic_then_its_directory() {
        let titled = |topic: Option<&str>| {
            let titled = Some(api::Titled {
                topic: topic.map(str::to_owned),
            });
            known(&View {
                titled,
                ..view(1, 0, "/w/x", "claude")
            })
        };
        let untitled = view(1, 0, "/w/x", "claude");
        let named = agent("s", 1, Status::Idle, Some("fold"));
        let unnamed = agent("s", 1, Status::Idle, None);
        let topic = titled(Some("Fix the fold"));
        assert_eq!(label(Some(&named), &topic), "fold");
        assert_eq!(label(Some(&unnamed), &topic), "Fix the fold");
        assert_eq!(label(Some(&unnamed), &titled(None)), "w/x");
        assert_eq!(label(Some(&unnamed), &known(&untitled)), "w/x");
        let mut derived = agent("s", 1, Status::Idle, Some("lune-main"));
        let source = Some(NameSource::Derived.into());
        derived.name = derived.name.map(|name| api::Name { source, ..name });
        assert_eq!(label(Some(&derived), &topic), "Fix the fold");
        assert_eq!(label(Some(&derived), &titled(None)), "w/x");
        let mut auto = agent("s", 1, Status::Idle, Some("Feature parity"));
        auto.name = auto.name.map(|name| api::Name {
            source: Some(NameSource::Auto.into()),
            ..name
        });
        assert_eq!(label(Some(&auto), &titled(None)), "Feature parity");
        assert_eq!(label(Some(&auto), &topic), "Fix the fold");
        let kept = |agent: &Agent| Agent {
            topic: Some("Session folds".to_owned()),
            ..agent.clone()
        };
        assert_eq!(label(Some(&kept(&named)), &topic), "fold");
        assert_eq!(label(Some(&kept(&unnamed)), &topic), "Session folds");
        assert_eq!(label(Some(&kept(&derived)), &titled(None)), "Session folds");
        assert_eq!(label(Some(&kept(&auto)), &titled(None)), "Session folds");
        let blank_topic = |agent: &Agent| Agent {
            topic: Some("   ".to_owned()),
            ..agent.clone()
        };
        assert_eq!(
            label(Some(&blank_topic(&auto)), &titled(None)),
            "Feature parity"
        );
        assert_eq!(label(Some(&blank_topic(&auto)), &topic), "Fix the fold");
        assert_eq!(label(Some(&blank_topic(&unnamed)), &titled(None)), "w/x");

        let mut agy_auto = auto.clone();
        agy_auto.harness = Some(Harness::Antigravity.into());
        assert_eq!(label(Some(&agy_auto), &topic), "Feature parity");
        assert_eq!(label(Some(&kept(&agy_auto)), &topic), "Session folds");

        let mut pi_unnamed = unnamed.clone();
        pi_unnamed.harness = Some(Harness::Pi.into());
        assert_eq!(label(Some(&pi_unnamed), &topic), "w/x");

        let ended_titled = known(&View {
            command: None,
            held: true,
            titled: Some(api::Titled {
                topic: Some("Fix the fold".to_owned()),
            }),
            ..view(2, 0, "/w/x", "claude")
        });
        assert_eq!(label(None, &ended_titled), "Fix the fold");
        let ended_untitled = known(&View {
            command: None,
            held: true,
            titled: None,
            ..view(2, 0, "/w/x", "claude")
        });
        assert_eq!(label(None, &ended_untitled), "w/x");
        assert_eq!(label(None, &topic), "Fix the fold");
        let stale_shell = known(&View {
            titled: Some(api::Titled {
                topic: Some("Fix the fold".to_owned()),
            }),
            ..view(3, 0, "/w/x", "-fish")
        });
        assert_eq!(label(None, &stale_shell), "w/x");
        let stale_nvim = known(&View {
            titled: Some(api::Titled {
                topic: Some("Fix the fold".to_owned()),
            }),
            ..view(4, 0, "/w/x", "nvim a")
        });
        assert_eq!(label(None, &stale_nvim), "nvim a");
        let stale_agy = known(&View {
            titled: Some(api::Titled {
                topic: Some("Fix the fold".to_owned()),
            }),
            ..view(5, 0, "/w/x", "agy")
        });
        assert_eq!(label(None, &stale_agy), "agy");

        for weird_dir in ["/ ", "/   ", "/\u{00a0}"] {
            let weird_view = known(&view(6, 0, weird_dir, "-fish"));
            assert_eq!(label(None, &weird_view), weird_dir);
            assert_eq!(label(Some(&unnamed), &weird_view), weird_dir);
        }
    }

    #[test]
    fn view_titles_match_the_sidebar_row_for_agents_and_shells() {
        let mut sidebar = fresh();
        let renamed_agent = agent("s", 1, Status::Idle, Some("fold"));
        let mut agy_auto = agent("s", 2, Status::Busy, Some("Initial agy title"));
        agy_auto.harness = Some(Harness::Antigravity.into());
        agy_auto.name = agy_auto.name.map(|name| api::Name {
            source: Some(NameSource::Auto.into()),
            ..name
        });
        let mut agy_live = agent("s", 3, Status::Busy, Some("Initial agy title"));
        agy_live.harness = Some(Harness::Antigravity.into());
        agy_live.name = agy_live.name.map(|name| api::Name {
            source: Some(NameSource::Auto.into()),
            ..name
        });
        agy_live.topic = Some("View tabs".to_owned());

        let worktree_id = tab_of(10, 0);
        let ran = View {
            shell: Some(Shell {
                doing: Some(Doing::Ended(Ended {
                    command: Some("cargo test".to_owned()),
                    at: Some(Timestamp {
                        seconds: 100,
                        nanos: 0,
                    }),
                    ending: Some(ended::Ending::Status(0)),
                    took: Some(prost_types::Duration {
                        seconds: 6,
                        nanos: 0,
                    }),
                })),
            }),
            ..view(6, 0, "/w/lune/main", "-fish")
        };
        let blank_ran = View {
            shell: Some(Shell {
                doing: Some(Doing::Ended(Ended {
                    command: Some("   ".to_owned()),
                    at: Some(Timestamp {
                        seconds: 100,
                        nanos: 0,
                    }),
                    ending: Some(ended::Ending::Status(0)),
                    took: Some(prost_types::Duration {
                        seconds: 6,
                        nanos: 0,
                    }),
                })),
            }),
            ..view(7, 0, "/ ", "-fish")
        };
        let ended = View {
            command: None,
            held: true,
            titled: Some(api::Titled {
                topic: Some("Finished session".to_owned()),
            }),
            ..view(8, 0, "/w/lune/main", "claude")
        };
        let agy_with_stale_osc = View {
            titled: Some(api::Titled {
                topic: Some("Stale claude topic".to_owned()),
            }),
            ..view(2, 0, "/w/lune/main", "agy")
        };
        let views = vec![
            view(1, 0, "/w/lune/main", "claude"),
            agy_with_stale_osc,
            view(3, 0, "/w/lune/main", "agy"),
            view(4, 0, "/w/lune/main", "nvim Cargo.toml"),
            view(5, 0, "/w/lune/main", "-fish"),
            ran,
            blank_ran,
            ended,
        ];
        sidebar.hear(host(
            vec![session("s", 10, views)],
            vec![renamed_agent, agy_auto, agy_live],
        ));

        let titles = sidebar
            .view_titles(&Machine::Local, worktree_id)
            .expect("worktree titles");
        let at = |id: u32| titles.get(&view_id_in(10, id)).map(String::as_str);
        assert_eq!(at(1), Some("fold"));
        assert_eq!(at(2), Some("Initial agy title"));
        assert_eq!(at(3), Some("View tabs"));
        assert_eq!(at(4), Some("nvim Cargo.toml"));
        assert_eq!(at(5), Some("lune/main"));
        assert_eq!(at(6), Some("cargo test"));
        assert_eq!(at(7), Some("/ "));
        assert_eq!(at(8), Some("Finished session"));
    }

    #[test]
    fn a_view_s_icon_says_what_runs_in_it_in_a_column_of_its_own() {
        let mut sidebar = fresh();
        let sudo = "/nix/store/fdsygnh4wvr7g860ba3cwlcksn8v1pc5-sudo-1.9.17p2/bin/sudo -k nvim x";
        sidebar.hear(host(
            vec![session(
                "s",
                10,
                vec![
                    view(1, 0, "/w/a", "cargo test"),
                    view(2, 1, "/w/b", sudo),
                    view(3, 2, "/w/c", "make"),
                    view(4, 3, "/w/d", "dash"),
                ],
            )],
            vec![agent("s", 1, Status::Idle, Some("fold"))],
        ));
        let lines = screen(&mut sidebar, false, 32, 13);
        assert_eq!(
            lines[6..],
            [
                "  •✓ \u{ec82} fold                 1m",
                "  ▾ Tab #2",
                "     \u{e6ae} sudo -k nvim x",
                "  ▾ Tab #3",
                "       make",
                "  ▾ Tab #4",
                "     \u{e795} w/d",
            ]
        );
    }

    #[test]
    fn an_agent_s_icon_is_its_harness_s() {
        let mut sidebar = fresh();
        let of = |id: u32, harness: Option<i32>| Agent {
            harness,
            ..agent("s", id, Status::Idle, Some("x"))
        };
        let views = (1..=3).map(|id| view(id, id, "/w/a", "nvim")).collect();
        let agents = vec![
            of(1, Some(Harness::Pi.into())),
            of(2, None),
            of(3, Some(99)),
        ];
        sidebar.hear(host(vec![session("s", 10, views)], agents));
        let start = |line: &String| line.chars().take(8).collect::<String>();
        let lines = screen(&mut sidebar, false, 32, 13);
        assert_eq!(
            [6, 8, 10].map(|at| start(&lines[at])),
            ["  •✓ \u{f03ff} x", "  •✓ \u{ec82} x", "  •✓ \u{e6ae} x"]
        );
    }

    #[test]
    fn a_word_an_agent_says_is_marked_in_the_one_column_a_mark_takes() {
        let words = ["compacting", "ßa", "日本", "\u{301}a"];
        let says = |view: u32, word: &str| Agent {
            status: Some(Reported::OtherStatus(word.to_owned())),
            ..agent("s", view, Status::Idle, Some("x"))
        };
        let mut sidebar = fresh();
        let views = (1..=4).map(|id| view(id, id, "/w/a", "claude")).collect();
        let agents = words
            .into_iter()
            .zip(1..)
            .map(|(word, id)| says(id, word))
            .collect();
        sidebar.hear(host(vec![session("s", 10, views)], agents));
        let start = |line: &String| line.chars().take(8).collect::<String>();
        let lines = screen(&mut sidebar, false, 32, 14);
        assert_eq!(
            [6, 8, 10, 12].map(|at| start(&lines[at])),
            [
                "   C \u{ec82} x",
                "   S \u{ec82} x",
                "   ? \u{ec82} x",
                "   ? \u{ec82} x"
            ]
        );
    }

    #[test]
    fn a_view_with_no_agent_in_it_is_dimmed() {
        let mut sidebar = two_sessions();
        let buffer = drawn(&mut sidebar, false, 32, 10);
        let dim = |y: u16| [5_u16, 7].map(|x| buffer[(x, y)].modifier.contains(Modifier::DIM));
        assert_eq!((dim(6), dim(8)), ([false, false], [true, true]));
    }

    #[derive(Clone, Copy, Debug, PartialEq, Eq)]
    struct Painted {
        fg: Color,
        bold: bool,
        dim: bool,
    }

    impl Painted {
        fn plain(fg: Color) -> Self {
            Painted {
                fg,
                bold: false,
                dim: false,
            }
        }

        fn bold(fg: Color) -> Self {
            Painted {
                bold: true,
                ..Painted::plain(fg)
            }
        }

        fn dim(fg: Color) -> Self {
            Painted {
                dim: true,
                ..Painted::plain(fg)
            }
        }
    }

    fn painted(buffer: &Buffer, x: u16, y: u16) -> Painted {
        let cell = &buffer[(x, y)];
        Painted {
            fg: cell.fg,
            bold: cell.modifier.contains(Modifier::BOLD),
            dim: cell.modifier.contains(Modifier::DIM),
        }
    }

    #[test]
    fn each_state_styles_its_row_past_the_mark() {
        let mut sidebar = fresh();
        sidebar.hear(host(
            vec![own_session(
                "s",
                1,
                vec![
                    view(1, 0, "/w/lune/main", "claude"),
                    view(2, 0, "/w/lune/main", "claude"),
                    view(3, 0, "/w/lune/main", "claude"),
                    view(4, 0, "/w/lune/main", "fish"),
                ],
            )],
            vec![
                in_own(agent("s", 1, Status::Waiting, Some("asks")), 1, 1),
                in_own(agent("s", 2, Status::Idle, Some("ended")), 1, 2),
                in_own(agent("s", 3, Status::Busy, Some("works")), 1, 3),
            ],
        ));
        let buffer = drawn(&mut sidebar, false, 32, 10);
        let row = |y| [5, 7, 29].map(|x| painted(&buffer, x, y));
        let (plain, dim) = (
            Painted::plain(moonlight::TEXT),
            Painted::dim(moonlight::TEXT),
        );
        let accent = Painted::bold(ACCENT);
        let green = Painted::bold(moonlight::GREEN);
        assert_eq!(row(6), [accent, accent, dim], "waiting");
        assert_eq!(row(7), [green, green, green], "done");
        assert_eq!(row(8), [plain, plain, dim], "working");
        assert_eq!(row(9)[..2], [dim, dim], "no agent");
    }

    #[test]
    fn a_folded_row_takes_the_look_of_its_loudest_view() {
        let mut sidebar = two_sessions();
        for tab in [tab_of(10, 0), tab_of(10, 1)] {
            sidebar.edit(|state| {
                let _ = state.folds.set(Fold::Worktree(&Machine::Local, tab), true);
            });
        }
        fold(&mut sidebar, "newer");
        sidebar.hear(with_nvim());
        let buffer = drawn(&mut sidebar, false, 32, 10);
        assert_eq!(painted(&buffer, 5, 5), Painted::bold(ACCENT), "waiting");
        assert_eq!(
            painted(&buffer, 5, 6),
            Painted::dim(moonlight::TEXT),
            "nothing going on"
        );
        let newer = colour_of(project_named(&sidebar, "newer"));
        assert_eq!(
            painted(&buffer, 3, 8),
            Painted::dim(newer),
            "a folded project"
        );
        assert!(!painted(&buffer, 3, 4).dim, "an open project");
    }

    #[test]
    fn a_folded_failure_outshouts_a_folded_done() {
        let mut failed = agent("s", 2, Status::Idle, Some("broke"));
        failed.reported_status = Some(api::agent::ReportedStatus::Error(api::ErrorStatus {
            message: Some("boom".to_owned()),
        }));
        let views = vec![
            view(1, 0, "/w/lune/main", "claude"),
            view(2, 0, "/w/lune/main", "claude"),
        ];
        let done = agent("s", 1, Status::Idle, Some("ended"));
        let mut sidebar = fresh();
        sidebar.hear(host(
            vec![session("s", 10, views.clone())],
            vec![done.clone()],
        ));
        let both = host(vec![session("s", 10, views)], vec![done, failed]);
        sidebar.hear(both.clone());
        let (lines, _) = seen_at(&mut sidebar, false, 32, 10, moment(160_000));
        let row = |text: &str| {
            let y = lines.iter().position(|line| line.contains(text));
            u16::try_from(y.expect("a row")).unwrap()
        };
        let (ended, broke) = (row("ended"), row("broke"));
        let buffer = drawn_at(&mut sidebar, false, 32, 10, moment(160_000));
        assert_eq!(painted(&buffer, 7, ended), Painted::bold(moonlight::GREEN));
        assert_eq!(painted(&buffer, 7, broke), Painted::bold(moonlight::RED));
        sidebar.edit(|state| {
            let _ = state
                .folds
                .set(Fold::Worktree(&Machine::Local, tab_of(10, 0)), true);
        });
        sidebar.hear(both);
        let (lines, _) = seen_at(&mut sidebar, false, 32, 10, moment(160_000));
        let y = lines.iter().position(|line| line.contains("Tab #1"));
        let y = u16::try_from(y.expect("the folded worktree's row")).unwrap();
        assert!(
            lines.iter().all(|line| !line.contains("broke")),
            "folded away"
        );
        let buffer = drawn_at(&mut sidebar, false, 32, 10, moment(160_000));
        assert_eq!(painted(&buffer, 5, y), Painted::bold(moonlight::RED));
    }

    #[test]
    fn each_mark_read_and_unread_has_one_look() {
        let looks = [
            (Mark::Waiting, Look::Waiting, Look::Waiting),
            (Mark::Idle, Look::Seen, Look::Done),
            (Mark::Finished, Look::Done, Look::Done),
            (Mark::Busy, Look::Working, Look::News),
            (Mark::Error, Look::Seen, Look::Failed),
            (Mark::Shell, Look::Plain, Look::News),
            (Mark::Other('C'), Look::Plain, Look::News),
            (Mark::Unreported, Look::Plain, Look::News),
            (Mark::Passed, Look::Done, Look::Done),
            (Mark::Failed, Look::Failed, Look::Failed),
            (Mark::Ran, Look::News, Look::News),
        ];
        for (mark, read, unread) in &looks {
            assert_eq!(Look::of(Some(mark), false), *read, "{mark:?} read");
            assert_eq!(Look::of(Some(mark), true), *unread, "{mark:?} unread");
        }
        assert_eq!(Look::of(None, false), Look::Seen);
        assert_eq!(Look::of(None, true), Look::News);
        let marks = looks.map(|(mark, ..)| Some(mark));
        for mark in marks.into_iter().chain([None]) {
            for unread in [false, true] {
                let marked = mark.clone().map(|mark| Marked { mark, since: None });
                let look = Look::of(mark.as_ref(), unread);
                if dotted(unread, marked.as_ref()) {
                    assert!(look >= Look::News, "{mark:?} dotted is {look:?}");
                }
            }
        }
    }

    #[test]
    fn a_folded_project_whose_flow_needs_you_does_not_dim() {
        let mut sidebar = fresh();
        let views = vec![view(1, 0, "/w/a", "fish"), view(2, 1, "/w/b", "fish")];
        let mut flowing = host(vec![own_session("s", 1, views)], Vec::new());
        merge_waits_in(flowing.projects.as_mut(), 1, 1);
        sidebar.hear(flowing.clone());
        fold(&mut sidebar, "s");
        sidebar.hear(flowing);
        let (lines, _) = seen_at(&mut sidebar, false, 32, 10, moment(160_000));
        let y = lines.iter().position(|line| line.contains(" s"));
        let y = u16::try_from(y.expect("the folded project's row")).unwrap();
        let buffer = drawn(&mut sidebar, false, 32, 10);
        let name = painted(&buffer, 3, y);
        assert_eq!((name.bold, name.dim), (true, false));
        assert!(sidebar.rows.iter().any(Row::needs_you));
    }

    #[test]
    fn a_folded_shell_agent_draws_plain() {
        let views = vec![view(1, 0, "/w/lune/main", "claude")];
        let shell = agent("s", 1, Status::Shell, Some("back"));
        let mut sidebar = fresh();
        sidebar.hear(host(
            vec![session("s", 10, views.clone())],
            vec![shell.clone()],
        ));
        sidebar.edit(|state| {
            let _ = state
                .folds
                .set(Fold::Worktree(&Machine::Local, tab_of(10, 0)), true);
        });
        sidebar.hear(host(vec![session("s", 10, views)], vec![shell]));
        let (lines, _) = seen_at(&mut sidebar, false, 32, 10, moment(160_000));
        let y = lines.iter().position(|line| line.contains("Tab #1"));
        let y = u16::try_from(y.expect("the folded worktree's row")).unwrap();
        let buffer = drawn(&mut sidebar, false, 32, 10);
        assert_eq!(painted(&buffer, 5, y), Painted::plain(moonlight::TEXT));
    }

    #[test]
    fn a_view_holds_the_agent_started_at_a_prompt() {
        let mut prompt = agent("s", 1, Status::Idle, Some("prompt"));
        prompt.started_at = Some(Timestamp {
            seconds: 90,
            nanos: 0,
        });
        let mut headless = agent("s", 1, Status::Busy, Some("headless"));
        headless.entrypoint = Some("sdk-cli".to_owned());
        let agents = [in_own(headless, 1, 1), in_own(prompt, 1, 1)];
        let seated = seated(&agents);
        assert_eq!(
            seated
                .get(&view_key(1, 1).key())
                .and_then(|agent| agent.name.as_ref())
                .map(|name| name.text.as_str()),
            Some("prompt")
        );
    }

    #[test]
    fn a_view_holds_the_pi_agent_started_at_a_prompt() {
        let of = |name: &str, mode: &str, started: i64| Agent {
            harness: Some(Harness::Pi.into()),
            entrypoint: Some(mode.to_owned()),
            started_at: Some(Timestamp {
                seconds: started,
                nanos: 0,
            }),
            ..agent("s", 1, Status::Idle, Some(name))
        };
        let agents = [of("on its own", "print", 10), of("prompt", "tui", 90)];
        let agents = agents.map(|agent| in_own(agent, 1, 1));
        let seated = seated(&agents);
        let at = view_key(1, 1).key();
        let name = seated.get(&at).and_then(|agent| agent.name.as_ref());
        assert_eq!(name.map(|name| name.text.as_str()), Some("prompt"));
    }

    #[test]
    fn an_agent_is_at_a_prompt_by_its_harness_s_word() {
        let (claude, pi) = (Some(Harness::ClaudeCode.into()), Some(Harness::Pi.into()));
        let cases = [
            (claude, "cli", true),
            (None, "cli", true),
            (pi, "tui", true),
            (claude, "tui", false),
            (pi, "cli", false),
            (pi, "print", false),
            (Some(99), "cli", false),
        ];
        for (harness, word, at) in cases {
            let agent = Agent {
                harness,
                entrypoint: Some(word.to_owned()),
                ..agent("s", 1, Status::Idle, None)
            };
            assert_eq!(agent.at_a_prompt(), at, "{harness:?} {word}");
        }
    }

    fn in_shell(id: u32, doing: Doing) -> View {
        View {
            shell: Some(Shell { doing: Some(doing) }),
            ..view(id, 0, "/w/lune/main", "fish")
        }
    }

    fn going(command: &str, since: i64, front: Front) -> Doing {
        let since = Some(Timestamp {
            seconds: since,
            nanos: 0,
        });
        Doing::Going(Going {
            command: Some(command.to_owned()),
            since,
            front: front.into(),
        })
    }

    fn ended(command: &str, status: Option<i32>, millis: i32) -> Doing {
        let (seconds, nanos) = ((millis / 1000).into(), millis % 1000 * 1_000_000);
        let took = Some(prost_types::Duration { seconds, nanos });
        let at = Some(Timestamp {
            seconds: 130,
            nanos: 0,
        });
        let ending = status.map(ended::Ending::Status);
        Doing::Ended(Ended {
            command: Some(command.to_owned()),
            at,
            ending,
            took,
        })
    }

    #[test]
    fn what_a_shell_said_it_ran_is_read_as_it_comes() {
        let said = |doing| ran(&Told::of(Some(&Shell { doing: Some(doing) })));
        let at = SystemTime::UNIX_EPOCH + Duration::from_secs(130);
        let command = Said::new("make".to_owned()).unwrap();
        let make = Ran::Ended(menu::Ended {
            command,
            ending: Some(Ending::Exited(2)),
            at,
        });
        assert_eq!(said(ended("make", Some(2), 10)), make);
        assert_eq!(said(ended("", Some(0), 10)), Ran::Unknown);
        let Doing::Ended(untimed) = ended("make", Some(2), 10) else {
            panic!("an end");
        };
        assert_eq!(
            said(Doing::Ended(Ended {
                at: None,
                ..untimed
            })),
            Ran::Unknown
        );
        assert_eq!(said(going("", 100, Front::Working)), Ran::Unknown);
        let Doing::Going(working) = going("make", 100, Front::Working) else {
            panic!("a command going");
        };
        assert_eq!(
            said(Doing::Going(Going {
                command: None,
                ..working
            })),
            Ran::Going(None)
        );
        let unsaid = Ended {
            command: None,
            ..untimed
        };
        assert_eq!(said(Doing::Ended(unsaid.clone())), Ran::EndedUnsaid);
        assert_eq!(
            said(Doing::Ended(Ended { at: None, ..unsaid })),
            Ran::Unknown
        );
        assert_eq!(ran(&Told::of(Some(&Shell { doing: None }))), Ran::Unknown);
        assert_eq!(ran(&Told::of(None)), Ran::Unhooked);
        assert_eq!(said(Doing::Ready(())), Ran::Ready);
    }

    #[test]
    fn a_command_has_an_agent_s_marks_and_its_row_is_named_for_it() {
        let mut sidebar = fresh();
        let stopped = Doing::Stopped(Stopped {
            command: Some("make".to_owned()),
            at: Some(Timestamp {
                seconds: 130,
                nanos: 0,
            }),
        });
        let nvim = in_shell(3, going("nvim notes", 100, Front::Interactive));
        let nvim = View {
            command: Some("nvim notes".to_owned()),
            ..nvim
        };
        sidebar.hear(host(
            vec![session(
                "s",
                10,
                vec![
                    in_shell(1, going("cargo build --release", 100, Front::Working)),
                    in_shell(2, going("sudo -k true", 100, Front::Asking)),
                    nvim,
                    in_shell(4, ended("cargo test", Some(0), 41_873)),
                    in_shell(5, ended("cargo clippy", Some(101), 5_000)),
                    in_shell(6, ended("cargo run", None, 7_000)),
                    in_shell(7, ended("ls", Some(0), 20)),
                    in_shell(8, stopped),
                    in_shell(9, Doing::Ready(())),
                ],
            )],
            Vec::new(),
        ));
        assert_eq!(
            screen(&mut sidebar, false, 32, 15),
            [
                " ☾ lune  1 project  ●1  •3  ⠋1",
                "",
                " ▾ \u{f108} MAC                    ●1",
                "",
                " ● s                        ●1",
                "  ▾ Tab #1                  ●1",
                "   ⠋ \u{e795} cargo build --rele… 59s",
                "   ● \u{e795} sudo -k true        59s",
                "     \u{e6ae} nvim notes",
                "  •✓ \u{e795} cargo test          29s",
                "  •✗ \u{e795} cargo clippy        29s",
                "  •$ \u{e795} cargo run           29s",
                "     \u{e795} lune/main",
                "     \u{e795} lune/main",
                "     \u{e795} lune/main",
            ]
        );
        let buffer = drawn(&mut sidebar, false, 32, 15);
        let label = |y| painted(&buffer, 7, y);
        let text = moonlight::TEXT;
        assert_eq!(label(6), Painted::plain(text), "working");
        assert_eq!(label(7), Painted::bold(ACCENT), "waiting");
        assert_eq!(label(9), Painted::bold(moonlight::GREEN), "passed");
        assert_eq!(label(10), Painted::bold(moonlight::RED), "failed");
        assert_eq!(label(11), Painted::bold(text), "ran");
        assert_eq!(label(12), Painted::dim(text), "back to its shell");
        assert!(sidebar.turning());
    }

    fn moment(millis: u64) -> Moment {
        static START: LazyLock<Instant> = LazyLock::new(Instant::now);
        let since = Duration::from_millis(millis);
        Moment {
            system: SystemTime::UNIX_EPOCH + since,
            steady: *START + since,
        }
    }

    fn tick(sidebar: &mut Sidebar, millis: u64) {
        let _ = sidebar.ticked(moment(millis), true);
    }

    fn dimmed(sidebar: &mut Sidebar, x: u16, y: u16, now: Moment) -> bool {
        drawn_at(sidebar, false, 32, 8, now)[(x, y)]
            .modifier
            .contains(Modifier::DIM)
    }

    #[test]
    fn the_picker_gets_an_agents_directory_as_its_last_two_parts() {
        let mut sidebar = fresh();
        sidebar.hear(host(
            vec![session(
                "s",
                10,
                vec![view(1, 0, "/home/me/src/lune/pr-12", "claude")],
            )],
            vec![agent("s", 1, Status::Idle, None)],
        ));
        let agents = sidebar.listing().local.agents;
        let dirs: Vec<&str> = agents.iter().map(|seated| seated.dir.as_str()).collect();
        assert_eq!(dirs, ["lune/pr-12"]);
    }

    #[test]
    fn what_finished_has_the_dot_until_you_stay_in_its_view() {
        let mut sidebar = fresh();
        sidebar.hear(host(
            vec![own_session(
                "s",
                1,
                vec![
                    view(1, 0, "/w/lune/main", "claude"),
                    in_shell(2, ended("cargo test", Some(0), 5_000)),
                    view(3, 3, "/w/a", "fish"),
                ],
            )],
            vec![in_own(agent("s", 1, Status::Idle, Some("fold")), 1, 1)],
        ));
        let lines = |sidebar: &mut Sidebar, now| {
            let _ = sidebar.ticked(now, true);
            seen_at(sidebar, false, 32, 10, now).0
        };
        assert_eq!(
            lines(&mut sidebar, moment(160_000)),
            [
                " ☾ lune  1 project          •2",
                "",
                " ▾ \u{f108} MAC",
                "",
                " ● s",
                "  ▾ Tab #1",
                "  •✓ \u{ec82} fold                 1m",
                "  •✓ \u{e795} cargo test          29s",
                "  ▾ Tab #4",
                "     \u{e795} w/a",
            ]
        );
        assert!(!dimmed(&mut sidebar, 3, 6, moment(160_000)));
        let label =
            |sidebar: &mut Sidebar, y, now| painted(&drawn_at(sidebar, false, 32, 8, now), 7, y);
        let green = Painted::bold(moonlight::GREEN);
        assert_eq!(label(&mut sidebar, 6, moment(160_000)), green);
        assert_eq!(label(&mut sidebar, 7, moment(160_000)), green);
        assert_eq!(sidebar.listing().local.agents[0].mark, Mark::Finished);
        step_onto_its_first_view(&mut sidebar);
        sidebar.key(
            &KeyEvent::new(KeyCode::Char('h'), KeyModifiers::NONE),
            moment(160_000),
        );
        assert!(lines(&mut sidebar, moment(160_000))[5].ends_with(" •"));
        sidebar.key(
            &KeyEvent::new(KeyCode::Char('l'), KeyModifiers::NONE),
            moment(160_000),
        );

        let s = |view| tab_view_of("s", 1, if view == 3 { 3 } else { 0 }, view);
        sit(&mut sidebar, &s(2));
        assert_eq!(
            lines(&mut sidebar, moment(160_000))[7],
            "▌    \u{e795} lune/main"
        );
        sit(&mut sidebar, &s(1));
        lines(&mut sidebar, moment(160_500));
        lines(&mut sidebar, moment(161_500));
        sit(&mut sidebar, &s(3));
        assert_eq!(
            lines(&mut sidebar, moment(162_000))[..8],
            [
                " ☾ lune  1 project          •1",
                "",
                " ▾ \u{f108} MAC",
                "",
                " ● s",
                "  ▾ Tab #1",
                "   ✓ \u{ec82} fold                 1m",
                "  •✓ \u{e795} cargo test          31s",
            ]
        );
        assert!(dimmed(&mut sidebar, 3, 6, moment(162_000)));
        assert!(dimmed(&mut sidebar, 7, 6, moment(162_000)));
        assert!(dimmed(&mut sidebar, 29, 6, moment(162_000)));
        assert_eq!(label(&mut sidebar, 7, moment(162_000)), green);
        assert_eq!(sidebar.listing().local.agents[0].mark, Mark::Idle);
        let u = KeyEvent::new(KeyCode::Char('u'), KeyModifiers::NONE);
        assert_eq!(lit_place(&sidebar), Some(s(1)));
        sidebar.key(&u, moment(162_000));
        assert_eq!(label(&mut sidebar, 6, moment(162_000)), green);
        let check = painted(&drawn_at(&mut sidebar, false, 32, 8, moment(162_000)), 3, 6);
        assert_eq!(check, green, "the check says done with its label");
        sidebar.key(&u, moment(162_000));
        assert!(dimmed(&mut sidebar, 7, 6, moment(162_000)));
        assert!(dimmed(&mut sidebar, 3, 6, moment(162_000)));

        sit(&mut sidebar, &s(2));
        lines(&mut sidebar, moment(163_000));
        lines(&mut sidebar, moment(164_000));
        sit(&mut sidebar, &s(3));
        let seen = lines(&mut sidebar, moment(164_500));
        assert_eq!(seen[0], " ☾ lune  1 project");
        assert_eq!(seen[7], "     \u{e795} lune/main");
        assert!(dimmed(&mut sidebar, 7, 7, moment(164_500)));
    }

    #[test]
    fn u_marks_a_view_unread_until_you_come_back_to_it() {
        let mut sidebar = own_two_sessions();
        let older = |view| own_view_of("older", 1, view);
        let u = KeyEvent::new(KeyCode::Char('u'), KeyModifiers::NONE);
        let nvim = |sidebar: &mut Sidebar, now| {
            let _ = sidebar.ticked(now, true);
            let lines = seen_at(sidebar, true, 32, 12, now).0;
            lines
                .into_iter()
                .find(|line| line.contains("nvim"))
                .expect("nvim's row")
        };
        let bold = |sidebar: &mut Sidebar, now| {
            let lines = seen_at(sidebar, true, 32, 12, now).0;
            let y = lines.iter().position(|line| line.contains("nvim"));
            let y = u16::try_from(y.expect("nvim's row")).unwrap();
            painted(&drawn_at(sidebar, true, 32, 12, now), 7, y).bold
        };
        sit(&mut sidebar, &older(2));
        nvim(&mut sidebar, moment(160_000));
        sidebar.key(&u, moment(161_000));
        assert_eq!(
            nvim(&mut sidebar, moment(165_000)),
            "▌ •  \u{e6ae} nvim src/main.rs"
        );
        assert!(screen(&mut sidebar, true, 32, 7)[0].ends_with(" ●1  •1"));

        sit(&mut sidebar, &older(1));
        nvim(&mut sidebar, moment(166_000));
        sit(&mut sidebar, &older(2));
        assert_eq!(
            nvim(&mut sidebar, moment(167_000)),
            "▌ •  \u{e6ae} nvim src/main.rs"
        );
        assert_eq!(
            nvim(&mut sidebar, moment(168_000)),
            "▌    \u{e6ae} nvim src/main.rs"
        );

        assert!(!bold(&mut sidebar, moment(168_000)));

        sidebar.key(&u, moment(168_000));
        assert_eq!(
            nvim(&mut sidebar, moment(168_000)),
            "▌ •  \u{e6ae} nvim src/main.rs"
        );
        assert!(bold(&mut sidebar, moment(168_000)));
        sidebar.key(&u, moment(168_000));
        assert_eq!(
            nvim(&mut sidebar, moment(168_000)),
            "▌    \u{e6ae} nvim src/main.rs"
        );
        assert!(!bold(&mut sidebar, moment(168_000)));
    }

    fn own_idle_agent() -> Host {
        host(
            vec![own_session(
                "s",
                1,
                vec![
                    view(1, 0, "/w/lune/main", "claude"),
                    view(3, 1, "/w/a", "fish"),
                ],
            )],
            vec![in_own(agent("s", 1, Status::Idle, Some("fold")), 1, 1)],
        )
    }

    fn idle_agent() -> Host {
        host(
            vec![session(
                "s",
                10,
                vec![
                    view(1, 0, "/w/lune/main", "claude"),
                    view(3, 1, "/w/a", "fish"),
                ],
            )],
            vec![agent("s", 1, Status::Idle, Some("fold"))],
        )
    }

    fn agent_row(sidebar: &mut Sidebar, now: Moment, watched: bool) -> String {
        let _ = sidebar.ticked(now, watched);
        seen_at(sidebar, false, 32, 10, now).0[6].clone()
    }

    #[test]
    fn a_view_is_yours_only_while_lune_s_window_has_the_focus() {
        let mut sidebar = fresh();
        sidebar.hear(own_idle_agent());
        let s = |view| own_view_of("s", 1, view);
        sit(&mut sidebar, &s(1));
        agent_row(&mut sidebar, moment(160_000), false);
        agent_row(&mut sidebar, moment(165_000), false);
        sit(&mut sidebar, &s(3));
        let new = "  •✓ \u{ec82} fold                 1m";
        assert_eq!(agent_row(&mut sidebar, moment(166_000), true), new);

        sit(&mut sidebar, &s(1));
        agent_row(&mut sidebar, moment(167_000), false);
        agent_row(&mut sidebar, moment(168_000), true);
        agent_row(&mut sidebar, moment(169_000), true);
        sit(&mut sidebar, &s(3));
        let seen = "   ✓ \u{ec82} fold                 1m";
        assert_eq!(agent_row(&mut sidebar, moment(170_000), true), seen);
    }

    #[test]
    fn u_marks_a_view_with_the_dot_read() {
        let mut sidebar = fresh();
        sidebar.hear(own_idle_agent());
        sit(&mut sidebar, &own_view_of("s", 1, 3));
        let key = |c| KeyEvent::new(KeyCode::Char(c), KeyModifiers::NONE);
        let row = |sidebar: &mut Sidebar, now| {
            let _ = sidebar.ticked(now, true);
            seen_at(sidebar, true, 32, 10, now).0[6].clone()
        };
        let (new, seen) = (
            "  •✓ \u{ec82} fold                 1m",
            "   ✓ \u{ec82} fold                 1m",
        );
        assert_eq!(row(&mut sidebar, moment(160_000)), new);
        sidebar.key(&key('k'), moment(160_000));
        sidebar.key(&key('u'), moment(160_000));
        assert_eq!(row(&mut sidebar, moment(160_000)), seen);

        sidebar.key(&key('u'), moment(161_000));
        assert_eq!(row(&mut sidebar, moment(161_000)), new);
        sidebar.key(&key('u'), moment(161_000));
        assert_eq!(row(&mut sidebar, moment(161_000)), seen);
        assert!(dimmed(&mut sidebar, 3, 5, moment(161_000)));
    }

    #[test]
    fn projects_of_one_name_keep_their_dots_apart() {
        let mut sidebar = fresh();
        let claude = || vec![view(1, 0, "/w/lune/main", "claude")];
        let twin = own_session("b", 1, claude());
        let mut there = in_own(agent("b", 1, Status::Idle, Some("fold")), 1, 1);
        there.pid = 2;
        sidebar.hear(host(
            vec![own_session("a", 2, claude()), twin],
            vec![
                in_own(agent("a", 1, Status::Idle, Some("fold")), 2, 1),
                there,
            ],
        ));
        sit(&mut sidebar, &own_view_of("a", 2, 1));
        let lines = |sidebar: &mut Sidebar, now| {
            let _ = sidebar.ticked(now, true);
            seen_at(sidebar, false, 32, 11, now).0
        };
        lines(&mut sidebar, moment(160_000));
        let lines = lines(&mut sidebar, moment(161_000));
        assert_eq!(
            [&lines[6], &lines[10]],
            [
                "▌  ✓ \u{ec82} fold                 1m",
                "  •✓ \u{ec82} fold                 1m"
            ]
        );
    }

    fn restored(mut host: Host, made: Timestamp, terminal: impl Fn(u32) -> u32) -> Host {
        let projects = host
            .projects
            .as_mut()
            .and_then(|projects| projects.held.as_mut());
        let Some(api::projects::Held::Kept(kept)) = projects else {
            panic!("kept projects");
        };
        for project in &mut kept.projects {
            let Some(api::project::Holds::Clone(clone)) = &mut project.holds else {
                panic!("a clone");
            };
            for held in clone
                .worktrees
                .iter_mut()
                .flat_map(|worktree| &mut worktree.terminals)
            {
                let Some(api::terminal::Found::Key(key)) = &mut held.found else {
                    panic!("a found terminal");
                };
                key.id = terminal(key.id);
                key.made_at = Some(made);
            }
        }
        host
    }

    #[test]
    fn a_view_keeps_its_marks_when_a_new_mux_gives_its_terminal_another_id() {
        let mut sidebar = fresh();
        let s = || {
            let views = vec![
                in_shell(1, ended("cargo test", Some(0), 5_000)),
                view(2, 0, "/w/c", "nvim src/main.rs"),
                view(3, 0, "/w/a", "fish"),
            ];
            host(vec![own_session("s", 1, views)], Vec::new())
        };
        sidebar.hear(s());
        sit(&mut sidebar, &own_view_of("s", 1, 3));
        let key = |c| KeyEvent::new(KeyCode::Char(c), KeyModifiers::NONE);
        let rows =
            |sidebar: &mut Sidebar| seen_at(sidebar, true, 32, 10, moment(160_000)).0[..9].to_vec();
        let marked = [
            "     \u{e795} lune/main",
            "  •  \u{e6ae} nvim src/main.rs",
            "▌    \u{e795} w/a",
        ];
        assert_eq!(
            rows(&mut sidebar)[6],
            "  •✓ \u{e795} cargo test          29s"
        );
        for asked in ['k', 'u', 'k', 'u'] {
            sidebar.key(&key(asked), moment(160_000));
        }
        assert_eq!(rows(&mut sidebar)[6..], marked);

        let made = Timestamp {
            seconds: 99,
            nanos: 0,
        };
        sidebar.hear(restored(s(), made, |id| id % 3 + 1));
        let fish = TerminalKey::of(&api::TerminalKey {
            id: 1,
            made_at: Some(made),
        })
        .unwrap();
        let s = WorktreePlace {
            project: project_row("s", 1),
            worktree: tab_of(1, 0),
        };
        let fish = ViewPlace::new(s, ViewKey::of(fish));
        sit(&mut sidebar, &Place::View(fish));
        assert_eq!(rows(&mut sidebar)[6..], marked);
    }

    fn views_waiting(views: &[u32], waiting: &[u32]) -> Host {
        let shown = views
            .iter()
            .map(|id| view(*id, 0, "/w/a", "claude"))
            .collect();
        let agents = views.iter().map(|id| {
            let status = if waiting.contains(id) {
                Status::Waiting
            } else {
                Status::Idle
            };
            in_own(agent("s", *id, status, None), 1, *id)
        });
        host(vec![own_session("s", 1, shown)], agents.collect())
    }

    fn press_n(sidebar: &mut Sidebar) -> Option<Place> {
        assert_eq!(sidebar.key(&char('n'), moment(160_000)), Asked::Nothing);
        lit_place(sidebar)
    }

    #[test]
    fn n_lights_the_nearest_row_that_needs_you_then_each_below_it_round_to_the_top() {
        let mut sidebar = fresh();
        sidebar.hear(views_waiting(&[1, 2, 3, 4, 5, 6], &[2, 6]));
        sidebar.focus(Keys::Sidebar, test_wall());
        let s = |view| own_view_of("s", 1, view);
        sidebar.light(Spot::Local(s(3)));
        assert_eq!(press_n(&mut sidebar), Some(s(2)));
        sidebar.light(Spot::Local(s(4)));
        assert_eq!(press_n(&mut sidebar), Some(s(6)));
        assert_eq!(press_n(&mut sidebar), Some(s(2)));
        assert_eq!(press_n(&mut sidebar), Some(s(6)));
        assert_eq!(sidebar.notices.newest(), None);
    }

    #[test]
    fn n_lights_a_folded_project_hiding_what_needs_you_and_says_when_nothing_else_does() {
        let mut sidebar = fresh();
        let views = |ids: &[u32]| {
            ids.iter()
                .map(|id| view(*id, 0, "/w/a", "claude"))
                .collect()
        };
        let agents = |status| vec![in_own(agent("b", 1, status, None), 2, 1)];
        let sessions = || {
            vec![
                own_session("a", 1, views(&[1, 2])),
                own_session("b", 2, views(&[1])),
            ]
        };
        sidebar.hear(host(sessions(), agents(Status::Waiting)));
        sidebar.focus(Keys::Sidebar, test_wall());
        fold(&mut sidebar, "b");
        sidebar.rebuild(test_wall());
        sidebar.light(Spot::Local(own_view_of("a", 1, 1)));
        let b = Place::Session(own_listed("b", 2));
        assert_eq!(press_n(&mut sidebar), Some(b.clone()));
        assert_eq!(sidebar.notices.newest(), None);
        assert_eq!(press_n(&mut sidebar), Some(b.clone()));
        assert_eq!(sidebar.notices.newest(), Some("nothing else needs you"));
        sidebar.hear(host(sessions(), agents(Status::Idle)));
        assert_eq!(press_n(&mut sidebar), Some(b));
        assert_eq!(sidebar.notices.newest(), Some("nothing needs you"));
    }

    #[test]
    fn the_tray_lists_each_worktree_with_its_views_and_goes_back_to_them() {
        let mut sidebar = fresh();
        let views =
            |ids: &[u32], cwd: &str| ids.iter().map(|id| view(*id, 0, cwd, "claude")).collect();
        let agents = vec![in_own(
            agent("b", 1, Status::Waiting, Some("fix the tray")),
            2,
            1,
        )];
        let sessions = vec![
            own_session("a", 1, views(&[1, 2], "/w/a")),
            own_session("b", 2, views(&[1], "/w/b")),
        ];
        sidebar.hear(host(sessions, agents));
        let tray = sidebar.tray(test_wall());
        let said: Vec<_> = tray
            .iter()
            .map(|worktree| {
                let views: Vec<_> = worktree
                    .views
                    .iter()
                    .map(|view| view.label.as_str())
                    .collect();
                (
                    worktree.name.as_str(),
                    worktree.badge.as_deref(),
                    worktree.needs_you,
                    views,
                )
            })
            .collect();
        assert_eq!(
            said,
            [
                ("a/Tab #1", None, false, vec!["claude", "claude"]),
                ("b/Tab #1", Some("●1"), true, vec!["fix the tray"]),
            ]
        );
        assert_eq!(tray[1].views[0].mark.as_deref(), Some("●"));
        assert_eq!(
            tray.iter()
                .map(|worktree| worktree.waiting)
                .collect::<Vec<_>>(),
            [0, 1]
        );
        assert_eq!(tray[1].folder, Some(std::path::PathBuf::from("/w/b")));
        let going = |worktree: &tray::Worktree, view: Option<ViewId>| Goes {
            on: worktree.on.clone(),
            project: worktree.project,
            worktree: worktree.id,
            view,
        };
        assert_eq!(
            sidebar.place_of(&going(&tray[1], Some(tray[1].views[0].id))),
            Some(own_view_of("b", 2, 1))
        );
        let Some(Place::Worktree(place)) = sidebar.place_of(&going(&tray[0], None)) else {
            panic!("a worktree's row goes to the worktree");
        };
        assert_eq!(place.project.id(), tray[0].project);
        let gone = ViewId::of(999).unwrap();
        assert_eq!(sidebar.place_of(&going(&tray[0], Some(gone))), None);
    }

    fn merge_waits_in(projects: Option<&mut api::Projects>, project: u64, tab: u32) {
        let Some(api::projects::Held::Kept(kept)) =
            projects.and_then(|projects| projects.held.as_mut())
        else {
            panic!("kept projects");
        };
        let Some(api::project::Holds::Clone(clone)) = &mut kept.projects[0].holds else {
            panic!("a clone");
        };
        let flowing = tab_of(project, tab).get();
        let worktree = clone.worktrees.iter_mut().find(|it| it.id == flowing);
        worktree.expect("the flowing worktree").flow = Some(api::FlowSummary {
            worktree: flowing,
            flow_name: "pr".to_owned(),
            mode: api::FlowMode::Interactive.into(),
            harness: Harness::ClaudeCode.into(),
            step_number: 4,
            step_total: 4,
            stage_label: "merge".to_owned(),
            badge: "4/4 merge".to_owned(),
            badge_kind: api::FlowBadgeKind::ConfirmMerge.into(),
            ..api::FlowSummary::default()
        });
    }

    #[test]
    fn n_lights_the_first_view_of_a_worktree_whose_flow_needs_you() {
        let mut sidebar = fresh();
        let views = vec![
            view(1, 0, "/w/a", "fish"),
            view(2, 0, "/w/a", "fish"),
            view(3, 1, "/w/b", "fish"),
            view(4, 1, "/w/b", "fish"),
        ];
        let mut host = host(vec![own_session("s", 1, views)], Vec::new());
        merge_waits_in(host.projects.as_mut(), 1, 1);
        sidebar.hear(host);
        sidebar.focus(Keys::Sidebar, test_wall());
        sidebar.light(Spot::Local(own_view_of("s", 1, 1)));
        assert_eq!(press_n(&mut sidebar), Some(tab_view_of("s", 1, 1, 3)));
    }

    #[test]
    fn n_passes_over_a_worktree_whose_views_the_row_bound_cut() {
        let mut sidebar = fresh();
        let tabs = |sizes: &[u32]| {
            let mut views = Vec::new();
            for (tab, size) in (0..).zip(sizes) {
                let first = u32::try_from(views.len()).unwrap() + 1;
                let cwd = format!("/w/{tab}");
                views.extend((first..first + size).map(|id| view(id, tab, &cwd, "fish")));
            }
            views
        };
        let full = || tabs(&[64; 16]);
        let mut host = host(vec![own_session("s", 1, full())], Vec::new());
        let mut remotes: Vec<api::Remote> = (1..=6)
            .map(|at| {
                remote(
                    &format!("r{at}"),
                    up(vec![session("p", 20, full())], Vec::new()),
                )
            })
            .collect();
        let mut sizes = [64; 15];
        sizes[13] = 49;
        sizes[14] = 2;
        let mut cut = up(vec![session("p", 20, tabs(&sizes))], Vec::new());
        let Reached::Host(there) = &mut cut else {
            panic!("a reached host");
        };
        merge_waits_in(there.projects.as_mut(), 20, 14);
        remotes.push(remote("r7", cut));
        host.remotes = remotes;
        sidebar.hear(host);
        sidebar.focus(Keys::Sidebar, test_wall());
        let rows = &sidebar.rows;
        assert_eq!(rows.len(), ROWS_MAX);
        let flowing = rows.last().is_some_and(|row| {
            matches!(
                row,
                Row::Worktree {
                    under: Under::Rows,
                    ..
                }
            ) && row.needs_you()
        });
        assert!(
            flowing,
            "the last row kept is the worktree whose flow needs you"
        );
        sidebar.light(Spot::Local(own_view_of("s", 1, 1)));
        assert_eq!(press_n(&mut sidebar), Some(own_view_of("s", 1, 1)));
        assert_eq!(sidebar.notices.newest(), Some("nothing needs you"));
    }

    fn held_as(mut host: Host, project: u64, view: u32, found: &api::terminal::State) -> Host {
        let projects = host
            .projects
            .as_mut()
            .and_then(|projects| projects.held.as_mut());
        let Some(api::projects::Held::Kept(kept)) = projects else {
            panic!("kept projects");
        };
        let id = view_id_in(project, view).get();
        let mut changed = 0;
        for project in &mut kept.projects {
            let Some(api::project::Holds::Clone(clone)) = &mut project.holds else {
                panic!("a clone");
            };
            let held = clone
                .worktrees
                .iter_mut()
                .flat_map(|worktree| &mut worktree.terminals);
            for held in held.filter(|held| held.id == id) {
                held.found = Some(match found {
                    api::terminal::State::StateLooking(()) => api::terminal::Found::Looking(()),
                    _ => api::terminal::Found::Lost(()),
                });
                held.state = Some(found.clone());
                held.command = None;
                held.titled = None;
                held.shell = None;
                held.held = false;
                changed += 1;
            }
        }
        assert_eq!(changed, 1, "one view {view} of project {project} is held");
        host
    }

    fn asleep(host: Host, project: u64, view: u32) -> Host {
        let sleeping = api::terminal::Sleeping {
            harness: lune_domain::agent::Harness::ClaudeCode.to_api().into(),
            topic: Some("fixing the tests".to_owned()),
            since: Some(Timestamp {
                seconds: 150,
                nanos: 0,
            }),
        };
        held_as(
            host,
            project,
            view,
            &api::terminal::State::Sleeping(sleeping),
        )
    }

    fn waking(host: Host, project: u64, view: u32) -> Host {
        held_as(host, project, view, &api::terminal::State::StateLooking(()))
    }

    fn lost(host: Host, project: u64, view: u32) -> Host {
        held_as(host, project, view, &api::terminal::State::StateLost(()))
    }

    fn views_listed(sidebar: &Sidebar) -> Vec<(u32, &'static str)> {
        let view = |id: ViewId| u32::try_from(id.get() % 1_000_000).unwrap();
        let listed = sidebar.rows.iter().filter_map(|row| match row {
            Row::View { view_id, .. } => Some((view(*view_id), "live")),
            Row::Sleeping {
                place,
                rest: Rest::Asleep,
                ..
            } => Some((view(place.view), "asleep")),
            Row::Sleeping {
                place,
                rest: Rest::Waking,
                ..
            } => Some((view(place.view), "waking")),
            Row::NonTerminal { place, .. } => Some((view(place.view), "non-terminal")),
            Row::Machine { .. }
            | Row::Project { .. }
            | Row::Worktree { .. }
            | Row::Making { .. } => None,
        });
        listed.collect()
    }

    fn lit_view(sidebar: &Sidebar) -> Option<u32> {
        let at = sidebar.row_of(sidebar.lit_spot()?)?;
        let (_, _, _, id) = sidebar.rows[at].view_in_worktree()?;
        Some(u32::try_from(id.get() % 1_000_000).unwrap())
    }

    fn three_views() -> Host {
        let views = vec![
            view(1, 0, "/w/a", "fish"),
            view(2, 0, "/w/a", "claude"),
            view(3, 0, "/w/a", "nvim src/main.rs"),
        ];
        host(vec![own_session("s", 1, views)], Vec::new())
    }

    #[test]
    fn a_sleeping_view_keeps_its_place_and_the_cursor_through_its_wake() {
        let mut sidebar = fresh();
        sidebar.hear(asleep(three_views(), 1, 2));
        assert_eq!(
            views_listed(&sidebar),
            [(1, "live"), (2, "asleep"), (3, "live")]
        );
        let at = sidebar
            .rows
            .iter()
            .find(|row| matches!(row, Row::Sleeping { .. }));
        let at = at.expect("the sleeping view has a row").spot();
        sidebar.light(at);
        assert_eq!(lit_view(&sidebar), Some(2));
        let screen_asleep = screen(&mut sidebar, true, 40, 8);

        sidebar.hear(waking(three_views(), 1, 2));
        assert_eq!(
            views_listed(&sidebar),
            [(1, "live"), (2, "waking"), (3, "live")],
            "a view keeps its row while it wakes"
        );
        assert_eq!(lit_view(&sidebar), Some(2));
        let screen_waking = screen(&mut sidebar, true, 40, 8);
        assert_eq!(screen_waking.len(), screen_asleep.len());
        let changed: Vec<_> = screen_asleep
            .iter()
            .zip(&screen_waking)
            .filter(|(asleep, waking)| asleep != waking)
            .collect();
        assert_eq!(changed.len(), 1, "only the waking row redraws: {changed:?}");
        assert!(changed[0].1.contains("fixing the tests"), "{changed:?}");

        sidebar.hear(waking(three_views(), 1, 2));
        assert_eq!(
            views_listed(&sidebar),
            [(1, "live"), (2, "waking"), (3, "live")],
            "a view looked for again stays waking"
        );

        sidebar.hear(three_views());
        assert_eq!(
            views_listed(&sidebar),
            [(1, "live"), (2, "live"), (3, "live")]
        );
        assert_eq!(
            lit_view(&sidebar),
            Some(2),
            "the cursor stays on the view that woke"
        );
    }

    #[test]
    fn a_view_keeps_its_place_and_the_cursor_when_it_goes_to_sleep() {
        let mut sidebar = fresh();
        sidebar.hear(three_views());
        sidebar.light(Spot::Local(own_view_of("s", 1, 2)));
        assert_eq!(lit_view(&sidebar), Some(2));

        sidebar.hear(asleep(three_views(), 1, 2));
        assert_eq!(
            views_listed(&sidebar),
            [(1, "live"), (2, "asleep"), (3, "live")]
        );
        assert_eq!(
            lit_view(&sidebar),
            Some(2),
            "the cursor stays on the view that slept"
        );
    }

    #[test]
    fn a_view_lost_while_waking_and_one_never_seen_asleep_have_no_row() {
        let mut sidebar = fresh();
        sidebar.hear(waking(three_views(), 1, 2));
        assert_eq!(
            views_listed(&sidebar),
            [(1, "live"), (3, "live")],
            "a view looked for that was never seen asleep has no row"
        );

        sidebar.hear(asleep(three_views(), 1, 2));
        sidebar.hear(waking(three_views(), 1, 2));
        sidebar.hear(lost(three_views(), 1, 2));
        assert_eq!(views_listed(&sidebar), [(1, "live"), (3, "live")]);
        sidebar.hear(waking(three_views(), 1, 2));
        assert_eq!(
            views_listed(&sidebar),
            [(1, "live"), (3, "live")],
            "a lost view forgets it slept"
        );
    }

    #[test]
    fn a_view_luned_looks_for_keeps_its_marks_and_one_it_drops_loses_them() {
        let mut sidebar = fresh();
        let s = |nvim: bool| {
            let views = [
                view(2, 0, "/w/c", "nvim src/main.rs"),
                view(3, 0, "/w/a", "fish"),
            ];
            let views = views
                .into_iter()
                .filter(|view| nvim || view.id != 2)
                .collect();
            host(vec![own_session("s", 1, views)], Vec::new())
        };
        sidebar.hear(s(true));
        sit(&mut sidebar, &own_view_of("s", 1, 3));
        let rows =
            |sidebar: &mut Sidebar| seen_at(sidebar, true, 32, 10, moment(160_000)).0[..9].to_vec();
        let unmarked = rows(&mut sidebar);
        sidebar.key(&char('k'), moment(160_000));
        sidebar.key(&char('u'), moment(160_000));
        let marked = rows(&mut sidebar);
        assert_ne!(marked, unmarked);

        sidebar.hear(waking(s(true), 1, 2));
        assert!(
            sidebar.shelves[0].kept().is_some(),
            "{:?}",
            sidebar.shelves[0].refused()
        );
        tick(&mut sidebar, 160_000);
        tick(&mut sidebar, 171_000);
        sidebar.hear(s(true));
        assert_eq!(rows(&mut sidebar), marked);

        sidebar.hear(s(false));
        tick(&mut sidebar, 172_000);
        tick(&mut sidebar, 182_000);
        sidebar.hear(s(true));
        assert_eq!(rows(&mut sidebar), unmarked);
    }

    #[test]
    fn a_session_left_out_of_a_list_keeps_what_you_saw_until_it_is_gone() {
        let mut sidebar = fresh();
        sidebar.hear(own_idle_agent());
        let s = |view| own_view_of("s", 1, view);
        sit(&mut sidebar, &s(1));
        tick(&mut sidebar, 160_000);
        tick(&mut sidebar, 161_000);
        sit(&mut sidebar, &s(3));
        let seen = "   ✓ \u{ec82} fold                 1m";
        let new = "  •✓ \u{ec82} fold                 1m";
        for (left, back, row) in [(163_000, 172_000, seen), (173_000, 183_000, new)] {
            sidebar.hear(host(Vec::new(), Vec::new()));
            tick(&mut sidebar, left);
            tick(&mut sidebar, back);
            sidebar.hear(own_idle_agent());
            assert_eq!(agent_row(&mut sidebar, moment(back + 500), true), row);
        }
    }

    #[test]
    fn a_project_a_list_falls_short_of_keeps_what_you_saw() {
        let short: [fn(&mut Sidebar); 3] = [
            |sidebar| {
                sidebar.hear(host(Vec::new(), Vec::new()));
                let _ = sidebar.lost("luned does not answer".to_owned());
            },
            |sidebar| {
                let unkept = api::projects::Held::Unkept("its file does not read".to_owned());
                let projects = Some(api::Projects { held: Some(unkept) });
                sidebar.hear(Host {
                    projects,
                    ..host(Vec::new(), Vec::new())
                });
            },
            |sidebar| {
                sidebar.heard(
                    Host {
                        projects: None,
                        ..host(Vec::new(), Vec::new())
                    },
                    SystemTime::UNIX_EPOCH,
                );
            },
        ];
        for short in short {
            let mut sidebar = fresh();
            sidebar.hear(own_idle_agent());
            let s = |view| own_view_of("s", 1, view);
            sit(&mut sidebar, &s(1));
            tick(&mut sidebar, 160_000);
            tick(&mut sidebar, 161_000);
            sit(&mut sidebar, &s(3));
            short(&mut sidebar);
            tick(&mut sidebar, 163_000);
            tick(&mut sidebar, 183_000);
            sidebar.hear(own_idle_agent());
            let seen = "   ✓ \u{ec82} fold                 1m";
            assert_eq!(agent_row(&mut sidebar, moment(183_500), true), seen);
        }
    }

    #[test]
    fn a_command_shows_once_it_has_run_a_second() {
        let mut sidebar = fresh();
        let make = in_shell(1, going("make", 159, Front::Working));
        sidebar.hear(host(vec![session("s", 10, vec![make])], Vec::new()));
        let row = |sidebar: &mut Sidebar, now| {
            let _ = sidebar.ticked(now, false);
            seen_at(sidebar, false, 32, 7, now).0[6].clone()
        };
        assert_eq!(
            row(&mut sidebar, moment(160_500)),
            "     \u{e795} lune/main"
        );
        assert!(!sidebar.turning());
        assert_eq!(
            row(&mut sidebar, moment(161_000)),
            "   ⠋ \u{e795} make                 1s"
        );
        assert!(sidebar.turning());
    }

    #[test]
    fn the_git_status_shows_what_starship_shows() {
        let changes = Changes {
            conflicted: 1,
            deleted: 1,
            renamed: 1,
            modified: 1,
            staged: 1,
            untracked: 1,
        };
        let both = Some(Upstream {
            ahead: 1,
            behind: 2,
        });
        assert_eq!(glyphs(&changes, 1, both), "=$✘»!+?⇕");
        assert_eq!(
            glyphs(
                &Changes::default(),
                0,
                Some(Upstream {
                    ahead: 0,
                    behind: 2
                })
            ),
            "⇣"
        );
        assert_eq!(glyphs(&Changes::default(), 0, None), "");
    }

    #[test]
    fn a_branch_shows_the_number_of_its_pull_request_in_its_state_s_colour() {
        let views = ["/w/a", "/w/b", "/w/c", "/w/d"];
        let views = views
            .iter()
            .zip(1..)
            .map(|(cwd, id)| view(id, id, cwd, "fish"))
            .collect();
        let mut host = host(vec![session("s", 10, views)], Vec::new());
        let checkouts = [
            ("/w/a", "main", 0, 126, open_pull_state(false)),
            ("/w/b", "handoff-eng-11259-and-more", 1, 4321, State::Merged),
            ("/w/c", "fold", 0, 7, open_pull_state(true)),
            ("/w/d", "old", 0, 9, State::Closed),
        ];
        for (dir, branch, modified, number, state) in checkouts {
            let name = Said::new(branch.to_owned()).expect("a branch's name");
            let head = Head::Branch {
                name,
                upstream: None,
                changed: None,
            };
            let changes = Changes {
                modified,
                ..Changes::default()
            };
            let status = GitStatus::Checkout {
                repository: None,
                head,
                changes,
                stashes: 0,
            };
            host.git_statuses.push(status.to_api(dir));
            let page = owner_s_page(number);
            let pull_request = PullRequest {
                page,
                state,
                stale: false,
            };
            host.pull_requests.push(pull_request.to_api(dir));
        }
        let mut sidebar = fresh();
        sidebar.hear(host);

        let buffer = drawn(&mut sidebar, false, 32, 17);
        let line = |y: u16| {
            let line: String = (0..31).map(|x| buffer[(x, y)].symbol()).collect();
            line.trim_end().to_owned()
        };
        let number = |y: u16| (0..32).find(|x| buffer[(*x, y)].symbol() == "!");
        let colour = |y: u16| number(y).map(|x| buffer[(x, y)].fg);
        let branches: Vec<String> = [6, 9, 12, 15].into_iter().map(line).collect();
        assert_eq!(
            branches,
            [
                "       main !126",
                "       handoff-eng-11… !4321 !",
                "       fold !7",
                "       old",
            ]
        );
        assert_eq!(colour(6), Some(moonlight::GREEN));
        assert_eq!(colour(9), Some(moonlight::MAUVE));
        assert_eq!(colour(12), Some(moonlight::MUTE));
    }

    fn issue_of(number: u32, state: IssueState, others: u32) -> Issue {
        let url = format!("https://github.com/owner/repo/issues/{number}");
        let page = lune_protocol::github::GitHubIssuePage::parse(&url).expect("an issue's page");
        Issue::github(
            page,
            state,
            github::Others::new(others).expect("a count a row shows"),
        )
    }

    fn issues_sidebar() -> Sidebar {
        let views = ["/w/a", "/w/b", "/w/c"]
            .iter()
            .zip(1..)
            .map(|(cwd, id)| view(id, id, cwd, "fish"));
        let mut host = host(vec![session("s", 10, views.collect())], Vec::new());
        let (statuses, pulls) = (&mut host.git_statuses, &mut host.pull_requests);
        let pull = |number: u32| LINK.replace("246", &number.to_string());
        let open = open_pull_state(false);
        checked_out(
            statuses,
            pulls,
            "/w/a",
            "issue-299",
            Some((open, &pull(328))),
        );
        checked_out(statuses, pulls, "/w/b", "issue-5", None);
        checked_out(statuses, pulls, "/w/c", "main", Some((open, &pull(14))));
        let issues = [
            ("/w/a", issue_of(299, IssueState::Open, 2)),
            ("/w/b", issue_of(5, IssueState::Closed, 0)),
        ];
        host.issues = issues
            .iter()
            .map(|(dir, issue)| issue.to_api(dir))
            .collect();
        let mut sidebar = fresh();
        sidebar.hear(host);
        sidebar
    }

    #[test]
    fn a_branch_shows_its_issue_beside_its_pull_request_in_its_state_s_colour() {
        let mut sidebar = issues_sidebar();
        let buffer = drawn(&mut sidebar, false, 32, 14);
        let line = |y: u16| {
            let line: String = (0..31).map(|x| buffer[(x, y)].symbol()).collect();
            line.trim_end().to_owned()
        };
        let branches: Vec<String> = [6, 9, 12].into_iter().map(line).collect();
        assert_eq!(
            branches,
            [
                "       issue-299 !328 #299+2",
                "       issue-5 #5",
                "       main !14",
            ]
        );
        let colour = |y: u16, mark: &str| {
            let cells: Vec<&str> = (0..31).map(|x| buffer[(x, y)].symbol()).collect();
            let at = cells
                .windows(mark.len())
                .rposition(|it| it.concat() == mark);
            let at = u16::try_from(at.expect(mark)).unwrap();
            buffer[(at, y)].fg
        };
        assert_eq!(colour(6, "!328"), moonlight::GREEN);
        assert_eq!(colour(6, "#299"), moonlight::GREEN);
        assert_eq!(colour(6, "+2"), moonlight::MUTE);
        assert_eq!(colour(9, "#5"), moonlight::MAUVE);
    }

    #[test]
    fn a_branch_too_narrow_for_its_issue_drops_it_before_its_pull_request() {
        let mut sidebar = issues_sidebar();
        let buffer = drawn(&mut sidebar, false, 24, 14);
        let line: String = (0..23).map(|x| buffer[(x, 6)].symbol()).collect();
        assert_eq!(line.trim_end(), "       issue-299 !328");
    }

    #[test]
    fn the_number_of_an_issue_is_a_spot_of_its_own() {
        let mut sidebar = issues_sidebar();
        sidebar.focus(Keys::Terminal, test_wall());
        let area = Rect::new(0, 0, 32, 14);
        let mut buffer = Buffer::empty(area);
        sidebar.place_rows(area);
        let drawn = sidebar.draw_rows(&mut buffer, area, test_wall());
        let columns = |y: u16, number: &str| {
            let cells: Vec<&str> = (0..31).map(|x| buffer[(x, y)].symbol()).collect();
            let start = cells
                .windows(number.len())
                .position(|it| it.concat() == number);
            let start = u16::try_from(start.expect(number)).unwrap();
            (start..start + u16::try_from(number.len()).unwrap()).collect::<Vec<_>>()
        };
        let both = [columns(6, "!328"), columns(6, "#299")].concat();
        assert_eq!(number_spot(&drawn, 6), both, "the count takes no click");
        assert_eq!(number_spot(&drawn, 9), columns(9, "#5"));
        let issue = |number| {
            let url = format!("https://github.com/owner/repo/issues/{number}");
            PageLink::GitHub(Link::parse(&url).expect("a link"))
        };
        let on = drawn.at(Position::new(columns(6, "#299")[0], 6));
        assert_eq!(on, Some(Hit::Number(issue(299))));
        let on = drawn.at(Position::new(columns(9, "#5")[1], 9));
        assert_eq!(on, Some(Hit::Number(issue(5))));
    }

    #[test]
    fn space_n_reaches_the_log_s_commands_and_x_alone_still_dismisses() {
        let mut sidebar = two_sessions();
        sidebar.focus(Keys::Sidebar, test_wall());
        let now = moment(160_000);
        for (key, command) in [
            ('o', LogCommand::Open),
            ('c', LogCommand::Close),
            ('y', LogCommand::Yank),
            ('x', LogCommand::Dismiss),
        ] {
            type_in(&mut sidebar, " n");
            assert_eq!(sidebar.key(&char(key), now), Asked::Log(command), "{key}");
        }
        sidebar.notify(Level::Error, "width: denied".to_owned());
        assert_eq!(sidebar.key(&char('x'), now), Asked::Nothing);
        assert_eq!(sidebar.notices().toasts().len(), 0);
        assert_eq!(sidebar.key(&char('x'), now), Asked::Nothing);
        let said = sidebar.notices().toasts().next();
        assert_eq!(
            said.map(|toast| (toast.level(), toast.text())),
            Some((Level::Info, NOTHING_TO_DISMISS)),
            "x with no toast says so"
        );
    }

    #[test]
    fn space_i_y_and_space_i_o_ask_for_the_highlighted_row_s_issue() {
        let mut sidebar = issues_sidebar();
        sidebar.focus(Keys::Sidebar, test_wall());
        let now = moment(160_000);
        let issue = PageLink::GitHub(
            Link::parse("https://github.com/owner/repo/issues/299").expect("a link"),
        );
        sidebar.light(Spot::Local(tab_view_of("s", 10, 1, 1)));
        type_in(&mut sidebar, " i");
        let (lines, _) = seen_at(&mut sidebar, true, 32, 24, now);
        for offered in [" o  Open", " y  Yank link"] {
            assert!(lines.iter().any(|line| line == offered), "{lines:#?}");
        }
        assert_eq!(sidebar.key(&char('y'), now), Asked::Copy(issue.clone()));
        type_in(&mut sidebar, " i");
        assert_eq!(sidebar.key(&char('o'), now), Asked::Browse(issue));

        sidebar.light(Spot::Local(tab_view_of("s", 10, 3, 3)));
        type_in(&mut sidebar, " i");
        assert_eq!(sidebar.key(&char('y'), now), Asked::Nothing);
        let said = sidebar
            .notices()
            .toasts()
            .next()
            .map(|toast| toast.text().to_owned());
        assert!(
            said.as_deref()
                .is_some_and(|said| said.contains("no issue on this")),
            "{said:?}"
        );
    }

    #[test]
    fn a_linear_issue_shows_on_its_row_and_opens_or_yanks_with_space_i() {
        let linear_url = "https://linear.app/acme/issue/ENG-123";
        let linear_page =
            lune_protocol::linear::LinearIssuePage::parse(linear_url).expect("a Linear page");
        let linear_issue = Issue::linear(
            linear_page.clone(),
            github::Others::new(1).expect("others count"),
        );
        let views = vec![view(1, 1, "/w/a", "fish")];
        let mut host = host(vec![session("s", 10, views)], Vec::new());
        checked_out(
            &mut host.git_statuses,
            &mut host.pull_requests,
            "/w/a",
            "eng-123",
            None,
        );
        host.issues.push(linear_issue.to_api("/w/a"));
        let mut sidebar = fresh();
        sidebar.hear(host);
        sidebar.focus(Keys::Sidebar, test_wall());
        let now = moment(160_000);
        let area = Rect::new(0, 0, 40, 12);
        let mut buffer = Buffer::empty(area);
        sidebar.place_rows(area);
        let drawn = sidebar.draw_rows(&mut buffer, area, test_wall());
        let lines: Vec<String> = (0..area.height)
            .map(|y| {
                (0..area.width)
                    .map(|x| buffer[(x, y)].symbol())
                    .collect::<String>()
            })
            .collect();
        let row = lines
            .iter()
            .position(|line| line.contains("ENG-123+1"))
            .expect("sidebar shows Linear issue and +others");
        let start = lines[row].find("ENG-123").unwrap();
        let col = u16::try_from(lines[row][..start].width()).unwrap();
        assert_eq!(
            buffer[(col, u16::try_from(row).unwrap())].fg,
            LINEAR_ISSUE_COLOUR
        );
        let expected_link = PageLink::Linear(linear_page);
        assert_eq!(
            drawn.at(Position::new(col, u16::try_from(row).unwrap())),
            Some(Hit::Number(expected_link.clone()))
        );

        sidebar.light(Spot::Local(tab_view_of("s", 10, 1, 1)));
        type_in(&mut sidebar, " i");
        assert_eq!(
            sidebar.key(&char('y'), now),
            Asked::Copy(expected_link.clone())
        );
        type_in(&mut sidebar, " i");
        assert_eq!(sidebar.key(&char('o'), now), Asked::Browse(expected_link));

        let pasted = "https://linear.app/acme/issue/ENG-456/new-feature";
        assert_eq!(sidebar.paste(pasted, test_wall()), Asked::Nothing);
        let (menu_lines, _) = seen_at(&mut sidebar, true, 40, 24, now);
        assert!(
            menu_lines
                .iter()
                .any(|line| line.contains("ENG-456") && line.contains("acme")),
            "{menu_lines:#?}"
        );
        for offered in [" t  Tackle", " s  Ship", " w  Worktree"] {
            assert!(
                menu_lines.iter().any(|line| line == offered),
                "{menu_lines:#?}"
            );
        }
    }

    #[test]
    fn a_branch_shows_the_lines_changed_on_it() {
        let views = ["/w/a", "/w/b", "/w/c", "/w/d", "/w/e", "/w/f"];
        let views = views
            .iter()
            .zip(1..)
            .map(|(cwd, id)| view(id, id, cwd, "fish"))
            .collect();
        let mut host = host(vec![session("s", 10, views)], Vec::new());
        let checkouts = [
            ("/w/a", "issue-299", Some((120, 34)), 328),
            ("/w/b", "fix", Some((7, 0)), 12),
            ("/w/c", "tidy", Some((0, 5)), 13),
            ("/w/d", "main", None, 14),
            ("/w/e", "handoff-eng-11259-and-more", Some((9, 8)), 4321),
            ("/w/f", "gone", None, 0),
        ];
        for (dir, branch, changed, number) in checkouts {
            let name = Said::new(branch.to_owned()).expect("a branch's name");
            let changed = changed.and_then(|(added, deleted)| Changed::new(added, deleted));
            let head = Head::Branch {
                name,
                upstream: None,
                changed,
            };
            let status = GitStatus::Checkout {
                repository: None,
                head,
                changes: Changes::default(),
                stashes: 0,
            };
            host.git_statuses.push(status.to_api(dir));
            if number > 0 {
                let (page, state) = (owner_s_page(number), open_pull_state(false));
                let pull_request = PullRequest {
                    page,
                    state,
                    stale: false,
                };
                host.pull_requests.push(pull_request.to_api(dir));
            }
        }
        let mut sidebar = fresh();
        sidebar.hear(host);

        let buffer = drawn(&mut sidebar, false, 34, 23);
        let line = |y: u16| {
            let line: String = (0..33).map(|x| buffer[(x, y)].symbol()).collect();
            line.trim_end().to_owned()
        };
        let branches: Vec<String> = (0..6).map(|view| line(6 + view * 3)).collect();
        assert_eq!(
            branches,
            [
                "       issue-299 +120 -34 !328",
                "       fix +7 !12",
                "       tidy -5 !13",
                "       main !14",
                "       handoff-eng-… +9 -8 !4321",
                "       gone",
            ]
        );
        let colour = |y: u16, from: u16, mark: &str| {
            let x = (from..34)
                .find(|x| buffer[(*x, y)].symbol() == mark)
                .expect("the mark");
            buffer[(x, y)].fg
        };
        let first = 6;
        let added = (0..34)
            .find(|x| buffer[(*x, first)].symbol() == "+")
            .expect("the mark");
        assert_eq!(buffer[(added, first)].fg, moonlight::GREEN);
        assert_eq!(colour(first, added, "-"), moonlight::RED);
        assert_eq!(colour(first + 3, 0, "+"), moonlight::GREEN);
        assert_eq!(colour(first + 6, 0, "-"), moonlight::RED);
    }

    #[test]
    fn a_branch_mid_rebase_shows_its_lines_and_pull_request_and_that_it_is_rebasing() {
        let views = ["/w/a", "/w/b"];
        let views = views
            .iter()
            .zip(1..)
            .map(|(cwd, id)| view(id, id, cwd, "fish"))
            .collect();
        let mut host = host(vec![session("s", 10, views)], Vec::new());
        let name = Said::new("fix".to_owned()).expect("a branch's name");
        let heads = [
            (
                "/w/a",
                Head::Rebasing {
                    name,
                    changed: Changed::new(5, 0),
                },
            ),
            ("/w/b", Head::Detached),
        ];
        for (dir, head) in heads {
            let status = GitStatus::Checkout {
                repository: None,
                head,
                changes: Changes {
                    conflicted: 1,
                    ..Changes::default()
                },
                stashes: 0,
            };
            host.git_statuses.push(status.to_api(dir));
            let pull_request = PullRequest {
                page: owner_s_page(12),
                state: open_pull_state(false),
                stale: false,
            };
            host.pull_requests.push(pull_request.to_api(dir));
        }
        let mut sidebar = fresh();
        sidebar.hear(host);

        let buffer = drawn(&mut sidebar, false, 34, 23);
        let line = |y: u16| {
            let line: String = (0..33).map(|x| buffer[(x, y)].symbol()).collect();
            line.trim_end().to_owned()
        };
        let lines: Vec<String> = (5..10).map(line).collect();
        assert_eq!(
            lines,
            [
                "  ▾ Tab #2",
                "       fix +5 !12             ↻=",
                "     \u{e795} w/a",
                "  ▾ Tab #3",
                "     \u{e795} w/b",
            ]
        );
    }

    #[test]
    fn an_open_pull_request_shows_what_its_checks_come_to() {
        use lune_protocol::github::Checks;

        let checks = |pending, failed, passed| {
            Some(Checks {
                pending,
                failed,
                passed,
            })
        };
        let open = |draft, checks| State::Open {
            draft,
            checks,
            mergeability: None,
        };
        let checkouts = [
            ("/w/a", "main", 126, open(false, checks(1, 1, 3))),
            ("/w/b", "fold", 7, open(true, checks(2, 0, 3))),
            (
                "/w/c",
                "handoff-eng-11259-and-more",
                4321,
                open(false, checks(0, 0, 3)),
            ),
            ("/w/d", "none", 8, open(false, checks(0, 0, 0))),
            ("/w/e", "old", 9, open(false, None)),
            ("/w/f", "gone", 10, State::Merged),
            ("/w/g", "late", 11, open(false, checks(1, 0, 2))),
        ];
        let views = checkouts
            .iter()
            .zip(1..)
            .map(|((cwd, ..), id)| view(id, id, cwd, "fish"));
        let mut host = host(vec![session("s", 10, views.collect())], Vec::new());
        for (dir, branch, number, state) in checkouts {
            let name = Said::new(branch.to_owned()).expect("a branch's name");
            let head = Head::Branch {
                name,
                upstream: None,
                changed: None,
            };
            let changes = Changes::default();
            let status = GitStatus::Checkout {
                repository: None,
                head,
                changes,
                stashes: 0,
            };
            host.git_statuses.push(status.to_api(dir));
            let (page, stale) = (owner_s_page(number), dir == "/w/g");
            let pull_request = PullRequest { page, state, stale };
            host.pull_requests.push(pull_request.to_api(dir));
        }
        let mut sidebar = fresh();
        sidebar.hear(host);

        let buffer = drawn(&mut sidebar, false, 32, 25);
        let line = |y: u16| {
            let line: String = (0..31).map(|x| buffer[(x, y)].symbol()).collect();
            line.trim_end().to_owned()
        };
        let branches: Vec<String> = [6, 9, 12, 15, 18, 21, 24].into_iter().map(line).collect();
        assert_eq!(
            branches,
            [
                "       main !126✗",
                "       fold !7●",
                "       handoff-eng-112… !4321✓",
                "       none !8",
                "       old !9",
                "       gone !10",
                "       late !11●",
            ]
        );
        let mark = |y: u16, mark: &str| {
            let x = (0..32)
                .find(|x| buffer[(*x, y)].symbol() == mark)
                .expect("the mark");
            buffer[(x, y)].fg
        };
        assert_eq!(mark(6, "✗"), moonlight::RED);
        assert_eq!(mark(9, "●"), moonlight::YELLOW);
        assert_eq!(mark(12, "✓"), moonlight::GREEN);
        assert_eq!(mark(24, "●"), moonlight::MUTE);
    }

    #[test]
    fn an_open_pull_request_shows_when_it_has_merge_conflicts() {
        use lune_protocol::github::Checks;

        let checks = |pending, failed, passed| {
            Some(Checks {
                pending,
                failed,
                passed,
            })
        };
        let open = |draft, checks, mergeability| State::Open {
            draft,
            checks,
            mergeability,
        };
        let conflicting = Some(Mergeability::Conflicting);
        let mergeable = Some(Mergeability::Mergeable);
        let checkouts = [
            (
                "/w/a",
                "main",
                126,
                open(false, checks(0, 0, 3), conflicting),
                false,
            ),
            (
                "/w/b",
                "fail",
                7,
                open(false, checks(0, 1, 0), conflicting),
                false,
            ),
            (
                "/w/c",
                "wait",
                4321,
                open(false, checks(1, 0, 2), conflicting),
                false,
            ),
            ("/w/d", "draft", 8, open(true, None, conflicting), false),
            (
                "/w/e",
                "clean",
                9,
                open(false, checks(0, 0, 3), mergeable),
                false,
            ),
            ("/w/f", "gone", 10, State::Merged, false),
            (
                "/w/g",
                "late",
                11,
                open(false, checks(0, 0, 2), conflicting),
                true,
            ),
        ];
        let views = checkouts
            .iter()
            .zip(1..)
            .map(|((cwd, ..), id)| view(id, id, cwd, "fish"));
        let mut host = host(vec![session("s", 10, views.collect())], Vec::new());
        for (dir, branch, number, state, stale) in checkouts {
            let name = Said::new(branch.to_owned()).expect("a branch's name");
            let head = Head::Branch {
                name,
                upstream: None,
                changed: None,
            };
            let status = GitStatus::Checkout {
                repository: None,
                head,
                changes: Changes::default(),
                stashes: 0,
            };
            host.git_statuses.push(status.to_api(dir));
            let page = owner_s_page(number);
            let pull_request = PullRequest { page, state, stale };
            host.pull_requests.push(pull_request.to_api(dir));
        }
        host.pull_requests.push(api::PullRequest {
            dir: "/w/f".to_owned(),
            state: api::PullRequestState::Merged.into(),
            url: owner_s_page(99).url().to_owned(),
            checks: None,
            stale: false,
            detail: Some(api::pull_request::Detail::Open(api::pull_request::Open {
                draft: false,
                checks: None,
                mergeability: api::Mergeability::Conflicting.into(),
            })),
        });
        let mut sidebar = fresh();
        sidebar.hear(host);

        let buffer = drawn(&mut sidebar, false, 32, 25);
        let line = |y: u16| {
            let line: String = (0..31).map(|x| buffer[(x, y)].symbol()).collect();
            line.trim_end().to_owned()
        };
        let branches: Vec<String> = [6, 9, 12, 15, 18, 21, 24].into_iter().map(line).collect();
        assert_eq!(
            branches,
            [
                "       main !126✓≠",
                "       fail !7✗≠",
                "       wait !4321●≠",
                "       draft !8≠",
                "       clean !9✓",
                "       gone !10",
                "       late !11✓≠",
            ]
        );
        let mark = |y: u16, mark: &str| {
            let x = (0..32)
                .find(|x| buffer[(*x, y)].symbol() == mark)
                .expect("the mark");
            buffer[(x, y)].fg
        };
        assert_eq!(mark(6, "✓"), moonlight::GREEN);
        assert_eq!(mark(6, "≠"), moonlight::RED);
        assert_eq!(mark(9, "✗"), moonlight::RED);
        assert_eq!(mark(9, "≠"), moonlight::RED);
        assert_eq!(mark(12, "●"), moonlight::YELLOW);
        assert_eq!(mark(12, "≠"), moonlight::RED);
        assert_eq!(mark(15, "≠"), moonlight::RED);
        assert_eq!(mark(24, "✓"), moonlight::MUTE);
        assert_eq!(mark(24, "≠"), moonlight::MUTE);
    }

    #[test]
    fn a_worktree_named_after_its_branch_takes_one_line_folded_or_not() {
        let mut sidebar = fresh();
        let branched = worktree_of(31, "issue-489", "/w/issue-489", &[1]);
        let renamed = worktree_of(32, "tidy", "/w/fix", &[2]);
        let projects = vec![a_project(7, "lune", vec![branched, renamed])];
        let mut host = Host {
            projects: Some(kept(projects)),
            ..host(Vec::new(), Vec::new())
        };
        let name = Said::new("issue-489".to_owned()).expect("a branch's name");
        let head = Head::Branch {
            name,
            upstream: None,
            changed: Changed::new(120, 34),
        };
        let changes = Changes {
            modified: 1,
            ..Changes::default()
        };
        let status = GitStatus::Checkout {
            repository: None,
            head,
            changes,
            stashes: 0,
        };
        host.git_statuses.push(status.to_api("/w/issue-489"));
        let page = PullPage::parse(&LINK.replace("246", "538")).expect("a pull request's page");
        let pull_request = PullRequest {
            page,
            state: open_pull_state(false),
            stale: false,
        };
        host.pull_requests.push(pull_request.to_api("/w/issue-489"));
        let (statuses, pulls) = (&mut host.git_statuses, &mut host.pull_requests);
        checked_out(
            statuses,
            pulls,
            "/w/fix",
            "fix",
            Some((open_pull_state(false), LINK)),
        );
        sidebar.heard(host, SystemTime::UNIX_EPOCH);

        let one = "  ▾ issue-489 +120 -34 !538  !";
        let lines = screen(&mut sidebar, false, 32, 12);
        let tidy = ["  ▾ tidy", "       fix !246", "     \u{e795} w/fix"];
        assert_eq!(
            lines[5..10],
            [&[one, "     \u{e795} w/issue-489"][..], &tidy[..]].concat()
        );
        let area = Rect::new(0, 0, 32, 12);
        let mut buffer = Buffer::empty(area);
        sidebar.place_rows(area);
        let drawn = sidebar.draw_rows(&mut buffer, area, test_wall());
        let columns = |y: u16, number: &str| {
            let cells: Vec<&str> = (0..31).map(|x| buffer[(x, y)].symbol()).collect();
            let start = cells
                .windows(number.len())
                .position(|it| it.concat() == number);
            let start = u16::try_from(start.expect(number)).unwrap();
            (start..start + u16::try_from(number.len()).unwrap()).collect::<Vec<_>>()
        };
        assert_eq!(number_spot(&drawn, 5), columns(5, "!538"));
        assert_eq!(number_spot(&drawn, 8), columns(8, "!246"));
        let on = drawn.at(Position::new(columns(8, "!246")[0], 8));
        assert_eq!(on, Some(Hit::Number(link())));
        let project = project_row("lune", 7);
        let view = |id| {
            let worktree = WorktreeId::of(30 + u64::from(id)).unwrap();
            let worktree = WorktreePlace {
                project: project.clone(),
                worktree,
            };
            show_here(Place::View(ViewPlace::new(worktree, ViewKey::terminal(id))))
        };
        let worktree = |id| {
            let worktree = WorktreeId::of(id).unwrap();
            show_here(Place::Worktree(WorktreePlace {
                project: project.clone(),
                worktree,
            }))
        };
        assert_eq!(click(&mut sidebar, 10, 6, area), view(1));
        assert_eq!(click(&mut sidebar, 10, 8, area), worktree(32));
        assert_eq!(click(&mut sidebar, 10, 9, area), view(2));

        sidebar.focus(Keys::Sidebar, test_wall());
        let place = |id| {
            let worktree = WorktreeId::of(id).unwrap();
            Spot::Local(Place::Worktree(WorktreePlace {
                project: project.clone(),
                worktree,
            }))
        };
        sidebar.light(place(31));
        type_in(&mut sidebar, "za");
        sidebar.light(place(32));
        type_in(&mut sidebar, "za");
        let lines = screen(&mut sidebar, false, 32, 12);
        let folded = [
            "  ▸ issue-489 +120 -34 !538  !",
            "  ▸ tidy",
            "       fix !246",
            "",
        ];
        assert_eq!(lines[5..9], folded);
        assert_eq!(
            screen(&mut sidebar, false, 22, 12)[5],
            "  ▸ issue-489 !538 !"
        );
        assert_eq!(screen(&mut sidebar, false, 20, 12)[5], "  ▸ issue-489 !538");
        assert_eq!(screen(&mut sidebar, false, 16, 12)[5], "  ▸ issue-489");
    }

    #[test]
    fn a_cut_leaves_room_for_its_ellipsis() {
        assert_eq!(cut("handoff-eng-11259", 8), "handoff…");
        assert_eq!(cut("short", 8), "short");
        assert_eq!(cut("日本語", 4), "日…");
        assert_eq!(tail("handoff-eng-11259", 8), "…g-11259");
        assert_eq!(tail("short", 8), "short");
        assert_eq!(tail("日本語", 4), "…語");
    }

    #[test]
    fn a_cut_a_tail_and_a_wrap_draw_within_the_cells_of_their_room() {
        let drawn = |text: &str| {
            let mut buffer = Buffer::empty(Rect::new(0, 0, 40, 1));
            let (x, _) = buffer.set_line(0, 0, &Line::raw(text.to_owned()), 40);
            usize::from(x)
        };
        assert_eq!(cut("لا لا لا لا", 8), "لا لا ل…");
        assert_eq!(cut("ｶﾞｷﾞｸﾞｹﾞｺﾞ", 8), "ｶﾞｷﾞｸﾞ…");
        for text in ["لا لا لا لا", "ｶﾞｷﾞｸﾞｹﾞｺﾞ"] {
            assert!(
                drawn(&cut(text, 8)) <= 8,
                "a cut of {text:?} draws past 8 cells"
            );
            assert!(
                drawn(&tail(text, 8)) <= 8,
                "a tail of {text:?} draws past 8 cells"
            );
            for line in wrapped(text, 10, Style::new()) {
                let line = line.to_string();
                assert!(
                    drawn(&line) <= 9,
                    "{line:?} of {text:?} draws past its room"
                );
            }
        }
    }

    #[test]
    fn a_lit_name_fits_its_room() {
        let family = "👩\u{200d}👩\u{200d}👧";
        let texts = [
            "handoff-eng-11259".to_owned(),
            "日本語".to_owned(),
            format!("{family} team"),
            "⚠️ fix".to_owned(),
            "لا لا لا".to_owned(),
            "ｶﾞｷﾞｸﾞ".to_owned(),
            "e\u{301}e\u{301}e\u{301}".to_owned(),
            "a\u{7}b\u{1b}c".to_owned(),
            "x\u{200d}".to_owned(),
        ];
        for text in &texts {
            for room in 0..=20 {
                let (_, width) = lit(text, room, Keep::Start, &[0, 1, 2], Style::new());
                assert!(width <= room, "{text:?} was cut to {width} of {room}");
            }
        }
    }

    #[test]
    fn a_cut_or_a_wrap_goes_by_what_shows_as_one() {
        let family = "👩\u{200d}👩\u{200d}👧";
        assert_eq!(cut("⚠️ fix the build", 5), "⚠️ f…");
        assert_eq!(tail("fix the build ⚠️", 5), "…d ⚠️");
        assert_eq!(cut(&format!("{family} team"), 5), format!("{family} t…"));
        assert_eq!(tail(&format!("team {family}"), 5), format!("…m {family}"));
        assert_eq!(cut("⚠️ fix", 2), "…");
        assert_eq!(tail(&format!("fix {family}"), 2), "…");

        let lines: Vec<String> = wrapped("ab⚠️cd", 5, Style::new())
            .iter()
            .map(ToString::to_string)
            .collect();
        assert_eq!(lines, [" ab", " ⚠️c", " d"]);
    }

    fn searched_sessions() -> Vec<Session> {
        vec![
            session(
                "bipa",
                10,
                vec![
                    view(1, 0, "/w/a", "a-p-i-x"),
                    view(2, 1, "/w/b", "dda-bank-slip"),
                    view(3, 2, "/w/c", "pix outflow"),
                ],
            ),
            session("notes", 20, vec![view(1, 0, "/home/me/Documents", "fish")]),
            session(
                "zed",
                30,
                vec![
                    view(1, 0, "/w/q", "htop"),
                    view(2, 1, "/w/r", "z-e-d"),
                    view(3, 2, "/w/s", "less logs"),
                ],
            ),
        ]
    }

    fn searched() -> Sidebar {
        let mut sidebar = fresh();
        sidebar.hear(host(searched_sessions(), Vec::new()));
        sidebar
    }

    fn branched(sidebar: &mut Sidebar, branch: &str) -> Asked {
        assert_eq!(sidebar.key(&char('n'), moment(160_000)), Asked::Nothing);
        type_in(sidebar, branch);
        sidebar.key(&KeyEvent::from(KeyCode::Enter), moment(160_000))
    }

    fn type_in(sidebar: &mut Sidebar, text: &str) {
        for c in text.chars() {
            sidebar.key(
                &KeyEvent::new(KeyCode::Char(c), KeyModifiers::NONE),
                moment(160_000),
            );
        }
    }

    fn rows_shown(sidebar: &mut Sidebar) -> Vec<String> {
        let lines = screen(sidebar, true, 32, 28);
        rows_in(&lines[sessions_from(&lines)..])
    }

    fn rows_in(lines: &[String]) -> Vec<String> {
        let ends =
            |at: usize| lines[at].is_empty() && lines.get(at + 1).is_none_or(String::is_empty);
        let end = (0..lines.len()).find(|at| ends(*at)).unwrap_or(lines.len());
        lines[..end]
            .iter()
            .map(|line| line.trim_end().to_owned())
            .collect()
    }

    fn sessions_from(lines: &[String]) -> usize {
        let header = lines
            .get(HEADER)
            .is_some_and(|line| line.starts_with(" ▾ \u{f108} MAC"));
        let gap = lines
            .get(HEADER + usize::from(header))
            .is_some_and(String::is_empty);
        HEADER + usize::from(header) + usize::from(gap)
    }

    fn bottom(sidebar: &mut Sidebar) -> String {
        screen(sidebar, true, 32, 18)[17].clone()
    }

    fn searching(sidebar: &mut Sidebar) -> bool {
        screen(sidebar, true, 32, 18)
            .iter()
            .any(|line| line.starts_with("─ Search ─"))
    }

    fn search_shown(sidebar: &mut Sidebar) -> Vec<String> {
        screen(sidebar, true, 32, 16)[13..].to_vec()
    }

    #[test]
    fn a_search_keeps_the_rows_that_match_where_they_were() {
        const PIX: [&str; 5] = [
            " ● bipa",
            "  ▾ Tab #1",
            "       a-p-i-x",
            "  ▾ Tab #3",
            "       pix outflow",
        ];
        const ZED: [&str; 7] = [
            " ● zed",
            "  ▾ Tab #1",
            "     \u{eb31} htop",
            "  ▾ Tab #2",
            "       z-e-d",
            "  ▾ Tab #3",
            "       less logs",
        ];
        let bipa = tab_view_of("bipa", 10, 2, 3);
        let notes = Place::Session(listed("notes", 20));
        let zed = tab_view_of("zed", 30, 1, 2);
        for (typed, rows, best) in [
            ("pix", &PIX[..], bipa),
            (
                "note",
                &[" ● notes", "  ▾ Tab #1", "     \u{e795} me/Documents"][..],
                notes,
            ),
            ("zed", &ZED[..], zed),
        ] {
            let mut sidebar = searched();
            type_in(&mut sidebar, &format!("/{typed}"));
            assert_eq!(rows_shown(&mut sidebar), rows, "{typed}");
            let title = screen(&mut sidebar, true, 32, 16)[0].clone();
            assert!(title.starts_with(" ☾ lune  3 projects"), "{typed}: {title}");
            let enter = KeyEvent::new(KeyCode::Enter, KeyModifiers::NONE);
            assert_eq!(
                sidebar.key(&enter, moment(160_000)),
                go_here(best),
                "{typed}"
            );
        }
    }

    #[test]
    fn a_view_is_found_by_its_worktree_s_name_branch_and_folder() {
        let mut notes = view(1, 0, "/w/a", "nvim a");
        notes.tab_name = "notes".to_owned();
        let deep = view(2, 1, "/home/lorenzo/Projects/misc/lune", "nvim b");
        let branched = view(3, 2, "/w/c", "nvim c");
        let titled = View {
            titled: Some(api::Titled {
                topic: Some("Rename the rows".to_owned()),
            }),
            ..view(4, 3, "/w/fold/review", "claude")
        };
        let seated = agent("s", 4, Status::Idle, None);
        let views = vec![notes, deep, branched, titled];
        let mut host = host(vec![session("s", 10, views)], vec![seated]);
        let name = Said::new("feature/sidebar".to_owned()).expect("a branch's name");
        let head = Head::Branch {
            name,
            upstream: None,
            changed: None,
        };
        let changes = Changes::default();
        let status = GitStatus::Checkout {
            repository: None,
            head,
            changes,
            stashes: 0,
        };
        host.git_statuses.push(status.to_api("/w/c"));
        let found = |typed: &str| {
            let mut sidebar = fresh();
            sidebar.hear(host.clone());
            type_in(&mut sidebar, &format!("/{typed}"));
            rows_shown(&mut sidebar)
        };
        assert_eq!(
            found("notes"),
            [" ● s", "  ▾ notes", "     \u{e6ae} nvim a"]
        );
        assert_eq!(
            found("lune"),
            [" ● s", "  ▾ Tab #2", "     \u{e6ae} nvim b"]
        );
        assert_eq!(found("lnue"), found("lune"));
        let branched = [
            " ● s",
            "  ▾ Tab #3",
            "       feature/sidebar",
            "     \u{e6ae} nvim c",
        ];
        assert_eq!(found("sidebar"), branched);
        let seated = found("fold/review");
        assert!(
            seated.len() == 3 && seated[2].contains("Rename the rows"),
            "{seated:?}"
        );
        assert_eq!(found("zzz"), [" no match"]);
        assert_eq!(found("loren"), [" no match"]);
    }

    #[test]
    fn a_search_opens_a_folded_project_until_it_closes() {
        for close in [Some(KeyCode::Esc), Some(KeyCode::Enter), None] {
            let mut sidebar = searched();
            type_in(&mut sidebar, "jhh/pix");
            let found = [
                " ● bipa",
                "  ▾ Tab #1",
                "       a-p-i-x",
                "  ▾ Tab #3",
                "       pix outflow",
            ];
            assert_eq!(rows_shown(&mut sidebar), found, "{close:?}");
            let asked = if let Some(code) = close {
                sidebar.key(&KeyEvent::new(code, KeyModifiers::NONE), moment(160_000))
            } else {
                sidebar.focus(Keys::Terminal, test_wall());
                Asked::Nothing
            };
            let pix = tab_view_of("bipa", 10, 2, 3);
            let went = if close == Some(KeyCode::Enter) {
                go_here(pix)
            } else {
                Asked::Nothing
            };
            assert_eq!(asked, went, "{close:?}");
            assert_eq!(
                rows_shown(&mut sidebar)[..3],
                [" ▸ bipa", "", " ● notes"],
                "{close:?}"
            );
            assert!(!searching(&mut sidebar), "{close:?}");
        }
    }

    #[test]
    fn going_to_a_view_found_in_lune_s_folded_project_unfolds_it() {
        let mut sidebar = fresh();
        sidebar.hear(host(owned(searched_sessions()), Vec::new()));
        type_in(&mut sidebar, "jhh");
        assert_eq!(rows_shown(&mut sidebar)[..3], [" ▸ bipa", "", " ● notes"]);
        type_in(&mut sidebar, "/pix");
        let pix = tab_view_of("bipa", 1, 2, 3);
        let enter = KeyEvent::new(KeyCode::Enter, KeyModifiers::NONE);
        assert_eq!(sidebar.key(&enter, moment(160_000)), go_here(pix.clone()));
        sit(&mut sidebar, &pix);
        let rows = rows_shown(&mut sidebar);
        assert_eq!(
            rows[..4],
            [
                " ● bipa",
                "  ▸ Tab #1",
                "  ▾ Tab #2",
                "       dda-bank-slip"
            ]
        );
        assert_eq!(rows[5], "▌      pix outflow");
    }

    #[test]
    fn what_is_typed_shows_where_the_keys_were() {
        let mut sidebar = searched();
        let backspace = KeyEvent::new(KeyCode::Backspace, KeyModifiers::NONE);
        let keys = " <ENTER> - Go, <ESC> - Close";
        type_in(&mut sidebar, "/");
        let rule = format!("─ Search {}", "─".repeat(22));
        assert_eq!(search_shown(&mut sidebar), [rule.as_str(), " _", keys]);
        type_in(&mut sidebar, "pixjh");
        let rule = format!("─ Search {} 0/7 ─", "─".repeat(16));
        assert_eq!(search_shown(&mut sidebar), [rule.as_str(), " pixjh_", keys]);
        assert_eq!(rows_shown(&mut sidebar), [" no match"]);
        sidebar.key(&backspace, moment(160_000));
        sidebar.key(&backspace, moment(160_000));
        let found = [
            " ● bipa",
            "  ▾ Tab #1",
            "       a-p-i-x",
            "  ▾ Tab #3",
            "       pix outflow",
        ];
        assert_eq!(rows_shown(&mut sidebar), found);
        assert!(search_shown(&mut sidebar)[0].ends_with(" 2/7 ─"));
        for _ in 0..4 {
            sidebar.key(&backspace, moment(160_000));
        }
        assert!(!searching(&mut sidebar));
        type_in(&mut sidebar, "/a-very-long-search-for-something");
        assert_eq!(
            search_shown(&mut sidebar)[1],
            " …ry-long-search-for-something_"
        );
    }

    #[test]
    fn a_click_on_a_key_under_the_search_presses_it_while_it_is_open() {
        let mut sidebar = searched();
        sidebar.focus(Keys::Sidebar, test_wall());
        type_in(&mut sidebar, "/pix");
        let area = Rect::new(0, 0, 32, 16);
        let mut buffer = Buffer::empty(area);
        sidebar.place_rows(area);
        let drawn = sidebar.draw_rows(&mut buffer, area, test_wall());
        let keys: String = (0..31).map(|x| buffer[(x, 15)].symbol()).collect();
        let at = |key: &str| Position::new(u16::try_from(keys.find(key).unwrap()).unwrap(), 15);
        let (enter, esc) = (KeyEvent::from(KeyCode::Enter), KeyEvent::from(KeyCode::Esc));
        assert_eq!(
            drawn.at(at("<ENTER>")),
            Some(Hit::Keys(Keyed::Search, enter))
        );
        assert_eq!(drawn.at(at("<ESC>")), Some(Hit::Keys(Keyed::Search, esc)));
        assert_eq!(drawn.at(Position::new(2, 14)), None);
        assert_eq!(
            sidebar.keys_clicked(Keyed::Search, &esc, moment(160_000)),
            Asked::Nothing
        );
        assert!(!searching(&mut sidebar));
        assert_eq!(
            sidebar.keys_clicked(Keyed::Search, &enter, moment(160_000)),
            Asked::Nothing
        );
        assert!(!searching(&mut sidebar));
    }

    #[test]
    fn the_search_has_no_keys_under_a_box() {
        let mut sidebar = searched();
        sidebar.focus(Keys::Sidebar, test_wall());
        type_in(&mut sidebar, "/pix");
        let enter = KeyEvent::from(KeyCode::Enter);
        let area = Rect::new(0, 0, 32, 16);
        let rule = format!("─ Search {} 2/7 ─", "─".repeat(16));
        sidebar.focus(Keys::Lent, test_wall());
        let mut buffer = Buffer::empty(area);
        sidebar.place_rows(area);
        sidebar.draw_rows(&mut buffer, area, test_wall());
        let line = |y: u16| (0..31).map(|x| buffer[(x, y)].symbol()).collect::<String>();
        assert_eq!(
            [line(14).trim_end(), line(15).trim_end()],
            [rule.as_str(), " pix_"]
        );
        let clicked = sidebar.keys_clicked(Keyed::Search, &enter, moment(160_000));
        assert_eq!(clicked, Asked::Nothing);
        sidebar.focus(Keys::Sidebar, test_wall());
        assert_eq!(search_shown(&mut sidebar)[1], " pix_");
    }

    #[test]
    fn a_search_lights_what_it_found_of_each_row() {
        let mut sidebar = searched();
        type_in(&mut sidebar, "/zed");
        let zed = [
            " ● zed",
            "  ▾ Tab #1",
            "     \u{eb31} htop",
            "  ▾ Tab #2",
            "       z-e-d",
        ];
        assert_eq!(rows_shown(&mut sidebar)[..5], zed);
        let zed = u16::try_from(sessions_from(&screen(&mut sidebar, true, 32, 16))).unwrap();
        let now = moment(160_000);
        let buffer = drawn_at(&mut sidebar, true, 32, 16, now);
        let marked = |y: u16, mark: fn(&Cell) -> bool| -> String {
            let cells = (0..31).map(|x| &buffer[(x, y)]);
            cells.filter(|cell| mark(cell)).map(Cell::symbol).collect()
        };
        let lit = |cell: &Cell| cell.fg == ACCENT && cell.modifier.contains(Modifier::BOLD);
        assert_eq!(marked(zed, lit), "zed");
        assert_eq!(marked(zed + 2, lit), "");
        assert_eq!(marked(zed + 4, lit), "zed");
    }

    #[test]
    fn what_the_cut_took_lights_nothing() {
        let (plain, hit) = (
            Style::new(),
            Style::new().fg(ACCENT).add_modifier(Modifier::BOLD),
        );
        let (spans, wide) = lit("pix outflow", 8, Keep::Start, &[0, 7], plain);
        assert_eq!(
            spans,
            [Span::styled("p", hit), Span::styled("ix out…", plain)]
        );
        assert_eq!(wide, 8);
        let (spans, wide) = lit("/w/lune/main", 8, Keep::End, &[4, 10], plain);
        let (cut, n) = (Span::styled("…ne/ma", plain), Span::styled("n", plain));
        assert_eq!(spans, [cut, Span::styled("i", hit), n]);
        assert_eq!(wide, 8);
    }

    #[test]
    fn a_hit_on_a_text_in_the_accent_is_underlined() {
        let accent = Style::new().fg(ACCENT).add_modifier(Modifier::BOLD);
        let (spans, _) = lit("zed", 8, Keep::Start, &[0], accent);
        let underlined = accent.add_modifier(Modifier::UNDERLINED);
        assert_eq!(
            spans,
            [Span::styled("z", underlined), Span::styled("ed", accent)]
        );
    }

    fn char(c: char) -> KeyEvent {
        KeyEvent::new(KeyCode::Char(c), KeyModifiers::NONE)
    }

    const LINK: &str = "https://github.com/owner/repo/pull/246";

    fn link() -> PageLink {
        PageLink::GitHub(Link::parse(LINK).expect("a link"))
    }

    fn owner_s_page(number: u32) -> PullPage {
        let page = PullPage::parse(&format!("https://github.com/owner/repo/pull/{number}"));
        page.expect("a pull request's page")
    }

    fn open_pull_state(draft: bool) -> State {
        State::Open {
            draft,
            checks: None,
            mergeability: None,
        }
    }

    fn checked_out(
        git_statuses: &mut Vec<api::GitStatus>,
        pull_requests: &mut Vec<api::PullRequest>,
        dir: &str,
        branch: &str,
        pull: Option<(State, &str)>,
    ) {
        let name = Said::new(branch.to_owned()).expect("a branch's name");
        let head = Head::Branch {
            name,
            upstream: None,
            changed: None,
        };
        let changes = Changes::default();
        let status = GitStatus::Checkout {
            repository: None,
            head,
            changes,
            stashes: 0,
        };
        git_statuses.push(status.to_api(dir));
        if let Some((state, url)) = pull {
            let page = PullPage::parse(url).expect("a pull request's page");
            let pull_request = PullRequest {
                page,
                state,
                stale: false,
            };
            pull_requests.push(pull_request.to_api(dir));
        }
    }

    fn pulls() -> Sidebar {
        pulls_with(Vec::new())
    }

    fn pulls_with(more: Vec<View>) -> Sidebar {
        let dirs = ["/w/a", "/w/b", "/w/c", "/w/d"];
        let views = dirs
            .iter()
            .zip(1..)
            .map(|(cwd, id)| view(id, id, cwd, "fish"));
        let mut host = host(
            vec![session("s", 10, views.chain(more).collect())],
            Vec::new(),
        );
        let (statuses, pulls) = (&mut host.git_statuses, &mut host.pull_requests);
        let closed = "https://github.com/owner/repo/pull/9";
        checked_out(
            statuses,
            pulls,
            "/w/a",
            "fix",
            Some((open_pull_state(false), LINK)),
        );
        let off_github = "https://ghe.example/owner/repo/pull/7";
        checked_out(
            statuses,
            pulls,
            "/w/b",
            "old",
            Some((open_pull_state(false), off_github)),
        );
        checked_out(
            statuses,
            pulls,
            "/w/c",
            "gone",
            Some((State::Closed, closed)),
        );
        checked_out(statuses, pulls, "/w/d", "none", None);
        let mut sidebar = fresh();
        sidebar.hear(host);
        sidebar.focus(Keys::Sidebar, test_wall());
        sidebar
    }

    fn number_spot(drawn: &Drawn, y: u16) -> Vec<u16> {
        let hits = |x: &u16| matches!(drawn.at(Position::new(*x, y)), Some(Hit::Number(_)));
        (0..64).filter(hits).collect()
    }

    #[test]
    fn every_warning_said_at_once_toasts_in_turn_and_x_dismisses_the_newest() {
        let mut sidebar = two_sessions();
        let toasts = |sidebar: &Sidebar| -> Vec<String> {
            let toasts = sidebar.notices().toasts();
            toasts.map(|toast| toast.text().to_owned()).collect()
        };
        sidebar.clock(moment(160_000));
        sidebar.notify(Level::Error, "folds: denied".to_owned());
        sidebar.notify(Level::Warn, "width: denied".to_owned());
        for focused in [false, true] {
            let (lines, _) = seen_at(&mut sidebar, focused, 32, 19, moment(160_000));
            let drawn = lines.join("\n");
            assert!(
                !drawn.contains("denied"),
                "the sidebar shows no notice: {drawn}"
            );
            assert!(!drawn.contains("dismisses"), "{drawn}");
        }
        assert_eq!(toasts(&sidebar), ["width: denied", "folds: denied"]);
        assert_eq!(sidebar.key(&char('j'), moment(160_100)), Asked::Nothing);
        assert_eq!(
            toasts(&sidebar),
            ["width: denied", "folds: denied"],
            "a key typed keeps the warnings"
        );
        assert_eq!(sidebar.key(&char('x'), moment(160_200)), Asked::Nothing);
        assert_eq!(toasts(&sidebar), ["folds: denied"]);
        assert_eq!(sidebar.key(&char('x'), moment(160_300)), Asked::Nothing);
        assert_eq!(toasts(&sidebar), Vec::<String>::new());
        assert_eq!(
            sidebar.notices().log().len(),
            2,
            "dismissed notices stay in the log"
        );
    }

    #[test]
    fn an_issue_shows_in_the_notes_as_it_is_filed_and_then_what_came_of_it() {
        let mut sidebar = two_sessions();
        let notes = |sidebar: &mut Sidebar, at| {
            let (lines, _) = seen_at(sidebar, false, 32, 19, at);
            let first = lines
                .iter()
                .rposition(String::is_empty)
                .map_or(0, |at| at + 1);
            lines[first..].to_vec()
        };
        assert!(!sidebar.turning());
        sidebar.filing(1, "lune");
        sidebar.filing(2, "zed");
        assert!(sidebar.turning());
        let now = moment(160_000);
        assert_eq!(
            notes(&mut sidebar, now),
            [" ⠋ Filing an issue in lune…", " ⠋ Filing an issue in zed…",]
        );
        let url = "https://github.com/o/lune/issues/355";
        let filed = Filed::page(url, "A red button").unwrap();
        sidebar.filed(1, "lune", &Ok(filed));
        sidebar.filed(
            2,
            "zed",
            &Err(Unfiled::Refused("gh: no GitHub remote".to_owned())),
        );
        assert!(!sidebar.turning());
        let later = moment(3_600_000);
        assert_eq!(notes(&mut sidebar, later), Vec::<String>::new());
        let refused = "issue in zed: gh: no GitHub remote; i has your words again";
        assert_eq!(
            toasted(&sidebar),
            [
                (Level::Error, refused.to_owned()),
                (
                    Level::Info,
                    "filed #355 in lune: A red button; link copied".to_owned()
                ),
            ]
        );
        sidebar.focus(Keys::Sidebar, test_wall());
        sidebar.key(&char('x'), later);
        assert_ne!(sidebar.notices.newest(), Some(refused));
        sidebar.filing(3, "lune");
        let stuck = Unfiled::InDoubt("gh: it did not answer in time".to_owned());
        sidebar.filed(3, "lune", &Err(stuck));
        assert_eq!(notes(&mut sidebar, later), Vec::<String>::new());
        let doubt = sidebar.notices().toasts().next();
        assert_eq!(
            doubt.map(|toast| (toast.level(), toast.text())),
            Some((
                Level::Warn,
                "issue in lune may be filed: gh: it did not answer in time; i has your words, look first"
            ))
        );
    }

    #[test]
    fn space_g_y_asks_for_the_highlighted_row_s_link_and_its_keys_go() {
        let mut sidebar = pulls();
        sidebar.light(Spot::Local(tab_view_of("s", 10, 1, 1)));
        let now = moment(160_000);
        assert_eq!(sidebar.key(&char(' '), now), Asked::Nothing);
        assert_eq!(sidebar.key(&char('g'), now), Asked::Nothing);
        let (lines, _) = seen_at(&mut sidebar, true, 32, 24, now);
        assert!(
            lines.iter().any(|line| line.starts_with("─ Git ")),
            "{lines:#?}"
        );
        assert!(
            lines.iter().any(|line| line == " y  Yank PR link"),
            "{lines:#?}"
        );

        assert_eq!(sidebar.key(&char('y'), now), Asked::Copy(link()));
        let (lines, _) = seen_at(&mut sidebar, true, 32, 24, now);
        assert!(
            !lines.iter().any(|line| line.starts_with("─ Git ")),
            "the git menu goes"
        );
        assert!(lines[0].starts_with(" ☾ lune"), "the title stays");
        assert!(toasted(&sidebar).is_empty(), "the toast waits for the copy");
    }

    #[test]
    fn a_copy_s_toast_names_what_went_on_one_line() {
        let mut sidebar = pulls();
        sidebar.copied(&Copied::Link(link().label()));
        sidebar.copied(&Copied::text(&excerpt(
            "cargo nextest run --workspace\nmore",
        )));
        assert_eq!(
            toasted(&sidebar),
            [
                (
                    Level::Info,
                    "copied 2 lines \"cargo nextest run --worksp…\"".to_owned()
                ),
                (Level::Info, "copied !246".to_owned()),
            ]
        );
        assert!(
            toasted(&sidebar)
                .iter()
                .all(|(_, said)| cells(said) <= toasts::LINE_MAX)
        );
        let (lines, _) = seen_at(&mut sidebar, true, 32, 24, moment(160_000));
        assert!(
            !lines.iter().any(|line| line.contains("copied")),
            "{lines:#?}"
        );
    }

    #[test]
    fn g_waits_for_one_key_and_esc_only_drops_it() {
        let mut sidebar = pulls();
        let last = Spot::Local(tab_view_of("s", 10, 4, 4));
        let first = Spot::Local(Place::Session(listed("s", 10)));
        sidebar.light(last.clone());
        let now = moment(160_000);
        let esc = KeyEvent::from(KeyCode::Esc);
        sidebar.key(&char('g'), now);
        assert_eq!(sidebar.key(&esc, now), Asked::Nothing);
        assert_eq!(lit_place(&sidebar), Some(tab_view_of("s", 10, 4, 4)));
        assert_eq!(sidebar.key(&esc, now), Asked::Nothing);

        sidebar.key(&char('g'), now);
        sidebar.key(&char('k'), now);
        assert_eq!(lit_place(&sidebar), Some(tab_view_of("s", 10, 3, 3)));

        sidebar.light(last.clone());
        let area = Rect::new(0, 0, 32, 24);
        sidebar.key(&char('g'), now);
        sidebar.mouse_rows(mouse(MouseEventKind::ScrollUp, 10, 4), area, test_wall());
        sidebar.key(&char('g'), now);
        assert_eq!(lit_place(&sidebar), Some(tab_view_of("s", 10, 4, 4)));

        sidebar.light(last);
        sidebar.key(&char('g'), now);
        sidebar.mouse_rows(mouse(MouseEventKind::Moved, 10, 4), area, test_wall());
        sidebar.key(&char('g'), now);
        assert_eq!(sidebar.lit_spot(), Some(&first));
    }

    #[test]
    fn a_click_on_space_then_g_then_y_copies() {
        let mut sidebar = pulls();
        sidebar.light(Spot::Local(tab_view_of("s", 10, 1, 1)));
        let now = moment(160_000);
        assert_eq!(
            sidebar.keys_clicked(Keyed::Legend, &char(' '), now),
            Asked::Nothing
        );
        assert_eq!(
            sidebar.chose(MenuId::of(1), Choice::Key(char('g')), now),
            Asked::Nothing
        );
        let clicked = clicks(&mut sidebar, 14);
        assert!(
            clicked.contains(&(
                " y  Yank PR link".to_owned(),
                Some(on_menu(KeyCode::Char('y')))
            )),
            "{clicked:?}"
        );
        let copied = sidebar.chose(MenuId::of(1), Choice::Key(char('y')), now);
        assert_eq!(copied, Asked::Copy(link()));
    }

    #[test]
    fn the_keys_only_leave_a_note_on_a_row_with_no_link() {
        let none = "no pull request on this branch";
        let old = "!7: luned says no link of it on github.com";
        let rows = [
            (Spot::Local(tab_view_of("s", 10, 2, 2)), old),
            (Spot::Local(tab_view_of("s", 10, 3, 3)), none),
            (Spot::Local(tab_view_of("s", 10, 4, 4)), none),
        ];
        let now = moment(160_000);
        for (spot, note) in rows {
            let mut sidebar = pulls();
            sidebar.light(spot);
            type_in(&mut sidebar, " g");
            assert_eq!(sidebar.key(&char('y'), now), Asked::Nothing, "{note}");
            assert_eq!(sidebar.notices.newest(), Some(note));
            assert!(
                toasted(&sidebar)
                    .iter()
                    .all(|(_, said)| !said.starts_with("copied"))
            );
            sidebar.dismiss_every_notice();
            assert_eq!(open_pull(&mut sidebar, now), Asked::Nothing, "{note}");
            assert_eq!(sidebar.notices.newest(), Some(note));
        }
        for spot in [
            Spot::Local(Place::Session(listed("s", 10))),
            Spot::Machine(Machine::Local),
        ] {
            let mut sidebar = pulls();
            sidebar.light(spot);
            assert!(!sidebar.row_context().fits(Action::OpenPull));
            assert!(!sidebar.row_context().fits(Action::YankPull));
        }
    }

    fn pull_said(said: &str) -> Sidebar {
        let views = vec![view(1, 1, "/w/a", "fish")];
        let mut host = host(vec![session("s", 10, views)], Vec::new());
        let (statuses, pulls) = (&mut host.git_statuses, &mut host.pull_requests);
        checked_out(
            statuses,
            pulls,
            "/w/a",
            "fix",
            Some((open_pull_state(false), said)),
        );
        let mut sidebar = fresh();
        sidebar.hear(host);
        sidebar.focus(Keys::Sidebar, test_wall());
        sidebar.light(Spot::Local(tab_view_of("s", 10, 1, 1)));
        sidebar
    }

    #[test]
    fn a_page_off_github_stays_on_the_row() {
        let now = moment(160_000);
        let mut sidebar = pull_said("https://ghe.example/owner/repo/pull/5");
        let area = Rect::new(0, 0, 32, 24);
        let mut buffer = Buffer::empty(area);
        sidebar.place_rows(area);
        let drawn = sidebar.draw_rows(&mut buffer, area, now.system);
        let line: String = (0..31).map(|x| buffer[(x, 6)].symbol()).collect();
        assert!(line.contains("fix !5"), "{line}");
        assert_eq!(number_spot(&drawn, 6), [] as [u16; 0]);

        let note = "!5: luned says no link of it on github.com";
        type_in(&mut sidebar, " g");
        assert_eq!(sidebar.key(&char('y'), now), Asked::Nothing);
        assert_eq!(sidebar.notices.newest(), Some(note));
        assert!(
            toasted(&sidebar)
                .iter()
                .all(|(_, said)| !said.starts_with("copied"))
        );
        assert_eq!(open_pull(&mut sidebar, now), Asked::Nothing);
        assert_eq!(sidebar.notices.newest(), Some(note));
    }

    #[test]
    fn a_page_is_taken_as_lune_spells_it() {
        let now = moment(160_000);
        let mut sidebar = pull_said("https://www.github.com/owner/repo/pull/5");
        let Asked::Browse(link) = open_pull(&mut sidebar, now) else {
            panic!("the row's link opens");
        };
        assert_eq!(link.url(), "https://github.com/owner/repo/pull/5");
    }

    fn open_pull(sidebar: &mut Sidebar, now: Moment) -> Asked {
        assert_eq!(
            sidebar.key(&char(' '), now),
            Asked::Nothing,
            "Space opens the menu"
        );
        assert_eq!(sidebar.key(&char('g'), now), Asked::Nothing, "g opens git");
        sidebar.key(&char('p'), now)
    }

    #[test]
    fn space_g_p_and_space_g_y_take_another_machine_s_link_too() {
        let mut sidebar = pulls();
        sidebar.light(Spot::Local(tab_view_of("s", 10, 1, 1)));
        let now = moment(160_000);
        assert_eq!(open_pull(&mut sidebar, now), Asked::Browse(link()));
        assert!(toasted(&sidebar).is_empty(), "what opens shows");

        let far = "https://github.com/owner/repo/pull/8";
        let far_link = PageLink::GitHub(Link::parse(far).expect("a link"));
        let mut host = machines();
        let Reached::Host(there) = host.remotes[0].reached.as_mut().unwrap() else {
            panic!("nixos is reached");
        };
        let (statuses, pulls) = (&mut there.git_statuses, &mut there.pull_requests);
        checked_out(
            statuses,
            pulls,
            "/w/b",
            "fix",
            Some((open_pull_state(false), far)),
        );
        let mut sidebar = fresh();
        sidebar.hear(host);
        sidebar.focus(Keys::Sidebar, test_wall());
        let place = view_place("main", 20, 0, 1);
        let place = Place::View(place);
        sidebar.light(Spot::Remote(nixos(), place));
        assert_eq!(
            open_pull(&mut sidebar, now),
            Asked::Browse(far_link.clone())
        );
        type_in(&mut sidebar, " g");
        assert_eq!(sidebar.key(&char('y'), now), Asked::Copy(far_link));
    }

    #[test]
    fn bare_menu_and_old_row_group_keys_do_nothing_without_space() {
        let now = moment(160_000);
        let mut sidebar = pulls();
        sidebar.light(Spot::Local(tab_view_of("s", 10, 1, 1)));
        for key in ['m', 'y', 'n', 'f', 'c', 'b', 'r', 't', 'w', 'p'] {
            assert_eq!(
                sidebar.key(&char(key), now),
                Asked::Nothing,
                "bare {key:?} does nothing in the sidebar"
            );
            assert_eq!(sidebar.holding(), Holding::Nothing, "bare {key:?}");
            assert!(sidebar.open().is_none(), "bare {key:?} opens no menu");
        }
        assert!(matches!(
            sidebar.key(&char('o'), now),
            Asked::OpenFindingsShortcut { fallback: Some(_) }
        ));
    }

    #[test]
    fn space_w_o_asks_for_the_worktrees_not_open_of_the_row_s_project_on_its_machine() {
        let mut sidebar = pulls();
        sidebar.light(Spot::Local(tab_view_of("s", 10, 1, 1)));
        let now = moment(160_000);
        let opening = |sidebar: &mut Sidebar| {
            type_in(sidebar, " w");
            match sidebar.key(&char('o'), now) {
                Asked::OpenWorktree { on, project } => (on, project.listed().name().to_string()),
                asked => panic!("Space w o asks for no worktree to open: {asked:?}"),
            }
        };
        assert_eq!(opening(&mut sidebar), (Machine::Local, "s".to_owned()));

        let mut sidebar = fresh();
        sidebar.hear(machines());
        sidebar.focus(Keys::Sidebar, test_wall());
        let place = view_place("main", 20, 0, 1);
        sidebar.light(Spot::Remote(nixos(), Place::View(place)));
        assert_eq!(
            opening(&mut sidebar),
            (Machine::Remote(nixos()), "main".to_owned())
        );
    }

    #[test]
    fn the_number_of_a_pull_request_is_a_spot_of_its_own() {
        let views = ["/w/e", "/w/f"]
            .iter()
            .zip(5..)
            .map(|(cwd, id)| view(id, id, cwd, "fish"));
        let mut sidebar = pulls_with(views.collect());
        let mut host = sidebar.host.clone().unwrap();
        let (statuses, pulls) = (&mut host.git_statuses, &mut host.pull_requests);
        let long = "handoff-eng-11259-and-more";
        let (merged, draft) = (LINK.replace("246", "4321"), LINK.replace("246", "12"));
        checked_out(
            statuses,
            pulls,
            "/w/e",
            long,
            Some((State::Merged, &merged)),
        );
        checked_out(
            statuses,
            pulls,
            "/w/f",
            "日本語の枝の名前が長い",
            Some((open_pull_state(true), &draft)),
        );
        sidebar.hear(host);

        for keys in [Keys::Terminal, Keys::Sidebar] {
            sidebar.focus(keys, test_wall());
            let area = Rect::new(0, 0, 32, 32);
            let mut buffer = Buffer::empty(area);
            sidebar.place_rows(area);
            let drawn = sidebar.draw_rows(&mut buffer, area, test_wall());
            let columns = |y: u16, number: &str| {
                let cells: Vec<&str> = (0..31).map(|x| buffer[(x, y)].symbol()).collect();
                let start = cells
                    .windows(number.len())
                    .position(|it| it.concat() == number);
                let start = u16::try_from(start.expect(number)).unwrap();
                (start..start + u16::try_from(number.len()).unwrap()).collect::<Vec<_>>()
            };
            assert_eq!(number_spot(&drawn, 6), columns(6, "!246"));
            for (y, why) in [
                (9, "old: no link"),
                (12, "gone: closed"),
                (15, "none: no number"),
            ] {
                assert!(number_spot(&drawn, y).is_empty(), "{why}");
            }
            assert_eq!(number_spot(&drawn, 18), columns(18, "!4321"));
            assert_eq!(number_spot(&drawn, 21), columns(21, "!12"));
            let on = drawn.at(Position::new(columns(6, "!246")[0], 6));
            assert_eq!(on, Some(Hit::Number(link())));
        }
    }

    #[test]
    fn a_scrolled_sidebar_draws_the_lines_a_tall_one_draws_below_its_top() {
        let mut with_machines = fresh();
        with_machines.hear(machines());
        for mut sidebar in [two_sessions(), pulls(), with_machines] {
            sidebar.focus(Keys::Terminal, test_wall());
            let tall = Rect::new(0, 0, 32, 64);
            let mut whole = Buffer::empty(tall);
            sidebar.place_rows(tall);
            let _ = sidebar.draw_rows(&mut whole, tall, test_wall());
            let Viewport::Expanded { laid, .. } = &sidebar.viewport else {
                panic!("a placed sidebar is expanded");
            };
            let lines: usize = laid.rows.iter().map(|(_, height)| height).sum();
            assert!(HEADER + lines <= laid.room);
            let short = Rect::new(0, 0, 32, 7);
            for top in 0..lines {
                sidebar.place_rows(short);
                sidebar.set_top(top);
                let Viewport::Expanded { laid, .. } = &sidebar.viewport else {
                    panic!("a placed sidebar is expanded");
                };
                assert!(lines > laid.room, "the short sidebar scrolls");
                assert_eq!(laid.top, top, "nothing lit moves the rows");
                let (rows, below) = (HEADER + laid.room, laid.top);
                let mut buffer = Buffer::empty(short);
                let _ = sidebar.draw_rows(&mut buffer, short, test_wall());
                for y in u16::try_from(HEADER).unwrap()..u16::try_from(rows).unwrap() {
                    let from = y + u16::try_from(below).unwrap();
                    for x in 0..short.width - 1 {
                        assert_eq!(buffer[(x, y)], whole[(x, from)], "top {below}, ({x}, {y})");
                    }
                }
            }
        }
    }

    #[test]
    fn a_number_out_of_sight_takes_no_click() {
        let mut sidebar = pulls();
        sidebar.focus(Keys::Terminal, test_wall());
        let area = Rect::new(0, 0, 32, 8);
        let mut buffer = Buffer::empty(area);
        sidebar.place_rows(area);
        let drawn = sidebar.draw_rows(&mut buffer, area, test_wall());
        assert_eq!(number_spot(&drawn, 6).len(), "#246".len());

        sidebar.set_top(5);
        let drawn = sidebar.draw_rows(&mut buffer, area, test_wall());
        assert_eq!((0..8).flat_map(|y| number_spot(&drawn, y)).count(), 0);

        sidebar.set_top(0);
        let _ = sidebar.image_going(Some("far".parse().unwrap()));
        let short = Rect::new(0, 0, 32, 7);
        sidebar.place_rows(short);
        let drawn = sidebar.draw_rows(&mut Buffer::empty(short), short, test_wall());
        assert_eq!(number_spot(&drawn, 6), [] as [u16; 0]);
        let _ = sidebar.image_going(None);

        let area = Rect::new(0, 0, 32, 24);
        let left = MouseButton::Left;
        sidebar.mouse_rows(mouse(MouseEventKind::Down(left), 10, 5), area, test_wall());
        assert_eq!(
            sidebar.mouse_rows(mouse(MouseEventKind::Drag(left), 10, 7), area, test_wall()),
            Asked::Take
        );
        let mut buffer = Buffer::empty(area);
        let drawn = sidebar.draw_rows(&mut buffer, area, test_wall());
        assert_eq!((0..24).flat_map(|y| number_spot(&drawn, y)).count(), 0);
    }

    #[test]
    fn a_note_no_longer_so_goes_and_leaves_any_other() {
        let mut sidebar = fresh();
        sidebar.notify(Level::Error, "what goes wrong is kept in no log".to_owned());
        assert!(!sidebar.unsay(Standing::NoReader));
        assert_eq!(
            sidebar.notices.newest(),
            Some("what goes wrong is kept in no log")
        );
        sidebar.say(Standing::NoReader);
        assert!(sidebar.unsay(Standing::NoReader));
        assert_eq!(
            sidebar.notices.newest(),
            Some("what goes wrong is kept in no log")
        );
        assert_eq!(sidebar.notices.waiting(), 0);
    }

    #[test]
    fn a_click_on_a_number_copies_and_does_nothing_else() {
        let mut sidebar = pulls();
        sidebar.focus(Keys::Terminal, test_wall());
        let here = sidebar.lit_spot().cloned();
        let now = moment(160_000);
        sidebar.notify(Level::Error, "what went wrong before".to_owned());
        assert_eq!(sidebar.number_clicked(link()), Asked::Copy(link()));
        assert_eq!(sidebar.lit_spot().cloned(), here);
        assert_eq!(sidebar.keys, Keys::Terminal);
        assert_eq!(sidebar.notices.newest(), Some("what went wrong before"));

        sidebar.focus(Keys::Sidebar, test_wall());
        sidebar.light(Spot::Local(tab_view_of("s", 10, 1, 1)));
        sidebar.key(&char('y'), now);
        sidebar.number_clicked(link());
        assert_eq!(sidebar.key(&char('p'), now), Asked::Nothing);
    }
    fn clicks(sidebar: &mut Sidebar, from: u16) -> Vec<(String, Option<Hit>)> {
        let now = moment(160_000);
        let _ = sidebar.ticked(now, true);
        let area = Rect::new(0, 0, 32, 20);
        let mut buffer = Buffer::empty(area);
        sidebar.place_rows(area);
        let drawn = sidebar.draw_rows(&mut buffer, area, now.system);
        let text = |y| (0..31).map(|x| buffer[(x, y)].symbol()).collect::<String>();
        let click = |y| (text(y).trim_end().to_owned(), drawn.at(Position::new(4, y)));
        (from..20).map(click).collect()
    }

    fn on_legend(c: char) -> Hit {
        Hit::Keys(Keyed::Legend, char(c))
    }

    fn on_menu(code: KeyCode) -> Hit {
        Hit::Menu(MenuId::of(1), Choice::Key(KeyEvent::from(code)))
    }

    #[test]
    fn a_click_on_the_hint_or_the_menu_under_it_presses_its_key() {
        let mut sidebar = two_sessions();
        sidebar.focus(Keys::Sidebar, test_wall());
        step_onto_its_first_view(&mut sidebar);
        let clicked = clicks(&mut sidebar, 19);
        assert_eq!(
            clicked,
            [(
                " Space cmd · / find · ? keys".to_owned(),
                Some(on_legend(' '))
            )]
        );
        sidebar.keys_clicked(Keyed::Legend, &char(' '), moment(160_000));
        sidebar.chose(MenuId::of(1), Choice::Key(char('t')), moment(160_000));
        let clicked = clicks(&mut sidebar, 11);
        let menu: Vec<(&str, Option<Hit>)> = clicked
            .iter()
            .map(|(text, hit)| (text.as_str(), hit.clone()))
            .collect();
        assert_eq!(
            menu,
            [
                ("─ Terminal ──────── lune/main ─", None),
                (" s  Split", Some(on_menu(KeyCode::Char('s')))),
                (" t  Tab", Some(on_menu(KeyCode::Char('t')))),
                (" d  Close", Some(on_menu(KeyCode::Char('d')))),
                (" r  Rename…", Some(on_menu(KeyCode::Char('r')))),
                (" u  Revive", Some(on_menu(KeyCode::Char('u')))),
                (" h  Welcome", Some(on_menu(KeyCode::Char('h')))),
                (" m  Unread", Some(on_menu(KeyCode::Char('m')))),
                (
                    " <BS> - Back, <ESC> - Close",
                    Some(on_menu(KeyCode::Backspace))
                ),
            ]
        );
    }

    #[test]
    fn q_quits_with_no_row_to_act_on_and_from_the_menu_but_is_typed_in_a_search() {
        let now = moment(160_000);
        let mut unheard = fresh();
        unheard.focus(Keys::Sidebar, test_wall());
        assert_eq!(unheard.key(&char('q'), now), Asked::Quit);
        let mut sidebar = two_sessions();
        sidebar.focus(Keys::Sidebar, test_wall());
        assert_eq!(sidebar.key(&char('q'), now), Asked::Quit);
        sidebar.key(&char(' '), now);
        assert!(sidebar.open().is_some());
        assert_eq!(sidebar.key(&char('q'), now), Asked::Quit);
        sidebar.key(&char('/'), now);
        assert_eq!(sidebar.key(&char('q'), now), Asked::Nothing);
    }

    #[test]
    fn q_closes_a_chord_the_list_of_all_keys_and_a_move_as_esc_does_and_quits_otherwise() {
        let now = moment(160_000);
        let mut sidebar = two_sessions();
        sidebar.focus(Keys::Sidebar, test_wall());
        for opens in ["g", "z", "?"] {
            for key in opens.chars() {
                sidebar.key(&char(key), now);
            }
            assert_eq!(sidebar.key(&char('q'), now), Asked::Nothing, "{opens}");
            assert_eq!(
                sidebar.key(&char('q'), now),
                Asked::Quit,
                "{opens} is closed"
            );
        }
        let (mut moving, _) = bipa_selected();
        assert_eq!(moving.key(&char('q'), now), Asked::Nothing);
        assert!(matches!(moving.modes.mode(), Mode::Idle), "q ends the move");
        assert_eq!(moving.key(&char('q'), now), Asked::Quit);
    }

    #[test]
    fn a_click_on_the_legend_once_the_menu_took_its_place_does_nothing() {
        let mut sidebar = two_sessions();
        sidebar.focus(Keys::Sidebar, test_wall());
        step_onto_its_first_view(&mut sidebar);
        sidebar.keys_clicked(Keyed::Legend, &char(' '), moment(160_000));
        sidebar.chose(MenuId::of(1), Choice::Key(char('t')), moment(160_000));
        let group = clicks(&mut sidebar, 13);
        assert_eq!(group[1].1, Some(on_menu(KeyCode::Char('d'))), "{group:?}");
        let clicked = sidebar.keys_clicked(Keyed::Legend, &char('d'), moment(160_000));
        assert_eq!(clicked, Asked::Nothing);
        assert_eq!(clicks(&mut sidebar, 13), group);
        let chosen = sidebar.chose(MenuId::of(1), Choice::Key(char('d')), moment(160_000));
        assert_eq!(chosen, Asked::Nothing);
        let lines = screen(&mut sidebar, true, 32, 20);
        assert!(
            lines
                .iter()
                .any(|line| line.starts_with(" Close the view?")),
            "{lines:#?}"
        );
    }

    fn shows_at(sidebar: &mut Sidebar, at: Moment, start: &str) -> bool {
        let _ = sidebar.ticked(at, true);
        seen_at(sidebar, true, 32, 20, at)
            .0
            .iter()
            .any(|line| line.starts_with(start))
    }

    #[test]
    fn a_group_shows_once_a_pause_passes_and_never_when_typed_fast() {
        let mut sidebar = two_sessions();
        sidebar.focus(Keys::Sidebar, test_wall());
        step_onto_its_first_view(&mut sidebar);
        let now = moment(160_000);
        sidebar.key(&char('g'), now);
        assert_eq!(sidebar.due(now), Some(now.steady + PAUSE));
        let before = now + PAUSE - Duration::from_millis(1);
        assert!(!shows_at(&mut sidebar, before, "─ Go "));
        assert!(shows_at(&mut sidebar, now + PAUSE, "─ Go "));
        assert_eq!(sidebar.due(now + PAUSE), None);

        sidebar.key(&KeyEvent::from(KeyCode::Esc), now + PAUSE);
        sidebar.key(&char('g'), now);
        let fast = now + Duration::from_millis(50);
        assert_eq!(sidebar.key(&char('g'), fast), Asked::Nothing);
        let later = now + 10 * PAUSE;
        assert!(!shows_at(&mut sidebar, later, "─ Go "));
        assert_eq!(sidebar.due(later), None);
    }

    fn stepped_back(now: Moment, passed: Duration) -> Moment {
        Moment {
            system: now.system - Duration::from_mins(1),
            steady: now.steady + passed,
        }
    }

    #[test]
    fn a_group_shows_once_a_pause_passes_though_the_wall_clock_steps_back() {
        let now = moment(160_000);
        let shows = stepped_back(now, PAUSE);
        let before = shows - Duration::from_millis(1);
        let mut sidebar = two_sessions();
        sidebar.focus(Keys::Sidebar, test_wall());
        step_onto_its_first_view(&mut sidebar);
        sidebar.key(&char('g'), now);
        assert_eq!(sidebar.due(before), Some(shows.steady));
        assert!(!shows_at(&mut sidebar, before, "─ Go "));
        assert!(shows_at(&mut sidebar, shows, "─ Go "));
        assert_eq!(sidebar.due(shows), None);
    }

    #[test]
    fn a_lone_g_a_selection_and_a_move_show_their_keys() {
        let mut sidebar = two_to_move();
        let earlier = moment(160_000) - PAUSE;
        let esc = || Some(Hit::Keys(Keyed::Legend, KeyEvent::from(KeyCode::Esc)));
        sidebar.key(&char('g'), earlier);
        assert_eq!(
            clicks(&mut sidebar, 18),
            [
                (format!("─ Go {}", "─".repeat(26)), None),
                (" g  First row".to_owned(), Some(on_legend('g'))),
            ]
        );
        sidebar.key(&char('g'), earlier);

        sidebar.key(&char('v'), earlier);
        assert_eq!(
            clicks(&mut sidebar, 15),
            [
                (format!("─ Reorder {}", "─".repeat(21)), None),
                (" j k  Grow".to_owned(), None),
                (" J K  Move".to_owned(), None),
                (" v    Project, then done".to_owned(), Some(on_legend('v'))),
                (" Esc  Done".to_owned(), esc()),
            ]
        );
    }

    #[test]
    fn question_mark_opens_all_keys_and_esc_or_focus_loss_closes_it() {
        let mut sidebar = two_sessions();
        sidebar.focus(Keys::Sidebar, test_wall());
        let now = moment(160_000);
        let header = "─ All keys ─";
        assert!(!shows_at(&mut sidebar, now, header));
        assert_eq!(sidebar.key(&char('?'), now), Asked::Nothing);
        assert!(shows_at(&mut sidebar, now, header));
        assert_eq!(
            sidebar.key(&KeyEvent::from(KeyCode::Esc), now),
            Asked::Nothing
        );
        assert!(!shows_at(&mut sidebar, now, header));
        assert_eq!(
            sidebar.key(&KeyEvent::from(KeyCode::Esc), now),
            Asked::Nothing
        );

        sidebar.key(&char('?'), now);
        let unfocused = screen(&mut sidebar, false, 32, 20);
        assert!(
            !unfocused.iter().any(|line| line.starts_with(header)),
            "{unfocused:#?}"
        );
        assert!(!shows_at(&mut sidebar, now, header));
    }

    #[test]
    fn question_mark_lists_every_key_and_esc_closes_it() {
        let mut sidebar = two_sessions();
        sidebar.focus(Keys::Sidebar, test_wall());
        let here = sidebar.lit_spot().cloned();
        let now = moment(160_000);
        assert_eq!(sidebar.key(&char('?'), now), Asked::Nothing);
        let every = screen(&mut sidebar, true, 56, 180);
        let start = every
            .iter()
            .position(|line| line.starts_with("─ All keys ─"))
            .unwrap();
        let listed = &every[start + 1..every.len() - 1];
        let names: Vec<&str> = listed
            .iter()
            .filter(|line| !line.contains("  "))
            .map(String::as_str)
            .collect();
        assert_eq!(
            names,
            [
                " Modes",
                " Move",
                " Sidebar",
                " Visual",
                " Review",
                " Commands",
                " Pasted link",
                " Anywhere"
            ]
        );
        for line in [
            " Esc             Normal in sidebar",
            " Esc Esc         Send Esc to the program (Insert)",
            " Alt l           Insert / Locked (per view)",
            " Ctrl w h/j/k/l  Move views or sidebar (Normal)",
            " Space           Commands menu (views, diff, log)",
            " Alt u           Voice: Read aloud (Normal, Insert)",
            " Alt r           Hold to dictate (Normal, Insert)",
            " Ctrl u  Half-page up",
            " Ctrl d  Half-page down",
            " v       Visual select by character",
            " V       Visual select by line",
            " y       Copy selection (OSC52) to Normal",
            " S       Text flash on screen (Normal, Visual)",
            " g g    First row",
            " z a    Fold or unfold",
            " Space  Commands",
            " ?      All keys",
            " t s  Terminal: Split",
            " t t  Terminal: Tab",
            " g t     Next tab (Normal)",
            " g T     Tab before (Normal)",
            " t d  Terminal: Close",
            " w d  Worktree: Close",
            " p r  Project: Rename…",
            " g y  Git: Yank PR link",
            " w  Worktree",
            " BS   back a group",
            " Super k  Command palette",
            " Super T  Terminal: Revive",
        ] {
            assert!(
                listed.iter().any(|shown| shown == line),
                "{line:?} in {listed:#?}"
            );
        }
        assert!(
            !listed.iter().any(|shown| shown == " m      Commands"),
            "m is no longer listed in All keys: {listed:#?}"
        );
        assert!(
            !listed.iter().any(|shown| shown.contains("Alt a")),
            "Alt a is gone: {listed:#?}"
        );
        assert_eq!(
            every.last().map(String::as_str),
            Some(" <↓↑> - Scroll, <ESC> - Close")
        );

        let total = listed.len();
        let last_row = listed[total - 1].clone();
        let prev_row = listed[total - 2].clone();
        let short = screen(&mut sidebar, true, 40, 20);
        assert_eq!(
            short[3],
            menu::rule("All keys", &format!("15/{total}"), 39).to_string()
        );
        assert_eq!(short[4], " Modes");
        sidebar.key(&char('j'), now);
        assert_eq!(
            screen(&mut sidebar, true, 40, 20)[4],
            " Esc             Normal in sidebar"
        );
        for _ in 0..2 * total {
            sidebar.key(&char('j'), now);
        }
        let end = screen(&mut sidebar, true, 40, 20);
        assert_eq!(
            end[3],
            menu::rule("All keys", &format!("{total}/{total}"), 39).to_string()
        );
        assert_eq!(end[18], last_row);
        sidebar.key(&char('k'), now);
        assert_eq!(screen(&mut sidebar, true, 40, 20)[18], prev_row);

        assert_eq!(
            sidebar.key(&KeyEvent::from(KeyCode::Esc), now),
            Asked::Nothing
        );
        assert!(!shows_at(&mut sidebar, now, "─ All keys ─"));
        assert_eq!(sidebar.lit_spot().cloned(), here);
    }

    #[test]
    fn a_list_of_keys_short_of_room_ends_in_the_key_that_lists_them_all() {
        let mut sidebar = two_sessions();
        sidebar.focus(Keys::Sidebar, test_wall());
        let now = moment(160_000);
        let area = Rect::new(0, 0, 32, 10);
        sidebar.key(&char(' '), now);
        let all = Some(on_menu(KeyCode::Char('?')));
        let lines = screen(&mut sidebar, true, 32, 10);
        assert_eq!(lines[8], " ?  All keys", "{lines:#?}");
        let mut buffer = Buffer::empty(area);
        let at = sidebar
            .draw_rows(&mut buffer, area, now.system)
            .at(Position::new(4, 8));
        assert_eq!(at, all);
        assert_eq!(sidebar.key(&char('?'), now), Asked::Nothing);
        assert!(sidebar.open().is_none());
        assert!(matches!(
            sidebar.modes.mode(),
            Mode::Pending(Pending::AllKeys(_))
        ));
    }

    #[test]
    fn a_press_or_a_paste_closes_the_list_of_every_key() {
        let mut sidebar = two_sessions();
        sidebar.focus(Keys::Sidebar, test_wall());
        let now = moment(160_000);
        let area = Rect::new(0, 0, 32, 20);
        let shows = "─ All keys ─";
        sidebar.key(&char('?'), now);
        assert!(shows_at(&mut sidebar, now, shows));
        click(&mut sidebar, 10, 6, area);
        assert!(!shows_at(&mut sidebar, now, shows));

        sidebar.key(&char('?'), now);
        let asked = sidebar.paste("https://github.com/lorenzolfm/lune/pull/5", test_wall());
        assert_eq!(asked, Asked::Nothing);
        assert!(sidebar.open().is_some());
        let menu = sidebar.modes.last_menu().expect("a menu was opened");
        let _ = sidebar.edit_if(|state| state.drop_menu(menu));
        assert!(sidebar.open().is_none());
        assert!(!shows_at(&mut sidebar, now, shows));
    }

    #[test]
    fn a_link_pasted_in_a_group_s_pause_shows_its_menu_at_once() {
        let mut sidebar = two_sessions();
        sidebar.focus(Keys::Sidebar, test_wall());
        let now = moment(160_000);
        sidebar.key(&char('d'), now);
        assert_eq!(
            sidebar.paste("https://github.com/lorenzolfm/lune/pull/5", test_wall()),
            Asked::Nothing
        );
        let soon = now + Duration::from_millis(1);
        assert!(shows_at(&mut sidebar, soon, "─ !5 "));
        assert_eq!(sidebar.due(soon), None);
    }

    #[test]
    fn a_click_on_a_skill_of_the_menu_under_the_rows_starts_an_agent_on_it() {
        let mut sidebar = two_sessions();
        sidebar.focus(Keys::Sidebar, test_wall());
        step_onto_its_first_view(&mut sidebar);
        type_in(&mut sidebar, " c");
        let dir = directory("/w/lune/main");
        let agent = agents::Harness::ClaudeCode;
        let ask = crate::skills::AskId::first();
        let find = Asked::Find {
            menu: MenuId::of(1),
            on: Machine::Local,
            dir,
            agent,
            ask,
        };
        assert_eq!(sidebar.key(&char('/'), moment(160_000)), find);
        let name = |name: &str| Name::new(name.to_owned()).expect("a name");
        let skill = |named: &str| Skill {
            name: name(named),
            description: String::new(),
            runs: crate::skills::Runs::ForAnyone,
        };
        let _ = sidebar.found(
            MenuId::of(1),
            agent,
            ask,
            Ok(vec![skill("code-review"), skill("tigerstyle")]),
        );
        let clicked = clicks(&mut sidebar, 14);
        let skills: Vec<(&str, Option<Hit>)> = clicked[1..5]
            .iter()
            .map(|(text, hit)| (text.as_str(), hit.clone()))
            .collect();
        let on = |skill| Some(Hit::Menu(MenuId::of(1), Choice::Skill(name(skill))));
        let tab = Some(Hit::Menu(
            MenuId::of(1),
            Choice::Key(KeyEvent::from(KeyCode::Tab)),
        ));
        assert_eq!(
            skills,
            [
                (" _", None),
                (" /code-review", on("code-review")),
                (" /tigerstyle", on("tigerstyle")),
                (" \u{ec82} claude  <TAB>", tab),
            ]
        );
        let tigerstyle = || Choice::Skill(name("tigerstyle"));
        assert_eq!(
            sidebar.chose(MenuId::of(2), tigerstyle(), moment(160_000)),
            Asked::Nothing
        );
        let command = ["claude", "/tigerstyle"].map(str::to_owned).to_vec();
        let opens = Opens::Command(Argv::parse(command).unwrap());
        let (project, beside) = (listed("older", 10).project(), view_key(10, 1));
        let open = Asked::Open {
            asking: Held::Open,
            on: Machine::Local,
            placing: Placing::Tab,
            project,
            beside,
            opens,
        };
        assert_eq!(
            sidebar.chose(MenuId::of(1), tigerstyle(), moment(160_000)),
            open
        );
    }

    #[test]
    fn the_menu_starts_agents_in_the_view_s_harness_or_else_the_one_picked_last() {
        let scratch = tempfile::tempdir().unwrap();
        let file = scratch.path().join("agent");
        let mut sidebar = two_sessions();
        sidebar.edit(|state| {
            state.agent = Kept::within(file.clone()).0;
            if let Some(host) = &mut state.host {
                host.agents[0].harness = Some(Harness::Pi.into());
            }
        });
        sidebar.focus(Keys::Sidebar, test_wall());
        step_onto_its_first_view(&mut sidebar);
        let started = |session: &str, beside, harness, spelled| {
            let command = [harness, spelled].map(str::to_owned).to_vec();
            let opens = Opens::Command(Argv::parse(command).unwrap());
            let id = if session == "older" { 10 } else { 20 };
            let (project, beside) = (listed(session, id).project(), view_key(id, beside));
            Asked::Open {
                asking: Held::Open,
                on: Machine::Local,
                placing: Placing::Tab,
                project,
                beside,
                opens,
            }
        };
        type_in(&mut sidebar, " c");
        let pi = started("older", 1, "pi", "/skill:tigerstyle");
        assert_eq!(sidebar.key(&char('t'), moment(160_000)), pi);

        sidebar.focus(Keys::Terminal, test_wall());
        sidebar.focus(Keys::Sidebar, test_wall());
        sidebar.end(true);
        type_in(&mut sidebar, " c");
        let claude = started("newer", 1, "claude", "/tigerstyle");
        assert_eq!(sidebar.key(&char('t'), moment(160_000)), claude);

        sidebar.focus(Keys::Terminal, test_wall());
        sidebar.focus(Keys::Sidebar, test_wall());
        type_in(&mut sidebar, " c");
        let tab = KeyEvent::from(KeyCode::Tab);
        assert_eq!(sidebar.key(&tab, moment(160_000)), Asked::Nothing);
        assert_eq!(std::fs::read_to_string(&file).unwrap(), "pi\n");
        let pi = started("newer", 1, "pi", "/skill:tigerstyle");
        assert_eq!(sidebar.key(&char('t'), moment(160_000)), pi);
        sidebar.focus(Keys::Terminal, test_wall());
        sidebar.focus(Keys::Sidebar, test_wall());
        type_in(&mut sidebar, " c");
        let pi = started("newer", 1, "pi", "/skill:tigerstyle");
        assert_eq!(sidebar.key(&char('t'), moment(160_000)), pi);
    }

    #[test]
    fn a_key_of_the_menu_opens_it_for_the_highlighted_row() {
        let mut sidebar = own_two_sessions();
        sidebar.focus(Keys::Sidebar, test_wall());
        step_onto_its_first_view(&mut sidebar);
        type_in(&mut sidebar, " w");
        let (lines, _) = seen_at(&mut sidebar, true, 32, 18, moment(160_000));
        assert_eq!(
            lines[9..],
            [
                "─ Worktree ──────── lune/main ─",
                " s  Switch",
                " n  New…",
                " i  New in…",
                " o  Open unopened",
                " l  From link…",
                " r  Rename…",
                " d  Close",
                " <BS> - Back, <ESC> - Close",
            ]
        );
        let (project, branch) = (ProjectId::of(1).unwrap(), Branch::parse("feat").unwrap());
        let made = Asked::NewWorktree {
            on: Machine::Local,
            project,
            branch,
        };
        assert_eq!(branched(&mut sidebar, "feat"), made);
        assert!(sidebar.open().is_none());

        sidebar.light(Spot::Local(own_view_of("young", 2, 1)));
        type_in(&mut sidebar, " w");
        let (project, branch) = (ProjectId::of(2).unwrap(), Branch::parse("fix").unwrap());
        let made = Asked::NewWorktree {
            on: Machine::Local,
            project,
            branch,
        };
        assert_eq!(branched(&mut sidebar, "fix"), made);
        sidebar.focus(Keys::Terminal, test_wall());
        assert!(sidebar.open().is_none());
    }

    #[test]
    fn an_empty_project_is_closed_by_its_id() {
        let mut sidebar = fresh();
        let own = own_session("own", 1, Vec::new());
        let sessions = vec![own_session("here", 2, Vec::new()), own];
        sidebar.hear(host(sessions, Vec::new()));
        sidebar.focus(Keys::Sidebar, test_wall());
        let remove = |sidebar: &mut Sidebar| {
            let own = Listed::new_project("own", 1);
            sidebar.light(Spot::Local(Place::Session(own)));
            type_in(sidebar, " p");
            assert_eq!(
                sidebar.key(&char('d'), moment(160_000)),
                Asked::Nothing,
                "it asks first"
            );
            sidebar.key(&char('d'), moment(160_000))
        };
        let closed = |ticket| close_here(project_closed("own", 1, &[], &[]), ticket);
        assert_eq!(remove(&mut sidebar), closed(1));
        sidebar.sit(seat_in(2, None), test_wall());
        assert_eq!(remove(&mut sidebar), closed(2));
    }

    #[test]
    fn an_own_client_is_where_its_server_says_and_space_p_d_closes_its_project() {
        let mut sidebar = fresh();
        let views = || vec![view(1, 0, "/w/lune/main", "fish")];
        let sessions = vec![
            own_session("twin", 1, views()),
            own_session("newest", 2, Vec::new()),
        ];
        sidebar.hear(host(sessions, Vec::new()));
        sidebar.sit(seat_in(1, None), test_wall());
        assert_eq!(sidebar.here_place(), None);
        sidebar.sit(seat_in(1, Some(1)), test_wall());
        let twin = Listed::new_project("twin", 1);
        assert_eq!(sidebar.here_place(), Some(view_place("twin", 1, 0, 1)));
        sidebar.focus(Keys::Sidebar, test_wall());
        sidebar.light(Spot::Local(Place::Session(twin)));
        type_in(&mut sidebar, " p");
        assert_eq!(
            sidebar.key(&char('d'), moment(160_000)),
            Asked::Nothing,
            "it asks first"
        );
        let closed = project_closed("twin", 1, &[1000], &[view_id_in(1, 1).get()]);
        assert_eq!(
            sidebar.key(&char('d'), moment(160_000)),
            close_here(closed, 1)
        );
    }

    #[test]
    fn lune_unseated_sits_in_no_project_and_its_space_t_d_closes_the_view() {
        let mut sidebar = fresh();
        let views = || vec![view(1, 0, "/w/lune/main", "fish")];
        let sessions = vec![
            own_session("twin", 1, views()),
            own_session("newest", 2, Vec::new()),
        ];
        sidebar.hear(host(sessions, Vec::new()));
        sidebar.sit(seat_in(1, Some(1)), test_wall());
        sidebar.unseat(test_wall());
        assert_eq!(sidebar.seated_in(), None);
        let view = view_key(1, 1);
        sidebar.light(Spot::Local(view_of("twin", 1, 1)));
        sidebar.focus(Keys::Sidebar, test_wall());
        type_in(&mut sidebar, " t");
        let act = Act::View(view);
        assert_eq!(sidebar.key(&char('d'), moment(160_000)), close_here(act, 1));
    }

    fn check_out_pull(sidebar: &mut Sidebar, dir: &str, number: u32) {
        sidebar.edit(|state| {
            let Some(host) = &mut state.host else {
                panic!("the sidebar has heard of no host");
            };
            let url = format!("https://github.com/lorenzolfm/lune/pull/{number}");
            let pull = Some((open_pull_state(false), url.as_str()));
            checked_out(&mut Vec::new(), &mut host.pull_requests, dir, "feat", pull);
        });
    }

    #[test]
    fn a_pull_request_s_link_pasted_goes_to_its_worktree_when_one_is_present() {
        let mut sidebar = own_two_sessions();
        sit(&mut sidebar, &own_view_of("older", 1, 1));
        check_out_pull(&mut sidebar, "/w/b", 5);
        sidebar.focus(Keys::Sidebar, test_wall());
        let young = WorktreePlace {
            project: project_row("young", 2),
            worktree: tab_of(2, 0),
        };
        let there = Asked::Go {
            on: Machine::Local,
            place: Place::Worktree(young),
        };
        assert_eq!(
            sidebar.paste("https://github.com/lorenzolfm/lune/pull/5\n", test_wall()),
            there
        );
        assert!(sidebar.open().is_none());

        let link = Link::parse("https://github.com/lorenzolfm/lune/pull/5").unwrap();
        let worked = sidebar.worked(&Machine::Local).unwrap();
        let carries = |it: &&Worked| it.works.pull.as_ref().is_some_and(|it| it.is(&link));
        let worked = worked.iter().filter(carries);
        let sessions: Vec<&Listed> = worked.map(|it| it.place.listed()).collect();
        assert_eq!(sessions, [&own_listed("young", 2)]);

        sidebar.key(&char(' '), moment(160_000));
        assert!(sidebar.open().is_some());
        assert_eq!(
            sidebar.paste("https://github.com/lorenzolfm/lune/pull/5", test_wall()),
            there
        );
        assert!(sidebar.open().is_none());

        let as_an_issue = "https://github.com/lorenzolfm/lune/issues/5";
        assert_eq!(
            sidebar.paste(as_an_issue, test_wall()),
            there,
            "GitHub numbers issues and pulls as one"
        );
        let elsewhere = ["lorenzolfm/lune/pull/6", "lorenzolfm/zed/pull/5"];
        for elsewhere in elsewhere.map(|it| format!("https://github.com/{it}")) {
            assert_eq!(
                sidebar.paste(&elsewhere, test_wall()),
                Asked::Nothing,
                "{elsewhere}"
            );
            assert!(sidebar.open().is_some(), "{elsewhere}");
            let menu = sidebar.modes.last_menu().expect("a menu was opened");
            let _ = sidebar.edit_if(|state| state.drop_menu(menu));
        }
    }

    #[test]
    fn a_pull_request_s_link_pasted_opens_the_menu_when_two_worktrees_have_it() {
        let link = "https://github.com/lorenzolfm/lune/pull/5";
        let mut sidebar = own_two_sessions();
        sit(&mut sidebar, &own_view_of("older", 1, 1));
        check_out_pull(&mut sidebar, "/w/b", 5);
        check_out_pull(&mut sidebar, "/w/c", 5);
        sidebar.focus(Keys::Sidebar, test_wall());
        assert_eq!(sidebar.paste(link, test_wall()), Asked::Nothing);
        assert!(sidebar.open().is_some());
    }

    #[test]
    fn a_pull_request_s_link_pasted_opens_the_menu_for_it() {
        let mut sidebar = own_two_sessions();
        sit(&mut sidebar, &own_view_of("older", 1, 1));
        check_out_pull(&mut sidebar, "/w/b", 7);
        sidebar.focus(Keys::Sidebar, test_wall());
        assert_eq!(sidebar.paste("ls -la", test_wall()), Asked::Nothing);
        assert!(sidebar.open().is_none());
        assert_eq!(
            sidebar.paste("https://github.com/lorenzolfm/lune/pull/5\n", test_wall()),
            Asked::Nothing
        );
        let lines = screen(&mut sidebar, true, 32, 17);
        assert_eq!(
            lines[11..],
            [
                "─ !5 ──────── lorenzolfm/lune ─",
                " r  Review",
                " s  Ship",
                " w  Worktree",
                " \u{ec82} claude  <TAB> another agent",
                " <ESC> - Close",
            ]
        );
        let link = Link::parse("https://github.com/lorenzolfm/lune/pull/5").unwrap();
        let on_b = Link::parse("https://github.com/lorenzolfm/lune/pull/7").unwrap();
        let worked = |place, dir: &str, pull, here| Worked {
            place,
            works: links::Worked {
                dir: directory(dir),
                pull,
                here,
            },
        };
        let worked = vec![
            worked(terminal_place("older", 1, 0, 1), "/w/lune/main", None, true),
            worked(terminal_place("older", 1, 1, 2), "/w/c", None, true),
            worked(terminal_place("young", 2, 0, 1), "/w/b", Some(on_b), false),
        ];
        let work = Work::Link(link.clone());
        let wanted = Wanted::AsItIs;
        let on = Machine::Local;
        let others = Vec::new();
        let pull = Asked::Pull {
            menu: MenuId::of(1),
            on,
            work,
            wanted,
            worked,
            others,
        };
        assert_eq!(making_then(sidebar.key(&char('w'), moment(160_000))), pull);

        let at = At::Unopened;
        let work = Readied::Link(link);
        let folder = directory("/w/n/feat");
        let ready = Ready {
            at,
            folder,
            branch: None,
            moved_off: false,
            head_sha: None,
            work,
        };
        let asked = Asked::Make {
            menu: MenuId::of(1),
            on: Machine::Local,
            cwd: directory("/w/n/feat"),
            name: "!5".to_owned(),
            agent: None,
        };
        assert_eq!(
            sidebar.pulled(
                MenuId::of(1),
                Ok(Found {
                    on: Machine::Local,
                    ready
                }),
                Room::Free,
            ),
            asked
        );
        assert_eq!(sidebar.finish_making(MenuId::of(1)), Some("!5".to_owned()));
        assert!(sidebar.open().is_none());
        assert_eq!(sidebar.finish_making(MenuId::of(1)), None);
        sidebar.focus(Keys::Terminal, test_wall());
        assert!(sidebar.modes.working_is_empty());
        assert!(sidebar.making.is_empty());
    }

    #[test]
    fn what_a_key_of_a_pasted_link_started_goes_on_behind_its_row() {
        let page = "https://github.com/lorenzolfm/lune/pull/5";
        let link = || Link::parse(page).unwrap();
        let number = MenuId::of(1);
        let pulling = |key: char| {
            let mut sidebar = own_two_sessions();
            sidebar.focus(Keys::Sidebar, test_wall());
            assert_eq!(sidebar.paste(page, test_wall()), Asked::Nothing);
            let Asked::Pull { .. } = making_then(sidebar.key(&char(key), moment(160_000))) else {
                panic!("no job for the key");
            };
            assert!(sidebar.shown_making(Some(number)), "lune shows the making");
            assert!(sidebar.open().is_none(), "no menu waits open");
            assert!(sidebar.making.contains_key(&number));
            sidebar
        };
        let ready = |at| Ready {
            at,
            folder: directory("/w/lune/feat"),
            branch: None,
            moved_off: false,
            head_sha: None,
            work: Readied::Link(link()),
        };
        let found = |at| Found {
            on: Machine::Local,
            ready: ready(at),
        };

        let mut sidebar = pulling('r');
        sidebar.focus(Keys::Terminal, test_wall());
        let lines = screen(&mut sidebar, false, 32, 17);
        assert!(
            lines.iter().any(|line| line.contains("!5 · being made")),
            "{lines:?}"
        );
        let made = |asked: &Asked| {
            matches!(
                asked,
                Asked::MakeAndStartFlow {
                    menu,
                    start: FlowStart::Review { .. },
                    ..
                } if *menu == number
            )
        };
        let asked = sidebar.pulled(number, Ok(found(At::Unopened)), Room::Free);
        assert!(made(&asked), "{asked:?}");
        assert_eq!(sidebar.finish_making(number), Some("!5".to_owned()));
        assert!(sidebar.modes.working_is_empty());
        assert!(sidebar.making.is_empty());

        let there = || At::There(terminal_place("older", 1, 0, 4));
        let mut sidebar = pulling('w');
        let asked = sidebar.pulled(number, Ok(found(there())), Room::Free);
        assert!(
            matches!(asked, Asked::Go { .. }),
            "its view goes there: {asked:?}"
        );
        assert!(sidebar.making(number).is_none());

        let mut sidebar = pulling('w');
        assert!(sidebar.shown_making(None));
        assert_eq!(
            sidebar.pulled(number, Ok(found(there())), Room::Free),
            Asked::Nothing
        );
        assert_eq!(
            sidebar.notices.newest(),
            Some("menu: older:4 has it; nobody went")
        );
    }

    #[test]
    fn esc_closes_a_menu_that_waits_and_what_it_started_goes_on() {
        let mut sidebar = fresh();
        let shell = in_shell(1, ended("cargo test", Some(101), 3000));
        sidebar.hear(host(vec![own_session("s", 1, vec![shell])], Vec::new()));
        sidebar.focus(Keys::Sidebar, test_wall());
        type_in(&mut sidebar, "G c");
        let Asked::Printed { menu: number, .. } = sidebar.key(&char('f'), moment(160_000)) else {
            panic!("no job for the key");
        };
        assert_eq!(
            sidebar.key(&KeyEvent::from(KeyCode::Esc), moment(161_000)),
            Asked::Nothing
        );
        assert!(sidebar.open().is_none());
        assert!(sidebar.modes.working_contains(number));
        let mut sidebar = two_sessions();
        sidebar.focus(Keys::Sidebar, test_wall());
        type_in(&mut sidebar, " ");
        assert!(sidebar.open().is_some());
        sidebar.key(&KeyEvent::from(KeyCode::Esc), moment(161_000));
        assert!(sidebar.open().is_none());
        assert!(sidebar.modes.working_is_empty());
    }

    #[test]
    fn a_link_pasted_again_while_its_worktree_goes_on_makes_nothing_of_its_own() {
        let page = "https://github.com/lorenzolfm/lune/pull/5";
        let mut sidebar = two_sessions();
        sidebar.focus(Keys::Sidebar, test_wall());
        assert_eq!(sidebar.paste(page, test_wall()), Asked::Nothing);
        let Asked::Pull { menu: number, .. } =
            making_then(sidebar.key(&char('w'), moment(160_000)))
        else {
            panic!("no job for the key");
        };
        assert!(sidebar.making.contains_key(&number));
        assert_eq!(
            sidebar.paste(page, test_wall()),
            Asked::ShowMaking {
                menu: number,
                focus: MakingFocus::TakeRight,
            }
        );
        assert!(sidebar.open().is_none());
        assert_eq!(sidebar.notices.newest(), Some("!5 is on its way"));
        sidebar.dismiss_every_notice();
        sidebar.focus(Keys::Terminal, test_wall());
        assert_eq!(
            sidebar.paste(page, test_wall()),
            Asked::ShowMaking {
                menu: number,
                focus: MakingFocus::TakeRight,
            }
        );
        assert!(sidebar.open().is_none());
        assert_eq!(sidebar.notices.newest(), Some("!5 is on its way"));
        assert_eq!(
            sidebar.paste("https://github.com/lorenzolfm/lune/issues/6", test_wall()),
            Asked::Nothing
        );
        assert!(sidebar.open().is_some());
    }

    #[test]
    fn a_link_pasted_again_before_a_key_opens_its_menu_again() {
        let page = "https://github.com/lorenzolfm/lune/pull/5";
        let mut sidebar = two_sessions();
        sidebar.focus(Keys::Sidebar, test_wall());
        assert_eq!(sidebar.paste(page, test_wall()), Asked::Nothing);
        assert_eq!(sidebar.paste(page, test_wall()), Asked::Nothing);
        assert_eq!(sidebar.open().map(Menu::number), Some(MenuId::of(2)));
        assert_eq!(sidebar.notices.newest(), None);
        assert!(sidebar.modes.working_is_empty());
        assert!(sidebar.making.is_empty());
    }

    #[test]
    fn a_pull_picked_in_the_palette_asks_as_its_key_in_the_pasted_menu_does() {
        let page = "https://github.com/lorenzolfm/lune/pull/5";
        let mut pasted = own_two_sessions();
        pasted.focus(Keys::Sidebar, test_wall());
        assert_eq!(pasted.paste(page, test_wall()), Asked::Nothing);
        let keyed = pasted.key(&char('r'), moment(160_000));
        let Asked::Making { menu, then } = &keyed else {
            panic!("the pull makes a worktree: {keyed:?}");
        };
        assert!(matches!(then, MakingFirst::Pull(_)), "{then:?}");
        let mut picked = own_two_sessions();
        picked.focus(Keys::Sidebar, test_wall());
        let context = picked.row_context();
        let work = Work::parse(page, None).expect("a pull request's link");
        let harness = FlowHarness::of(picked.kept_harness()).unwrap();
        let pull = |sidebar: &mut Sidebar| {
            sidebar.pull_in_menu(context.clone(), work.clone(), Pulls::review(harness, None))
        };
        assert_eq!(pull(&mut picked), keyed);
        assert_eq!(
            pull(&mut picked),
            Asked::ShowMaking {
                menu: *menu,
                focus: MakingFocus::TakeRight,
            }
        );
        assert_eq!(picked.notices.newest(), Some("!5 is on its way"));
    }

    #[test]
    fn a_resolved_issue_pull_is_deduplicated_against_an_in_flight_url_pull() {
        let issue_url = "https://github.com/lorenzolfm/lune/issues/892";
        let link = Link::parse(issue_url).expect("issue link");
        let work = Work::Link(link.clone());
        let mut sidebar = own_two_sessions();
        sidebar.focus(Keys::Sidebar, test_wall());
        let context = sidebar.row_context();
        let harness = sidebar.kept_harness();
        let first = sidebar.pull_in_menu(context.clone(), work, Pulls::Agent(harness));
        let Asked::Making { menu: first, .. } = first else {
            panic!("expected Making, got {first:?}");
        };
        assert!(
            sidebar.open().is_none(),
            "no menu stays open over the making"
        );

        let dir = directory("/w/lune/main");
        let number = github::IssueNumber::of(892).unwrap();
        let second = sidebar.chained(
            Done::Pull {
                on: Machine::Local,
                target: PullTarget::Issue { dir, number },
                pulls: Pulls::Agent(harness),
            },
            Origin::Sidebar,
        );
        let Asked::Making { menu, then } = second else {
            panic!("expected Making, got {second:?}");
        };
        assert!(matches!(then, MakingFirst::ResolveIssue { .. }), "{then:?}");
        assert!(sidebar.shown_making(Some(menu)), "lune shows the making");
        assert_eq!(
            sidebar.issue_resolved(menu, Ok(link)),
            Asked::ShowMaking {
                menu: first,
                focus: MakingFocus::TakeRight,
            },
            "the second goes to the first's view"
        );
        assert_eq!(sidebar.notices.newest(), Some("#892 is on its way"));
        assert!(sidebar.making(menu).is_none());
        assert!(sidebar.open().is_none());
    }

    #[test]
    fn a_tucked_resolved_issue_on_an_unreachable_remote_notices_without_panicking() {
        let issue_url = "https://github.com/lorenzolfm/lune/issues/892";
        let link = Link::parse(issue_url).expect("issue link");
        let vps = Machine::Remote("me@vps".parse().unwrap());
        let mut sidebar = own_two_sessions();
        sidebar.focus(Keys::Sidebar, test_wall());
        let harness = sidebar.kept_harness();
        let dir = directory("/w/lune/main");
        let number = github::IssueNumber::of(892).unwrap();
        let started = sidebar.chained(
            Done::Pull {
                on: vps,
                target: PullTarget::Issue { dir, number },
                pulls: Pulls::Agent(harness),
            },
            Origin::Sidebar,
        );
        let Asked::Making { menu, .. } = started else {
            panic!("expected Making, got {started:?}");
        };
        assert!(
            sidebar.working_on(),
            "the issue is resolved behind its view"
        );
        assert_eq!(sidebar.making_here(), None, "lune shows another view");

        assert_eq!(sidebar.issue_resolved(menu, Ok(link)), Asked::Nothing);
        assert!(
            sidebar
                .notices
                .newest()
                .is_some_and(|note| note.contains("me@vps")),
            "unreachable remote error is surfaced as notice: {:?}",
            sidebar.notices.newest()
        );
        assert!(
            !sidebar.working_on(),
            "failed tucked issue resolution leaves no dangling work"
        );
        assert!(sidebar.making(menu).is_none(), "nor a row of it");
    }

    #[test]
    fn a_flow_started_in_the_menu_runs_on_the_agent_picked_or_says_why_it_runs_none() {
        let start = |picked: agents::Harness, keys: &str, last: KeyEvent| {
            let mut sidebar = own_two_sessions();
            sidebar.edit(|state| state.agent.keep(picked)).unwrap();
            sidebar.focus(Keys::Sidebar, test_wall());
            sidebar.light(Spot::Local(own_view_of("young", 2, 1)));
            type_in(&mut sidebar, keys);
            let asked = sidebar.key(&last, moment(160_000));
            (sidebar, asked)
        };
        let enter = KeyEvent::from(KeyCode::Enter);
        for (keys, last, prompt) in [(" s", char('a'), None), (" spdo it", enter, Some("do it"))] {
            let (sidebar, asked) = start(agents::Harness::Pi, keys, last);
            let Asked::StartFlow {
                harness,
                start: FlowStart::Ship { prompt: asks, .. },
                ..
            } = asked
            else {
                panic!("{keys} starts a ship: {asked:?}");
            };
            assert_eq!(harness, FlowHarness::Pi, "{keys}");
            assert_eq!(asks.as_deref(), prompt, "{keys}");
            assert_eq!(sidebar.notices.newest(), None, "{keys}");
        }
        let unrun = FlowHarness::of(agents::Harness::Codex).unwrap_err();
        let (sidebar, asked) = start(agents::Harness::Codex, " s", char('a'));
        assert_eq!(asked, Asked::Nothing);
        assert_eq!(
            sidebar.notices.newest(),
            Some(format!("ship: {unrun}").as_str())
        );

        let (mut sidebar, asked) = start(agents::Harness::Codex, " spdo it", enter);
        assert_eq!(asked, Asked::Nothing);
        let shown = screen(&mut sidebar, true, 40, 20).join(" ");
        assert!(shown.contains("Codex"), "{shown}");
        assert_eq!(
            sidebar.key(&KeyEvent::from(KeyCode::Tab), moment(160_000)),
            Asked::Nothing
        );
        let Asked::StartFlow {
            harness,
            start: FlowStart::Ship { prompt, .. },
            ..
        } = sidebar.key(&enter, moment(160_000))
        else {
            panic!("Tab inside the ship prompt switches harness and runs");
        };
        assert_eq!(harness, FlowHarness::ClaudeCode);
        assert_eq!(prompt.as_deref(), Some("do it"));
    }

    #[test]
    fn every_paused_flow_toasts_why_once_and_its_row_keeps_only_its_state() {
        let label = |text: &str| FlowLabel::parse("label", text).unwrap();
        let paused = |reason: PauseReason, detail: &str, controls: Vec<FlowControl>| FlowRow {
            flow_name: label("default"),
            mode: lune_domain::flows::FlowMode::Unattended,
            step: StepAt::of(1, 4).unwrap(),
            stage_label: label("implement"),
            stage_skills: None,
            badge: reason.label().to_owned(),
            status: FlowStatus::Paused {
                reason,
                taken_over: false,
                notice_dismissed: false,
            },
            detail: Some(detail.to_owned()),
            active_view: None,
            resume_session: None,
            controls,
            step_limits: None,
        };
        let mut sidebar = own_two_sessions();
        sidebar.edit(|state| {
            for shelf in &mut state.shelves {
                for known in shelf.projects_mut() {
                    let name = known.project.listed().name().as_str().to_owned();
                    if let Some(worktree) = known.worktrees_mut().first_mut() {
                        worktree.flow = Some(Box::new(if name == "older" {
                            paused(
                                PauseReason::NoPullRequest,
                                "implement ended without opening a pull request; take over",
                                vec![
                                    FlowControl::TakeOver,
                                    FlowControl::Resume,
                                    FlowControl::DismissNotice,
                                    FlowControl::Abort,
                                ],
                            )
                        } else {
                            paused(
                                PauseReason::PullRequestBlocked,
                                "GitHub blocks the merge; resume once it is met",
                                vec![
                                    FlowControl::Resume,
                                    FlowControl::DismissNotice,
                                    FlowControl::Abort,
                                ],
                            )
                        }));
                    }
                }
            }
        });
        let no_pull = "no pull request: implement ended without opening a pull request; take over";
        let blocked = "pull request blocked: GitHub blocks the merge; resume once it is met";
        let warned = |sidebar: &Sidebar| {
            let toasts = toasted(sidebar);
            assert!(
                toasts.iter().all(|(level, _)| *level == Level::Warn),
                "{toasts:?}"
            );
            let mut said: Vec<String> = toasts.into_iter().map(|(_, said)| said).collect();
            said.sort();
            said
        };
        let told = warned(&sidebar);
        assert_eq!(told.len(), 2, "unselected, unfocused flows still say why");
        assert!(told.iter().any(|said| said.ends_with(no_pull)), "{told:?}");
        assert!(told.iter().any(|said| said.ends_with(blocked)), "{told:?}");
        let logged = sidebar.notices().log().len();
        sidebar.focus(Keys::Sidebar, test_wall());
        sidebar.light(Spot::Local(own_view_of("older", 1, 1)));
        assert_eq!(
            (warned(&sidebar), sidebar.notices().log().len()),
            (told.clone(), logged),
            "lighting a flow tells nothing again"
        );
        let drawn = drawn_whole(&mut sidebar, 120, 30);
        assert!(
            !drawn.contains("take over") && !drawn.contains("GitHub blocks"),
            "{drawn}"
        );

        sidebar.edit(|state| {
            for shelf in &mut state.shelves {
                for known in shelf.projects_mut() {
                    if known.project.listed().name().as_str() == "older"
                        && let Some(worktree) = known.worktrees_mut().first_mut()
                        && let Some(flow) = worktree.flow.as_deref_mut()
                    {
                        flow.status = FlowStatus::Paused {
                            reason: PauseReason::NoPullRequest,
                            taken_over: false,
                            notice_dismissed: true,
                        };
                        flow.controls
                            .retain(|control| *control != FlowControl::DismissNotice);
                    }
                }
            }
        });
        assert_eq!(
            (warned(&sidebar), sidebar.notices().log().len()),
            (told, logged),
            "a dismissed notice tells nothing new"
        );
        sidebar.edit(|state| {
            for shelf in &mut state.shelves {
                for known in shelf.projects_mut() {
                    if known.project.listed().name().as_str() == "older"
                        && let Some(worktree) = known.worktrees_mut().first_mut()
                        && let Some(flow) = worktree.flow.as_deref_mut()
                    {
                        flow.status = FlowStatus::ConfirmMerge;
                        flow.badge = "confirm merge".to_owned();
                        flow.detail = Some("checks passed".to_owned());
                    }
                }
            }
        });
        let newest = toasted(&sidebar).into_iter().next();
        let (level, said) = newest.expect("a flow waiting to merge says so");
        assert_eq!(level, Level::Info);
        assert!(said.ends_with("confirm merge: checks passed"), "{said}");
        let quiet = FlowRow {
            status: FlowStatus::Paused {
                reason: PauseReason::NoPullRequest,
                taken_over: false,
                notice_dismissed: true,
            },
            ..paused(PauseReason::NoPullRequest, "dismissed", Vec::new())
        };
        let line = flow_line(false, &quiet, 40);
        assert_eq!(line.spans[2].style.fg, Some(moonlight::MUTE));
        assert!(!line.spans[2].style.add_modifier.contains(Modifier::BOLD));
    }

    #[test]
    fn taken_over_flow_shows_step_and_skill_in_sidebar_and_status_bar() {
        use lune_domain::flows::{ReviewSkills, SkillName};

        let label = |text: &str| FlowLabel::parse("label", text).unwrap();
        let single_skill =
            ReviewSkills::single(SkillName::parse("make-illegal-states-unrepresentable").unwrap());
        let taken = FlowRow {
            flow_name: label("default"),
            mode: FlowMode::Unattended,
            step: StepAt::of(3, 5).unwrap(),
            stage_label: label("illegal-states"),
            stage_skills: Some(single_skill.clone()),
            badge: "paused".to_owned(),
            status: FlowStatus::Paused {
                reason: PauseReason::UserPaused,
                taken_over: true,
                notice_dismissed: false,
            },
            detail: Some(
                "you took over at step 3/5 illegal-states \
                 (skill make-illegal-states-unrepresentable); resume when ready"
                    .to_owned(),
            ),
            active_view: None,
            resume_session: None,
            controls: vec![FlowControl::Resume, FlowControl::Abort],
            step_limits: None,
        };
        assert_eq!(
            flow_line_text(&taken),
            "3/5 illegal-states · skill make-illegal-states-unrepresentable"
        );
        let mut multi_skill = taken.clone();
        multi_skill.stage_skills = Some(
            ReviewSkills::parse(
                SkillName::parse("thermo-nuclear-review").unwrap(),
                vec![SkillName::parse("tigerstyle").unwrap()],
            )
            .unwrap(),
        );
        assert_eq!(
            flow_line_text(&multi_skill),
            "3/5 illegal-states · skills thermo-nuclear-review, tigerstyle"
        );
        let mut without_skill = taken.clone();
        without_skill.stage_skills = None;
        assert_eq!(flow_line_text(&without_skill), "3/5 illegal-states");
        let mut not_taken = taken.clone();
        not_taken.status = FlowStatus::Paused {
            reason: PauseReason::UserPaused,
            taken_over: false,
            notice_dismissed: false,
        };
        assert_eq!(flow_line_text(&not_taken), "paused");

        let mut sidebar = own_two_sessions();
        let mut target_wt = None;
        sidebar.edit(|state| {
            let wt = state.shelves[0].projects_mut()[0]
                .worktrees_mut()
                .first_mut()
                .unwrap();
            wt.flow = Some(Box::new(taken.clone()));
            target_wt = Some(wt.place.worktree);
        });
        let snapshot = sidebar.status_bar(
            &RightTarget::Worktree {
                on: Machine::Local,
                worktree: target_wt.unwrap(),
                focused: None,
            },
            None,
            None,
            statusbar::BarFocus::default(),
            test_wall(),
        );
        assert_eq!(
            snapshot.taken_over_flow,
            Some(statusbar::FlowInfo {
                step: StepAt::of(3, 5).unwrap(),
                stage_label: label("illegal-states"),
                stage_skills: Some(single_skill),
            })
        );
    }

    #[test]
    fn status_bar_reads_branch_git_pr_issue_and_agent_state_from_watch() {
        let wall = SystemTime::UNIX_EPOCH + Duration::from_secs(1_800_000_007);
        let since = wall - Duration::from_secs(90);
        let dir = "/w/work";
        let views = vec![view(1, 1, dir, "claude")];
        let mut waiting = agent("s", 1, Status::Waiting, Some("Finish status bar"));
        waiting.status_since = Some(since.into());
        let mut watched = host(vec![session("s", 10, views)], vec![waiting]);
        let checkout_status = GitStatus::Checkout {
            repository: None,
            head: Head::Branch {
                name: Said::new("feat/statusbar".to_owned()).unwrap(),
                upstream: Some(lune_protocol::git::Upstream {
                    ahead: 2,
                    behind: 1,
                }),
                changed: Changed::new(14, 5),
            },
            changes: Changes {
                modified: 1,
                ..Changes::default()
            },
            stashes: 0,
        };
        watched.git_statuses.push(checkout_status.to_api(dir));
        let pull = PullRequest {
            page: owner_s_page(334),
            state: State::Open {
                draft: false,
                checks: Some(lune_protocol::github::Checks {
                    passed: 3,
                    pending: 0,
                    failed: 0,
                }),
                mergeability: None,
            },
            stale: false,
        };
        watched.pull_requests.push(pull.to_api(dir));
        watched
            .issues
            .push(issue_of(1018, IssueState::Open, 2).to_api(dir));

        let mut sidebar = fresh();
        sidebar.hear(watched);
        let (worktree_id, view_id) = sidebar.state().shelves[0].projects()[0]
            .worktrees()
            .first()
            .map(|wt| (wt.place.worktree, wt.views[0].id()))
            .unwrap();
        let target = RightTarget::Worktree {
            on: Machine::Local,
            worktree: worktree_id,
            focused: Some(FocusedView::Terminal {
                id: view_id,
                key: None,
            }),
        };
        let snapshot =
            sidebar.status_bar(&target, None, None, statusbar::BarFocus::default(), wall);

        let wt = snapshot.worktree.as_ref().unwrap();
        assert_eq!(wt.branch.as_deref(), Some("feat/statusbar"));
        assert_eq!(wt.git_status, "!⇕");
        assert_eq!(wt.changed, Changed::new(14, 5));
        assert_eq!(
            wt.pull_request.as_ref().map(|pr| (pr.number, pr.verdict)),
            Some((github::PullNumber::of(334).unwrap(), Some(Verdict::Passing)))
        );
        let issue = wt.issue.as_ref().unwrap();
        assert_eq!(issue.label(), "#1018");
        assert_eq!(issue.colour(), moonlight::GREEN);
        assert_eq!(issue.others, github::Others::new(2).unwrap());
        assert_eq!(
            issue.link(),
            Link::parse("https://github.com/owner/repo/issues/1018").map(PageLink::GitHub)
        );

        let view = snapshot.view.as_ref().unwrap();
        assert_eq!(
            view.marked,
            Some(statusbar::ViewMarked {
                mark: LiveMark::Waiting,
                since: Some(since),
            })
        );
        assert_eq!(view.label, "Finish status bar");

        let area = Rect::new(0, 0, 140, 1);
        let mut buffer = Buffer::empty(area);
        let (spots, _) = statusbar::draw(&mut buffer, area, &snapshot, SpinnerFrame::REST, wall);
        let rendered: String = (0..area.width).map(|x| buffer[(x, 0)].symbol()).collect();
        assert!(
            rendered.contains("(feat/statusbar) !⇕ +14 -5 !334✓ #1018+2 › ● "),
            "{rendered}"
        );
        assert!(rendered.contains("Finish status bar 1m"), "{rendered}");
        let issue_col = u16::try_from(rendered[..rendered.find("#1018").unwrap()].width()).unwrap();
        assert_eq!(
            spots.at(Position::new(issue_col, 0)),
            Link::parse("https://github.com/owner/repo/issues/1018")
                .map(PageLink::GitHub)
                .as_ref()
        );
    }

    #[test]
    fn status_bar_reads_long_running_shell_mark_and_age_from_watch() {
        let wall_secs = 1_800_000_007i64;
        let wall = SystemTime::UNIX_EPOCH + Duration::from_secs(wall_secs as u64);
        let started_secs = wall_secs - 91;
        let shell_view = in_shell(1, going("cargo test", started_secs, Front::Working));
        let watched = host(vec![session("s", 10, vec![shell_view])], vec![]);

        let mut sidebar = fresh();
        sidebar.hear(watched);
        let (worktree_id, view_id) = sidebar.state().shelves[0].projects()[0]
            .worktrees()
            .first()
            .map(|wt| (wt.place.worktree, wt.views[0].id()))
            .unwrap();
        let target = RightTarget::Worktree {
            on: Machine::Local,
            worktree: worktree_id,
            focused: Some(FocusedView::Terminal {
                id: view_id,
                key: None,
            }),
        };
        let snapshot =
            sidebar.status_bar(&target, None, None, statusbar::BarFocus::default(), wall);

        let view = snapshot.view.as_ref().unwrap();
        let expected_since = SystemTime::UNIX_EPOCH
            + Duration::from_secs(started_secs as u64)
            + Duration::from_millis(999);
        assert_eq!(
            view.marked,
            Some(statusbar::ViewMarked {
                mark: LiveMark::Busy,
                since: Some(expected_since),
            })
        );
        assert_eq!(view.label, "cargo test");

        let area = Rect::new(0, 0, 120, 1);
        let mut buffer = Buffer::empty(area);
        let (_, cadence) = statusbar::draw(&mut buffer, area, &snapshot, SpinnerFrame::F2, wall);
        let rendered: String = (0..area.width).map(|x| buffer[(x, 0)].symbol()).collect();
        assert!(rendered.contains("⠹ "), "{rendered}");
        assert!(rendered.contains("cargo test 1m"), "{rendered}");
        assert_ne!(cadence, Cadence::default());
    }

    #[test]
    fn unreadable_agent_status_since_records_anomaly_and_omits_age() {
        let wall = SystemTime::UNIX_EPOCH + Duration::from_secs(1_800_000_007);
        let views = vec![view(1, 1, "/w/work", "claude")];
        let mut corrupt = agent("s", 1, Status::Busy, Some("Work"));
        corrupt.status_since = Some(prost_types::Timestamp {
            seconds: 100,
            nanos: 1_000_000_000,
        });
        assert!(parse_status_since(&corrupt).is_err());
        let watched = host(vec![session("s", 10, views)], vec![corrupt]);

        let mut sidebar = fresh();
        sidebar.hear(watched);
        let anomalies = format!("{:?}", sidebar.state().anomalies);
        assert!(
            anomalies.contains("local: agent status_since dropped: 1 unreadable"),
            "{anomalies}"
        );
        let (worktree_id, view_id) = sidebar.state().shelves[0].projects()[0]
            .worktrees()
            .first()
            .map(|wt| (wt.place.worktree, wt.views[0].id()))
            .unwrap();
        let target = RightTarget::Worktree {
            on: Machine::Local,
            worktree: worktree_id,
            focused: Some(FocusedView::Terminal {
                id: view_id,
                key: None,
            }),
        };
        let snapshot =
            sidebar.status_bar(&target, None, None, statusbar::BarFocus::default(), wall);
        assert_eq!(
            snapshot.view.as_ref().unwrap().marked,
            Some(statusbar::ViewMarked {
                mark: LiveMark::Busy,
                since: None,
            })
        );
    }

    #[test]
    fn a_menu_that_waits_goes_on_when_another_takes_its_place() {
        let waiting = || {
            let mut sidebar = own_two_sessions();
            sidebar.focus(Keys::Sidebar, test_wall());
            let asked = sidebar.paste("https://github.com/lorenzolfm/lune/pull/5", test_wall());
            assert_eq!(asked, Asked::Nothing);
            let Asked::Pull { .. } = making_then(sidebar.key(&char('w'), moment(160_000))) else {
                panic!("no job for the key");
            };
            sidebar
        };
        let mut sidebar = waiting();
        assert_eq!(
            sidebar.paste("https://github.com/lorenzolfm/lune/issues/6", test_wall()),
            Asked::Nothing
        );
        assert_eq!(sidebar.open().map(Menu::number), Some(MenuId::of(2)));
        assert!(sidebar.making.contains_key(&MenuId::of(1)));

        let mut sidebar = waiting();
        sit(&mut sidebar, &own_view_of("older", 1, 1));
        float_a_menu(&mut sidebar);
        assert_eq!(sidebar.open().map(Menu::number), Some(MenuId::of(2)));
        assert!(sidebar.making.contains_key(&MenuId::of(1)));
    }

    #[test]
    fn a_kept_menu_s_last_answer_leaves_the_open_menu_alone() {
        let mut sidebar = own_two_sessions();
        sidebar.focus(Keys::Sidebar, test_wall());
        assert_eq!(
            sidebar.paste("https://github.com/lorenzolfm/lune/pull/5", test_wall()),
            Asked::Nothing
        );
        let Asked::Pull { .. } = making_then(sidebar.key(&char('w'), moment(160_000))) else {
            panic!("no job for the key");
        };
        assert_eq!(sidebar.making_here(), None, "lune shows another view");
        let page = "https://github.com/lorenzolfm/lune/issues/6";
        assert_eq!(sidebar.paste(page, test_wall()), Asked::Nothing);
        assert_eq!(sidebar.open().map(Menu::number), Some(MenuId::of(2)));
        assert_eq!(
            sidebar.pulled(MenuId::of(1), Err("gh failed".to_owned()), Room::Free),
            Asked::Nothing
        );
        assert_eq!(
            sidebar.notices.newest(),
            Some("menu: lorenzolfm/lune!5: gh failed")
        );
        assert!(sidebar.modes.working_is_empty());
        assert!(sidebar.making(MenuId::of(1)).is_none());
        assert_eq!(sidebar.open().map(Menu::number), Some(MenuId::of(2)));
    }

    #[test]
    fn a_md_file_s_path_pasted_opens_the_menu_for_it() {
        let mut sidebar = two_sessions();
        sidebar.focus(Keys::Sidebar, test_wall());
        step_onto_its_first_view(&mut sidebar);
        for text in [
            "notes.txt",
            "two\nlines.md",
            "https://example.com/plan.md",
            "github.com/o/r/blob/main/README.md",
            ".md",
        ] {
            assert_eq!(sidebar.paste(text, test_wall()), Asked::Nothing);
            assert!(sidebar.open().is_none(), "{text:?}");
        }
        let context = sidebar.row_context();
        let on = context.machine().clone();
        let from = context.cwd().cloned();
        assert_eq!(
            sidebar.paste("  docs/plans/sync-rework.md\n", test_wall()),
            Asked::Nothing
        );
        let lines = screen(&mut sidebar, true, 39, 17);
        assert_eq!(
            lines[11..],
            [
                "─ sync-rework ─ plans/sync-rework.md ─",
                " t  Tackle",
                " s  Ship",
                " w  Worktree",
                " \u{ec82} claude  <TAB> another agent",
                " <ESC> - Close",
            ]
        );
        let Asked::Pull {
            on: asked_on, work, ..
        } = making_then(sidebar.key(&char('t'), moment(160_000)))
        else {
            panic!("no job for the key");
        };
        assert_eq!(asked_on, on);
        assert_eq!(Some(work), Work::parse("docs/plans/sync-rework.md", from));

        let mut sidebar = two_sessions();
        sidebar.focus(Keys::Sidebar, test_wall());
        sidebar.light(Spot::Local(Place::Session(listed("older", 10))));
        assert_eq!(sidebar.paste("/w/plan.md", test_wall()), Asked::Nothing);
        let Asked::Pull { work, .. } = making_then(sidebar.key(&char('w'), moment(160_000))) else {
            panic!("no job for the key");
        };
        assert_eq!(Some(work), Work::parse("/w/plan.md", None));
    }

    #[test]
    fn w_says_a_worktree_moved_off_its_branch_and_t_starts_no_agent_on_it() {
        let page = "https://github.com/lorenzolfm/lune/issues/5";
        let pressed = |key: char, branch: Option<&str>, moved_off: bool| {
            let mut sidebar = own_two_sessions();
            sidebar.focus(Keys::Sidebar, test_wall());
            assert_eq!(sidebar.paste(page, test_wall()), Asked::Nothing);
            let number = sidebar.open().expect("the menu").number();
            let Asked::Pull { wanted, .. } = making_then(sidebar.key(&char(key), moment(160_000)))
            else {
                panic!("no job for the key");
            };
            assert!(sidebar.shown_making(Some(number)), "lune shows the making");
            assert_eq!(wanted, Wanted::AsItIs);
            let at = At::Unopened;
            let (folder, work) = ("/w/lune/issue-5", Readied::Link(Link::parse(page).unwrap()));
            let branch = branch.and_then(|branch| Said::new(branch.to_owned()));
            let ready = Ready {
                at,
                folder: directory(folder),
                branch,
                moved_off,
                head_sha: None,
                work,
            };
            let asked = sidebar.pulled(
                number,
                Ok(Found {
                    on: Machine::Local,
                    ready,
                }),
                Room::Free,
            );
            (
                matches!(asked, Asked::Make { .. }),
                sidebar.notices.newest().map(str::to_owned),
            )
        };
        let on_dev_docs = "#5's worktree is on dev-docs, not issue-5";
        assert_eq!(
            pressed('w', Some("dev-docs"), true),
            (true, Some(on_dev_docs.to_owned()))
        );
        let on_none = "#5's worktree is on no branch, not issue-5";
        assert_eq!(pressed('w', None, true), (true, Some(on_none.to_owned())));
        assert_eq!(pressed('w', Some("issue-5"), false), (true, None));
        assert_eq!(pressed('w', None, false), (true, None));

        assert_eq!(pressed('t', Some("dev-docs"), true), (false, None));
        assert_eq!(pressed('t', Some("issue-5"), false), (true, None));
        assert_eq!(pressed('t', None, false), (true, None));
    }

    #[test]
    fn w_goes_on_from_a_menu_whose_t_refused_a_worktree_that_moved_off() {
        let page = "https://github.com/lorenzolfm/lune/issues/5";
        for floats in [false, true] {
            let mut sidebar = two_sessions();
            sidebar.focus(Keys::Sidebar, test_wall());
            if floats {
                sit(&mut sidebar, &view_of("older", 10, 1));
                float_a_menu(&mut sidebar);
            }
            assert_eq!(sidebar.paste(page, test_wall()), Asked::Nothing);
            let number = sidebar.open().expect("the menu").number();
            let Asked::Pull { .. } = making_then(sidebar.key(&char('t'), moment(160_000))) else {
                panic!("no job for the key");
            };
            assert!(sidebar.shown_making(Some(number)), "lune shows the making");
            let at = At::Unopened;
            let branch = Said::new("dev-docs".to_owned());
            let (folder, work) = ("/w/lune/issue-5", Readied::Link(Link::parse(page).unwrap()));
            let ready = Ready {
                at,
                folder: directory(folder),
                branch,
                moved_off: true,
                head_sha: None,
                work,
            };
            let asked = sidebar.pulled(
                number,
                Ok(Found {
                    on: Machine::Local,
                    ready,
                }),
                Room::Free,
            );
            assert_eq!(asked, Asked::Nothing);
            assert!(
                floating_menu(&sidebar).is_some(),
                "the menu floats over the view of what it made"
            );
            assert_eq!(sidebar.notices.newest(), None);
            let failed = unmade_why(&sidebar, number).expect("the view says no agent starts");
            assert!(
                failed.ends_with("so no agent starts there; w opens it"),
                "{failed}"
            );
            let Asked::Pull {
                wanted: Wanted::AsItIs,
                ..
            } = making_then(sidebar.key(&char('w'), moment(161_000)))
            else {
                panic!("no job for the key");
            };
            assert!(matches!(sidebar.making(number), Some(Shown::Going(_))));
        }
    }

    #[test]
    fn the_menu_on_an_agent_is_for_where_its_row_says_it_works() {
        let mut sidebar = fresh();
        let claude = view(1, 0, "/w/lune/main", "claude");
        let agents = vec![agent("s", 1, Status::Idle, None)];
        sidebar.hear(host(vec![session("s", 10, vec![claude])], agents));
        sidebar.focus(Keys::Sidebar, test_wall());
        type_in(&mut sidebar, "j");
        assert_eq!(lit_place(&sidebar), Some(view_of("s", 10, 1)));
        type_in(&mut sidebar, " t");
        let (lines, _) = seen_at(&mut sidebar, true, 32, 14, moment(160_000));
        assert_eq!(lines[5], "─ Terminal ──────── lune/main ─", "{lines:?}");
        let (project, beside) = (listed("s", 10).project(), view_key(10, 1));
        let opens = Opens::Shell;
        let view = Asked::Open {
            asking: Held::Open,
            on: Machine::Local,
            placing: Placing::Tab,
            project,
            beside,
            opens,
        };
        assert_eq!(sidebar.key(&char('t'), moment(160_000)), view);
    }

    #[test]
    fn the_menu_on_a_shell_s_row_starts_an_agent_on_its_last_command() {
        let mut sidebar = fresh();
        let failed = in_shell(1, ended("cargo test", Some(101), 3000));
        let busy = in_shell(2, going("make", 100, Front::Working));
        sidebar.hear(host(vec![session("s", 10, vec![failed, busy])], Vec::new()));
        sidebar.focus(Keys::Sidebar, test_wall());
        type_in(&mut sidebar, "j");
        assert_eq!(lit_place(&sidebar), Some(view_of("s", 10, 1)));
        type_in(&mut sidebar, " c");
        let at = SystemTime::UNIX_EPOCH + Duration::from_secs(130);
        let command = Said::new("cargo test".to_owned()).unwrap();
        let failed = menu::Ended {
            command,
            ending: Some(Ending::Exited(101)),
            at,
        };
        let (on, s) = (Machine::Local, listed("s", 10));
        let terminal = view_key(10, 1).key();
        let printed = Asked::Printed {
            menu: MenuId::of(1),
            on,
            session: s,
            terminal,
            ended: failed,
        };
        assert_eq!(sidebar.key(&char('f'), moment(160_000)), printed);
        let nothing = || Ok(Printed::Nothing);
        assert_eq!(sidebar.printed(MenuId::of(2), nothing()), Asked::Nothing);
        let prompt = "Fix this. In my shell, `cargo test` ended with exit status 101. It printed \
                      nothing.";
        let command = vec!["claude".to_owned(), "--".to_owned(), prompt.to_owned()];
        let opens = Opens::Command(Argv::parse(command).unwrap());
        let (project, beside) = (listed("s", 10).project(), view_key(10, 1));
        let open = Asked::Open {
            asking: Held::Open,
            on: Machine::Local,
            placing: Placing::Tab,
            project,
            beside,
            opens,
        };
        assert_eq!(sidebar.printed(MenuId::of(1), nothing()), open);
        assert!(sidebar.open().is_none());

        type_in(&mut sidebar, "j cf");
        assert!(sidebar.open().is_none());
        let why = "menu: terminal 2 runs `make` still, and what it prints is not over";
        assert_eq!(sidebar.notices.newest(), Some(why));

        type_in(&mut sidebar, " c");
        let shells = |busy: Doing| {
            let failed = in_shell(1, ended("cargo test", Some(101), 3000));
            host(
                vec![session("s", 10, vec![failed, in_shell(2, busy)])],
                Vec::new(),
            )
        };
        sidebar.hear(shells(ended("make", Some(2), 3000)));
        let command = Said::new("make".to_owned()).unwrap();
        let make = menu::Ended {
            command,
            ending: Some(Ending::Exited(2)),
            at,
        };
        let (on, s) = (Machine::Local, listed("s", 10));
        let terminal = view_key(10, 2).key();
        let printed = Asked::Printed {
            menu: MenuId::of(3),
            on,
            session: s,
            terminal,
            ended: make,
        };
        assert_eq!(sidebar.key(&char('f'), moment(160_000)), printed);
        sidebar.hear(shells(going("make", 200, Front::Working)));
        assert_eq!(sidebar.printed(MenuId::of(3), nothing()), Asked::Nothing);
        assert!(sidebar.open().is_none());
        let why = "menu: terminal 2's shell went on as lune read what `make` printed; ask again";
        assert_eq!(sidebar.notices.newest(), Some(why));
    }

    #[test]
    fn a_last_command_s_agent_opens_where_the_keys_left_the_menu() {
        let mut sidebar = fresh();
        let failed = in_shell(1, ended("cargo test", Some(101), 3000));
        sidebar.hear(host(vec![own_session("s", 1, vec![failed])], Vec::new()));
        sidebar.focus(Keys::Sidebar, test_wall());
        type_in(&mut sidebar, "G c");
        let asked = sidebar.key(&char('f'), moment(160_000));
        let project = own_listed("s", 1);
        let printed = matches!(&asked, Asked::Printed { session, .. } if *session == project);
        assert!(printed, "{asked:?}");
        let number = sidebar.open().expect("the menu").number();
        sidebar.focus(Keys::Terminal, test_wall());
        assert_eq!(sidebar.modes.working_len(), 1);
        let lines = screen(&mut sidebar, false, 40, 17);
        let notes: String = lines[14..].join(" ");
        assert!(
            notes.contains("⠋ Reading what `cargo test` printed…"),
            "{lines:?}"
        );
        let asked = sidebar.printed(number, Ok(Printed::Nothing));
        assert!(
            matches!(
                asked,
                Asked::Open {
                    asking: Held::Kept,
                    ..
                }
            ),
            "{asked:?}"
        );
        assert!(sidebar.modes.working_is_empty());
    }

    #[test]
    fn a_kept_menu_whose_next_ask_is_not_made_keeps_nothing() {
        let page = "https://github.com/lorenzolfm/lune/pull/5";
        let left = |at| {
            let mut sidebar = two_sessions();
            sidebar.focus(Keys::Sidebar, test_wall());
            assert_eq!(sidebar.paste(page, test_wall()), Asked::Nothing);
            let number = sidebar.open().expect("the menu").number();
            let Asked::Pull { .. } = making_then(sidebar.key(&char('w'), moment(160_000))) else {
                panic!("no job for the key");
            };
            sidebar.focus(Keys::Terminal, test_wall());
            let work = Readied::Link(Link::parse(page).unwrap());
            let folder = directory("/w/lune/feat");
            let ready = Ready {
                at,
                folder,
                branch: None,
                moved_off: false,
                head_sha: None,
                work,
            };
            let asked = sidebar.pulled(
                number,
                Ok(Found {
                    on: Machine::Local,
                    ready,
                }),
                Room::Free,
            );
            (sidebar, number, asked)
        };
        let (mut sidebar, number, asked) = left(At::Unopened);
        assert!(
            matches!(asked, Asked::Make { menu, .. } if menu == number),
            "{asked:?}"
        );
        assert_eq!(sidebar.finish_making(number), Some("!5".to_owned()));
        assert!(sidebar.modes.working_is_empty());
        assert!(sidebar.making.is_empty());
    }

    #[test]
    fn a_kept_menu_that_starts_no_agent_on_a_worktree_moved_off_says_so() {
        let page = "https://github.com/lorenzolfm/lune/issues/5";
        let mut sidebar = two_sessions();
        sidebar.focus(Keys::Sidebar, test_wall());
        assert_eq!(sidebar.paste(page, test_wall()), Asked::Nothing);
        let number = sidebar.open().expect("the menu").number();
        let Asked::Pull { .. } = making_then(sidebar.key(&char('t'), moment(160_000))) else {
            panic!("no job for the key");
        };
        sidebar.focus(Keys::Terminal, test_wall());
        assert_eq!(sidebar.making_here(), None, "lune shows another view");
        let at = At::Unopened;
        let branch = Said::new("dev-docs".to_owned());
        let (folder, work) = ("/w/lune/issue-5", Readied::Link(Link::parse(page).unwrap()));
        let ready = Ready {
            at,
            folder: directory(folder),
            branch,
            moved_off: true,
            head_sha: None,
            work,
        };
        let asked = sidebar.pulled(
            number,
            Ok(Found {
                on: Machine::Local,
                ready,
            }),
            Room::Free,
        );
        assert_eq!(asked, Asked::Nothing);
        assert!(sidebar.modes.working_is_empty());
        assert!(sidebar.making.is_empty());
        let notice = sidebar.notices.newest().unwrap_or_default();
        assert!(notice.starts_with("menu: /w/lune/issue-5 is "), "{notice}");
        let tail = "so no agent starts there; w opens it once #5 is pasted again";
        assert!(notice.ends_with(tail), "{notice}");
    }

    #[test]
    fn the_menu_floats_over_the_project_for_the_view_lune_is_on() {
        let mut sidebar = fresh();
        let mut host = host(
            vec![
                own_session("young", 2, vec![view(1, 0, "/w/b", "fish")]),
                own_session("older", 1, vec![view(1, 0, "/w/lune/main", "claude")]),
            ],
            vec![in_own(
                agent("older", 1, Status::Waiting, Some("fold")),
                1,
                1,
            )],
        );
        let head = Some(api::checkout::Head::Branch(api::Branch {
            name: "feat/menu".to_owned(),
            upstream: None,
            changed: None,
        }));
        let changes = Some(api::Changes::default());
        let checkout = api::Checkout {
            head,
            changes,
            stashes: 0,
            repository: None,
        };
        host.git_statuses = vec![api::GitStatus {
            dir: "/w/lune/main".to_owned(),
            stands: Some(api::git_status::Stands::Checkout(checkout)),
        }];
        sidebar.hear(host);
        sidebar.sit(seat_in(1, None), test_wall());
        float_a_menu(&mut sidebar);
        assert!(
            floating_menu(&sidebar).is_some_and(|menu| menu.context().view_row().is_none()
                && menu.context().worktree_row().is_some()),
            "floating menu falls back to worktree context when no view is focused"
        );
        sidebar.close_menu();
        sit(&mut sidebar, &own_view_of("older", 1, 1));

        sidebar.focus(Keys::Sidebar, test_wall());
        type_in(&mut sidebar, "hhjj");
        assert!(folded(&sidebar, "older"));
        assert_eq!(lit_place(&sidebar), Some(own_view_of("young", 2, 1)));
        let standing = |sidebar: &mut Sidebar| {
            let area = Rect::new(0, 0, 32, 14);
            let mut buffer = Buffer::empty(area);
            sidebar.place_rows(area);
            sidebar.draw_rows(&mut buffer, area, test_wall());
            let row = |y| (0..32).map(|x| buffer[(x, y)].symbol()).collect::<String>();
            (0..14).map(row).collect::<Vec<_>>()
        };
        sidebar.focus(Keys::Lent, test_wall());
        let lent = standing(&mut sidebar);
        sidebar.focus(Keys::Sidebar, test_wall());
        float_a_menu(&mut sidebar);
        assert_eq!(standing(&mut sidebar), lent);
        let view = floating_menu(&sidebar).and_then(|menu| menu.context().view_row().cloned());
        assert_eq!(
            view,
            Some(ViewRow {
                key: terminal_key(1, 1),
                ran: Ran::Unhooked,
                shelved: Some(ShelvedTerminal {
                    id: view_id_in(1, 1),
                    folder: Box::new(Folder {
                        dir: directory("/w/lune/main"),
                        branch: Said::new("feat/menu".to_owned()),
                        repository: None,
                        pull_request: None,
                        issue: None,
                    }),
                    has_agent: true,
                }),
            })
        );

        type_in(&mut sidebar, "w");
        let (project, branch) = (ProjectId::of(1).unwrap(), Branch::parse("feat").unwrap());
        let made = Asked::NewWorktree {
            on: Machine::Local,
            project,
            branch,
        };
        assert_eq!(branched(&mut sidebar, "feat"), made);
        assert!(sidebar.floating().is_none());
        sidebar.focus(Keys::Terminal, test_wall());

        float_a_menu(&mut sidebar);
        type_in(&mut sidebar, "r");
        let command = ["claude", "/thermo-nuclear-review"];
        let opens = Opens::Command(Argv::parse(command.map(str::to_owned).to_vec()).unwrap());
        let (project, beside) = (own_listed("older", 1).project(), view_key(1, 1));
        let view = Asked::Open {
            asking: Held::Open,
            on: Machine::Local,
            placing: Placing::Tab,
            project,
            beside,
            opens,
        };
        assert_eq!(sidebar.key(&char('t'), moment(160_000)), view);
        sidebar.focus(Keys::Terminal, test_wall());
        assert!(sidebar.open().is_none());
    }

    #[test]
    fn the_menu_uses_the_seated_worktree_s_live_arrangement_before_watch_catches_up() {
        let mut sidebar = own_two_sessions();
        let older = view_place("older", 1, 0, 1);
        let at = Sitting::Worktree {
            worktree: older.worktree.worktree,
            layout: SeatedLayout::Live {
                arranged: Grouped::Tabs,
                version: None,
                view: Some(SeatedView::Terminal(older.view)),
            },
        };
        let project = older.worktree.project.id();
        sidebar.sit(
            Seat {
                on: Machine::Local,
                project,
                at,
            },
            test_wall(),
        );
        float_a_menu(&mut sidebar);
        type_in(&mut sidebar, "l");
        let expected = Asked::Arrange {
            asking: Held::Open,
            on: Machine::Local,
            worktree: older.worktree.worktree,
            view: Some(older.view),
            arranged: Arranged::Panes,
        };
        assert_eq!(sidebar.key(&char('p'), moment(160_000)), expected);
        let other = sidebar.context_at(&Machine::Local, own_view_of("young", 2, 1), Origin::Views);
        assert_eq!(other.and_then(|ctx| ctx.arranged()), Some(Grouped::Lone));
    }

    #[test]
    fn live_seat_arrangement_yields_to_newer_watch_version_and_disconnected_seat() {
        let mut sidebar = fresh();
        let version = |seq| api::Version { pid: 7, seq };
        let mut built = host(
            vec![own_session(
                "older",
                1,
                vec![view(1, 0, "/w/lune/main", "fish")],
            )],
            Vec::new(),
        );
        if let Some(api::Projects {
            held: Some(api::projects::Held::Kept(kept)),
        }) = &mut built.projects
        {
            kept.version = Some(version(10));
        }
        sidebar.hear(built);
        let older = view_place("older", 1, 0, 1);
        let project = older.worktree.project.id();
        let view_spot = own_view_of("older", 1, 1);
        let arranged_of = |sidebar: &Sidebar| {
            sidebar
                .context_at(&Machine::Local, view_spot.clone(), Origin::Views)
                .expect("expected view context")
                .arranged()
        };

        let seat_with = |layout| Seat {
            on: Machine::Local,
            project,
            at: Sitting::Worktree {
                worktree: older.worktree.worktree,
                layout,
            },
        };
        sidebar.sit(
            seat_with(SeatedLayout::Live {
                arranged: Grouped::Tabs,
                version: Some(version(11)),
                view: Some(SeatedView::Terminal(older.view)),
            }),
            test_wall(),
        );
        assert_eq!(
            arranged_of(&sidebar),
            Some(Grouped::Tabs),
            "newer show beats older watch"
        );

        sidebar.sit(
            seat_with(SeatedLayout::Live {
                arranged: Grouped::Tabs,
                version: Some(version(9)),
                view: Some(SeatedView::Terminal(older.view)),
            }),
            test_wall(),
        );
        assert_eq!(
            arranged_of(&sidebar),
            Some(Grouped::Lone),
            "newer watch beats stale show"
        );

        sidebar.sit(
            seat_with(SeatedLayout::Disconnected(SeatedView::Terminal(older.view))),
            test_wall(),
        );
        assert_eq!(
            arranged_of(&sidebar),
            Some(Grouped::Lone),
            "disconnected show yields to watch"
        );
        assert_eq!(sidebar.here_place(), Some(older));
    }

    #[test]
    fn the_agent_here_is_the_one_in_the_view_lune_is_on() {
        let on_view = |id: u32| {
            let mut sidebar = fresh();
            let views = vec![
                view(1, 0, "/w/a", "claude"),
                view(2, 0, "/w/b", "fish"),
                view(3, 0, "/w/c", "fish"),
                view(4, 0, "/w/d", "pi"),
            ];
            let printing = agent("s", 3, Status::Busy, None);
            let printing = Agent {
                entrypoint: Some("sdk-cli".to_owned()),
                ..printing
            };
            let pi = Agent {
                harness: Some(Harness::Pi.into()),
                entrypoint: Some("tui".to_owned()),
                ..agent("s", 4, Status::Idle, None)
            };
            let agents = vec![agent("s", 1, Status::Idle, None), printing, pi];
            let agents = agents.into_iter().map(|agent| {
                let view = agent
                    .terminal
                    .as_ref()
                    .expect("an agent of a view of a project's")
                    .id;
                in_own(agent, 1, view)
            });
            sidebar.hear(host(vec![own_session("s", 1, views)], agents.collect()));
            assert_eq!(sidebar.here_agent(), None);
            sit(&mut sidebar, &own_view_of("s", 1, id));
            sidebar.here_agent()
        };
        let session = SessionName::listed("s").expect("a name");
        let (dir, harness) = (directory("/w/a"), agents::Harness::ClaudeCode);
        let here = HereAgent {
            on: Machine::Local,
            session,
            view: terminal_key(1, 1),
            dir,
            harness,
        };
        assert_eq!(on_view(1), Some(here));
        assert_eq!(on_view(2), None);
        assert_eq!(on_view(3), None);
        let session = SessionName::listed("s").expect("a name");
        let (dir, harness) = (directory("/w/d"), agents::Harness::Pi);
        let here = HereAgent {
            on: Machine::Local,
            session,
            view: terminal_key(1, 4),
            dir,
            harness,
        };
        assert_eq!(on_view(4), Some(here));
    }

    #[test]
    fn each_word_said_over_a_floating_menu_waits_for_x() {
        let mut sidebar = two_sessions();
        float_a_menu(&mut sidebar);
        sidebar.edit(|state| state.notify(Level::Error, "menu: first".to_owned()));
        sidebar.edit(|state| state.notify(Level::Error, "menu: second".to_owned()));
        sidebar.focus(Keys::Terminal, test_wall());
        assert!(sidebar.floating().is_none());
        assert_eq!(sidebar.notices.newest(), Some("menu: second"));
        assert_eq!(
            sidebar.notices.waiting(),
            1,
            "the word the second replaced afloat still waits"
        );
    }

    #[test]
    fn the_menu_over_the_session_toasts_what_went_wrong() {
        let mut sidebar = fresh();
        let own = worktree_of(31, "notes", "/w/notes", &[1]);
        let mut notes = a_project(8, "notes", Vec::new());
        notes.dir = "/w/notes".to_owned();
        notes.holds = Some(api::project::Holds::Folder(own));
        sidebar.heard(
            Host {
                projects: Some(kept(vec![notes])),
                ..host(Vec::new(), Vec::new())
            },
            SystemTime::UNIX_EPOCH,
        );
        let own = WorktreePlace {
            project: project_row("notes", 8),
            worktree: WorktreeId::of(31).unwrap(),
        };
        sit(
            &mut sidebar,
            &Place::View(ViewPlace::new(own, ViewKey::terminal(1))),
        );
        let wrong = "menu: notes is a folder, and its own is its one worktree";

        float_a_menu(&mut sidebar);
        type_in(&mut sidebar, "wn");
        assert!(
            sidebar.floating().is_none(),
            "the menu closes on what went wrong"
        );
        let toast = sidebar
            .notices()
            .toasts()
            .next()
            .map(|toast| (toast.level(), toast.text()));
        assert_eq!(toast, Some((Level::Error, wrong)));

        sidebar.dismiss_every_notice();
        sidebar.focus(Keys::Sidebar, test_wall());
        type_in(&mut sidebar, " wn");
        assert_eq!(sidebar.notices.newest(), Some(wrong));
        float_a_menu(&mut sidebar);
        assert_eq!(
            sidebar.notices.newest(),
            Some(wrong),
            "a menu opened leaves the toast for x to dismiss"
        );
    }

    #[test]
    fn context_builders_resolve_hierarchy_and_run_actions_where_opened() {
        let mut sidebar = two_sessions();
        let fallback = Context::of_machine(Machine::Local, Origin::Views);
        assert_eq!(sidebar.view_context(), fallback, "no view is shown yet");
        assert_eq!(
            sidebar.worktree_context(),
            fallback,
            "no worktree is shown yet"
        );
        sit(&mut sidebar, &view_of("older", 10, 1));
        let view_ctx = sidebar.view_context();
        assert_eq!(view_ctx.view_place(), Some(view_place("older", 10, 0, 1)));
        assert_eq!(
            view_ctx.worktree_row().map(|wt| wt.place.worktree),
            Some(tab_of(10, 0))
        );
        assert!(view_ctx.project().is_some());

        let wt_ctx = sidebar.worktree_context();
        assert!(wt_ctx.view_row().is_none());
        assert_eq!(
            wt_ctx.worktree_row().map(|wt| wt.place.worktree),
            Some(tab_of(10, 0))
        );
        assert_eq!(wt_ctx.worktree_row(), view_ctx.worktree_row());

        let agent = sidebar.agent_for(&view_ctx);
        let asked = sidebar.act_in_menu(&view_ctx, Action::CloseTerminal, agent, test_wall());
        assert_eq!(
            asked,
            Asked::Nothing,
            "a terminal's close is planned before it is asked"
        );
        assert_eq!(
            sidebar.holding(),
            Holding::Afloat,
            "over the views, its menu floats"
        );
        sidebar.close_menu();

        sidebar.focus(Keys::Sidebar, test_wall());
        let row_ctx = sidebar.row_context();
        let agent = sidebar.agent_for(&row_ctx);
        sidebar.act_in_menu(&row_ctx, Action::NewMachine, agent, test_wall());
        assert_eq!(
            sidebar.holding(),
            Holding::Menu,
            "in the sidebar, its menu opens there"
        );
        let vps: Destination = "me@vps".parse().unwrap();
        let asked = sidebar.chained(Done::Ssh(vps.clone()), Origin::Sidebar);
        assert_eq!(asked, Asked::Ssh(vps));
    }

    #[test]
    fn a_floating_menu_ends_the_search_under_it_and_holds_the_keys_until_it_closes() {
        let mut sidebar = two_sessions();
        sit(&mut sidebar, &view_of("older", 10, 1));
        sidebar.focus(Keys::Sidebar, test_wall());
        type_in(&mut sidebar, "/old");
        assert_eq!(sidebar.holding(), Holding::Search);
        float_a_menu(&mut sidebar);
        assert_eq!(sidebar.holding(), Holding::Afloat);
        assert!(
            sidebar.search().is_none(),
            "the menu floats where the search was"
        );
        sidebar.key(&KeyEvent::from(KeyCode::Esc), moment(160_000));
        assert!(sidebar.floating().is_none());
        assert_eq!(
            sidebar.holding(),
            Holding::Nothing,
            "Esc gives the keys back"
        );
        float_a_menu(&mut sidebar);
        sidebar.focus(Keys::Lent, test_wall());
        assert!(
            sidebar.floating().is_none(),
            "a box over the sidebar closes the menu"
        );
        assert_eq!(sidebar.holding(), Holding::Nothing);
    }

    #[test]
    fn the_brief_s_keys_brief_you_by_the_row_the_menu_was_for() {
        let mut sidebar = two_sessions();
        let mut host = sidebar.host.clone().expect("a host");
        let id = "0b7c5e1a-2f3d-4c6b-9a8e-1d2c3b4a5f60";
        host.agents[0].session_id = Some(id.to_owned());
        let head = Some(api::checkout::Head::Branch(api::Branch {
            name: "feat/brief".to_owned(),
            upstream: None,
            changed: None,
        }));
        let changes = Some(api::Changes::default());
        let checkout = api::Checkout {
            head,
            changes,
            stashes: 0,
            repository: None,
        };
        host.git_statuses = vec![api::GitStatus {
            dir: "/w/lune/main".to_owned(),
            stands: Some(api::git_status::Stands::Checkout(checkout)),
        }];
        sidebar.hear(host);
        sidebar.focus(Keys::Sidebar, test_wall());
        step_onto_its_first_view(&mut sidebar);
        let older = || SessionName::parse("older").unwrap();
        let fold = Note {
            on: Machine::Local,
            session: older(),
            view: terminal_key(10, 1),
            name: "fold".to_owned(),
            status: "waiting".to_owned(),
            since: Some(SystemTime::UNIX_EPOCH + Duration::from_secs(100)),
            branch: Some("feat/brief".to_owned()),
            cwd: "/w/lune/main".to_owned(),
            transcript: Transcript::Named(SessionId::parse(id).unwrap()),
        };
        let brief = |over: Over| Asked::Brief(Brief::new(over, vec![fold.clone()]).unwrap());
        let here = |sessions: [&str; 2]| {
            let sessions = sessions.map(|it| (Machine::Local, SessionName::parse(it).unwrap()));
            Over::Sessions {
                sessions: sessions.into(),
                unknown: Vec::new(),
            }
        };
        let every = || here(["older", "newer"]);
        let session = || Over::Session(Machine::Local, older());
        let agent = Over::Agent(Machine::Local, older(), terminal_key(10, 1));
        for (key, over) in [('e', every()), ('t', session()), ('h', agent)] {
            type_in(&mut sidebar, " b");
            assert_eq!(
                sidebar.key(&char(key), moment(160_000)),
                brief(over),
                "{key}"
            );
            assert!(sidebar.open().is_none(), "{key}");
        }
        sidebar.step(1);
        type_in(&mut sidebar, " bh");
        assert_eq!(
            sidebar.notices.newest(),
            Some("brief: no agent in this view")
        );
        sidebar.step(1);
        type_in(&mut sidebar, " bt");
        assert_eq!(sidebar.notices.newest(), Some("brief: no agents in newer"));
        sidebar.step(-2);
        type_in(&mut sidebar, "h");
        let tab = WorktreePlace {
            project: project_row("older", 10),
            worktree: tab_of(10, 0),
        };
        assert_eq!(lit_place(&sidebar), Some(Place::Worktree(tab)));
        type_in(&mut sidebar, " b");
        assert_eq!(sidebar.key(&char('h'), moment(160_000)), brief(session()));
        type_in(&mut sidebar, " b");
        assert_eq!(sidebar.key(&char('e'), moment(160_000)), brief(every()));
    }

    #[test]
    fn a_menu_held_over_a_mux_restart_briefs_no_view_that_took_its_number() {
        let mut sidebar = fresh();
        let views = || vec![session("work", 10, vec![view(1, 0, "/w/a", "claude")])];
        let fold = in_own(agent("work", 1, Status::Idle, Some("fold")), 10, 1);
        sidebar.hear(host(views(), vec![fold]));
        sidebar.focus(Keys::Sidebar, test_wall());
        sidebar.light(Spot::Local(view_of("work", 10, 1)));
        type_in(&mut sidebar, " b");
        let restarted = |key: api::TerminalKey| api::TerminalKey {
            made_at: key.made_at.map(|at| Timestamp { nanos: 1, ..at }),
            ..key
        };
        let lint = agent("work", 1, Status::Idle, Some("lint"));
        let lint = Agent {
            terminal: Some(restarted(key_in(10, 1))),
            ..lint
        };
        let mut renumbered = host(views(), vec![lint]);
        let held = renumbered
            .projects
            .as_mut()
            .and_then(|projects| projects.held.as_mut());
        let Some(api::projects::Held::Kept(kept)) = held else {
            panic!("kept projects")
        };
        let terminals = kept
            .projects
            .iter_mut()
            .flat_map(|project| match &mut project.holds {
                Some(api::project::Holds::Clone(clone)) => clone.worktrees.iter_mut(),
                _ => panic!("a clone"),
            });
        for terminal in terminals.flat_map(|worktree| &mut worktree.terminals) {
            let Some(api::terminal::Found::Key(key)) = &mut terminal.found else {
                continue;
            };
            *key = restarted(*key);
        }
        sidebar.hear(renumbered);
        assert_eq!(sidebar.key(&char('h'), moment(160_000)), Asked::Nothing);
        assert_eq!(
            sidebar.notices.newest(),
            Some("brief: no agent in this view")
        );
    }

    #[test]
    fn a_brief_of_unknown_harness_agents_alone_leaves_a_note_and_codex_is_read() {
        let mut sidebar = fresh();
        let (of_unknown_id, of_codex_id) = ("01a05a24-2bcb-7198", "01a223e1-1914-7891");
        let of_unknown = |agent: Agent| Agent {
            harness: Some(99),
            session_id: Some(of_unknown_id.to_owned()),
            ..agent
        };
        let unknown = of_unknown(agent("both", 1, Status::Idle, Some("other")));
        let codex = Agent {
            harness: Some(Harness::Codex.into()),
            session_id: Some(of_codex_id.to_owned()),
            ..agent("both", 2, Status::Idle, Some("codex"))
        };
        let alone = of_unknown(agent("alone", 3, Status::Idle, Some("alone")));
        let sessions = vec![
            session(
                "both",
                10,
                vec![view(1, 0, "/w/a", "other"), view(2, 1, "/w/b", "codex")],
            ),
            session("alone", 20, vec![view(3, 0, "/w/c", "other")]),
        ];
        sidebar.hear(host(sessions, vec![unknown, codex, alone]));
        sidebar.focus(Keys::Sidebar, test_wall());
        let note = "brief: it runs in a harness this lune does not know";

        for (place, key) in [
            (view_of("both", 10, 1), 'h'),
            (view_of("alone", 20, 3), 't'),
        ] {
            sidebar.light(Spot::Local(place));
            type_in(&mut sidebar, " b");
            assert_eq!(
                sidebar.key(&char(key), moment(160_000)),
                Asked::Nothing,
                "{key}"
            );
            assert_eq!(sidebar.notices.newest(), Some(note), "{key}");
        }

        sidebar.light(Spot::Local(view_of("both", 10, 1)));
        type_in(&mut sidebar, " b");
        let told = |id: u32, name: &str, cwd: &str, transcript| Note {
            on: Machine::Local,
            session: SessionName::parse("both").unwrap(),
            view: terminal_key(10, id),
            name: name.to_owned(),
            status: "idle".to_owned(),
            since: Some(SystemTime::UNIX_EPOCH + Duration::from_secs(100)),
            branch: None,
            cwd: cwd.to_owned(),
            transcript,
        };
        let notes = vec![
            told(
                1,
                "other",
                "/w/a",
                Transcript::NotRead("it runs in a harness this lune does not know"),
            ),
            told(
                2,
                "codex",
                "/w/b",
                Transcript::Named(SessionId::parse(of_codex_id).unwrap()),
            ),
        ];
        let over = Over::Session(Machine::Local, SessionName::parse("both").unwrap());
        let brief = Asked::Brief(Brief::new(over, notes).unwrap());
        assert_eq!(sidebar.key(&char('t'), moment(160_000)), brief);
    }

    #[test]
    fn the_brief_goes_in_luned_s_order_with_this_machine_first() {
        let mut sidebar = fresh();
        sidebar.hear(two_each());
        let on = || Machine::Remote(nixos());
        sidebar.focus(Keys::Sidebar, test_wall());
        type_in(&mut sidebar, " b");
        let name = |name: &str| SessionName::parse(name).unwrap();
        let sessions = vec![
            (Machine::Local, name("main")),
            (Machine::Local, name("work")),
            (on(), name("main")),
            (on(), name("dev")),
        ];
        let unknown = [("me@vps", "unreachable"), ("pi", "reaching…")];
        let unknown = unknown.map(|(it, word)| (it.parse().unwrap(), word)).into();
        let fix = Note {
            on: on(),
            session: name("main"),
            view: terminal_key(20, 1),
            name: "fix".to_owned(),
            status: "waiting".to_owned(),
            since: Some(SystemTime::UNIX_EPOCH + Duration::from_secs(100)),
            branch: None,
            cwd: "/w/b".to_owned(),
            transcript: Transcript::Unnamed,
        };
        let every = Brief::new(Over::Sessions { sessions, unknown }, vec![fix]).unwrap();
        assert_eq!(
            sidebar.key(&char('e'), moment(160_000)),
            Asked::Brief(every)
        );
    }

    #[test]
    fn the_brief_s_keys_brief_you_on_another_machine_s_agents() {
        let mut sidebar = fresh();
        sidebar.hear(machines());
        sidebar.focus(Keys::Sidebar, test_wall());
        let on = || Machine::Remote(nixos());
        let main = || SessionName::parse("main").unwrap();
        let fix = Note {
            on: on(),
            session: main(),
            view: terminal_key(20, 1),
            name: "fix".to_owned(),
            status: "waiting".to_owned(),
            since: Some(SystemTime::UNIX_EPOCH + Duration::from_secs(100)),
            branch: None,
            cwd: "/w/b".to_owned(),
            transcript: Transcript::Unnamed,
        };
        let brief = |over: Over| Asked::Brief(Brief::new(over, vec![fix.clone()]).unwrap());
        let unknown = [("me@vps", "unreachable"), ("pi", "reaching…")];
        let unknown = unknown.map(|(it, word)| (it.parse().unwrap(), word)).into();
        let every = Over::Sessions {
            sessions: vec![(Machine::Local, main()), (on(), main())],
            unknown,
        };
        let session = || Spot::Remote(nixos(), Place::Session(listed("main", 20)));
        let view = view_of("main", 20, 1);
        for (spot, key, over) in [
            (session(), 'e', every),
            (session(), 't', Over::Session(on(), main())),
            (session(), 'h', Over::Session(on(), main())),
            (
                Spot::Remote(nixos(), view.clone()),
                'h',
                Over::Agent(on(), main(), terminal_key(20, 1)),
            ),
        ] {
            sidebar.light(spot);
            type_in(&mut sidebar, " b");
            assert_eq!(
                sidebar.key(&char(key), moment(160_000)),
                brief(over),
                "{key}"
            );
        }
        let here = || Spot::Local(Place::Session(listed("main", 10)));
        sidebar.light(here());
        type_in(&mut sidebar, " bt");
        assert_eq!(sidebar.notices.newest(), Some("brief: no agents in main"));
        sidebar.light(Spot::Remote(nixos(), view));
        type_in(&mut sidebar, " b");
        let mut host = machines();
        host.remotes[0] = remote("nixos", down(100));
        sidebar.hear(host.clone());
        assert_eq!(sidebar.key(&char('h'), moment(160_000)), Asked::Nothing);
        assert_eq!(
            sidebar.notices.newest(),
            Some("brief: luned does not reach nixos now")
        );
        sidebar.light(here());
        type_in(&mut sidebar, " b");
        assert_eq!(sidebar.key(&char('e'), moment(160_000)), Asked::Nothing);
        let nowhere = "brief: no agents to brief you on; luned does not reach nixos, me@vps, pi \
                       now";
        assert_eq!(sidebar.notices.newest(), Some(nowhere));
        sidebar.hear(machines());
        sidebar.light(session());
        type_in(&mut sidebar, " b");
        host.remotes.remove(0);
        sidebar.hear(host);
        assert_eq!(sidebar.key(&char('t'), moment(160_000)), Asked::Nothing);
        assert_eq!(
            sidebar.notices.newest(),
            Some("brief: luned does not reach nixos now")
        );
    }

    #[test]
    fn a_close_asks_first_while_lune_cannot_tell_the_agents() {
        let unread = "luned cannot read 1 of Claude Code's session files";
        let unplaced = format!("{unread}, nor tell where its agent runs");
        let away: fn(&mut Sidebar) = |sidebar| {
            let _ = sidebar.lost("gone".to_owned());
        };
        let unreadable: fn(&mut Sidebar) = |sidebar| {
            let host = sidebar
                .host
                .clone()
                .expect("the sidebar has heard the host");
            sidebar.hear(Host { unread: 1, ..host });
        };
        let away = (away, "luned: gone", "luned does not answer");
        for (untold, note, why) in [away, (unreadable, unread, unplaced.as_str())] {
            let mut sidebar = two_sessions();
            sidebar.focus(Keys::Sidebar, test_wall());
            untold(&mut sidebar);
            sidebar.end(true);
            type_in(&mut sidebar, " t");
            assert_eq!(sidebar.key(&char('d'), moment(160_000)), Asked::Nothing);
            let lines = screen(&mut sidebar, true, 160, 16);
            let lines: Vec<&str> = lines.iter().map(|line| line.trim()).collect();
            let asks = format!("Close the view? lune cannot tell which agents it ends: {why}");
            assert!(!lines.contains(&note), "{lines:#?}");
            assert!(toasted(&sidebar).contains(&(Level::Error, note.to_owned())));
            assert!(lines.contains(&asks.as_str()), "{lines:#?}");
            let act = Act::View(view_key(20, 1));
            assert_eq!(sidebar.key(&char('y'), moment(160_000)), close_here(act, 1));
        }
    }

    #[test]
    fn a_close_asks_first_where_an_agent_s_file_does_not_read() {
        let harnesses = [
            (Harness::ClaudeCode, "Claude Code's session files"),
            (Harness::Pi, "pi's status files"),
        ];
        let asking = [(1, true), (7, false)];
        let cases = harnesses
            .into_iter()
            .flat_map(|harness| asking.map(|asks| (harness, asks)));
        for ((harness, files), (view, asks)) in cases {
            let mut sidebar = two_sessions();
            sidebar.focus(Keys::Sidebar, test_wall());
            let host = sidebar
                .host
                .clone()
                .expect("the sidebar has heard the host");
            let file = UnreadFile {
                pid: 200,
                terminal: Some(in_named("newer", view)),
                harness: Some(harness.into()),
            };
            let unread_files = vec![file];
            sidebar.hear(Host {
                unread: 1,
                unread_files,
                ..host
            });
            sidebar.end(true);
            type_in(&mut sidebar, " t");
            let act = Act::View(view_key(20, 1));
            let went = sidebar.key(&char('d'), moment(160_000));
            let lines = screen(&mut sidebar, true, 120, 16);
            let lines: Vec<&str> = lines.iter().map(|line| line.trim()).collect();
            let note = format!("luned cannot read 1 of {files}");
            assert!(!lines.contains(&note.as_str()), "{lines:#?}");
            assert!(toasted(&sidebar).contains(&(Level::Error, note)));
            let asked = lines.contains(&"Close the view? 1 agent, 1 unknown");
            assert_eq!(
                (went == close_here(act, 1), asked),
                (!asks, asks),
                "{harness:?} in view {view}"
            );
        }
    }

    #[test]
    fn a_close_of_a_worktree_asks_first_where_a_file_in_it_does_not_read() {
        let in_own = UnreadFile {
            pid: 200,
            terminal: Some(key_in(1, 1)),
            harness: Some(Harness::Pi.into()),
        };
        let in_other = UnreadFile {
            terminal: Some(key_in(10, 1)),
            ..in_own
        };
        let worktree = tab_of(1, 0);
        let (views, seen) = (vec![view_key(1, 1).key()], vec![view_id_in(1, 1)]);
        let close = Act::Worktree {
            worktree,
            views,
            seen,
        };
        for (file, asks) in [(in_own, true), (in_other, false)] {
            let mut sidebar = fresh();
            let views = || vec![view(1, 0, "/w/lune/main", "fish")];
            let sessions = vec![
                session("twin", 10, views()),
                own_session("twin", 1, views()),
            ];
            let unread_files = vec![file];
            sidebar.hear(Host {
                unread: 1,
                unread_files,
                ..host(sessions, Vec::new())
            });
            let place = WorktreePlace {
                project: project_row("twin", 1),
                worktree,
            };
            sidebar.focus(Keys::Sidebar, test_wall());
            sidebar.light(Spot::Local(Place::Worktree(place)));
            type_in(&mut sidebar, " w");
            let went = sidebar.key(&char('d'), moment(160_000));
            let lines = screen(&mut sidebar, true, 60, 16);
            let question = " Close the worktree? 1 agent, 1 unknown";
            let asked = lines.iter().any(|line| line.trim_end() == question);
            assert_eq!(
                (went == close_here(close.clone(), 1), asked),
                (!asks, asks),
                "{lines:#?}"
            );
        }
    }

    #[test]
    fn a_close_goes_past_the_view_to_a_project_s_row_whose_close_asks_first() {
        let mut sidebar = on_nvim();
        close_nvim(&mut sidebar);
        assert!(sidebar.open().is_none());
        sidebar.hear(with_nvim());
        let waits = "a listing heard before the close lands leaves the highlight on the view";
        assert_eq!(
            lit_place(&sidebar),
            Some(tab_view_of("older", 10, 1, 2)),
            "{waits}"
        );
        sidebar.hear(without_nvim());
        assert_eq!(lit_place(&sidebar), Some(past_nvim()));
        type_in(&mut sidebar, " p");
        assert_eq!(sidebar.key(&char('d'), moment(160_000)), Asked::Nothing);
        let lines = screen(&mut sidebar, true, 40, 16);
        assert_eq!(lines[14], " Close project newer? no agent", "{lines:?}");
        let asked = sidebar.key(&char('d'), moment(160_000));
        let newer = matches!(&asked, Asked::Close { act: Act::Project { session, .. }, .. }
            if session.as_str() == "newer");
        assert!(newer, "{asked:?}");
    }

    fn without_nvim() -> Host {
        host(
            vec![
                session("newer", 20, vec![view(1, 0, "/w/b", "fish")]),
                session("older", 10, vec![view(1, 0, "/w/lune/main", "claude")]),
            ],
            vec![agent("older", 1, Status::Waiting, Some("fold"))],
        )
    }

    fn on_nvim() -> Sidebar {
        let mut sidebar = two_sessions();
        sidebar.focus(Keys::Sidebar, test_wall());
        sidebar.step(2);
        assert_eq!(lit_place(&sidebar), Some(tab_view_of("older", 10, 1, 2)));
        sidebar
    }

    fn past_nvim() -> Place {
        Place::Session(listed("newer", 20))
    }

    fn closes_nvim() -> Act {
        Act::View(view_key(10, 2))
    }

    fn close_nvim(sidebar: &mut Sidebar) -> u64 {
        assert_eq!(sidebar.key(&char(' '), moment(160_000)), Asked::Nothing);
        assert_eq!(sidebar.key(&char('t'), moment(160_000)), Asked::Nothing);
        let asked = sidebar.key(&char('d'), moment(160_000));
        let Asked::Close { ticket, .. } = asked else {
            panic!("Space t d closes the terminal: {asked:?}");
        };
        assert_eq!(asked, close_here(closes_nvim(), ticket));
        ticket
    }

    fn where_nvim_going_by_itself_leaves_it() -> Option<Place> {
        let mut sidebar = on_nvim();
        sidebar.hear(without_nvim());
        let left = lit_place(&sidebar);
        assert_ne!(
            left,
            Some(past_nvim()),
            "it lands apart from where a close of it goes"
        );
        left
    }

    #[test]
    fn a_close_s_landing_goes_once_the_highlight_moves() {
        let mut sidebar = on_nvim();
        close_nvim(&mut sidebar);
        type_in(&mut sidebar, "hl");
        let back = "h folds its worktree and l unfolds it, back onto the view";
        assert_eq!(
            lit_place(&sidebar),
            Some(tab_view_of("older", 10, 1, 2)),
            "{back}"
        );
        sidebar.hear(without_nvim());
        assert_eq!(lit_place(&sidebar), where_nvim_going_by_itself_leaves_it());
    }

    fn refuse(sidebar: &mut Sidebar, ticket: u64) {
        let refused = Unchanged::Refused("luned refused".to_owned());
        sidebar.unclosed(&Machine::Local, &closes_nvim(), ticket, refused);
        assert_eq!(
            sidebar.notices.newest(),
            Some("menu: not closed: luned refused")
        );
        assert_eq!(lit_place(sidebar), Some(tab_view_of("older", 10, 1, 2)));
    }

    fn nvim_closed_twice_with_the_others_refused() -> (Sidebar, u64) {
        let mut sidebar = on_nvim();
        let earlier = close_nvim(&mut sidebar);
        let picked = sidebar.ticket();
        let later = close_nvim(&mut sidebar);
        refuse(&mut sidebar, earlier);
        refuse(&mut sidebar, picked);
        (sidebar, later)
    }

    #[test]
    fn a_refused_close_drops_the_landing_of_its_own_close_only() {
        let (mut sidebar, _) = nvim_closed_twice_with_the_others_refused();
        sidebar.hear(without_nvim());
        let kept = "an earlier d d's refusal or the picker's leaves the later d d's landing";
        assert_eq!(lit_place(&sidebar), Some(past_nvim()), "{kept}");
        let (mut sidebar, later) = nvim_closed_twice_with_the_others_refused();
        refuse(&mut sidebar, later);
        sidebar.hear(without_nvim());
        assert_eq!(lit_place(&sidebar), where_nvim_going_by_itself_leaves_it());
        let (mut sidebar, later) = nvim_closed_twice_with_the_others_refused();
        let late = Unchanged::InDoubt("luned did not answer in 15s".to_owned());
        sidebar.unclosed(&Machine::Local, &closes_nvim(), later, late);
        let maybe = "menu: luned did not answer in 15s, so the view may be closed";
        assert_eq!(sidebar.notices.newest(), Some(maybe));
        sidebar.hear(without_nvim());
        assert_eq!(
            lit_place(&sidebar),
            Some(past_nvim()),
            "a close in doubt keeps its landing"
        );
    }

    fn last_with(views: &[u32]) -> Host {
        let shells = views
            .iter()
            .map(|id| view(*id, *id - 1, "/w/lune/main", "fish"))
            .collect();
        let first = own_session("first", 1, vec![view(1, 0, "/w/lune/main", "fish")]);
        host(vec![first, own_session("last", 2, shells)], Vec::new())
    }

    fn on_the_last_row() -> Sidebar {
        let mut sidebar = fresh();
        sidebar.hear(last_with(&[1, 2]));
        sidebar.focus(Keys::Sidebar, test_wall());
        sidebar.step(9);
        assert_eq!(lit_place(&sidebar), Some(tab_view_of("last", 2, 1, 2)));
        sidebar
    }

    #[test]
    fn a_key_that_leaves_the_highlight_on_its_row_keeps_the_landing() {
        let mut sidebar = on_the_last_row();
        sidebar.hear(last_with(&[1]));
        let landing = Some(own_view_of("last", 2, 1));
        let apart = "a view gone by itself leaves the highlight apart from the landing";
        assert_ne!(lit_place(&sidebar), landing, "{apart}");
        let mut sidebar = on_the_last_row();
        type_in(&mut sidebar, " t");
        let closes = Act::View(view_key(2, 2));
        assert_eq!(
            sidebar.key(&char('d'), moment(160_000)),
            close_here(closes, 1)
        );
        type_in(&mut sidebar, "j");
        sidebar.hear(last_with(&[1]));
        assert_eq!(
            lit_place(&sidebar),
            landing,
            "j on the last row moves nothing"
        );
    }

    fn twins(first: bool) -> Host {
        let views = || vec![view(1, 0, "/w/lune/main", "fish")];
        let mut sessions = vec![
            own_session("twin", 2, views()),
            own_session("last", 3, views()),
        ];
        if first {
            sessions.insert(0, own_session("twin", 1, views()));
        }
        host(sessions, Vec::new())
    }

    #[test]
    fn a_project_s_close_lands_on_another_project_of_its_name() {
        let mut sidebar = fresh();
        sidebar.hear(twins(true));
        sidebar.focus(Keys::Sidebar, test_wall());
        sidebar.light(Spot::Local(Place::Session(Listed::new_project("twin", 1))));
        type_in(&mut sidebar, " p");
        assert_eq!(
            sidebar.key(&char('d'), moment(160_000)),
            Asked::Nothing,
            "it asks first"
        );
        let closed = project_closed("twin", 1, &[1000], &[view_id_in(1, 1).get()]);
        assert_eq!(
            sidebar.key(&char('d'), moment(160_000)),
            close_here(closed, 1)
        );
        sidebar.hear(twins(false));
        let twin = Some(Place::Session(Listed::new_project("twin", 2)));
        assert_eq!(
            lit_place(&sidebar),
            twin,
            "the other twin stays, so the highlight lands on it"
        );
    }

    #[test]
    fn a_close_that_ends_an_agent_at_work_asks_and_looks_again() {
        let mut sidebar = own_two_sessions();
        sit(&mut sidebar, &own_view_of("older", 1, 1));
        sidebar.focus(Keys::Sidebar, test_wall());
        type_in(&mut sidebar, " t");
        assert_eq!(sidebar.key(&char('d'), moment(160_000)), Asked::Nothing);
        assert_eq!(bottom(&mut sidebar), " <y> Yes <BS> Back <ESC> Close");
        let lines = screen(&mut sidebar, true, 32, 16);
        assert_eq!(lines[13], " Close the view? 1 agent, 1");
        let act = Act::View(view_key(1, 1));
        assert_eq!(sidebar.key(&char('y'), moment(160_000)), close_here(act, 1));
        sidebar.light(Spot::Local(Place::Session(own_listed("older", 1))));
        type_in(&mut sidebar, " p");
        assert_eq!(sidebar.key(&char('d'), moment(160_000)), Asked::Nothing);
        let lines = screen(&mut sidebar, true, 32, 16);
        assert_eq!(
            lines[13..15],
            [" Close project older? 1 agent,", " 1 waiting"]
        );
        let closed = project_closed(
            "older",
            1,
            &[1000, 1001],
            &[view_id_in(1, 1).get(), view_id_in(1, 2).get()],
        );
        assert_eq!(
            sidebar.key(&char('d'), moment(160_000)),
            close_here(closed, 2)
        );
        assert!(sidebar.open().is_none());
    }

    #[test]
    fn the_highlight_seeks_the_best_match_only_as_the_search_changes() {
        let mut sidebar = searched();
        let view = |view| Some(tab_view_of("bipa", 10, view - 1, view));
        type_in(&mut sidebar, "/pi");
        assert_eq!(lit_place(&sidebar), view(3));
        sidebar.key(
            &KeyEvent::new(KeyCode::Up, KeyModifiers::NONE),
            moment(160_000),
        );
        sidebar.hear(sidebar.host.clone().expect("heard"));
        assert_eq!(lit_place(&sidebar), view(1));
        type_in(&mut sidebar, "x");
        assert_eq!(lit_place(&sidebar), view(3));
    }

    fn drawn_rows(sidebar: &mut Sidebar) -> (Vec<String>, Vec<usize>) {
        let (lines, lit) = seen(sidebar, true, 32, 28);
        let from = sessions_from(&lines);
        let rows = rows_in(&lines[from..]);
        (rows, lit.iter().map(|y| usize::from(*y) - from).collect())
    }

    #[test]
    fn v_selects_worktrees_that_shifted_j_and_k_move() {
        let mut sidebar = searched();
        sidebar.focus(Keys::Sidebar, test_wall());
        type_in(&mut sidebar, "jvjjk");
        let (_, lit) = drawn_rows(&mut sidebar);
        assert_eq!(lit, [1, 2, 3, 4]);
        sidebar.mouse_rows(
            mouse(MouseEventKind::Moved, 10, 4),
            Rect::new(0, 0, 32, 26),
            test_wall(),
        );
        let shifted = |c| KeyEvent::new(KeyCode::Char(c), KeyModifiers::SHIFT);
        let seen = vec![tab_of(10, 0), tab_of(10, 1), tab_of(10, 2)];
        let wanted = vec![tab_of(10, 2), tab_of(10, 0), tab_of(10, 1)];
        let order = Reorder::Worktrees {
            project: ProjectId::of(10).unwrap(),
            seen,
            wanted,
        };
        let asked = Asked::Move {
            on: Machine::Local,
            order,
            ticket: 1,
        };
        assert_eq!(sidebar.key(&shifted('J'), moment(160_000)), asked);
        assert_eq!(
            drawn_rows(&mut sidebar).1,
            [3, 4, 5, 6],
            "the rows move as asked"
        );

        let esc = KeyEvent::new(KeyCode::Esc, KeyModifiers::NONE);
        assert_eq!(sidebar.key(&esc, moment(160_000)), Asked::Nothing);
        assert_eq!(drawn_rows(&mut sidebar).1, [5, 6]);
        assert_eq!(sidebar.key(&shifted('K'), moment(160_000)), Asked::Nothing);
        assert_eq!(sidebar.key(&esc, moment(160_000)), Asked::Nothing);
    }

    #[test]
    fn a_folded_project_is_selected_from_its_row() {
        let mut sidebar = searched();
        sidebar.focus(Keys::Sidebar, test_wall());
        type_in(&mut sidebar, "Ghhv");
        let asked = sidebar.key(&char('K'), moment(160_000));
        let order = projects(&[10, 20, 30], &[10, 30, 20]);
        assert_eq!(
            asked,
            Asked::Move {
                on: Machine::Local,
                order,
                ticket: 1
            }
        );
        let enter = KeyEvent::new(KeyCode::Enter, KeyModifiers::NONE);
        let zed = Place::Session(listed("zed", 30));
        assert_eq!(sidebar.key(&enter, moment(160_000)), go_here(zed));
        assert!(matches!(sidebar.modes.mode(), Mode::Idle));
    }

    #[test]
    fn a_project_dragged_lands_where_it_shows() {
        let mut sidebar = searched();
        let area = Rect::new(0, 0, 32, 28);
        let lines = screen(&mut sidebar, true, area.width, area.height);
        let row = |name: &str| {
            let at = lines
                .iter()
                .position(|line| line.starts_with(name))
                .unwrap();
            u16::try_from(at).unwrap()
        };
        let (bipa, notes) = (row(" ● bipa"), row(" ● notes"));
        let left = MouseButton::Left;
        sidebar.mouse_rows(
            mouse(MouseEventKind::Down(left), 10, notes),
            area,
            test_wall(),
        );
        assert_eq!(
            sidebar.mouse_rows(mouse(MouseEventKind::Drag(left), 10, 20), area, test_wall()),
            Asked::Take
        );
        let (rows, lit) = drawn_rows(&mut sidebar);
        assert_eq!(rows[16], " ● notes", "{rows:#?}");
        assert_eq!(lit, [16, 17, 18]);
        let order = projects(&[10, 20, 30], &[10, 30, 20]);
        let asked = Asked::Move {
            on: Machine::Local,
            order,
            ticket: 1,
        };
        assert_eq!(
            sidebar.mouse_rows(mouse(MouseEventKind::Up(left), 10, 20), area, test_wall()),
            asked
        );

        let lines = screen(&mut sidebar, true, area.width, area.height);
        let notes = lines
            .iter()
            .position(|line| line.starts_with(" ● notes"))
            .unwrap();
        let notes = u16::try_from(notes).unwrap();
        sidebar.mouse_rows(
            mouse(MouseEventKind::Down(left), 10, notes),
            area,
            test_wall(),
        );
        sidebar.mouse_rows(
            mouse(MouseEventKind::Drag(left), 10, bipa),
            area,
            test_wall(),
        );
        let order = projects(&[10, 30, 20], &[20, 10, 30]);
        let asked = Asked::Move {
            on: Machine::Local,
            order,
            ticket: 1,
        };
        assert_eq!(
            sidebar.mouse_rows(mouse(MouseEventKind::Up(left), 10, bipa), area, test_wall()),
            asked
        );
    }

    #[test]
    fn a_folded_project_dragged_onto_the_name_above_or_below_lands_past_it() {
        let left = MouseButton::Left;
        let area = Rect::new(0, 0, 32, 28);
        for (onto, wanted) in [(" ▸ bipa", [20, 10, 30]), (" ▸ zed", [10, 30, 20])] {
            let mut sidebar = searched();
            for id in [10, 20, 30] {
                sidebar.edit(|state| {
                    let _ = state.folds.set(
                        Fold::Project(&Machine::Local, ProjectId::of(id).unwrap()),
                        true,
                    );
                });
            }
            sidebar.rebuild(test_wall());
            let lines = screen(&mut sidebar, true, area.width, area.height);
            let row = |name: &str| {
                let at = lines
                    .iter()
                    .position(|line| line.starts_with(name))
                    .expect(name);
                u16::try_from(at).unwrap()
            };
            let (notes, to) = (row(" ▸ notes"), row(onto));
            sidebar.mouse_rows(
                mouse(MouseEventKind::Down(left), 10, notes),
                area,
                test_wall(),
            );
            sidebar.mouse_rows(mouse(MouseEventKind::Drag(left), 10, to), area, test_wall());
            let order = projects(&[10, 20, 30], &wanted);
            let asked = Asked::Move {
                on: Machine::Local,
                order,
                ticket: 1,
            };
            let up = sidebar.mouse_rows(mouse(MouseEventKind::Up(left), 10, to), area, test_wall());
            assert_eq!(up, asked, "{onto}");
        }
    }

    #[test]
    fn a_project_lifted_goes_back_off_the_sidebar_or_on_esc() {
        let mut sidebar = searched();
        let area = Rect::new(0, 0, 32, 26);
        let (listed, _) = drawn_rows(&mut sidebar);
        let left = MouseButton::Left;
        let lift_notes = |sidebar: &mut Sidebar| {
            sidebar.mouse_rows(mouse(MouseEventKind::Down(left), 10, 12), area, test_wall());
            sidebar.mouse_rows(mouse(MouseEventKind::Drag(left), 10, 5), area, test_wall());
            assert_ne!(drawn_rows(sidebar).0, listed);
        };
        lift_notes(&mut sidebar);
        sidebar.mouse_rows(mouse(MouseEventKind::Drag(left), 40, 5), area, test_wall());
        assert_eq!(
            drawn_rows(&mut sidebar),
            (listed.clone(), (8..11).collect())
        );
        sidebar.mouse_rows(mouse(MouseEventKind::Up(left), 40, 5), area, test_wall());
        assert_eq!(drawn_rows(&mut sidebar).0, listed);

        lift_notes(&mut sidebar);
        assert_eq!(
            sidebar.key(&KeyEvent::from(KeyCode::Esc), moment(160_000)),
            Asked::Nothing
        );
        assert!(!sidebar.pressed());
        assert_eq!(drawn_rows(&mut sidebar).0, listed);

        lift_notes(&mut sidebar);
        sidebar.mouse_rows(mouse(MouseEventKind::Moved, 10, 5), area, test_wall());
        sidebar.mouse_rows(mouse(MouseEventKind::Up(left), 10, 5), area, test_wall());
        assert_eq!(drawn_rows(&mut sidebar).0, listed);
    }

    #[test]
    fn a_row_reordered_by_v_or_dragged_holds_the_keys_until_it_lands() {
        let mut sidebar = searched();
        sidebar.focus(Keys::Sidebar, test_wall());
        assert_eq!(sidebar.holding(), Holding::Nothing);
        sidebar.light(Spot::Local(Place::Session(listed("bipa", 10))));
        type_in(&mut sidebar, "v");
        assert_eq!(sidebar.holding(), Holding::Reorder, "v reorders");
        sidebar.key(&KeyEvent::from(KeyCode::Esc), moment(160_000));
        assert_eq!(sidebar.holding(), Holding::Nothing, "Esc ends the reorder");

        let area = Rect::new(0, 0, 32, 26);
        let (listed, _) = drawn_rows(&mut sidebar);
        let left = MouseButton::Left;
        sidebar.mouse_rows(mouse(MouseEventKind::Down(left), 10, 12), area, test_wall());
        assert_eq!(sidebar.holding(), Holding::Press, "the press");
        sidebar.mouse_rows(mouse(MouseEventKind::Drag(left), 10, 5), area, test_wall());
        assert_ne!(drawn_rows(&mut sidebar).0, listed, "a row is lifted");
        assert_eq!(sidebar.holding(), Holding::Press, "the drag");
        sidebar.mouse_rows(mouse(MouseEventKind::Up(left), 10, 5), area, test_wall());
        assert_eq!(sidebar.holding(), Holding::Nothing, "the row landed");
    }

    #[test]
    fn the_left_button_down_has_the_keys() {
        let mut sidebar = searched();
        sidebar.focus(Keys::Sidebar, test_wall());
        let area = Rect::new(0, 0, 32, 26);
        drawn_rows(&mut sidebar);
        let left = MouseButton::Left;
        sidebar.mouse_rows(mouse(MouseEventKind::Down(left), 10, 12), area, test_wall());
        type_in(&mut sidebar, "vn");
        sidebar.mouse_rows(mouse(MouseEventKind::Drag(left), 10, 4), area, test_wall());
        let asked = sidebar.mouse_rows(mouse(MouseEventKind::Up(left), 10, 4), area, test_wall());
        let order = projects(&[10, 20, 30], &[20, 10, 30]);
        assert_eq!(
            asked,
            Asked::Move {
                on: Machine::Local,
                order,
                ticket: 1
            }
        );
        assert!(sidebar.open().is_none());

        sidebar.mouse_rows(mouse(MouseEventKind::Down(left), 10, 6), area, test_wall());
        assert_eq!(
            sidebar.key(&KeyEvent::from(KeyCode::Esc), moment(160_000)),
            Asked::Nothing
        );
        assert_eq!(
            sidebar.mouse_rows(mouse(MouseEventKind::Up(left), 10, 6), area, test_wall()),
            Asked::Nothing
        );
    }

    #[test]
    fn a_search_typed_lifts_no_session() {
        let mut sidebar = searched();
        sidebar.focus(Keys::Sidebar, test_wall());
        type_in(&mut sidebar, "/z");
        let area = Rect::new(0, 0, 32, 22);
        let (listed, _) = drawn_rows(&mut sidebar);
        assert_eq!(listed[0], " ● zed");
        let left = MouseButton::Left;
        sidebar.mouse_rows(mouse(MouseEventKind::Down(left), 10, 4), area, test_wall());
        assert_eq!(
            sidebar.mouse_rows(mouse(MouseEventKind::Drag(left), 10, 6), area, test_wall()),
            Asked::Nothing
        );
        sidebar.mouse_rows(mouse(MouseEventKind::Up(left), 10, 6), area, test_wall());
        assert_eq!(drawn_rows(&mut sidebar).0, listed);
    }

    fn framed(sidebar: &mut Sidebar, area: Rect) -> Buffer {
        let mut buffer = Buffer::empty(area);
        sidebar.place_rows(area);
        sidebar.draw_rows(&mut buffer, area, test_wall());
        buffer
    }

    fn reversed(buffer: &Buffer) -> Vec<(u16, u16)> {
        let on = |at: &Position| buffer[*at].modifier.contains(Modifier::REVERSED);
        buffer
            .area
            .positions()
            .filter(on)
            .map(|at| (at.x, at.y))
            .collect()
    }

    fn dragged(sidebar: &mut Sidebar, area: Rect, from: (u16, u16), to: (u16, u16)) {
        let left = MouseButton::Left;
        sidebar.mouse_rows(
            mouse(MouseEventKind::Down(left), from.0, from.1),
            area,
            test_wall(),
        );
        sidebar.mouse_rows(
            mouse(MouseEventKind::Drag(left), to.0, to.1),
            area,
            test_wall(),
        );
    }

    fn swept(sidebar: &mut Sidebar, area: Rect, from: (u16, u16), to: (u16, u16)) -> Asked {
        dragged(sidebar, area, from, to);
        sidebar.mouse_rows(
            mouse(MouseEventKind::Up(MouseButton::Left), to.0, to.1),
            area,
            test_wall(),
        )
    }

    fn noted(sidebar: &mut Sidebar, to: &str) {
        let _ = sidebar.image_going(Some(to.parse().expect("a destination")));
    }

    fn excerpt(text: &str) -> Excerpt {
        Excerpt::of(text.to_owned()).expect("a test excerpts some text")
    }

    fn copied(text: &str) -> Asked {
        Asked::CopyText(excerpt(text))
    }

    #[test]
    fn a_drag_copies_what_it_went_over_as_it_lets_go() {
        let mut sidebar = searched();
        let area = Rect::new(0, 0, 32, 26);
        framed(&mut sidebar, area);
        let here = sidebar.lit_spot().cloned();
        assert_eq!(
            swept(&mut sidebar, area, (7, 6), (13, 6)),
            copied("a-p-i-x")
        );
        assert_eq!(swept(&mut sidebar, area, (13, 6), (9, 6)), copied("p-i-x"));
        dragged(&mut sidebar, area, (7, 6), (9, 6));
        let up = sidebar.mouse_rows(
            mouse(MouseEventKind::Up(MouseButton::Left), 13, 6),
            area,
            test_wall(),
        );
        assert_eq!(up, copied("a-p-i-x"));
        assert_eq!(swept(&mut sidebar, area, (3, 0), (6, 0)), copied("lune"));
        assert_eq!(sidebar.lit_spot().cloned(), here);

        dragged(&mut sidebar, area, (9, 6), (11, 6));
        let left = MouseButton::Left;
        sidebar.mouse_rows(mouse(MouseEventKind::Drag(left), 40, 8), area, test_wall());
        assert!(sidebar.pressed());
        let up = sidebar.mouse_rows(mouse(MouseEventKind::Up(left), 40, 8), area, test_wall());
        assert_eq!(up, copied("p-i-x\n  ▾ Tab #2\n       dda-bank-slip"));
        assert!(!sidebar.pressed());

        assert_eq!(swept(&mut sidebar, area, (5, 1), (25, 1)), Asked::Nothing);
        assert_eq!(reversed(&framed(&mut sidebar, area)), []);
    }

    #[test]
    fn a_click_is_a_click_though_the_hand_moves_a_cell() {
        let mut sidebar = searched();
        let area = Rect::new(0, 0, 32, 26);
        framed(&mut sidebar, area);
        let api = || show_here(view_of("bipa", 10, 1));
        assert_eq!(swept(&mut sidebar, area, (10, 6), (11, 6)), api());
        assert_eq!(swept(&mut sidebar, area, (10, 6), (9, 6)), api());
        assert_eq!(swept(&mut sidebar, area, (10, 6), (12, 6)), copied("-i-"));
        assert_eq!(swept(&mut sidebar, area, (10, 6), (11, 7)), Asked::Nothing);
    }

    #[test]
    fn a_drag_along_a_project_s_row_sweeps_and_one_off_it_lifts() {
        let mut sidebar = searched();
        let area = Rect::new(0, 0, 32, 26);
        let (listed, _) = drawn_rows(&mut sidebar);
        let left = MouseButton::Left;
        sidebar.mouse_rows(mouse(MouseEventKind::Down(left), 3, 4), area, test_wall());
        sidebar.mouse_rows(mouse(MouseEventKind::Drag(left), 6, 4), area, test_wall());
        assert_eq!(
            sidebar.mouse_rows(mouse(MouseEventKind::Drag(left), 7, 5), area, test_wall()),
            Asked::Nothing
        );
        let up = sidebar.mouse_rows(mouse(MouseEventKind::Up(left), 7, 5), area, test_wall());
        assert_eq!(up, copied("bipa\n  ▾ Tab"));
        assert_eq!(drawn_rows(&mut sidebar).0, listed);

        assert_eq!(swept(&mut sidebar, area, (3, 4), (6, 4)), copied("bipa"));
        assert_eq!(drawn_rows(&mut sidebar).0, listed);

        sidebar.mouse_rows(mouse(MouseEventKind::Down(left), 10, 12), area, test_wall());
        let drag = |sidebar: &mut Sidebar, row| {
            sidebar.mouse_rows(
                mouse(MouseEventKind::Drag(left), 11, row),
                area,
                test_wall(),
            )
        };
        assert_eq!(drag(&mut sidebar, 12), Asked::Nothing);
        assert_eq!(drag(&mut sidebar, 13), Asked::Take);
    }

    #[test]
    fn a_sweep_shows_reversed_until_the_next_click() {
        let mut sidebar = searched();
        let area = Rect::new(0, 0, 32, 26);
        assert_eq!(reversed(&framed(&mut sidebar, area)), []);
        dragged(&mut sidebar, area, (7, 6), (9, 6));
        let cells = [(7, 6), (8, 6), (9, 6)];
        assert_eq!(reversed(&framed(&mut sidebar, area)), cells);

        let up = sidebar.mouse_rows(
            mouse(MouseEventKind::Up(MouseButton::Left), 9, 6),
            area,
            test_wall(),
        );
        assert_eq!(up, copied("a-p"));
        assert_eq!(reversed(&framed(&mut sidebar, area)), cells);
        sidebar.mouse_rows(mouse(MouseEventKind::Moved, 20, 13), area, test_wall());
        sidebar.hear(searched().host.clone().unwrap());
        assert_eq!(reversed(&framed(&mut sidebar, area)), cells);
        sidebar.hear(first_view_is(1, "a-p-i-y"));
        assert_eq!(reversed(&framed(&mut sidebar, area)), cells);

        sidebar.unsweep();
        assert_eq!(reversed(&framed(&mut sidebar, area)), []);
    }

    fn first_view_is(id: u32, command: &str) -> Host {
        let mut sessions = searched_sessions();
        let first = &mut sessions[0].views[0];
        first.id = id;
        first.command = Some(command.to_owned());
        host(sessions, Vec::new())
    }

    #[test]
    fn a_sweep_goes_once_the_text_moves_from_under_it() {
        let area = Rect::new(0, 0, 32, 26);
        let more_rows = || {
            let views = vec![view(1, 0, "/w/a", "a-p-i-x"), view(2, 1, "/w/b", "b")];
            host(vec![session("bipa", 10, views)], Vec::new())
        };
        let branch_too = || {
            let mut listed = searched().host.clone().unwrap();
            let (statuses, pulls) = (&mut listed.git_statuses, &mut listed.pull_requests);
            checked_out(statuses, pulls, "/w/a", "main", None);
            listed
        };
        let moves: [&dyn Fn(&mut Sidebar); 7] = [
            &|sidebar| {
                sidebar.mouse_rows(mouse(MouseEventKind::ScrollDown, 7, 5), area, test_wall());
            },
            &|sidebar| {
                sidebar.hear(more_rows());
            },
            &|sidebar| {
                sidebar.hear(first_view_is(9, "other"));
            },
            &|sidebar| {
                noted(sidebar, &"other".repeat(120));
            },
            &|sidebar| {
                sidebar.hear(branch_too());
            },
            &|sidebar| {
                framed(sidebar, Rect::new(0, 0, 28, 26));
            },
            &|sidebar| {
                sidebar.collapse_rows(area);
                sidebar.draw_collapsed_rows(&mut Buffer::empty(area), area);
            },
        ];
        for (case, moved) in moves.iter().enumerate() {
            let mut sidebar = searched();
            noted(&mut sidebar, "first");
            framed(&mut sidebar, area);
            assert_eq!(swept(&mut sidebar, area, (7, 6), (9, 6)), copied("a-p"));
            moved(&mut sidebar);
            assert_eq!(reversed(&framed(&mut sidebar, area)), [], "case {case}");
        }
    }

    #[test]
    fn a_sweep_stays_while_only_the_notes_below_it_change() {
        let area = Rect::new(0, 0, 32, 26);
        let mut sidebar = searched();
        noted(&mut sidebar, "first");
        framed(&mut sidebar, area);
        assert_eq!(swept(&mut sidebar, area, (7, 6), (9, 6)), copied("a-p"));
        let cells = [(7, 6), (8, 6), (9, 6)];
        let now = moment(160_000);
        sidebar.copied(&Copied::text(&excerpt("a-p")));
        assert_eq!(reversed(&framed(&mut sidebar, area)), cells);
        noted(&mut sidebar, "other");
        assert_eq!(reversed(&framed(&mut sidebar, area)), cells);
        sidebar.focus(Keys::Sidebar, test_wall());
        sidebar.key(&char(' '), now);
        sidebar.key(&char('t'), now);
        assert_eq!(
            reversed(&framed(&mut sidebar, area)),
            cells,
            "the menu is below it"
        );
    }

    #[test]
    fn a_sweep_over_a_note_goes_once_another_note_moves_it() {
        let area = Rect::new(0, 0, 32, 26);
        let mut sidebar = searched();
        noted(&mut sidebar, "first");
        framed(&mut sidebar, area);
        assert_eq!(swept(&mut sidebar, area, (1, 25), (5, 25)), copied("image"));
        assert_eq!(reversed(&framed(&mut sidebar, area)).len(), 5);
        sidebar.filing(1, "lune");
        assert_eq!(reversed(&framed(&mut sidebar, area)), []);
    }

    #[test]
    fn a_sweep_let_go_otherwise_copies_nothing() {
        let area = Rect::new(0, 0, 32, 26);
        let esc = KeyEvent::from(KeyCode::Esc);
        let lets_go: [&dyn Fn(&mut Sidebar); 2] = [
            &|sidebar| {
                sidebar.key(&esc, moment(160_000));
            },
            &|sidebar| {
                sidebar.mouse_rows(mouse(MouseEventKind::Moved, 9, 6), area, test_wall());
            },
        ];
        for (case, let_go) in lets_go.iter().enumerate() {
            let mut sidebar = searched();
            noted(&mut sidebar, "far");
            framed(&mut sidebar, area);
            dragged(&mut sidebar, area, (7, 6), (9, 6));
            let_go(&mut sidebar);
            assert!(!sidebar.pressed(), "case {case}");
            assert!(sidebar.image_going.is_some(), "case {case}");
            assert_eq!(reversed(&framed(&mut sidebar, area)), [], "case {case}");
            let up = sidebar.mouse_rows(
                mouse(MouseEventKind::Up(MouseButton::Left), 9, 6),
                area,
                test_wall(),
            );
            assert_eq!(up, Asked::Nothing, "case {case}");
        }
    }

    #[test]
    fn a_sweep_has_each_note_as_it_was_said() {
        let mut sidebar = searched();
        let area = Rect::new(0, 0, 32, 26);
        let far = "a-machine-whose-name-runs-on-past-the-sidebar-s-edge";
        noted(&mut sidebar, far);
        framed(&mut sidebar, area);
        let said = format!(" image on its way to {far}");
        assert_eq!(swept(&mut sidebar, area, (0, 23), (30, 25)), copied(&said));
    }

    #[test]
    fn a_sweep_has_a_text_cut_short_whole() {
        let long = "a-text-too-long-for-the-sidebar";
        let views = vec![view(1, 1, "/w/a", long)];
        let mut local = host(vec![session(long, 10, views)], Vec::new());
        let (statuses, pulls) = (&mut local.git_statuses, &mut local.pull_requests);
        checked_out(
            statuses,
            pulls,
            "/w/a",
            long,
            Some((open_pull_state(false), LINK)),
        );
        local.remotes = vec![remote("me@a-host-too-long-for-the-sidebar", down(100))];
        let mut sidebar = fresh();
        sidebar.edit(|state| state.this = long.to_owned());
        sidebar.hear(local);
        let area = Rect::new(0, 0, 24, 14);
        framed(&mut sidebar, area);
        for (line, from, whole) in [
            (2, 5, long.to_owned()),
            (4, 3, long.to_owned()),
            (6, 7, format!("{long} !246")),
            (7, 7, long.to_owned()),
            (
                9,
                5,
                "me@a-host-too-long-for-the-sidebar · unreachable 1m".to_owned(),
            ),
        ] {
            assert_eq!(
                swept(&mut sidebar, area, (from, line), (22, line)),
                copied(&whole)
            );
        }
        assert_eq!(swept(&mut sidebar, area, (7, 7), (11, 7)), copied("a-tex"));

        sidebar.mouse_rows(mouse(MouseEventKind::ScrollDown, 7, 5), area, test_wall());
        framed(&mut sidebar, area);
        assert_eq!(swept(&mut sidebar, area, (7, 4), (22, 4)), copied(long));
    }

    #[test]
    fn a_sweep_finds_the_cut_past_a_halfwidth_sound_mark() {
        let long = "\u{ff8a}\u{ff9e}-a-text-too-long-for-the-sidebar";
        let mut sidebar = fresh();
        sidebar.hear(host(
            vec![session("s", 10, vec![view(1, 1, "/w/a", long)])],
            Vec::new(),
        ));
        let area = Rect::new(0, 0, 24, 14);
        framed(&mut sidebar, area);
        assert_eq!(swept(&mut sidebar, area, (7, 6), (22, 6)), copied(long));
    }

    #[test]
    fn a_sweep_has_no_control_character_of_what_a_cut_took() {
        let command = "make a-target-too-long-for-the-sidebar\x07echo\x1b[201~end";
        let mut sidebar = fresh();
        sidebar.hear(host(
            vec![session("s", 10, vec![view(1, 1, "/w/a", command)])],
            Vec::new(),
        ));
        let area = Rect::new(0, 0, 24, 14);
        framed(&mut sidebar, area);
        let whole = "make a-target-too-long-for-the-sidebarecho[201~end";
        assert_eq!(swept(&mut sidebar, area, (7, 6), (22, 6)), copied(whole));
    }

    #[test]
    fn a_project_held_on_the_edge_scrolls_the_rows() {
        let mut sidebar = searched();
        let area = Rect::new(0, 0, 32, 8);
        let first = |sidebar: &mut Sidebar| screen(sidebar, true, 32, 8)[HEADER].clone();
        assert_eq!(first(&mut sidebar), " ▾ \u{f108} MAC");
        let left = MouseButton::Left;
        sidebar.mouse_rows(mouse(MouseEventKind::Down(left), 10, 4), area, test_wall());
        sidebar.mouse_rows(mouse(MouseEventKind::Drag(left), 10, 6), area, test_wall());
        let tick = |sidebar: &mut Sidebar, millis: u64| {
            let _ = sidebar.ticked(moment(160_000 + millis), true);
            first(sidebar)
        };
        assert!(sidebar.scrolling());
        let mut firsts = vec![tick(&mut sidebar, 0), tick(&mut sidebar, 30)];
        firsts.push(tick(&mut sidebar, 60));
        for millis in (120..=1200).step_by(60) {
            firsts.push(tick(&mut sidebar, millis));
        }
        let end = sidebar.scrolling();
        sidebar.mouse_rows(mouse(MouseEventKind::Drag(left), 10, 3), area, test_wall());
        let lifted = [
            "",
            "",
            " ● notes",
            "  ▾ Tab #1",
            "     \u{e795} me/Documents",
        ];
        assert_eq!(firsts[..5], lifted, "one line a SCROLL");
        assert_eq!(firsts[13..15], ["", " ● bipa"], "bipa carried along");
        assert!(!end, "it stops at the last row");
        assert_eq!(tick(&mut sidebar, 1260), "       a-p-i-x");
    }

    fn remote(destination: &str, reached: Reached) -> api::Remote {
        api::Remote {
            destination: destination.to_owned(),
            reached: Some(reached),
        }
    }

    fn up(sessions: Vec<Session>, agents: Vec<Agent>) -> Reached {
        Reached::Host(remote::Host {
            git_statuses: Vec::new(),
            agents,
            unread: 0,
            pull_requests: Vec::new(),
            issues: Vec::new(),
            unread_files: Vec::new(),
            sayings: Vec::new(),
            projects: Some(projects_of(sessions)),
            id: 0,
            watched_reviews: Vec::new(),
        })
    }

    fn down(since: i64) -> Reached {
        Reached::Unreached(remote::Unreached {
            since: Some(Timestamp {
                seconds: since,
                nanos: 0,
            }),
            why: "it ended before it reached luned (exit status: 255)".to_owned(),
            stopped: Some(remote::unreached::Stopped::Ended(
                remote::unreached::Ended { code: Some(255) },
            )),
            projects: None,
            ssh_said: Some("ssh: Could not resolve hostname vps".to_owned()),
        })
    }

    fn nixos() -> Destination {
        "nixos".parse().unwrap()
    }

    fn machines() -> Host {
        machines_with(Vec::new(), Vec::new())
    }

    fn machines_with(here: Vec<Session>, there: Vec<Session>) -> Host {
        let main = session("main", 20, vec![view(1, 0, "/w/b", "claude")]);
        let nixos = up(
            [main].into_iter().chain(there).collect(),
            vec![agent("main", 1, Status::Waiting, Some("fix"))],
        );
        let main = session("main", 10, vec![view(1, 0, "/w/a", "fish")]);
        Host {
            remotes: vec![
                remote("nixos", nixos),
                remote("me@vps", down(100)),
                remote("pi", Reached::Reaching(())),
            ],
            ..host([main].into_iter().chain(here).collect(), Vec::new())
        }
    }

    #[test]
    fn each_machine_is_a_row_with_its_projects_under_it_this_one_s_first() {
        let mut sidebar = fresh();
        sidebar.hear(machines());
        assert_eq!(
            screen(&mut sidebar, false, 32, 17),
            [
                " ☾ lune  2 projects         ●1",
                "",
                " ▾ \u{f108} MAC",
                "",
                " ● main",
                "  ▾ Tab #1",
                "     \u{e795} w/a",
                "",
                " ▾ \u{f108} NIXOS                  ●1",
                "",
                " ● main                     ●1",
                "  ▾ Tab #1                  ●1",
                "   ● \u{ec82} fix                  1m",
                "",
                " ▸ \u{f108} ME@VPS · unreachable   1m",
                "",
                " ▸ \u{f108} PI · reaching…",
            ]
        );
        let buffer = drawn(&mut sidebar, false, 32, 17);
        let dim = |y: u16| buffer[(3, y)].modifier.contains(Modifier::DIM);
        assert_eq!((dim(8), dim(14)), (false, true));
    }

    #[test]
    fn the_blank_line_above_a_machine_is_no_row_s() {
        let mut sidebar = fresh();
        sidebar.hear(machines());
        sidebar.focus(Keys::Sidebar, test_wall());
        let area = Rect::new(0, 0, 32, 28);
        let nixos_machine = Machine::Remote(nixos());
        let vps = Machine::Remote("me@vps".parse().unwrap());
        let mac_view = Spot::Local(view_of("main", 10, 1));
        let nixos_project = Spot::Remote(nixos(), Place::Session(listed("main", 20)));
        let nixos_view = Spot::Remote(nixos(), view_of("main", 20, 1));

        sidebar.light(mac_view.clone());
        let lines = screen(&mut sidebar, true, area.width, area.height);
        assert_eq!(
            lines[6..9],
            [
                "     \u{e795} w/a",
                "",
                " ▾ \u{f108} NIXOS                  ●1"
            ]
        );
        for column in [1, 10] {
            assert_eq!(
                click(&mut sidebar, column, 7, area),
                Asked::Take,
                "{column}"
            );
            assert!(!sidebar.folds.contains(Fold::Machine(&nixos_machine)));
            assert_eq!(sidebar.lit_spot(), Some(&mac_view));
        }
        let down = mouse(MouseEventKind::Down(MouseButton::Left), 10, 7);
        assert_eq!(sidebar.mouse_rows(down, area, test_wall()), Asked::Nothing);
        let drag = mouse(MouseEventKind::Drag(MouseButton::Left), 10, 4);
        assert_eq!(sidebar.mouse_rows(drag, area, test_wall()), Asked::Nothing);
        sidebar.let_go();

        type_in(&mut sidebar, "j");
        assert_eq!(sidebar.lit_spot(), Some(&nixos_project));
        type_in(&mut sidebar, "k");
        assert_eq!(sidebar.lit_spot(), Some(&mac_view));

        sidebar.light(nixos_view.clone());
        type_in(&mut sidebar, "j");
        assert_eq!(sidebar.lit_spot(), Some(&Spot::Machine(vps.clone())));
        let buffer = drawn(&mut sidebar, true, area.width, area.height);
        assert_eq!(buffer[(1, 14)].bg, LIT);
        assert_ne!(buffer[(1, 13)].bg, LIT);
        assert_ne!(buffer[(1, 13)].bg, RESTING);
        type_in(&mut sidebar, "k");
        assert_eq!(sidebar.lit_spot(), Some(&nixos_view));

        sidebar.edit(|state| {
            assert_eq!(
                state.folds.set(Fold::Machine(&nixos_machine), true),
                FoldSet::Changed
            );
            state.rebuild(test_wall());
        });
        sidebar.light(mac_view.clone());
        type_in(&mut sidebar, "j");
        assert_eq!(sidebar.lit_spot(), Some(&Spot::Machine(nixos_machine)));
        let buffer = drawn(&mut sidebar, true, area.width, area.height);
        assert_eq!(buffer[(1, 8)].bg, LIT);
        assert_ne!(buffer[(1, 7)].bg, LIT);
        type_in(&mut sidebar, "k");
        assert_eq!(sidebar.lit_spot(), Some(&mac_view));
    }

    #[test]
    fn a_machine_folds_its_projects_away_and_unfolds_them() {
        let mut sidebar = fresh();
        sidebar.hear(machines());
        sidebar.focus(Keys::Sidebar, test_wall());
        let nixos_machine = Machine::Remote(nixos());
        let header = Spot::Machine(nixos_machine.clone());
        let project = Spot::Remote(nixos(), Place::Session(listed("main", 20)));
        sidebar.light(Spot::Remote(nixos(), view_of("main", 20, 1)));
        type_in(&mut sidebar, "hh");
        assert_eq!(sidebar.lit_spot().cloned(), Some(project.clone()));
        assert!(!sidebar.folds.contains(Fold::Machine(&nixos_machine)));
        type_in(&mut sidebar, "h");
        assert!(sidebar.folds.contains(Fold::Machine(&nixos_machine)));
        assert_eq!(sidebar.lit_spot().cloned(), Some(header.clone()));
        let folded = [
            " ▾ \u{f108} MAC",
            "",
            " ● main",
            "  ▾ Tab #1",
            "     \u{e795} w/a",
            "",
            " ▸ \u{f108} NIXOS                  ●1",
            "",
            " ▸ \u{f108} ME@VPS · unreachable   1m",
            "",
            " ▸ \u{f108} PI · reaching…",
        ];
        assert_eq!(screen(&mut sidebar, false, 32, 14)[2..13], folded);
        assert!(
            sidebar.row_of(&project).is_none(),
            "its projects go with it"
        );
        assert!(!sidebar.folds.contains(Fold::Machine(&Machine::Local)));

        type_in(&mut sidebar, "l");
        assert!(!sidebar.folds.contains(Fold::Machine(&nixos_machine)));
        assert!(sidebar.row_of(&project).is_some());
        sidebar.light(header.clone());
        let enter = KeyEvent::new(KeyCode::Enter, KeyModifiers::NONE);
        assert_eq!(sidebar.key(&enter, moment(160_000)), Asked::Nothing);
        assert!(sidebar.folds.contains(Fold::Machine(&nixos_machine)));
        let area = Rect::new(0, 0, 32, 14);
        assert_eq!(click(&mut sidebar, 20, 8, area), Asked::Take);
        assert!(!sidebar.folds.contains(Fold::Machine(&nixos_machine)));
        assert_eq!(click(&mut sidebar, 20, 2, area), Asked::Take);
        assert!(sidebar.folds.contains(Fold::Machine(&Machine::Local)));
        let lines = screen(&mut sidebar, false, 32, 14);
        assert_eq!(lines[2], " ▸ \u{f108} MAC");
        assert_eq!(lines[3], "");
        assert_eq!(lines[4], " ▾ \u{f108} NIXOS                  ●1");

        let vps = Machine::Remote("me@vps".parse().unwrap());
        sidebar.light(Spot::Machine(vps.clone()));
        sidebar.key(&enter, moment(160_000));
        assert!(!sidebar.folds.contains(Fold::Machine(&vps)));
        assert_eq!(
            sidebar.lit_spot(),
            Some(&Spot::Machine(vps)),
            "it has no projects to fold"
        );
    }

    #[test]
    fn a_machine_s_fold_goes_once_it_lists_no_projects() {
        let mut sidebar = fresh();
        let folded = |sidebar: &Sidebar| {
            [Machine::Local, Machine::Remote(nixos())]
                .map(|machine| sidebar.folds.contains(Fold::Machine(&machine)))
        };
        sidebar.hear(machines());
        sidebar.edit(|state| {
            let _ = state.folds.set(Fold::Machine(&Machine::Local), true);
            let _ = state
                .folds
                .set(Fold::Machine(&Machine::Remote(nixos())), true);
        });
        sidebar.hear(machines());
        assert_eq!(folded(&sidebar), [true, true]);
        let none = up(Vec::new(), Vec::new());
        sidebar.hear(Host {
            remotes: vec![remote("nixos", none)],
            ..host(Vec::new(), Vec::new())
        });
        assert_eq!(folded(&sidebar), [false, false]);
        sidebar.hear(machines());
        let lines = screen(&mut sidebar, false, 32, 14);
        assert_eq!(lines[2], " ▾ \u{f108} MAC");
        assert_eq!(lines[7], "");
        assert_eq!(lines[8], " ▾ \u{f108} NIXOS                  ●1");
    }

    #[test]
    fn a_machine_s_fold_no_lune_saw_go_goes_on_the_first_listing() {
        let mut sidebar = fresh();
        sidebar.edit(|state| {
            let _ = state.folds.set(Fold::Machine(&Machine::Local), true);
        });
        sidebar.hear(host(Vec::new(), Vec::new()));
        assert!(!sidebar.folds.contains(Fold::Machine(&Machine::Local)));
        sidebar.hear(host(vec![session("x", 10, Vec::new())], Vec::new()));
        let lines = screen(&mut sidebar, false, 32, 6);
        assert_eq!(lines[2..5], [" ▾ \u{f108} MAC", "", " ● x"]);
    }

    #[test]
    fn h_folds_a_view_s_worktree_then_its_project_and_l_unfolds() {
        let mut sidebar = fresh();
        sidebar.hear(machines());
        sidebar.focus(Keys::Sidebar, test_wall());
        let machine = Machine::Remote(nixos());
        let (main, tab) = (ProjectId::of(20).unwrap(), tab_of(20, 0));
        let fix = view_of("main", 20, 1);
        sidebar.light(Spot::Remote(nixos(), fix));
        type_in(&mut sidebar, "h");
        assert!(sidebar.folds.contains(Fold::Worktree(&machine, tab)));
        assert!(!sidebar.folds.contains(Fold::Project(&machine, main)));
        let place = WorktreePlace {
            project: project_row("main", 20),
            worktree: tab,
        };
        assert_eq!(
            sidebar.lit_spot(),
            Some(&Spot::Remote(nixos(), Place::Worktree(place)))
        );
        type_in(&mut sidebar, "h");
        assert!(sidebar.folds.contains(Fold::Project(&machine, main)));
        let project = Spot::Remote(nixos(), Place::Session(listed("main", 20)));
        assert_eq!(sidebar.lit_spot().cloned(), Some(project));
        assert!(!folded(&sidebar, "main"), "this machine's main folds apart");
        type_in(&mut sidebar, "l");
        assert!(!sidebar.folds.contains(Fold::Project(&machine, main)));
        assert!(sidebar.folds.contains(Fold::Worktree(&machine, tab)));
    }

    #[test]
    fn flash_on_a_far_folded_project_unfolds_it_there_and_not_here() {
        let now = moment(160_000);
        let mut sidebar = fresh();
        sidebar.hear(machines());
        sidebar.place(Rect::new(0, 0, 34, 24));
        sidebar.focus(Keys::Sidebar, now.system);
        let far = Machine::Remote(nixos());
        let (here_main, far_main) = (ProjectId::of(10).unwrap(), ProjectId::of(20).unwrap());
        sidebar.edit(|state| {
            let _ = state
                .folds
                .set(Fold::Project(&Machine::Local, here_main), true);
            let _ = state.folds.set(Fold::Project(&far, far_main), true);
            state.rebuild(now.system);
        });

        assert!(sidebar.open_flash(&flash::RightTiles::empty()));
        let session = sidebar.flash().expect("flash session is active");
        let here_id = flash::TargetId::Project(Machine::Local, here_main);
        let far_id = flash::TargetId::Project(far.clone(), far_main);
        assert!(
            session.label_of(&here_id).is_some(),
            "this machine's folded main is labelled"
        );
        let Some(flash::Badge::One(far_key)) = session.label_of(&far_id) else {
            panic!("the far folded main gets its own single-letter label");
        };
        assert_eq!(sidebar.key(&char(far_key.as_char()), now), Asked::Take);

        assert!(
            !sidebar.folds.contains(Fold::Project(&far, far_main)),
            "the far main unfolds"
        );
        assert!(
            sidebar
                .folds
                .contains(Fold::Project(&Machine::Local, here_main)),
            "this machine's main stays folded"
        );
        assert_eq!(
            sidebar.lit_spot().cloned(),
            Some(Spot::Remote(nixos(), Place::Session(listed("main", 20)))),
            "the cursor lands on the far project's row"
        );
    }

    #[test]
    fn space_g_r_on_a_far_row_rebases_there_and_g_g_still_goes_to_the_first_row() {
        let mut host = machines();
        let Reached::Host(there) = host.remotes[0].reached.as_mut().unwrap() else {
            panic!("nixos is reached");
        };
        let name = Said::new("fix".to_owned()).expect("a branch's name");
        let head = Head::Branch {
            name,
            upstream: None,
            changed: None,
        };
        let repository = Said::new("/w".to_owned());
        let stashes = 0;
        let status = GitStatus::Checkout {
            repository,
            head,
            changes: Changes::default(),
            stashes,
        };
        there.git_statuses.push(status.to_api("/w/b"));
        let mut sidebar = fresh();
        sidebar.hear(host);
        sidebar.focus(Keys::Sidebar, test_wall());
        let place = view_place("main", 20, 0, 1);
        let spot = Spot::Remote(nixos(), Place::View(place));
        sidebar.light(spot.clone());
        let now = moment(160_000);
        assert_eq!(sidebar.key(&char('g'), now - PAUSE), Asked::Nothing);
        assert_eq!(
            clicks(&mut sidebar, 18),
            [
                (format!("─ Go {}", "─".repeat(26)), None),
                (" g  First row".to_owned(), Some(on_legend('g'))),
            ]
        );
        sidebar.key(&KeyEvent::from(KeyCode::Esc), now);
        type_in(&mut sidebar, " g");
        let dir = Dir::parse("/w/b").unwrap();
        let on = Machine::Remote(nixos());
        let number = sidebar.open().expect("the menu").number();
        let branch = Said::new("fix".to_owned()).unwrap();
        assert_eq!(
            sidebar.key(&char('r'), now),
            Asked::Rebase {
                menu: number,
                on,
                dir,
                branch
            }
        );
        assert!(open_waiting(&sidebar).is_some_and(WaitingMenu::rebasing));
        let rebased = rebases::Rebased {
            branch: Said::new("fix".to_owned()).unwrap(),
            onto: Said::new("origin/main".to_owned()).unwrap(),
            came: rebases::Came::Already,
        };
        assert_eq!(sidebar.rebased(number, Ok(rebased)), Asked::Nothing);
        assert!(sidebar.open().is_none());
        assert_eq!(
            sidebar.notices.newest(),
            Some("menu: fix is on origin/main already")
        );

        sidebar.key(&char('g'), now);
        sidebar.key(&char('g'), now);
        assert!(sidebar.open().is_none(), "g g opens no menu");
        assert_ne!(
            sidebar.lit_spot().cloned(),
            Some(spot),
            "g g goes to the first row"
        );
    }

    #[test]
    fn space_w_m_on_a_far_row_goes_by_that_machine_and_a_note_says_what_stays() {
        let mut host = machines();
        let Reached::Host(there) = host.remotes[0].reached.as_mut().unwrap() else {
            panic!("nixos is reached");
        };
        let name = Said::new("fix".to_owned()).expect("a branch's name");
        let head = Head::Branch {
            name,
            upstream: None,
            changed: None,
        };
        let repository = Said::new("/w".to_owned());
        let stashes = 0;
        let status = GitStatus::Checkout {
            repository,
            head,
            changes: Changes::default(),
            stashes,
        };
        there.git_statuses.push(status.to_api("/w/b"));
        let mut sidebar = fresh();
        sidebar.hear(host);
        sidebar.focus(Keys::Sidebar, test_wall());
        let place = view_place("main", 20, 0, 1);
        let place = Place::View(place);
        sidebar.light(Spot::Remote(nixos(), place));
        let now = moment(160_000);
        let on = Machine::Remote(nixos());
        type_in(&mut sidebar, " w");
        let number = sidebar.open().expect("the menu").number();
        let dir = Dir::parse("/w/b").unwrap();
        let asks = Asked::Prunes {
            menu: number,
            on: on.clone(),
            dir: dir.clone(),
        };
        assert_eq!(sidebar.key(&char('m'), now), asks);
        let goes = prunes::Goes {
            folder: Dir::parse("/w/one").unwrap(),
            branch: prunes::ShortBranch::parse("one").unwrap(),
            head: lune_domain::flows::GitOid::parse("abcabcabcabcabcabcabcabcabcabcabcabcabca")
                .unwrap(),
            number: github::PullNumber::of(1).unwrap(),
            pushed: prunes::Pushed::Nowhere,
            bytes: None,
        };
        let plan = prunes::Plan {
            repository: "/w".to_owned(),
            goes: vec![goes.clone()],
            kept: Vec::new(),
            unasked: Vec::new(),
        };
        assert_eq!(
            sidebar.prunes(number.next(), Ok(plan.clone())),
            Asked::Nothing
        );
        assert_eq!(sidebar.prunes(number, Ok(plan.clone())), Asked::Nothing);
        let deletes = Asked::Prune {
            menu: number,
            on,
            dir,
            agreed: plan.deletes(),
        };
        assert_eq!(sidebar.key(&char('y'), now), deletes);
        assert!(open_waiting(&sidebar).is_some_and(WaitingMenu::pruning));
        let changed = Ok(prunes::Pruned::Changed(plan.clone()));
        assert_eq!(sidebar.pruned(number, changed.clone()), Asked::Nothing);
        assert!(!open_waiting(&sidebar).is_some_and(WaitingMenu::pruning));
        assert_eq!(sidebar.key(&char('y'), now), deletes);
        sidebar.key(&KeyEvent::from(KeyCode::Esc), now);
        assert_eq!(sidebar.pruned(number, changed), Asked::Nothing);
        let note = "menu: nothing deleted: what would go changed";
        assert_eq!(sidebar.notices.newest(), Some(note));
        type_in(&mut sidebar, " w");
        let number = sidebar.open().expect("the menu").number();
        sidebar.key(&char('m'), now);
        sidebar.prunes(number, Ok(plan.clone()));
        sidebar.key(&char('y'), now);
        let came = prunes::Came::Stays("it has a view".to_owned());
        let stays = prunes::Outcome {
            folder: goes.folder.into(),
            came,
        };
        assert_eq!(
            sidebar.pruned(number, Ok(prunes::Pruned::Went(vec![stays]))),
            Asked::Nothing
        );
        assert!(sidebar.open().is_none());
        let note = "menu: deleted 0 of 1 worktrees; one stays: it has a view";
        assert_eq!(sidebar.notices.newest(), Some(note));
        assert_eq!(
            sidebar.pruned(
                number,
                Err(prunes::Unpruned::Refused("pool is full".to_owned()))
            ),
            Asked::Nothing
        );
        assert_eq!(
            sidebar.notices.newest(),
            Some("menu: nothing deleted: pool is full")
        );
        assert_eq!(
            sidebar.pruned(
                number,
                Err(prunes::Unpruned::InDoubt("timed out".to_owned()))
            ),
            Asked::Nothing
        );
        assert_eq!(
            sidebar.notices.newest(),
            Some("menu: it may have deleted some worktrees: timed out")
        );
        type_in(&mut sidebar, " w");
        let number = sidebar.open().expect("the menu").number();
        sidebar.key(&char('m'), now);
        sidebar.focus(Keys::Terminal, test_wall());
        assert_eq!(sidebar.prunes(number, Ok(plan)), Asked::Nothing);
        assert!(sidebar.modes.working_is_empty());
        let note = "menu: nothing deleted: the menu closed before you said yes; w m asks again";
        assert_eq!(sidebar.notices.newest(), Some(note));
    }

    #[test]
    fn a_pasted_pull_request_goes_to_its_worktree_on_the_row_s_machine_first_then_on_any() {
        let link = "https://github.com/lorenzolfm/lune/pull/5";
        let pulled = |dir: &str| {
            let mut pull_requests = Vec::new();
            let pull = Some((open_pull_state(false), link));
            checked_out(&mut Vec::new(), &mut pull_requests, dir, "feat", pull);
            pull_requests
        };
        let mut host = machines();
        let views = vec![view(1, 0, "/w/b", "claude")];
        let mut nixos_host = up(vec![session("main", 20, views)], Vec::new());
        if let Reached::Host(far) = &mut nixos_host {
            far.pull_requests = pulled("/w/b");
        }
        host.remotes[0] = remote("nixos", nixos_host);
        let (here, there) = (project_row("main", 10), project_row("main", 20));
        let here = Place::Worktree(WorktreePlace {
            project: here,
            worktree: tab_of(10, 0),
        });
        let there = Place::Worktree(WorktreePlace {
            project: there,
            worktree: tab_of(20, 0),
        });
        let mut sidebar = fresh();
        sidebar.hear(host.clone());
        sidebar.focus(Keys::Sidebar, test_wall());
        sidebar.light(Spot::Local(view_of("main", 10, 1)));
        let far = Asked::Go {
            on: Machine::Remote(nixos()),
            place: there.clone(),
        };
        assert_eq!(sidebar.paste(link, test_wall()), far);

        host.pull_requests = pulled("/w/a");
        sidebar.hear(host);
        sidebar.light(Spot::Local(view_of("main", 10, 1)));
        assert_eq!(
            sidebar.paste(link, test_wall()),
            Asked::Go {
                on: Machine::Local,
                place: here
            }
        );
        sidebar.light(Spot::Remote(nixos(), view_of("main", 20, 1)));
        assert_eq!(sidebar.paste(link, test_wall()), far);
    }

    #[test]
    fn another_machine_s_rows_go_there_and_open_there() {
        let mut sidebar = fresh();
        let area = Rect::new(0, 0, 32, 32);
        sidebar.place_rows(area);
        let mut host = machines();
        host.remotes[0] = remote(
            "nixos",
            up(
                vec![session("main", 20, vec![view(1, 0, "/w/b", "claude")])],
                vec![agent("main", 1, Status::Idle, Some("fix"))],
            ),
        );
        sidebar.hear(host);
        sidebar.focus(Keys::Sidebar, test_wall());
        type_in(&mut sidebar, "Gkk");
        let fix = view_of("main", 20, 1);
        let go_there = Asked::Go {
            on: Machine::Remote(nixos()),
            place: fix.clone(),
        };
        let show_there = Asked::Show {
            on: Machine::Remote(nixos()),
            place: fix,
        };
        let enter = KeyEvent::new(KeyCode::Enter, KeyModifiers::NONE);
        assert_eq!(sidebar.key(&enter, moment(160_000)), go_there);
        type_in(&mut sidebar, " t");
        let on = Machine::Remote(nixos());
        let dir = directory("/w/b");
        let folder = Box::new(Folder {
            dir,
            branch: None,
            repository: None,
            pull_request: None,
            issue: None,
        });
        let row = ViewRow {
            key: terminal_key(20, 1),
            ran: Ran::Unhooked,
            shelved: Some(ShelvedTerminal {
                id: view_id_in(20, 1),
                folder,
                has_agent: true,
            }),
        };
        let menu = sidebar.open().expect("the menu");
        assert_eq!(menu.context().machine(), &on);
        assert_eq!(menu.context().view_row(), Some(&row));
        let (project, beside) = (listed("main", 20).project(), view_key(20, 1));
        let opens = Opens::Shell;
        let asked = Asked::Open {
            asking: Held::Open,
            on: on.clone(),
            placing: Placing::Tab,
            project,
            beside,
            opens,
        };
        assert_eq!(sidebar.key(&char('t'), moment(160_000)), asked);
        assert!(sidebar.open().is_none());

        let lines = screen(&mut sidebar, true, area.width, area.height);
        assert_eq!(lines[12], "  •✓ \u{ec82} fix                  1m");
        assert_eq!(click(&mut sidebar, 10, 12, area), show_there);

        type_in(&mut sidebar, "u");
        let lines = screen(&mut sidebar, true, area.width, area.height);
        assert_eq!(lines[12], "   ✓ \u{ec82} fix                  1m");

        assert_eq!(
            sidebar.paste("https://github.com/lorenzolfm/lune/pull/5", test_wall()),
            Asked::Nothing
        );
        let pasted = sidebar.open().expect("pasted menu").context();
        assert_eq!(pasted.machine(), &on);
        assert_eq!(pasted.view_row(), Some(&row));
    }

    #[test]
    fn a_link_pasted_on_another_machine_s_row_makes_its_worktree_there() {
        let mut sidebar = fresh();
        let mut host = machines();
        let work = || session("work", 20, vec![view(3, 0, "/w/b", "fish")]);
        host.remotes[0] = remote("nixos", up(vec![work()], Vec::new()));
        sidebar.hear(host.clone());
        sidebar.focus(Keys::Sidebar, test_wall());
        sidebar.light(Spot::Remote(nixos(), Place::Session(listed("work", 20))));
        assert_eq!(
            sidebar.paste("https://github.com/lorenzolfm/lune/pull/5", test_wall()),
            Asked::Nothing
        );
        let number = sidebar.open().expect("the menu").number();
        let on = Machine::Remote(nixos());
        let link = Link::parse("https://github.com/lorenzolfm/lune/pull/5").unwrap();
        let worked = links::Worked {
            dir: directory("/w/b"),
            pull: None,
            here: false,
        };
        let worked = vec![Worked {
            place: terminal_place("work", 20, 0, 3),
            works: worked,
        }];
        let local = links::Worked {
            dir: directory("/w/a"),
            pull: None,
            here: false,
        };
        let local = vec![Worked {
            place: terminal_place("main", 10, 0, 1),
            works: local,
        }];
        let unreached = |name: &str| {
            let machine = Machine::Remote(name.parse().unwrap());
            (machine, Err(format!("luned does not reach {name} now")))
        };
        let others = vec![
            (Machine::Local, Ok(local)),
            unreached("me@vps"),
            unreached("pi"),
        ];
        let asked = Work::Link(link.clone());
        let wanted = Wanted::AsItIs;
        let (menu, on_it, work) = (number, on.clone(), asked);
        let pull = Asked::Pull {
            menu,
            on: on_it,
            work,
            wanted,
            worked,
            others,
        };
        assert_eq!(making_then(sidebar.key(&char('w'), moment(160_000))), pull);
        let at = At::Unopened;
        let folder = directory("/w/n/feat");
        let of_link = Readied::Link(link);
        let ready = Ready {
            at,
            folder,
            branch: None,
            moved_off: false,
            head_sha: None,
            work: of_link,
        };
        let asked = sidebar.pulled(
            number,
            Ok(Found {
                on: on.clone(),
                ready,
            }),
            Room::Free,
        );
        assert!(
            matches!(&asked, Asked::Make { on: there, .. } if *there == on),
            "{asked:?}"
        );
        assert_eq!(sidebar.finish_making(number), Some("!5".to_owned()));
    }

    #[test]
    fn a_link_found_on_another_machine_than_the_row_s_opens_there() {
        let mut sidebar = fresh();
        let mut host = machines();
        let work = own_session("work", 1, vec![view(3, 0, "/w/b", "fish")]);
        host.remotes[0] = remote("nixos", up(vec![work], Vec::new()));
        sidebar.hear(host);
        sidebar.focus(Keys::Sidebar, test_wall());
        sidebar.light(Spot::Local(view_of("main", 10, 1)));
        sidebar.key(&char('h'), moment(160_000));
        let place = WorktreePlace {
            project: project_row("main", 10),
            worktree: tab_of(10, 0),
        };
        assert_eq!(
            sidebar.lit_spot().cloned(),
            Some(Spot::Local(Place::Worktree(place)))
        );

        let nixos = Machine::Remote(nixos());
        let vps = Machine::Remote("me@vps".parse().unwrap());
        assert_eq!(
            sidebar.paste("https://github.com/lorenzolfm/lune/pull/5", test_wall()),
            Asked::Nothing
        );
        let number = sidebar.open().expect("the menu").number();
        let asked = making_then(sidebar.key(&char('r'), moment(160_000)));
        let Asked::Pull {
            on, wanted, others, ..
        } = asked
        else {
            panic!("no job for the key: {asked:?}");
        };
        assert_eq!(on, Machine::Local);
        assert_eq!(wanted, Wanted::AtHead);
        let works = links::Worked {
            dir: directory("/w/b"),
            pull: None,
            here: false,
        };
        let work = Worked {
            place: terminal_place("work", 1, 0, 3),
            works,
        };
        let unreached = |name: &str| Err(format!("luned does not reach {name} now"));
        let pi = Machine::Remote("pi".parse().unwrap());
        assert_eq!(
            others,
            [
                (nixos.clone(), Ok(vec![work])),
                (vps, unreached("me@vps")),
                (pi, unreached("pi")),
            ]
        );

        let link = Link::parse("https://github.com/lorenzolfm/lune/pull/5").unwrap();
        let at = At::Unopened;
        let folder = directory("/w/b/feat");
        let of_link = Readied::Link(link);
        let ready = Ready {
            at,
            folder,
            branch: None,
            moved_off: false,
            head_sha: None,
            work: of_link,
        };
        let asked = sidebar.pulled(
            number,
            Ok(Found {
                on: nixos.clone(),
                ready,
            }),
            Room::Free,
        );
        let there = |asked: &Asked| {
            matches!(
                asked,
                Asked::MakeAndStartFlow {
                    on,
                    start: FlowStart::Review { .. },
                    ..
                } if *on == nixos
            )
        };
        assert!(there(&asked), "{asked:?}");
    }

    #[test]
    fn a_link_pasted_on_a_machine_luned_does_not_reach_finds_nothing() {
        let mut sidebar = fresh();
        sidebar.hear(machines());
        sidebar.focus(Keys::Sidebar, test_wall());
        sidebar.light(Spot::Machine(Machine::Remote("me@vps".parse().unwrap())));
        assert_eq!(
            sidebar.paste("https://github.com/lorenzolfm/lune/pull/5", test_wall()),
            Asked::Nothing
        );
        assert!(sidebar.open().is_some());
        let Asked::ShowMaking {
            menu,
            focus: MakingFocus::TakeRight,
        } = sidebar.key(&char('w'), moment(160_000))
        else {
            panic!("the failed making is shown, and nothing is asked of luned");
        };
        assert!(sidebar.open().is_none());
        assert_eq!(
            unmade_why(&sidebar, menu).as_deref(),
            Some("lorenzolfm/lune!5: luned does not reach me@vps now")
        );
        assert!(sidebar.modes.working_is_empty());
        assert!(sidebar.making.is_empty());
    }

    #[test]
    fn d_d_on_an_agent_at_work_asks_and_only_y_says_yes() {
        let mut sidebar = fresh();
        let mut host = machines();
        let views = vec![view(1, 0, "/w/b", "claude"), view(2, 0, "/w/b", "fish")];
        let agents = vec![agent("main", 1, Status::Waiting, Some("fix"))];
        host.remotes[0] = remote("nixos", up(vec![session("main", 20, views)], agents));
        sidebar.hear(host);
        sidebar.focus(Keys::Sidebar, test_wall());
        sidebar.light(Spot::Remote(nixos(), view_of("main", 20, 1)));
        assert_eq!(sidebar.key(&char('d'), moment(160_000)), Asked::Nothing);
        assert_eq!(sidebar.key(&char('d'), moment(160_000)), Asked::Nothing);
        let held =
            KeyEvent::new_with_kind(KeyCode::Char('d'), KeyModifiers::NONE, KeyEventKind::Repeat);
        let keys = [(held, "a held second d"), (char('d'), "a third d")];
        for (key, said) in keys {
            assert_eq!(sidebar.key(&key, moment(160_000)), Asked::Nothing, "{said}");
            let lines = screen(&mut sidebar, true, 120, 16);
            let lines: Vec<&str> = lines.iter().map(|line| line.trim()).collect();
            assert!(
                lines.contains(&"Close the view? 1 agent, 1 waiting"),
                "{said} leaves the question asked: {lines:#?}"
            );
        }
        let there = Asked::Close {
            on: Machine::Remote(nixos()),
            act: Act::View(view_key(20, 1)),
            ticket: 1,
        };
        assert_eq!(sidebar.key(&char('y'), moment(160_000)), there);
        assert!(sidebar.open().is_none());
    }

    #[test]
    fn another_machine_s_view_and_worktree_close_there_by_their_agents() {
        let mut sidebar = fresh();
        let mut host = machines();
        let views = vec![view(1, 0, "/w/b", "claude"), view(2, 0, "/w/b", "fish")];
        let agents = vec![agent("main", 1, Status::Waiting, Some("fix"))];
        host.remotes[0] = remote("nixos", up(vec![session("main", 20, views)], agents));
        sidebar.hear(host);
        sidebar.focus(Keys::Sidebar, test_wall());
        sidebar.light(Spot::Remote(nixos(), view_of("main", 20, 1)));
        type_in(&mut sidebar, " t");
        assert_eq!(sidebar.key(&char('d'), moment(160_000)), Asked::Nothing);
        let lines = screen(&mut sidebar, true, 120, 16);
        let lines: Vec<&str> = lines.iter().map(|line| line.trim()).collect();
        assert!(
            lines.contains(&"Close the view? 1 agent, 1 waiting"),
            "{lines:#?}"
        );
        let act = Act::View(view_key(20, 1));
        let there = Asked::Close {
            on: Machine::Remote(nixos()),
            act,
            ticket: 1,
        };
        assert_eq!(sidebar.key(&char('y'), moment(160_000)), there);
        assert!(sidebar.open().is_none());
        let place = WorktreePlace {
            project: project_row("main", 20),
            worktree: tab_of(20, 0),
        };
        sidebar.light(Spot::Remote(nixos(), Place::Worktree(place.clone())));
        type_in(&mut sidebar, " w");
        assert_eq!(sidebar.key(&char('d'), moment(160_000)), Asked::Nothing);
        let lines = screen(&mut sidebar, true, 120, 16);
        let lines: Vec<&str> = lines.iter().map(|line| line.trim()).collect();
        assert!(
            lines.contains(&"Close the worktree? 1 agent, 1 waiting"),
            "{lines:#?}"
        );
        let act = Act::Worktree {
            worktree: place.worktree,
            views: vec![view_key(20, 1).key(), view_key(20, 2).key()],
            seen: vec![view_id_in(20, 1), view_id_in(20, 2)],
        };
        let on = Machine::Remote(nixos());
        assert_eq!(
            sidebar.key(&char('y'), moment(160_000)),
            Asked::Close { on, act, ticket: 2 }
        );
        assert!(sidebar.open().is_none());
    }

    #[test]
    fn a_close_on_a_machine_luned_no_longer_reaches_closes_nothing() {
        for answers in [true, false] {
            let mut sidebar = fresh();
            let mut host = machines();
            sidebar.hear(host.clone());
            sidebar.focus(Keys::Sidebar, test_wall());
            let (project, worktree) = (project_row("main", 20), tab_of(20, 0));
            let place = WorktreePlace { project, worktree };
            sidebar.light(Spot::Remote(nixos(), Place::Worktree(place)));
            type_in(&mut sidebar, " w");
            assert_eq!(sidebar.key(&char('d'), moment(160_000)), Asked::Nothing);
            host.remotes[0] = remote("nixos", down(100));
            sidebar.hear(host);
            if !answers {
                let _ = sidebar.lost("luned stopped".to_owned());
            }
            assert_eq!(sidebar.key(&char('y'), moment(160_000)), Asked::Nothing);
            let refused = Some("menu: luned does not reach nixos now");
            assert_eq!(sidebar.notices.newest(), refused, "answers: {answers}");
        }
    }

    #[test]
    fn the_picker_lists_the_machines_luned_reaches() {
        let mut sidebar = fresh();
        sidebar.hear(machines());
        let listing = sidebar.listing();
        let names = |runs: &Runs| {
            runs.agents
                .iter()
                .map(|seated| seated.label.clone())
                .collect()
        };
        assert_eq!(
            (listing.this.as_str(), names(&listing.local)),
            ("mac", Vec::<String>::new())
        );
        let remotes: Vec<_> = listing
            .remotes
            .iter()
            .map(|(at, runs)| (at, names(runs)))
            .collect();
        assert_eq!(remotes, [(&nixos(), vec!["fix".to_owned()])]);
        let each = listing.shelves.iter().map(|shelved| {
            let projects = shelved
                .projects
                .iter()
                .map(|housed| housed.project.listed().name());
            (
                shelved.on.clone(),
                shelved.away,
                projects.map(ToString::to_string).collect(),
            )
        });
        let main = || vec!["main".to_owned()];
        let far = |at: &str| Machine::Remote(at.parse().unwrap());
        let shelves: Vec<(Machine, Option<&str>, Vec<String>)> = each.collect();
        assert_eq!(
            shelves,
            [
                (Machine::Local, None, main()),
                (Machine::Remote(nixos()), None, main()),
                (far("me@vps"), Some("unreachable"), Vec::new()),
                (far("pi"), Some("reaching…"), Vec::new()),
            ]
        );
        sidebar.light(Spot::Machine(Machine::Remote(nixos())));
        assert_eq!(sidebar.on_header(), Some(Machine::Remote(nixos())));
        sidebar.light(Spot::Remote(nixos(), Place::Session(listed("main", 20))));
        assert_eq!(sidebar.on_header(), None);
    }

    #[test]
    fn the_picker_is_told_the_worktree_lune_shows_on_the_machine_it_sits_on() {
        let mut sidebar = fresh();
        sidebar.hear(machines());
        let there = listed("main", 20);
        let (on, project, worktree) = (Machine::Remote(nixos()), there.project(), tab_of(20, 0));
        let at = Sitting::Worktree {
            worktree,
            layout: SeatedLayout::Unlaid,
        };
        sidebar.sit(Seat { on, project, at }, test_wall());
        let project = ProjectRow::of(there);
        let place = WorktreePlace {
            project,
            worktree: tab_of(20, 0),
        };
        assert_eq!(
            sidebar.listing().shown,
            Some((Machine::Remote(nixos()), place))
        );
    }

    #[test]
    fn space_w_n_on_a_worktree_makes_a_branch_s_in_its_project_on_its_machine() {
        let mut sidebar = fresh();
        sidebar.hear(machines());
        sidebar.focus(Keys::Sidebar, test_wall());
        let tab = |id| WorktreePlace {
            project: project_row("main", id),
            worktree: tab_of(id, 0),
        };
        sidebar.light(Spot::Local(Place::Worktree(tab(10))));
        type_in(&mut sidebar, " w");
        let (project, branch) = (ProjectId::of(10).unwrap(), Branch::parse("feat").unwrap());
        let made = Asked::NewWorktree {
            on: Machine::Local,
            project,
            branch,
        };
        assert_eq!(branched(&mut sidebar, "feat"), made);
        sidebar.light(Spot::Remote(nixos(), Place::Worktree(tab(20))));
        type_in(&mut sidebar, " w");
        let (project, branch) = (ProjectId::of(20).unwrap(), Branch::parse("feat").unwrap());
        let far = Asked::NewWorktree {
            on: Machine::Remote(nixos()),
            project,
            branch,
        };
        assert_eq!(branched(&mut sidebar, "feat"), far);
    }

    #[test]
    fn space_w_n_in_a_folder_says_its_one_worktree_is_its_own_and_asks_no_branch() {
        let mut sidebar = fresh();
        let own = worktree_of(31, "notes", "/w/notes", &[]);
        let mut notes = a_project(8, "notes", Vec::new());
        notes.dir = "/w/notes".to_owned();
        notes.holds = Some(api::project::Holds::Folder(own));
        sidebar.heard(
            Host {
                projects: Some(kept(vec![notes])),
                ..host(Vec::new(), Vec::new())
            },
            SystemTime::UNIX_EPOCH,
        );
        sidebar.focus(Keys::Sidebar, test_wall());
        let worktree = WorktreeId::of(31).unwrap();
        let place = WorktreePlace {
            project: project_row("notes", 8),
            worktree,
        };
        sidebar.light(Spot::Local(Place::Worktree(place)));
        type_in(&mut sidebar, " w");
        assert_eq!(sidebar.key(&char('n'), moment(160_000)), Asked::Nothing);
        assert!(sidebar.open().is_none(), "no box asks for a branch");
        let said = sidebar.notices.newest();
        assert_eq!(
            said,
            Some("menu: notes is a folder, and its own is its one worktree")
        );
    }

    #[test]
    fn w_n_in_a_floating_menu_over_a_folder_toasts_its_error() {
        let mut sidebar = fresh();
        let own = worktree_of(31, "notes", "/w/notes", &[1]);
        let mut notes = a_project(8, "notes", Vec::new());
        notes.dir = "/w/notes".to_owned();
        notes.holds = Some(api::project::Holds::Folder(own));
        sidebar.heard(
            Host {
                projects: Some(kept(vec![notes])),
                ..host(Vec::new(), Vec::new())
            },
            SystemTime::UNIX_EPOCH,
        );
        let own = WorktreePlace {
            project: project_row("notes", 8),
            worktree: WorktreeId::of(31).unwrap(),
        };
        sit(
            &mut sidebar,
            &Place::View(ViewPlace::new(own, ViewKey::terminal(1))),
        );
        float_a_menu(&mut sidebar);
        type_in(&mut sidebar, "w");
        assert_eq!(sidebar.key(&char('n'), moment(160_000)), Asked::Nothing);
        let said = "menu: notes is a folder, and its own is its one worktree";
        assert!(
            sidebar.floating().is_none(),
            "no note floats in place of a toast"
        );
        let toast = sidebar
            .notices()
            .toasts()
            .next()
            .map(|toast| (toast.level(), toast.text()));
        assert_eq!(toast, Some((Level::Error, said)));
    }

    #[test]
    fn what_is_pasted_in_the_box_for_a_machine_goes_in_it() {
        let mut sidebar = fresh();
        sidebar.hear(machines());
        sidebar.focus(Keys::Sidebar, test_wall());
        let enter = KeyEvent::new(KeyCode::Enter, KeyModifiers::NONE);
        type_in(&mut sidebar, " ma");
        assert_eq!(sidebar.paste("me@vps\n", test_wall()), Asked::Nothing);
        assert_eq!(
            sidebar.key(&enter, moment(160_000)),
            Asked::Ssh("me@vps".parse().unwrap())
        );
        let link = "https://github.com/lorenzolfm/lune/pull/5";
        type_in(&mut sidebar, " ma");
        assert_eq!(sidebar.paste(link, test_wall()), Asked::Nothing);
        assert_eq!(
            sidebar.key(&enter, moment(160_000)),
            Asked::Ssh(link.parse().unwrap())
        );
    }

    #[test]
    fn a_restarted_luned_reaching_a_machine_again_tells_nothing_new_of_its_flows() {
        let merging = || {
            let mut host = machines();
            let Some(Reached::Host(nixos)) = &mut host.remotes[0].reached else {
                panic!("nixos is reached");
            };
            merge_waits_in(nixos.projects.as_mut(), 20, 0);
            host
        };
        let told = |sidebar: &Sidebar| {
            let log = sidebar.notices().log();
            log.filter(|notice| notice.text().contains("4/4 merge"))
                .count()
        };
        let mut sidebar = fresh();
        sidebar.hear(merging());
        assert_eq!(told(&sidebar), 1, "a merge waiting on nixos is told");
        assert!(sidebar.lost("luned stopped".to_owned()));
        let mut reaching = merging();
        reaching.remotes[0] = remote("nixos", Reached::Reaching(()));
        sidebar.hear(reaching);
        sidebar.hear(merging());
        assert_eq!(told(&sidebar), 1, "reaching nixos again is no news");
        let mut merged = merging();
        merged.remotes[0] = remote("nixos", up(Vec::new(), Vec::new()));
        sidebar.hear(merged);
        sidebar.hear(merging());
        assert_eq!(
            told(&sidebar),
            2,
            "a merge that waits once more is told again"
        );
    }

    #[test]
    fn an_unreached_machine_says_why_in_an_error_toast_and_its_row_keeps_a_word() {
        let mut sidebar = fresh();
        sidebar.hear(machines());
        let why = "me@vps: it ended before it reached luned (exit status: 255); ssh said \"ssh: \
                   Could not resolve hostname vps\"";
        assert_eq!(toasted(&sidebar), [(Level::Error, why.to_owned())]);
        sidebar.focus(Keys::Sidebar, test_wall());
        type_in(&mut sidebar, "Gk");
        let lines = screen(&mut sidebar, true, 128, 24);
        assert!(
            lines
                .iter()
                .any(|line| line.contains("ME@VPS · unreachable")),
            "{lines:#?}"
        );
        assert!(
            !lines.iter().any(|line| line.contains("ssh said")),
            "{lines:#?}"
        );
        let logged = |sidebar: &Sidebar| {
            let log = sidebar.notices().log();
            log.filter(|notice| notice.text() == why).count()
        };
        sidebar.hear(machines());
        assert_eq!(logged(&sidebar), 1, "the same why is told once");
        let mut reaching = machines();
        reaching.remotes[1] = remote("me@vps", Reached::Reaching(()));
        sidebar.hear(reaching);
        sidebar.hear(machines());
        assert_eq!(logged(&sidebar), 1, "reaching again is no news");
        let mut reached = machines();
        reached.remotes[1] = remote("me@vps", up(Vec::new(), Vec::new()));
        sidebar.hear(reached);
        sidebar.dismiss_every_notice();
        sidebar.hear(machines());
        assert_eq!(
            toasted(&sidebar),
            [(Level::Error, why.to_owned())],
            "lost once more, it is told once more"
        );
        assert_eq!(logged(&sidebar), 2);
    }

    #[test]
    fn a_machine_named_as_another_that_is_this_one_says_so_on_its_header() {
        let mut sidebar = fresh();
        let mut host = machines();
        host.remotes[1] = remote("me@mac", Reached::Here(()));
        sidebar.hear(host);
        let lines = screen(&mut sidebar, false, 32, 16);
        assert_eq!(lines[14], " ▸ \u{f108} ME@MAC · this machine", "{lines:?}");
        let said = format!("me@mac: {}", luned::THIS_MACHINE);
        let toasts = toasted(&sidebar);
        assert!(toasts.contains(&(Level::Info, said)), "{toasts:?}");
        assert!(
            !lines.iter().any(|line| line.contains("lists first")),
            "{lines:?}"
        );
    }

    #[test]
    fn a_machine_named_twice_or_by_no_destination_is_left_out_and_said() {
        let mut sidebar = fresh();
        let mut host = machines();
        host.remotes.push(remote("nixos", down(100)));
        host.remotes.push(remote("-oProxyCommand=sh", down(100)));
        sidebar.hear(host);
        let lines = screen(&mut sidebar, false, 32, 18);
        let headers = lines
            .iter()
            .filter(|line| line.starts_with(" ▾ \u{f108} NIXOS"))
            .count();
        assert_eq!(headers, 1);
        assert!(!lines.iter().any(|line| line.contains("ProxyCommand")));
        assert!(
            !lines.iter().any(|line| line.contains("not listed")),
            "{lines:?}"
        );
        let unlisted = "luned: 2 machines with a destination lune does not read, or named \
                        twice, not listed";
        let toasts = toasted(&sidebar);
        assert!(
            toasts.contains(&(Level::Warn, unlisted.to_owned())),
            "{toasts:?}"
        );
    }

    #[test]
    fn the_menu_adds_a_machine_from_any_row_and_forgets_one_from_its_row() {
        let mut sidebar = fresh();
        sidebar.hear(machines());
        sidebar.focus(Keys::Sidebar, test_wall());
        type_in(&mut sidebar, " ma-x");
        let enter = KeyEvent::new(KeyCode::Enter, KeyModifiers::NONE);
        assert_eq!(sidebar.key(&enter, moment(160_000)), Asked::Nothing);
        let lines = screen(&mut sidebar, true, 32, 26);
        assert!(
            lines
                .iter()
                .any(|line| line.starts_with(" not a destination:")),
            "{lines:?}"
        );
        let backspace = KeyEvent::new(KeyCode::Backspace, KeyModifiers::NONE);
        sidebar.key(&backspace, moment(160_000));
        sidebar.key(&backspace, moment(160_000));
        type_in(&mut sidebar, "me@box");
        let added = Asked::Ssh("me@box".parse().unwrap());
        assert_eq!(sidebar.key(&enter, moment(160_000)), added);
        assert!(sidebar.open().is_none());

        type_in(&mut sidebar, "Gk");
        let vps = "me@vps".parse().unwrap();
        assert_eq!(
            sidebar.lit_spot().cloned(),
            Some(Spot::Machine(Machine::Remote(vps)))
        );
        type_in(&mut sidebar, " m");
        let forget = Asked::Forget("me@vps".parse().unwrap());
        assert_eq!(sidebar.key(&char('d'), moment(160_000)), forget);
    }

    fn two_each() -> Host {
        let work = session("work", 30, vec![view(1, 0, "/w/c", "fish")]);
        machines_with(
            vec![work],
            vec![session("dev", 40, vec![view(1, 0, "/w/d", "fish")])],
        )
    }

    #[test]
    fn j_and_k_move_a_project_among_its_machine_s_by_luned() {
        let mut sidebar = fresh();
        sidebar.hear(two_each());
        sidebar.focus(Keys::Sidebar, test_wall());
        let shift = |sidebar: &mut Sidebar, c: char| sidebar.key(&char(c), moment(160_000));
        sidebar.light(Spot::Local(Place::Session(listed("main", 10))));
        type_in(&mut sidebar, "v");
        let asked = |on: Machine, seen: &[u64], ids: &[u64], ticket| Asked::Move {
            on,
            order: projects(seen, ids),
            ticket,
        };
        assert_eq!(
            shift(&mut sidebar, 'K'),
            Asked::Nothing,
            "the first stays the first"
        );
        assert_eq!(
            shift(&mut sidebar, 'J'),
            asked(Machine::Local, &[10, 30], &[30, 10], 1)
        );
        assert_eq!(
            shift(&mut sidebar, 'J'),
            Asked::Nothing,
            "the last stays the last"
        );
        let esc = KeyEvent::new(KeyCode::Esc, KeyModifiers::NONE);
        sidebar.key(&esc, moment(160_000));

        let far = |name: &str, id| Spot::Remote(nixos(), Place::Session(listed(name, id)));
        sidebar.light(far("dev", 40));
        type_in(&mut sidebar, "v");
        let nixos_moved = asked(Machine::Remote(nixos()), &[20, 40], &[40, 20], 2);
        assert_eq!(shift(&mut sidebar, 'K'), nixos_moved);
        assert_eq!(
            shift(&mut sidebar, 'K'),
            Asked::Nothing,
            "the first stays the first"
        );
    }

    #[test]
    fn j_and_k_move_a_worktree_among_its_project_s_by_luned() {
        let mut sidebar = two_sessions();
        sidebar.focus(Keys::Sidebar, test_wall());
        let first = WorktreePlace {
            project: project_row("older", 10),
            worktree: tab_of(10, 0),
        };
        sidebar.light(Spot::Local(view_of("older", 10, 1)));
        type_in(&mut sidebar, "v");
        assert_eq!(
            sidebar.lit_spot().cloned(),
            Some(Spot::Local(Place::Worktree(first)))
        );
        let asked = sidebar.key(&char('J'), moment(160_000));
        let (first, second) = (tab_of(10, 0), tab_of(10, 1));
        let (seen, wanted) = (vec![first, second], vec![second, first]);
        let order = Reorder::Worktrees {
            project: ProjectId::of(10).unwrap(),
            seen,
            wanted,
        };
        assert_eq!(
            asked,
            Asked::Move {
                on: Machine::Local,
                order,
                ticket: 1
            }
        );
    }

    #[test]
    fn a_drag_off_a_lone_view_s_row_sweeps_and_off_one_beside_others_moves_it() {
        let area = Rect::new(0, 0, 32, 26);
        let mut lone = searched();
        framed(&mut lone, area);
        dragged(&mut lone, area, (7, 6), (9, 7));
        assert!(
            !matches!(lone.viewport.moving(), Some(Moving::Lifted(_))),
            "a view alone in its worktree has nowhere to go"
        );
        let up = mouse(MouseEventKind::Up(MouseButton::Left), 9, 7);
        let up = lone.mouse_rows(up, area, test_wall());
        assert!(matches!(up, Asked::CopyText(_)), "{up:?}");

        let mut beside = fresh();
        beside.hear(host(
            vec![session(
                "older",
                10,
                vec![view(1, 0, "/w/a", "claude"), view(2, 0, "/w/a", "htop")],
            )],
            Vec::new(),
        ));
        let lines = screen(&mut beside, true, 32, 26);
        let row_of = |name: &str| {
            let at = lines.iter().position(|line| line.contains(name)).unwrap();
            u16::try_from(at).unwrap()
        };
        let (claude, htop) = (row_of("claude"), row_of("htop"));
        framed(&mut beside, area);
        dragged(&mut beside, area, (7, claude), (7, htop));
        assert!(matches!(beside.viewport.moving(), Some(Moving::Lifted(_))));
        let up = mouse(MouseEventKind::Up(MouseButton::Left), 7, htop);
        let ids = |views: &[u32]| -> Vec<ViewId> {
            views.iter().map(|view| view_id_in(10, *view)).collect()
        };
        assert_eq!(
            beside.mouse_rows(up, area, test_wall()),
            Asked::Move {
                on: Machine::Local,
                order: Reorder::Views {
                    worktree: tab_of(10, 0),
                    seen: ids(&[1, 2]),
                    wanted: ids(&[2, 1]),
                },
                ticket: 1,
            }
        );
    }

    #[test]
    fn v_on_a_view_beside_others_moves_it_among_its_worktree_s_views() {
        let mut sidebar = fresh();
        sidebar.hear(host(
            vec![session(
                "older",
                10,
                vec![
                    view(1, 0, "/w/a", "claude"),
                    view(2, 0, "/w/a", "nvim src/main.rs"),
                    view(3, 0, "/w/a", "htop"),
                ],
            )],
            Vec::new(),
        ));
        sidebar.focus(Keys::Sidebar, test_wall());
        sidebar.light(Spot::Local(view_of("older", 10, 1)));
        type_in(&mut sidebar, "v");
        assert_eq!(
            sidebar.lit_spot().cloned(),
            Some(Spot::Local(view_of("older", 10, 1))),
            "v holds the view itself"
        );
        let shown = |sidebar: &mut Sidebar| -> Vec<&str> {
            let rows = rows_shown(sidebar);
            let at = |name: &str| rows.iter().position(|row| row.contains(name)).unwrap();
            let mut names = ["claude", "nvim", "htop"];
            names.sort_by_key(|name| at(name));
            names.to_vec()
        };
        let ids = |views: &[u32]| -> Vec<ViewId> {
            views.iter().map(|view| view_id_in(10, *view)).collect()
        };
        let moved = |seen: &[u32], wanted: &[u32]| Asked::Move {
            on: Machine::Local,
            order: Reorder::Views {
                worktree: tab_of(10, 0),
                seen: ids(seen),
                wanted: ids(wanted),
            },
            ticket: 1,
        };
        assert_eq!(
            sidebar.key(&char('J'), moment(160_000)),
            moved(&[1, 2, 3], &[2, 1, 3])
        );
        assert_eq!(shown(&mut sidebar), ["nvim", "claude", "htop"]);
        assert_eq!(
            sidebar.key(&char('J'), moment(160_000)),
            moved(&[2, 1, 3], &[2, 3, 1])
        );
        assert_eq!(shown(&mut sidebar), ["nvim", "htop", "claude"]);
        assert_eq!(
            sidebar.key(&char('J'), moment(160_000)),
            Asked::Nothing,
            "the last view stays the last"
        );

        type_in(&mut sidebar, "v");
        let worktree = WorktreePlace {
            project: project_row("older", 10),
            worktree: tab_of(10, 0),
        };
        assert_eq!(
            sidebar.lit_spot().cloned(),
            Some(Spot::Local(Place::Worktree(worktree))),
            "v again holds the view's worktree"
        );
    }

    fn version(seq: u64) -> api::Version {
        api::Version { pid: 7, seq }
    }

    fn kept_of(host: &mut Host) -> &mut api::projects::Kept {
        let held = host
            .projects
            .as_mut()
            .and_then(|projects| projects.held.as_mut());
        let Some(api::projects::Held::Kept(kept)) = held else {
            panic!("the projects are kept");
        };
        kept
    }

    fn in_order(host: &Host, ids: &[u64], seq: u64) -> Host {
        let mut host = host.clone();
        let kept = kept_of(&mut host);
        kept.projects.retain(|it| ids.contains(&it.id));
        kept.projects
            .sort_by_key(|it| ids.iter().position(|id| *id == it.id));
        kept.version = Some(version(seq));
        host
    }

    fn projects_shown(sidebar: &mut Sidebar) -> Vec<String> {
        let rows = rows_shown(sidebar).into_iter();
        let names = rows.filter_map(|row| Some(row.strip_prefix(" ● ")?.to_owned()));
        names.collect()
    }

    fn bipa_selected() -> (Sidebar, Host) {
        let mut sidebar = searched();
        let heard = sidebar.host.clone().expect("heard");
        sidebar.hear(in_order(&heard, &[10, 20, 30], 1));
        sidebar.focus(Keys::Sidebar, test_wall());
        sidebar.light(Spot::Local(Place::Session(listed("bipa", 10))));
        type_in(&mut sidebar, "v");
        (sidebar, heard)
    }

    fn moved(seen: &[u64], wanted: &[u64], ticket: u64) -> Asked {
        Asked::Move {
            on: Machine::Local,
            order: projects(seen, wanted),
            ticket,
        }
    }

    #[test]
    fn quick_presses_build_on_the_order_asked_until_watch_shows_the_version_answered() {
        let (mut sidebar, heard) = bipa_selected();
        let shift = |sidebar: &mut Sidebar, c: char| sidebar.key(&char(c), moment(160_000));
        assert_eq!(
            shift(&mut sidebar, 'J'),
            moved(&[10, 20, 30], &[20, 10, 30], 1)
        );
        assert_eq!(
            shift(&mut sidebar, 'J'),
            moved(&[20, 10, 30], &[20, 30, 10], 1)
        );
        assert_eq!(
            shift(&mut sidebar, 'J'),
            Asked::Nothing,
            "the last stays the last"
        );
        assert_eq!(projects_shown(&mut sidebar), ["notes", "zed", "bipa"]);
        sidebar.hear(in_order(&heard, &[10, 20, 30], 1));
        sidebar.hear(in_order(&heard, &[20, 10, 30], 2));
        assert_eq!(
            projects_shown(&mut sidebar),
            ["notes", "zed", "bipa"],
            "on its way still"
        );

        sidebar.moved(1, Some(version(2)), test_wall());
        sidebar.moved(1, Some(version(3)), test_wall());
        sidebar.hear(in_order(&heard, &[20, 10, 30], 2));
        assert_eq!(
            projects_shown(&mut sidebar),
            ["notes", "zed", "bipa"],
            "answered, not shown"
        );
        sidebar.hear(in_order(&heard, &[20, 30, 10], 3));
        sidebar.hear(in_order(&heard, &[10, 20, 30], 4));
        assert_eq!(
            projects_shown(&mut sidebar),
            ["bipa", "notes", "zed"],
            "moved back elsewhere"
        );

        assert_eq!(
            shift(&mut sidebar, 'J'),
            moved(&[10, 20, 30], &[20, 10, 30], 2)
        );
        sidebar.moved(2, Some(version(5)), test_wall());
        sidebar.hear(in_order(&heard, &[10, 20, 30], 6));
        let back = "moved back elsewhere before Watch showed it";
        assert_eq!(
            projects_shown(&mut sidebar),
            ["bipa", "notes", "zed"],
            "{back}"
        );
        assert_eq!(
            shift(&mut sidebar, 'J'),
            moved(&[10, 20, 30], &[20, 10, 30], 3)
        );
        sidebar.hear(in_order(&heard, &[10, 20], 7));
        assert_eq!(
            projects_shown(&mut sidebar),
            ["bipa", "notes"],
            "forgotten elsewhere"
        );
    }

    #[test]
    fn an_order_asked_again_shows_until_watch_shows_the_last_version_answered() {
        let (mut sidebar, heard) = bipa_selected();
        let shift = |sidebar: &mut Sidebar, c: char| sidebar.key(&char(c), moment(160_000));
        shift(&mut sidebar, 'J');
        shift(&mut sidebar, 'J');
        assert_eq!(
            shift(&mut sidebar, 'K'),
            moved(&[20, 30, 10], &[20, 10, 30], 1)
        );
        sidebar.hear(in_order(&heard, &[20, 10, 30], 2));
        sidebar.hear(in_order(&heard, &[20, 30, 10], 3));
        assert_eq!(
            projects_shown(&mut sidebar),
            ["notes", "bipa", "zed"],
            "on its way still"
        );
        assert_eq!(
            shift(&mut sidebar, 'K'),
            moved(&[20, 10, 30], &[10, 20, 30], 1)
        );

        for seq in 2..6 {
            sidebar.moved(1, Some(version(seq)), test_wall());
        }
        sidebar.hear(in_order(&heard, &[20, 10, 30], 4));
        assert_eq!(
            projects_shown(&mut sidebar),
            ["bipa", "notes", "zed"],
            "an older version"
        );
        sidebar.hear(in_order(&heard, &[10, 20, 30], 5));
        sidebar.hear(in_order(&heard, &[20, 10, 30], 6));
        assert_eq!(
            projects_shown(&mut sidebar),
            ["notes", "bipa", "zed"],
            "landed, luned says"
        );
    }

    #[test]
    fn a_version_from_another_luned_or_none_shows_luned_s_order() {
        let (mut sidebar, heard) = bipa_selected();
        let shift = |sidebar: &mut Sidebar| sidebar.key(&char('J'), moment(160_000));
        shift(&mut sidebar);
        sidebar.moved(1, Some(version(9)), test_wall());
        let mut restarted = in_order(&heard, &[10, 20, 30], 1);
        kept_of(&mut restarted).version = Some(api::Version { pid: 8, seq: 1 });
        sidebar.hear(restarted);
        assert_eq!(
            projects_shown(&mut sidebar),
            ["bipa", "notes", "zed"],
            "luned started again"
        );

        assert_eq!(shift(&mut sidebar), moved(&[10, 20, 30], &[20, 10, 30], 2));
        sidebar.moved(2, None, test_wall());
        assert_eq!(
            projects_shown(&mut sidebar),
            ["bipa", "notes", "zed"],
            "it says no version"
        );
    }

    #[test]
    fn a_move_luned_turns_down_puts_the_rows_back_as_it_keeps_them() {
        let (mut sidebar, _) = bipa_selected();
        let shift = |sidebar: &mut Sidebar| sidebar.key(&char('J'), moment(160_000));
        assert_eq!(shift(&mut sidebar), moved(&[10, 20, 30], &[20, 10, 30], 1));
        assert_eq!(shift(&mut sidebar), moved(&[20, 10, 30], &[20, 30, 10], 1));
        assert_eq!(projects_shown(&mut sidebar), ["notes", "zed", "bipa"]);
        let stale = format!("not moved: {}", "they changed since");
        let refused = |sidebar: &mut Sidebar, ticket| {
            let order = projects(&[10, 20, 30], &[20, 10, 30]);
            sidebar.unmoved(&Machine::Local, ticket, &order, stale.clone(), test_wall());
        };
        refused(&mut sidebar, 1);
        assert_eq!(projects_shown(&mut sidebar), ["bipa", "notes", "zed"]);
        assert_eq!(sidebar.notices.newest(), Some(stale.as_str()));

        sidebar.dismiss_every_notice();
        assert_eq!(shift(&mut sidebar), moved(&[10, 20, 30], &[20, 10, 30], 2));
        refused(&mut sidebar, 1);
        assert_eq!(
            projects_shown(&mut sidebar),
            ["notes", "bipa", "zed"],
            "an older refusal"
        );
        assert_eq!(
            sidebar.notices.newest(),
            None,
            "a refusal a newer move replaced says nothing"
        );
        let elsewhere = Machine::Remote(nixos());
        let order = projects(&[20, 40], &[40, 20]);
        sidebar.unmoved(&elsewhere, 1, &order, stale.clone(), test_wall());
        assert_eq!(
            sidebar.notices.newest(),
            Some(stale.as_str()),
            "another machine's refusal says so"
        );

        sidebar.dismiss_every_notice();
        refused(&mut sidebar, 2);
        assert_eq!(projects_shown(&mut sidebar), ["bipa", "notes", "zed"]);
        assert_eq!(sidebar.notices.newest(), Some(stale.as_str()));
    }

    #[test]
    fn a_move_never_sent_takes_back_that_press_alone() {
        let (mut sidebar, heard) = bipa_selected();
        let shift = |sidebar: &mut Sidebar| sidebar.key(&char('J'), moment(160_000));
        shift(&mut sidebar);
        sidebar.moved(1, Some(version(2)), test_wall());
        assert_eq!(shift(&mut sidebar), moved(&[20, 10, 30], &[20, 30, 10], 1));
        sidebar.unsent(
            1,
            &projects(&[20, 10, 30], &[20, 30, 10]),
            "full",
            test_wall(),
        );
        assert_eq!(sidebar.notices.newest(), Some("not moved: full"));
        assert_eq!(
            projects_shown(&mut sidebar),
            ["notes", "bipa", "zed"],
            "the first still"
        );
        sidebar.hear(in_order(&heard, &[10, 20, 30], 1));
        assert_eq!(
            projects_shown(&mut sidebar),
            ["notes", "bipa", "zed"],
            "not shown yet"
        );
        sidebar.hear(in_order(&heard, &[20, 10, 30], 2));

        assert_eq!(shift(&mut sidebar), moved(&[20, 10, 30], &[20, 30, 10], 2));
        sidebar.unsent(
            2,
            &projects(&[20, 10, 30], &[20, 30, 10]),
            "full",
            test_wall(),
        );
        assert_eq!(projects_shown(&mut sidebar), ["notes", "bipa", "zed"]);
        assert_eq!(
            shift(&mut sidebar),
            moved(&[20, 10, 30], &[20, 30, 10], 3),
            "nothing waits"
        );
    }

    #[test]
    fn moves_luned_has_not_answered_stop_at_the_most_the_way_holds() {
        let (mut sidebar, heard) = bipa_selected();
        let shift = |sidebar: &mut Sidebar, c: char| sidebar.key(&char(c), moment(160_000));
        for at in 0..MOVES_MAX {
            let press = if at % 2 == 0 { 'J' } else { 'K' };
            let asked = shift(&mut sidebar, press);
            assert!(
                matches!(asked, Asked::Move { ticket: 1, .. }),
                "{at}: {asked:?}"
            );
        }
        assert_eq!(shift(&mut sidebar, 'J'), Asked::Nothing);
        let held = format!("not moved: luned has not answered the last {MOVES_MAX} moves");
        assert_eq!(sidebar.notices.newest(), Some(held.as_str()));
        assert_eq!(projects_shown(&mut sidebar), ["bipa", "notes", "zed"]);

        sidebar.moved(1, Some(version(1)), test_wall());
        assert!(matches!(
            shift(&mut sidebar, 'J'),
            Asked::Move { ticket: 1, .. }
        ));
        let last = u64::try_from(MOVES_MAX).unwrap() + 1;
        for seq in 2..=last {
            sidebar.moved(1, Some(version(seq)), test_wall());
        }
        sidebar.hear(in_order(&heard, &[20, 10, 30], last - 1));
        assert_eq!(
            projects_shown(&mut sidebar),
            ["notes", "bipa", "zed"],
            "not the last yet"
        );
        sidebar.hear(in_order(&heard, &[20, 10, 30], last));
        assert_eq!(
            shift(&mut sidebar, 'J'),
            moved(&[20, 10, 30], &[20, 30, 10], 2)
        );
    }

    #[test]
    fn a_move_asks_for_the_whole_order_with_what_is_not_listed_in_place() {
        assert_eq!(wanted(&[1, 2, 3], &[3, 1, 2]), [3, 1, 2]);
        let kept = wanted(&[1, 2, 3, 4], &[4, 2]);
        assert_eq!(kept, [1, 4, 3, 2], "what is not listed keeps its place");
    }

    #[test]
    fn another_machine_s_project_dragged_lands_among_its_own() {
        let mut sidebar = fresh();
        sidebar.hear(two_each());
        let area = Rect::new(0, 0, 32, 27);
        let lines = screen(&mut sidebar, true, area.width, area.height);
        let row = |name: &str| {
            let at = lines
                .iter()
                .position(|line| line.starts_with(name))
                .unwrap();
            u16::try_from(at).unwrap()
        };
        let (dev, first) = (row(" ● dev"), row(" ▾ \u{f108} NIXOS") + 2);
        let left = MouseButton::Left;
        sidebar.mouse_rows(
            mouse(MouseEventKind::Down(left), 10, dev),
            area,
            test_wall(),
        );
        assert_eq!(
            sidebar.mouse_rows(
                mouse(MouseEventKind::Drag(left), 10, first),
                area,
                test_wall()
            ),
            Asked::Take
        );
        let order = projects(&[20, 40], &[40, 20]);
        let asked = Asked::Move {
            on: Machine::Remote(nixos()),
            order,
            ticket: 1,
        };
        assert_eq!(
            sidebar.mouse_rows(
                mouse(MouseEventKind::Up(left), 10, first),
                area,
                test_wall()
            ),
            asked
        );
    }

    #[test]
    fn a_search_finds_another_machine_s_rows_folded() {
        let mut sidebar = fresh();
        sidebar.hear(machines());
        let main = ProjectId::of(20).unwrap();
        sidebar.edit(|state| {
            let _ = state
                .folds
                .set(Fold::Machine(&Machine::Remote(nixos())), true);
            let _ = state
                .folds
                .set(Fold::Project(&Machine::Remote(nixos()), main), true);
            state.rebuild(test_wall());
        });
        sidebar.focus(Keys::Sidebar, test_wall());
        type_in(&mut sidebar, "/fix");
        let lines = screen(&mut sidebar, true, 32, 26);
        assert_eq!(
            lines[HEADER..HEADER + 5],
            [
                " ▾ \u{f108} NIXOS                  ●1",
                "",
                " ● main                     ●1",
                "  ▾ Tab #1                  ●1",
                "   ● \u{ec82} fix                  1m",
            ]
        );
        assert_eq!(lines[HEADER + 5], "");
    }

    #[test]
    fn a_search_lights_its_best_match_under_rows_found_on_machines_and_projects_above() {
        let notes = session("quartz notes", 50, vec![view(1, 0, "/w/n", "vim")]);
        let old = session("quartz old", 30, vec![view(1, 0, "/w/o", "top")]);
        let views = vec![view(1, 0, "/w/x", "htop"), view(2, 0, "/w/x", "quartz")];
        let lab = session(
            "quartz lab",
            40,
            [views, vec![view(3, 0, "/w/x", "quill")]].concat(),
        );
        let mut sidebar = fresh();
        sidebar.hear(machines_with(vec![notes], vec![old, lab]));
        type_in(&mut sidebar, "/quartz");
        let (rows, lit) = drawn_rows(&mut sidebar);
        assert_eq!(rows.len(), 15, "{rows:?}");
        assert!(
            rows[13].ends_with(" quartz") && rows[14].ends_with(" quill"),
            "{rows:?}"
        );
        assert_eq!(lit, [11, 13], "the view and its worktree: {rows:?}");
        let quartz = Spot::on(&Machine::Remote(nixos()), view_of("quartz lab", 40, 2));
        assert_eq!(sidebar.lit_spot(), Some(&quartz));
    }

    #[test]
    fn this_machine_cuts_its_long_name_to_say_no_projects_and_another_keeps_its_name() {
        let mut sidebar = fresh();
        sidebar.edit(|state| state.this = "Mac-1763578123456".to_owned());
        let remotes = ["lorenzo@nixos", "me@vps-frankfurt"].map(|it| remote(it, down(100)));
        sidebar.hear(Host {
            remotes: remotes.to_vec(),
            ..host(Vec::new(), Vec::new())
        });
        let lines = screen(&mut sidebar, false, 32, 8);
        assert_eq!(
            lines[HEADER..HEADER + 5],
            [
                " ▸ \u{f108} Mac-176357… · no projects",
                "",
                " ▸ \u{f108} LORENZO@NIXOS · unrea… 1m",
                "",
                " ▸ \u{f108} ME@VPS-FRANKFURT · un… 1m",
            ]
        );
    }

    #[test]
    fn what_you_saw_on_another_machine_outlasts_its_being_unreached() {
        let mut sidebar = fresh();
        let reached = |sessions: bool| {
            let idle = agent("main", 1, Status::Idle, Some("fix"));
            let main = session("main", 20, vec![view(1, 0, "/w/b", "claude")]);
            let nixos = if sessions {
                up(vec![main], vec![idle])
            } else {
                up(Vec::new(), Vec::new())
            };
            Host {
                remotes: vec![remote("nixos", nixos)],
                ..host(Vec::new(), Vec::new())
            }
        };
        let row = |sidebar: &mut Sidebar| screen(sidebar, false, 32, 10)[8].clone();
        let seen = "   ✓ \u{ec82} fix                  1m";
        let new = "  •✓ \u{ec82} fix                  1m";
        sidebar.hear(reached(true));
        assert_eq!(row(&mut sidebar), new);
        let empty = screen(&mut sidebar, false, 32, 10)[2].clone();
        assert_eq!(
            empty, " ▸ \u{f108} MAC · no projects",
            "a machine with none is one row"
        );
        sidebar.focus(Keys::Sidebar, test_wall());
        type_in(&mut sidebar, "Gu");
        sidebar.focus(Keys::Terminal, test_wall());
        tick(&mut sidebar, 140_000);
        tick(&mut sidebar, 155_000);
        assert_eq!(row(&mut sidebar), seen);

        let unreached = Host {
            remotes: vec![remote("nixos", down(150))],
            ..host(Vec::new(), Vec::new())
        };
        sidebar.hear(unreached);
        tick(&mut sidebar, 160_000);
        tick(&mut sidebar, 175_000);
        sidebar.hear(reached(true));
        assert_eq!(row(&mut sidebar), seen);

        sidebar.hear(reached(false));
        tick(&mut sidebar, 176_000);
        tick(&mut sidebar, 187_000);
        sidebar.hear(reached(true));
        assert_eq!(row(&mut sidebar), new);
    }

    #[test]
    fn what_you_saw_here_goes_while_another_machine_is_unreached() {
        let mut sidebar = fresh();
        let unreached = |host: Host| Host {
            remotes: vec![remote("nixos", down(150))],
            ..host
        };
        sidebar.hear(unreached(own_idle_agent()));
        let s = |view| own_view_of("s", 1, view);
        sit(&mut sidebar, &s(1));
        tick(&mut sidebar, 160_000);
        tick(&mut sidebar, 161_000);
        sit(&mut sidebar, &s(3));
        sidebar.hear(unreached(host(Vec::new(), Vec::new())));
        tick(&mut sidebar, 173_000);
        tick(&mut sidebar, 183_000);
        sidebar.hear(unreached(own_idle_agent()));
        let new = "  •✓ \u{ec82} fold                 1m";
        assert_eq!(agent_row(&mut sidebar, moment(183_500), true), new);
    }

    #[test]
    fn what_is_read_aloud_has_a_line() {
        let views = vec![view(1, 0, "/one", "one"), view(2, 0, "/two", "two")];
        let mut sidebar = fresh();
        sidebar.hear(host(vec![session("work", 100, views)], Vec::new()));
        let marked = |sidebar: &mut Sidebar| {
            let shown = screen(sidebar, false, 40, 12);
            shown
                .into_iter()
                .filter(|row| row.contains(aloud::MARK))
                .collect::<Vec<_>>()
        };
        assert_eq!(marked(&mut sidebar), [""; 0]);

        let whose = aloud::Whose::Said {
            on: Machine::Remote(nixos()),
        };
        let text = "the tests pass".to_owned();
        let _ = sidebar.aloud(Some(aloud::Shown::Reading {
            whose,
            text,
            paused: false,
        }));
        let rows = marked(&mut sidebar);
        assert_eq!(
            rows.len(),
            1,
            "what is read aloud marks no project's row: {rows:#?}"
        );
        assert!(rows[0].contains("nixos · the tests pass"), "{rows:#?}");

        let _ = sidebar.aloud(None);
        assert_eq!(marked(&mut sidebar), [""; 0]);
    }

    #[test]
    fn the_buttons_of_what_is_read_aloud_are_where_they_show() {
        let reading = |paused| {
            let (whose, text) = (aloud::Whose::Selection, "the tests pass".repeat(9));
            Some(aloud::Shown::Reading {
                whose,
                text,
                paused,
            })
        };
        for width in [NARROWEST, 40] {
            let area = Rect::new(2, 1, width, 12);
            let mut sidebar = fresh();
            let at = |buffer: &Buffer, icon: &str| {
                let found = buffer
                    .content()
                    .iter()
                    .position(|cell| cell.symbol() == icon)?;
                let (x, y) = buffer.pos_of(found);
                Some(Position::new(x, y))
            };
            for (paused, toggle, other, button) in [
                (false, aloud::PAUSE, aloud::PLAY, aloud::Button::Pause),
                (true, aloud::PLAY, aloud::PAUSE, aloud::Button::GoOn),
            ] {
                let mut buffer = Buffer::empty(Rect::new(0, 0, area.right(), area.bottom()));
                let _ = sidebar.aloud(reading(paused));
                sidebar.place(area);
                let _ = sidebar.draw(&mut buffer, area, moment(0).system);
                assert_eq!(at(&buffer, other), None);
                let toggle = at(&buffer, toggle).expect("the button shows");
                let stop = at(&buffer, aloud::STOP).expect("the button shows");
                assert_eq!(toggle.y, stop.y);
                let hit = |x, y| sidebar.aloud_buttons().at(Position::new(x, y)).copied();
                assert_eq!(hit(toggle.x, toggle.y), Some(button));
                assert_eq!(hit(stop.x, stop.y), Some(aloud::Button::Stop));
                assert_eq!(hit(toggle.x, toggle.y - 1), None);
                assert_eq!(hit(toggle.x - 2, toggle.y), None, "on what it says");
                assert_eq!(
                    usize::from(stop.x),
                    usize::from(area.right()) - 3,
                    "at the right"
                );
            }
            let mut buffer = Buffer::empty(area);
            sidebar.collapse(area);
            let _ = sidebar.draw(&mut buffer, area, test_wall());
            assert_eq!(sidebar.aloud_buttons(), &Spots::default());
        }
    }

    #[test]
    fn a_pause_shows_on_the_sidebar_collapsed() {
        let marked = |shown| {
            let area = Rect::new(0, 0, COLLAPSED_ROWS, 6);
            let mut sidebar = fresh();
            let _ = sidebar.aloud(Some(shown));
            let mut buffer = Buffer::empty(area);
            sidebar.collapse_rows(area);
            sidebar.draw_collapsed_rows(&mut buffer, area);
            buffer
                .content()
                .iter()
                .any(|cell| cell.symbol() == aloud::PLAY)
        };
        for paused in [false, true] {
            let (whose, text) = (aloud::Whose::Selection, String::new());
            assert_eq!(
                marked(aloud::Shown::Reading {
                    whose,
                    text,
                    paused
                }),
                paused
            );
            assert_eq!(marked(aloud::Shown::Fetching { got: 0, paused }), paused);
        }
    }

    fn two_to_move() -> Sidebar {
        let mut sidebar = fresh();
        sidebar.hear(two_to_move_host());
        sidebar.focus(Keys::Sidebar, test_wall());
        sidebar
    }

    fn two_to_move_host() -> Host {
        let auth = |view: View| View {
            tab_name: "auth".to_owned(),
            ..view
        };
        let work = vec![
            view(1, 0, "/w/a", "fish"),
            auth(view(2, 1, "/w/b", "fish")),
            auth(view(3, 1, "/w/lune/main", "claude")),
        ];
        let play = vec![view(5, 0, "/w/p", "fish")];
        let fold = Agent {
            session_id: Some("0b7e1c2a-5d1f-4c8e-9a43-1f2e3d4c5b6a".to_owned()),
            status_since: None,
            ..agent("work", 3, Status::Idle, Some("fold"))
        };
        host(
            vec![session("work", 10, work), session("play", 20, play)],
            vec![fold],
        )
    }

    #[test]
    fn an_errored_agent_clears_its_unread_dot_when_seen_or_read() {
        let mut error_host = own_idle_agent();
        error_host.agents[0].reported_status =
            Some(api::agent::ReportedStatus::Error(api::ErrorStatus {
                message: Some("boom".to_owned()),
            }));
        let mut sidebar = fresh();
        sidebar.hear(error_host);
        let s = |view| own_view_of("s", 1, view);
        sit(&mut sidebar, &s(3));
        let unseen = "  •✗ \u{ec82} fold                 1m";
        assert_eq!(agent_row(&mut sidebar, moment(160_000), true), unseen);
        let label =
            |sidebar: &mut Sidebar, now| painted(&drawn_at(sidebar, false, 32, 10, now), 7, 6);
        assert_eq!(
            label(&mut sidebar, moment(160_000)),
            Painted::bold(moonlight::RED)
        );

        sit(&mut sidebar, &s(1));
        let here = "▌  ✗ \u{ec82} fold                 1m";
        assert_eq!(agent_row(&mut sidebar, moment(161_000), true), here);
        agent_row(&mut sidebar, moment(162_000), true);

        sit(&mut sidebar, &s(3));
        let seen = "   ✗ \u{ec82} fold                 1m";
        assert_eq!(agent_row(&mut sidebar, moment(163_000), true), seen);
        assert!(label(&mut sidebar, moment(163_000)).dim);
    }

    #[test]
    fn next_age_and_next_spin_land_on_the_next_visible_tick() {
        let base = moment(10_000).system;
        let check = |elapsed_ms: u64, expected_before: &str, expected_at: &str| {
            let now = base + Duration::from_millis(elapsed_ms);
            let next = next_age(base, now).expect("a next age");
            assert!(next > now, "{next:?} is after {now:?}");
            assert_eq!(age(base, next - Duration::from_millis(1)), expected_before);
            assert_eq!(age(base, next), expected_at);
        };
        check(0, "0s", "1s");
        check(500, "0s", "1s");
        check(59_400, "59s", "1m");
        check(60_000, "1m", "2m");
        check(3_599_500, "59m", "1h");
        check(86_399_000, "23h", "1d");
        check(604_799_000, "6d", "1w");
        check(604_800_000, "1w", "2w");
        let future = base + Duration::from_secs(5);
        assert_eq!(
            next_age(future, base),
            Some(future + Duration::from_secs(1))
        );

        for ms in [0, 1, 40, 99, 100, 150, 999] {
            let now = moment(ms).system;
            let left = next_spin(now);
            assert!(left > Duration::ZERO && left <= SPIN, "{ms}ms -> {left:?}");
            assert_eq!(frame(now + left - Duration::from_millis(1)), frame(now));
            assert_ne!(frame(now + left), frame(now));
        }
    }

    #[test]
    fn only_on_screen_spinners_spin_and_the_title_follows_them() {
        let mut busy = agent("s", 1, Status::Busy, Some("work"));
        busy.status_since = None;
        let views = vec![view(1, 0, "/w/a", "claude")];
        let mut sidebar = fresh();
        sidebar.hear(host(vec![session("s", 10, views)], vec![busy]));

        let title_at = |sidebar: &mut Sidebar, height, at| {
            seen_at(sidebar, false, 32, height, at).0[0].clone()
        };
        assert!(title_at(&mut sidebar, 8, moment(160_000)).contains("⠋1"));
        assert!(
            title_at(&mut sidebar, 8, moment(160_300)).contains("⠸1"),
            "title tally spins in step with an on-screen busy row"
        );
        assert_eq!(
            title_at(&mut sidebar, 4, moment(160_000)),
            title_at(&mut sidebar, 4, moment(160_300)),
            "title tally stays still when the busy row is below the viewport"
        );
        assert!(title_at(&mut sidebar, 4, moment(160_300)).contains("⠋1"));

        sidebar.filing(1, "o/lune");
        assert!(
            title_at(&mut sidebar, 4, moment(160_300)).contains("⠸1"),
            "title tally spins while an on-screen note spinner animates"
        );
        sidebar.filed(
            1,
            "o/lune",
            &Err(luned::issues::Unfiled::Refused("no".to_owned())),
        );
        assert!(
            sidebar.notices.newest().is_some(),
            "refused filing leaves a notice to dismiss"
        );
        sidebar.edit(|state| state.notices.dismiss());
        assert!(
            title_at(&mut sidebar, 4, moment(160_300)).contains("⠋1"),
            "title tally returns to its resting glyph once the note spinner stops"
        );

        let strip_at = |sidebar: &mut Sidebar, at| {
            let buffer = collapsed(sidebar, 6, at);
            (0..6)
                .map(|y| {
                    (0..COLLAPSED_ROWS - 1)
                        .map(|x| buffer[(x, y)].symbol())
                        .collect::<String>()
                })
                .collect::<Vec<_>>()
        };
        assert_eq!(
            strip_at(&mut sidebar, moment(160_000)),
            strip_at(&mut sidebar, moment(160_300))
        );
        assert!(
            !sidebar.turning(),
            "collapsed sidebar holds no on-screen spinner"
        );

        let drawn = moment(160_000);
        let paint = |sidebar: &mut Sidebar, height: u16| {
            let area = Rect::new(0, 0, 32, height);
            let mut buffer = Buffer::empty(area);
            sidebar.place(area);
            sidebar.draw(&mut buffer, area, drawn.system).1
        };
        assert_eq!(paint(&mut sidebar, 9).wait(drawn, drawn), Some(SPIN));
        assert!(sidebar.turning());
        assert_eq!(
            paint(&mut sidebar, 6).wait(drawn, drawn),
            None,
            "busy row below the viewport does not spin"
        );
        assert!(!sidebar.turning());

        fold(&mut sidebar, "s");
        sidebar.rebuild(test_wall());
        assert_eq!(
            paint(&mut sidebar, 7).wait(drawn, drawn),
            Some(SPIN),
            "folded project shows a busy spinner badge"
        );
        assert!(
            title_at(&mut sidebar, 5, moment(160_300)).contains("⠸1"),
            "title tally spins with a folded project's busy spinner badge"
        );

        let mut waiting = agent("s", 2, Status::Waiting, Some("ask"));
        waiting.status_since = None;
        let mut busy2 = agent("s", 1, Status::Busy, Some("work"));
        busy2.status_since = None;
        let views = vec![view(1, 0, "/w/a", "claude"), view(2, 0, "/w/a", "claude")];
        sidebar.hear(host(vec![session("s", 10, views)], vec![busy2, waiting]));
        assert_eq!(
            paint(&mut sidebar, 7).wait(drawn, drawn),
            None,
            "a waiting badge hides the folded busy spinner, so nothing spins"
        );
        assert!(
            title_at(&mut sidebar, 5, moment(160_300)).contains("⠋1"),
            "title tally stays still when a waiting badge hides the folded busy spinner"
        );
    }

    #[test]
    fn spinner_frame_and_cadence_helper_respect_viewport_and_bounds() {
        assert_eq!(SpinnerFrame::REST, SpinnerFrame::F0);
        assert_eq!(SpinnerFrame::REST.glyph(), "⠋");
        assert_eq!(SpinnerFrame::at(moment(300).system), SpinnerFrame::F3);
        assert_eq!(SpinnerFrame::F3.glyph(), "⠸");
        for ms in [0, 99, 100, 300, 999, 1_000] {
            let wall = moment(ms).system;
            assert_eq!(SpinnerFrame::at(wall), frame(wall));
        }

        let wall = moment(160_000).system;
        let marks = [RowMark {
            line: 2,
            spinning: true,
            since: None,
        }];
        let shown = 0..4;
        assert!(
            !draw_rows_painted_cadence(&CadenceInput {
                marks: &[RowMark {
                    line: 5,
                    spinning: true,
                    since: None,
                }],
                shown: &shown,
                notes_spinners: &[2, usize::MAX],
                notes_visible: 2,
                wall,
            })
            .spinning(),
            "off-screen marks and clipped or huge note spinner indices do not spin or overflow"
        );
        assert!(
            draw_rows_painted_cadence(&CadenceInput {
                marks: &marks,
                shown: &shown,
                notes_spinners: &[],
                notes_visible: 0,
                wall,
            })
            .spinning(),
            "visible spinning mark drives cadence"
        );
        assert!(
            draw_rows_painted_cadence(&CadenceInput {
                marks: &[],
                shown: &shown,
                notes_spinners: &[1],
                notes_visible: 2,
                wall,
            })
            .spinning(),
            "visible note spinner drives cadence"
        );

        let mut sidebar = fresh();
        for number in 0..u64::try_from(FILING_MAX + 5).unwrap() {
            sidebar.filing(number, "o/lune");
        }
        let NotesAt { mut notes, .. } = sidebar.notes_at(32, 8, SpinnerFrame::REST);
        assert_eq!(notes.spinners().len(), FILING_MAX);
        assert!(notes.spinners().len() <= NOTES_SPINNERS_MAX);
        assert!(notes.lines().len() <= NOTES_LINES_MAX);
        assert!(
            notes
                .said()
                .iter()
                .any(|said| said == "…and 5 more issues filing"),
            "overflowing filing tasks are summarized instead of silently dropped"
        );
        notes.truncate(3);
        assert_eq!(notes.len(), 3);
        assert!(notes.spinners().iter().all(|&line| line < notes.len()));
        assert!(notes.goes_on().iter().all(|&line| line < notes.len()));

        let busy_and_dot = Tally {
            waiting: 0,
            dots: 1,
            loudest: Look::Done,
            busy: 1,
            shell: 0,
        };
        assert_eq!(Badge::of(busy_and_dot, false), None);
        assert_eq!(Badge::of(busy_and_dot, true), Some(Badge::New));
        let busy_only = Tally {
            waiting: 0,
            dots: 0,
            loudest: Look::Working,
            busy: 1,
            shell: 0,
        };
        assert_eq!(Badge::of(busy_only, false), None);
        assert_eq!(Badge::of(busy_only, true), Some(Badge::Busy));
        let waiting_all = Tally {
            waiting: 2,
            dots: 1,
            loudest: Look::Waiting,
            busy: 1,
            shell: 0,
        };
        assert_eq!(
            Badge::of(waiting_all, false),
            Some(Badge::Waiting(NonZeroUsize::new(2).unwrap()))
        );
        assert_eq!(
            Badge::of(waiting_all, true),
            Some(Badge::Waiting(NonZeroUsize::new(2).unwrap()))
        );

        let mut narrow = fresh();
        let mut busy = agent("s", 1, Status::Busy, Some("work"));
        busy.status_since = None;
        narrow.hear(host(
            vec![session("s", 10, vec![view(1, 0, "/w/a", "claude")])],
            vec![busy],
        ));
        let paint_rows = |sidebar: &mut Sidebar, area_width: u16, height: u16| {
            let framed = Rect::new(0, 0, area_width + 1, height + 2);
            let mut buffer = Buffer::empty(framed);
            sidebar.place(framed);
            sidebar.draw(&mut buffer, framed, moment(160_300).system).1
        };
        assert!(
            !paint_rows(&mut narrow, 4, 8).spinning(),
            "width 3 clips Row::View mark at col 3, so cadence does not spin"
        );
        assert!(
            paint_rows(&mut narrow, 5, 8).spinning(),
            "width 4 shows Row::View mark at col 3, so cadence spins"
        );

        let mut note_narrow = fresh();
        note_narrow.filing(1, "o/lune");
        assert!(
            !paint_rows(&mut note_narrow, 2, 8).spinning(),
            "width 1 clips note spinner at col 1, so cadence does not spin"
        );
        assert!(
            paint_rows(&mut note_narrow, 3, 8).spinning(),
            "width 2 shows note spinner at col 1, so cadence spins"
        );
    }

    #[test]
    fn sidebar_ticked_reports_only_visible_time_transitions() {
        let mut sidebar = fresh();
        let make = in_shell(1, going("make", 159, Front::Working));
        sidebar.hear(host(vec![session("s", 10, vec![make])], Vec::new()));
        let t0 = moment(160_500);
        let _ = seen_at(&mut sidebar, false, 32, 7, t0);
        assert_eq!(
            sidebar.due(t0),
            Some(t0.steady + Duration::from_millis(499))
        );
        assert!(!sidebar.ticked(moment(160_998), true));
        assert!(sidebar.ticked(moment(160_999), true));
        assert!(!sidebar.ticked(moment(161_500), true));

        let now = moment(170_000);
        sidebar.clock(now);
        sidebar.copied(&Copied::text(&Excerpt::of("copied".to_owned()).unwrap()));
        let fades = Level::Info.shows();
        assert_eq!(sidebar.due(now), Some(now.steady + fades));
        assert!(!sidebar.ticked(now + fades - Duration::from_millis(1), true));
        assert!(sidebar.ticked(now + fades, true));
        assert!(!sidebar.ticked(now + fades + Duration::from_secs(1), true));

        let pressed = moment(180_000);
        sidebar.focus(Keys::Sidebar, pressed.system);
        let _ = seen_at(&mut sidebar, true, 32, 12, pressed);
        sidebar.key(&char('g'), pressed);
        assert_eq!(sidebar.due(pressed), Some(pressed.steady + PAUSE));
        assert!(!sidebar.ticked(pressed + PAUSE - Duration::from_millis(1), true));
        assert!(sidebar.ticked(pressed + PAUSE, true));
        assert!(!sidebar.ticked(pressed + PAUSE + Duration::from_secs(1), true));
    }

    #[test]
    fn monotonic_ui_timers_survive_backward_wall_clock_steps() {
        let mut sidebar = two_sessions();
        let t0 = moment(200_000);
        sidebar.focus(Keys::Sidebar, t0.system);
        let area = Rect::new(0, 0, 32, 14);
        let mut buffer = Buffer::empty(area);
        sidebar.place(area);
        let _ = sidebar.draw(&mut buffer, area, t0.system);

        sidebar.key(&char('g'), t0);
        let shown_at = t0 + PAUSE;
        assert!(sidebar.ticked(shown_at, true));
        let _ = sidebar.draw(&mut buffer, area, shown_at.system);
        assert!(matches!(
            sidebar.modes.mode(),
            Mode::Pending(Pending::Chord(Lead::Go, ChordWait::Shown))
        ));

        let jumped_back = Moment {
            steady: shown_at.steady + Duration::from_millis(50),
            system: t0.system - Duration::from_secs(10),
        };
        assert_eq!(
            sidebar.due(jumped_back),
            None,
            "shown chord hint does not reschedule"
        );
        assert!(
            !sidebar.ticked(jumped_back, true),
            "shown chord hint does not re-dirty"
        );
        assert!(
            matches!(sidebar.bottom(), Bottom::Keys(GO, _)),
            "shown chord hint never vanishes on a backward wall-clock jump"
        );

        sidebar.key(&KeyEvent::from(KeyCode::Esc), jumped_back);
        sidebar.copied(&Copied::text(&Excerpt::of("link".to_owned()).unwrap()));
        let expired = Moment {
            steady: jumped_back.steady + Level::Info.shows(),
            system: jumped_back.system - Duration::from_secs(30),
        };
        assert!(
            sidebar.ticked(expired, true),
            "copied toast expires monotonically"
        );
        assert_eq!(sidebar.notices().toasts().len(), 0);
    }

    #[test]
    fn sidebar_view_tracks_drawn_notes_and_ignores_unshown_chord_state() {
        let mut sidebar = two_sessions();
        let t0 = moment(160_000);
        sidebar.focus(Keys::Sidebar, t0.system);
        let area = Rect::new(0, 0, 32, 14);
        let mut buffer = Buffer::empty(area);
        sidebar.place(area);
        let _ = sidebar.draw(&mut buffer, area, t0.system);

        let before = sidebar.view();
        noted(&mut sidebar, "far");
        assert_ne!(sidebar.view(), before, "SidebarView reflects a note");
        let _ = sidebar.image_going(None);
        assert_eq!(sidebar.view(), before);

        sidebar.key(&char('g'), t0);
        let waiting_view = sidebar.view();
        assert!(matches!(sidebar.bottom(), Bottom::Hint));

        let shown_at = t0 + PAUSE;
        assert!(sidebar.ticked(shown_at, true));
        assert_ne!(
            sidebar.view(),
            waiting_view,
            "SidebarView changes once the chord hint becomes shown"
        );
    }

    #[test]
    fn heard_after_idle_uses_current_wall_time_instead_of_stale_drawn_time() {
        let mut sidebar = fresh();
        let start = moment(160_000);
        let _ = seen_at(&mut sidebar, false, 32, 8, start);
        let after_idle = moment(260_000);
        let make = in_shell(1, going("make", 250, Front::Working));
        sidebar.heard(
            host(vec![session("s", 10, vec![make])], Vec::new()),
            after_idle.system,
        );
        assert_eq!(
            sidebar.due(after_idle),
            None,
            "a 10-second shell heard after idle is already long rather than waiting on stale drawn time"
        );
        assert_eq!(sidebar.counts.busy, 1);
    }

    #[test]
    fn far_future_shell_due_does_not_overflow_instant() {
        let mut sidebar = fresh();
        let far_future = i64::MAX - 10;
        let make = in_shell(1, going("make", far_future, Front::Working));
        let before_epoch = SystemTime::UNIX_EPOCH - Duration::from_secs(100);
        sidebar.heard(
            host(vec![session("s", 10, vec![make])], Vec::new()),
            before_epoch,
        );
        assert!(sidebar.due.is_some());

        let steady_now = Instant::now();
        let now = Moment {
            steady: steady_now,
            system: before_epoch,
        };
        assert_eq!(
            sidebar.due(now),
            None,
            "overflowing shell deadline degrades to None"
        );

        sidebar.clock(now);
        sidebar.copied(&Copied::text(&Excerpt::of("copied".to_owned()).unwrap()));
        assert_eq!(
            sidebar.due(now),
            Some(steady_now + Level::Info.shows()),
            "overflowing shell deadline does not suppress other timers"
        );
    }

    #[test]
    fn moving_in_the_sidebar_while_a_menu_waits_tucks_it_and_moves_at_once() {
        use crossterm::event::ModifierKeyCode;

        let mut sidebar = fresh();
        let shell = in_shell(1, ended("cargo test", Some(101), 3000));
        let other = in_shell(2, ended("make", Some(2), 3000));
        sidebar.hear(host(
            vec![own_session("s", 1, vec![shell, other])],
            Vec::new(),
        ));
        sidebar.focus(Keys::Sidebar, test_wall());
        type_in(&mut sidebar, "Gk");
        let first = sidebar.lit_spot().cloned();
        type_in(&mut sidebar, " c");
        let Asked::Printed { menu: reading, .. } = sidebar.key(&char('f'), moment(160_000)) else {
            panic!("reading did not start");
        };
        assert!(open_waiting(&sidebar).is_some_and(WaitingMenu::reading));

        let repeat_j =
            KeyEvent::new_with_kind(KeyCode::Char('j'), KeyModifiers::NONE, KeyEventKind::Repeat);
        assert_eq!(sidebar.key(&repeat_j, moment(160_025)), Asked::Nothing);
        assert!(
            open_waiting(&sidebar).is_some_and(WaitingMenu::reading),
            "a repeated key leaves a waiting sidebar menu open"
        );
        assert!(sidebar.modes.working_is_empty());
        assert_eq!(sidebar.lit_spot().cloned(), first);

        let shift = KeyEvent::from(KeyCode::Modifier(ModifierKeyCode::LeftShift));
        assert_eq!(sidebar.key(&shift, moment(160_050)), Asked::Nothing);
        assert!(
            open_waiting(&sidebar).is_some_and(WaitingMenu::reading),
            "a bare modifier leaves a waiting sidebar menu open"
        );
        assert!(sidebar.modes.working_is_empty());

        let ctrl_x = KeyEvent::new(KeyCode::Char('x'), KeyModifiers::CONTROL);
        assert_eq!(sidebar.key(&ctrl_x, moment(160_075)), Asked::Nothing);
        assert!(
            open_waiting(&sidebar).is_some_and(WaitingMenu::reading),
            "a modified non-closing key leaves a waiting sidebar menu open"
        );
        assert!(sidebar.modes.working_is_empty());
        assert_eq!(sidebar.lit_spot().cloned(), first);

        assert_eq!(sidebar.key(&char('j'), moment(160_100)), Asked::Nothing);
        assert_ne!(
            sidebar.lit_spot().cloned(),
            first,
            "j moves the highlight on the first press"
        );
        assert!(sidebar.open().is_none(), "the waiting box tucks away");
        assert!(
            sidebar.modes.working_contains(reading),
            "the reading goes on in the background"
        );
        let lines = screen(&mut sidebar, true, 40, 17);
        assert!(
            lines
                .iter()
                .any(|line| line.contains("Reading what `cargo test` printed…")),
            "{lines:?}"
        );
        let _ = sidebar.edit_if(|state| state.drop_menu(reading));
        assert!(
            sidebar.modes.working_is_empty(),
            "dropping a tucked menu clears its background spinner"
        );
    }

    #[test]
    fn leave_floating_waiting_tucks_only_waiting_floating_menus_and_keeps_their_notice() {
        let mut sidebar = fresh();
        let shell = in_shell(1, ended("cargo test", Some(101), 3000));
        sidebar.hear(host(vec![own_session("s", 1, vec![shell])], Vec::new()));
        sit(&mut sidebar, &own_view_of("s", 1, 1));
        float_a_menu(&mut sidebar);
        assert!(!sidebar.floating_waits());
        assert_eq!(
            sidebar.leave_floating_waiting(),
            LeftFloating::Stayed,
            "an interactive floating menu stays open"
        );
        assert!(sidebar.floating().is_some());

        assert_eq!(sidebar.key(&char('c'), moment(160_000)), Asked::Nothing);
        let Asked::Printed { menu, .. } = sidebar.key(&char('f'), moment(160_000)) else {
            panic!("floating reading did not start");
        };
        assert!(sidebar.floating_waits());
        sidebar.edit(|state| state.notify(Level::Error, "background note".to_owned()));
        assert_eq!(sidebar.leave_floating_waiting(), LeftFloating::Left);
        assert!(sidebar.floating().is_none());
        assert_eq!(sidebar.holding(), Holding::Nothing);
        assert!(sidebar.modes.working_contains(menu));
        assert_eq!(sidebar.notices.newest(), Some("background note"));

        sidebar.focus(Keys::Sidebar, test_wall());
        let before = sidebar.lit_spot().cloned();
        assert_eq!(sidebar.key(&char('k'), moment(163_000)), Asked::Nothing);
        assert_ne!(sidebar.lit_spot().cloned(), before);
        assert_eq!(
            sidebar.notices.newest(),
            Some("background note"),
            "pass-through sidebar key keeps a freshly promoted floating notice"
        );
        assert_eq!(sidebar.key(&char('x'), moment(163_100)), Asked::Nothing);
        assert_eq!(sidebar.notices.newest(), None, "x dismisses the notice");

        type_in(&mut sidebar, "G c");
        let Asked::Printed { .. } = sidebar.key(&char('f'), moment(163_200)) else {
            panic!("sidebar reading did not start");
        };
        assert!(!sidebar.floating_waits());
        assert_eq!(
            sidebar.leave_floating_waiting(),
            LeftFloating::Stayed,
            "a sidebar-docked waiting menu is not a floating menu"
        );
        assert!(open_waiting(&sidebar).is_some_and(WaitingMenu::reading));
    }

    #[test]
    fn a_pull_makes_its_worktree_behind_a_row_and_never_floats_a_box() {
        let mut sidebar = own_two_sessions();
        sit(&mut sidebar, &own_view_of("older", 1, 1));
        let issue = "https://github.com/lorenzolfm/lune/issues/9";
        let work = Work::parse(issue, None).unwrap();
        let context = sidebar
            .context_at(&Machine::Local, own_view_of("older", 1, 1), Origin::Views)
            .unwrap();
        let harness = sidebar.kept_harness();
        let Asked::Making { menu, .. } = sidebar.pull_in_menu(context, work, Pulls::Agent(harness))
        else {
            panic!("the tackle did not start");
        };
        assert!(sidebar.shown_making(Some(menu)), "lune shows the making");
        assert!(sidebar.floating().is_none());
        assert!(sidebar.making.contains_key(&menu));
        let row = |sidebar: &Sidebar| {
            sidebar.rows.iter().find_map(|row| match row {
                Row::Making {
                    menu: of,
                    failed,
                    here,
                    ..
                } if *of == menu => Some((*failed, *here)),
                _ => None,
            })
        };
        assert_eq!(row(&sidebar), Some((false, true)));
        assert_eq!(sidebar.here_row, Some(Spot::Making(Machine::Local, menu)));
        let last = sidebar.rows.last().map(Row::spot);
        assert_eq!(
            last,
            Some(Spot::Making(Machine::Local, menu)),
            "it ends its machine's rows"
        );

        sidebar.focus(Keys::Sidebar, test_wall());
        sidebar.light(Spot::Making(Machine::Local, menu));
        let enter = KeyEvent::from(KeyCode::Enter);
        assert_eq!(
            sidebar.key(&enter, moment(160_000)),
            Asked::ShowMaking {
                menu,
                focus: MakingFocus::TakeRight,
            }
        );

        assert_eq!(
            sidebar.pulled(menu, Err("it failed".to_owned()), Room::Free),
            Asked::Nothing
        );
        assert_eq!(row(&sidebar), Some((true, true)));
        assert!(sidebar.modes.working_is_empty());
        assert!(sidebar.making.is_empty());
        assert!(sidebar.shown_making(None));
        assert_eq!(row(&sidebar), None, "a failure left goes");
        assert!(sidebar.making(menu).is_none());
    }

    #[test]
    fn a_making_whose_machine_leaves_the_list_stays_lit_without_its_machine_row() {
        let mut sidebar = fresh();
        let far = Machine::Remote("far".parse().unwrap());
        sidebar.hear(Host {
            remotes: vec![remote("far", up(Vec::new(), Vec::new()))],
            ..host(Vec::new(), Vec::new())
        });
        let work = Work::parse("https://github.com/lorenzolfm/lune/issues/9", None).unwrap();
        let context = Context::of_machine(far.clone(), Origin::Sidebar);
        let harness = sidebar.kept_harness();
        let Asked::Making { menu, .. } = sidebar.pull_in_menu(context, work, Pulls::Agent(harness))
        else {
            panic!("the tackle did not start");
        };
        assert!(sidebar.shown_making(Some(menu)), "lune shows the making");
        sidebar.hear(host(Vec::new(), Vec::new()));
        let spot = Spot::Making(far, menu);
        let header =
            |row: &Row| matches!(row, Row::Machine { machine, .. } if *machine != Machine::Local);
        assert!(!sidebar.rows.iter().any(header), "far has no row now");
        assert_eq!(sidebar.rows.last().map(Row::spot), Some(spot.clone()));

        sidebar.focus(Keys::Sidebar, test_wall());
        sidebar.light(spot.clone());
        let lines = screen(&mut sidebar, true, 32, 12);
        assert!(
            lines.iter().any(|line| line.contains("#9 · being made")),
            "{lines:?}"
        );
        for fold in [KeyCode::Left, KeyCode::Right] {
            let asked = sidebar.key(&KeyEvent::from(fold), moment(160_000));
            assert_eq!(asked, Asked::Nothing, "a making's row folds nothing");
            assert_eq!(sidebar.lit_spot(), Some(&spot));
        }
    }

    #[test]
    fn a_tucked_reading_menu_refuses_to_open_an_agent_once_the_shell_went_on() {
        let mut sidebar = fresh();
        let shells = |doing: Doing| {
            host(
                vec![own_session("s", 1, vec![in_shell(1, doing)])],
                Vec::new(),
            )
        };
        sidebar.hear(shells(ended("cargo test", Some(101), 3000)));
        sidebar.focus(Keys::Sidebar, test_wall());
        type_in(&mut sidebar, "G c");
        let Asked::Printed { menu: number, .. } = sidebar.key(&char('f'), moment(160_000)) else {
            panic!("reading did not start");
        };
        assert_eq!(sidebar.key(&char('k'), moment(160_100)), Asked::Nothing);
        assert!(sidebar.open().is_none());
        assert!(sidebar.modes.working_contains(number));

        sidebar.hear(shells(going("cargo build", 200, Front::Working)));
        assert_eq!(
            sidebar.printed(number, Ok(Printed::Nothing)),
            Asked::Nothing
        );
        assert!(sidebar.modes.working_is_empty());
        assert_eq!(
            sidebar.notices.newest(),
            Some(
                "menu: terminal 1's shell went on as lune read what `cargo test` printed; ask again"
            )
        );
    }

    #[test]
    fn input_between_resize_and_draw_uses_the_resized_layout_and_draw_takes_shared_self() {
        let mut sidebar = two_sessions();
        let wall = test_wall();
        sidebar.focus(Keys::Sidebar, wall);
        let tall = Rect::new(0, 0, 32, 17);
        sidebar.place(tall);
        let _ = sidebar.aloud(Some(aloud::Shown::Reading {
            whose: aloud::Whose::Selection,
            text: "reading aloud".to_owned(),
            paused: false,
        }));
        let tall_stop = Position::new(tall.right() - 3, tall.bottom() - 3);
        assert_eq!(
            sidebar.aloud_buttons().at(tall_stop).copied(),
            Some(aloud::Button::Stop),
            "aloud buttons update immediately on place before any draw"
        );

        for _ in 0..4 {
            sidebar.key(&char('j'), moment(160_000));
        }
        assert_eq!(sidebar.viewport.top(), 0);

        let short = Rect::new(0, 0, 32, 8);
        sidebar.place(short);
        let short_stop = Position::new(short.right() - 3, short.bottom() - 3);
        assert_eq!(
            sidebar.aloud_buttons().at(tall_stop).copied(),
            None,
            "old button spot is gone before any draw"
        );
        assert_eq!(
            sidebar.aloud_buttons().at(short_stop).copied(),
            Some(aloud::Button::Stop),
            "new button spot is ready before any draw"
        );
        assert!(
            sidebar.viewport.top() > 0,
            "resizing smaller reveals the lit row immediately before any draw"
        );
        let top_before_draw = sidebar.viewport.top();
        let expected_lit = sidebar.lit_spot().cloned();
        let rows = framed_rows(short);
        let lit_row = sidebar.lit_index().unwrap();
        let lit_line = sidebar.rows.line_of(lit_row);
        let lit_y = rows.y + u16::try_from(HEADER + lit_line - sidebar.viewport.top()).unwrap();

        let draw_shared =
            |sidebar: &Sidebar, buffer: &mut Buffer| sidebar.draw(buffer, short, wall);
        let mut buffer = Buffer::empty(short);
        let _ = draw_shared(&sidebar, &mut buffer);
        assert_eq!(sidebar.viewport.top(), top_before_draw);
        assert_eq!(sidebar.lit_spot().cloned(), expected_lit);

        let left = MouseButton::Left;
        sidebar.mouse(mouse(MouseEventKind::Down(left), 10, lit_y), wall);
        let asked = sidebar.mouse(mouse(MouseEventKind::Up(left), 10, lit_y), wall);
        assert_eq!(
            asked,
            Asked::Show {
                on: Machine::Local,
                place: lit_place(&sidebar).unwrap(),
            }
        );

        let narrow = Rect::new(0, 0, COLLAPSED, 8);
        sidebar.collapse(narrow);
        assert_eq!(sidebar.aloud_buttons(), &Spots::default());
        let draw_collapsed_shared =
            |sidebar: &Sidebar, buffer: &mut Buffer| sidebar.draw(buffer, narrow, wall);
        let mut collapsed_buffer = Buffer::empty(narrow);
        let _ = draw_collapsed_shared(&sidebar, &mut collapsed_buffer);
    }

    #[test]
    fn event_rebuilds_use_their_own_wall_time_without_a_prior_draw_or_tick() {
        let mut sidebar = fresh();
        let make = in_shell(1, going("make", 159, Front::Working));
        sidebar.heard(
            host(vec![session("s", 10, vec![make])], Vec::new()),
            moment(160_000).system,
        );
        assert_eq!(sidebar.counts.busy, 0);
        assert!(sidebar.due.is_some());

        let later = moment(162_000);
        sidebar.focus(Keys::Sidebar, later.system);
        assert_eq!(
            sidebar.counts.busy, 1,
            "focus rebuild uses the event's wall time rather than stale or epoch time"
        );
        assert_eq!(sidebar.due, None);
    }

    #[test]
    fn clicking_an_open_menu_closes_it_without_activating_or_lifting_hidden_rows() {
        let mut sidebar = two_sessions();
        let wall = test_wall();
        let now = moment(160_000);
        let framed = Rect::new(0, 0, 32, 16);
        let rows_area = framed_rows(framed);
        sidebar.focus(Keys::Sidebar, wall);
        sidebar.place(framed);
        step_onto_its_first_view(&mut sidebar);

        assert_eq!(sidebar.key(&char(' '), now), Asked::Nothing);
        assert!(sidebar.open().is_some());
        let menu_top = sidebar.viewport.laid().unwrap().notes_y;
        assert!(
            usize::from(menu_top - rows_area.y) < HEADER + sidebar.lines(),
            "the open menu covers rows underneath it"
        );

        let left = MouseButton::Left;
        assert_eq!(
            sidebar.mouse(mouse(MouseEventKind::Down(left), 5, menu_top), wall),
            Asked::Nothing
        );
        assert!(sidebar.open().is_none());
        assert_eq!(
            sidebar.mouse(mouse(MouseEventKind::Drag(left), 5, menu_top + 2), wall),
            Asked::Nothing
        );
        assert!(
            !matches!(sidebar.viewport.moving(), Some(Moving::Lifted(_))),
            "dragging from a row that was covered by the open menu does not lift a hidden row"
        );
        let _ = sidebar.mouse(mouse(MouseEventKind::Up(left), 5, menu_top + 2), wall);

        assert_eq!(sidebar.key(&char(' '), now), Asked::Nothing);
        assert!(sidebar.open().is_some());
        let menu_top = sidebar.viewport.laid().unwrap().notes_y;
        assert_eq!(
            sidebar.mouse(mouse(MouseEventKind::Down(left), 5, menu_top), wall),
            Asked::Nothing
        );
        assert!(sidebar.open().is_none());
        assert_eq!(
            sidebar.mouse(mouse(MouseEventKind::Up(left), 5, menu_top), wall),
            Asked::Take,
            "clicking on the open menu closes it without activating the hidden row underneath"
        );
    }

    #[test]
    fn collapse_clears_active_mouse_drag_and_allows_draw_collapsed() {
        let mut sidebar = two_sessions();
        let wall = test_wall();
        let framed = Rect::new(0, 0, 32, 16);
        let rows_area = framed_rows(framed);
        sidebar.focus(Keys::Sidebar, wall);
        sidebar.place(framed);

        let project_row = sidebar
            .rows
            .iter()
            .position(|row| matches!(row, Row::Project { .. }))
            .unwrap();
        let project_line = sidebar.rows.first_line_of(project_row);
        let y = rows_area.y + u16::try_from(HEADER + project_line).unwrap();
        let left = MouseButton::Left;

        let narrow = Rect::new(0, 0, COLLAPSED, 16);
        assert_eq!(
            sidebar.mouse(mouse(MouseEventKind::Down(left), 10, y), wall),
            Asked::Nothing
        );
        assert!(matches!(
            sidebar.viewport.moving(),
            Some(Moving::Down { .. })
        ));
        sidebar.collapse(narrow);
        assert!(sidebar.viewport.moving().is_none());

        sidebar.place(framed);
        assert_eq!(
            sidebar.mouse(mouse(MouseEventKind::Down(left), 10, y), wall),
            Asked::Nothing
        );
        assert_eq!(
            sidebar.mouse(mouse(MouseEventKind::Drag(left), 10, y + 2), wall),
            Asked::Take
        );
        assert!(matches!(sidebar.viewport.moving(), Some(Moving::Lifted(_))));

        sidebar.collapse(narrow);
        assert!(matches!(sidebar.viewport, Viewport::Collapsed { .. }));
        assert!(sidebar.viewport.moving().is_none());

        let mut buffer = Buffer::empty(narrow);
        let _ = sidebar.draw(&mut buffer, narrow, wall);
    }

    #[test]
    fn all_keys_scrolls_from_relayout_without_a_prior_draw() {
        let mut sidebar = two_sessions();
        let wall = test_wall();
        let now = moment(160_000);
        let framed = Rect::new(0, 0, 33, 22);
        sidebar.focus(Keys::Sidebar, wall);
        sidebar.place(framed);

        assert_eq!(sidebar.key(&char('?'), now), Asked::Nothing);
        for _ in 0..200 {
            assert_eq!(sidebar.key(&char('j'), now), Asked::Nothing);
        }
        assert_eq!(sidebar.key(&char('k'), now), Asked::Nothing);

        let mut buffer = Buffer::empty(framed);
        let _ = sidebar.draw(&mut buffer, framed, wall);
        let rows_area = framed_rows(framed);
        let second_to_last: String = (rows_area.x..rows_area.right() - 1)
            .map(|x| buffer[(x, rows_area.bottom() - 2)].symbol())
            .collect();
        assert_eq!(second_to_last.trim_end(), " Super o  Project: Open");
    }

    #[test]
    fn idle_tick_leaves_layout_clean_and_returns_false() {
        let mut sidebar = two_sessions();
        let now = moment(160_000);
        let framed = Rect::new(0, 0, 32, 16);
        sidebar.focus(Keys::Sidebar, now.system);
        sidebar.place(framed);

        assert!(!sidebar.ticked(now + Duration::from_millis(50), false));
        let mut buffer = Buffer::empty(framed);
        let _ = sidebar.draw(&mut buffer, framed, now.system);
    }

    #[test]
    fn clicking_a_row_does_not_activate_a_different_row_when_rows_shift_before_release() {
        let wall = test_wall();
        let framed = Rect::new(0, 0, 32, 16);
        let rows_area = framed_rows(framed);
        let left = MouseButton::Left;

        let mut sidebar = two_sessions();
        sidebar.focus(Keys::Sidebar, wall);
        sidebar.place(framed);
        let older_view = Spot::Local(view_of("older", 10, 1));
        let view_index = sidebar.row_of(&older_view).unwrap();
        let view_line = sidebar.rows.line_of(view_index);
        let view_y = rows_area.y + u16::try_from(HEADER + view_line).unwrap();

        assert_eq!(
            sidebar.mouse(mouse(MouseEventKind::Down(left), 10, view_y), wall),
            Asked::Nothing
        );
        sidebar.hear(host(
            vec![session(
                "newer",
                20,
                vec![view(1, 0, "/w/b", "fish"), view(2, 0, "/w/c", "fish")],
            )],
            Vec::new(),
        ));
        assert!(
            sidebar
                .line_of(view_y, rows_area)
                .and_then(|line| sidebar.row_at(line))
                .is_some(),
            "another row shifted into the pressed line"
        );
        assert_eq!(
            sidebar.mouse(mouse(MouseEventKind::Up(left), 10, view_y), wall),
            Asked::Take,
            "releasing after the pressed row disappears never activates the shifted row"
        );

        let mut sidebar = two_sessions();
        sidebar.focus(Keys::Sidebar, wall);
        sidebar.place(framed);
        let newer_spot = Spot::Local(Place::Session(listed("newer", 20)));
        let newer_index = sidebar.row_of(&newer_spot).unwrap();
        let newer_line = sidebar.rows.first_line_of(newer_index);
        let newer_y = rows_area.y + u16::try_from(HEADER + newer_line).unwrap();

        assert_eq!(
            sidebar.mouse(mouse(MouseEventKind::Down(left), 10, newer_y), wall),
            Asked::Nothing
        );
        sidebar.hear(host(
            vec![
                session("alpha", 5, vec![view(1, 0, "/w/a", "fish")]),
                session(
                    "older",
                    10,
                    vec![
                        view(2, 1, "/w/c", "nvim src/main.rs"),
                        view(1, 0, "/w/lune/main", "claude"),
                    ],
                ),
                session("newer", 20, vec![view(1, 0, "/w/b", "fish")]),
            ],
            Vec::new(),
        ));
        let shifted_at = sidebar
            .line_of(newer_y, rows_area)
            .and_then(|line| sidebar.row_at(line))
            .map(|at| sidebar.rows[at].spot());
        assert_ne!(shifted_at, Some(newer_spot));
        assert_eq!(
            sidebar.mouse(mouse(MouseEventKind::Up(left), 10, newer_y), wall),
            show_here(Place::Session(listed("newer", 20))),
            "releasing activates the pressed row rather than the row that shifted under the pointer"
        );
    }

    #[test]
    fn all_keys_scroll_uses_the_bottom_room_left_once_a_notice_goes() {
        let mut sidebar = two_sessions();
        let wall = test_wall();
        let now = moment(160_000);
        let framed = Rect::new(0, 0, 33, 22);
        sidebar.focus(Keys::Sidebar, wall);
        sidebar.place(framed);

        assert_eq!(sidebar.key(&char('?'), now), Asked::Nothing);
        for _ in 0..200 {
            assert_eq!(sidebar.key(&char('j'), now), Asked::Nothing);
        }
        let note = "a long error note ".repeat(8);
        sidebar.notify(Level::Error, note);
        assert_eq!(sidebar.key(&char('j'), now), Asked::Nothing);
        sidebar.dismiss_notice();
        assert_eq!(sidebar.notices().toasts().len(), 0);
        assert_eq!(sidebar.key(&char('j'), now), Asked::Nothing);
        assert_eq!(sidebar.key(&char('k'), now), Asked::Nothing);

        let mut buffer = Buffer::empty(framed);
        let _ = sidebar.draw(&mut buffer, framed, wall);
        let rows_area = framed_rows(framed);
        let second_to_last: String = (rows_area.x..rows_area.right() - 1)
            .map(|x| buffer[(x, rows_area.bottom() - 2)].symbol())
            .collect();
        assert_eq!(second_to_last.trim_end(), " Super o  Project: Open");
    }

    #[test]
    fn sidebar_view_tracks_viewport_and_draw_handles_collapsed_and_expanded() {
        let wall = test_wall();
        let framed = Rect::new(0, 0, COLUMNS, 16);
        let mut sidebar = Sidebar::new(
            Folds::default(),
            News::default(),
            Kept::default(),
            "mac".to_owned(),
            framed,
            moment(0),
        );
        sidebar.hear(with_nvim());
        assert!(matches!(sidebar.view(), SidebarView::Expanded(_)));

        let mut expanded_buffer = Buffer::empty(framed);
        let _ = sidebar.draw(&mut expanded_buffer, framed, wall);

        let narrow = Rect::new(0, 0, COLLAPSED, 16);
        sidebar.collapse(narrow);
        assert!(matches!(sidebar.view(), SidebarView::Collapsed { .. }));
        let mut collapsed_buffer = Buffer::empty(narrow);
        let (drawn, cadence) = sidebar.draw(&mut collapsed_buffer, narrow, wall);
        assert!(matches!(drawn, Drawn::Nothing));
        assert_eq!(cadence, Cadence::default());

        let taller = Rect::new(0, 0, COLLAPSED, 20);
        sidebar.collapse(taller);
        let mut taller_buffer = Buffer::empty(taller);
        let _ = sidebar.draw(&mut taller_buffer, taller, wall);

        sidebar.place(framed);
        assert!(matches!(sidebar.view(), SidebarView::Expanded(_)));
        let _ = sidebar.draw(&mut expanded_buffer, framed, wall);
    }

    #[test]
    fn set_fold_relayouts_when_fold_folder_is_lost_on_an_unchanged_fold() {
        let dir = tempfile::tempdir().unwrap();
        let folder = crate::state::Folder::at(dir.path().to_owned());
        let folds = Folds::shared(&folder);
        let framed = Rect::new(0, 0, 32, 16);
        let wall = test_wall();
        let now = moment(160_000);
        let mut sidebar = Sidebar::new(
            folds,
            News::default(),
            Kept::default(),
            "mac".to_owned(),
            framed,
            moment(0),
        );
        sidebar.hear(with_nvim());
        sidebar.focus(Keys::Sidebar, wall);

        let sessions = dir.path().join("folded");
        std::fs::remove_dir_all(&sessions).unwrap();
        std::fs::write(&sessions, "blocked").unwrap();

        assert_eq!(sidebar.key(&char('l'), now), Asked::Nothing);
        assert!(sidebar.folds.lost().is_some());

        let mut buffer = Buffer::empty(framed);
        let _ = sidebar.draw(&mut buffer, framed, wall);
    }

    #[test]
    fn a_closed_view_s_mark_goes_once_it_stays_gone_with_no_new_host() {
        let mut sidebar = own_two_sessions();
        let older = |view| own_view_of("older", 1, view);
        sit(&mut sidebar, &older(2));
        sidebar.focus(Keys::Sidebar, test_wall());
        let lit = sidebar.lit_spot().cloned();
        let key = sidebar.rows.iter().find_map(|row| match row {
            Row::View { place, view_id, .. } if Some(row.spot()) == lit => {
                Some(place.listed().key(*view_id))
            }
            _ => None,
        });
        let key = key.expect("nvim's row is lit");
        let _ = sidebar.ticked(moment(160_000), true);
        sidebar.key(&char('u'), moment(161_000));
        sit(&mut sidebar, &older(1));
        assert!(sidebar.news.is_unread(key));

        sidebar.hear(host(
            vec![
                own_session("young", 2, vec![view(1, 0, "/w/b", "fish")]),
                own_session("older", 1, vec![view(1, 0, "/w/lune/main", "claude")]),
            ],
            Vec::new(),
        ));
        let closed = moment(170_000);
        let _ = sidebar.ticked(closed, true);
        let _ = sidebar.ticked(closed + GONE - Duration::from_millis(1), true);
        assert!(sidebar.news.is_unread(key));
        let _ = sidebar.ticked(closed + GONE, true);
        assert!(!sidebar.news.is_unread(key));
    }

    #[test]
    fn ticked_relayouts_when_news_loses_sharing_without_row_changes() {
        let dir = tempfile::tempdir().unwrap();
        let runtime = dir.path().join("lune");
        let news = News::within(&runtime);
        assert!(news.lost().is_none());
        let framed = Rect::new(0, 0, 32, 16);
        let start = moment(160_000);
        let mut sidebar = Sidebar::new(
            Folds::default(),
            news,
            Kept::default(),
            "mac".to_owned(),
            framed,
            moment(0),
        );
        sidebar.hear(host(
            vec![own_session("s", 1, vec![view(1, 0, "/w/a", "fish")])],
            Vec::new(),
        ));
        sit(&mut sidebar, &own_view_of("s", 1, 1));
        assert!(!sidebar.ticked(start, true));

        let stayed = runtime.join("stayed");
        std::fs::remove_dir_all(&stayed).unwrap();
        std::fs::write(&stayed, "blocked").unwrap();

        let after_dwell = start + Duration::from_secs(2);
        assert!(
            sidebar.ticked(after_dwell, true),
            "losing news sharing on a row-neutral dwell reports changed"
        );
        assert!(sidebar.news.lost().is_some());

        let mut buffer = Buffer::empty(framed);
        let _ = sidebar.draw(&mut buffer, framed, after_dwell.system);
    }

    #[test]
    fn aimed_view_falls_back_to_the_shown_worktree_when_the_focused_view_is_not_listed() {
        let mut sidebar = two_sessions();
        let older = tab_of(10, 0);
        sidebar.sit(
            Seat {
                on: Machine::Local,
                project: ProjectId::of(10).unwrap(),
                at: Sitting::Worktree {
                    worktree: older,
                    layout: SeatedLayout::Live {
                        arranged: Grouped::Tabs,
                        version: None,
                        view: None,
                    },
                },
            },
            test_wall(),
        );
        assert_eq!(sidebar.here_place(), None);
        assert_eq!(
            sidebar.view_context(),
            sidebar.worktree_context(),
            "a shown worktree whose focused view is unlisted falls back to its worktree"
        );
        let ctx = sidebar.view_context();
        assert!(ctx.view_row().is_none());
        assert!(
            ctx.worktree_row()
                .is_some_and(|row| row.place.worktree == older)
        );
    }

    #[test]
    fn fresh_cached_usage_drops_expired_windows_and_session_cost() {
        use lune_protocol::telemetry::{TelemetryText, UsageWindow, UsedPermille};

        let wall = SystemTime::UNIX_EPOCH + Duration::from_secs(1_800_000_007);
        let window = |label: &str, resets_at: Option<SystemTime>| UsageWindow {
            label: TelemetryText::parse(label).unwrap(),
            used_permille: UsedPermille::try_new(500).unwrap(),
            resets_at,
        };
        let mixed = AgentUsage::new(
            vec![
                window("5h", Some(wall)),
                window("7d", Some(wall + Duration::from_mins(1))),
            ],
            Some(420_000),
        )
        .unwrap();
        let (harness, kept) =
            fresh_cached_usage(&(agents::Harness::ClaudeCode, mixed), wall).unwrap();
        assert_eq!(harness, agents::Harness::ClaudeCode);
        assert_eq!(kept.windows().len(), 1);
        assert_eq!(kept.windows()[0].label.as_str(), "7d");
        assert_eq!(kept.session_cost_micro_usd(), None);

        let all_expired = AgentUsage::new(
            vec![window("5h", Some(wall - Duration::from_secs(1)))],
            Some(420_000),
        )
        .unwrap();
        assert_eq!(
            fresh_cached_usage(&(agents::Harness::ClaudeCode, all_expired), wall),
            None
        );

        let undated = AgentUsage::new(vec![window("5h", None)], Some(100_000)).unwrap();
        let (_, undated_kept) =
            fresh_cached_usage(&(agents::Harness::Antigravity, undated), wall).unwrap();
        assert_eq!(undated_kept.windows().len(), 1);
        assert_eq!(undated_kept.session_cost_micro_usd(), None);
    }

    #[test]
    fn afloat_duplicate_pull_from_link_shows_floating_on_its_way_note() {
        let mut sidebar = own_two_sessions();
        sit(&mut sidebar, &own_view_of("older", 1, 1));
        let context = sidebar.view_context();
        sidebar.float_menu(context.clone());
        let link = "https://github.com/cashubtc/cdk/pull/2736";
        assert_eq!(sidebar.key(&char('r'), moment(160_000)), Asked::Nothing);
        assert_eq!(sidebar.key(&char('l'), moment(160_001)), Asked::Nothing);
        for c in link.chars() {
            assert_eq!(sidebar.key(&char(c), moment(160_002)), Asked::Nothing);
        }
        let Asked::Making { menu, .. } =
            sidebar.key(&KeyEvent::from(KeyCode::Enter), moment(160_003))
        else {
            panic!("the review did not start");
        };

        sidebar.float_menu(context);
        assert_eq!(sidebar.key(&char('r'), moment(160_010)), Asked::Nothing);
        assert_eq!(sidebar.key(&char('l'), moment(160_011)), Asked::Nothing);
        for c in link.chars() {
            assert_eq!(sidebar.key(&char(c), moment(160_012)), Asked::Nothing);
        }
        assert_eq!(
            sidebar.key(&KeyEvent::from(KeyCode::Enter), moment(160_013)),
            Asked::ShowMaking {
                menu,
                focus: MakingFocus::TakeRight,
            }
        );
        let toast = sidebar
            .notices()
            .toasts()
            .next()
            .map(|toast| (toast.level(), toast.text()));
        assert!(
            matches!(toast, Some((Level::Info, note)) if note.contains("is on its way")),
            "a duplicate pull from a floating menu toasts that it is on its way: {toast:?}"
        );
    }

    #[test]
    fn renaming_a_project_keeps_the_sidebar_highlight_on_the_project_and_its_views() {
        let mut sidebar = own_two_sessions();
        sidebar.focus(Keys::Sidebar, test_wall());

        let young_project = Spot::Local(Place::Session(Listed::new_project("young", 2)));
        sidebar.light(young_project);
        assert_eq!(
            sidebar.lit_spot(),
            Some(&Spot::Local(Place::Session(Listed::new_project(
                "young", 2
            ))))
        );

        let renamed = |name: &str| {
            host(
                vec![
                    own_session(name, 2, vec![view(1, 0, "/w/b", "fish")]),
                    own_session(
                        "older",
                        1,
                        vec![
                            view(2, 1, "/w/c", "nvim src/main.rs"),
                            view(1, 0, "/w/lune/main", "claude"),
                        ],
                    ),
                ],
                vec![in_own(
                    agent("older", 1, Status::Waiting, Some("fold")),
                    1,
                    1,
                )],
            )
        };

        sidebar.hear(renamed("gamma"));
        assert_eq!(
            sidebar.lit_spot(),
            Some(&Spot::Local(Place::Session(Listed::new_project(
                "gamma", 2
            )))),
            "project highlight stays on the renamed project"
        );
        let lines = screen(&mut sidebar, true, 32, 12);
        assert!(
            lines.iter().any(|line| line.contains("gamma")),
            "sidebar renders the new project name: {lines:#?}"
        );
        assert!(
            !lines.iter().any(|line| line.contains("young")),
            "sidebar drops the old project name: {lines:#?}"
        );

        let gamma_view = Spot::Local(own_view_of("gamma", 2, 1));
        sidebar.light(gamma_view);
        sidebar.hear(renamed("delta"));
        assert_eq!(
            sidebar.lit_spot(),
            Some(&Spot::Local(own_view_of("delta", 2, 1))),
            "view highlight stays on the renamed project's view"
        );
        assert_eq!(
            sidebar.row_context().project().map(|project| project
                .listed()
                .name()
                .as_str()
                .to_owned()),
            Some("delta".to_owned())
        );

        let stale_worktree = WorktreePlace {
            project: ProjectRow::new("young", 2),
            worktree: tab_of(2, 0),
        };
        let fresh_row = sidebar
            .worktree_row_of(&Machine::Local, &stale_worktree)
            .expect("stale project name still resolves the worktree by id");
        assert_eq!(
            fresh_row.place.project.listed().name().as_str(),
            "delta",
            "worktree_row_of refreshes the project name from the live shelf"
        );

        assert_eq!(sidebar.key(&char('d'), moment(170_000)), Asked::Nothing);
        sidebar.hear(renamed("epsilon"));
        assert!(
            matches!(
                sidebar.key(&char('d'), moment(170_010)),
                Asked::Close {
                    on: Machine::Local,
                    act: Act::View(view),
                    ..
                } if view.key().id.get() == 1
            ),
            "dd close chord survives a project rename between the two presses"
        );
        sidebar.hear(renamed("zeta"));
        assert!(
            matches!(
                &sidebar.lit,
                Some(Lit::Closing { spot, .. })
                    if *spot == Spot::Local(own_view_of("zeta", 2, 1))
            ),
            "a closing highlight stays closing and refreshes its project name across rename: {:?}",
            sidebar.lit
        );
    }

    #[test]
    fn place_and_spot_same_match_by_id_and_reject_mismatched_identities() {
        let young = Place::Session(Listed::new_project("young", 2));
        let renamed = Place::Session(Listed::new_project("delta", 2));
        let other = Place::Session(Listed::new_project("young", 3));
        let view = own_view_of("young", 2, 1);

        assert!(young.same(&renamed));
        assert!(!young.same(&other));
        assert!(!young.same(&view));

        let local_young = Spot::Local(young.clone());
        let local_renamed = Spot::Local(renamed);
        let remote_young = Spot::Remote(nixos(), young);
        assert!(local_young.same(&local_renamed));
        assert!(!local_young.same(&remote_young));
        assert!(!local_young.same(&Spot::Machine(Machine::Local)));
    }

    #[test]
    fn unread_from_a_view_acts_on_that_view_even_when_cursor_is_elsewhere_or_folded() {
        let mut sidebar = two_sessions();
        let older_view = view_of("older", 10, 1);
        let newer_view = view_of("newer", 20, 1);
        sit(&mut sidebar, &older_view);

        sidebar.focus(Keys::Sidebar, test_wall());
        sidebar.light(Spot::Local(newer_view.clone()));
        sidebar.focus(Keys::Terminal, test_wall());

        let view_ctx = sidebar.view_context();
        let agent = sidebar.agent_for(&view_ctx);
        assert_eq!(
            sidebar.act_in_menu(
                &view_ctx,
                Action::UnreadTerminal,
                agent,
                moment(160_000).system
            ),
            Asked::Nothing
        );
        let older_key = listed("older", 10).key(view_id_in(10, 1));
        let newer_key = listed("newer", 20).key(view_id_in(20, 1));
        assert!(
            sidebar.news.is_unread(older_key),
            "Unread from a view marks the focused view unread"
        );
        assert!(
            !sidebar.news.is_unread(newer_key),
            "Unread does not touch the sidebar's highlighted row"
        );
        assert_eq!(
            sidebar.holding(),
            Holding::Nothing,
            "Unread from a view opens no menu in the sidebar"
        );
        assert_eq!(
            sidebar.lit_spot(),
            Some(&Spot::Local(newer_view)),
            "Unread from a view leaves the sidebar's highlight in place"
        );

        sidebar.focus(Keys::Sidebar, test_wall());
        sidebar.light(Spot::Local(older_view.clone()));
        sidebar.key(&char('h'), moment(160_001));
        sidebar.focus(Keys::Terminal, test_wall());
        assert!(
            !sidebar
                .rows
                .iter()
                .any(|row| row.spot() == Spot::Local(older_view.clone())),
            "the focused view's worktree is folded out of the sidebar rows"
        );

        assert_eq!(
            sidebar.act_in_menu(
                &view_ctx,
                Action::UnreadTerminal,
                agent,
                moment(160_001).system
            ),
            Asked::Nothing
        );
        assert!(
            !sidebar.news.is_unread(older_key),
            "Unread toggles off even while the view's worktree is folded"
        );

        sidebar.hear(host(
            vec![session("newer", 20, vec![view(2, 0, "/w/newer", "fish")])],
            Vec::new(),
        ));
        assert_eq!(
            sidebar.act_in_menu(
                &view_ctx,
                Action::UnreadTerminal,
                agent,
                moment(160_002).system
            ),
            Asked::Nothing
        );
        assert!(
            !sidebar.news.is_unread(older_key),
            "Unread on a gone view writes no stale mark"
        );
        assert_eq!(sidebar.notices.newest(), Some("menu: that view is gone"));
    }

    #[test]
    fn unread_from_a_view_still_toggles_after_the_project_is_renamed() {
        let mut sidebar = two_sessions();
        let older_view = view_of("older", 10, 1);
        sit(&mut sidebar, &older_view);

        let view_ctx = sidebar.view_context();
        let agent = sidebar.agent_for(&view_ctx);
        let key = listed("older", 10).key(view_id_in(10, 1));

        sidebar.hear(host(
            vec![
                session("renamed", 10, vec![view(1, 0, "/w/older", "fish")]),
                session("newer", 20, vec![view(1, 0, "/w/newer", "fish")]),
            ],
            Vec::new(),
        ));

        assert_eq!(
            sidebar.act_in_menu(
                &view_ctx,
                Action::UnreadTerminal,
                agent,
                moment(160_000).system
            ),
            Asked::Nothing
        );
        assert!(
            sidebar.news.is_unread(key),
            "Unread identifies the view by ProjectId and ViewId across a project rename"
        );
        assert_eq!(sidebar.notices.newest(), None);
    }

    #[test]
    fn toggling_unread_on_a_remote_view_with_an_overlapping_local_key_does_not_panic() {
        let local_project = session("main", 10, vec![view(1, 0, "/w/a", "claude")]);
        let remote_project = session("main", 10, vec![view(1, 0, "/w/b", "fish")]);
        let done_agent = agent("main", 1, Status::Done, Some("done"));
        let snapshot = Host {
            remotes: vec![remote("nixos", up(vec![remote_project], Vec::new()))],
            ..host(vec![local_project], vec![done_agent])
        };

        let mut sidebar = fresh();
        sidebar.hear(snapshot);
        sidebar.focus(Keys::Sidebar, test_wall());

        let key = listed("main", 10).key(view_id_in(10, 1));
        assert!(sidebar.view_is_dotted(&Machine::Local, key));
        assert!(!sidebar.view_is_dotted(&Machine::Remote(nixos()), key));

        let remote_spot = Spot::Remote(nixos(), view_of("main", 10, 1));
        sidebar.light(remote_spot);
        assert_eq!(
            sidebar.key(&char('u'), moment(160_000)),
            Asked::Nothing,
            "toggling unread on a remote view with an overlapping local key succeeds"
        );
        assert!(sidebar.news.is_unread(key));
    }

    #[test]
    fn toggling_unread_on_a_local_view_survives_ticks_when_a_remote_shares_its_project_id() {
        let local_project = session(
            "main",
            10,
            vec![view(1, 0, "/w/a", "fish"), view(2, 0, "/w/a", "fish")],
        );
        let remote_project = session("main", 10, vec![view(1, 0, "/w/b", "fish")]);
        let snapshot = Host {
            remotes: vec![remote("nixos", up(vec![remote_project], Vec::new()))],
            ..host(vec![local_project], Vec::new())
        };

        let mut sidebar = fresh();
        sidebar.hear(snapshot);
        sidebar.focus(Keys::Sidebar, test_wall());

        let at = moment(160_000);
        let local_view_2 = Spot::Local(view_of("main", 10, 2));
        let key = listed("main", 10).key(view_id_in(10, 2));
        sidebar.light(local_view_2);
        assert_eq!(sidebar.key(&char('u'), at), Asked::Nothing);
        assert!(sidebar.news.is_unread(key));

        let _ = sidebar.ticked(at, true);
        let _ = sidebar.ticked(at + GONE, true);
        assert!(
            sidebar.news.is_unread(key),
            "remote sharing the project id does not cause local view unread mark to be forgotten"
        );
        assert_eq!(
            sidebar.key(&char('u'), at + GONE),
            Asked::Nothing,
            "toggling unread back off succeeds without row/news drift"
        );
        assert!(!sidebar.news.is_unread(key));
    }

    #[test]
    fn a_rebuild_during_search_handling_keeps_the_search_term() {
        let now = moment(160_000);
        let remote_other = session("remote", 40, vec![view(1, 0, "/w/r", "fish")]);
        let mut sidebar = fresh();
        sidebar.hear(Host {
            remotes: vec![remote("nixos", up(vec![remote_other], Vec::new()))],
            ..host(searched_sessions(), Vec::new())
        });
        sidebar.edit(|state| {
            let _ = state.folds.set(Fold::Machine(&Machine::Local), true);
            state.rebuild(now.system);
        });
        sidebar.focus(Keys::Sidebar, now.system);
        assert_eq!(
            sidebar.key(&KeyEvent::from(KeyCode::Home), now),
            Asked::Nothing
        );
        assert_eq!(sidebar.lit_spot(), Some(&Spot::Machine(Machine::Local)));

        assert_eq!(sidebar.key(&char('/'), now), Asked::Nothing);
        assert_eq!(sidebar.search(), Some(""));
        assert_eq!(
            sidebar.key(&KeyEvent::from(KeyCode::Enter), now),
            Asked::Nothing
        );
        assert_eq!(
            sidebar.search(),
            Some(""),
            "toggling a folded machine row during search keeps search mode across rebuild"
        );
        assert!(
            !sidebar.folded(&Machine::Local, Folding::Machine),
            "Enter during empty search unfolded the highlighted machine row"
        );

        type_in(&mut sidebar, "pix");
        assert_eq!(sidebar.search(), Some("pix"));
        let filtered = rows_shown(&mut sidebar);
        assert!(
            filtered.iter().any(|line| line.contains("pix outflow")),
            "rebuild during search typing sees the typed search term: {filtered:?}"
        );
        assert!(
            !filtered
                .iter()
                .any(|line| line.contains("notes") || line.contains("zed")),
            "unmatched sessions stay filtered out: {filtered:?}"
        );

        let modified = KeyEvent::new(KeyCode::Char('a'), KeyModifiers::CONTROL);
        assert_eq!(sidebar.key(&modified, now), Asked::Nothing);
        assert_eq!(
            sidebar.search(),
            Some("pix"),
            "an early return on a modified key leaves search mode in place"
        );

        assert_eq!(
            sidebar.key(&KeyEvent::from(KeyCode::Backspace), now),
            Asked::Nothing
        );
        assert_eq!(sidebar.search(), Some("pi"));
        let shortened = rows_shown(&mut sidebar);
        assert!(
            shortened.iter().any(|line| line.contains("pix outflow")),
            "backspacing rebuilds in place with the shortened search term: {shortened:?}"
        );
        assert!(
            !shortened
                .iter()
                .any(|line| line.contains("notes") || line.contains("zed")),
            "shortened search term still filters unmatched rows: {shortened:?}"
        );
    }

    #[test]
    fn flash_labels_visible_worktree_and_view_rows_skipping_folded_and_handles_open_vs_select() {
        let now = moment(160_000);
        let main = session(
            "lune",
            1,
            vec![
                view(1, 0, "/w/lune", "claude"),
                view(2, 0, "/w/lune", "fish"),
            ],
        );
        let other = session("docs", 2, vec![view(3, 0, "/w/docs", "shell")]);
        let mut sidebar = fresh();
        sidebar.hear(host(vec![main, other], Vec::new()));
        sidebar.place(Rect::new(0, 0, 34, 18));
        sidebar.focus(Keys::Sidebar, now.system);

        let docs_worktree = tab_of(2, 0);
        let docs_view = view_id_in(2, 3);
        sidebar.edit(|state| {
            let _ = state
                .folds
                .set(Fold::Worktree(&Machine::Local, docs_worktree), true);
            state.rebuild(now.system);
        });

        assert_eq!(sidebar.key(&char('s'), now), Asked::Flash);
        assert!(sidebar.open_flash(&flash::RightTiles::empty()));
        assert_eq!(sidebar.holding(), Holding::Flash);

        let claude_id = flash::TargetId::View(Machine::Local, view_id_in(1, 1));
        let fish_id = flash::TargetId::View(Machine::Local, view_id_in(1, 2));
        let docs_worktree_id = flash::TargetId::Worktree(Machine::Local, docs_worktree);
        let docs_view_id = flash::TargetId::View(Machine::Local, docs_view);

        let session = sidebar.flash().expect("flash session is active");
        let Some(flash::Badge::One(fish_key)) = session.label_of(&fish_id) else {
            panic!("visible view row gets a single-letter label");
        };
        assert!(session.label_of(&claude_id).is_some());
        assert!(
            session.label_of(&docs_worktree_id).is_some(),
            "visible folded worktree row itself gets a label"
        );
        assert!(
            session.label_of(&docs_view_id).is_none(),
            "folded child view gets no label"
        );

        let buffer = drawn(&mut sidebar, true, 34, 18);
        let text: String = (0..18)
            .map(|y| {
                (0..34)
                    .map(|x| buffer.cell((x, y)).unwrap().symbol())
                    .collect::<String>()
            })
            .collect::<Vec<_>>()
            .join("\n");
        assert!(text.contains("Flash"), "bottom flash bar is drawn:\n{text}");

        let upper = KeyEvent::new(
            KeyCode::Char(fish_key.as_char().to_ascii_uppercase()),
            KeyModifiers::SHIFT,
        );
        assert!(
            matches!(
                sidebar.key(&upper, now),
                Asked::Go {
                    on: Machine::Local,
                    place: Place::View(place),
                } if place.view() == ViewKey::of(terminal_key(1, 2))
            ),
            "uppercase label goes straight into Insert"
        );
        assert_eq!(sidebar.holding(), Holding::Nothing);

        assert!(sidebar.open_flash(&flash::RightTiles::empty()));
        let session = sidebar.flash().expect("flash reopened");
        let Some(flash::Badge::One(claude_key)) = session.label_of(&claude_id) else {
            panic!("claude row gets a single-letter label");
        };
        assert!(
            matches!(
                sidebar.key(&char(claude_key.as_char()), now),
                Asked::Show {
                    on: Machine::Local,
                    place: Place::View(place),
                } if place.view() == ViewKey::of(terminal_key(1, 1))
            ),
            "lowercase label shows the view and keeps focus in the sidebar"
        );
        assert_eq!(sidebar.holding(), Holding::Nothing);

        let hidden_tiles = flash::RightTiles::try_from_vec(vec![flash::RightTile {
            machine: Machine::Local,
            worktree: docs_worktree,
            view: docs_view,
            title: "docs-shell".to_owned(),
        }])
        .unwrap();
        assert!(sidebar.open_flash(&hidden_tiles));
        let Some(flash::Badge::One(tile_key)) = sidebar.flash().unwrap().label_of(&docs_view_id)
        else {
            panic!("folded view shown as a right tile gets a single-letter label");
        };
        assert_eq!(
            sidebar.key(&char(tile_key.as_char()), now),
            Asked::FocusTile {
                on: Machine::Local,
                worktree: docs_worktree,
                view: docs_view,
                mode: flash::LandMode::Normal,
            },
            "plain label on a right tile focuses it in Normal"
        );

        assert!(sidebar.open_flash(&hidden_tiles));
        let Some(flash::Badge::One(tile_key)) = sidebar.flash().unwrap().label_of(&docs_view_id)
        else {
            panic!("folded view shown as a right tile keeps a single-letter label");
        };
        assert_eq!(
            sidebar.key(
                &KeyEvent::new(
                    KeyCode::Char(tile_key.as_char().to_ascii_uppercase()),
                    KeyModifiers::SHIFT,
                ),
                now,
            ),
            Asked::FocusTile {
                on: Machine::Local,
                worktree: docs_worktree,
                view: docs_view,
                mode: flash::LandMode::Insert,
            },
            "shifted label on a right tile focuses it in Insert"
        );
    }

    #[test]
    fn flash_labels_a_folded_project_and_unfolds_it_plain_or_shifted() {
        let now = moment(160_000);
        let main = session("lune", 1, vec![view(1, 0, "/w/lune", "claude")]);
        let other = session("docs", 2, vec![view(2, 0, "/w/docs", "shell")]);
        let mut sidebar = fresh();
        sidebar.hear(host(vec![main, other], Vec::new()));
        sidebar.place(Rect::new(0, 0, 34, 18));
        sidebar.focus(Keys::Sidebar, now.system);
        fold(&mut sidebar, "docs");
        sidebar.edit(|state| state.rebuild(now.system));

        let docs = project_named(&sidebar, "docs");
        let docs_id = flash::TargetId::Project(Machine::Local, docs);
        let lune_id = flash::TargetId::Project(Machine::Local, project_named(&sidebar, "lune"));
        let on_docs = |sidebar: &Sidebar| {
            matches!(
                sidebar.lit_spot(),
                Some(Spot::Local(Place::Session(listed))) if listed.project() == docs
            )
        };

        assert!(sidebar.open_flash(&flash::RightTiles::empty()));
        let session = sidebar.flash().expect("flash session is active");
        let Some(flash::Badge::One(docs_key)) = session.label_of(&docs_id) else {
            panic!("a folded project row gets a single-letter label");
        };
        assert!(
            session.label_of(&lune_id).is_none(),
            "an unfolded project row stays unlabelled"
        );
        let drawn = rows_shown(&mut sidebar);
        assert!(
            drawn
                .iter()
                .any(|line| line.starts_with(&format!(" {docs_key} docs"))),
            "the label sits in the project's gutter: {drawn:?}"
        );

        assert_eq!(sidebar.key(&char('d'), now), Asked::Nothing);
        assert_eq!(sidebar.key(&char('o'), now), Asked::Nothing);
        assert!(
            matches!(
                sidebar.flash().unwrap().row_lookup(&docs_id),
                flash::RowLookup::Matched { hits, .. } if hits.range() == (0..2)
            ),
            "typing the project's name matches its row"
        );
        assert_eq!(
            sidebar.key(&KeyEvent::from(KeyCode::Esc), now),
            Asked::FlashCancelled
        );

        assert!(sidebar.open_flash(&flash::RightTiles::empty()));
        let Some(flash::Badge::One(docs_key)) = sidebar.flash().unwrap().label_of(&docs_id) else {
            panic!("the folded project keeps a single-letter label");
        };
        let upper = KeyEvent::new(
            KeyCode::Char(docs_key.as_char().to_ascii_uppercase()),
            KeyModifiers::SHIFT,
        );
        assert_eq!(sidebar.key(&upper, now), Asked::Take);
        assert!(
            on_docs(&sidebar),
            "a shifted label moves to the project row"
        );
        assert!(
            !folded(&sidebar, "docs"),
            "a shifted label also unfolds the folded project"
        );

        fold(&mut sidebar, "docs");
        sidebar.edit(|state| state.rebuild(now.system));

        assert!(sidebar.open_flash(&flash::RightTiles::empty()));
        let Some(flash::Badge::One(docs_key)) = sidebar.flash().unwrap().label_of(&docs_id) else {
            panic!("the folded project keeps a single-letter label");
        };
        assert_eq!(sidebar.key(&char(docs_key.as_char()), now), Asked::Take);
        assert!(
            !folded(&sidebar, "docs"),
            "a plain label unfolds the project"
        );
        assert!(on_docs(&sidebar), "a plain label moves to the project row");

        assert!(sidebar.open_flash(&flash::RightTiles::empty()));
        let session = sidebar.flash().unwrap();
        assert!(
            session.label_of(&docs_id).is_none(),
            "the unfolded project gives way to what is inside it"
        );
        assert!(
            session
                .label_of(&flash::TargetId::View(Machine::Local, view_id_in(2, 2)))
                .is_some(),
            "the next flash reaches the project's view"
        );
    }

    #[test]
    fn flash_view_row_badge_keeps_label_column_aligned() {
        let now = moment(160_000);
        let main = session("lune", 1, vec![view(1, 0, "/w/lune", "claude")]);
        let mut sidebar = fresh();
        sidebar.hear(host(vec![main], Vec::new()));
        sidebar.place(Rect::new(0, 0, 34, 14));
        sidebar.focus(Keys::Sidebar, now.system);

        let before = drawn(&mut sidebar, true, 34, 14);
        let label_column_before = (0..14)
            .find_map(|y| {
                let line: String = (0..34)
                    .map(|x| before.cell((x, y)).unwrap().symbol())
                    .collect();
                line.find("claude")
            })
            .expect("claude row drawn before flash");

        assert!(sidebar.open_flash(&flash::RightTiles::empty()));
        let after = drawn(&mut sidebar, true, 34, 14);
        let label_column_after = (0..14)
            .find_map(|y| {
                let line: String = (0..34)
                    .map(|x| after.cell((x, y)).unwrap().symbol())
                    .collect();
                line.find("claude")
            })
            .expect("claude row drawn during flash");
        assert_eq!(
            label_column_after, label_column_before,
            "flash badge on a view row preserves the LABEL column without shifting right"
        );
    }

    #[test]
    fn open_flash_refuses_unfocused_or_collapsed_sidebar() {
        let now = moment(160_000);
        let main = session("lune", 1, vec![view(1, 0, "/w/lune", "claude")]);
        let mut sidebar = fresh();
        sidebar.hear(host(vec![main], Vec::new()));
        sidebar.place(Rect::new(0, 0, 34, 14));
        sidebar.focus(Keys::Terminal, now.system);
        assert!(
            !sidebar.open_flash(&flash::RightTiles::empty()),
            "flash does not open when sidebar does not hold keys"
        );
        assert_eq!(sidebar.holding(), Holding::Nothing);

        sidebar.focus(Keys::Sidebar, now.system);
        sidebar.collapse(Rect::new(0, 0, COLLAPSED, 14));
        assert!(
            !sidebar.open_flash(&flash::RightTiles::empty()),
            "flash does not open while viewport is collapsed"
        );
        assert_eq!(sidebar.holding(), Holding::Nothing);
    }

    #[test]
    fn visible_right_tile_far_from_cursor_keeps_single_letter_priority() {
        let now = moment(160_000);
        let views: Vec<View> = (1..=30)
            .map(|id| view(id, 0, "/w/lune", &format!("0row-{id}")))
            .collect();
        let main = session("lune", 1, views);
        let mut sidebar = fresh();
        sidebar.hear(host(vec![main], Vec::new()));
        sidebar.place(Rect::new(0, 0, 34, 40));
        sidebar.focus(Keys::Sidebar, now.system);

        let far_view = view_id_in(1, 30);
        let tiles = flash::RightTiles::try_from_vec(vec![flash::RightTile {
            machine: Machine::Local,
            worktree: tab_of(1, 0),
            view: far_view,
            title: "0row-30".to_owned(),
        }])
        .unwrap();
        assert!(sidebar.open_flash(&tiles));

        let far_id = flash::TargetId::View(Machine::Local, far_view);
        assert!(
            matches!(
                sidebar.flash().unwrap().label_of(&far_id),
                Some(flash::Badge::One(_))
            ),
            "right-pane tile visible far down a tall sidebar still gets single-letter priority"
        );
    }

    #[test]
    fn enter_i_and_a_go_into_placed_rows_and_preserve_za_and_machine_fold() {
        let mut sidebar = two_worktrees();
        let now = moment(160_000);
        let enter = KeyEvent::new(KeyCode::Enter, KeyModifiers::NONE);
        let press = |c| KeyEvent::new(KeyCode::Char(c), KeyModifiers::NONE);
        let repeat =
            |c| KeyEvent::new_with_kind(KeyCode::Char(c), KeyModifiers::NONE, KeyEventKind::Repeat);

        let fix_worktree = Place::Worktree(lune_worktree(31));
        let fix_view = Place::View(ViewPlace::new(lune_worktree(31), ViewKey::terminal(1)));

        sidebar.light(Spot::Local(fix_worktree.clone()));
        assert_eq!(sidebar.key(&enter, now), go_here(fix_worktree.clone()));
        assert_eq!(sidebar.key(&press('i'), now), go_here(fix_worktree.clone()));
        assert_eq!(sidebar.key(&press('a'), now), go_here(fix_worktree.clone()));
        assert_eq!(sidebar.key(&repeat('i'), now), Asked::Nothing);
        assert_eq!(sidebar.key(&repeat('a'), now), Asked::Nothing);

        let worktree_fold = Fold::Worktree(&Machine::Local, WorktreeId::of(31).unwrap());
        assert!(!sidebar.folds.contains(worktree_fold));
        assert_eq!(sidebar.key(&press('z'), now), Asked::Nothing);
        assert_eq!(sidebar.key(&press('a'), now), Asked::Nothing);
        assert!(sidebar.folds.contains(worktree_fold));
        assert_eq!(sidebar.key(&press('z'), now), Asked::Nothing);
        assert_eq!(sidebar.key(&press('a'), now), Asked::Nothing);
        assert!(!sidebar.folds.contains(worktree_fold));

        sidebar.light(Spot::Local(fix_view.clone()));
        assert_eq!(sidebar.key(&enter, now), go_here(fix_view.clone()));
        assert_eq!(sidebar.key(&press('i'), now), go_here(fix_view.clone()));
        assert_eq!(sidebar.key(&press('a'), now), go_here(fix_view));

        let mut remote_sidebar = fresh();
        remote_sidebar.hear(machines());
        remote_sidebar.focus(Keys::Sidebar, test_wall());
        remote_sidebar.light(Spot::Machine(Machine::Local));
        let machine_fold = Fold::Machine(&Machine::Local);
        assert!(!remote_sidebar.folds.contains(machine_fold));
        assert_eq!(remote_sidebar.key(&press('i'), now), Asked::Nothing);
        assert_eq!(remote_sidebar.key(&press('a'), now), Asked::Nothing);
        assert!(!remote_sidebar.folds.contains(machine_fold));
        assert_eq!(remote_sidebar.key(&enter, now), Asked::Nothing);
        assert!(remote_sidebar.folds.contains(machine_fold));
    }

    #[test]
    fn pending_worktree_focus_clears_on_viewless_live_layout_and_skips_unlisted_here_view() {
        let mut sidebar = two_worktrees();
        let wall = test_wall();
        sidebar.focus(Keys::Sidebar, wall);
        let project = ProjectId::of(7).unwrap();
        let fix_id = WorktreeId::of(31).unwrap();
        let fix_place = Place::Worktree(lune_worktree(31));

        sidebar.sit(
            Seat {
                on: Machine::Local,
                project,
                at: Sitting::Worktree {
                    worktree: fix_id,
                    layout: SeatedLayout::Unlaid,
                },
            },
            wall,
        );
        sidebar.light_place(&Machine::Local, &fix_place, wall);
        assert_eq!(
            sidebar.pending_worktree_focus(),
            Some((Machine::Local, fix_id))
        );
        let lit_after_show = lit_place(&sidebar);

        sidebar.sit(
            Seat {
                on: Machine::Local,
                project,
                at: Sitting::Worktree {
                    worktree: fix_id,
                    layout: SeatedLayout::Live {
                        arranged: Grouped::Tabs,
                        version: None,
                        view: None,
                    },
                },
            },
            wall,
        );
        assert_eq!(sidebar.pending_worktree_focus(), None);
        assert_eq!(lit_place(&sidebar), lit_after_show);

        sidebar.sit(
            Seat {
                on: Machine::Local,
                project,
                at: Sitting::Worktree {
                    worktree: fix_id,
                    layout: SeatedLayout::Unlaid,
                },
            },
            wall,
        );
        sidebar.light_place(&Machine::Local, &fix_place, wall);
        assert_eq!(
            sidebar.pending_worktree_focus(),
            Some((Machine::Local, fix_id))
        );
        sidebar.sit(
            Seat {
                on: Machine::Local,
                project,
                at: Sitting::Worktree {
                    worktree: fix_id,
                    layout: SeatedLayout::Live {
                        arranged: Grouped::Tabs,
                        version: None,
                        view: Some(SeatedView::Terminal(ViewKey::terminal(999))),
                    },
                },
            },
            wall,
        );
        assert_eq!(sidebar.pending_worktree_focus(), None);
        let lit_index = sidebar.lit_index().expect("a row stays lit");
        assert!(
            sidebar.stops(lit_index),
            "resolving pending focus never lands on a non-stopping row"
        );
    }

    #[test]
    fn pending_worktree_focus_clears_on_daemon_drop_float_menu_and_collapse() {
        let wall = test_wall();
        let project = ProjectId::of(7).unwrap();
        let fix_id = WorktreeId::of(31).unwrap();
        let fix_place = Place::Worktree(lune_worktree(31));
        let arm = |sidebar: &mut Sidebar| {
            sidebar.focus(Keys::Sidebar, wall);
            sidebar.sit(
                Seat {
                    on: Machine::Local,
                    project,
                    at: Sitting::Worktree {
                        worktree: fix_id,
                        layout: SeatedLayout::Unlaid,
                    },
                },
                wall,
            );
            sidebar.light_place(&Machine::Local, &fix_place, wall);
            assert_eq!(
                sidebar.pending_worktree_focus(),
                Some((Machine::Local, fix_id))
            );
        };

        let mut dropped = two_worktrees();
        arm(&mut dropped);
        dropped.heard(Host::default(), wall);
        assert_eq!(dropped.pending_worktree_focus(), None);

        let mut floated = two_worktrees();
        arm(&mut floated);
        let lit_before_float = lit_place(&floated);
        let context = floated.row_context();
        floated.float_menu(context);
        assert_eq!(floated.pending_worktree_focus(), None);
        assert_eq!(lit_place(&floated), lit_before_float);

        let mut collapsed = two_worktrees();
        arm(&mut collapsed);
        let lit_before_collapse = lit_place(&collapsed);
        collapsed.collapse(Rect::new(0, 0, 2, 14));
        assert_eq!(collapsed.pending_worktree_focus(), None);
        assert_eq!(lit_place(&collapsed), lit_before_collapse);

        let mut pasted = two_worktrees();
        arm(&mut pasted);
        let lit_before_paste = lit_place(&pasted);
        assert_eq!(
            pasted.paste("https://github.com/lorenzolfm/lune/pull/99", wall),
            Asked::Nothing
        );
        assert!(pasted.open().is_some(), "pasting a PR link opens a menu");
        assert_eq!(pasted.pending_worktree_focus(), None);
        assert_eq!(lit_place(&pasted), lit_before_paste);
    }

    #[test]
    fn a_review_view_shows_as_a_row_in_layout_order_focuses_reorders_flashes_searches_and_closes() {
        use luned::api::listed_view::Kind;

        let wall = test_wall();
        let review_id = ViewId::of(10_000_099).unwrap();
        let make_host = |include_review: bool, review_first: bool| {
            let mut built = host(
                vec![session(
                    "older",
                    10,
                    vec![view(1, 0, "/w/a", "claude"), view(2, 0, "/w/a", "htop")],
                )],
                vec![agent("older", 1, Status::Busy, Some("claude"))],
            );
            let Some(api::Projects {
                held: Some(api::projects::Held::Kept(kept)),
            }) = &mut built.projects
            else {
                panic!("kept projects");
            };
            let wt = &mut rows_mut(&mut kept.projects[0])[0];
            let t1 = wt.terminals[0].id;
            let t2 = wt.terminals[1].id;
            let lv = |id, kind| api::ListedView {
                id,
                kind: Some(kind),
            };
            wt.listed_views = match (include_review, review_first) {
                (false, _) => vec![lv(t1, Kind::Terminal(())), lv(t2, Kind::Terminal(()))],
                (true, false) => vec![
                    lv(t1, Kind::Terminal(())),
                    lv(review_id.get(), Kind::Review(())),
                    lv(t2, Kind::Terminal(())),
                ],
                (true, true) => vec![
                    lv(review_id.get(), Kind::Review(())),
                    lv(t1, Kind::Terminal(())),
                    lv(t2, Kind::Terminal(())),
                ],
            };
            built
        };

        let mut sidebar = fresh();
        sidebar.hear(make_host(true, false));
        sidebar.focus(Keys::Sidebar, wall);

        let rows = rows_shown(&mut sidebar);
        let at_claude = rows
            .iter()
            .position(|line| line.contains("claude"))
            .unwrap();
        let at_diff = rows.iter().position(|line| line.contains("Diff")).unwrap();
        let at_htop = rows.iter().position(|line| line.contains("htop")).unwrap();
        assert!(
            at_claude < at_diff && at_diff < at_htop,
            "review view sits in its layout order between terminals: {rows:?}"
        );
        assert!(
            rows[at_diff].contains(icons::GIT),
            "review row shows its git icon: {:?}",
            rows[at_diff]
        );
        assert!(
            !rows[at_diff].contains(NEW),
            "review row never shows an unread dot: {:?}",
            rows[at_diff]
        );

        let worktree = WorktreePlace {
            project: ProjectRow::new("older", 10),
            worktree: tab_of(10, 0),
        };
        let review_place = NonTerminalPlace {
            worktree: worktree.clone(),
            view: review_id,
            kind: NonTerminalKind::Review,
        };
        let review_spot = Spot::Local(Place::NonTerminal(review_place.clone()));

        sidebar.sit(
            Seat {
                on: Machine::Local,
                project: ProjectId::of(10).unwrap(),
                at: Sitting::Worktree {
                    worktree: tab_of(10, 0),
                    layout: SeatedLayout::Live {
                        arranged: Grouped::Tabs,
                        version: None,
                        view: Some(SeatedView::NonTerminal(review_id)),
                    },
                },
            },
            wall,
        );
        let seated_rows = rows_shown(&mut sidebar);
        let seated_diff = seated_rows
            .iter()
            .find(|line| line.contains("Diff"))
            .unwrap();
        assert!(
            seated_diff.starts_with(HERE_MARK),
            "focused review row carries the here mark: {seated_diff:?}"
        );

        sidebar.light(review_spot.clone());
        assert_eq!(
            sidebar.key(&char('u'), moment(160_000)),
            Asked::Nothing,
            "pressing u on a review row does nothing"
        );
        let after_u = rows_shown(&mut sidebar);
        assert!(
            !after_u
                .iter()
                .find(|line| line.contains("Diff"))
                .unwrap()
                .contains(NEW),
            "review row stays un-dotted after u"
        );

        let ctx = sidebar.row_context();
        assert!(ctx.fits(Action::CloseTerminal));
        assert!(!ctx.fits(Action::RenameTerminal));
        assert!(!ctx.fits(Action::UnreadTerminal));
        assert!(!ctx.fits(Action::SleepAgent));
        assert!(!ctx.fits(Action::WakeAgent));

        let enter = KeyEvent::new(KeyCode::Enter, KeyModifiers::NONE);
        let esc = KeyEvent::new(KeyCode::Esc, KeyModifiers::NONE);
        assert_eq!(
            sidebar.key(&enter, moment(160_000)),
            Asked::Go {
                on: Machine::Local,
                place: Place::NonTerminal(review_place.clone()),
            }
        );

        let area = Rect::new(0, 0, 32, 16);
        let _ = drawn(&mut sidebar, true, area.width, area.height);
        let row_y = area.y
            + u16::try_from(HEADER + sidebar.rows.line_of(sidebar.row_of(&review_spot).unwrap()))
                .unwrap();
        let down = MouseEvent {
            kind: MouseEventKind::Down(MouseButton::Left),
            column: area.x + 8,
            row: row_y,
            modifiers: KeyModifiers::NONE,
        };
        let up = MouseEvent {
            kind: MouseEventKind::Up(MouseButton::Left),
            column: area.x + 8,
            row: row_y,
            modifiers: KeyModifiers::NONE,
        };
        let _ = sidebar.mouse_rows(down, area, wall);
        assert_eq!(
            sidebar.mouse_rows(up, area, wall),
            Asked::Show {
                on: Machine::Local,
                place: Place::NonTerminal(review_place.clone()),
            }
        );

        assert!(sidebar.open_flash(&flash::RightTiles::empty()));
        let review_target = flash::TargetId::View(Machine::Local, review_id);
        let Some(flash::Badge::One(diff_key)) = sidebar.flash().unwrap().label_of(&review_target)
        else {
            panic!("review row gets a flash label");
        };
        assert_eq!(
            sidebar.key(&char(diff_key.as_char()), moment(160_000)),
            Asked::Show {
                on: Machine::Local,
                place: Place::NonTerminal(review_place.clone()),
            },
            "flash lands on the review row"
        );

        type_in(&mut sidebar, "/diff");
        assert_eq!(sidebar.lit_spot(), Some(&review_spot));
        assert_eq!(
            sidebar.key(&enter, moment(160_000)),
            Asked::Go {
                on: Machine::Local,
                place: Place::NonTerminal(review_place.clone()),
            }
        );

        sidebar.light(review_spot.clone());
        type_in(&mut sidebar, "v");
        let t1 = view_id_in(10, 1);
        let t2 = view_id_in(10, 2);
        assert_eq!(
            sidebar.key(&char('K'), moment(160_000)),
            Asked::Move {
                on: Machine::Local,
                order: Reorder::Views {
                    worktree: tab_of(10, 0),
                    seen: vec![t1, review_id, t2],
                    wanted: vec![review_id, t1, t2],
                },
                ticket: 1,
            }
        );
        let moved_rows = rows_shown(&mut sidebar);
        let at_diff_moved = moved_rows
            .iter()
            .position(|line| line.contains("Diff"))
            .unwrap();
        let at_claude_moved = moved_rows
            .iter()
            .position(|line| line.contains("claude"))
            .unwrap();
        assert!(
            at_diff_moved < at_claude_moved,
            "reordering moves Diff above claude: {moved_rows:?}"
        );
        let _ = sidebar.key(&esc, moment(160_000));
        sidebar.hear(make_host(true, true));

        sidebar.light(review_spot.clone());
        assert_eq!(sidebar.key(&char('d'), moment(160_000)), Asked::Nothing);
        assert_eq!(
            sidebar.key(&char('d'), moment(160_050)),
            Asked::Close {
                on: Machine::Local,
                act: Act::NonTerminal(review_id),
                ticket: 2,
            },
            "d d closes a review view without prompting even when a sibling agent is working"
        );

        sidebar.hear(make_host(false, false));
        let closed_rows = rows_shown(&mut sidebar);
        assert!(
            !closed_rows.iter().any(|line| line.contains("Diff")),
            "closed review view leaves the sidebar: {closed_rows:?}"
        );
        assert_eq!(
            sidebar.lit_spot(),
            Some(&Spot::Local(view_of("older", 10, 1))),
            "after closing Diff, the highlight lands on the next view"
        );
    }

    #[test]
    fn watched_review_ready_marks_sidebar_row_and_increments_tray_count() {
        let mut sidebar = fresh();
        let mut h = host(
            vec![session("cdk", 1, vec![view(1, 0, "/w/cdk/pr-2736", "zsh")])],
            Vec::new(),
        );
        let sha = "b".repeat(40);
        h.watched_reviews = vec![api::WatchedReview {
            pr_url: "https://github.com/cashubtc/cdk/pull/2736".to_owned(),
            last_reviewed_head: sha.clone(),
            worktree_dir: Some("/w/cdk/pr-2736".to_owned()),
            state: api::WatchedReviewState::Ready.into(),
            ready_step: Some(api::WatchedReviewStep {
                head_sha: sha,
                kind: Some(api::watched_review_step::Kind::Reply(
                    api::watched_review_step::ReplyStep {
                        reply_count: 3,
                        comment_count: 0,
                    },
                )),
            }),
        }];
        sidebar.hear(h);
        let (lines, _) = seen(&mut sidebar, true, 40, 12);
        assert!(
            lines.iter().any(|line| line.contains("3 replies")),
            "expected watched review badge in sidebar:\n{}",
            lines.join("\n")
        );
        let tray = sidebar.tray(moment(160_000).system);
        assert_eq!(tray.len(), 1);
        assert_eq!(tray[0].waiting, 1);
        assert!(tray[0].needs_you);
        assert_eq!(tray[0].flow.as_deref(), Some("● 3 replies"));
    }
}

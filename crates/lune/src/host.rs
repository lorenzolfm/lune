use std::cell::Cell;
use std::collections::{BTreeSet, HashMap, HashSet, VecDeque};
use std::env;
use std::io::{self, Write as _};
use std::iter;
use std::mem;
use std::num::{NonZeroU16, NonZeroU32, NonZeroU64};
use std::panic::{self, AssertUnwindSafe};
use std::path::{Path, PathBuf};
use std::process::ExitCode;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::{self, Receiver, RecvTimeoutError, SendError, SyncSender, TrySendError};
#[cfg(test)]
use std::sync::mpsc::{RecvError, TryRecvError};
use std::thread::{self, JoinHandle};
use std::time::{Duration, Instant, SystemTime};

use crossterm::cursor::SetCursorStyle;
use crossterm::event::{
    DisableBracketedPaste, DisableFocusChange, DisableMouseCapture, EnableBracketedPaste,
    EnableFocusChange, EnableMouseCapture, Event as Input, KeyCode, KeyEvent, KeyEventKind,
    KeyModifiers, KeyboardEnhancementFlags, MouseButton, MouseEvent, MouseEventKind,
    PopKeyboardEnhancementFlags, PushKeyboardEnhancementFlags,
};
use crossterm::terminal::{BeginSynchronizedUpdate, EndSynchronizedUpdate, SetTitle};
use crossterm::{execute, queue};
use lune_domain::agent::FlowHarness;
#[cfg(test)]
use lune_domain::flows::FlowMode;
use lune_domain::flows::{self, FlowControl};
use lune_domain::mux::TerminalKey;
use lune_domain::projects::{self, Argv, Arranged, Dir, Opens, ProjectId, ViewId, WorktreeId};
use lune_domain::rows;
use lune_protocol::git::GitStatus;
use lune_protocol::github::{GitHubPullPage, IssueNumber, NameWithOwner, PullPage};
use lune_protocol::said::Said;
use luned::ack::{AckKind, CheckedWorktree, ReviewLink, Unposted};
use luned::api::{Host, Version};
use luned::asks::Marked;
use luned::changes::Unchanged;
use luned::issues::{DraftIssue, Filed, ListedRemotes, OnGitHub, Unfiled};
use luned::links::Branch;
use luned::log::{self, Process};
use luned::mux::own::viewer::{Greeting, Seen};
use luned::prunes::{self, Unpruned};
use luned::rebases::{Rebased, Unrebased};
use luned::review_post::{
    InspectedReviewPost, PostOutcome as ReviewPostOutcome, Unposted as ReviewUnposted,
};
use luned::tasks::AbortOnDrop;
use luned::work;
use luned::{Destination, Direction, Growth};
use ratatui::backend::CrosstermBackend;
use ratatui::buffer::Buffer;
use ratatui::layout::{Position, Rect};
use ratatui::style::{Modifier, Style};
use ratatui::{DefaultTerminal, Frame, Terminal};

use crate::ack::{self, Ack, AckId};
use crate::actions::{
    Chord, DOWN, GROW, LEADER, LEFT, LOCK, NORMAL, PressKind, PressedKey, RIGHT, SHRINK, Shortcut,
    UP, WINDOW, revives,
};
use crate::agents::{self, Kept};
use crate::alerts::{self, Alerts};
use crate::aloud::{self, Aloud};
use crate::answers::{self, Answer, Colours, DisableThemeChange, EnableThemeChange};
use crate::ask::{self, Ask, AskId, Keyed};
use crate::attached;
use crate::brief::{self, Asking, BriefId, Briefing, ReadAloud, Written};
use crate::browser::Browser;
use crate::cadence::Cadence;
use crate::checks;
use crate::clock::Moment;
use crate::close::Act;
use crate::copied::{self, Clip, Copies, Excerpt};
use crate::dashboard;
use crate::desktop::{self, Desktop, Reader, Told};
use crate::dictation::{self, Dictated, Dictation};
use crate::diff_panel::{self, DiffPanel, DiffPanelAction, WorktreeWatch};
use crate::flash;
use crate::flow::FlowStart;
use crate::folds::{self, Folds};
use crate::forwards::{self, AfterOpen, AfterOpenAction, FetchToken, ForwardsModal};
use crate::hands_free::{self, Mic, Talking};
use crate::hardware;
use crate::home::{self, Home, HomeId};
use crate::images::{self, Went};
use crate::input;
use crate::issue::{self, Issue, IssueId};
use crate::jobs::{self, Job};
use crate::log_window::{self, LogCommand, LogWindow};
use crate::machines::{self, Added, Machine};
use crate::making::Shown;
use crate::menu::{self, Choice, MenuId, Origin, Rename};
use crate::models::Fetched;
use crate::moonlight;
use crate::named;
use crate::news::{self, News};
use crate::notices::{Level, NOTHING_TO_YANK, Standing};
use crate::peers;
use crate::picker::{self, List, Palette, Picked, Picker};
use crate::printed::{self, Printed};
use crate::projected::{self, Projected, TerminalPresence};
use crate::prune;
use crate::pull::{self, Found};
use crate::reach::{self, Luned};
use crate::rebase;
use crate::review::{self, LoadedDiff, ReviewAction, RibbonCacheKey, RibbonOverlay};
use crate::review_findings::{
    FindingsSyncTarget, FindingsUnavailableReason, LoadOutcome, LoadedFindings, PastReviewsOutcome,
    PastReviewsPicker, ReviewMutation, execute_review_mutation, load_review_dir,
};
use crate::review_post::{self, ReviewPost, ReviewPostId};
use crate::sections::{self, Showing};
use crate::sidebar::{
    self, Asked, Floating, HereAgent, Holding, Keys, MakingFirst, MakingFocus, Place, Reorder,
    RightTarget, Room, Seat, SeatedLayout, SeatedView, Sidebar, SidebarDisplay, SidebarView,
    Sitting, SpinnerFrame, ViewKey,
};
use crate::skills::{self, Skill, Skills};
use crate::speech::{self, Listening, Speech, Spoken};
use crate::spots::{Burst, Drawn, DrawnHover, Hit, Settling, Spots};
use crate::state;
use crate::statusbar;
use crate::subscriptions;
use crate::talk;
use crate::toasts;
use crate::update;
use crate::viewed::{
    self, Across, CursorStyle, DrawnTiles, Heeded, Placing, Viewed, VisualExit, VisualKeyed,
    VisualSync,
};
use crate::voiced::{self, Voiced};
use crate::width::Width;
use crate::worktrees::{self, Arrival, Landing};
use luned::flows::review_store::SavedReview;

pub enum Made {
    Worktree {
        on: Machine,
        made: Result<Landing, String>,
    },
    Pulled {
        menu: MenuId,
        made: Result<Pulled, String>,
    },
}

pub struct Pulled {
    on: Machine,
    pulled: worktrees::Pulled,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Naming {
    Idle,
    Busy,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Reviving {
    Idle,
    Busy,
}

#[derive(Clone, Copy, Debug)]
enum Opener {
    Holds,
    LetGo,
}

impl Opener {
    fn of(asking: sidebar::Held) -> Opener {
        match asking {
            sidebar::Held::Open => Opener::Holds,
            sidebar::Held::Kept => Opener::LetGo,
        }
    }
}

const NAMING: &str = "lune names a session already: try again once it has made it";

const LOG_NO_ROOM: &str = "log: the views have too little room to show it";

const MAKE_PANICKED: &str = "lune could not ask luned for the worktree: asking panicked";

const PULL_PANICKED: &str = "lune could not ask luned for the pull: asking panicked";

const RENAME_PANICKED: &str = "lune could not ask luned for the rename: asking panicked";

const CLOSE_PANICKED: &str = "lune could not ask luned for the close: asking panicked";

const REVIVE_PANICKED: &str = "lune could not ask luned to revive the view: asking panicked";

const WORK_PANICKED: &str = "lune could not ask luned for the work: asking panicked";

const REVIEWS_PANICKED: &str = "lune could not list the reviews: listing panicked";

const REVIEWS_EVERY: Duration = Duration::from_secs(10);

const DIFF_PANICKED: &str = "lune could not ask luned for the changes: asking panicked";

const FLOW_PANICKED: &str = "lune could not ask luned for the flow: asking panicked";
const SLEEP_PANICKED: &str = "lune could not ask luned to sleep the view: asking panicked";
const WAKE_PANICKED: &str = "lune could not ask luned to wake the view: asking panicked";

const EXPLAIN_PROMPT: &str = "Explain why this is built this way.";

pub const NOT_YET: &str = "lune does not do that to a worktree yet";

const UNSHOWN_HEADING: &str = "No worktree to show yet.";

const ASKED_TO_QUIT: &str = "asked to quit";

const SLOW_END: Duration = Duration::from_secs(1);

const WAITS: &str = "ends once the changes it sent are done; Ctrl c ends it now";

const MOVERS_MAX: usize = luned::HOSTS_MAX + 1;

const RENAMERS_MAX: usize = luned::HOSTS_MAX + 1;

const CHANGES_MAX: usize = jobs::JOBS_MAX * 2;

const SENT_CHANGES_MAX: usize = CHANGES_MAX + MOVERS_MAX + RENAMERS_MAX;

const _: () = assert!(MOVERS_MAX > 0);
const _: () = assert!(RENAMERS_MAX > 0);
const _: () = assert!(CHANGES_MAX >= jobs::JOBS_MAX);
const _: () = assert!(SENT_CHANGES_MAX == CHANGES_MAX + MOVERS_MAX + RENAMERS_MAX);

pub(crate) const NO_LUNED: &str = "luned has made no folder yet";

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct RuntimeFolder(PathBuf);

impl RuntimeFolder {
    #[must_use]
    pub fn new(path: PathBuf) -> Option<Self> {
        (!path.as_os_str().is_empty()).then_some(Self(path))
    }

    #[must_use]
    pub fn as_path(&self) -> &Path {
        &self.0
    }
}

pub enum Event {
    Input(Input),
    Answered(Answer),
    Shown(u64, luned::Heard),
    Seen {
        number: u64,
        watcher: u64,
        seen: Seen,
    },
    Daemon(Result<Host, String>),
    Notice(Level, Said),
    Standing(Standing),
    Revived {
        on: Machine,
        revived: Result<worktrees::Revived, Unchanged>,
    },
    Unclosed {
        on: Machine,
        act: Act,
        ticket: u64,
        unchanged: Unchanged,
    },
    Moved {
        ticket: u64,
        kept: Option<Version>,
    },
    Unmoved {
        on: Machine,
        ticket: u64,
        order: Reorder,
        unmoved: Unchanged,
    },
    Copy(Clip),
    Image(Went),
    ImageSlow(Destination),
    Named(Made),
    Skills {
        menu: MenuId,
        agent: agents::Harness,
        ask: skills::AskId,
        skills: Result<Vec<Skill>, String>,
    },
    Pulled {
        menu: MenuId,
        found: Result<Found, String>,
    },
    Progress {
        menu: MenuId,
        told: pull::Progress,
    },
    IssueResolved {
        menu: MenuId,
        resolved: Result<pull::Link, String>,
    },
    Prunes {
        menu: MenuId,
        plan: Result<prunes::Plan, String>,
    },
    Pruned {
        menu: MenuId,
        pruned: Result<prunes::Pruned, Unpruned>,
    },
    Printed {
        menu: MenuId,
        printed: Result<Printed, String>,
    },
    Checks {
        menu: MenuId,
        checks: Result<checks::Failing, String>,
    },
    Hardware {
        on: Machine,
        used: Result<luned::hardware::Use, String>,
    },
    Builds {
        on: Machine,
        said: Result<luned::api::BuildsResponse, String>,
    },
    Updated {
        on: Machine,
        said: Result<String, String>,
    },
    Reviews(Result<Vec<SavedReview>, String>),
    ListeningPorts {
        on: Destination,
        token: FetchToken,
        ports: Result<Vec<luned::ports::ListeningPort>, String>,
    },
    ForwardOpened {
        opened: Result<luned::forwards::OpenedForward, String>,
        then: AfterOpen,
    },
    ForwardClosed {
        destination: Destination,
        closed: Result<u32, String>,
    },
    Rebased {
        menu: MenuId,
        rebased: Result<Rebased, Unrebased>,
    },
    Briefed {
        number: BriefId,
        written: Written,
    },
    Heard {
        number: AskId,
        turn: ask::TurnId,
        heard: ask::Heard,
    },
    Remotes {
        number: IssueId,
        remotes: Result<ListedRemotes, String>,
    },
    Drafted {
        number: IssueId,
        attempt: issue::DraftId,
        drafted: Result<DraftIssue, String>,
    },
    Filed {
        number: IssueId,
        repository: issue::Repository,
        to: OnGitHub,
        words: Said,
        followup: Option<issue::FollowUpTarget>,
        filed: Result<Filed, Unfiled>,
    },
    AckInspected {
        number: AckId,
        inspected: Result<CheckedWorktree, String>,
        prefill: Option<ack::AckPrefill>,
    },
    AckPosted {
        number: AckId,
        page: PullPage,
        kind: AckKind,
        posted: Result<ReviewLink, Unposted>,
    },
    ReviewPostInspected {
        number: ReviewPostId,
        inspected: Result<InspectedReviewPost, String>,
    },
    ReviewPostSubmitted {
        number: ReviewPostId,
        page: GitHubPullPage,
        outcome: Result<ReviewPostOutcome, ReviewUnposted>,
    },
    Picker {
        number: u64,
        heard: picker::Heard,
    },
    Spoken {
        number: NonZeroU64,
        spoken: Spoken,
    },
    TalkSent(Result<(), String>),
    Nameable {
        number: NonZeroU64,
        skills: Result<Vec<Skill>, String>,
    },
    Fetched(Fetched),
    Voiced {
        number: u64,
        ended: Result<(), String>,
    },
    VoiceFetched(Fetched),
    ReadAloud {
        voiced: Voiced,
        from: u64,
        selected: String,
    },
    ReadBrief {
        voiced: Voiced,
        from: u64,
        brief: String,
    },
    StopAloud(Voiced),
    Folds,
    News,
    Agent,
    Work {
        number: HomeId,
        listed: Result<work::Listed, String>,
    },
    DiffLoaded {
        on: Machine,
        worktree: WorktreeId,
        revision: NonZeroU64,
        loaded: Result<Arc<LoadedDiff>, String>,
    },
    DiffPanelLoaded {
        on: Machine,
        worktree: WorktreeId,
        revision: NonZeroU64,
        loaded: Result<Arc<LoadedDiff>, String>,
    },
    DiffPanelChanged {
        worktree: WorktreeId,
    },
    ReviewFindingsSynced {
        generation: NonZeroU64,
        target: Box<ReviewSyncTarget>,
        force: bool,
        review: Option<Box<ReviewSyncOutcome>>,
        findings: Option<Box<FindingsSyncOutcome>>,
    },
    PastReviewsListed {
        token: NonZeroU64,
        listed: Result<Vec<luned::flows::review_store::SavedReview>, String>,
    },
    ReviewMutated {
        id: NonZeroU64,
        dir: PathBuf,
        result: Result<luned::flows::review_store::UpdateOutcome, String>,
    },
    Alerted(alerts::Read),
    Clicked(alerts::Key),
    Goes(peers::Goes),
    #[cfg(not(target_os = "macos"))]
    IssueClicked(desktop::Came),
    Peers(peers::Heard),
    VoicePeers(peers::VoiceHeard),
}

const HANDS_FREE_LOOK: Duration = Duration::from_secs(1);

const UNSENT_TO_TALK: &str = "talk: hands-free heard you, but Talk has no Claude Code session \
    to send it to: open Talk with Space k o";

const TICK: Duration = Duration::from_secs(1);

const ESC_AGAIN: Duration = Duration::from_millis(300);

const _: () = assert!(ESC_AGAIN.as_millis() > 0);
const _: () = assert!(ESC_AGAIN.as_millis() < 1000);

const FRAME_INTERVAL: Duration = Duration::from_millis(16);

const _: () = assert!(FRAME_INTERVAL.as_millis() > 0);
const _: () = assert!(FRAME_INTERVAL.as_millis() < sidebar::SCROLL.as_millis());

const FRAME_EVENTS_MAX: usize = 256;

pub(crate) const EVENTS_MAX: usize = 4 * FRAME_EVENTS_MAX;

const _: () = assert!(FRAME_EVENTS_MAX <= EVENTS_MAX);

const DRAINING: Duration = Duration::from_millis(10);

thread_local! {
    static LOOPING: Cell<bool> = const { Cell::new(false) };
}

fn on_the_loop() -> bool {
    LOOPING.get()
}

struct Looping;

impl Looping {
    fn begun() -> Looping {
        assert!(!LOOPING.replace(true), "lune runs one loop at a time");
        Looping
    }
}

impl Drop for Looping {
    fn drop(&mut self) {
        LOOPING.set(false);
    }
}

#[expect(
    clippy::large_enum_variant,
    reason = "Incoming carries Event on the hot path; InputEnded is sent at most once at shutdown"
)]
enum Incoming {
    Event(Event),
    InputEnded(io::Error),
}

#[derive(Clone)]
pub struct Events(SyncSender<Incoming>);

impl Events {
    #[must_use]
    pub fn to_loop(&self) -> ToLoop {
        ToLoop(self.0.clone())
    }
}

#[derive(Clone)]
pub struct ToLoop(SyncSender<Incoming>);

impl ToLoop {
    pub(crate) fn assert_off_loop() {
        assert!(!on_the_loop(), "lune's loop never waits on its own events");
    }

    pub fn send(&self, event: Event) -> Result<(), SendError<Event>> {
        Self::assert_off_loop();
        self.0
            .send(Incoming::Event(event))
            .map_err(|err| match err.0 {
                Incoming::Event(event) => SendError(event),
                Incoming::InputEnded(_) => unreachable!("ToLoop::send only sends Incoming::Event"),
            })
    }

    pub fn deliver(&self, event: Event) {
        Self::assert_off_loop();
        let (Ok(()) | Err(SendError(_))) = self.0.send(Incoming::Event(event));
    }

    pub(crate) fn input_ended(&self, error: io::Error) -> Result<(), SendError<io::Error>> {
        Self::assert_off_loop();
        self.0
            .send(Incoming::InputEnded(error))
            .map_err(|err| match err.0 {
                Incoming::InputEnded(error) => SendError(error),
                Incoming::Event(_) => {
                    unreachable!("ToLoop::input_ended only sends Incoming::InputEnded")
                }
            })
    }
}

pub(crate) struct Heard(Receiver<Incoming>);

impl Heard {
    pub(crate) fn recv_timeout(&self, timeout: Duration) -> Result<Event, RecvTimeoutError> {
        let deadline = Instant::now() + timeout;
        loop {
            let left = deadline.saturating_duration_since(Instant::now());
            match self.0.recv_timeout(left)? {
                Incoming::Event(event) => return Ok(event),
                Incoming::InputEnded(_) => {}
            }
        }
    }
}

#[cfg(test)]
impl Heard {
    pub(crate) fn recv(&self) -> Result<Event, RecvError> {
        loop {
            match self.0.recv()? {
                Incoming::Event(event) => return Ok(event),
                Incoming::InputEnded(_) => {}
            }
        }
    }

    pub(crate) fn try_recv(&self) -> Result<Event, TryRecvError> {
        loop {
            match self.0.try_recv()? {
                Incoming::Event(event) => return Ok(event),
                Incoming::InputEnded(_) => {}
            }
        }
    }

    pub(crate) fn try_iter(&self) -> impl Iterator<Item = Event> + '_ {
        self.0.try_iter().filter_map(|incoming| match incoming {
            Incoming::Event(event) => Some(event),
            Incoming::InputEnded(_) => None,
        })
    }

    pub(crate) fn wait(&self, what: &str) -> Event {
        self.wait_first(lune_waits::Patience::begun(), what, Some)
    }

    pub(crate) fn wait_first<T>(
        &self,
        patience: lune_waits::Patience,
        what: &str,
        mut pick: impl FnMut(Event) -> Option<T>,
    ) -> T {
        patience.heard_first(what, &self.0, |incoming| match incoming {
            Incoming::Event(event) => pick(event),
            Incoming::InputEnded(_) => None,
        })
    }
}

#[cfg(test)]
pub(crate) struct HeardIter(std::sync::mpsc::IntoIter<Incoming>);

#[cfg(test)]
impl Iterator for HeardIter {
    type Item = Event;

    fn next(&mut self) -> Option<Event> {
        for incoming in self.0.by_ref() {
            if let Incoming::Event(event) = incoming {
                return Some(event);
            }
        }
        None
    }
}

#[cfg(test)]
impl IntoIterator for Heard {
    type Item = Event;
    type IntoIter = HeardIter;

    fn into_iter(self) -> Self::IntoIter {
        HeardIter(self.0.into_iter())
    }
}

#[must_use]
pub(crate) fn events() -> (Events, Heard) {
    let (events, heard) = mpsc::sync_channel(EVENTS_MAX);
    (Events(events), Heard(heard))
}

const GROWS: [Chord; 4] = [
    GROW,
    (KeyCode::Char('+'), KeyModifiers::ALT),
    (
        KeyCode::Char('='),
        KeyModifiers::ALT.union(KeyModifiers::SHIFT),
    ),
    (
        KeyCode::Char('+'),
        KeyModifiers::ALT.union(KeyModifiers::SHIFT),
    ),
];

mod locked {
    use std::collections::HashSet;

    use lune_domain::projects::{ViewId, WorktreeId};

    use crate::machines::Machine;

    pub(super) const LOCKED_VIEWS_MAX: usize = 4096;

    #[derive(Clone, Debug, PartialEq, Eq, Hash)]
    pub(super) struct LockedView {
        pub(super) on: Machine,
        pub(super) worktree: WorktreeId,
        pub(super) view: ViewId,
    }

    #[derive(Clone, Copy, Debug, PartialEq, Eq)]
    pub(super) enum LockOutcome {
        Locked,
        Full,
    }

    #[derive(Default)]
    pub(super) struct LockedViews(HashSet<LockedView>);

    impl LockedViews {
        pub(super) fn is_empty(&self) -> bool {
            self.0.is_empty()
        }

        pub(super) fn contains(&self, view: &LockedView) -> bool {
            self.0.contains(view)
        }

        pub(super) fn unlock(&mut self, view: &LockedView) -> bool {
            self.0.remove(view)
        }

        pub(super) fn try_lock(&mut self, view: LockedView) -> LockOutcome {
            if self.0.contains(&view) {
                return LockOutcome::Locked;
            }
            if self.0.len() >= LOCKED_VIEWS_MAX {
                return LockOutcome::Full;
            }
            self.0.insert(view);
            LockOutcome::Locked
        }

        pub(super) fn prune(&mut self, keep: impl FnMut(&LockedView) -> bool) {
            self.0.retain(keep);
        }

        #[cfg(test)]
        pub(super) fn len(&self) -> usize {
            self.0.len()
        }
    }
}

#[cfg(test)]
use locked::LOCKED_VIEWS_MAX;
use locked::{LockOutcome, LockedView, LockedViews};

fn stepped(chord: Chord) -> Option<Direction> {
    match chord {
        LEFT => Some(Direction::Left),
        DOWN => Some(Direction::Down),
        UP => Some(Direction::Up),
        RIGHT => Some(Direction::Right),
        _ => None,
    }
}

fn window_direction(code: KeyCode, modifiers: KeyModifiers) -> Option<Direction> {
    let bare_or_ctrl = modifiers.is_empty() || modifiers == KeyModifiers::CONTROL;
    if bare_or_ctrl {
        match code {
            KeyCode::Char('h') | KeyCode::Left => Some(Direction::Left),
            KeyCode::Char('j') | KeyCode::Down => Some(Direction::Down),
            KeyCode::Char('k') | KeyCode::Up => Some(Direction::Up),
            KeyCode::Char('l') | KeyCode::Right => Some(Direction::Right),
            _ => None,
        }
    } else {
        None
    }
}

fn resized(chord: Chord) -> Option<Growth> {
    if GROWS.contains(&chord) {
        return Some(Growth::Grow);
    }
    (chord == SHRINK).then_some(Growth::Shrink)
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum SuperChord {
    Picker(List),
    Revive,
}

fn super_chord(chord: Chord) -> Option<SuperChord> {
    if let Some(list) = List::opened_by(chord) {
        Some(SuperChord::Picker(list))
    } else if revives(chord) {
        Some(SuperChord::Revive)
    } else {
        None
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum NormalAlwaysChord {
    StopAloud,
    Super(SuperChord),
}

fn normal_always_chord(chord: Chord) -> Option<NormalAlwaysChord> {
    if aloud::stops(chord) {
        return Some(NormalAlwaysChord::StopAloud);
    }
    if let Some(action) = super_chord(chord) {
        return Some(NormalAlwaysChord::Super(action));
    }
    None
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum NormalNavChord {
    Window,
    Step(Direction),
    Resize(Growth),
}

fn normal_nav_chord(chord: Chord) -> Option<NormalNavChord> {
    if chord == WINDOW {
        return Some(NormalNavChord::Window);
    }
    if let Some(direction) = stepped(chord) {
        return Some(NormalNavChord::Step(direction));
    }
    if let Some(change) = resized(chord) {
        return Some(NormalNavChord::Resize(change));
    }
    None
}

#[derive(Clone, Debug, PartialEq, Eq)]
enum InsertTarget {
    Terminal(LockedView),
    AwaitingOrUnlaid,
    Home(home::Key),
}

#[derive(Clone, Copy, Debug)]
struct NoBox(());

#[derive(Clone, Debug)]
struct InsertRoute {
    target: InsertTarget,
    _no_box: NoBox,
}

#[derive(Clone, Debug)]
struct LeftInsert {
    view: LockedView,
    side: SplitSide,
    at: Instant,
}

enum KeyRoute {
    Locked(LockedView),
    Insert(InsertRoute),
    Normal,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum WindowMove {
    Idle,
    Pending,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum ViewMode {
    Normal,
    Insert,
}

#[derive(Clone, Copy, Debug)]
enum OpenHolder {
    Terminal(ViewMode),
    Sidebar(Holding),
    Log(Beneath),
    DiffPanel(Beneath),
}

#[derive(Clone, Copy, Debug)]
enum Holder<'a> {
    Terminal(ViewMode),
    Sidebar(Holding),
    Box(&'a Over),
    Log(Beneath),
    DiffPanel(Beneath),
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Beneath {
    Terminal,
    Sidebar,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum PanelOverlay {
    None,
    Log,
    DiffPanel,
}

impl OpenHolder {
    fn of(side: SplitSide, overlay: PanelOverlay, holding: Holding) -> OpenHolder {
        match (holding, side, overlay) {
            (Holding::Nothing | Holding::Press, SplitSide::Sidebar(_), PanelOverlay::Log) => {
                OpenHolder::Log(Beneath::Sidebar)
            }
            (
                Holding::Nothing | Holding::Press,
                SplitSide::Session(_) | SplitSide::Collapsed(_),
                PanelOverlay::Log,
            ) => OpenHolder::Log(Beneath::Terminal),
            (Holding::Nothing | Holding::Press, SplitSide::Sidebar(_), PanelOverlay::DiffPanel) => {
                OpenHolder::DiffPanel(Beneath::Sidebar)
            }
            (
                Holding::Nothing | Holding::Press,
                SplitSide::Session(_) | SplitSide::Collapsed(_),
                PanelOverlay::DiffPanel,
            ) => OpenHolder::DiffPanel(Beneath::Terminal),
            (holding @ (Holding::Afloat | Holding::Press), _, _)
            | (holding, SplitSide::Sidebar(_), _) => OpenHolder::Sidebar(holding),
            (
                Holding::Nothing,
                SplitSide::Session(mode) | SplitSide::Collapsed(mode),
                PanelOverlay::None,
            ) => OpenHolder::Terminal(mode),
            (
                Holding::Chord
                | Holding::Search
                | Holding::Flash
                | Holding::Reorder
                | Holding::Menu,
                SplitSide::Session(_) | SplitSide::Collapsed(_),
                _,
            ) => unreachable!("the sidebar's own modes end as its keys go"),
        }
    }
}

impl<'a> Holder<'a> {
    fn of(
        side: SplitSide,
        over: Option<&'a Over>,
        overlay: PanelOverlay,
        holding: Holding,
    ) -> Holder<'a> {
        if let Some(over) = over {
            assert_ne!(holding, Holding::Afloat, "nothing floats under a box");
            return Holder::Box(over);
        }
        match OpenHolder::of(side, overlay, holding) {
            OpenHolder::Terminal(mode) => Holder::Terminal(mode),
            OpenHolder::Sidebar(holding) => Holder::Sidebar(holding),
            OpenHolder::Log(beneath) => Holder::Log(beneath),
            OpenHolder::DiffPanel(beneath) => Holder::DiffPanel(beneath),
        }
    }
}

#[must_use]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Navigated {
    Shown,
    Refused,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Reported {
    Focused,
    Unfocused,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Peek {
    Flash,
    Browsing,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum SidebarSide {
    Pinned,
    Peek(Peek),
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum SplitSide {
    Session(ViewMode),
    Sidebar(SidebarSide),
    Collapsed(ViewMode),
}

impl SplitSide {
    fn is_sidebar(self) -> bool {
        matches!(self, SplitSide::Sidebar(_))
    }

    fn is_peeking(self) -> bool {
        matches!(self, SplitSide::Sidebar(SidebarSide::Peek(_)))
    }

    fn is_flash_peek(self) -> bool {
        matches!(self, SplitSide::Sidebar(SidebarSide::Peek(Peek::Flash)))
    }

    fn is_insert(self) -> bool {
        matches!(
            self,
            SplitSide::Session(ViewMode::Insert) | SplitSide::Collapsed(ViewMode::Insert)
        )
    }

    fn session(self, mode: ViewMode) -> SplitSide {
        match self {
            SplitSide::Collapsed(_) | SplitSide::Sidebar(SidebarSide::Peek(_)) => {
                SplitSide::Collapsed(mode)
            }
            SplitSide::Session(_) | SplitSide::Sidebar(SidebarSide::Pinned) => {
                SplitSide::Session(mode)
            }
        }
    }

    fn sidebar_browsing(self) -> SidebarSide {
        match self {
            SplitSide::Collapsed(_) | SplitSide::Sidebar(SidebarSide::Peek(_)) => {
                SidebarSide::Peek(Peek::Browsing)
            }
            SplitSide::Session(_) | SplitSide::Sidebar(SidebarSide::Pinned) => SidebarSide::Pinned,
        }
    }

    fn collapsed(self) -> bool {
        matches!(self, SplitSide::Collapsed(_))
    }

    fn normalize_for_insert(self, accepts_insert: bool) -> SplitSide {
        if accepts_insert {
            self
        } else {
            match self {
                SplitSide::Session(ViewMode::Insert) => SplitSide::Session(ViewMode::Normal),
                SplitSide::Collapsed(ViewMode::Insert) => SplitSide::Collapsed(ViewMode::Normal),
                other => other,
            }
        }
    }
}

mod pane {
    use super::{InsertTarget, Keys, Over, PanelOverlay, Right, SidebarSide, SplitSide, ViewMode};
    use crate::viewed::Viewed;

    pub(super) enum PaneFocus {
        Sidebar,
        Normal,
        Insert(InsertTarget),
    }

    #[expect(
        clippy::large_enum_variant,
        reason = "lune holds one right side, shown at a time"
    )]
    enum Inner {
        SidebarOnly,
        Split { right: Right, side: SplitSide },
    }

    pub(super) struct Pane(Inner);

    impl Pane {
        pub(super) fn sidebar_only() -> Pane {
            Pane(Inner::SidebarOnly)
        }

        pub(super) fn is_sidebar_only(&self) -> bool {
            matches!(self.0, Inner::SidebarOnly)
        }

        pub(super) fn side(&self) -> SplitSide {
            match &self.0 {
                Inner::SidebarOnly => SplitSide::Sidebar(SidebarSide::Pinned),
                Inner::Split { side, .. } => *side,
            }
        }

        pub(super) fn is_sidebar(&self) -> bool {
            self.side().is_sidebar()
        }

        pub(super) fn collapsed(&self) -> bool {
            matches!(
                self.0,
                Inner::Split {
                    side: SplitSide::Collapsed(_),
                    ..
                }
            )
        }

        pub(super) fn right(&self) -> Option<&Right> {
            match &self.0 {
                Inner::SidebarOnly => None,
                Inner::Split { right, .. } => Some(right),
            }
        }

        pub(super) fn insert_target(&self) -> Option<InsertTarget> {
            self.right().and_then(Right::insert_target)
        }

        pub(super) fn focus_state(&self) -> PaneFocus {
            match &self.0 {
                Inner::SidebarOnly
                | Inner::Split {
                    side: SplitSide::Sidebar(_),
                    ..
                } => PaneFocus::Sidebar,
                Inner::Split {
                    side:
                        SplitSide::Session(ViewMode::Normal) | SplitSide::Collapsed(ViewMode::Normal),
                    ..
                } => PaneFocus::Normal,
                Inner::Split {
                    right,
                    side:
                        SplitSide::Session(ViewMode::Insert) | SplitSide::Collapsed(ViewMode::Insert),
                } => PaneFocus::Insert(
                    right
                        .insert_target()
                        .expect("Pane guarantees Insert only on insertable right panes"),
                ),
            }
        }

        pub(super) fn set_side(&mut self, next: SplitSide) -> SplitSide {
            match &mut self.0 {
                Inner::SidebarOnly => SplitSide::Sidebar(SidebarSide::Pinned),
                Inner::Split { right, side } => {
                    *side = next.normalize_for_insert(right.insert_target().is_some());
                    *side
                }
            }
        }

        pub(super) fn replace_right(&mut self, next: Right) -> Option<Right> {
            let side = self
                .side()
                .normalize_for_insert(next.insert_target().is_some());
            match std::mem::replace(&mut self.0, Inner::Split { right: next, side }) {
                Inner::SidebarOnly => None,
                Inner::Split { right, .. } => Some(right),
            }
        }

        pub(super) fn drop_right(&mut self) -> Option<Right> {
            match std::mem::replace(&mut self.0, Inner::SidebarOnly) {
                Inner::SidebarOnly => None,
                Inner::Split { right, .. } => Some(right),
            }
        }

        pub(super) fn with_right_mut<R>(
            &mut self,
            change: impl FnOnce(&mut Right) -> R,
        ) -> Option<R> {
            let Inner::Split { right, side } = &mut self.0 else {
                return None;
            };
            let result = change(right);
            *side = side.normalize_for_insert(right.insert_target().is_some());
            Some(result)
        }

        pub(super) fn with_viewed_mut<R>(
            &mut self,
            change: impl FnOnce(&mut Viewed) -> R,
        ) -> Option<R> {
            let Inner::Split {
                right: Right::Worktree(viewed),
                side,
            } = &mut self.0
            else {
                return None;
            };
            let result = change(viewed);
            let accepts_insert = Right::worktree_insert_target(viewed).is_some();
            *side = side.normalize_for_insert(accepts_insert);
            Some(result)
        }

        #[cfg(test)]
        pub(super) fn viewed_mut_for_test(&mut self) -> Option<&mut Viewed> {
            match &mut self.0 {
                Inner::Split {
                    right: Right::Worktree(viewed),
                    ..
                } => Some(viewed),
                Inner::SidebarOnly
                | Inner::Split {
                    right: Right::Home(_) | Right::Making(_),
                    ..
                } => None,
            }
        }

        pub(super) fn keys(&self, over: Option<&Over>, overlay: PanelOverlay) -> Keys {
            match (over, overlay, self.side()) {
                (None, PanelOverlay::None, SplitSide::Sidebar(_)) => Keys::Sidebar,
                (
                    Some(
                        Over::Brief(_)
                        | Over::Ask(_)
                        | Over::Issue(_)
                        | Over::Ack(_)
                        | Over::ReviewPost(_)
                        | Over::PastReviews(_)
                        | Over::Picker(_)
                        | Over::Forwards(_)
                        | Over::Update(_)
                        | Over::Dictation(..),
                    ),
                    _,
                    SplitSide::Sidebar(_),
                )
                | (None, PanelOverlay::Log | PanelOverlay::DiffPanel, SplitSide::Sidebar(_)) => {
                    Keys::Lent
                }
                (
                    None
                    | Some(
                        Over::Brief(_)
                        | Over::Ask(_)
                        | Over::Issue(_)
                        | Over::Ack(_)
                        | Over::ReviewPost(_)
                        | Over::PastReviews(_)
                        | Over::Picker(_)
                        | Over::Forwards(_)
                        | Over::Update(_)
                        | Over::Dictation(..),
                    ),
                    _,
                    SplitSide::Session(_) | SplitSide::Collapsed(_),
                ) => Keys::Terminal,
            }
        }
    }
}

use pane::{Pane, PaneFocus};

#[derive(Debug)]
enum Over {
    Brief(Briefing),
    Ask(Ask),
    Issue(Issue),
    Ack(Ack),
    ReviewPost(ReviewPost),
    PastReviews(PastReviewsPicker),
    Picker(Box<Picker>),
    Forwards(ForwardsModal),
    Update(update::Modal),
    Dictation(Dictation, Where),
}

struct Fetch {
    _asking: Asking,
    got: u64,
}

#[derive(Debug)]
struct Ear {
    number: NonZeroU64,
    mic: Mic,
    _listening: Listening,
}

#[derive(Debug, Default)]
struct HandsFree {
    talk: hands_free::Loop,
    ear: Option<Ear>,
    looked: Option<Instant>,
}

#[derive(Debug)]
struct IdleAsk(Ask);

impl IdleAsk {
    fn new(ask: Ask) -> Result<IdleAsk, Ask> {
        if ask.turning() {
            Err(ask)
        } else {
            Ok(IdleAsk(ask))
        }
    }

    fn into_inner(self) -> Ask {
        self.0
    }

    fn as_mut(&mut self) -> &mut Ask {
        &mut self.0
    }
}

#[derive(Debug)]
enum Where {
    Session(Option<HereAgent>),
    Ask(IdleAsk),
    Issue(Issue),
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum LastPress {
    Session,
    Elsewhere,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Held {
    Nothing,
    Session,
    WorktreeSelecting,
    Edge { dragged: bool },
    Taken,
}

pub struct Inbox {
    events: Receiver<Incoming>,
    aside: VecDeque<Incoming>,
}

impl Inbox {
    pub(crate) fn new(events: Heard) -> Self {
        Inbox {
            events: events.0,
            aside: VecDeque::new(),
        }
    }

    pub fn answer(&mut self, deadline: Instant) -> Option<Answer> {
        loop {
            assert!(self.aside.len() <= EVENTS_MAX);
            if self.aside.len() == EVENTS_MAX {
                log::say("the terminal's answers were not heard: lune set aside all it may");
                return None;
            }
            let left = deadline.saturating_duration_since(Instant::now());
            match self.events.recv_timeout(left).ok()? {
                Incoming::Event(Event::Answered(answer)) => return Some(answer),
                ended @ Incoming::InputEnded(_) => {
                    self.aside.push_back(ended);
                    return None;
                }
                incoming => self.aside.push_back(incoming),
            }
        }
    }

    fn looped<A, T>(&mut self, mut app: A, run: impl FnOnce(&mut A, &mut Inbox) -> T) -> (A, T) {
        match panic::catch_unwind(AssertUnwindSafe(|| run(&mut app, self))) {
            Ok(ran) => (app, ran),
            Err(panicked) => {
                self.drained_while(|| drop(app));
                panic::resume_unwind(panicked)
            }
        }
    }

    fn drained_while<T>(&mut self, during: impl FnOnce() -> T) -> T {
        let done = AtomicBool::new(false);
        thread::scope(|scope| {
            let draining = scope.spawn(|| self.drain_until(&done));
            let ran = panic::catch_unwind(AssertUnwindSafe(during));
            done.store(true, Ordering::Release);
            if draining.join().is_err() {
                log::say("the thread that drained lune's events panicked");
            }
            ran.unwrap_or_else(|panicked| panic::resume_unwind(panicked))
        })
    }

    fn drain_until(&mut self, done: &AtomicBool) {
        while !done.load(Ordering::Acquire) {
            match self.events.recv_timeout(DRAINING) {
                Ok(incoming) => self.drain_until_kept(incoming),
                Err(RecvTimeoutError::Timeout) => {}
                Err(RecvTimeoutError::Disconnected) => return,
            }
        }
        for _ in 0..EVENTS_MAX {
            let Ok(incoming) = self.events.try_recv() else {
                return;
            };
            self.drain_until_kept(incoming);
        }
    }

    fn drain_until_kept(&mut self, incoming: Incoming) {
        match incoming {
            kept @ Incoming::Event(Event::Filed { .. } | Event::ReviewPostSubmitted { .. })
                if self.aside.len() < EVENTS_MAX =>
            {
                self.aside.push_back(kept);
                assert!(self.aside.len() <= EVENTS_MAX);
            }
            Incoming::Event(Event::Filed { .. }) => {
                log::say("an issue lune filed went unsaid at its end");
            }
            Incoming::Event(Event::ReviewPostSubmitted { .. }) => {
                log::say("a review lune posted went unsaid at its end");
            }
            _ => {}
        }
    }

    fn next(&mut self, wait: Duration) -> Result<Incoming, RecvTimeoutError> {
        match self.aside.pop_front() {
            Some(incoming) => Ok(incoming),
            None => self.events.recv_timeout(wait),
        }
    }

    fn try_next_incoming(&mut self) -> Option<Incoming> {
        self.aside
            .pop_front()
            .or_else(|| self.events.try_recv().ok())
    }

    pub fn try_next(&mut self) -> Option<Event> {
        loop {
            match self.try_next_incoming()? {
                Incoming::Event(event) => return Some(event),
                Incoming::InputEnded(_) => {}
            }
        }
    }
}

#[expect(
    clippy::large_enum_variant,
    reason = "lune holds one right side, shown at a time"
)]
enum Right {
    Worktree(Viewed),
    Home(home::Key),
    Making(MakingShown),
}

struct MakingShown {
    menu: MenuId,
    on: Machine,
}

impl Right {
    fn machine(&self) -> &Machine {
        match self {
            Right::Worktree(right) => right.machine(),
            Right::Home(shown) => &shown.on,
            Right::Making(shown) => &shown.on,
        }
    }

    fn making(&self) -> Option<MenuId> {
        match self {
            Right::Making(shown) => Some(shown.menu),
            Right::Worktree(_) | Right::Home(_) => None,
        }
    }

    fn worktree_insert_target(right: &Viewed) -> Option<InsertTarget> {
        match right.focused_kind() {
            viewed::FocusedKind::Terminal(id) => Some(InsertTarget::Terminal(LockedView {
                on: right.machine().clone(),
                worktree: right.worktree(),
                view: id,
            })),
            viewed::FocusedKind::AwaitingTerminal | viewed::FocusedKind::Unlaid => {
                Some(InsertTarget::AwaitingOrUnlaid)
            }
            viewed::FocusedKind::AwaitingNonTerminal
            | viewed::FocusedKind::Welcome
            | viewed::FocusedKind::Review { .. }
            | viewed::FocusedKind::Findings { .. }
            | viewed::FocusedKind::Dashboard
            | viewed::FocusedKind::Sleeping => None,
        }
    }

    fn insert_target(&self) -> Option<InsertTarget> {
        match self {
            Right::Worktree(right) => Right::worktree_insert_target(right),
            Right::Home(shown) => Some(InsertTarget::Home(shown.clone())),
            Right::Making(_) => None,
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
enum Homed {
    Named { changed: bool },
    Unknown,
    Gone { on: Machine },
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Graphics {
    Plain,
    Kitty,
}

impl Graphics {
    fn of(supported: bool) -> Graphics {
        if supported {
            Graphics::Kitty
        } else {
            Graphics::Plain
        }
    }

    fn supported(self) -> bool {
        self == Graphics::Kitty
    }
}

const DEFAULT_CELL_PX: (NonZeroU16, NonZeroU16) = (
    NonZeroU16::new(8).expect("default cell width is positive"),
    NonZeroU16::new(16).expect("default cell height is positive"),
);

struct KittyRibbons {
    cell_px: (NonZeroU16, NonZeroU16),
    measured_area: Option<Rect>,
    pending: Vec<RibbonOverlay>,
    shown: Vec<(NonZeroU32, RibbonCacheKey)>,
}

impl KittyRibbons {
    fn new() -> KittyRibbons {
        KittyRibbons {
            cell_px: DEFAULT_CELL_PX,
            measured_area: None,
            pending: Vec::new(),
            shown: Vec::new(),
        }
    }

    fn cell_px(&mut self, frame_area: Rect) -> (NonZeroU16, NonZeroU16) {
        if self.measured_area != Some(frame_area) {
            self.measured_area = Some(frame_area);
            self.cell_px = answers::cell_px().unwrap_or(DEFAULT_CELL_PX);
        }
        self.cell_px
    }
}

enum Ribbons {
    Unsupported,
    Supported(KittyRibbons),
}

impl Ribbons {
    fn new(supported: bool) -> Ribbons {
        if supported {
            Ribbons::Supported(KittyRibbons::new())
        } else {
            Ribbons::Unsupported
        }
    }

    fn enable(&mut self) {
        if matches!(self, Ribbons::Unsupported) {
            *self = Ribbons::Supported(KittyRibbons::new());
        }
    }

    fn cell_px(&mut self, frame_area: Rect, covered: bool) -> Option<(NonZeroU16, NonZeroU16)> {
        if covered {
            return None;
        }
        match self {
            Ribbons::Unsupported => None,
            Ribbons::Supported(kitty) => Some(kitty.cell_px(frame_area)),
        }
    }

    fn set_pending(&mut self, overlays: Vec<RibbonOverlay>) {
        if let Ribbons::Supported(kitty) = self {
            kitty.pending = overlays;
        }
    }
}

enum FetchFlight {
    Idle,
    InFlight {
        on: Machine,
        worktree: WorktreeId,
        revision: NonZeroU64,
        refetch: bool,
    },
}

struct DiffFetch {
    last_revision: Option<NonZeroU64>,
    flight: FetchFlight,
    git_status: Option<(Machine, WorktreeId, GitStatus)>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct PinnedFindingsLoad {
    pr: GitHubPullPage,
    dir: PathBuf,
    head_sha: lune_domain::flows::GitOid,
    pin: bool,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ReviewSyncTarget {
    on: Machine,
    worktree: WorktreeId,
    want_review: bool,
    want_findings: bool,
    pr: Option<GitHubPullPage>,
    diff_head: Option<lune_domain::flows::GitOid>,
    pinned_findings: Option<PinnedFindingsLoad>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum ReviewSyncOutcome {
    Load {
        dir: PathBuf,
        head_oid: lune_domain::flows::GitOid,
        outcome: LoadOutcome,
    },
    Unavailable(FindingsUnavailableReason),
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum FindingsSyncOutcome {
    Pinned {
        pr: GitHubPullPage,
        dir: PathBuf,
        head_sha: lune_domain::flows::GitOid,
        pin: bool,
        outcome: LoadOutcome,
    },
    Synced {
        target: FindingsSyncTarget,
        outcome: Option<LoadOutcome>,
    },
}

enum ReviewSyncFlight {
    Idle,
    InFlight {
        generation: NonZeroU64,
        target: Box<ReviewSyncTarget>,
        resync: Option<bool>,
        saved_since: bool,
    },
}

struct ReviewSyncState {
    last_generation: Option<NonZeroU64>,
    flight: ReviewSyncFlight,
}

impl ReviewSyncState {
    fn new() -> ReviewSyncState {
        ReviewSyncState {
            last_generation: None,
            flight: ReviewSyncFlight::Idle,
        }
    }

    fn next_generation(&mut self) -> NonZeroU64 {
        let next = match self.last_generation {
            None => NonZeroU64::MIN,
            Some(prev) => prev
                .checked_add(1)
                .expect("review sync generation does not wrap"),
        };
        self.last_generation = Some(next);
        next
    }
}

const REVIEW_MUTATIONS_QUEUED_MAX: usize = 64;

const REVIEW_MUTATIONS_FULL: &str = "too many review saves are waiting; try again once they finish";

type QueuedReviewMutation = (NonZeroU64, Box<ReviewMutation>);
type CompletedReviewMutation = (Box<ReviewMutation>, Option<QueuedReviewMutation>);

enum Enqueued {
    Run(NonZeroU64, Box<ReviewMutation>),
    Waits,
    Full(Box<ReviewMutation>),
}

struct ReviewMutationDirQueue {
    in_flight: Option<QueuedReviewMutation>,
    queued: VecDeque<QueuedReviewMutation>,
}

#[derive(Default)]
struct ReviewMutationQueues {
    last_id: Option<NonZeroU64>,
    by_dir: HashMap<PathBuf, ReviewMutationDirQueue>,
}

impl ReviewMutationQueues {
    fn next_id(&mut self) -> NonZeroU64 {
        let next = match self.last_id {
            None => NonZeroU64::MIN,
            Some(prev) => prev
                .checked_add(1)
                .expect("review mutation id does not wrap"),
        };
        self.last_id = Some(next);
        next
    }

    fn enqueue(&mut self, mutation: Box<ReviewMutation>) -> Enqueued {
        if self
            .by_dir
            .get(&mutation.dir)
            .is_some_and(|queue| queue.queued.len() >= REVIEW_MUTATIONS_QUEUED_MAX)
        {
            return Enqueued::Full(mutation);
        }
        let id = self.next_id();
        let entry =
            self.by_dir
                .entry(mutation.dir.clone())
                .or_insert_with(|| ReviewMutationDirQueue {
                    in_flight: None,
                    queued: VecDeque::new(),
                });
        if entry.in_flight.is_none() {
            assert!(entry.queued.is_empty());
            entry.in_flight = Some((id, mutation.clone()));
            Enqueued::Run(id, mutation)
        } else {
            entry.queued.push_back((id, mutation));
            assert!(entry.queued.len() <= REVIEW_MUTATIONS_QUEUED_MAX);
            Enqueued::Waits
        }
    }

    fn complete(
        &mut self,
        dir: &Path,
        id: NonZeroU64,
        saved_revision: Option<u64>,
    ) -> Option<CompletedReviewMutation> {
        let queue = self.by_dir.get_mut(dir)?;
        let (inflight_id, _) = queue.in_flight.as_ref()?;
        if *inflight_id != id {
            return None;
        }
        let (_, completed) = queue.in_flight.take()?;
        if let Some(new_rev) = saved_revision {
            for (_, pending) in &mut queue.queued {
                if pending.expected_revision == completed.expected_revision {
                    pending.expected_revision = new_rev;
                }
            }
        }
        let next = queue.queued.pop_front();
        if let Some((next_id, next_mutation)) = next.as_ref() {
            queue.in_flight = Some((*next_id, next_mutation.clone()));
        } else {
            self.by_dir.remove(dir);
        }
        Some((completed, next))
    }

    fn has_pending_for(&self, dir: &Path) -> bool {
        self.by_dir.contains_key(dir)
    }
}

fn run_review_findings_sync(
    state_dir: &Path,
    target: &ReviewSyncTarget,
) -> (Option<ReviewSyncOutcome>, Option<FindingsSyncOutcome>) {
    let pinned_outcome = target.pinned_findings.as_ref().map(|pin| {
        let outcome = load_review_dir(&pin.dir, &pin.head_sha);
        FindingsSyncOutcome::Pinned {
            pr: pin.pr.clone(),
            dir: pin.dir.clone(),
            head_sha: pin.head_sha.clone(),
            pin: pin.pin,
            outcome,
        }
    });
    let want_unpinned_findings = target.want_findings && pinned_outcome.is_none();
    if !target.want_review && !want_unpinned_findings {
        return (None, pinned_outcome);
    }
    let Some(pr) = target.pr.as_ref() else {
        return (None, pinned_outcome);
    };

    let mut review_outcome = None;
    let mut findings_outcome = pinned_outcome;

    if let Some(head_oid) = target.diff_head.as_ref() {
        match lune_domain::reviews::review_dir(state_dir, pr, head_oid) {
            Ok(dir) => match load_review_dir(&dir, head_oid) {
                LoadOutcome::Loaded(loaded) => {
                    if target.want_review {
                        review_outcome = Some(ReviewSyncOutcome::Load {
                            dir: dir.clone(),
                            head_oid: head_oid.clone(),
                            outcome: LoadOutcome::Loaded(loaded.clone()),
                        });
                    }
                    if want_unpinned_findings {
                        findings_outcome = Some(FindingsSyncOutcome::Synced {
                            target: FindingsSyncTarget::Available {
                                pr: pr.clone(),
                                dir,
                                head_sha: head_oid.clone(),
                                worktree_head: Some(head_oid.clone()),
                            },
                            outcome: Some(LoadOutcome::Loaded(loaded)),
                        });
                    }
                }
                LoadOutcome::Failed { error } => {
                    if target.want_review {
                        review_outcome = Some(ReviewSyncOutcome::Load {
                            dir: dir.clone(),
                            head_oid: head_oid.clone(),
                            outcome: LoadOutcome::Failed {
                                error: error.clone(),
                            },
                        });
                    }
                    if want_unpinned_findings {
                        findings_outcome = Some(FindingsSyncOutcome::Synced {
                            target: FindingsSyncTarget::Available {
                                pr: pr.clone(),
                                dir,
                                head_sha: head_oid.clone(),
                                worktree_head: Some(head_oid.clone()),
                            },
                            outcome: Some(LoadOutcome::Failed { error }),
                        });
                    }
                }
                LoadOutcome::Absent => {
                    match luned::flows::review_store::latest_loaded_review_for_pull(state_dir, pr) {
                        Ok(Some((latest, report, pr_summary))) => {
                            if target.want_review {
                                review_outcome = Some(ReviewSyncOutcome::Unavailable(
                                    FindingsUnavailableReason::HeadMoved {
                                        reviewed_head: latest.head_sha.clone(),
                                        diff_head: head_oid.clone(),
                                    },
                                ));
                            }
                            if want_unpinned_findings {
                                let loaded = LoadedFindings {
                                    dir: latest.dir.clone(),
                                    report: *report,
                                    pr_summary,
                                };
                                findings_outcome = Some(FindingsSyncOutcome::Synced {
                                    target: FindingsSyncTarget::Available {
                                        pr: pr.clone(),
                                        dir: latest.dir,
                                        head_sha: latest.head_sha,
                                        worktree_head: Some(head_oid.clone()),
                                    },
                                    outcome: Some(LoadOutcome::Loaded(Box::new(loaded))),
                                });
                            }
                        }
                        Ok(None) => {
                            if target.want_review {
                                review_outcome = Some(ReviewSyncOutcome::Load {
                                    dir,
                                    head_oid: head_oid.clone(),
                                    outcome: LoadOutcome::Absent,
                                });
                            }
                            if want_unpinned_findings {
                                findings_outcome = Some(FindingsSyncOutcome::Synced {
                                    target: FindingsSyncTarget::Unavailable(
                                        FindingsUnavailableReason::NoReviewYet,
                                    ),
                                    outcome: None,
                                });
                            }
                        }
                        Err(why) => {
                            if target.want_review {
                                review_outcome = Some(ReviewSyncOutcome::Load {
                                    dir,
                                    head_oid: head_oid.clone(),
                                    outcome: LoadOutcome::Absent,
                                });
                            }
                            if want_unpinned_findings {
                                findings_outcome = Some(FindingsSyncOutcome::Synced {
                                    target: FindingsSyncTarget::Unavailable(
                                        FindingsUnavailableReason::Failed(why),
                                    ),
                                    outcome: None,
                                });
                            }
                        }
                    }
                }
            },
            Err(why) => {
                if target.want_review {
                    review_outcome = Some(ReviewSyncOutcome::Unavailable(
                        FindingsUnavailableReason::Failed(why),
                    ));
                }
                if want_unpinned_findings {
                    findings_outcome = Some(load_latest_findings_for_pull(
                        state_dir,
                        pr,
                        Some(head_oid.clone()),
                    ));
                }
            }
        }
    } else {
        if target.want_review {
            review_outcome = Some(ReviewSyncOutcome::Unavailable(
                FindingsUnavailableReason::NoReviewYet,
            ));
        }
        if want_unpinned_findings {
            findings_outcome = Some(load_latest_findings_for_pull(state_dir, pr, None));
        }
    }

    (review_outcome, findings_outcome)
}

fn load_latest_findings_for_pull(
    state_dir: &Path,
    pr: &GitHubPullPage,
    worktree_head: Option<lune_domain::flows::GitOid>,
) -> FindingsSyncOutcome {
    match luned::flows::review_store::latest_loaded_review_for_pull(state_dir, pr) {
        Ok(Some((latest, report, pr_summary))) => {
            let loaded = LoadedFindings {
                dir: latest.dir.clone(),
                report: *report,
                pr_summary,
            };
            FindingsSyncOutcome::Synced {
                target: FindingsSyncTarget::Available {
                    pr: pr.clone(),
                    dir: latest.dir,
                    head_sha: latest.head_sha,
                    worktree_head,
                },
                outcome: Some(LoadOutcome::Loaded(Box::new(loaded))),
            }
        }
        Ok(None) => FindingsSyncOutcome::Synced {
            target: FindingsSyncTarget::Unavailable(FindingsUnavailableReason::NoReviewYet),
            outcome: None,
        },
        Err(why) => FindingsSyncOutcome::Synced {
            target: FindingsSyncTarget::Unavailable(FindingsUnavailableReason::Failed(why)),
            outcome: None,
        },
    }
}

enum PanelFlight {
    Idle,
    InFlight { revision: NonZeroU64, refetch: bool },
}

enum PanelSource {
    Local { watched: Option<projects::Dir> },
    Remote(Destination),
}

#[derive(Debug)]
enum PanelWatch {
    Watch {
        directory: projects::Dir,
        worktree: WorktreeId,
    },
    Unwatch,
}

impl PanelSource {
    fn matches(&self, on: &Machine) -> bool {
        match (self, on) {
            (PanelSource::Local { .. }, Machine::Local) => true,
            (PanelSource::Remote(destination), Machine::Remote(other)) => destination == other,
            (PanelSource::Local { .. }, Machine::Remote(_))
            | (PanelSource::Remote(_), Machine::Local) => false,
        }
    }

    fn machine(&self) -> Machine {
        match self {
            PanelSource::Local { .. } => Machine::Local,
            PanelSource::Remote(destination) => Machine::Remote(destination.clone()),
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
enum ObservedGitStatus {
    Unseen,
    Seen(Option<GitStatus>),
}

struct OpenLog {
    window: LogWindow,
}

struct OpenDiffPanel {
    source: PanelSource,
    worktree: WorktreeId,
    panel: DiffPanel,
    flight: PanelFlight,
    git_status: ObservedGitStatus,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct Layout {
    sidebar: Rect,
    views: Rect,
    diff: Rect,
    right: Rect,
    bar: Rect,
}

impl DiffFetch {
    fn new() -> DiffFetch {
        DiffFetch {
            last_revision: None,
            flight: FetchFlight::Idle,
            git_status: None,
        }
    }

    fn next_revision(&mut self) -> NonZeroU64 {
        let next = match self.last_revision {
            None => NonZeroU64::MIN,
            Some(prev) => prev.checked_add(1).expect("diff revisions do not wrap"),
        };
        self.last_revision = Some(next);
        next
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
struct Hover {
    link: Option<attached::Selection>,
    drawn: DrawnHover,
    aloud: Option<Rect>,
    bar: Option<Rect>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum ImageKey {
    Unhandled,
    Handled,
    Refused,
}

#[derive(Debug)]
struct Painted {
    at: Moment,
    cadence: Cadence,
    sidebar_view: SidebarView,
    status_bar: statusbar::Snapshot,
}

#[derive(Debug, Default)]
enum Pacing {
    #[default]
    Unpainted,
    Drawn {
        dirty: bool,
        painted: Box<Painted>,
    },
}

impl Pacing {
    fn mark_dirty(&mut self) {
        if let Pacing::Drawn { dirty, .. } = self {
            *dirty = true;
        }
    }

    fn clean(&self) -> Option<&Painted> {
        match self {
            Pacing::Drawn {
                dirty: false,
                painted,
            } => Some(painted),
            Pacing::Unpainted | Pacing::Drawn { dirty: true, .. } => None,
        }
    }
}

fn queued_note(flow: &luned::api::FlowSummary) -> Option<Said> {
    if !matches!(
        flow.status,
        Some(luned::api::flow_summary::Status::Queued(()))
    ) {
        return None;
    }
    let waits = flow
        .detail
        .as_deref()
        .unwrap_or("it starts once a running flow ends");
    Some(Said::new(format!("flow queued, {waits}")).expect("a queued flow says so"))
}

#[derive(Clone, Debug, PartialEq, Eq)]
enum FlowState {
    Queued,
    Running,
    WaitingInteractive,
    ConfirmMerge,
    Paused {
        notice_dismissed: bool,
        detail: Option<String>,
    },
    Merged,
    ReadyToMerge,
    Reviewed,
}

impl FlowState {
    fn of(status: flows::FlowStatus, detail: Option<&str>) -> FlowState {
        match status {
            flows::FlowStatus::Queued => FlowState::Queued,
            flows::FlowStatus::Running | flows::FlowStatus::StoppingForTakeOver => {
                FlowState::Running
            }
            flows::FlowStatus::WaitingInteractive => FlowState::WaitingInteractive,
            flows::FlowStatus::ConfirmMerge => FlowState::ConfirmMerge,
            flows::FlowStatus::Paused {
                notice_dismissed, ..
            } => FlowState::Paused {
                notice_dismissed,
                detail: detail.map(str::to_owned),
            },
            flows::FlowStatus::Merged => FlowState::Merged,
            flows::FlowStatus::ReadyToMerge => FlowState::ReadyToMerge,
            flows::FlowStatus::Reviewed => FlowState::Reviewed,
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
enum FlowTransition {
    Paused {
        name: String,
        badge: String,
        detail: String,
    },
    ConfirmMerge {
        name: String,
        detail: String,
    },
    Merged {
        name: String,
    },
    ReadyToMerge {
        name: String,
    },
    Reviewed {
        name: String,
    },
}

type FlowStates = HashMap<(Machine, WorktreeId), FlowState>;
type WatchedReviewStates = HashMap<
    (Machine, String),
    (
        lune_domain::flows::GitOid,
        lune_domain::review_watch::CycleStepReady,
    ),
>;
#[derive(Clone, Debug, PartialEq, Eq)]
struct SyncedTabs {
    viewed: u64,
    on: Machine,
    worktree: WorktreeId,
    projected_revision: u64,
    titles_revision: u64,
}

const EFFECTS_PASSES_MAX: usize = 8;

const EFFECTS_MAX: usize = EVENTS_MAX;

const _: () = assert!(EFFECTS_PASSES_MAX > 0);
const _: () = assert!(EFFECTS_MAX > 0);
const _: () = assert!(EFFECTS_MAX <= EVENTS_MAX);

#[derive(Debug)]
enum MakeWorktree {
    Branch {
        on: Machine,
        project: ProjectId,
        branch: Branch,
    },
    Add {
        on: Machine,
        project: ProjectId,
        folder: Dir,
    },
    At {
        on: Machine,
        folder: worktrees::Folder,
    },
    BranchedAt {
        on: Machine,
        folder: worktrees::Folder,
        branch: Branch,
    },
    Clone {
        on: Machine,
        repository: NameWithOwner,
    },
    Pulled {
        menu: MenuId,
        on: Machine,
        cwd: Dir,
        name: String,
        agent: Option<Argv>,
    },
    AndStartFlow {
        menu: MenuId,
        on: Machine,
        cwd: Dir,
        name: String,
        harness: FlowHarness,
        start: FlowStart,
    },
    Talk {
        asked: talk::Asked,
        folder: Dir,
        held: Option<talk::Held>,
        at: SystemTime,
    },
}

impl MakeWorktree {
    fn menu(&self) -> Option<MenuId> {
        match self {
            MakeWorktree::Branch { .. }
            | MakeWorktree::Add { .. }
            | MakeWorktree::At { .. }
            | MakeWorktree::BranchedAt { .. }
            | MakeWorktree::Clone { .. }
            | MakeWorktree::Talk { .. } => None,
            MakeWorktree::Pulled { menu, .. } | MakeWorktree::AndStartFlow { menu, .. } => {
                Some(*menu)
            }
        }
    }
}

#[derive(Debug)]
enum TerminalWrite {
    Osc52(copied::Osc52),
    ThemeQuery,
}

impl TerminalWrite {
    fn as_bytes(&self) -> &[u8] {
        match self {
            TerminalWrite::Osc52(osc52) => osc52.as_bytes(),
            TerminalWrite::ThemeQuery => answers::TURNED,
        }
    }
}

#[derive(Debug)]
enum Effect {
    WriteTerminal(TerminalWrite),
    Pull {
        menu: MenuId,
        asking: pull::Asking,
    },
    ResolveIssue {
        menu: MenuId,
        on: Machine,
        dir: Dir,
        number: IssueNumber,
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
    FindSkills {
        menu: MenuId,
        on: Machine,
        dir: Dir,
        agent: agents::Harness,
        ask: skills::AskId,
    },
    Printed {
        menu: MenuId,
        on: Machine,
        terminal: Result<TerminalKey, String>,
        ended: menu::Ended,
    },
    Checks {
        menu: MenuId,
        on: Machine,
        page: PullPage,
    },
    Brief {
        number: BriefId,
        brief: brief::Brief,
        harness: agents::Harness,
    },
    CancelBrief(BriefId),
    Ask(ask::Pending),
    CancelAsk(ask::TurnId),
    IssueRemotes {
        number: IssueId,
        on: Machine,
        dir: Dir,
    },
    DraftIssue(issue::Drafting),
    CancelDraftIssue(IssueId, issue::DraftId),
    FileIssue(issue::Prepared),
    InspectAck(ack::Inspecting),
    CancelInspectAck(AckId),
    PostAck(ack::Submitting),
    InspectReviewPost(review_post::Inspecting),
    CancelInspectReviewPost(ReviewPostId),
    PostReviewComments(review_post::Submitting),
    UnwatchReview {
        on: Machine,
        page: GitHubPullPage,
    },
    Picker {
        number: u64,
        ask: picker::Ask,
    },
    Work {
        number: HomeId,
        on: Machine,
        project: ProjectId,
    },
    Diff {
        on: Machine,
        worktree: WorktreeId,
        revision: NonZeroU64,
    },
    DiffPanel {
        on: Machine,
        worktree: WorktreeId,
        revision: NonZeroU64,
    },
    SyncReviewFindings {
        generation: NonZeroU64,
        state_dir: PathBuf,
        target: ReviewSyncTarget,
        force: bool,
    },
    ListPastReviews {
        token: NonZeroU64,
        state_dir: PathBuf,
    },
    MutateReview {
        id: NonZeroU64,
        mutation: Box<ReviewMutation>,
    },
    WatchDiffPanel(PanelWatch),
    Hardware {
        on: Machine,
    },
    Builds {
        on: Machine,
    },
    Update {
        on: Machine,
        plan: update::Plan,
    },
    Revive {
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
    Close {
        on: Machine,
        act: Act,
        ticket: u64,
    },
    Make(MakeWorktree),
    StartFlow {
        on: Machine,
        worktree: WorktreeId,
        harness: FlowHarness,
        start: FlowStart,
    },
    StartReviewFix {
        on: Machine,
        worktree: WorktreeId,
        harness: FlowHarness,
        fix: lune_domain::flows::ReviewFixContext,
    },
    ControlFlow {
        on: Machine,
        worktree: WorktreeId,
        control: FlowControl,
    },
    Move {
        on: Machine,
        ticket: u64,
        order: Reorder,
    },
    Rename {
        on: Machine,
        rename: Rename,
    },
    RetireRemotes(HashSet<Destination>),
    Ssh(Destination),
    Forget(Destination),
    BrowseLink(pull::PageLink),
    BrowseUrl(lune_protocol::forwards::ForwardUrl),
    FetchPorts {
        on: Destination,
        token: FetchToken,
    },
    OpenForward {
        spec: luned::forwards::OpenSpec,
        then: AfterOpen,
    },
    CloseForward {
        destination: Destination,
        id: luned::forwards::ForwardId,
    },
    KeepWidth,
    KeepSection,
    ListReviews(PathBuf),
    RaiseWindow(Option<String>),
    ReadAlert(alerts::Due),
    TalkSpeaks(PathBuf),
    TalkHandsFree {
        root: PathBuf,
        free: Option<bool>,
    },
    TalkSend {
        key: TerminalKey,
        said: String,
    },
}

const EFFECTS_QUEUE_FULL: &str = "lune has too many pending effects already";

#[derive(Debug, Default)]
struct Effects {
    cancel_briefs: Vec<BriefId>,
    cancel_asks: Vec<ask::TurnId>,
    cancel_issue_drafts: Vec<(IssueId, issue::DraftId)>,
    cancel_ack_inspects: Vec<AckId>,
    cancel_review_post_inspects: Vec<ReviewPostId>,
    retire_remotes: Option<HashSet<Destination>>,
    keep_width: bool,
    keep_section: bool,
    panel_watch: Option<PanelWatch>,
    queued: VecDeque<Effect>,
}

impl Effects {
    fn try_push(&mut self, effect: Effect) -> Result<(), Effect> {
        match effect {
            Effect::CancelBrief(number) => {
                self.cancel_brief(number);
                Ok(())
            }
            Effect::CancelAsk(turn) => {
                self.cancel_ask(turn);
                Ok(())
            }
            Effect::CancelDraftIssue(number, attempt) => {
                self.cancel_issue_draft(number, attempt);
                Ok(())
            }
            Effect::CancelInspectAck(number) => {
                self.cancel_ack_inspect(number);
                Ok(())
            }
            Effect::CancelInspectReviewPost(number) => {
                self.cancel_review_post_inspect(number);
                Ok(())
            }
            Effect::RetireRemotes(configured) => {
                self.retire_remotes = Some(configured);
                Ok(())
            }
            Effect::KeepWidth => {
                self.keep_width = true;
                Ok(())
            }
            Effect::KeepSection => {
                self.keep_section = true;
                Ok(())
            }
            Effect::WatchDiffPanel(watch) => {
                self.panel_watch = Some(watch);
                Ok(())
            }
            other => {
                if self.queued.len() == EFFECTS_MAX {
                    return Err(other);
                }
                assert!(self.queued.len() < EFFECTS_MAX);
                self.queued.push_back(other);
                assert!(self.queued.len() <= EFFECTS_MAX);
                Ok(())
            }
        }
    }

    fn cancel_brief(&mut self, number: BriefId) {
        if let Some(at) = self.queued.iter().position(
            |effect| matches!(effect, Effect::Brief { number: queued, .. } if *queued == number),
        ) {
            let _ = self.queued.remove(at);
            return;
        }
        if !self.cancel_briefs.contains(&number) {
            self.cancel_briefs.push(number);
        }
    }

    fn cancel_ask(&mut self, turn: ask::TurnId) {
        if let Some(at) = self
            .queued
            .iter()
            .position(|effect| matches!(effect, Effect::Ask(pending) if pending.turn() == turn))
        {
            let _ = self.queued.remove(at);
            return;
        }
        if !self.cancel_asks.contains(&turn) {
            self.cancel_asks.push(turn);
        }
    }

    fn cancel_issue_draft(&mut self, number: IssueId, attempt: issue::DraftId) {
        if let Some(at) = self.queued.iter().position(|effect| {
            matches!(
                effect,
                Effect::DraftIssue(drafting)
                    if drafting.number() == number && drafting.attempt() == attempt
            )
        }) {
            let removed = self.queued.remove(at);
            assert!(
                removed.is_some(),
                "matched queued DraftIssue index must be removable"
            );
            return;
        }
        let target = (number, attempt);
        if !self.cancel_issue_drafts.contains(&target) {
            if self.cancel_issue_drafts.len() == EFFECTS_MAX {
                let _dropped = self.cancel_issue_drafts.remove(0);
            }
            assert!(self.cancel_issue_drafts.len() < EFFECTS_MAX);
            self.cancel_issue_drafts.push(target);
            assert!(self.cancel_issue_drafts.len() <= EFFECTS_MAX);
        }
    }

    fn cancel_ack_inspect(&mut self, number: AckId) {
        if let Some(at) = self.queued.iter().position(|effect| {
            matches!(effect, Effect::InspectAck(inspecting) if inspecting.number() == number)
        }) {
            let removed = self.queued.remove(at);
            assert!(
                removed.is_some(),
                "matched queued InspectAck index must be removable"
            );
            return;
        }
        if !self.cancel_ack_inspects.contains(&number) {
            if self.cancel_ack_inspects.len() == EFFECTS_MAX {
                let _dropped = self.cancel_ack_inspects.remove(0);
            }
            assert!(self.cancel_ack_inspects.len() < EFFECTS_MAX);
            self.cancel_ack_inspects.push(number);
            assert!(self.cancel_ack_inspects.len() <= EFFECTS_MAX);
        }
    }

    fn cancel_review_post_inspect(&mut self, number: ReviewPostId) {
        if let Some(at) = self.queued.iter().position(|effect| {
            matches!(
                effect,
                Effect::InspectReviewPost(inspecting) if inspecting.number() == number
            )
        }) {
            let removed = self.queued.remove(at);
            assert!(
                removed.is_some(),
                "matched queued InspectReviewPost index must be removable"
            );
            return;
        }
        if !self.cancel_review_post_inspects.contains(&number) {
            if self.cancel_review_post_inspects.len() == EFFECTS_MAX {
                let _dropped = self.cancel_review_post_inspects.remove(0);
            }
            assert!(self.cancel_review_post_inspects.len() < EFFECTS_MAX);
            self.cancel_review_post_inspects.push(number);
            assert!(self.cancel_review_post_inspects.len() <= EFFECTS_MAX);
        }
    }

    fn has_room(&self) -> bool {
        self.queued.len() < EFFECTS_MAX
    }

    fn take(&mut self) -> Vec<Effect> {
        let mut taken = Vec::with_capacity(
            self.cancel_briefs.len()
                + self.cancel_asks.len()
                + self.cancel_issue_drafts.len()
                + self.cancel_ack_inspects.len()
                + self.cancel_review_post_inspects.len()
                + usize::from(self.retire_remotes.is_some())
                + usize::from(self.keep_width)
                + usize::from(self.keep_section)
                + usize::from(self.panel_watch.is_some())
                + self.queued.len(),
        );
        taken.extend(self.cancel_briefs.drain(..).map(Effect::CancelBrief));
        taken.extend(self.cancel_asks.drain(..).map(Effect::CancelAsk));
        taken.extend(
            self.cancel_issue_drafts
                .drain(..)
                .map(|(number, attempt)| Effect::CancelDraftIssue(number, attempt)),
        );
        taken.extend(
            self.cancel_ack_inspects
                .drain(..)
                .map(Effect::CancelInspectAck),
        );
        taken.extend(
            self.cancel_review_post_inspects
                .drain(..)
                .map(Effect::CancelInspectReviewPost),
        );
        if mem::take(&mut self.keep_width) {
            taken.push(Effect::KeepWidth);
        }
        if mem::take(&mut self.keep_section) {
            taken.push(Effect::KeepSection);
        }
        if let Some(watch) = self.panel_watch.take() {
            taken.push(Effect::WatchDiffPanel(watch));
        }
        taken.extend(self.queued.drain(..));
        if let Some(configured) = self.retire_remotes.take() {
            taken.push(Effect::RetireRemotes(configured));
        }
        assert!(self.is_empty());
        taken
    }

    fn is_empty(&self) -> bool {
        self.cancel_briefs.is_empty()
            && self.cancel_asks.is_empty()
            && self.cancel_issue_drafts.is_empty()
            && self.cancel_ack_inspects.is_empty()
            && self.cancel_review_post_inspects.is_empty()
            && self.retire_remotes.is_none()
            && !self.keep_width
            && !self.keep_section
            && self.panel_watch.is_none()
            && self.queued.is_empty()
    }
}

pub struct App {
    pane: Pane,
    window_move: WindowMove,
    locked: LockedViews,
    homes: home::Homes,
    shown_number_dropped: u64,
    runs_in: Option<TerminalKey>,
    projected: Projected,
    projected_revision: u64,
    tabs_synced: Option<SyncedTabs>,
    luned: Option<RuntimeFolder>,
    configured_remotes: HashSet<Destination>,
    active_forwards: Vec<luned::forwards::ForwardEntry>,
    sidebar: Sidebar,
    frame: Rect,
    width: Width,
    held: Held,
    last_press: LastPress,
    over: Option<Over>,
    log: Option<OpenLog>,
    diff_panel: Option<OpenDiffPanel>,
    diff_panel_revision: Option<NonZeroU64>,
    reported: Reported,
    focused: bool,
    burst: Option<Burst>,
    settling: Settling,
    drawn: Drawn,
    drawn_aloud: Spots<aloud::Button>,
    drawn_bar_links: Spots<pull::PageLink>,
    heard_subscriptions: subscriptions::Heard,
    hardware: hardware::Poll,
    updates: update::Updates,
    restart: Option<update::Restart>,
    mux_when_idle: Option<(Machine, update::Plan)>,
    work: dashboard::Work,
    here_name: String,
    pointer: Option<Position>,
    clip_pending: Option<Clip>,
    cursor: Option<CursorStyle>,
    title: Option<String>,
    pacing: Pacing,
    colours: Colours,
    appearance: moonlight::Appearance,
    briefs: Option<BriefId>,
    asks: Option<AskId>,
    ask_turns: Option<ask::TurnId>,
    issues: Option<IssueId>,
    filing_followups: HashMap<IssueId, issue::FollowUpTarget>,
    acks: Option<AckId>,
    posting_acks: HashMap<AckId, (Machine, PullPage)>,
    review_posts: Option<ReviewPostId>,
    unfiled: issue::Kept,
    pickers: u64,
    inputs: u64,
    dictations: Option<NonZeroU64>,
    image: images::Going,
    repeats: dictation::Repeats,
    aloud_repeats: dictation::Repeats,
    left_insert: Option<LeftInsert>,
    aloud: Option<Aloud>,
    copies: Copies,
    speech: Option<Speech>,
    fetching: Option<Fetch>,
    hands_free: HandsFree,
    releases: bool,
    diff: DiffFetch,
    ribbons: Ribbons,
    events: Events,
    state_folder: Option<state::Folder>,
    section: sections::Kept,
    reviews_listing: ReviewsListing,
    dir: PathBuf,
    gave_up: Option<String>,
    naming: Naming,
    reviving: Reviving,
    alerts: Alerts,
    desktop: Desktop,
    flow_states: Option<FlowStates>,
    watched_review_ready: Option<WatchedReviewStates>,
    last_reviewed_worktree: Option<(Machine, WorktreeId)>,
    pending_findings_select: Option<(Machine, WorktreeId, lune_domain::reviews::FindingId)>,
    pending_diff_jump: Option<(Machine, WorktreeId, lune_domain::reviews::FindingId)>,
    pending_pinned_review: Option<(
        Machine,
        WorktreeId,
        GitHubPullPage,
        PathBuf,
        lune_domain::flows::GitOid,
    )>,
    review_sync: ReviewSyncState,
    past_reviews_token: Option<NonZeroU64>,
    review_mutations: ReviewMutationQueues,
    quit_asked: bool,
    unheard_goes: Option<peers::Goes>,
    last_moment: Moment,
    effects: Effects,
}

pub fn run(named: Option<&str>, folder: Result<PathBuf, Said>) -> ExitCode {
    let heard = input::Ends::heard();
    let unkept = log::start(Process::Lune).err();
    let mut ends = match heard {
        Ok(ends) => ends,
        Err(error) => return did_not_start(&format!("its end signals are not heard: {error}")),
    };
    let dir = match env::current_dir() {
        Ok(dir) => dir,
        Err(error) => return did_not_start(&format!("no directory to start in: {error}")),
    };
    let luned = match folder {
        Ok(luned) => luned,
        Err(why) => return did_not_start(why.as_str()),
    };
    let restarts_with = luned.clone();
    let news = News::within(&luned);
    let cwd = match worktrees::real(&dir) {
        Ok(cwd) => cwd,
        Err(why) => return did_not_start(&format!("no directory to start in: {why}")),
    };
    let seen = |project| news.last_seen(crate::ledger::Session::Project(project));
    let runs_in = match luned::mux::own::terminal_here() {
        Ok(runs_in) => runs_in,
        Err(why) => return did_not_start(&why),
    };
    let start = match ends.after(|| worktrees::start(&luned, named, &cwd, seen)) {
        Ok(Ok(start)) => start,
        Ok(Err(refusal)) => return did_not_start(&format!("no worktree to show: {refusal}")),
        Err(ended) => return did_not_start(&ended.to_string()),
    };
    let mut terminal = match ratatui::try_init() {
        Ok(terminal) => terminal,
        Err(error) => return did_not_start(&format!("no terminal: {error}")),
    };
    let hidden = terminal.hide_cursor();
    let restore = std::panic::take_hook();
    std::panic::set_hook(Box::new(move |panic| {
        log::panicked(panic);
        let _ = execute!(io::stdout(), PopKeyboardEnhancementFlags);
        let _ = put_back(&mut io::stdout());
        restore(panic);
    }));
    let (events, inbox) = events();
    let mut inbox = Inbox::new(inbox);
    input::read(events.to_loop(), ends);
    let answers = answers::ask(&mut inbox);
    let mut sent = Vec::new();
    let ran = execute!(
        io::stdout(),
        EnableMouseCapture,
        EnableBracketedPaste,
        EnableFocusChange,
        EnableThemeChange
    )
    .and_then(|()| {
        if answers.kitty {
            let flags = KeyboardEnhancementFlags::DISAMBIGUATE_ESCAPE_CODES
                | KeyboardEnhancementFlags::REPORT_EVENT_TYPES;
            execute!(io::stdout(), PushKeyboardEnhancementFlags(flags))?;
        }
        let arriving = Arriving {
            start,
            runs_in,
            news,
            unkept,
            colours: answers.colours,
            theme: luned::theme::load(),
            releases: answers.kitty,
            graphics: Graphics::of(answers.graphics),
            desktop: Desktop::start(&events, luned.clone()),
        };
        run_in(
            &mut terminal,
            (luned, &dir),
            arriving,
            events,
            &mut inbox,
            &mut sent,
        )
    });
    if let Err(error) = &ran {
        say_ends(&error.to_string());
    }
    let popped = if answers.kitty {
        execute!(io::stdout(), PopKeyboardEnhancementFlags)
    } else {
        Ok(())
    };
    let restored = put_back(&mut io::stdout());
    let shown = give_back(terminal);
    let left = ratatui::try_restore();
    let put = popped.and(restored).and(shown).and(left);
    if let Err(error) = &put {
        log::say(&format!("its terminal was not put back: {error}"));
    }
    let mut said = io::stderr();
    inbox.drained_while(|| {
        wait_for(sent, SLOW_END, || {
            log::say(WAITS);
            let _ = writeln!(said, "lune: {WAITS}");
        });
    });
    for event in iter::from_fn(|| inbox.try_next()) {
        match event {
            Event::Filed {
                to,
                words,
                followup,
                filed,
                ..
            } => {
                if let (Some(target), Ok(filed)) = (followup.as_ref(), filed.as_ref())
                    && let Err(why) = record_followup_filed(target, filed)
                {
                    let url = filed.link().url();
                    log::say(&format!(
                        "followup: filed {url}, but could not update review.json: {why}"
                    ));
                    let _ = writeln!(
                        said,
                        "lune: filed {url}, but could not record it in review.json: {why}"
                    );
                }
                let _ = writeln!(said, "{}", issue::on_quit(&to, &words, &filed));
            }
            Event::ReviewPostSubmitted { page, outcome, .. } => {
                let _ = writeln!(said, "{}", review_post::on_quit(&page, &outcome));
            }
            _ => {}
        }
    }
    match hidden.and(ran).and_then(|ended| put.map(|()| ended)) {
        Ok(Ended {
            failure: None,
            restart: Some(restart),
        }) => {
            let error = restart.exec(&restarts_with);
            let _ = writeln!(said, "lune: it did not start again: {error}");
            ExitCode::FAILURE
        }
        Ok(Ended {
            failure: None,
            restart: None,
        }) => ExitCode::SUCCESS,
        Ok(Ended {
            failure: Some(failed),
            ..
        }) => {
            let _ = writeln!(said, "{failed}");
            ExitCode::FAILURE
        }
        Err(error) => {
            let _ = writeln!(said, "lune: {error}");
            ExitCode::FAILURE
        }
    }
}

fn record_followup_filed(target: &issue::FollowUpTarget, filed: &Filed) -> Result<(), String> {
    let link =
        lune_domain::reviews::IssueLink::on_github(filed.repository().clone(), filed.number());
    luned::flows::review_store::record_finding_issue(
        &target.review_dir,
        &target.head_sha,
        &target.finding_id,
        link,
    )
    .map(|_| ())
}

fn did_not_start(why: &str) -> ExitCode {
    say_ends(why);
    let _ = writeln!(io::stderr(), "lune: {why}");
    ExitCode::FAILURE
}

fn say_ends(why: &str) {
    log::say(&format!("ends: {why}"));
}

fn wait_for(sent: Vec<Job>, slow: Duration, said: impl FnOnce()) {
    assert!(
        sent.len() <= SENT_CHANGES_MAX,
        "lune waits for at most {SENT_CHANGES_MAX} changes on exit"
    );
    let (ended, ending) = mpsc::channel();
    thread::spawn(move || {
        for change in sent {
            if change.wait().is_err() {
                log::say("a change lune sent panicked");
            }
        }
        let _ = ended.send(());
    });
    if ending.recv_timeout(slow).is_err() {
        said();
        let _ = ending.recv();
    }
}

fn give_back(mut terminal: DefaultTerminal) -> io::Result<()> {
    let shown = terminal.show_cursor();
    mem::forget(terminal);
    shown
}

fn put_back(terminal: &mut impl io::Write) -> io::Result<()> {
    terminal.write_all(b"\x1b]22;\x1b\\")?;
    execute!(
        terminal,
        EndSynchronizedUpdate,
        DisableMouseCapture,
        DisableBracketedPaste,
        DisableFocusChange,
        DisableThemeChange,
        SetCursorStyle::DefaultUserShape
    )
}

fn run_in(
    terminal: &mut DefaultTerminal,
    (folder, dir): (PathBuf, &Path),
    arriving: Arriving,
    events: Events,
    inbox: &mut Inbox,
    sent: &mut Vec<Job>,
) -> io::Result<Ended> {
    let area = Rect::from((Position::ORIGIN, terminal.size()?));
    let (columns, rows) = (area.width, area.height);
    let launch = Launch {
        folder: Ok(folder),
        dir: dir.to_owned(),
        columns,
        rows,
    };
    let (app, runtime) = App::opened(launch, &state::Folder::of_user(), arriving, events);
    let ((app, runtime), ran) = inbox.looped((app, runtime), |(app, runtime), inbox| {
        run_loop(terminal, app, runtime, inbox)
    });
    inbox.drained_while(|| put_away(terminal, app, runtime, ran, sent))
}

fn put_away(
    terminal: &mut DefaultTerminal,
    mut app: App,
    mut runtime: Runner,
    ran: io::Result<()>,
    sent: &mut Vec<Job>,
) -> io::Result<Ended> {
    if let Err(error) = app.clear_graphics(terminal.backend_mut()) {
        log::say(&format!("graphics cleanup failed: {error}"));
    }
    sent.extend(runtime.sent());
    ran?;
    Ok(Ended {
        failure: app.failure(),
        restart: app.restart.take(),
    })
}

struct Ended {
    failure: Option<String>,
    restart: Option<update::Restart>,
}

pub struct Launch {
    pub folder: Result<PathBuf, Said>,
    pub dir: PathBuf,
    pub columns: u16,
    pub rows: u16,
}

struct Arriving {
    start: Option<Arrival>,
    runs_in: Option<TerminalKey>,
    news: News,
    unkept: Option<String>,
    colours: Colours,
    theme: luned::theme::Setting,
    releases: bool,
    graphics: Graphics,
    desktop: Desktop,
}

#[derive(Debug, Default)]
struct ReviewsListing {
    asked: Option<Instant>,
    in_flight: bool,
    failed: Option<String>,
}

struct Parts {
    width: Width,
    folds: Folds,
    news: News,
    agent: Kept,
    luned: Option<RuntimeFolder>,
    state_folder: Option<state::Folder>,
    dir: PathBuf,
    columns: u16,
    rows: u16,
    runs_in: Option<TerminalKey>,
    colours: Colours,
    releases: bool,
    graphics: Graphics,
    desktop: Desktop,
    events: Events,
    now: Moment,
}

struct Runner {
    luned: Option<RuntimeFolder>,
    events: Events,
    movers: Movers,
    renamers: Renamers,
    changes: Vec<Job>,
    browser: Browser,
    brief: Option<(BriefId, Asking)>,
    asks: HashMap<ask::TurnId, Asking>,
    issue_draft: Option<(IssueId, issue::DraftId, Asking)>,
    ack_inspect: Option<(AckId, Asking)>,
    review_post_inspect: Option<(ReviewPostId, Asking)>,
    #[cfg_attr(
        not(test),
        expect(
            dead_code,
            reason = "held to abort the daemon watch task when Runner drops"
        )
    )]
    watch: Option<AbortOnDrop<()>>,
    _watching: Vec<notify::RecommendedWatcher>,
    diff_panel_watch: Option<WorktreeWatch>,
}

impl Runner {
    fn new(
        luned: Option<RuntimeFolder>,
        events: Events,
        watch: Option<AbortOnDrop<()>>,
        watching: Vec<notify::RecommendedWatcher>,
    ) -> Runner {
        Runner {
            luned,
            events,
            movers: Movers::default(),
            renamers: Renamers::default(),
            changes: Vec::new(),
            browser: Browser::default(),
            brief: None,
            asks: HashMap::new(),
            issue_draft: None,
            ack_inspect: None,
            review_post_inspect: None,
            watch,
            _watching: watching,
            diff_panel_watch: None,
        }
    }

    fn luned(&self) -> Result<&Path, String> {
        self.luned
            .as_ref()
            .map(RuntimeFolder::as_path)
            .ok_or_else(|| NO_LUNED.to_owned())
    }

    fn on_event(&mut self, event: &Event) {
        match event {
            Event::Briefed { number, .. } => {
                if self.brief.as_ref().is_some_and(|(held, _)| held == number) {
                    self.brief = None;
                }
            }
            Event::Heard {
                turn,
                heard: ask::Heard::Ended(_),
                ..
            } => {
                self.asks.remove(turn);
            }
            Event::Drafted {
                number, attempt, ..
            } if self
                .issue_draft
                .as_ref()
                .is_some_and(|(held_number, held_attempt, _)| {
                    held_number == number && held_attempt == attempt
                }) =>
            {
                self.issue_draft = None;
            }
            Event::AckInspected { number, .. }
                if self
                    .ack_inspect
                    .as_ref()
                    .is_some_and(|(held_number, _)| held_number == number) =>
            {
                self.ack_inspect = None;
            }
            Event::ReviewPostInspected { number, .. }
                if self
                    .review_post_inspect
                    .as_ref()
                    .is_some_and(|(held_number, _)| held_number == number) =>
            {
                self.review_post_inspect = None;
            }
            _ => {}
        }
    }

    fn keep_change(&mut self, change: Job) {
        self.changes.retain(|change| !change.is_finished());
        if self.changes.len() == CHANGES_MAX {
            log::say("lune dropped an old change handle to keep its tracked changes bounded");
            self.changes.remove(0);
        }
        assert!(self.changes.len() < CHANGES_MAX);
        self.changes.push(change);
        assert!(self.changes.len() <= CHANGES_MAX);
    }

    fn sent(&mut self) -> Vec<Job> {
        assert!(self.movers.len() <= MOVERS_MAX);
        assert!(self.renamers.len() <= RENAMERS_MAX);
        assert!(self.changes.len() <= CHANGES_MAX);
        let sent: Vec<Job> = self
            .movers
            .drain()
            .chain(self.renamers.drain())
            .chain(self.changes.drain(..))
            .collect();
        assert!(sent.len() <= SENT_CHANGES_MAX);
        sent
    }

    fn perform<W: io::Write>(
        &mut self,
        app: &mut App,
        terminal: &mut W,
        now: Moment,
    ) -> io::Result<()> {
        for _ in 0..EFFECTS_PASSES_MAX {
            let effects = app.take_effects();
            if effects.is_empty() {
                return Ok(());
            }
            for effect in effects {
                self.perform_effect(app, effect, terminal, now)?;
            }
        }
        assert!(
            app.effects.is_empty(),
            "running app effects settles within {EFFECTS_PASSES_MAX} passes"
        );
        Ok(())
    }

    fn perform_effect<W: io::Write>(
        &mut self,
        app: &mut App,
        effect: Effect,
        terminal: &mut W,
        now: Moment,
    ) -> io::Result<()> {
        match effect {
            Effect::WriteTerminal(write) => {
                terminal.write_all(write.as_bytes())?;
                terminal.flush()?;
            }
            Effect::Pull { menu, asking } => {
                let luned = match self.luned() {
                    Ok(luned) => luned,
                    Err(why) => {
                        app.apply_at(
                            Event::Pulled {
                                menu,
                                found: Err(why),
                            },
                            now,
                        );
                        return Ok(());
                    }
                };
                if let Err(busy) = pull::prepare(menu, asking, luned, &self.events) {
                    app.apply_at(
                        Event::Pulled {
                            menu,
                            found: Err(busy.to_string()),
                        },
                        now,
                    );
                }
            }
            Effect::ResolveIssue {
                menu,
                on,
                dir,
                number,
            } => {
                let luned = match self.luned() {
                    Ok(luned) => luned,
                    Err(why) => {
                        app.apply_at(
                            Event::IssueResolved {
                                menu,
                                resolved: Err(why),
                            },
                            now,
                        );
                        return Ok(());
                    }
                };
                if let Err(busy) = pull::resolve_issue(menu, on, dir, number, luned, &self.events) {
                    app.apply_at(
                        Event::IssueResolved {
                            menu,
                            resolved: Err(busy.to_string()),
                        },
                        now,
                    );
                }
            }
            Effect::Prunes { menu, on, dir } => {
                let luned = match self.luned() {
                    Ok(luned) => luned,
                    Err(why) => {
                        app.apply_at(
                            Event::Prunes {
                                menu,
                                plan: Err(why),
                            },
                            now,
                        );
                        return Ok(());
                    }
                };
                if let Err(busy) = prune::plan(menu, on, dir, luned, &self.events) {
                    app.apply_at(
                        Event::Prunes {
                            menu,
                            plan: Err(busy.to_string()),
                        },
                        now,
                    );
                }
            }
            Effect::Prune {
                menu,
                on,
                dir,
                agreed,
            } => {
                let luned = match self.luned() {
                    Ok(luned) => luned,
                    Err(why) => {
                        app.apply_at(
                            Event::Pruned {
                                menu,
                                pruned: Err(Unpruned::Refused(why)),
                            },
                            now,
                        );
                        return Ok(());
                    }
                };
                let here = on == Machine::Local;
                match prune::delete(menu, on, dir, agreed, luned, &self.events) {
                    Ok(deleting) if here => self.keep_change(deleting),
                    Ok(_) => {}
                    Err(busy) => {
                        app.apply_at(
                            Event::Pruned {
                                menu,
                                pruned: Err(Unpruned::Refused(busy.to_string())),
                            },
                            now,
                        );
                    }
                }
            }
            Effect::Rebase {
                menu,
                on,
                dir,
                branch,
            } => {
                let luned = match self.luned() {
                    Ok(luned) => luned,
                    Err(why) => {
                        app.apply_at(
                            Event::Rebased {
                                menu,
                                rebased: Err(Unrebased::Refused(why)),
                            },
                            now,
                        );
                        return Ok(());
                    }
                };
                let here = on == Machine::Local;
                match rebase::start(menu, on, dir, branch, luned, &self.events) {
                    Ok(rebasing) if here => self.keep_change(rebasing),
                    Ok(_) => {}
                    Err(busy) => {
                        app.apply_at(
                            Event::Rebased {
                                menu,
                                rebased: Err(Unrebased::Refused(busy.to_string())),
                            },
                            now,
                        );
                    }
                }
            }
            Effect::FindSkills {
                menu,
                on,
                dir,
                agent,
                ask,
            } => {
                let luned = match self.luned() {
                    Ok(luned) => luned,
                    Err(why) => {
                        app.apply_at(
                            Event::Skills {
                                menu,
                                agent,
                                ask,
                                skills: Err(why),
                            },
                            now,
                        );
                        return Ok(());
                    }
                };
                let said = move |skills| Event::Skills {
                    menu,
                    agent,
                    ask,
                    skills,
                };
                if let Err(busy) = skills::find(&on, &dir, agent, luned, &self.events, said) {
                    app.apply_at(
                        Event::Skills {
                            menu,
                            agent,
                            ask,
                            skills: Err(busy.to_string()),
                        },
                        now,
                    );
                }
            }
            Effect::Printed {
                menu,
                on,
                terminal: key,
                ended,
            } => {
                let luned = match self.luned() {
                    Ok(luned) => luned,
                    Err(why) => {
                        app.apply_at(
                            Event::Printed {
                                menu,
                                printed: Err(why),
                            },
                            now,
                        );
                        return Ok(());
                    }
                };
                if let Err(busy) = printed::read(menu, on, key, ended, luned, &self.events) {
                    app.apply_at(
                        Event::Printed {
                            menu,
                            printed: Err(busy.to_string()),
                        },
                        now,
                    );
                }
            }
            Effect::Checks { menu, on, page } => {
                let luned = match self.luned() {
                    Ok(luned) => luned,
                    Err(why) => {
                        app.apply_at(
                            Event::Checks {
                                menu,
                                checks: Err(why),
                            },
                            now,
                        );
                        return Ok(());
                    }
                };
                if let Err(busy) = checks::fetch(menu, &on, page, luned, &self.events) {
                    app.apply_at(
                        Event::Checks {
                            menu,
                            checks: Err(busy.to_string()),
                        },
                        now,
                    );
                }
            }
            Effect::Brief {
                number,
                brief,
                harness,
            } => {
                if self
                    .brief
                    .as_ref()
                    .is_some_and(|(_, asking)| asking.is_finished())
                {
                    self.brief = None;
                }
                let luned = match self.luned() {
                    Ok(luned) => luned,
                    Err(why) => {
                        app.apply_at(
                            Event::Briefed {
                                number,
                                written: Written::failed(format!("brief: {why}")),
                            },
                            now,
                        );
                        return Ok(());
                    }
                };
                match brief::start(number, brief, harness, luned, &self.events) {
                    Ok(asking) => self.brief = Some((number, asking)),
                    Err(busy) => {
                        app.apply_at(
                            Event::Briefed {
                                number,
                                written: Written::failed(format!("brief: {busy}")),
                            },
                            now,
                        );
                    }
                }
            }
            Effect::CancelBrief(number) => {
                if self.brief.as_ref().is_some_and(|(held, _)| *held == number) {
                    self.brief = None;
                }
            }
            Effect::Ask(pending) => {
                let number = pending.number();
                let turn = pending.turn();
                let luned = match self.luned() {
                    Ok(luned) => luned.to_owned(),
                    Err(why) => {
                        app.apply_at(
                            Event::Heard {
                                number,
                                turn,
                                heard: ask::Heard::Ended(Err(format!("ask: {why}"))),
                            },
                            now,
                        );
                        return Ok(());
                    }
                };
                self.asks.retain(|_, asking| !asking.is_finished());
                match ask::start(pending, &luned, &self.events) {
                    Ok(asking) => {
                        self.asks.retain(|_, asking| !asking.is_finished());
                        let replaced = self.asks.insert(turn, asking);
                        assert!(replaced.is_none(), "each ask turn has a unique id");
                        assert!(
                            self.asks.len() <= jobs::JOBS_MAX,
                            "active asks never exceed job slots"
                        );
                    }
                    Err(busy) => {
                        app.apply_at(
                            Event::Heard {
                                number,
                                turn,
                                heard: ask::Heard::Ended(Err(format!("ask: {busy}"))),
                            },
                            now,
                        );
                    }
                }
            }
            Effect::CancelAsk(turn) => {
                self.asks.remove(&turn);
            }
            Effect::IssueRemotes { number, on, dir } => {
                let luned = match self.luned() {
                    Ok(luned) => luned,
                    Err(why) => {
                        app.apply_at(
                            Event::Remotes {
                                number,
                                remotes: Err(why),
                            },
                            now,
                        );
                        return Ok(());
                    }
                };
                if let Err(busy) = issue::list_remotes(number, on, dir, luned, &self.events) {
                    app.apply_at(
                        Event::Remotes {
                            number,
                            remotes: Err(busy.to_string()),
                        },
                        now,
                    );
                }
            }
            Effect::DraftIssue(drafting) => {
                let luned = match self.luned() {
                    Ok(luned) => luned,
                    Err(why) => {
                        app.apply_at(drafting.into_failed(why), now);
                        return Ok(());
                    }
                };
                let (number, attempt) = (drafting.number(), drafting.attempt());
                match issue::draft(drafting, luned, &self.events) {
                    Ok(asking) => self.issue_draft = Some((number, attempt, asking)),
                    Err((drafting, busy)) => {
                        app.apply_at(drafting.into_failed(busy.to_string()), now);
                    }
                }
            }
            Effect::CancelDraftIssue(number, attempt) => {
                if self
                    .issue_draft
                    .as_ref()
                    .is_some_and(|(held_number, held_attempt, _)| {
                        *held_number == number && *held_attempt == attempt
                    })
                {
                    self.issue_draft = None;
                }
            }
            Effect::FileIssue(prepared) => {
                let luned = match self.luned() {
                    Ok(luned) => luned,
                    Err(why) => {
                        app.apply_at(prepared.into_refused(why), now);
                        return Ok(());
                    }
                };
                match issue::start(prepared, luned, &self.events) {
                    Ok(filing) => self.keep_change(filing),
                    Err((prepared, busy)) => {
                        app.apply_at(prepared.into_refused(busy.to_string()), now);
                    }
                }
            }
            Effect::InspectAck(inspecting) => {
                let luned = match self.luned() {
                    Ok(luned) => luned,
                    Err(why) => {
                        app.apply_at(inspecting.into_failed(why), now);
                        return Ok(());
                    }
                };
                let number = inspecting.number();
                match ack::inspect(inspecting, luned, &self.events) {
                    Ok(asking) => self.ack_inspect = Some((number, asking)),
                    Err((inspecting, busy)) => {
                        app.apply_at(inspecting.into_failed(busy.to_string()), now);
                    }
                }
            }
            Effect::CancelInspectAck(number) => {
                if self
                    .ack_inspect
                    .as_ref()
                    .is_some_and(|(held_number, _)| *held_number == number)
                {
                    self.ack_inspect = None;
                }
            }
            Effect::PostAck(submitting) => {
                let luned = match self.luned() {
                    Ok(luned) => luned,
                    Err(why) => {
                        app.apply_at(submitting.into_refused(why), now);
                        return Ok(());
                    }
                };
                match ack::post(submitting, luned, &self.events) {
                    Ok(posting) => self.keep_change(posting),
                    Err((submitting, busy)) => {
                        app.apply_at(submitting.into_refused(busy.to_string()), now);
                    }
                }
            }
            Effect::InspectReviewPost(inspecting) => {
                let luned = match self.luned() {
                    Ok(luned) => luned,
                    Err(why) => {
                        app.apply_at(inspecting.into_failed(why), now);
                        return Ok(());
                    }
                };
                let number = inspecting.number();
                match review_post::inspect(inspecting, luned, &self.events) {
                    Ok(asking) => self.review_post_inspect = Some((number, asking)),
                    Err((inspecting, busy)) => {
                        app.apply_at(inspecting.into_failed(busy.to_string()), now);
                    }
                }
            }
            Effect::CancelInspectReviewPost(number) => {
                if self
                    .review_post_inspect
                    .as_ref()
                    .is_some_and(|(held_number, _)| *held_number == number)
                {
                    self.review_post_inspect = None;
                }
            }
            Effect::PostReviewComments(submitting) => {
                let luned = match self.luned() {
                    Ok(luned) => luned,
                    Err(why) => {
                        app.apply_at(submitting.into_refused(why), now);
                        return Ok(());
                    }
                };
                match review_post::start(submitting, luned, &self.events) {
                    Ok(posting) => self.keep_change(posting),
                    Err((submitting, busy)) => {
                        app.apply_at(submitting.into_refused(busy.to_string()), now);
                    }
                }
            }
            Effect::UnwatchReview { on, page } => {
                let luned = match self.luned() {
                    Ok(luned) => luned.to_owned(),
                    Err(why) => {
                        app.notice_at(Level::Error, format!("unwatch: {why}"), now);
                        return Ok(());
                    }
                };
                let slot = match jobs::try_slot() {
                    Ok(slot) => slot,
                    Err(busy) => {
                        app.notice_at(Level::Error, format!("unwatch: {busy}"), now);
                        return Ok(());
                    }
                };
                let events = self.events.to_loop();
                self.keep_change(slot.run(move || {
                    let result = caught("unwatching review panicked", || {
                        Luned::at(&luned, &on, reach::ANSWER)?.unwatch_review(&page)
                    });
                    let target = format!("{}#{}", page.repository(), page.number().get());
                    match result {
                        Ok(true) => {
                            let note = Said::new(format!("stopped watching {target}"))
                                .expect("unwatch notice is non-empty");
                            events.deliver(Event::Notice(Level::Info, note));
                        }
                        Ok(false) => {
                            let note = Said::new(format!("{target} was not being watched"))
                                .expect("unwatch notice is non-empty");
                            events.deliver(Event::Notice(Level::Info, note));
                        }
                        Err(why) => {
                            let note = Said::new(format!("unwatch {target}: {why}"))
                                .expect("unwatch error notice is non-empty");
                            events.deliver(Event::Notice(Level::Error, note));
                        }
                    }
                }));
            }
            Effect::Picker { number, ask } => {
                let luned = self.luned.as_ref().map(RuntimeFolder::as_path);
                if let Some(heard) = picker::ask(number, ask, &app.projected, luned, &self.events) {
                    app.apply_at(Event::Picker { number, heard }, now);
                }
            }
            Effect::Work {
                number,
                on,
                project,
            } => self.perform_work(app, number, on, project, now),
            Effect::Diff {
                on,
                worktree,
                revision,
            } => self.perform_diff(app, on, worktree, revision, now),
            Effect::DiffPanel {
                on,
                worktree,
                revision,
            } => self.perform_diff_panel(app, on, worktree, revision, now),
            Effect::SyncReviewFindings {
                generation,
                state_dir,
                target,
                force,
            } => self.perform_sync_review_findings(app, generation, state_dir, target, force),
            Effect::ListPastReviews { token, state_dir } => {
                self.perform_list_past_reviews(app, token, state_dir, now);
            }
            Effect::MutateReview { id, mutation } => {
                self.perform_mutate_review(app, id, mutation, now);
            }
            Effect::WatchDiffPanel(watch) => self.watch_diff_panel(app, watch),
            Effect::Hardware { on } => {
                let luned = match self.luned() {
                    Ok(luned) => luned,
                    Err(why) => {
                        app.apply_at(Event::Hardware { on, used: Err(why) }, now);
                        return Ok(());
                    }
                };
                if let Err(busy) = hardware::fetch(luned, &on, &self.events) {
                    app.apply_at(
                        Event::Hardware {
                            on,
                            used: Err(busy.to_string()),
                        },
                        now,
                    );
                }
            }
            Effect::Builds { on } => {
                let luned = match self.luned() {
                    Ok(luned) => luned,
                    Err(why) => {
                        app.apply_at(Event::Builds { on, said: Err(why) }, now);
                        return Ok(());
                    }
                };
                if let Err(busy) = update::fetch(luned, &on, &self.events) {
                    let said = Err(busy.to_string());
                    app.apply_at(Event::Builds { on, said }, now);
                }
            }
            Effect::Update { on, plan } => {
                let luned = match self.luned() {
                    Ok(luned) => luned,
                    Err(why) => {
                        app.apply_at(Event::Updated { on, said: Err(why) }, now);
                        return Ok(());
                    }
                };
                if let Err(busy) = update::perform(luned, &on, plan, &self.events) {
                    let said = Err(busy.to_string());
                    app.apply_at(Event::Updated { on, said }, now);
                }
            }
            Effect::Revive { on } => self.perform_revive(app, on),
            Effect::SleepView { on, view } => self.perform_sleep_view(app, on, view, now),
            Effect::WakeView { on, view } => self.perform_wake_view(app, on, view, now),
            Effect::Close { on, act, ticket } => self.perform_close(app, on, act, ticket, now),
            Effect::Make(asked) => self.perform_make(app, asked),
            Effect::StartFlow {
                on,
                worktree,
                harness,
                start,
            } => self.perform_start_flow(app, on, worktree, harness, &start, now),
            Effect::StartReviewFix {
                on,
                worktree,
                harness,
                fix,
            } => self.perform_start_review_fix(app, on, worktree, harness, fix, now),
            Effect::ControlFlow {
                on,
                worktree,
                control,
            } => self.perform_control_flow(app, on, worktree, control, now),
            Effect::Move { on, ticket, order } => {
                let luned = match self.luned() {
                    Ok(luned) => luned.to_owned(),
                    Err(why) => {
                        app.sidebar.unsent(ticket, &order, &why, now.system);
                        app.pacing.mark_dirty();
                        return Ok(());
                    }
                };
                if let Err((Move { ticket, order }, refused)) =
                    self.movers
                        .send(&luned, &on, &self.events, Move { ticket, order })
                {
                    app.move_refused(ticket, &order, refused, now.system);
                }
            }
            Effect::Rename { on, rename } => {
                let luned = match self.luned() {
                    Ok(luned) => luned.to_owned(),
                    Err(why) => {
                        let notice = unrenamed(&rename, Unchanged::Refused(why));
                        app.sidebar.notify(Level::Error, notice);
                        app.pacing.mark_dirty();
                        return Ok(());
                    }
                };
                if let Err((rename, refused)) =
                    self.renamers.send(&luned, &on, &self.events, rename)
                {
                    app.rename_refused(&rename, refused);
                }
            }
            Effect::RetireRemotes(configured) => {
                if self.movers.has_remote() || self.renamers.has_remote() {
                    self.movers.retain_remotes(&configured);
                    self.renamers.retain_remotes(&configured);
                }
            }
            Effect::Ssh(destination) => match machines::add(&destination) {
                Ok(Added::Named) => {}
                Ok(Added::Already) => {
                    let named = format!("ssh: lune's hosts file names {destination} already");
                    app.notice_at(Level::Info, named, now);
                }
                Err(why) => {
                    app.notice_at(Level::Error, format!("ssh: {why}"), now);
                }
            },
            Effect::Forget(destination) => match machines::forget(&destination) {
                Ok(_) => {
                    let machine = Machine::Remote(destination);
                    self.movers.retire(&machine);
                    self.renamers.retire(&machine);
                }
                Err(why) => {
                    app.notice_at(Level::Error, format!("forget {destination}: {why}"), now);
                }
            },
            Effect::BrowseLink(link) => {
                if let Err(why) = self.browser.open(&link, &self.events, now.steady) {
                    app.notice_at(Level::Error, why, now);
                }
            }
            Effect::BrowseUrl(url) => {
                if let Err(why) = self.browser.open_forward(&url, &self.events, now.steady) {
                    app.notice_at(Level::Error, why, now);
                }
            }
            Effect::FetchPorts { on, token } => {
                let luned = match self.luned() {
                    Ok(luned) => luned,
                    Err(why) => {
                        app.apply_at(
                            Event::ListeningPorts {
                                on,
                                token,
                                ports: Err(why),
                            },
                            now,
                        );
                        return Ok(());
                    }
                };
                if let Err(busy) = forwards::fetch_ports(luned, on.clone(), token, &self.events) {
                    app.apply_at(
                        Event::ListeningPorts {
                            on,
                            token,
                            ports: Err(busy.to_string()),
                        },
                        now,
                    );
                }
            }
            Effect::OpenForward { spec, then } => {
                let luned = match self.luned() {
                    Ok(luned) => luned,
                    Err(why) => {
                        app.apply_at(
                            Event::ForwardOpened {
                                opened: Err(why),
                                then,
                            },
                            now,
                        );
                        return Ok(());
                    }
                };
                if let Err(busy) = forwards::open_forward(luned, spec, then.clone(), &self.events) {
                    app.apply_at(
                        Event::ForwardOpened {
                            opened: Err(busy.to_string()),
                            then,
                        },
                        now,
                    );
                }
            }
            Effect::CloseForward { destination, id } => {
                let luned = match self.luned() {
                    Ok(luned) => luned,
                    Err(why) => {
                        app.apply_at(
                            Event::ForwardClosed {
                                destination,
                                closed: Err(why),
                            },
                            now,
                        );
                        return Ok(());
                    }
                };
                if let Err(busy) = forwards::close_forward(luned, &destination, id, &self.events) {
                    app.apply_at(
                        Event::ForwardClosed {
                            destination,
                            closed: Err(busy.to_string()),
                        },
                        now,
                    );
                }
            }
            Effect::KeepWidth => {
                if let Err(why) = app.width.keep() {
                    app.notice_at(
                        Level::Warn,
                        format!("the sidebar's width stays in this lune: {why}"),
                        now,
                    );
                }
            }
            Effect::KeepSection => {
                let showing = app.sidebar.showing();
                if let Err(why) = app.section.keep(showing) {
                    app.notice_at(
                        Level::Warn,
                        format!("the sidebar's section stays in this lune: {why}"),
                        now,
                    );
                }
            }
            Effect::ListReviews(state_dir) => match jobs::try_slot() {
                Ok(slot) => {
                    let events = self.events.to_loop();
                    slot.run(move || {
                        let listed = caught(REVIEWS_PANICKED, || {
                            luned::flows::review_store::list_reviews(&state_dir)
                        });
                        events.deliver(Event::Reviews(listed));
                    });
                }
                Err(busy) => app.apply_at(Event::Reviews(Err(busy.to_string())), now),
            },
            Effect::RaiseWindow(title) => {
                desktop::raise(title.as_deref());
            }
            Effect::TalkSpeaks(root) => {
                let (level, said) = talk_speaks(&talk::Folder::at(root));
                app.notice_at(level, said, now);
            }
            Effect::TalkHandsFree { root, free } => {
                let folder = talk::Folder::at(root);
                let freed = match free {
                    Some(free) => folder.free_hands(free).map(|()| free),
                    None => folder.free_hands_otherwise(),
                };
                app.hands_free_turned(&folder, freed, now);
            }
            Effect::TalkSend { key, said } => {
                let sent = self
                    .luned()
                    .map(Path::to_path_buf)
                    .and_then(|folder| talk_send(folder, key, said, &self.events));
                if let Err(why) = sent {
                    app.apply_at(Event::TalkSent(Err(why)), now);
                }
            }
            Effect::ReadAlert(due) => {
                let luned = self.luned.as_ref().map(RuntimeFolder::as_path);
                if let Some(read) = alerts::read(due, luned, &self.events) {
                    app.apply_at(Event::Alerted(read), now);
                }
            }
        }
        Ok(())
    }

    fn perform_work(
        &self,
        app: &mut App,
        number: HomeId,
        on: Machine,
        project: ProjectId,
        now: Moment,
    ) {
        let luned = match self.luned() {
            Ok(luned) => luned.to_owned(),
            Err(why) => {
                app.apply_at(
                    Event::Work {
                        number,
                        listed: Err(why),
                    },
                    now,
                );
                return;
            }
        };
        let slot = match jobs::try_slot() {
            Ok(slot) => slot,
            Err(busy) => {
                app.apply_at(
                    Event::Work {
                        number,
                        listed: Err(busy.to_string()),
                    },
                    now,
                );
                return;
            }
        };
        let events = self.events.to_loop();
        slot.run(move || {
            let listed = caught(WORK_PANICKED, || worktrees::work(&luned, &on, project));
            events.deliver(Event::Work { number, listed });
        });
    }

    fn perform_diff(
        &self,
        app: &mut App,
        on: Machine,
        worktree: WorktreeId,
        revision: NonZeroU64,
        now: Moment,
    ) {
        let luned = match self.luned() {
            Ok(luned) => luned.to_owned(),
            Err(why) => {
                app.diff_refused(on, worktree, revision, why, now);
                return;
            }
        };
        let slot = match jobs::try_slot() {
            Ok(slot) => slot,
            Err(busy) => {
                app.diff_refused(on, worktree, revision, busy.to_string(), now);
                return;
            }
        };
        let events = self.events.to_loop();
        slot.run(move || {
            let loaded = caught(DIFF_PANICKED, || {
                worktrees::read_diff(&luned, &on, worktree)
            });
            events.deliver(Event::DiffLoaded {
                on,
                worktree,
                revision,
                loaded,
            });
        });
    }

    fn perform_diff_panel(
        &self,
        app: &mut App,
        on: Machine,
        worktree: WorktreeId,
        revision: NonZeroU64,
        now: Moment,
    ) {
        let luned = match self.luned() {
            Ok(luned) => luned.to_owned(),
            Err(why) => {
                app.diff_panel_refused(on, worktree, revision, why, now);
                return;
            }
        };
        let slot = match jobs::try_slot() {
            Ok(slot) => slot,
            Err(busy) => {
                app.diff_panel_refused(on, worktree, revision, busy.to_string(), now);
                return;
            }
        };
        let events = self.events.to_loop();
        slot.run(move || {
            let loaded = caught(DIFF_PANICKED, || {
                worktrees::read_diff(&luned, &on, worktree)
            });
            events.deliver(Event::DiffPanelLoaded {
                on,
                worktree,
                revision,
                loaded,
            });
        });
    }

    fn perform_sync_review_findings(
        &self,
        app: &mut App,
        generation: NonZeroU64,
        state_dir: PathBuf,
        target: ReviewSyncTarget,
        force: bool,
    ) {
        let Ok(slot) = jobs::try_slot() else {
            app.review_sync_busy(generation);
            return;
        };
        let events = self.events.to_loop();
        slot.run(move || {
            let (review, findings) = run_review_findings_sync(&state_dir, &target);
            events.deliver(Event::ReviewFindingsSynced {
                generation,
                target: Box::new(target),
                force,
                review: review.map(Box::new),
                findings: findings.map(Box::new),
            });
        });
    }

    fn perform_list_past_reviews(
        &self,
        app: &mut App,
        token: NonZeroU64,
        state_dir: PathBuf,
        now: Moment,
    ) {
        let slot = match jobs::try_slot() {
            Ok(slot) => slot,
            Err(busy) => {
                app.apply_at(
                    Event::PastReviewsListed {
                        token,
                        listed: Err(busy.to_string()),
                    },
                    now,
                );
                return;
            }
        };
        let events = self.events.to_loop();
        slot.run(move || {
            let listed = luned::flows::review_store::list_reviews(&state_dir);
            events.deliver(Event::PastReviewsListed { token, listed });
        });
    }

    fn perform_mutate_review(
        &self,
        app: &mut App,
        id: NonZeroU64,
        mutation: Box<ReviewMutation>,
        now: Moment,
    ) {
        let slot = match jobs::try_slot() {
            Ok(slot) => slot,
            Err(busy) => {
                app.apply_at(
                    Event::ReviewMutated {
                        id,
                        dir: mutation.dir,
                        result: Err(busy.to_string()),
                    },
                    now,
                );
                return;
            }
        };
        let events = self.events.to_loop();
        slot.run(move || {
            let dir = mutation.dir.clone();
            let result = execute_review_mutation(&mutation);
            events.deliver(Event::ReviewMutated { id, dir, result });
        });
    }

    fn watch_diff_panel(&mut self, app: &mut App, watch: PanelWatch) {
        self.diff_panel_watch = None;
        let PanelWatch::Watch {
            directory,
            worktree,
        } = watch
        else {
            return;
        };
        match WorktreeWatch::start(&directory, worktree, self.events.to_loop()) {
            Ok(handle) => self.diff_panel_watch = Some(handle),
            Err(error) => {
                log::say(&error);
                app.diff_panel_unwatched(&directory, worktree);
            }
        }
    }

    fn perform_revive(&mut self, app: &mut App, on: Machine) {
        assert_eq!(
            app.reviving,
            Reviving::Busy,
            "revive effect runs only while revive is in flight"
        );
        let luned = match self.luned() {
            Ok(luned) => luned.to_owned(),
            Err(why) => {
                app.revive_refused(why);
                return;
            }
        };
        let slot = match jobs::try_slot() {
            Ok(slot) => slot,
            Err(busy) => {
                app.revive_refused(busy.to_string());
                return;
            }
        };
        let events = self.events.to_loop();
        self.keep_change(slot.run(move || {
            let revived = doubted(REVIVE_PANICKED, || worktrees::revive_view(&luned, &on));
            events.deliver(Event::Revived { on, revived });
        }));
    }

    fn perform_close(&mut self, app: &mut App, on: Machine, act: Act, ticket: u64, now: Moment) {
        let luned = match self.luned() {
            Ok(luned) => luned.to_owned(),
            Err(why) => {
                app.apply_at(
                    Event::Unclosed {
                        on,
                        act,
                        ticket,
                        unchanged: Unchanged::Refused(why),
                    },
                    now,
                );
                return;
            }
        };
        let slot = match jobs::try_slot() {
            Ok(slot) => slot,
            Err(busy) => {
                app.apply_at(
                    Event::Unclosed {
                        on,
                        act,
                        ticket,
                        unchanged: Unchanged::Refused(busy.to_string()),
                    },
                    now,
                );
                return;
            }
        };
        let events = self.events.to_loop();
        self.keep_change(slot.run(move || {
            let asked = || match &act {
                Act::View(view) => worktrees::closed_view(&luned, &on, view.key()),
                Act::NonTerminal(view) => worktrees::closed_non_terminal(&luned, &on, *view),
                Act::Worktree { worktree, seen, .. } => {
                    worktrees::closed(&luned, &on, *worktree, seen)
                }
                Act::Project {
                    project,
                    worktrees,
                    seen,
                    ..
                } => worktrees::closed_project(&luned, &on, *project, worktrees, seen),
            };
            if let Err(unchanged) = doubted(CLOSE_PANICKED, asked) {
                events.deliver(Event::Unclosed {
                    on,
                    act,
                    ticket,
                    unchanged,
                });
            }
        }));
    }

    fn perform_make(&mut self, app: &mut App, asked: MakeWorktree) {
        assert_eq!(
            app.naming,
            Naming::Busy,
            "make effect runs only while naming is in flight"
        );
        let luned = match self.luned() {
            Ok(luned) => luned.to_owned(),
            Err(why) => {
                app.make_refused(asked.menu(), why);
                return;
            }
        };
        let slot = match jobs::try_slot() {
            Ok(slot) => slot,
            Err(busy) => {
                app.make_refused(asked.menu(), busy.to_string());
                return;
            }
        };
        let events = self.events.to_loop();
        self.keep_change(slot.run(move || {
            let made = match asked {
                MakeWorktree::Branch {
                    on,
                    project,
                    branch,
                } => {
                    let said = |unchanged| worktrees::said_unmade(unchanged, "worktree");
                    let made = unmade_caught(MAKE_PANICKED, said, || {
                        worktrees::branched(&luned, &on, project, &branch).map(Landing::Worktree)
                    });
                    Made::Worktree { on, made }
                }
                MakeWorktree::Add {
                    on,
                    project,
                    folder,
                } => {
                    let said = |unchanged| worktrees::said_unmade(unchanged, "worktree");
                    let made = unmade_caught(MAKE_PANICKED, said, || {
                        worktrees::add_worktree(&luned, &on, (project, folder.as_str()))
                            .map(Landing::Worktree)
                    });
                    Made::Worktree { on, made }
                }
                MakeWorktree::At { on, folder } => {
                    let said = |unchanged| worktrees::said_unmade(unchanged, "worktree");
                    let made = unmade_caught(MAKE_PANICKED, said, || {
                        worktrees::made_at(&luned, &on, &folder)
                    });
                    Made::Worktree { on, made }
                }
                MakeWorktree::BranchedAt { on, folder, branch } => {
                    let said = |unchanged| worktrees::said_unmade(unchanged, "worktree");
                    let made = unmade_caught(MAKE_PANICKED, said, || {
                        worktrees::branched_at(&luned, &on, &folder, &branch).map(Landing::Worktree)
                    });
                    Made::Worktree { on, made }
                }
                MakeWorktree::Clone { on, repository } => {
                    let said = |unchanged| worktrees::said_unmade(unchanged, "worktree");
                    let made = unmade_caught(MAKE_PANICKED, said, || {
                        worktrees::cloned(&luned, &on, &repository)
                    });
                    Made::Worktree { on, made }
                }
                MakeWorktree::Talk {
                    asked,
                    folder,
                    held,
                    at,
                } => {
                    let said = |unchanged| worktrees::said_unmade(unchanged, "Talk view");
                    let made = unmade_caught(MAKE_PANICKED, said, || {
                        talk::opened(&luned, &folder, asked, held.as_ref(), at)
                    });
                    Made::Worktree {
                        on: Machine::Local,
                        made,
                    }
                }
                MakeWorktree::Pulled {
                    menu,
                    on,
                    cwd,
                    name,
                    agent,
                } => {
                    let said = |unchanged| worktrees::said_unopened(unchanged, &cwd, &name);
                    let made = unmade_caught(PULL_PANICKED, said, || {
                        let pulled = worktrees::pulled(&luned, &on, &cwd, &name, agent.as_ref())?;
                        Ok(Pulled { on, pulled })
                    });
                    Made::Pulled { menu, made }
                }
                MakeWorktree::AndStartFlow {
                    menu,
                    on,
                    cwd,
                    name,
                    harness,
                    start,
                } => {
                    let said = |unchanged| worktrees::said_unopened(unchanged, &cwd, &name);
                    let made = unmade_caught(PULL_PANICKED, said, || {
                        let pulled = worktrees::pulled(&luned, &on, &cwd, &name, None)?;
                        let worktree = match &pulled {
                            worktrees::Pulled::Went(worktree)
                            | worktrees::Pulled::Opened { worktree, .. }
                            | worktrees::Pulled::Unopened { worktree, .. } => *worktree,
                        };
                        let started = Luned::at(&luned, &on, reach::ANSWER)
                            .and_then(|mut client| start.send(&mut client, worktree, harness));
                        if let Err(why) = started {
                            let notice = Said::new(format!(
                                "flow: {name} was made, but no flow started: {why}"
                            ))
                            .expect("a flow start failure says why");
                            events.deliver(Event::Notice(Level::Error, notice));
                        }
                        Ok(Pulled { on, pulled })
                    });
                    Made::Pulled { menu, made }
                }
            };
            events.deliver(Event::Named(made));
        }));
    }

    fn perform_start_flow(
        &mut self,
        app: &mut App,
        on: Machine,
        worktree: WorktreeId,
        harness: FlowHarness,
        start: &FlowStart,
        now: Moment,
    ) {
        let luned = match self.luned() {
            Ok(luned) => luned.to_owned(),
            Err(why) => {
                app.notice_at(Level::Error, format!("flow: {why}"), now);
                return;
            }
        };
        let slot = match jobs::try_slot() {
            Ok(slot) => slot,
            Err(busy) => {
                app.notice_at(Level::Error, format!("flow: {busy}"), now);
                return;
            }
        };
        let events = self.events.to_loop();
        let start = start.clone();
        self.keep_change(slot.run(move || {
            let result = caught(FLOW_PANICKED, || {
                let mut client = Luned::at(&luned, &on, reach::ANSWER)?;
                start.send(&mut client, worktree, harness)
            });
            match result {
                Err(why) => {
                    let note = Said::new(format!("flow: {why}")).expect("a flow failure says why");
                    events.deliver(Event::Notice(Level::Error, note));
                }
                Ok(Some(flow)) => {
                    if let Some(note) = queued_note(&flow) {
                        events.deliver(Event::Notice(Level::Info, note));
                    }
                }
                Ok(None) => {}
            }
        }));
    }

    fn perform_start_review_fix(
        &mut self,
        app: &mut App,
        on: Machine,
        worktree: WorktreeId,
        harness: FlowHarness,
        fix: lune_domain::flows::ReviewFixContext,
        now: Moment,
    ) {
        let luned = match self.luned() {
            Ok(luned) => luned.to_owned(),
            Err(why) => {
                app.notice_at(Level::Error, format!("fix: {why}"), now);
                return;
            }
        };
        let slot = match jobs::try_slot() {
            Ok(slot) => slot,
            Err(busy) => {
                app.notice_at(Level::Error, format!("fix: {busy}"), now);
                return;
            }
        };
        let events = self.events.to_loop();
        let count = fix.finding_ids().len();
        self.keep_change(slot.run(move || {
            let result = caught(FLOW_PANICKED, || {
                let mut client = Luned::at(&luned, &on, reach::ANSWER)?;
                let request = lune_domain::flows::start_review_fix_request(worktree, harness, &fix);
                client.start_review_fix_flow(request)
            });
            match result {
                Ok(_) => {
                    let note = Said::new(format!(
                        "fix started for {count} finding(s) on {}",
                        harness.program()
                    ))
                    .expect("a fix start notice says what");
                    events.deliver(Event::Notice(Level::Info, note));
                }
                Err(why) => {
                    let note = Said::new(format!("fix: {why}")).expect("a fix failure says why");
                    events.deliver(Event::Notice(Level::Error, note));
                }
            }
        }));
    }

    fn perform_control_flow(
        &mut self,
        app: &mut App,
        on: Machine,
        worktree: WorktreeId,
        control: FlowControl,
        now: Moment,
    ) {
        let luned = match self.luned() {
            Ok(luned) => luned.to_owned(),
            Err(why) => {
                app.notice_at(Level::Error, format!("flow: {why}"), now);
                return;
            }
        };
        let slot = match jobs::try_slot() {
            Ok(slot) => slot,
            Err(busy) => {
                app.notice_at(Level::Error, format!("flow: {busy}"), now);
                return;
            }
        };
        let events = self.events.to_loop();
        let api_control = control.to_api();
        self.keep_change(slot.run(move || {
            let result = caught(FLOW_PANICKED, || {
                Luned::at(&luned, &on, reach::ANSWER)?.control_flow(worktree, api_control)
            });
            match result {
                Ok(Some(summary)) if control == FlowControl::TakeOver => {
                    match take_over_notice(&summary) {
                        Ok(note) => {
                            let note = Said::new(note).expect("a take-over notice says what");
                            events.deliver(Event::Notice(Level::Info, note));
                        }
                        Err(why) => {
                            let note =
                                Said::new(format!("flow: {why}")).expect("a flow failure says why");
                            events.deliver(Event::Notice(Level::Error, note));
                        }
                    }
                }
                Ok(None) if control == FlowControl::TakeOver => {
                    let note = Said::new("flow: take over returned no flow".to_owned())
                        .expect("a take-over failure says why");
                    events.deliver(Event::Notice(Level::Error, note));
                }
                Ok(_) => {}
                Err(why) => {
                    let note = Said::new(format!("flow: {why}")).expect("a flow failure says why");
                    events.deliver(Event::Notice(Level::Error, note));
                }
            }
        }));
    }

    fn perform_sleep_view(&mut self, app: &mut App, on: Machine, view: ViewId, now: Moment) {
        let luned = match self.luned() {
            Ok(luned) => luned.to_owned(),
            Err(why) => {
                app.notice_at(Level::Error, format!("sleep: {why}"), now);
                return;
            }
        };
        let slot = match jobs::try_slot() {
            Ok(slot) => slot,
            Err(busy) => {
                app.notice_at(Level::Error, format!("sleep: {busy}"), now);
                return;
            }
        };
        let events = self.events.to_loop();
        self.keep_change(slot.run(move || {
            let result = doubted(SLEEP_PANICKED, || worktrees::sleep_view(&luned, &on, view));
            if let Err(unchanged) = result {
                let note = Said::new(format!(
                    "sleep: {}",
                    unchanged.said("could not sleep view", "the view may be sleeping")
                ))
                .expect("a sleep failure says why");
                events.deliver(Event::Notice(Level::Error, note));
            }
        }));
    }

    fn perform_wake_view(&mut self, app: &mut App, on: Machine, view: ViewId, now: Moment) {
        let luned = match self.luned() {
            Ok(luned) => luned.to_owned(),
            Err(why) => {
                app.notice_at(Level::Error, format!("wake: {why}"), now);
                return;
            }
        };
        let slot = match jobs::try_slot() {
            Ok(slot) => slot,
            Err(busy) => {
                app.notice_at(Level::Error, format!("wake: {busy}"), now);
                return;
            }
        };
        let events = self.events.to_loop();
        self.keep_change(slot.run(move || {
            let result = doubted(WAKE_PANICKED, || worktrees::wake_view(&luned, &on, view));
            if let Err(unchanged) = result {
                let note = Said::new(format!(
                    "wake: {}",
                    unchanged.said("could not wake view", "the view may be waking")
                ))
                .expect("a wake failure says why");
                events.deliver(Event::Notice(Level::Error, note));
            }
        }));
    }
}

impl App {
    #[must_use]
    pub fn new(columns: u16, rows: u16) -> App {
        let (events, _inbox) = events();
        let desktop = Desktop::unserved(&events);
        App::from_parts(Parts {
            width: Width::default(),
            folds: Folds::default(),
            news: News::default(),
            agent: Kept::default(),
            luned: None,
            state_folder: None,
            dir: PathBuf::from("/"),
            columns,
            rows,
            runs_in: None,
            colours: Colours::default(),
            releases: false,
            graphics: Graphics::Plain,
            desktop,
            events,
            now: Moment::now(),
        })
    }

    #[must_use]
    pub fn open(launch: Launch, state_folder: &Path) -> (App, Inbox) {
        let Launch {
            folder,
            dir,
            columns,
            rows,
        } = launch;
        let news = match &folder {
            Ok(runtime) => News::within(runtime),
            Err(why) => News::unshared(why.clone()),
        };
        let (events, inbox) = events();
        let desktop = Desktop::unserved(&events);
        let state_folder = state::Folder::at(state_folder.to_owned());
        let (width, width_unread) = Width::kept(&state_folder);
        let folds = Folds::shared(&state_folder);
        let (agent, agent_unread) = Kept::shared(&state_folder);
        let (luned, lost) = match folder {
            Ok(folder) => match RuntimeFolder::new(folder) {
                Some(folder) => (Some(folder), None),
                None => (None, Some(NO_LUNED.to_owned())),
            },
            Err(why) => (None, Some(String::from(why))),
        };
        let mut app = App::from_parts(Parts {
            width,
            folds,
            news,
            agent,
            luned,
            state_folder: Some(state_folder),
            dir,
            columns,
            rows,
            runs_in: None,
            colours: Colours::default(),
            releases: false,
            graphics: Graphics::Plain,
            desktop,
            events,
            now: Moment::now(),
        });
        app.notify_startup_issues(agent_unread, width_unread, lost);
        (app, Inbox::new(inbox))
    }

    fn notify_startup_issues(
        &mut self,
        agent_unread: Option<String>,
        width_unread: Option<String>,
        lost: Option<String>,
    ) {
        if let Some(why) = agent_unread {
            self.sidebar.notify(
                Level::Warn,
                format!("the menu starts agents in claude: {why}"),
            );
        }
        if let Some(why) = width_unread {
            self.sidebar.notify(
                Level::Warn,
                format!("the sidebar opens {} wide: {why}", sidebar::COLUMNS),
            );
        }
        if let Some(why) = lost {
            let _ = self.sidebar.lost(why);
        }
    }

    fn from_parts(parts: Parts) -> App {
        let Parts {
            width,
            folds,
            news,
            agent,
            luned,
            state_folder,
            dir,
            columns,
            rows,
            runs_in,
            colours,
            releases,
            graphics,
            desktop,
            events,
            now,
        } = parts;
        let frame = Rect::new(0, 0, columns, rows);
        let initial_areas = areas(frame, width.columns());
        let mut sidebar = Sidebar::new(
            folds,
            news,
            agent,
            machines::local_name(),
            initial_areas.0,
            now,
        );
        let (section, section_unread) = state_folder.as_ref().map_or_else(
            || (sections::Kept::default(), None),
            sections::Kept::of_state,
        );
        sidebar.show_section(section.showing(), now.system);
        if let Some(why) = section_unread {
            sidebar.notify(Level::Warn, format!("the sidebar opens on Work: {why}"));
        }
        let pane = Pane::sidebar_only();
        let over: Option<Over> = None;
        sidebar.focus(pane.keys(over.as_ref(), PanelOverlay::None), now.system);
        let reported = Reported::Unfocused;
        let focused = true;
        App {
            pane,
            window_move: WindowMove::Idle,
            locked: LockedViews::default(),
            homes: home::Homes::default(),
            shown_number_dropped: 0,
            runs_in,
            projected: Projected::default(),
            projected_revision: 0,
            tabs_synced: None,
            luned,
            configured_remotes: HashSet::new(),
            active_forwards: Vec::new(),
            sidebar,
            frame,
            width,
            held: Held::Nothing,
            last_press: LastPress::Elsewhere,
            over,
            log: None,
            diff_panel: None,
            diff_panel_revision: None,
            reported,
            focused,
            burst: None,
            settling: Settling::default(),
            drawn: Drawn::Nothing,
            drawn_aloud: Spots::default(),
            drawn_bar_links: Spots::default(),
            heard_subscriptions: subscriptions::Heard::default(),
            hardware: hardware::Poll::default(),
            updates: update::Updates::default(),
            restart: None,
            mux_when_idle: None,
            work: dashboard::Work::default(),
            here_name: machines::local_name(),
            pointer: None,
            clip_pending: None,
            cursor: None,
            title: None,
            pacing: Pacing::default(),
            colours,
            appearance: moonlight::Appearance::default(),
            briefs: None,
            asks: None,
            ask_turns: None,
            issues: None,
            filing_followups: HashMap::new(),
            acks: None,
            posting_acks: HashMap::new(),
            review_posts: None,
            unfiled: issue::Kept::default(),
            pickers: 0,
            inputs: 0,
            dictations: None,
            image: images::Going::default(),
            repeats: dictation::Repeats::of(dictation::KEY),
            aloud_repeats: dictation::Repeats::of(aloud::KEY),
            left_insert: None,
            aloud: voiced::VOICE
                .ok()
                .map(|voiced| Aloud::new(voiced, events.clone())),
            copies: Copies::default(),
            speech: None,
            fetching: None,
            hands_free: HandsFree::default(),
            releases,
            diff: DiffFetch::new(),
            ribbons: Ribbons::new(graphics.supported()),
            events,
            state_folder,
            section,
            reviews_listing: ReviewsListing::default(),
            dir,
            gave_up: None,
            naming: Naming::Idle,
            reviving: Reviving::Idle,
            alerts: Alerts::new(focused),
            desktop,
            flow_states: None,
            watched_review_ready: None,
            last_reviewed_worktree: None,
            pending_findings_select: None,
            pending_diff_jump: None,
            pending_pinned_review: None,
            review_sync: ReviewSyncState::new(),
            past_reviews_token: None,
            review_mutations: ReviewMutationQueues::default(),
            quit_asked: false,
            unheard_goes: None,
            last_moment: now,
            effects: Effects::default(),
        }
    }

    fn opened(
        launch: Launch,
        state_folder: &state::Folder,
        arriving: Arriving,
        events: Events,
    ) -> (App, Runner) {
        let Launch {
            folder,
            dir,
            columns,
            rows,
        } = launch;
        let Arriving {
            start,
            runs_in,
            news,
            unkept,
            colours,
            theme,
            releases,
            graphics,
            desktop,
        } = arriving;
        let (width, width_unread) = Width::kept(state_folder);
        let folds = Folds::shared(state_folder);
        let folds_dirs = folds.dirs();
        let folds_watched = (!folds_dirs.is_empty())
            .then(|| folds::watch(&folds_dirs, events.to_loop()))
            .transpose();
        let news_watched = news::watch(&news, events.to_loop());
        let (agent, agent_unread) = Kept::shared(state_folder);
        let agent_watched = agent
            .file()
            .map(|file| agents::watch(file, events.to_loop()))
            .transpose();
        let now = Moment::now();
        let (luned, lost) = match folder {
            Ok(folder) => match RuntimeFolder::new(folder) {
                Some(folder) => (Some(folder), None),
                None => (None, Some(NO_LUNED.to_owned())),
            },
            Err(why) => (None, Some(String::from(why))),
        };
        let mut app = App::from_parts(Parts {
            width,
            folds,
            news,
            agent,
            luned: luned.clone(),
            state_folder: Some(state_folder.clone()),
            dir,
            columns,
            rows,
            runs_in,
            colours,
            releases,
            graphics,
            desktop,
            events: events.clone(),
            now,
        });
        if let Some(why) = unkept {
            app.sidebar.notify(
                Level::Warn,
                format!("what goes wrong is kept in no log: {why}"),
            );
        }
        app.appearance = moonlight::Appearance::of_env(theme.chosen());
        if let Some(why) = theme.warning() {
            app.sidebar.notify(Level::Warn, why.to_owned());
        }
        let mut watching = Vec::new();
        match folds_watched {
            Ok(watcher) => watching.extend(watcher),
            Err(error) => {
                let why = format!("folds made elsewhere show from lune's next start: {error}");
                app.sidebar.notify(Level::Warn, why);
            }
        }
        match news_watched {
            Ok(watcher) => watching.push(watcher),
            Err(error) => {
                app.sidebar.notify(
                    Level::Warn,
                    format!("dots of other lunes show from lune's next start: {error}"),
                );
            }
        }
        match agent_watched {
            Ok(watcher) => watching.extend(watcher),
            Err(error) => {
                let why =
                    format!("a harness picked elsewhere holds from lune's next start: {error}");
                app.sidebar.notify(Level::Warn, why);
            }
        }
        app.notify_startup_issues(agent_unread, width_unread, lost);
        match start {
            Some(Arrival::Worktree(start)) => {
                app.go_worktree(&Machine::Local, start, None, now.system);
                app.give(SplitSide::Session(ViewMode::Insert), None, now.system);
            }
            Some(Arrival::Home(root)) => {
                app.go_home(&Machine::Local, root, now.system);
                app.give(SplitSide::Session(ViewMode::Insert), None, now.system);
            }
            None => {}
        }
        let watch = luned.as_ref().map(|folder| {
            crate::watch::start(
                folder.as_path().to_owned(),
                events.to_loop(),
                luned::LocalWatch::Window,
            )
        });
        let runtime = Runner::new(luned, events, watch, watching);
        (app, runtime)
    }

    fn next_brief(&mut self) -> BriefId {
        let id = BriefId::next(self.briefs);
        self.briefs = Some(id);
        id
    }

    fn next_ask(&mut self) -> AskId {
        let id = AskId::next(self.asks);
        self.asks = Some(id);
        id
    }

    fn next_issue(&mut self) -> IssueId {
        let id = IssueId::next(self.issues);
        self.issues = Some(id);
        id
    }

    fn next_ack(&mut self) -> AckId {
        let id = AckId::next(self.acks);
        self.acks = Some(id);
        id
    }

    fn next_review_post(&mut self) -> ReviewPostId {
        let id = ReviewPostId::next(self.review_posts);
        self.review_posts = Some(id);
        id
    }

    fn queue_effect(&mut self, effect: Effect) {
        if let Err(refused) = self.effects.try_push(effect) {
            log::say("lune refused an effect because pending effects are at EFFECTS_MAX");
            self.refuse_effect(refused, EFFECTS_QUEUE_FULL.to_owned(), self.last_moment);
        }
    }

    fn diff_refused(
        &mut self,
        on: Machine,
        worktree: WorktreeId,
        revision: NonZeroU64,
        why: String,
        now: Moment,
    ) {
        if let FetchFlight::InFlight {
            revision: inflight_rev,
            refetch,
            ..
        } = &mut self.diff.flight
            && *inflight_rev == revision
        {
            *refetch = false;
        }
        self.apply_at(
            Event::DiffLoaded {
                on,
                worktree,
                revision,
                loaded: Err(why),
            },
            now,
        );
    }

    fn diff_panel_refused(
        &mut self,
        on: Machine,
        worktree: WorktreeId,
        revision: NonZeroU64,
        why: String,
        now: Moment,
    ) {
        if let Some(open) = &mut self.diff_panel
            && let PanelFlight::InFlight {
                revision: inflight_revision,
                refetch,
            } = &mut open.flight
            && *inflight_revision == revision
        {
            *refetch = false;
        }
        self.apply_at(
            Event::DiffPanelLoaded {
                on,
                worktree,
                revision,
                loaded: Err(why),
            },
            now,
        );
    }

    fn diff_panel_unwatched(&mut self, directory: &projects::Dir, worktree: WorktreeId) {
        if let Some(open) = &mut self.diff_panel
            && open.worktree == worktree
            && let PanelSource::Local { watched } = &mut open.source
            && watched.as_ref() == Some(directory)
        {
            *watched = None;
        }
    }

    fn retire_unconfigured_remote(&mut self, on: &Machine) {
        if let Machine::Remote(destination) = on
            && !self.configured_remotes.contains(destination)
        {
            self.effects.retire_remotes = Some(self.configured_remotes.clone());
        }
    }

    fn refuse_effect(&mut self, effect: Effect, why: String, now: Moment) {
        match effect {
            Effect::WriteTerminal(_) | Effect::RaiseWindow(_) => {
                log::say(&format!("lune dropped a queued effect: {why}"));
            }
            Effect::ReadAlert(due) => {
                self.apply_at(Event::Alerted(alerts::unread(&due, &why)), now);
            }
            Effect::Pull { menu, .. } => self.apply_at(
                Event::Pulled {
                    menu,
                    found: Err(why),
                },
                now,
            ),
            Effect::ResolveIssue { menu, .. } => self.apply_at(
                Event::IssueResolved {
                    menu,
                    resolved: Err(why),
                },
                now,
            ),
            Effect::Prunes { menu, .. } => self.apply_at(
                Event::Prunes {
                    menu,
                    plan: Err(why),
                },
                now,
            ),
            Effect::Prune { menu, .. } => self.apply_at(
                Event::Pruned {
                    menu,
                    pruned: Err(Unpruned::Refused(why)),
                },
                now,
            ),
            Effect::Rebase { menu, .. } => self.apply_at(
                Event::Rebased {
                    menu,
                    rebased: Err(Unrebased::Refused(why)),
                },
                now,
            ),
            Effect::FindSkills {
                menu, agent, ask, ..
            } => self.apply_at(
                Event::Skills {
                    menu,
                    agent,
                    ask,
                    skills: Err(why),
                },
                now,
            ),
            Effect::Printed { menu, .. } => self.apply_at(
                Event::Printed {
                    menu,
                    printed: Err(why),
                },
                now,
            ),
            Effect::Checks { menu, .. } => self.apply_at(
                Event::Checks {
                    menu,
                    checks: Err(why),
                },
                now,
            ),
            Effect::Brief { number, .. } => self.apply_at(
                Event::Briefed {
                    number,
                    written: Written::failed(format!("brief: {why}")),
                },
                now,
            ),
            Effect::Ask(pending) => self.apply_at(
                Event::Heard {
                    number: pending.number(),
                    turn: pending.turn(),
                    heard: ask::Heard::Ended(Err(format!("ask: {why}"))),
                },
                now,
            ),
            Effect::IssueRemotes { number, .. } => self.apply_at(
                Event::Remotes {
                    number,
                    remotes: Err(why),
                },
                now,
            ),
            Effect::DraftIssue(drafting) => self.apply_at(drafting.into_failed(why), now),
            Effect::FileIssue(prepared) => self.apply_at(prepared.into_refused(why), now),
            Effect::InspectAck(inspecting) => self.apply_at(inspecting.into_failed(why), now),
            Effect::PostAck(submitting) => self.apply_at(submitting.into_refused(why), now),
            Effect::InspectReviewPost(inspecting) => {
                self.apply_at(inspecting.into_failed(why), now);
            }
            Effect::PostReviewComments(submitting) => {
                self.apply_at(submitting.into_refused(why), now);
            }
            Effect::UnwatchReview { .. } => {
                self.notice_at(Level::Error, format!("unwatch: {why}"), now);
            }
            Effect::Picker { number, ask } => {
                let heard = picker::refused_heard(ask, why);
                self.apply_at(Event::Picker { number, heard }, now);
            }
            Effect::Work { number, .. } => self.apply_at(
                Event::Work {
                    number,
                    listed: Err(why),
                },
                now,
            ),
            Effect::Diff {
                on,
                worktree,
                revision,
            } => self.diff_refused(on, worktree, revision, why, now),
            Effect::DiffPanel {
                on,
                worktree,
                revision,
            } => self.diff_panel_refused(on, worktree, revision, why, now),
            Effect::SyncReviewFindings { generation, .. } => {
                self.review_sync_busy(generation);
            }
            Effect::ListPastReviews { token, .. } => self.apply_at(
                Event::PastReviewsListed {
                    token,
                    listed: Err(why),
                },
                now,
            ),
            Effect::MutateReview { id, mutation } => self.apply_at(
                Event::ReviewMutated {
                    id,
                    dir: mutation.dir,
                    result: Err(why),
                },
                now,
            ),
            Effect::WatchDiffPanel(watch) => self.effects.panel_watch = Some(watch),
            Effect::Hardware { on } => self.apply_at(Event::Hardware { on, used: Err(why) }, now),
            Effect::Builds { on } => self.apply_at(Event::Builds { on, said: Err(why) }, now),
            Effect::Update { on, .. } => self.apply_at(Event::Updated { on, said: Err(why) }, now),
            Effect::Revive { .. } => self.revive_refused(why),
            Effect::Close { on, act, ticket } => self.apply_at(
                Event::Unclosed {
                    on,
                    act,
                    ticket,
                    unchanged: Unchanged::Refused(why),
                },
                now,
            ),
            Effect::Make(asked) => self.make_refused(asked.menu(), why),
            Effect::StartFlow { .. }
            | Effect::StartReviewFix { .. }
            | Effect::ControlFlow { .. } => {
                self.notice_at(Level::Error, format!("flow: {why}"), now);
            }
            Effect::SleepView { .. } => {
                self.notice_at(Level::Error, format!("sleep: {why}"), now);
            }
            Effect::WakeView { .. } => {
                self.notice_at(Level::Error, format!("wake: {why}"), now);
            }
            Effect::Move { ticket, order, .. } => {
                self.sidebar.unsent(ticket, &order, &why, now.system);
                self.pacing.mark_dirty();
            }
            Effect::Rename { rename, .. } => {
                let notice = unrenamed(&rename, Unchanged::Refused(why));
                self.sidebar.notify(Level::Error, notice);
                self.pacing.mark_dirty();
            }
            Effect::TalkSpeaks(_) | Effect::TalkHandsFree { .. } => {
                self.notice_at(Level::Error, format!("talk: {why}"), now);
            }
            Effect::TalkSend { .. } => {
                self.hands_free.talk.sent(false, now.steady);
                let why = format!("talk: what you said was not sent: {why}");
                self.notice_at(Level::Error, why, now);
            }
            Effect::Ssh(_)
            | Effect::Forget(_)
            | Effect::BrowseLink(_)
            | Effect::BrowseUrl(_)
            | Effect::FetchPorts { .. }
            | Effect::OpenForward { .. }
            | Effect::CloseForward { .. } => {
                self.notice_at(Level::Error, why, now);
            }
            Effect::CancelBrief(number) => self.effects.cancel_brief(number),
            Effect::CancelAsk(turn) => self.effects.cancel_ask(turn),
            Effect::CancelDraftIssue(number, attempt) => {
                self.effects.cancel_issue_draft(number, attempt);
            }
            Effect::CancelInspectAck(number) => {
                self.effects.cancel_ack_inspect(number);
            }
            Effect::CancelInspectReviewPost(number) => {
                self.effects.cancel_review_post_inspect(number);
            }
            Effect::RetireRemotes(configured) => {
                self.effects.retire_remotes = Some(configured);
            }
            Effect::KeepWidth => self.effects.keep_width = true,
            Effect::KeepSection => self.effects.keep_section = true,
            Effect::ListReviews(_) => self.apply_at(Event::Reviews(Err(why)), now),
        }
    }

    fn take_effects(&mut self) -> Vec<Effect> {
        self.effects.take()
    }
}

fn greeting(colours: Colours) -> Greeting {
    let (foreground, background) = colours.both();
    Greeting {
        foreground,
        background,
    }
}

fn layout_size(area: Rect) -> lune_domain::projects::Size {
    let size = window(area);
    viewed::layout_size(size.columns, size.lines)
}

fn caught<T>(panicked: &str, asked: impl FnOnce() -> Result<T, String>) -> Result<T, String> {
    panic::catch_unwind(AssertUnwindSafe(asked)).unwrap_or_else(|_| Err(panicked.to_owned()))
}

fn unmade_caught<T>(
    panicked: &str,
    said: impl FnOnce(Unchanged) -> String,
    asked: impl FnOnce() -> Result<T, String>,
) -> Result<T, String> {
    let in_doubt = || said(Unchanged::InDoubt(panicked.to_owned()));
    panic::catch_unwind(AssertUnwindSafe(asked)).unwrap_or_else(|_| Err(in_doubt()))
}

fn doubted<T>(
    panicked: &str,
    asked: impl FnOnce() -> Result<T, Unchanged>,
) -> Result<T, Unchanged> {
    panic::catch_unwind(AssertUnwindSafe(asked))
        .unwrap_or_else(|_| Err(Unchanged::InDoubt(panicked.to_owned())))
}

fn unrenamed(rename: &Rename, unchanged: Unchanged) -> String {
    let in_doubt = format!("the {} may be renamed", rename.noun());
    format!("menu: {}", unchanged.said("not renamed", &in_doubt))
}

fn lost_layout(why: &str) -> String {
    format!("luned's layout: {why}")
}

fn gone(projected: &Projected, home: &Home) -> bool {
    home.known() && projected.lacks(home.machine(), home.project())
}

const RENAMES_MAX: usize = 16;

struct Renamer {
    renames: SyncSender<Rename>,
    renaming: JoinHandle<()>,
}

impl Renamer {
    fn on(luned: &Path, on: &Machine, events: &Events) -> Renamer {
        let (renames, asked) = mpsc::sync_channel::<Rename>(RENAMES_MAX);
        let (luned, on, events) = (luned.to_owned(), on.clone(), events.to_loop());
        let renaming = thread::spawn(move || {
            for rename in asked {
                let asked = || match &rename {
                    Rename::Terminal(terminal, to) => {
                        worktrees::renamed_terminal(&luned, &on, *terminal, to.as_ref())
                    }
                    Rename::Worktree(worktree, to) => {
                        worktrees::renamed_worktree(&luned, &on, *worktree, to.as_ref())
                    }
                    Rename::Project(project, to) => {
                        worktrees::renamed_project(&luned, &on, *project, to)
                    }
                };
                if let Err(unchanged) = doubted(RENAME_PANICKED, asked) {
                    let note = Said::new(unrenamed(&rename, unchanged))
                        .expect("a rename failure says why");
                    let _ = events.send(Event::Notice(Level::Error, note));
                }
            }
        });
        Renamer { renames, renaming }
    }

    fn stopped(self) -> Job {
        drop(self.renames);
        Job::from_thread(self.renaming)
    }
}

enum RenamerSlot {
    Active(Renamer),
    Draining(Job),
}

#[derive(Clone, Copy)]
enum RenameRefused {
    Full,
    Disconnected,
    Draining,
    AtCapacity,
}

#[derive(Default)]
struct Renamers {
    slots: HashMap<Machine, RenamerSlot>,
}

impl Renamers {
    fn len(&self) -> usize {
        self.slots.len()
    }

    fn has_remote(&self) -> bool {
        self.slots
            .keys()
            .any(|machine| matches!(machine, Machine::Remote(_)))
    }

    fn reap_finished(&mut self) {
        self.slots
            .retain(|_, slot| !matches!(slot, RenamerSlot::Draining(job) if job.is_finished()));
    }

    fn retire(&mut self, on: &Machine) {
        self.reap_finished();
        if matches!(self.slots.get(on), Some(RenamerSlot::Active(_)))
            && let Some(RenamerSlot::Active(renamer)) = self.slots.remove(on)
        {
            let job = renamer.stopped();
            if !job.is_finished() {
                self.slots.insert(on.clone(), RenamerSlot::Draining(job));
            }
        }
        assert!(self.slots.len() <= RENAMERS_MAX);
    }

    fn retain_remotes(&mut self, configured: &HashSet<Destination>) {
        self.reap_finished();
        let gone: Vec<Machine> = self
            .slots
            .iter()
            .filter_map(|(machine, slot)| match (machine, slot) {
                (Machine::Remote(destination), RenamerSlot::Active(_))
                    if !configured.contains(destination) =>
                {
                    Some(machine.clone())
                }
                _ => None,
            })
            .collect();
        for machine in gone {
            self.retire(&machine);
        }
        assert!(self.slots.len() <= RENAMERS_MAX);
    }

    fn send(
        &mut self,
        luned: &Path,
        on: &Machine,
        events: &Events,
        rename: Rename,
    ) -> Result<(), (Rename, RenameRefused)> {
        self.reap_finished();
        match self.slots.get(on) {
            Some(RenamerSlot::Draining(_)) => return Err((rename, RenameRefused::Draining)),
            None if self.slots.len() == RENAMERS_MAX => {
                return Err((rename, RenameRefused::AtCapacity));
            }
            Some(RenamerSlot::Active(_)) | None => {}
        }
        assert!(
            self.slots.contains_key(on) || self.slots.len() < RENAMERS_MAX,
            "lune keeps at most {RENAMERS_MAX} active renamers"
        );
        let entry = self
            .slots
            .entry(on.clone())
            .or_insert_with(|| RenamerSlot::Active(Renamer::on(luned, on, events)));
        let RenamerSlot::Active(renamer) = entry else {
            unreachable!("draining entries return early above");
        };
        let sent = renamer.renames.try_send(rename);
        assert!(self.slots.len() <= RENAMERS_MAX);
        match sent {
            Ok(()) => Ok(()),
            Err(TrySendError::Full(rename)) => Err((rename, RenameRefused::Full)),
            Err(TrySendError::Disconnected(rename)) => {
                if let Some(RenamerSlot::Active(renamer)) = self.slots.remove(on) {
                    self.slots
                        .insert(on.clone(), RenamerSlot::Draining(renamer.stopped()));
                }
                Err((rename, RenameRefused::Disconnected))
            }
        }
    }

    fn drain(&mut self) -> impl Iterator<Item = Job> + '_ {
        self.slots.drain().map(|(_, slot)| match slot {
            RenamerSlot::Active(renamer) => renamer.stopped(),
            RenamerSlot::Draining(job) => job,
        })
    }
}

struct Move {
    ticket: u64,
    order: Reorder,
}

const MOVE_PANICKED: &str = "lune could not ask luned for the move: asking panicked";

struct Mover {
    moves: SyncSender<Move>,
    moving: JoinHandle<()>,
}

impl Mover {
    fn on(luned: &Path, on: &Machine, events: &Events) -> Mover {
        let (moves, asked) = mpsc::sync_channel::<Move>(sidebar::MOVES_MAX);
        let (luned, on, events) = (luned.to_owned(), on.clone(), events.to_loop());
        let moving = thread::spawn(move || {
            let mut stopped = Stopped::default();
            for Move { ticket, order } in asked {
                if stopped.holds(ticket) {
                    continue;
                }
                let asked = || worktrees::reordered(&luned, &on, &order);
                let event = match doubted(MOVE_PANICKED, asked) {
                    Ok(kept) => Event::Moved { ticket, kept },
                    Err(unmoved) => {
                        stopped.stop(ticket);
                        Event::Unmoved {
                            on: on.clone(),
                            ticket,
                            order,
                            unmoved,
                        }
                    }
                };
                if events.send(event).is_err() {
                    return;
                }
            }
        });
        Mover { moves, moving }
    }

    fn stopped(self) -> Job {
        drop(self.moves);
        Job::from_thread(self.moving)
    }
}

enum MoverSlot {
    Active(Mover),
    Draining(Job),
}

#[derive(Clone, Copy)]
enum MoveRefused {
    Full,
    Disconnected,
    Draining,
    AtCapacity,
}

#[derive(Default)]
struct Movers {
    slots: HashMap<Machine, MoverSlot>,
}

impl Movers {
    fn len(&self) -> usize {
        self.slots.len()
    }

    fn has_remote(&self) -> bool {
        self.slots
            .keys()
            .any(|machine| matches!(machine, Machine::Remote(_)))
    }

    fn reap_finished(&mut self) {
        self.slots
            .retain(|_, slot| !matches!(slot, MoverSlot::Draining(job) if job.is_finished()));
    }

    fn retire(&mut self, on: &Machine) {
        self.reap_finished();
        if matches!(self.slots.get(on), Some(MoverSlot::Active(_)))
            && let Some(MoverSlot::Active(mover)) = self.slots.remove(on)
        {
            let job = mover.stopped();
            if !job.is_finished() {
                self.slots.insert(on.clone(), MoverSlot::Draining(job));
            }
        }
        assert!(self.slots.len() <= MOVERS_MAX);
    }

    fn retain_remotes(&mut self, configured: &HashSet<Destination>) {
        self.reap_finished();
        let gone: Vec<Machine> = self
            .slots
            .iter()
            .filter_map(|(machine, slot)| match (machine, slot) {
                (Machine::Remote(destination), MoverSlot::Active(_))
                    if !configured.contains(destination) =>
                {
                    Some(machine.clone())
                }
                _ => None,
            })
            .collect();
        for machine in gone {
            self.retire(&machine);
        }
        assert!(self.slots.len() <= MOVERS_MAX);
    }

    fn send(
        &mut self,
        luned: &Path,
        on: &Machine,
        events: &Events,
        movement: Move,
    ) -> Result<(), (Move, MoveRefused)> {
        self.reap_finished();
        match self.slots.get(on) {
            Some(MoverSlot::Draining(_)) => return Err((movement, MoveRefused::Draining)),
            None if self.slots.len() == MOVERS_MAX => {
                return Err((movement, MoveRefused::AtCapacity));
            }
            Some(MoverSlot::Active(_)) | None => {}
        }
        assert!(
            self.slots.contains_key(on) || self.slots.len() < MOVERS_MAX,
            "lune keeps at most {MOVERS_MAX} active movers"
        );
        let entry = self
            .slots
            .entry(on.clone())
            .or_insert_with(|| MoverSlot::Active(Mover::on(luned, on, events)));
        let MoverSlot::Active(mover) = entry else {
            unreachable!("draining entries return early above");
        };
        let sent = mover.moves.try_send(movement);
        assert!(self.slots.len() <= MOVERS_MAX);
        match sent {
            Ok(()) => Ok(()),
            Err(TrySendError::Full(movement)) => Err((movement, MoveRefused::Full)),
            Err(TrySendError::Disconnected(movement)) => {
                if let Some(MoverSlot::Active(mover)) = self.slots.remove(on) {
                    self.slots
                        .insert(on.clone(), MoverSlot::Draining(mover.stopped()));
                }
                Err((movement, MoveRefused::Disconnected))
            }
        }
    }

    fn drain(&mut self) -> impl Iterator<Item = Job> + '_ {
        self.slots.drain().map(|(_, slot)| match slot {
            MoverSlot::Active(mover) => mover.stopped(),
            MoverSlot::Draining(job) => job,
        })
    }
}

#[derive(Default)]
struct Stopped {
    tickets: VecDeque<u64>,
}

impl Stopped {
    fn holds(&self, ticket: u64) -> bool {
        self.tickets.contains(&ticket)
    }

    fn stop(&mut self, ticket: u64) {
        assert!(!self.holds(ticket), "a ticket stopped sends no more moves");
        if self.tickets.len() == sidebar::MOVES_MAX {
            self.tickets.pop_front();
        }
        self.tickets.push_back(ticket);
        assert!(self.tickets.len() <= sidebar::MOVES_MAX);
    }
}

fn run_loop<W: io::Write>(
    terminal: &mut Terminal<CrosstermBackend<W>>,
    app: &mut App,
    runtime: &mut Runner,
    inbox: &mut Inbox,
) -> io::Result<()> {
    assert!(
        !app.quit_asked,
        "a new run loop starts before quit is asked"
    );
    let _looping = Looping::begun();
    let now = Moment::now();
    app.tick(now);
    runtime.perform(app, terminal.backend_mut(), now)?;
    app.draw_due(terminal, now)?;
    loop {
        assert!(
            !app.quit_asked,
            "the run loop exits as soon as quit is asked"
        );
        let wait = app.wait(Moment::now());
        match inbox.next(wait) {
            Ok(Incoming::InputEnded(error)) => return Err(error),
            Ok(Incoming::Event(event)) => {
                let now = Moment::now();
                runtime.on_event(&event);
                app.handle_with_copies(event, now);
                runtime.perform(app, terminal.backend_mut(), now)?;
            }
            Err(RecvTimeoutError::Timeout) => {}
            Err(RecvTimeoutError::Disconnected) => {
                unreachable!("the app holds a sender, for what it starts")
            }
        }
        for _ in 1..FRAME_EVENTS_MAX {
            if app.quit_asked {
                break;
            }
            let Some(incoming) = inbox.try_next_incoming() else {
                break;
            };
            let event = match incoming {
                Incoming::InputEnded(error) => return Err(error),
                Incoming::Event(event) => event,
            };
            let now = Moment::now();
            runtime.on_event(&event);
            app.handle_with_copies(event, now);
            runtime.perform(app, terminal.backend_mut(), now)?;
        }
        if app.quit_asked {
            say_ends(ASKED_TO_QUIT);
            return Ok(());
        }
        let now = Moment::now();
        app.tick(now);
        runtime.perform(app, terminal.backend_mut(), now)?;
        app.draw_due(terminal, now)?;
    }
}

fn areas(frame: Rect, own: u16) -> (Rect, Rect, Rect) {
    let bar_rows = if frame.height > statusbar::ROWS {
        statusbar::ROWS
    } else {
        0
    };
    let top_height = frame.height - bar_rows;
    let sidebar = own.min(frame.width / 2);
    let left = Rect::new(frame.x, frame.y, sidebar, top_height);
    let right = Rect::new(
        frame.x + sidebar,
        frame.y,
        frame.width - sidebar,
        top_height,
    );
    let bar = Rect::new(frame.x, frame.y + top_height, frame.width, bar_rows);
    assert_eq!(left.height + bar.height, frame.height);
    assert_eq!(right.height + bar.height, frame.height);
    assert_eq!(left.width + right.width, frame.width);
    (left, right, bar)
}

struct Size {
    columns: NonZeroU16,
    lines: NonZeroU16,
}

fn window(area: Rect) -> Size {
    let cells = |count: u16| NonZeroU16::new(count).unwrap_or(NonZeroU16::MIN);
    Size {
        columns: cells(area.width),
        lines: cells(area.height),
    }
}

impl App {
    pub fn handle(&mut self, event: Event) {
        self.handle_with_copies(event, Moment::now());
    }

    fn handle_with_copies(&mut self, event: Event, now: Moment) {
        self.apply_at(event, now);
        if let Some(clip) = self.clip_pending.take() {
            self.apply_at(Event::Copy(clip), now);
            assert!(self.clip_pending.is_none(), "copying copies nothing more");
        }
    }

    fn clip_after(&mut self, clip: Clip) {
        assert!(
            self.clip_pending.is_none(),
            "an event lune handles copies one thing at most"
        );
        self.clip_pending = Some(clip);
    }

    fn heed_seen_copy(&self, heeded: Heeded) -> Heeded {
        let pane_focused = self.focused && self.reported_focus() == Reported::Focused;
        match heeded {
            Heeded::Copy(_) if !pane_focused => Heeded::Quiet,
            other => other,
        }
    }

    #[cfg(test)]
    fn handle_at(&mut self, event: Event, now: Moment) {
        self.apply_at(event, now);
    }

    fn apply_at(&mut self, event: Event, now: Moment) {
        self.last_moment = now;
        self.sidebar.clock(now);
        let relists = matches!(
            event,
            Event::Daemon(_) | Event::Shown(_, luned::Heard::Laid { .. })
        );
        let mut dirty = match event {
            Event::Input(input) => self.input(input, now),
            Event::Answered(answer) => self.answered(answer),
            Event::Shown(number, heard) => {
                let laid = matches!(heard, luned::Heard::Laid { .. });
                let heeded = self.pane.with_viewed_mut(|right| {
                    (right.number() == number).then(|| right.heard(heard))
                });
                let mut dirty = match heeded.flatten() {
                    Some(heeded) => self.heeded(heeded, now.system),
                    None => false,
                };
                let _ = self.sync_flash_tiles(self.layout().views);
                dirty |= self.maybe_fetch_diff(false);
                dirty |= self.sync_review_findings(false);
                if laid {
                    self.clear_window_moves();
                }
                dirty |= self.sync_visual(VisualExit::KeepScroll);
                dirty
            }
            Event::Seen {
                number,
                watcher,
                seen,
            } => {
                let heeded = self.pane.with_viewed_mut(|right| {
                    (right.number() == number).then(|| right.seen(watcher, seen))
                });
                let mut dirty = match heeded.flatten() {
                    Some(heeded) => {
                        let heeded = self.heed_seen_copy(heeded);
                        self.heeded(heeded, now.system)
                    }
                    None => false,
                };
                dirty |= self.sync_visual(VisualExit::KeepScroll);
                dirty
            }
            Event::Work { number, listed } => {
                let shown = self.home().is_some_and(|home| home.number() == number);
                if let Some(home) = self.homes.iter_mut().find(|it| it.number() == number) {
                    home.listed(listed, now.steady);
                    shown
                } else {
                    false
                }
            }
            Event::DiffLoaded {
                on,
                worktree,
                revision,
                loaded,
            } => {
                let refetch = match &self.diff.flight {
                    FetchFlight::InFlight {
                        revision: inflight_rev,
                        refetch,
                        ..
                    } if *inflight_rev == revision => {
                        let should_refetch = *refetch;
                        self.diff.flight = FetchFlight::Idle;
                        should_refetch
                    }
                    FetchFlight::Idle | FetchFlight::InFlight { .. } => false,
                };
                let mut dirty = self
                    .pane
                    .with_viewed_mut(|right| {
                        if *right.machine() == on && right.worktree() == worktree {
                            right.diff_loaded(worktree, &loaded, revision)
                        } else {
                            false
                        }
                    })
                    .unwrap_or(false);
                dirty |= self.sync_review_findings(false);
                dirty |= self.maybe_fetch_diff(refetch);
                dirty
            }
            Event::DiffPanelLoaded {
                on,
                worktree,
                revision,
                loaded,
            } => {
                let mut refetch = false;
                let mut dirty = false;
                if let Some(open) = &mut self.diff_panel
                    && open.source.matches(&on)
                    && open.worktree == worktree
                    && let PanelFlight::InFlight {
                        revision: inflight_revision,
                        refetch: queued,
                    } = open.flight
                    && inflight_revision == revision
                {
                    refetch = queued;
                    open.flight = PanelFlight::Idle;
                    dirty = open.panel.loaded(loaded, revision);
                }
                if refetch {
                    dirty |= self.fetch_diff_panel();
                }
                dirty
            }
            Event::DiffPanelChanged { worktree } => {
                if self.diff_panel.as_ref().is_some_and(|panel| {
                    matches!(panel.source, PanelSource::Local { .. }) && panel.worktree == worktree
                }) {
                    self.fetch_diff_panel()
                } else {
                    false
                }
            }
            Event::ReviewFindingsSynced {
                generation,
                target,
                force,
                review,
                findings,
            } => self.apply_review_findings_synced(
                generation,
                &target,
                force,
                review.map(|r| *r),
                findings.map(|f| *f),
            ),
            Event::PastReviewsListed { token, listed } => {
                let matches_open = matches!(
                    &self.over,
                    Some(Over::PastReviews(picker)) if picker.token() == Some(token)
                );
                if matches_open {
                    match listed {
                        Ok(reviews) => {
                            if let Some(Over::PastReviews(picker)) = &mut self.over {
                                picker.loaded(reviews);
                            }
                            true
                        }
                        Err(why) => {
                            self.give(self.pane.side(), None, now.system);
                            self.sidebar
                                .notify(Level::Error, format!("past reviews: {why}"));
                            true
                        }
                    }
                } else {
                    false
                }
            }
            Event::ReviewMutated { id, dir, result } => {
                let saved_revision = match &result {
                    Ok(luned::flows::review_store::UpdateOutcome::Saved { report, .. }) => {
                        Some(report.revision())
                    }
                    Ok(luned::flows::review_store::UpdateOutcome::Conflict { .. }) | Err(_) => None,
                };
                if let Some((completed, next)) =
                    self.review_mutations.complete(&dir, id, saved_revision)
                {
                    if let ReviewSyncFlight::InFlight { saved_since, .. } =
                        &mut self.review_sync.flight
                    {
                        *saved_since = true;
                    }
                    let mut dirty = false;
                    let mut notice = None;
                    let _ = self.pane.with_viewed_mut(|right| {
                        let (pane_dirty, pane_notice) =
                            right.apply_review_mutation_result(&completed, &result);
                        dirty |= pane_dirty;
                        notice = pane_notice;
                    });
                    if notice.is_none()
                        && let Err(why) = &result
                    {
                        notice = Some(completed.error_kind.format_notice(why));
                    }
                    if let Some(msg) = notice {
                        self.sidebar.notify(Level::Error, msg);
                        dirty = true;
                    }
                    if let Some((next_id, next_mutation)) = next {
                        self.queue_effect(Effect::MutateReview {
                            id: next_id,
                            mutation: next_mutation,
                        });
                    }
                    dirty
                } else {
                    false
                }
            }
            Event::Daemon(Ok(host)) => {
                let projected = Projected::adapted(&host).unwrap_or_else(|why| {
                    log::say(&format!("luned's projects: {why}"));
                    Projected::default()
                });
                if self.projected != projected {
                    self.projected = projected;
                    self.projected_revision = self.projected_revision.wrapping_add(1);
                }
                let mut changed = false;
                match self.name_home() {
                    Some(Homed::Named { changed: named }) => changed |= named,
                    Some(Homed::Gone { on }) => {
                        self.go_other_than(&on, None, now.system);
                        changed = true;
                    }
                    Some(Homed::Unknown) | None => {}
                }
                let projected = &self.projected;
                let forgotten = self.homes.forget(|home| gone(projected, home));
                assert!(forgotten.len() <= home::KEPT_MAX);
                for home in forgotten {
                    if let Some(turn) = home.turning_ask_turn() {
                        self.effects.cancel_ask(turn);
                    }
                }
                let configured: HashSet<Destination> = machines::named_once(&host.remotes)
                    .into_iter()
                    .flatten()
                    .collect();
                let removed = self
                    .configured_remotes
                    .iter()
                    .any(|destination| !configured.contains(destination));
                if removed || self.effects.retire_remotes.is_some() {
                    self.effects.retire_remotes = Some(configured.clone());
                }
                self.configured_remotes = configured;
                self.active_forwards = forwards::parse_active_forwards(&host.forwards);
                self.updates.refused(update::remote_refused(&host.remotes));
                self.work = dashboard::Work::of(&host, &self.projected, &self.here_name);
                self.update_once_idle();
                let review_status = self.review_git_status(&host);
                let panel_status = self.diff_panel_git_status(&host);
                let mut reviewed_worktrees = self.check_flow_transitions();
                self.sidebar.heard(host, now.system);
                reviewed_worktrees.extend(self.check_watched_review_transitions());
                if matches!(self.over, Some(Over::Forwards(_))) {
                    let remotes = self.watched_remote_destinations();
                    let mut refetch_ports = None;
                    let mut close_modal = false;
                    if let Some(Over::Forwards(modal)) = &mut self.over {
                        modal.update_active(self.active_forwards.clone());
                        match modal.update_remotes(remotes) {
                            forwards::RemotesUpdate::Kept => {}
                            forwards::RemotesUpdate::Switched { destination, token } => {
                                refetch_ports = Some((destination, token));
                            }
                            forwards::RemotesUpdate::Empty => {
                                close_modal = true;
                            }
                        }
                    }
                    if close_modal {
                        self.give(self.pane.side(), None, now.system);
                        changed = true;
                    } else if let Some((on, token)) = refetch_ports {
                        self.queue_effect(Effect::FetchPorts { on, token });
                    }
                }
                self.seat(now.system);
                if let Some(going) = self.unheard_goes.take() {
                    changed |= self.goes(going, now.system);
                }
                self.prune_locked();
                self.record_usage(now.system);
                if review_status != self.diff.git_status {
                    self.diff.git_status = review_status;
                    changed |= self.maybe_fetch_diff(true);
                }
                let force_findings = self.viewed().is_some_and(|right| {
                    reviewed_worktrees
                        .iter()
                        .any(|(m, wt)| m == right.machine() && *wt == right.worktree())
                });
                changed |= self.sync_review_findings(force_findings);
                changed |= self.sync_diff_panel_after_daemon(panel_status, now.system);
                if let Some(machines) = self.sidebar.reaches() {
                    let acts = self.alerts.heard(machines, now.steady);
                    self.alert(acts);
                }
                if let Some(sayings) = self.sidebar.sayings()
                    && let Some(aloud) = &mut self.aloud
                    && let Some(why) = aloud.hear(sayings, self.desktop.reads_aloud())
                {
                    self.sidebar.notify(Level::Error, why);
                    changed = true;
                }
                changed
                    || matches!(self.over, Some(Over::Picker(_) | Over::Forwards(_)))
                    || self.chrome_changed(now.system)
            }
            Event::Daemon(Err(why)) => self.sidebar.lost(why),
            Event::Notice(level, notice) => {
                self.sidebar.notify_said(level, notice);
                true
            }
            Event::Standing(standing) => {
                self.sidebar.say(standing);
                true
            }
            Event::Revived { on, revived } => {
                self.revived(&on, revived, now.system);
                true
            }
            Event::Unclosed {
                on,
                act,
                ticket,
                unchanged,
            } => {
                self.sidebar.unclosed(&on, &act, ticket, unchanged);
                true
            }
            Event::Moved { ticket, kept } => {
                self.sidebar.moved(ticket, kept, now.system);
                self.sidebar_changed()
            }
            Event::Unmoved {
                on,
                ticket,
                order,
                unmoved,
            } => {
                let note = unmoved.said("not moved", "the rows may have moved");
                self.sidebar.unmoved(&on, ticket, &order, note, now.system);
                self.sidebar_changed()
            }
            Event::Copy(clip) => self.clip(clip),
            Event::Image(went) => self.image_went(went, now.system),
            Event::ImageSlow(on) => self.sidebar.image_going(Some(on)),
            Event::Folds => self.sidebar.refold(now.system) && self.sidebar_changed(),
            Event::Alerted(read) => {
                if self.alerts.read(&read) {
                    self.desktop.post(read.alert);
                }
                false
            }
            Event::Clicked(key) => self.clicked(&key, now.system),
            Event::Goes(going) => self.goes(going, now.system),
            #[cfg(not(target_os = "macos"))]
            Event::IssueClicked(desktop::Came::Filed(link)) => {
                self.queue_effect(Effect::BrowseLink(link.into()));
                false
            }
            #[cfg(not(target_os = "macos"))]
            Event::IssueClicked(desktop::Came::Unfiled) => {
                self.queue_effect(Effect::RaiseWindow(self.title.clone()));
                false
            }
            Event::Peers(heard) => {
                let mut dirty = false;
                if let desktop::Taken::Holding { clicks } = self.desktop.heard(heard, self.focused)
                {
                    if let Err(lost) = clicks {
                        self.sidebar.notify(
                            Level::Error,
                            format!("a click on a notification goes nowhere: {lost}"),
                        );
                        dirty = true;
                    }
                    let acts = self.alerts.again();
                    self.alert(acts);
                }
                self.focus_alerts();
                dirty
            }
            Event::VoicePeers(heard) => {
                let mut dirty = false;
                match self.desktop.heard_voice(heard) {
                    desktop::VoiceTaken::Holding { peers } => {
                        if let Err(lost) = peers {
                            self.sidebar.notify(
                                Level::Warn,
                                format!("another lune cannot ask this one to read aloud: {lost}"),
                            );
                            dirty = true;
                        }
                        dirty |= self.sidebar.unsay(Standing::NoReader);
                    }
                    desktop::VoiceTaken::Peering => {
                        dirty |= self.sidebar.unsay(Standing::NoReader);
                    }
                    desktop::VoiceTaken::Unchanged => {}
                }
                self.hold_aloud();
                dirty
            }
            Event::Skills {
                menu,
                agent,
                ask,
                skills,
            } => self.sidebar.found(menu, agent, ask, skills),
            Event::Named(made) => {
                self.named(made, now.system);
                true
            }
            Event::Pulled { menu, found } => {
                let asked = self.sidebar.pulled(menu, found, self.room());
                self.follow(asked, now);
                true
            }
            Event::Progress { menu, told } => {
                let told = self.sidebar.told_doing(menu, told);
                told && self.pane.right().and_then(Right::making) == Some(menu)
            }
            Event::IssueResolved { menu, resolved } => {
                let asked = self.sidebar.issue_resolved(menu, resolved);
                self.follow(asked, now);
                true
            }
            Event::Printed { menu, printed } => {
                let handed = match &mut self.over {
                    Some(Over::Picker(picker)) => {
                        picker.printed(menu, printed, |on, session, key| {
                            self.sidebar.ran_in(on, session, key)
                        })
                    }
                    _ => Err(printed),
                };
                match handed {
                    Ok((slot, did)) => {
                        self.sidebar.release_wait(slot);
                        self.picked(did, now);
                    }
                    Err(printed) => {
                        let asked = self.sidebar.printed(menu, printed);
                        self.follow(asked, now);
                    }
                }
                true
            }
            Event::Checks { menu, checks } => {
                let handed = match &mut self.over {
                    Some(Over::Picker(picker)) => picker.checks(menu, checks),
                    _ => Err(checks),
                };
                match handed {
                    Ok((slot, did)) => {
                        self.sidebar.release_wait(slot);
                        self.picked(did, now);
                    }
                    Err(checks) => {
                        let asked = self.sidebar.checks(menu, checks);
                        self.follow(asked, now);
                    }
                }
                true
            }
            Event::Hardware { on, used } => {
                let changed = self.hardware.heard(&on, used, now.steady);
                changed || self.viewed().is_some_and(Viewed::has_dashboard)
            }
            Event::Builds { on, said } => {
                if let Some(told) = self.updates.heard(&on, said, now.steady) {
                    self.sidebar.notify(Level::Info, told);
                }
                if let Some(Over::Update(modal)) = &mut self.over {
                    modal.heard(self.updates.items());
                }
                true
            }
            Event::Updated { on, said } => {
                match said {
                    Ok(said) if said.is_empty() => {}
                    Ok(said) => self.sidebar.notify(Level::Info, said),
                    Err(why) => {
                        let place = on
                            .destination()
                            .map_or_else(String::new, |destination| format!(" on {destination}"));
                        self.sidebar
                            .notify(Level::Error, format!("the update{place} failed: {why}"));
                    }
                }
                self.updates.again(&on);
                true
            }
            Event::Reviews(listed) => self.heard_reviews(listed),
            Event::ListeningPorts { on, token, ports } => {
                if let Some(Over::Forwards(modal)) = &mut self.over {
                    modal.heard_ports(&on, token, ports);
                    true
                } else {
                    false
                }
            }
            Event::ForwardOpened { opened, then } => {
                match opened {
                    Ok(opened) => {
                        let (url, note) = forwards::opened_notice(&opened, &then);
                        self.sidebar.notify(Level::Info, note);
                        match then.action {
                            AfterOpenAction::OpenBrowser => {
                                self.queue_effect(Effect::BrowseUrl(url));
                            }
                            AfterOpenAction::YankUrl => self.yank(Some(url.as_str().to_owned())),
                            AfterOpenAction::NotifyOnly => {}
                        }
                    }
                    Err(why) => {
                        self.sidebar.notify(Level::Error, format!("forward: {why}"));
                    }
                }
                true
            }
            Event::ForwardClosed {
                destination,
                closed,
            } => {
                match closed {
                    Ok(0) => {}
                    Ok(1) => self
                        .sidebar
                        .notify(Level::Info, format!("closed forward on {destination}")),
                    Ok(closed) => self.sidebar.notify(
                        Level::Info,
                        format!("closed {closed} forwards on {destination}"),
                    ),
                    Err(why) => {
                        self.sidebar
                            .notify(Level::Error, format!("close forward: {why}"));
                    }
                }
                true
            }
            Event::Rebased { menu, rebased } => {
                let handed = match &mut self.over {
                    Some(Over::Picker(picker)) => picker.rebased(menu, rebased),
                    _ => Err(rebased),
                };
                match handed {
                    Ok((slot, did)) => {
                        self.sidebar.release_wait(slot);
                        self.picked(did, now);
                    }
                    Err(rebased) => {
                        let asked = self.sidebar.rebased(menu, rebased);
                        self.follow(asked, now);
                    }
                }
                true
            }
            Event::Prunes { menu, plan } => {
                let handed = match &mut self.over {
                    Some(Over::Picker(picker)) => {
                        if picker.awaits(menu)
                            && let Ok(plan) = &plan
                        {
                            sidebar::log_unasked(plan);
                        }
                        picker.prunes(menu, plan)
                    }
                    _ => Err(plan),
                };
                match handed {
                    Ok((slot, did)) => {
                        self.sidebar.release_wait(slot);
                        self.picked(did, now);
                    }
                    Err(plan) => {
                        let asked = self.sidebar.prunes(menu, plan);
                        self.follow(asked, now);
                    }
                }
                true
            }
            Event::Pruned { menu, pruned } => {
                let handed = match &mut self.over {
                    Some(Over::Picker(picker)) => {
                        if picker.awaits(menu)
                            && let Ok(prunes::Pruned::Changed(plan)) = &pruned
                        {
                            sidebar::log_unasked(plan);
                        }
                        picker.pruned(menu, pruned)
                    }
                    _ => Err(pruned),
                };
                match handed {
                    Ok((slot, did)) => {
                        self.sidebar.release_wait(slot);
                        self.picked(did, now);
                    }
                    Err(pruned) => {
                        let asked = self.sidebar.pruned(menu, pruned);
                        self.follow(asked, now);
                    }
                }
                true
            }
            Event::Briefed { number, written } => {
                if let Some(Over::Brief(briefing)) = &mut self.over
                    && briefing.number() == number
                {
                    if let Some(brief) = briefing.written(written) {
                        let _ = self.read_brief(&brief);
                    }
                    true
                } else {
                    false
                }
            }
            Event::Heard {
                number,
                turn,
                heard,
            } => {
                if let Some(Over::Ask(ask)) = &mut self.over
                    && ask.number() == number
                {
                    ask.heard(turn, heard);
                    true
                } else if let Some(Right::Home(shown)) = self.pane.right()
                    && let Some(ask) = self.homes.shown_mut(shown).ask_numbered(number)
                {
                    ask.heard(turn, heard);
                    true
                } else if let Some(ask) = self
                    .homes
                    .iter_mut()
                    .find_map(|home| home.ask_numbered(number))
                {
                    ask.heard(turn, heard);
                    false
                } else {
                    false
                }
            }
            Event::Remotes { number, remotes } => {
                if let Some(Over::Issue(issue) | Over::Dictation(_, Where::Issue(issue))) =
                    &mut self.over
                    && issue.number() == number
                {
                    issue.listed(remotes);
                    true
                } else {
                    false
                }
            }
            Event::Drafted {
                number,
                attempt,
                drafted,
            } => {
                if let Some(Over::Issue(issue)) = &mut self.over
                    && issue.number() == number
                {
                    issue.drafted(attempt, drafted)
                } else {
                    false
                }
            }
            Event::Filed {
                number,
                repository,
                to,
                words,
                followup,
                filed,
            } => {
                self.filing_followups.remove(&number);
                let repo_label = to.to_string();
                if let Some(target) = &followup {
                    self.sidebar.filed_followup(
                        number.get(),
                        &repo_label,
                        &target.finding_id,
                        &filed,
                    );
                    self.desktop.tell(Told::followup_issue(
                        &repo_label,
                        &target.finding_id,
                        &filed,
                    ));
                } else {
                    self.sidebar.filed(number.get(), &repo_label, &filed);
                    self.desktop.tell(Told::issue(&repo_label, &filed));
                }
                match filed {
                    Ok(filed) => {
                        if let Some(target) = followup {
                            match record_followup_filed(&target, &filed) {
                                Ok(()) => {
                                    let _ = self.sync_review_findings(true);
                                }
                                Err(why) => {
                                    let url = filed.link().url();
                                    log::say(&format!(
                                        "followup: filed {url}, but could not update review.json: {why}"
                                    ));
                                    self.sidebar.notify(
                                        Level::Warn,
                                        format!(
                                            "filed {url}, but could not record it in review.json: {why}"
                                        ),
                                    );
                                }
                            }
                        }
                        let _ = self.clip(Clip::Filed(filed));
                    }
                    Err(_) => {
                        if followup.is_none() {
                            self.unfiled.keep(number, repository, to, words);
                        }
                    }
                }
                true
            }
            Event::AckInspected {
                number,
                inspected,
                prefill,
            } => {
                if let Some(Over::Ack(ack)) = &mut self.over
                    && ack.number() == number
                {
                    ack.inspected(inspected, prefill)
                } else {
                    false
                }
            }
            Event::AckPosted {
                number,
                page,
                kind,
                posted,
            } => {
                self.posting_acks.remove(&number);
                let target = format!("{}{}", page.repository(), page.number());
                match &posted {
                    Ok(review_url) => {
                        let url = review_url.url();
                        log::say(&format!("ack: posted {kind} on {target}: {url}"));
                        self.sidebar
                            .notify(Level::Info, format!("posted {kind} on {target}: {url}"));
                        let _ = self.sync_review_findings(true);
                    }
                    Err(Unposted::Refused(_)) => {}
                    Err(Unposted::InDoubt(why)) => {
                        self.sidebar
                            .notify(Level::Warn, format!("ack {target} may be posted: {why}"));
                    }
                }
                if let Some(Over::Ack(ack)) = &mut self.over
                    && ack.number() == number
                {
                    ack.posted(posted);
                } else if let Err(Unposted::Refused(why)) = posted {
                    self.sidebar
                        .notify(Level::Error, format!("ack {target}: {why}"));
                }
                true
            }
            Event::ReviewPostInspected { number, inspected } => {
                if let Some(Over::ReviewPost(post)) = &mut self.over
                    && post.number() == number
                {
                    post.inspected(inspected)
                } else {
                    false
                }
            }
            Event::ReviewPostSubmitted {
                number,
                page,
                outcome,
            } => {
                let target = format!("{}{}", page.repository(), page.number());
                let modal_matches = matches!(
                    &self.over,
                    Some(Over::ReviewPost(post)) if post.number() == number
                );
                match &outcome {
                    Ok(ReviewPostOutcome::Posted(posted)) => {
                        let comments = posted.comments_count();
                        let replies = posted.replies_count();
                        let summary = match (comments, replies) {
                            (0, r) => format!("{r} {}", if r == 1 { "reply" } else { "replies" }),
                            (c, 0) => {
                                format!("{c} {}", if c == 1 { "comment" } else { "comments" })
                            }
                            (c, r) => format!(
                                "{c} {} and {r} {}",
                                if c == 1 { "comment" } else { "comments" },
                                if r == 1 { "reply" } else { "replies" }
                            ),
                        };
                        self.sidebar.notify(
                            Level::Info,
                            format!(
                                "Posted {summary} on {target}: {}",
                                posted.review_url().url()
                            ),
                        );
                        if let Some(warning) = posted.save_warning() {
                            self.sidebar
                                .notify(Level::Warn, format!("{target}: {warning}"));
                        }
                    }
                    Ok(ReviewPostOutcome::HeadMoved(moved)) => {
                        if !modal_matches {
                            self.sidebar.notify(
                                Level::Warn,
                                format!(
                                    "Post comments on {target} stopped: PR head moved ({} -> {}); nothing posted",
                                    luned::review_post::short_sha(moved.reviewed()),
                                    luned::review_post::short_sha(moved.live()),
                                ),
                            );
                        }
                    }
                    Ok(ReviewPostOutcome::Changed) => {
                        if !modal_matches {
                            self.sidebar.notify(
                                Level::Warn,
                                format!(
                                    "Post comments on {target} stopped: review.json changed since inspection; nothing posted"
                                ),
                            );
                        }
                    }
                    Err(ReviewUnposted::Refused(why)) => {
                        self.sidebar.notify(
                            Level::Error,
                            format!("Post comments on {target} refused: {why}"),
                        );
                    }
                    Err(ReviewUnposted::InDoubt(why)) => {
                        self.sidebar.notify(
                            Level::Error,
                            format!("Post comments on {target} may have succeeded: {why}"),
                        );
                    }
                }
                let marked_posted = matches!(
                    &outcome,
                    Ok(ReviewPostOutcome::Posted(_)) | Err(ReviewUnposted::InDoubt(_))
                );
                if let Some(Over::ReviewPost(post)) = &mut self.over
                    && post.number() == number
                {
                    post.posted(outcome);
                }
                if marked_posted {
                    let _ = self.sync_review_findings(true);
                }
                true
            }
            Event::Picker { number, heard } => {
                if let Some(Over::Picker(picker)) = &mut self.over
                    && picker.number() == number
                {
                    let did = picker.heard(heard);
                    self.picked(did, now);
                    true
                } else {
                    false
                }
            }
            Event::Spoken { number, spoken } if self.hears_hands_free(number) => {
                self.hands_free_spoken(spoken, now)
            }
            Event::TalkSent(sent) => {
                self.hands_free.talk.sent(sent.is_ok(), now.steady);
                if let Err(why) = sent {
                    let why = format!("talk: what you said was not sent: {why}");
                    self.notice_at(Level::Error, why, now);
                }
                true
            }
            Event::Spoken { number, spoken } => {
                if let Some(Over::Dictation(dictation, _)) = &mut self.over
                    && dictation.number() == number
                {
                    if let Some(dictated) = dictation.spoken(spoken, now.steady) {
                        self.undictate(Some(dictated), now.system);
                    } else {
                        self.hold_aloud();
                    }
                    true
                } else {
                    false
                }
            }
            Event::Nameable { number, skills } => {
                let mut dirty = false;
                if let Err(why) = &skills {
                    self.sidebar.notify(Level::Error, why.clone());
                    dirty = true;
                }
                if let Some(Over::Dictation(dictation, _)) = &mut self.over
                    && dictation.number() == number
                {
                    if let Some(dictated) = dictation.found(skills) {
                        self.undictate(Some(dictated), now.system);
                    }
                    dirty = true;
                }
                dirty
            }
            Event::Fetched(fetched) => self.fetched(&fetched),
            Event::Voiced { number, ended } => {
                if let Some(why) = self
                    .aloud
                    .as_mut()
                    .and_then(|aloud| aloud.ended(number, ended))
                {
                    self.sidebar.notify(Level::Error, why);
                    true
                } else {
                    false
                }
            }
            Event::VoiceFetched(fetched) => {
                if let Some(why) = self
                    .aloud
                    .as_mut()
                    .and_then(|aloud| aloud.fetch_went(fetched))
                {
                    self.sidebar.notify(Level::Error, why);
                    true
                } else {
                    false
                }
            }
            Event::ReadAloud {
                voiced,
                from,
                selected,
            } => self.read_for(voiced, from, |aloud| aloud.key(Some(&selected))),
            Event::ReadBrief {
                voiced,
                from,
                brief,
            } => self.read_for(voiced, from, |aloud| aloud.brief(&brief)),
            Event::StopAloud(voiced) => {
                assert!(
                    self.desktop.reads_aloud(),
                    "only the lune that holds the voice lock stops reading for another window"
                );
                self.aloud(voiced).press(aloud::Button::Stop);
                false
            }
            Event::News => self.sidebar.reread(now.system) && self.sidebar_changed(),
            Event::Agent => self.sidebar.reagent(),
        };
        if relists {
            self.relist();
        }
        dirty |= self.leave_gone_making(now.system);
        dirty |= self.settle();
        if dirty {
            self.pacing.mark_dirty();
        }
        self.assert_visual_invariants();
    }

    fn right_target(&self) -> RightTarget {
        match self.pane.right() {
            None | Some(Right::Making(_)) => RightTarget::None,
            Some(Right::Home(shown)) => RightTarget::Home {
                on: shown.on.clone(),
                project: shown.project,
            },
            Some(Right::Worktree(viewed)) => RightTarget::Worktree {
                on: viewed.machine().clone(),
                worktree: viewed.worktree(),
                focused: viewed.focused_view(),
            },
        }
    }

    fn record_usage(&mut self, wall: SystemTime) {
        let target = self.right_target();
        let live = self.sidebar.live_subscriptions(target.machine(), wall);
        self.heard_subscriptions.hear(live);
    }

    fn mode(&self) -> statusbar::Mode {
        if self.over.is_some()
            || self.overlay() != PanelOverlay::None
            || self.sidebar.floating().is_some()
        {
            return statusbar::Mode::Normal;
        }
        match self.pane.focus_state() {
            PaneFocus::Sidebar => statusbar::Mode::Normal,
            PaneFocus::Normal => {
                if self.viewed().is_some_and(Viewed::visual_selecting) {
                    statusbar::Mode::Visual
                } else {
                    statusbar::Mode::Normal
                }
            }
            PaneFocus::Insert(InsertTarget::Terminal(view)) if self.locked.contains(&view) => {
                statusbar::Mode::Locked
            }
            PaneFocus::Insert(_) => statusbar::Mode::Insert,
        }
    }

    fn key_route(&self) -> KeyRoute {
        if self.over.is_some()
            || self.overlay() != PanelOverlay::None
            || self.sidebar.floating().is_some()
            || self.sidebar.pressed()
        {
            return KeyRoute::Normal;
        }
        match self.pane.focus_state() {
            PaneFocus::Sidebar | PaneFocus::Normal => KeyRoute::Normal,
            PaneFocus::Insert(InsertTarget::Terminal(view)) if self.locked.contains(&view) => {
                KeyRoute::Locked(view)
            }
            PaneFocus::Insert(target) => KeyRoute::Insert(InsertRoute {
                target,
                _no_box: NoBox(()),
            }),
        }
    }

    fn home_focus(&self) -> home::Focus {
        match self.holder() {
            Holder::Terminal(ViewMode::Insert) => home::Focus::Insert,
            Holder::Terminal(ViewMode::Normal) => home::Focus::Normal,
            Holder::Sidebar(_) | Holder::Log(_) | Holder::DiffPanel(_) | Holder::Box(_) => {
                home::Focus::Unfocused
            }
        }
    }

    fn reported_focus(&self) -> Reported {
        match self.holder() {
            Holder::Box(Over::Dictation(_, Where::Session(_))) => Reported::Focused,
            Holder::Terminal(_) => match self.mode() {
                statusbar::Mode::Insert | statusbar::Mode::Locked => Reported::Focused,
                statusbar::Mode::Normal | statusbar::Mode::Visual => Reported::Unfocused,
            },
            Holder::Sidebar(_)
            | Holder::Log(_)
            | Holder::DiffPanel(_)
            | Holder::Box(
                Over::Brief(_)
                | Over::Ask(_)
                | Over::Issue(_)
                | Over::Ack(_)
                | Over::ReviewPost(_)
                | Over::PastReviews(_)
                | Over::Picker(_)
                | Over::Forwards(_)
                | Over::Update(_)
                | Over::Dictation(..),
            ) => Reported::Unfocused,
        }
    }

    fn right_insert_target(&self) -> Option<InsertTarget> {
        self.pane.insert_target()
    }

    fn focused_terminal_view(&self) -> Option<LockedView> {
        match self.right_insert_target() {
            Some(InsertTarget::Terminal(view)) => Some(view),
            Some(InsertTarget::AwaitingOrUnlaid | InsertTarget::Home(_)) | None => None,
        }
    }

    fn is_focused_view_locked(&self) -> bool {
        self.focused_terminal_view()
            .is_some_and(|view| self.locked.contains(&view))
    }

    fn window_move_mut(&mut self) -> Option<&mut WindowMove> {
        if !matches!(self.key_route(), KeyRoute::Normal)
            || self.over.is_some()
            || self.sidebar.floating().is_some()
            || self.sidebar.pressed()
        {
            return None;
        }
        Some(&mut self.window_move)
    }

    fn clear_window_moves(&mut self) {
        self.window_move = WindowMove::Idle;
    }

    #[cfg(test)]
    fn window_move(&self) -> WindowMove {
        if !matches!(self.key_route(), KeyRoute::Normal)
            || self.over.is_some()
            || self.sidebar.floating().is_some()
            || self.sidebar.pressed()
        {
            return WindowMove::Idle;
        }
        self.window_move
    }

    fn prune_locked(&mut self) {
        if self.locked.is_empty() {
            return;
        }
        let current = self.focused_terminal_view();
        let projected = &self.projected;
        let configured = &self.configured_remotes;
        self.locked.prune(|locked| {
            if current.as_ref() == Some(locked) {
                return true;
            }
            match projected.terminal_presence(&locked.on, locked.worktree, locked.view) {
                TerminalPresence::Present => true,
                TerminalPresence::Absent => false,
                TerminalPresence::Unknown => match &locked.on {
                    Machine::Local => true,
                    Machine::Remote(destination) => configured.contains(destination),
                },
            }
        });
    }

    fn lock_view(&mut self, view: LockedView) -> LockOutcome {
        if self.locked.try_lock(view.clone()) == LockOutcome::Locked {
            return LockOutcome::Locked;
        }
        self.prune_locked();
        match self.locked.try_lock(view) {
            LockOutcome::Locked => LockOutcome::Locked,
            LockOutcome::Full => {
                self.sidebar.notify(
                    Level::Warn,
                    "locked view limit reached; unlock one first".to_owned(),
                );
                LockOutcome::Full
            }
        }
    }

    fn status_bar_snapshot(&self, wall: SystemTime) -> statusbar::Snapshot {
        let target = self.right_target();
        let focus = if self.pane.is_sidebar() {
            statusbar::BarFocus::Sidebar
        } else {
            statusbar::BarFocus::View {
                mode: self.mode(),
                collapsed: self.pane.collapsed(),
            }
        };
        let mut snapshot = self.sidebar.status_bar(
            &target,
            &self.heard_subscriptions,
            self.hardware.used(target.machine()),
            focus,
            wall,
        );
        snapshot.update = self.updates.mark();
        snapshot.talk = self.hands_free.talk.mark();
        if let Machine::Remote(destination) = target.machine() {
            snapshot.forwards = self
                .active_forwards
                .iter()
                .filter(|forward| forward.destination == *destination)
                .map(|forward| forward.local_port)
                .collect();
        }
        snapshot
    }

    fn sidebar_changed(&self) -> bool {
        let Some(painted) = self.pacing.clean() else {
            return false;
        };
        painted.sidebar_view != self.sidebar.view()
    }

    fn chrome_changed(&self, wall: SystemTime) -> bool {
        let Some(painted) = self.pacing.clean() else {
            return false;
        };
        painted.sidebar_view != self.sidebar.view()
            || painted.status_bar != self.status_bar_snapshot(wall)
    }

    fn relist(&mut self) {
        let Some(Over::Picker(picker)) = &mut self.over else {
            return;
        };
        picker.refresh_ran(|on, session, key| self.sidebar.ran_in(on, session, key));
        picker.listed(self.sidebar.listing());
    }

    fn wait(&self, now: Moment) -> Duration {
        let painted = match &self.pacing {
            Pacing::Unpainted => return Duration::ZERO,
            Pacing::Drawn {
                dirty: true,
                painted,
            } => {
                assert!(
                    now.steady >= painted.at.steady,
                    "steady clock does not move backward"
                );
                return (painted.at.steady + FRAME_INTERVAL).saturating_duration_since(now.steady);
            }
            Pacing::Drawn {
                dirty: false,
                painted,
            } => {
                assert!(
                    now.steady >= painted.at.steady,
                    "steady clock does not move backward"
                );
                painted
            }
        };
        let mut wait = TICK;
        if let Some(due) = self.sidebar.scroll_due(now.steady) {
            wait = wait.min(due.saturating_duration_since(now.steady));
        }
        if let Some(next) = painted.cadence.wait(painted.at, now) {
            wait = wait.min(next);
        }
        if let Some(due) = self.due(now) {
            wait = wait.min(due.saturating_duration_since(now.steady));
        }
        assert!(
            wait <= TICK,
            "event wait stays bounded by the tick interval"
        );
        wait
    }

    fn due(&self, now: Moment) -> Option<Instant> {
        let picker = match &self.over {
            Some(Over::Picker(picker)) => picker.due(),
            _ => None,
        };
        let shows = self.sidebar.due(now);
        let home = self.home().and_then(Home::due);
        picker
            .into_iter()
            .chain(self.alerts.due())
            .chain(self.hardware.due())
            .chain(self.updates.due())
            .chain(self.hands_free.talk.due())
            .chain(shows)
            .chain(home)
            .min()
    }

    fn tick(&mut self, now: Moment) {
        self.last_moment = now;
        self.sidebar.clock(now);
        let mut dirty = self.ticked(now.steady);
        self.alerting(now.steady);
        dirty |= self.sidebar.ticked(now, self.focused);
        dirty |= self.sync_aloud();
        dirty |= self.sync_hands_free(now);
        dirty |= self.sync_tabs();
        if let Some(painted) = self.pacing.clean()
            && painted.cadence.due(painted.at, now)
        {
            dirty = true;
        }
        if dirty {
            self.pacing.mark_dirty();
        }
        self.assert_visual_invariants();
    }

    #[must_use]
    fn sync_aloud(&mut self) -> bool {
        self.sidebar.aloud(self.aloud_shown())
    }

    #[must_use]
    fn sync_tabs(&mut self) -> bool {
        let Some(Right::Worktree(right)) = self.pane.right() else {
            self.tabs_synced = None;
            return false;
        };
        let viewed = right.number();
        let on = right.machine();
        let worktree = right.worktree();
        let projected_revision = self.projected_revision;
        let titles_revision = self.sidebar.view_titles_revision();
        if let Some(synced) = &self.tabs_synced
            && synced.viewed == viewed
            && synced.on == *on
            && synced.worktree == worktree
            && synced.projected_revision == projected_revision
            && synced.titles_revision == titles_revision
        {
            return false;
        }
        let on = on.clone();
        let tabs = self.projected.tabs(&on, worktree);
        let titles = self.sidebar.view_titles(&on, worktree);
        let changed = self
            .pane
            .with_viewed_mut(|right| right.tabs(tabs, titles))
            .unwrap_or(false);
        self.tabs_synced = Some(SyncedTabs {
            viewed,
            on,
            worktree,
            projected_revision,
            titles_revision,
        });
        changed
    }

    fn hover(&self) -> Hover {
        let Some(pointer) = self.pointer else {
            return Hover {
                link: None,
                drawn: DrawnHover::None,
                aloud: None,
                bar: None,
            };
        };
        let (_, right, _) = self.areas();
        let covered = self.covered();
        let spot = (!covered && right.contains(pointer)).then(|| attached::Spot {
            row: pointer.y - right.y,
            column: pointer.x - right.x,
        });
        let link = spot.and_then(|spot| self.viewed().and_then(|viewed| viewed.pointed(spot)));
        let bar = (!covered)
            .then(|| self.drawn_bar_links.hovered(pointer))
            .flatten();
        Hover {
            link,
            drawn: self.drawn.hovered(pointer),
            aloud: self.drawn_aloud.hovered(pointer),
            bar,
        }
    }

    fn alerting(&mut self, now: Instant) {
        let here = self.sidebar.whereabouts();
        let mine = if self.focused {
            self.alerts.at(here.as_ref())
        } else {
            Vec::new()
        };
        self.desktop.looking(&mine);
        let mut looked = self.desktop.looks();
        looked.extend(mine);
        let mut acts = self.alerts.looked(&looked);
        acts.extend(self.alerts.ticked(now));
        self.alert(acts);
    }

    fn focus_alerts(&mut self) {
        let acts = self
            .alerts
            .focus(self.focused || self.desktop.other_focus() == desktop::OtherFocus::Focused);
        self.alert(acts);
    }

    fn alert(&mut self, acts: Vec<alerts::Act>) {
        for act in acts {
            match act {
                alerts::Act::Read(due) => self.queue_effect(Effect::ReadAlert(due)),
                alerts::Act::Close(key) => self.desktop.close(key),
            }
        }
    }

    #[must_use]
    fn clicked(&mut self, key: &alerts::Key, now: SystemTime) -> bool {
        let Some(place) = self.alerts.clicked(key) else {
            return false;
        };
        self.desktop.close(key.clone());
        if self.desktop.hand(key) {
            return false;
        }
        self.queue_effect(Effect::RaiseWindow(self.title.clone()));
        if let Navigated::Shown = self.go(&key.on, &Place::View(place), now) {
            self.enter_insert(now);
        }
        true
    }

    fn goes(&mut self, going: peers::Goes, now: SystemTime) -> bool {
        if self.desktop.hand_goes(&going) {
            return false;
        }
        if !self.sidebar.hears_luned() {
            self.unheard_goes = Some(going);
            return false;
        }
        let Some(place) = self.sidebar.place_of(&going) else {
            self.sidebar.notify(
                Level::Warn,
                "the tray asked for a worktree or view this sidebar no longer lists".to_owned(),
            );
            return true;
        };
        self.queue_effect(Effect::RaiseWindow(self.title.clone()));
        if let Navigated::Shown = self.go(&going.on, &place, now) {
            self.enter_insert(now);
        }
        true
    }

    #[must_use]
    fn ticked(&mut self, now: Instant) -> bool {
        enum TickOutcome {
            Lost(String),
            AskWork,
            None,
        }
        if let Some(Over::Picker(picker)) = &mut self.over {
            picker.ticked(now);
        }
        self.ask_picker();
        let mut dirty = false;
        let outcome = self
            .pane
            .with_right_mut(|right| match right {
                Right::Worktree(right) => match right.ticked() {
                    Ok(()) => TickOutcome::None,
                    Err(why) => TickOutcome::Lost(lost_layout(&why)),
                },
                Right::Home(_) => TickOutcome::AskWork,
                Right::Making(_) => TickOutcome::None,
            })
            .unwrap_or(TickOutcome::None);
        match outcome {
            TickOutcome::Lost(why) => {
                self.sidebar.notify(Level::Error, why);
                dirty = true;
            }
            TickOutcome::AskWork => self.ask_work(now),
            TickOutcome::None => {}
        }
        self.ask_hardware(now);
        self.ask_builds(now);
        self.ask_reviews(now, false);
        dirty
    }

    fn ask_builds(&mut self, now: Instant) {
        let mut wanted = vec![Machine::Local];
        let reached = self.work.reached().into_iter();
        wanted.extend(reached.filter(|on| *on != Machine::Local));
        for on in self.updates.ask(&wanted, now) {
            self.queue_effect(Effect::Builds { on });
        }
    }

    fn update_once_idle(&mut self) {
        if let Some((on, _)) = &self.mux_when_idle
            && self.no_agent_works(on)
            && let Some((on, plan)) = self.mux_when_idle.take()
        {
            self.update_now(on, plan);
        }
    }

    fn no_agent_works(&self, on: &Machine) -> bool {
        let machine = self.work.machines.iter().find(|work| work.on == *on);
        machine.is_some_and(|work| {
            work.agents
                .iter()
                .all(|agent| agent.state != dashboard::State::Working)
        })
    }

    fn open_update(&mut self, wall: SystemTime) {
        let modal = update::Modal::open(self.updates.items());
        self.give(self.pane.side(), Some(Over::Update(modal)), wall);
    }

    fn updated(&mut self, keyed: update::Keyed, wall: SystemTime) {
        match keyed {
            update::Keyed::Nothing => {}
            update::Keyed::Close => self.give(self.pane.side(), None, wall),
            update::Keyed::Update { plan, on, idle } => {
                self.give(self.pane.side(), None, wall);
                if idle && !self.no_agent_works(&on) {
                    let place = on
                        .destination()
                        .map_or_else(String::new, |destination| format!(" on {destination}"));
                    self.sidebar.notify(
                        Level::Info,
                        format!(
                            "lune-mux{place} updates once no agent works, while this lune is open"
                        ),
                    );
                    self.mux_when_idle = Some((on, *plan));
                    return;
                }
                self.update_now(on, *plan);
            }
        }
    }

    fn update_now(&mut self, on: Machine, plan: update::Plan) {
        if on == Machine::Local && plan.has(update::Program::Lune) {
            let worktree = match self.right_target() {
                RightTarget::Worktree {
                    on: Machine::Local,
                    worktree,
                    ..
                } => Some(worktree),
                _ => None,
            };
            match update::Restart::of(&plan, worktree, self.dir.clone()) {
                Some(restart) => {
                    self.restart = Some(restart);
                    if !self.quit_asked {
                        self.quit_asked = true;
                    }
                }
                None => self.sidebar.notify(
                    Level::Error,
                    "no installed lune says where it is, so this one does not restart".to_owned(),
                ),
            }
            return;
        }
        self.queue_effect(Effect::Update { on, plan });
    }

    fn ask_reviews(&mut self, now: Instant, at_once: bool) {
        let listing = &mut self.reviews_listing;
        if listing.in_flight {
            return;
        }
        let recent = listing
            .asked
            .is_some_and(|asked| now.saturating_duration_since(asked) < REVIEWS_EVERY);
        if recent && !at_once {
            return;
        }
        let Some(Ok(state_dir)) = self.state_folder.as_ref().map(state::Folder::root) else {
            return;
        };
        let state_dir = state_dir.to_path_buf();
        listing.asked = Some(now);
        listing.in_flight = true;
        self.queue_effect(Effect::ListReviews(state_dir));
    }

    fn heard_reviews(&mut self, listed: Result<Vec<SavedReview>, String>) -> bool {
        let listing = &mut self.reviews_listing;
        assert!(listing.in_flight, "only an asked listing is heard");
        assert!(listing.asked.is_some(), "a listing in flight was asked");
        listing.in_flight = false;
        match listed {
            Ok(saved) => {
                listing.failed = None;
                self.sidebar.reviews_listed(saved);
                true
            }
            Err(why) if listing.failed.as_ref() == Some(&why) => false,
            Err(why) => {
                listing.failed = Some(why.clone());
                self.sidebar
                    .notify(Level::Warn, format!("reviews are not listed: {why}"));
                true
            }
        }
    }

    fn ask_hardware(&mut self, now: Instant) {
        let target = self.right_target();
        let mut wanted = vec![target.machine().clone()];
        if self.viewed().is_some_and(Viewed::has_dashboard) {
            let reached = self.work.reached().into_iter();
            wanted.extend(reached.filter(|on| on != target.machine()));
        }
        for on in self.hardware.ask(&wanted, now) {
            self.queue_effect(Effect::Hardware { on });
        }
    }

    fn ask_picker(&mut self) {
        let asks = if let Some(Over::Picker(picker)) = &mut self.over {
            let number = picker.number();
            picker
                .asks()
                .into_iter()
                .map(|ask| Effect::Picker { number, ask })
                .collect()
        } else {
            Vec::new()
        };
        for effect in asks {
            self.queue_effect(effect);
        }
    }

    #[must_use]
    fn settle(&mut self) -> bool {
        self.ask_picker();
        let tabs_changed = self.sync_tabs();
        if tabs_changed {
            let _ = self.sync_flash_tiles(self.layout().views);
        }
        let dirty = self.sync_aloud() | tabs_changed;
        self.tell();
        dirty
    }

    #[must_use]
    fn input(&mut self, input: Input, now: Moment) -> bool {
        let heard = match &input {
            Input::Key(key) => key.kind != KeyEventKind::Release,
            Input::Mouse(mouse) => mouse.kind != MouseEventKind::Moved,
            Input::Paste(_) | Input::FocusGained | Input::FocusLost => true,
            Input::Resize(..) => false,
        };
        if heard {
            self.inputs += 1;
            if !matches!(input, Input::Key(_)) {
                self.left_insert = None;
            }
        }
        match input {
            Input::Key(key) => self.key(&key, now),
            Input::Mouse(mouse) => {
                let moved = mouse.kind == MouseEventKind::Moved;
                let hover_before = moved.then(|| self.hover());
                let was_pressed = self.sidebar.pressed()
                    || matches!(self.held, Held::Edge { .. })
                    || self.ask_pressed();
                self.mouse(mouse, now);
                !moved || was_pressed || Some(self.hover()) != hover_before
            }
            Input::Paste(text) => match &mut self.over {
                Some(Over::Ask(ask)) => {
                    ask.paste(&text);
                    true
                }
                Some(Over::Issue(issue)) => {
                    issue.paste(&text);
                    true
                }
                Some(Over::Ack(ack)) => {
                    ack.paste(&text);
                    true
                }
                Some(Over::Picker(picker)) => {
                    picker.paste(&text);
                    true
                }
                Some(
                    Over::Brief(_)
                    | Over::ReviewPost(_)
                    | Over::PastReviews(_)
                    | Over::Forwards(_)
                    | Over::Update(_)
                    | Over::Dictation(..),
                ) => false,
                None => {
                    let left = self.sidebar.leave_floating_waiting().left();
                    assert!(
                        !self.sidebar.floating_waits(),
                        "no waiting floating menu remains open before paste"
                    );
                    if left {
                        assert!(
                            !matches!(self.holder(), Holder::Sidebar(Holding::Afloat)),
                            "leaving a waiting floating menu releases the floating hold"
                        );
                    }
                    let no_box = NoBox(());
                    match self.open_holder(no_box) {
                        OpenHolder::Sidebar(_) => {
                            let asked = self.sidebar.paste(&text, now.system);
                            self.follow(asked, now);
                            self.assert_flash_peek_invariant();
                            true
                        }
                        OpenHolder::Terminal(_)
                            if self.pane.right().and_then(Right::making).is_some() =>
                        {
                            self.paste_beside_making(&text, now) | left
                        }
                        OpenHolder::Terminal(_)
                            if matches!(
                                self.mode(),
                                statusbar::Mode::Insert | statusbar::Mode::Locked
                            ) =>
                        {
                            self.paste(&text) | left
                        }
                        OpenHolder::Terminal(_)
                            if self
                                .viewed()
                                .is_some_and(|v| v.reviews() || v.showing_findings()) =>
                        {
                            self.paste(&text) | left
                        }
                        OpenHolder::Terminal(ViewMode::Normal) => {
                            let pasted = self
                                .pane
                                .with_viewed_mut(|right| right.visual_paste(&text))
                                .unwrap_or(false);
                            pasted | left
                        }
                        OpenHolder::Terminal(_) | OpenHolder::Log(_) | OpenHolder::DiffPanel(_) => {
                            left
                        }
                    }
                }
            },
            Input::FocusGained => self.focus_window(true),
            Input::FocusLost => self.focus_window(false),
            Input::Resize(columns, rows) => {
                self.resize_frame(Rect::new(0, 0, columns, rows), now.system);
                true
            }
        }
    }

    #[must_use]
    fn key(&mut self, key: &KeyEvent, now: Moment) -> bool {
        let left_insert = if key.kind == KeyEventKind::Release {
            None
        } else {
            self.left_insert.take()
        };
        let key = self.repeats.read(*key, now.steady);
        let key = &self.aloud_repeats.read(key, now.steady);
        if let Some(Over::Dictation(dictation, _)) = &mut self.over {
            return match dictation.key(key, now.steady) {
                dictation::Keyed::Nothing => false,
                dictation::Keyed::Changed => true,
                dictation::Keyed::Close => {
                    self.undictate(None, now.system);
                    true
                }
                dictation::Keyed::Dictate => {
                    self.undictate(None, now.system);
                    self.dictate(now);
                    true
                }
            };
        }
        let Some(pressed) = PressedKey::parse(*key) else {
            return false;
        };
        if let Some(left) = left_insert
            && self.esc_again(&left, &pressed, now)
        {
            return true;
        }
        let press_kind = pressed.kind();
        let chord = pressed.chord();
        if self.over.is_some() {
            if chord == dictation::KEY {
                if press_kind == PressKind::Repeat {
                    return false;
                }
                if self.dictate(now) {
                    return true;
                }
            }
            if chord == aloud::KEY {
                if press_kind == PressKind::Repeat {
                    return false;
                }
                return self.read_aloud();
            }
            match &mut self.over {
                Some(Over::Ask(ask)) => {
                    match ask.key(&pressed) {
                        Keyed::Nothing => {}
                        Keyed::Send => self.converse(),
                        Keyed::Dismiss => {
                            self.give(self.pane.side(), None, now.system);
                        }
                    }
                    return true;
                }
                Some(Over::Issue(issue)) => {
                    let number = issue.number();
                    match issue.key(key) {
                        issue::Keyed::Nothing => {}
                        issue::Keyed::Draft => self.draft_issue(),
                        issue::Keyed::CancelDraft(attempt) => {
                            self.effects.cancel_issue_draft(number, attempt);
                        }
                        issue::Keyed::File => self.file_issue(now.system),
                        issue::Keyed::Close => self.close_issue(now.system),
                    }
                    return true;
                }
                Some(Over::Ack(ack)) => {
                    match ack.key(key) {
                        ack::Keyed::Nothing => {}
                        ack::Keyed::Post => self.post_ack(),
                        ack::Keyed::Yank(url) => self.yank(Some(url)),
                        ack::Keyed::Close => self.give(self.pane.side(), None, now.system),
                    }
                    return true;
                }
                Some(Over::ReviewPost(post)) => {
                    match post.key(key) {
                        review_post::Keyed::Nothing => {}
                        review_post::Keyed::Post(submitting) => {
                            self.queue_effect(Effect::PostReviewComments(submitting));
                        }
                        review_post::Keyed::Yank(url) => {
                            if self.effects.has_room() {
                                self.yank(Some(url));
                                if let Some(Over::ReviewPost(post)) = &mut self.over {
                                    post.mark_yanked();
                                }
                            } else {
                                log::say(
                                    "lune refused an effect because pending effects are at EFFECTS_MAX",
                                );
                            }
                        }
                        review_post::Keyed::Close => self.give(self.pane.side(), None, now.system),
                    }
                    return true;
                }
                Some(Over::PastReviews(picker)) => {
                    match picker.key(key) {
                        PastReviewsOutcome::Continue => {}
                        PastReviewsOutcome::Close => self.give(self.pane.side(), None, now.system),
                        PastReviewsOutcome::Open(saved) => {
                            self.give(self.pane.side(), None, now.system);
                            self.open_saved_review(*saved, now.system);
                        }
                    }
                    return true;
                }
                Some(Over::Picker(picker)) => {
                    let did = picker.key(key);
                    self.picked(did, now);
                    return true;
                }
                Some(Over::Forwards(modal)) => {
                    let keyed = modal.key(key);
                    self.forwarded(keyed, now.system);
                    return true;
                }
                Some(Over::Update(modal)) => {
                    let keyed = modal.key(key);
                    self.updated(keyed, now.system);
                    return true;
                }
                Some(Over::Brief(briefing)) => {
                    if briefing.closes(key) {
                        self.give(self.pane.side(), None, now.system);
                        return true;
                    }
                    return false;
                }
                Some(Over::Dictation(..)) | None => return false,
            }
        }
        let no_box = NoBox(());
        let mut dirty = false;
        match self.sidebar.floating() {
            Some(Floating::Waiting(_)) => {
                if press_kind == PressKind::Repeat {
                    return false;
                }
                if menu::closes(key) {
                    self.sidebar.close_menu();
                    return true;
                }
                if matches!(key.code, KeyCode::Modifier(_)) {
                    return false;
                }
                if self.pane.is_sidebar() {
                    if chord == aloud::KEY {
                        return self.read_aloud();
                    }
                    if !menu::bare(key)
                        && normal_always_chord(chord).is_none()
                        && normal_nav_chord(chord).is_none()
                    {
                        return false;
                    }
                }
                let left = self.sidebar.leave_floating_waiting();
                assert!(left.left(), "a waiting floating menu was left");
                self.clear_window_moves();
                dirty = true;
            }
            Some(Floating::Menu(_)) => {
                if chord == aloud::KEY {
                    if press_kind == PressKind::Repeat {
                        return false;
                    }
                    return self.read_aloud();
                }
                let asked = self.sidebar.key(key, now);
                self.follow(asked, now);
                return true;
            }
            None => {}
        }
        if self.sidebar.pressed() {
            let asked = self.sidebar.key(key, now);
            self.follow(asked, now);
            return true;
        }
        match self.key_route() {
            KeyRoute::Locked(view) => {
                return self.key_locked(&view, &pressed, now.system, dirty);
            }
            KeyRoute::Insert(route) => {
                if chord == dictation::KEY {
                    if press_kind == PressKind::Repeat {
                        return dirty;
                    }
                    if self.dictate(now) {
                        return true;
                    }
                }
                if chord == aloud::KEY {
                    if press_kind == PressKind::Repeat {
                        return dirty;
                    }
                    return self.read_aloud() | dirty;
                }
                return self.key_insert(route, &pressed, now, dirty);
            }
            KeyRoute::Normal => {}
        }
        if chord == dictation::KEY {
            if press_kind == PressKind::Repeat {
                return dirty;
            }
            if self.dictate(now) {
                return true;
            }
        }
        if chord == aloud::KEY {
            if press_kind == PressKind::Repeat {
                return dirty;
            }
            self.clear_window_moves();
            return self.read_aloud() | dirty;
        }
        if let Some(window_move) = self.window_move_mut()
            && *window_move == WindowMove::Pending
        {
            if matches!(key.code, KeyCode::Modifier(_)) {
                return dirty;
            }
            if chord == WINDOW && press_kind == PressKind::Repeat {
                return dirty;
            }
            *window_move = WindowMove::Idle;
            if let Some(direction) = window_direction(key.code, key.modifiers) {
                self.step(direction, no_box, now.system);
            }
            return true;
        }
        match normal_always_chord(chord) {
            Some(NormalAlwaysChord::StopAloud) => return self.stop_aloud() | dirty,
            Some(NormalAlwaysChord::Super(action)) => {
                return self.run_super_chord(action, press_kind, now.system) | dirty;
            }
            None => {}
        }
        let review_searching = matches!(self.open_holder(no_box), OpenHolder::Terminal(_))
            && self.viewed().is_some_and(Viewed::review_searching);
        if review_searching {
            return self.key_to_session(&pressed, now.system) | dirty;
        }
        let visual_typing = matches!(
            self.open_holder(no_box),
            OpenHolder::Terminal(ViewMode::Normal)
        ) && self.viewed().is_some_and(Viewed::visual_typing);
        if visual_typing {
            return self.visual_key(key) | dirty;
        }
        let sidebar_typing = matches!(
            self.open_holder(no_box),
            OpenHolder::Sidebar(Holding::Search | Holding::Flash | Holding::Menu | Holding::Press)
        );
        if !sidebar_typing {
            match normal_nav_chord(chord) {
                Some(NormalNavChord::Window) => {
                    if press_kind == PressKind::Repeat {
                        return dirty;
                    }
                    let _ = self.pane.with_viewed_mut(Viewed::cancel_visual_input);
                    if let Some(window_move) = self.window_move_mut() {
                        *window_move = WindowMove::Pending;
                    }
                    return true;
                }
                Some(NormalNavChord::Step(direction)) => {
                    let _ = self.pane.with_viewed_mut(Viewed::cancel_visual_input);
                    self.step(direction, no_box, now.system);
                    return true;
                }
                Some(NormalNavChord::Resize(change)) => {
                    let _ = self.pane.with_viewed_mut(Viewed::cancel_visual_input);
                    self.resize_view(change, now.system);
                    return true;
                }
                None => {}
            }
        }
        match self.open_holder(no_box) {
            OpenHolder::Sidebar(_) => {
                let asked = self.sidebar.key(key, now);
                self.follow(asked, now);
                true
            }
            OpenHolder::Log(_) => {
                if chord == LEADER {
                    self.open_floating_menu();
                    return true;
                }
                let open = self.log.as_mut().expect("the log holds the keys");
                match open.window.key(key, self.sidebar.notices()) {
                    log_window::Keyed::Nothing => {}
                    log_window::Keyed::Close => {
                        self.log = None;
                        self.sync_overlay_focus(now.system);
                    }
                    log_window::Keyed::Yank(text) => self.yank(Some(text)),
                }
                true
            }
            OpenHolder::DiffPanel(_) => {
                if chord == LEADER {
                    self.open_floating_menu();
                    return true;
                }
                let action = self
                    .diff_panel
                    .as_mut()
                    .expect("the diff panel holds the keys")
                    .panel
                    .key(key);
                match action {
                    DiffPanelAction::None => {}
                    DiffPanelAction::Close => self.close_diff_panel(now.system),
                }
                true
            }
            OpenHolder::Terminal(_) => {
                if self.viewed().is_some_and(Viewed::visual_pending_go) {
                    return self.visual_key(key) | dirty;
                }
                if chord == LEADER {
                    self.open_floating_menu();
                    return true;
                }
                if self
                    .viewed()
                    .is_some_and(|v| v.reviews() || v.showing_findings())
                {
                    return self.key_to_session(&pressed, now.system) | dirty;
                }
                if self.viewed().is_some_and(|right| {
                    right.welcomes()
                        || right.showing_dashboard()
                        || right.focused_sleeping().is_some()
                }) || matches!(self.pane.right(), Some(Right::Making(_)))
                {
                    if key.modifiers.is_empty() && key.code == KeyCode::Char(flash::KEY) {
                        self.open_flash(now.system);
                        return true;
                    }
                    return self.key_to_session(&pressed, now.system) | dirty;
                }
                if key.modifiers.is_empty() {
                    match key.code {
                        KeyCode::Char('i' | 'a') | KeyCode::Enter
                            if press_kind == PressKind::Press =>
                        {
                            self.enter_insert(now.system);
                            return true;
                        }
                        KeyCode::Char(flash::KEY) if press_kind == PressKind::Press => {
                            self.open_flash(now.system);
                            return true;
                        }
                        _ => {}
                    }
                }
                self.visual_key(key) | dirty
            }
        }
    }

    #[must_use]
    fn key_locked(
        &mut self,
        view: &LockedView,
        key: &PressedKey,
        now: SystemTime,
        dirty: bool,
    ) -> bool {
        let chord = key.chord();
        if chord == LOCK {
            if key.kind() == PressKind::Repeat {
                return dirty;
            }
            let unlocked = self.locked.unlock(view);
            assert!(unlocked, "locked route holds a locked view");
            return true;
        }
        if let Some(action) = super_chord(chord) {
            return self.run_super_chord(action, key.kind(), now) | dirty;
        }
        self.key_to_session(key, now) | dirty
    }

    #[must_use]
    fn key_insert(
        &mut self,
        route: InsertRoute,
        key: &PressedKey,
        moment: Moment,
        dirty: bool,
    ) -> bool {
        let now = moment.system;
        let chord = key.chord();
        if chord == NORMAL {
            if key.kind() == PressKind::Repeat {
                return dirty;
            }
            if let InsertTarget::Home(home_key) = &route.target
                && let Some(turn) = self.homes.shown_mut(home_key).stop_turn(&mut self.asks)
            {
                self.effects.cancel_ask(turn);
                return true;
            }
            self.leave_insert_to_sidebar(route, moment);
            return true;
        }
        if chord == LOCK {
            if key.kind() == PressKind::Repeat {
                return dirty;
            }
            if let InsertTarget::Terminal(view) = route.target {
                let _ = self.lock_view(view);
                return true;
            }
        }
        if let Some(action) = super_chord(chord) {
            return self.run_super_chord(action, key.kind(), now) | dirty;
        }
        if chord == images::KEY {
            match self.key_for_image(key.event()) {
                ImageKey::Handled => return dirty,
                ImageKey::Refused => return true,
                ImageKey::Unhandled => {}
            }
        }
        self.key_to_session(key, now) | dirty
    }

    fn open_floating_menu(&mut self) {
        assert!(
            self.over.is_none(),
            "no box is open when floating menu opens"
        );
        self.clear_window_moves();
        let _ = self.pane.with_viewed_mut(Viewed::cancel_visual_input);
        self.let_go_chrome();
        self.sidebar.float_menu(self.context());
        assert!(
            matches!(self.sidebar.floating(), Some(Floating::Menu(_))),
            "open_floating_menu opens a floating menu"
        );
    }

    #[must_use]
    fn visual_key(&mut self, key: &KeyEvent) -> bool {
        assert!(
            matches!(self.key_route(), KeyRoute::Normal),
            "visual keys only dispatch on the Normal route"
        );
        assert!(
            matches!(self.holder(), Holder::Terminal(_)),
            "visual keys only dispatch when a terminal view holds keys"
        );
        let Some(keyed) = self.pane.with_viewed_mut(|right| right.visual_key(key)) else {
            return false;
        };
        match keyed {
            VisualKeyed::Ignored => false,
            VisualKeyed::Changed => true,
            VisualKeyed::Copied(excerpt) => {
                self.copy_excerpt(excerpt);
                true
            }
            VisualKeyed::NothingToCopy => {
                self.sidebar.notify(Level::Info, NOTHING_TO_YANK.to_owned());
                true
            }
            VisualKeyed::Note(note) => {
                self.sidebar.notify(Level::Warn, note);
                true
            }
            VisualKeyed::Tab(order) => {
                self.with_shown(|right| right.step_tab(order));
                true
            }
        }
    }

    fn assert_visual_invariants(&self) {
        if matches!(
            self.pane.side(),
            SplitSide::Sidebar(_)
                | SplitSide::Session(ViewMode::Insert)
                | SplitSide::Collapsed(ViewMode::Insert)
        ) {
            assert!(
                !self.viewed().is_some_and(Viewed::visual_selecting),
                "visual selection only exists in Normal on a terminal view"
            );
            assert!(
                !self.viewed().is_some_and(Viewed::visual_typing),
                "visual search or flash only exists in Normal on a terminal view"
            );
            assert!(
                !self.viewed().is_some_and(Viewed::visual_pending_go),
                "visual pending g only exists in Normal on a terminal view"
            );
        }
        let overlay_open = self.over.is_some()
            || self.overlay() != PanelOverlay::None
            || self.sidebar.floating().is_some();
        if overlay_open {
            assert!(
                !self.viewed().is_some_and(Viewed::visual_typing),
                "visual search or flash closes when an overlay opens"
            );
            assert!(
                !self.viewed().is_some_and(Viewed::visual_pending_go),
                "visual pending g cancels when an overlay opens"
            );
        }
    }

    fn sync_visual(&mut self, on_exit: VisualExit) -> bool {
        let side = self.pane.side();
        let overlay_open = self.over.is_some()
            || self.overlay() != PanelOverlay::None
            || self.sidebar.floating().is_some();
        let sync = match side {
            SplitSide::Sidebar(_) => VisualSync::Inactive(VisualExit::KeepScroll),
            SplitSide::Session(ViewMode::Insert) | SplitSide::Collapsed(ViewMode::Insert) => {
                VisualSync::Inactive(on_exit)
            }
            SplitSide::Session(ViewMode::Normal) | SplitSide::Collapsed(ViewMode::Normal) => {
                if overlay_open {
                    VisualSync::ActiveUnderOverlay
                } else {
                    VisualSync::Active
                }
            }
        };
        let Some(changed) = self.pane.with_viewed_mut(|right| right.sync_visual(sync)) else {
            return false;
        };
        self.assert_visual_invariants();
        changed
    }

    #[must_use]
    fn run_super_chord(&mut self, action: SuperChord, kind: PressKind, now: SystemTime) -> bool {
        match action {
            SuperChord::Picker(list) => {
                self.open_picker(list, now);
                assert!(
                    matches!(self.over, Some(Over::Picker(_))),
                    "opening a picker sets Over::Picker"
                );
                true
            }
            SuperChord::Revive => {
                if kind == PressKind::Repeat {
                    return false;
                }
                self.revive_view();
                true
            }
        }
    }

    fn open_picker(&mut self, list: List, now: SystemTime) {
        self.pickers += 1;
        let aim = match (list, self.pane.side()) {
            (List::Projects | List::Actions, SplitSide::Sidebar(_)) => self.sidebar.on_header(),
            _ => None,
        };
        let aim = aim.unwrap_or_default();
        let (listing, palette) = (self.sidebar.listing(), self.palette());
        let picker = Box::new(Picker::open(self.pickers, list, listing, aim, palette));
        self.give(self.pane.side(), Some(Over::Picker(picker)), now);
    }

    fn swap_focus(&mut self, now: SystemTime) {
        let on_terminal = matches!(
            self.holder(),
            Holder::Terminal(_)
                | Holder::Log(Beneath::Terminal)
                | Holder::DiffPanel(Beneath::Terminal)
        );
        self.give(
            if on_terminal {
                SplitSide::Sidebar(SidebarSide::Pinned)
            } else {
                self.pane.side().session(ViewMode::Insert)
            },
            None,
            now,
        );
    }

    fn toggle_collapse(&mut self, now: SystemTime) {
        if self.pane.is_sidebar_only() {
            return;
        }
        let next = match self.pane.side() {
            SplitSide::Collapsed(mode) => SplitSide::Session(mode),
            SplitSide::Session(mode) => SplitSide::Collapsed(mode),
            SplitSide::Sidebar(_) => SplitSide::Collapsed(ViewMode::Normal),
        };
        self.give(next, None, now);
    }

    fn resize_view(&mut self, change: Growth, now: SystemTime) {
        if self.pane.is_sidebar() {
            self.enter_normal(now);
        }
        let _ = self.pane.with_viewed_mut(|right| right.grow(change));
    }

    fn run_shortcut(&mut self, shortcut: Shortcut, wall: SystemTime) {
        match shortcut {
            Shortcut::Revive => self.revive_view(),
            Shortcut::Worktrees => self.open_picker(List::Worktrees, wall),
            Shortcut::Projects => self.open_picker(List::Projects, wall),
            Shortcut::Agents => self.open_picker(List::Agents, wall),
            Shortcut::ReadAloud => {
                let _ = self.read_aloud();
            }
            Shortcut::StopAloud => {
                let _ = self.stop_aloud();
            }
            Shortcut::Collapse => self.toggle_collapse(wall),
            Shortcut::Swap => self.swap_focus(wall),
            Shortcut::Grow => self.resize_view(Growth::Grow, wall),
            Shortcut::Shrink => self.resize_view(Growth::Shrink, wall),
        }
    }

    fn context(&self) -> menu::Context {
        match self.pane.side() {
            SplitSide::Sidebar(_) => self.sidebar.row_context(),
            SplitSide::Session(_) | SplitSide::Collapsed(_) => match self.pane.right() {
                Some(Right::Home(shown)) => self.sidebar.home_context(&shown.on, shown.project),
                Some(Right::Worktree(viewed)) => {
                    if viewed.reviews() || viewed.showing_findings() {
                        let ctx = self.sidebar.worktree_context();
                        if ctx.worktree_row().is_some() {
                            ctx.with_review_findings(viewed.review_findings_context())
                        } else {
                            ctx
                        }
                    } else if viewed.welcomes() || viewed.showing_dashboard() {
                        self.sidebar.worktree_context()
                    } else if let Some(view) = viewed.focused_sleeping() {
                        self.sidebar.sleeping_context(view)
                    } else {
                        self.sidebar.view_context()
                    }
                }
                Some(Right::Making(shown)) => {
                    menu::Context::of_machine(shown.on.clone(), Origin::Views)
                }
                None => menu::Context::of_machine(Machine::Local, Origin::Views),
            },
        }
    }

    fn palette(&self) -> Palette {
        let context = self.context();
        let agent = self.sidebar.agent_for(&context);
        Palette { context, agent }
    }

    #[must_use]
    fn key_to_session(&mut self, key: &PressedKey, now: SystemTime) -> bool {
        if self.in_talk() {
            self.hush();
        }
        if key.code() == KeyCode::Enter
            && key.modifiers().is_empty()
            && let Some(Right::Worktree(right)) = self.pane.right()
            && let Some(view) = right.focused_sleeping()
        {
            let on = right.machine().clone();
            self.queue_effect(Effect::WakeView { on, view });
            return true;
        }
        let mut leave_making = false;
        let mut home_keyed = home::Keyed::Ignored;
        let inputs = self.inputs;
        let picked = self.sidebar.kept_harness();
        let (heeded, action) = self
            .pane
            .with_right_mut(|right| match right {
                Right::Worktree(right) => right.key(key.event(), inputs),
                Right::Home(shown) => {
                    home_keyed = self.homes.shown_mut(shown).key(
                        key,
                        &mut self.asks,
                        &mut self.ask_turns,
                        picked,
                    );
                    (Heeded::Quiet, ReviewAction::None)
                }
                Right::Making(shown) => {
                    let failed = matches!(self.sidebar.making(shown.menu), Some(Shown::Unmade(_)));
                    let leaves = matches!(
                        key.code(),
                        KeyCode::Esc | KeyCode::Enter | KeyCode::Char('q')
                    );
                    if failed && leaves {
                        leave_making = true;
                    }
                    (Heeded::Quiet, ReviewAction::None)
                }
            })
            .unwrap_or((Heeded::Quiet, ReviewAction::None));
        let home_dirty = match home_keyed {
            home::Keyed::Ignored => false,
            home::Keyed::Changed => true,
            home::Keyed::Send(pending) => {
                self.queue_effect(Effect::Ask(pending));
                true
            }
            home::Keyed::Cancel(turn) => {
                self.effects.cancel_ask(turn);
                true
            }
        };
        if leave_making {
            self.leave_view(now);
            return true;
        }
        let mut dirty = home_dirty | self.heeded(heeded, now);
        dirty |= self.handle_review_action(action, now);
        dirty
    }

    #[must_use]
    fn handle_review_action(&mut self, action: ReviewAction, now: SystemTime) -> bool {
        match action {
            ReviewAction::None => false,
            ReviewAction::Reload => {
                let mut dirty = self.sync_review_findings(true);
                dirty |= self.fetch_diff();
                dirty
            }
            ReviewAction::Explain(excerpt) => {
                self.open_review_ask(&excerpt, true, now);
                true
            }
            ReviewAction::Ask(excerpt) => {
                self.open_review_ask(&excerpt, false, now);
                true
            }
            ReviewAction::Notice(message) => {
                self.sidebar.notify(Level::Error, message);
                true
            }
            ReviewAction::MutateFindings(mutation) => {
                match self.review_mutations.enqueue(mutation) {
                    Enqueued::Run(id, mutation) => {
                        self.queue_effect(Effect::MutateReview { id, mutation });
                    }
                    Enqueued::Waits => {}
                    Enqueued::Full(mutation) => {
                        let refused = Err(REVIEW_MUTATIONS_FULL.to_owned());
                        let _ = self.pane.with_viewed_mut(|right| {
                            right.apply_review_mutation_result(&mutation, &refused)
                        });
                        self.sidebar.notify(
                            Level::Error,
                            mutation.error_kind.format_notice(REVIEW_MUTATIONS_FULL),
                        );
                    }
                }
                true
            }
            ReviewAction::OpenFindings { selected } => {
                self.pending_findings_select = selected.and_then(|id| {
                    self.viewed()
                        .map(|right| (right.machine().clone(), right.worktree(), id))
                });
                self.with_shown(Viewed::findings);
                let _ = self.sync_review_findings(false);
                true
            }
            ReviewAction::JumpToDiff {
                finding_id,
                pr,
                head_sha: _,
            } => {
                let worktree_target = self.viewed().map(|right| {
                    let on = right.machine().clone();
                    let wt_id = right.worktree();
                    let worktree_pr = self
                        .projected
                        .holding(&on, wt_id)
                        .and_then(|(_, wt)| self.sidebar.pull_request_for(&on, &wt.folder))
                        .and_then(|page| GitHubPullPage::from_pull_page(page).ok());
                    (on, wt_id, worktree_pr)
                });
                if let Some((on, wt_id, worktree_pr)) = worktree_target {
                    if worktree_pr.as_ref() != Some(&pr) {
                        self.sidebar.notify(
                            Level::Info,
                            format!(
                                "open worktree for {}{} to jump to this finding in its diff",
                                pr.repository(),
                                pr.number()
                            ),
                        );
                        return true;
                    }
                    self.pending_diff_jump = Some((on, wt_id, finding_id));
                }
                self.with_shown(Viewed::open_or_focus_review);
                let _ = self.maybe_fetch_diff(false);
                let _ = self.sync_review_findings(false);
                true
            }
            ReviewAction::StartFix {
                pr,
                reviewed_head,
                finding_ids,
            } => {
                self.start_fix_for_findings(pr, reviewed_head, finding_ids);
                true
            }
            ReviewAction::PostComments { pr } => {
                self.open_review_post_from_view(pr, now);
                true
            }
            ReviewAction::AckPull { pr } => {
                self.open_ack_from_view(pr, now);
                true
            }
            ReviewAction::FileFollowUp {
                pr,
                review_dir,
                head_sha,
                finding_id,
            } => {
                self.open_followup_issue(pr, review_dir, head_sha, &finding_id, now);
                true
            }
            ReviewAction::Jump(jump) => {
                self.dashboard_jump(jump, now);
                true
            }
        }
    }

    fn show_board(&mut self, wall: SystemTime) {
        if !self.viewed().is_some_and(Viewed::has_dashboard) {
            return;
        }
        let board = dashboard::Board::new(self.work.clone(), &self.hardware, wall);
        let _ = self.pane.with_viewed_mut(|right| right.show_board(&board));
    }

    fn dashboard_jump(&mut self, jump: dashboard::Jump, now: SystemTime) {
        let gone = |on: &Machine| match on {
            Machine::Local => "this machine holds it no more".to_owned(),
            Machine::Remote(destination) => format!("{destination} holds it no more"),
        };
        match jump {
            dashboard::Jump::View { on, worktree, view } => {
                if self.projected.holding(&on, worktree).is_none() {
                    return self.sidebar.notify(Level::Error, gone(&on));
                }
                self.go_worktree(&on, worktree, Some(view), now);
            }
            dashboard::Jump::Worktree { on, worktree } => {
                if self.projected.holding(&on, worktree).is_none() {
                    return self.sidebar.notify(Level::Error, gone(&on));
                }
                self.go_worktree(&on, worktree, None, now);
            }
            dashboard::Jump::Machine(on) => {
                let open = self
                    .projected
                    .projects(&on)
                    .iter()
                    .flat_map(rows::Project::worktrees)
                    .find(|it| !it.views.is_empty())
                    .map(|it| it.id);
                if let Some(worktree) = open {
                    self.go_worktree(&on, worktree, None, now);
                } else {
                    let name = on
                        .destination()
                        .map_or_else(|| self.here_name.clone(), ToString::to_string);
                    self.sidebar
                        .notify(Level::Info, format!("no worktree is open on {name}"));
                }
            }
        }
    }

    #[must_use]
    fn paste(&mut self, text: &str) -> bool {
        self.pane
            .with_right_mut(|right| match right {
                Right::Worktree(right) => right.paste(text),
                Right::Home(shown) => {
                    self.homes.shown_mut(shown).paste(text);
                    true
                }
                Right::Making(_) => false,
            })
            .unwrap_or(false)
    }

    #[must_use]
    fn paste_beside_making(&mut self, text: &str, now: Moment) -> bool {
        assert!(
            matches!(self.holder(), Holder::Terminal(_)),
            "a making's view holds the keys it hands on"
        );
        let is_linear = lune_protocol::linear::LinearIssuePage::parse_link(text).is_some();
        if pull::Work::parse(text, None).is_none() && !is_linear {
            return false;
        }
        self.give(SplitSide::Sidebar(SidebarSide::Pinned), None, now.system);
        let asked = self.sidebar.paste(text, now.system);
        self.follow(asked, now);
        true
    }

    fn tell_focus(&mut self, has: bool) {
        let _ = self.pane.with_viewed_mut(|right| right.focus(has));
    }

    fn viewed(&self) -> Option<&Viewed> {
        match self.pane.right() {
            Some(Right::Worktree(right)) => Some(right),
            Some(Right::Home(_) | Right::Making(_)) | None => None,
        }
    }

    #[cfg(test)]
    fn viewed_mut(&mut self) -> Option<&mut Viewed> {
        self.pane.viewed_mut_for_test()
    }

    fn home(&self) -> Option<&Home> {
        match self.pane.right() {
            Some(Right::Home(shown)) => Some(self.homes.shown(shown)),
            Some(Right::Worktree(_) | Right::Making(_)) | None => None,
        }
    }

    fn ask_work(&mut self, now: Instant) {
        let Some(Right::Home(shown)) = self.pane.right() else {
            return;
        };
        let home = self.homes.shown_mut(shown);
        if home.relist(now) {
            assert!(
                home.fetching(),
                "a home is fetched for only once it asks, and so once at a time"
            );
            let (number, on, project) = (home.number(), home.machine().clone(), home.project());
            self.queue_effect(Effect::Work {
                number,
                on,
                project,
            });
        }
    }

    fn go_home(&mut self, on: &Machine, project: ProjectId, now: SystemTime) {
        self.clear_window_moves();
        let key = home::Key {
            on: on.clone(),
            project,
        };
        if matches!(self.pane.right(), Some(Right::Home(shown)) if *shown == key) {
            return;
        }
        self.unshow_right();
        let mut work = None;
        let asks = &mut self.asks;
        let dropped = self.homes.show(&key, |number| {
            let ask_id = AskId::next(*asks);
            *asks = Some(ask_id);
            let home = Home::new(number, ask_id, key.on.clone(), key.project);
            assert!(
                home.fetching(),
                "a home is fetched for only once it asks, and so once at a time"
            );
            work = Some(Effect::Work {
                number: home.number(),
                on: home.machine().clone(),
                project: home.project(),
            });
            home
        });
        if let Some(effect) = work {
            self.queue_effect(effect);
        }
        if let Some(dropped) = dropped {
            self.dropped_home(&dropped);
        }
        self.replace_right(Right::Home(key));
        let homed = self.name_home();
        let fresh = matches!(homed, Some(Homed::Named { .. } | Homed::Unknown));
        assert!(
            fresh,
            "a home just shown was made now or held while its project was: {homed:?}"
        );
        self.seat(now);
    }

    #[must_use]
    fn name_home(&mut self) -> Option<Homed> {
        let Some(Right::Home(shown)) = self.pane.right() else {
            return None;
        };
        let home = self.homes.shown_mut(shown);
        match self.projected.project(&shown.on, shown.project) {
            Some(project) => {
                let changed = home.named(project.name.as_str(), &project.dir);
                Some(Homed::Named { changed })
            }
            None if gone(&self.projected, home) => Some(Homed::Gone {
                on: shown.on.clone(),
            }),
            None => Some(Homed::Unknown),
        }
    }

    fn replace_right(&mut self, next: Right) {
        let old = self.pane.replace_right(next);
        self.finish_dropped(old);
    }

    fn drop_shown(&mut self) {
        self.unshow_right();
        let old = self.pane.drop_right();
        self.finish_dropped(old);
    }

    fn leave_gone_making(&mut self, wall: SystemTime) -> bool {
        let Some(Right::Making(shown)) = self.pane.right() else {
            return false;
        };
        if let Some(making) = self.sidebar.making(shown.menu) {
            assert_eq!(making.on(), &shown.on, "a making's view is on its machine");
            return false;
        }
        self.leave_view(wall);
        true
    }

    fn show_making(&mut self, menu: MenuId, focus: MakingFocus, wall: SystemTime) {
        let making = self.sidebar.making(menu);
        let on = making.expect("lune shows a making there is").on().clone();
        if self.pane.right().and_then(Right::making) != Some(menu) {
            self.unshow_right();
            self.replace_right(Right::Making(MakingShown { menu, on }));
        }
        assert_eq!(
            self.pane.right().and_then(Right::making),
            Some(menu),
            "the making is shown"
        );
        assert_eq!(
            self.sidebar.making_here(),
            Some(menu),
            "the sidebar marks the making lune shows"
        );
        self.seat(wall);
        match focus {
            MakingFocus::KeepSidebar => {
                let keep = self.pane.side().sidebar_browsing();
                self.give(SplitSide::Sidebar(keep), None, wall);
                assert_eq!(
                    self.pane.side(),
                    SplitSide::Sidebar(keep),
                    "sidebar ShowMaking preserves sidebar side"
                );
                assert_eq!(
                    self.mode(),
                    statusbar::Mode::Normal,
                    "sidebar ShowMaking keeps Normal mode"
                );
                self.sidebar.light_making(menu);
            }
            MakingFocus::TakeRight => self.let_new_view_hold(wall),
        }
    }

    fn let_new_view_hold(&mut self, now: SystemTime) {
        let mode = if self.right_insert_target().is_some() {
            ViewMode::Insert
        } else {
            ViewMode::Normal
        };
        match self.holder() {
            Holder::Terminal(_) | Holder::Sidebar(Holding::Nothing) => {
                self.give(self.pane.side().session(mode), None, now);
                let on_terminal = matches!(self.holder(), Holder::Terminal(_));
                assert!(on_terminal, "the new view takes the keys");
            }
            Holder::Log(_) => {
                self.give(self.pane.side().session(mode), None, now);
                let beneath = matches!(self.holder(), Holder::Log(Beneath::Terminal));
                assert!(beneath, "the new view takes the keys once the log closes");
            }
            Holder::DiffPanel(_) => {
                self.give(self.pane.side().session(mode), None, now);
                let beneath = matches!(self.holder(), Holder::DiffPanel(Beneath::Terminal));
                assert!(
                    beneath,
                    "the new view takes the keys once the diff panel closes"
                );
            }
            Holder::Sidebar(
                Holding::Chord
                | Holding::Search
                | Holding::Flash
                | Holding::Reorder
                | Holding::Menu
                | Holding::Afloat
                | Holding::Press,
            )
            | Holder::Box(_) => {}
        }
    }

    fn unshow_right(&mut self) {
        if let Some(Right::Home(shown)) = self.pane.right() {
            self.homes.shown_mut(shown).unshown();
        }
        if matches!(self.held, Held::Session | Held::WorktreeSelecting) {
            self.held = Held::Nothing;
        }
    }

    fn finish_dropped(&mut self, old: Option<Right>) {
        let shown = self.pane.right().and_then(Right::making);
        let _redrawn_with_the_pane = self.sidebar.shown_making(shown);
        assert_eq!(
            self.sidebar.making_here(),
            shown,
            "the sidebar marks the making lune shows"
        );
        if let Some(Right::Worktree(right)) = old {
            let number = right.number();
            let dropped = self.shown_number_dropped;
            assert!(
                number > dropped,
                "a shown number grows past the last dropped"
            );
            self.shown_number_dropped = number;
        }
        let _ = self.sync_flash_tiles(self.layout().views);
    }

    fn home_pressed(&self) -> bool {
        self.home().is_some_and(Home::pressed)
    }

    fn ask_pressed(&self) -> bool {
        let over = matches!(&self.over, Some(Over::Ask(ask)) if ask.pressed());
        over || self.home_pressed()
    }

    fn unsweep_ask(&mut self) {
        if let Some(Over::Ask(ask)) = &mut self.over {
            ask.unsweep();
        }
        if let Some(Right::Home(shown)) = self.pane.right() {
            self.homes.shown_mut(shown).unsweep();
        }
    }

    fn let_go_ask(&mut self) {
        if let Some(Over::Ask(ask)) = &mut self.over {
            ask.let_go();
        }
        if let Some(Right::Home(shown)) = self.pane.right() {
            self.homes.shown_mut(shown).let_go();
        }
    }

    fn copy_excerpt(&mut self, excerpt: Excerpt) {
        self.clip_after(Clip::Excerpt(excerpt));
    }

    fn dropped_home(&mut self, dropped: &Home) {
        if let Some(turn) = dropped.turning_ask_turn() {
            self.effects.cancel_ask(turn);
            let project = self.projected.project(dropped.machine(), dropped.project());
            let name = project.map_or("a project", |project| project.name.as_str());
            let most = home::KEPT_MAX;
            self.sidebar.notify(
                Level::Warn,
                format!(
                    "lune keeps {most} homes at most: {name}'s went, and its turn's agent ended"
                ),
            );
        }
    }

    fn key_for_image(&mut self, key: &KeyEvent) -> ImageKey {
        let Some(on) = self.sidebar.far_agent() else {
            return ImageKey::Unhandled;
        };
        if desktop::elsewhere() {
            return ImageKey::Unhandled;
        }
        if let Err(busy) = self.image.send(on.clone(), *key, &self.events) {
            self.image_not_pasted(&busy.to_string());
            return ImageKey::Refused;
        }
        ImageKey::Handled
    }

    fn clip(&mut self, clip: Clip) -> bool {
        if !self.effects.has_room() {
            log::say("lune refused an effect because pending effects are at EFFECTS_MAX");
            return false;
        }
        let (bytes, copied) = self.copies.prepare(clip);
        let pushed = self
            .effects
            .try_push(Effect::WriteTerminal(TerminalWrite::Osc52(bytes)));
        assert!(
            pushed.is_ok(),
            "checked effects room accepts the clip write"
        );
        if let Some(copied) = copied {
            self.sidebar.copied(&copied);
            return true;
        }
        false
    }

    #[must_use]
    fn image_went(&mut self, went: Went, now: SystemTime) -> bool {
        self.image.heard();
        let mut dirty = self.sidebar.image_going(None);
        match went {
            Went::NoImage { key, on } => {
                let on_terminal = self.mode() == statusbar::Mode::Insert;
                if on_terminal
                    && self.sidebar.far_agent() == Some(&on)
                    && let Some(pressed) = PressedKey::parse(key)
                {
                    dirty |= self.key_to_session(&pressed, now);
                }
            }
            Went::Kept { on, path } => {
                if matches!(self.sidebar.on(), Machine::Remote(there) if *there == on) {
                    dirty |= self.paste(&path);
                } else {
                    self.image_not_pasted(&format!("lune left {on}, where it is at {path}"));
                    dirty = true;
                }
            }
            Went::Failed(why) => {
                self.image_not_pasted(&why);
                dirty = true;
            }
        }
        dirty
    }

    fn watched_remote_destinations(&self) -> Vec<Destination> {
        let mut remotes: Vec<Destination> = self
            .sidebar
            .reaches()
            .unwrap_or_default()
            .into_iter()
            .filter_map(|(machine, _)| match machine {
                Machine::Remote(destination) => Some(destination),
                Machine::Local => None,
            })
            .collect();
        if remotes.is_empty() && !self.configured_remotes.is_empty() {
            remotes = self.configured_remotes.iter().cloned().collect();
            remotes.sort();
        }
        remotes
    }

    fn open_forwards(&mut self, wall: SystemTime) {
        if !forwards::fits(self.layout().right) {
            self.sidebar.notify(
                Level::Info,
                "forwards: the views have too little room to show it".to_owned(),
            );
            return;
        }
        let remotes = self.watched_remote_destinations();
        let target = self.right_target();
        let initial = target.machine().destination().cloned().or_else(|| {
            self.sidebar
                .whereabouts()
                .and_then(|here| here.on().destination().cloned())
        });
        let focused_terminal = match &target {
            RightTarget::Worktree {
                focused: Some(crate::viewed::FocusedView::Terminal { key, .. }),
                ..
            } => *key,
            _ => None,
        };
        let focused_worktree = self
            .status_bar_snapshot(wall)
            .worktree
            .map(|worktree| worktree.name);
        let Some((modal, token)) = ForwardsModal::open(
            remotes,
            initial.as_ref(),
            focused_terminal,
            focused_worktree,
            self.active_forwards.clone(),
        ) else {
            self.sidebar.notify(
                Level::Info,
                "no remote machine is watched (use Machine › Add… first)".to_owned(),
            );
            return;
        };
        let on = modal.destination().clone();
        self.give(self.pane.side(), Some(Over::Forwards(modal)), wall);
        self.queue_effect(Effect::FetchPorts { on, token });
    }

    fn forwarded(&mut self, keyed: forwards::Keyed, wall: SystemTime) {
        match keyed {
            forwards::Keyed::Nothing => {}
            forwards::Keyed::Close => {
                self.give(self.pane.side(), None, wall);
            }
            forwards::Keyed::FetchPorts { destination, token } => {
                self.queue_effect(Effect::FetchPorts {
                    on: destination,
                    token,
                });
            }
            forwards::Keyed::OpenForward {
                spec,
                then,
                close_modal,
            } => {
                if close_modal {
                    self.give(self.pane.side(), None, wall);
                }
                self.queue_effect(Effect::OpenForward { spec, then });
            }
            forwards::Keyed::CloseForward { destination, id } => {
                self.queue_effect(Effect::CloseForward { destination, id });
            }
            forwards::Keyed::OpenUrl(url) => {
                self.give(self.pane.side(), None, wall);
                self.queue_effect(Effect::BrowseUrl(url));
            }
            forwards::Keyed::YankUrl(url) => {
                self.yank(Some(url.as_str().to_owned()));
            }
        }
    }

    fn log_command(&mut self, command: LogCommand, wall: SystemTime) {
        match command {
            LogCommand::Open if log_window::fits(self.layout().right) => {
                if self.log.is_none() {
                    self.log = Some(OpenLog {
                        window: LogWindow::default(),
                    });
                    self.sync_overlay_focus(wall);
                }
            }
            LogCommand::Open => self.sidebar.notify(Level::Info, LOG_NO_ROOM.to_owned()),
            LogCommand::Close => {
                if self.log.take().is_some() {
                    self.sync_overlay_focus(wall);
                }
            }
            LogCommand::Yank => {
                let notices = self.sidebar.notices();
                let text = match &self.log {
                    Some(open) => open.window.yank(notices),
                    None => notices.logged(),
                };
                self.yank(text);
            }
            LogCommand::Dismiss => self.sidebar.dismiss_notice(),
        }
    }

    fn yank(&mut self, text: Option<String>) {
        match text.and_then(Excerpt::of) {
            Some(excerpt) => self.copy_excerpt(excerpt),
            None => self.sidebar.notify(Level::Info, NOTHING_TO_YANK.to_owned()),
        }
    }

    fn image_not_pasted(&mut self, why: &str) {
        self.sidebar
            .notify(Level::Error, format!("image not pasted: {why}"));
    }

    fn revive_machine(&self) -> Machine {
        match (self.pane.right(), self.pane.side()) {
            (None, _) => self.sidebar.lit_machine().unwrap_or(Machine::Local),
            (Some(right), SplitSide::Sidebar(_)) => self
                .sidebar
                .lit_machine()
                .unwrap_or_else(|| right.machine().clone()),
            (Some(right), SplitSide::Session(_) | SplitSide::Collapsed(_)) => {
                right.machine().clone()
            }
        }
    }

    fn revive_view(&mut self) {
        if self.reviving == Reviving::Busy {
            self.sidebar.say(Standing::Reviving);
            return;
        }
        assert_eq!(
            self.reviving,
            Reviving::Idle,
            "lune revives one view at a time"
        );
        self.reviving = Reviving::Busy;
        let on = self.revive_machine();
        self.queue_effect(Effect::Revive { on });
    }

    fn notice_at(&mut self, level: Level, notice: String, now: Moment) {
        if let Some(notice) = Said::new(notice) {
            self.apply_at(Event::Notice(level, notice), now);
        }
    }

    fn revive_refused(&mut self, why: String) {
        assert_eq!(
            self.reviving,
            Reviving::Busy,
            "a revive refusal only follows an in-flight revive"
        );
        self.reviving = Reviving::Idle;
        let _ = self.sidebar.unsay(Standing::Reviving);
        self.sidebar.notify(Level::Error, why);
        self.pacing.mark_dirty();
    }

    fn revived(
        &mut self,
        on: &Machine,
        revived: Result<worktrees::Revived, Unchanged>,
        now: SystemTime,
    ) {
        assert_eq!(
            self.reviving,
            Reviving::Busy,
            "a view was revived only while revive_view was in flight"
        );
        self.reviving = Reviving::Idle;
        let _ = self.sidebar.unsay(Standing::Reviving);
        let revived = match revived {
            Ok(revived) => revived,
            Err(unchanged) => {
                let note = unchanged.said("no view revived", "a view may be revived");
                self.sidebar.notify(Level::Warn, note);
                return;
            }
        };
        self.go_worktree(on, revived.worktree, Some(revived.view), now);
        assert_eq!(
            self.viewed().map(Viewed::worktree),
            Some(revived.worktree),
            "lune shows the revived worktree"
        );
        self.give_opened(Opener::LetGo, now);
    }

    fn mouse(&mut self, mouse: MouseEvent, now: Moment) {
        let at = Position::new(mouse.column, mouse.row);
        self.pointer = Some(at);
        let down = matches!(mouse.kind, MouseEventKind::Down(_));
        let under =
            matches!(self.held, Held::Session | Held::WorktreeSelecting) || self.home_pressed();
        if self.covered() && under && !down {
            if !self.select(mouse, now.system) {
                if let MouseEventKind::Up(_) = mouse.kind {
                    self.held = Held::Nothing;
                }
                self.session_mouse(mouse, now.system);
            }
            return;
        }
        if down {
            self.clear_window_moves();
            let _ = self.cancel_capture();
            self.last_press = LastPress::Elsewhere;
            self.sidebar.unsweep();
            self.unsweep_ask();
            if self
                .burst
                .as_mut()
                .is_some_and(|burst| burst.takes(at, now.steady))
            {
                self.held = Held::Taken;
                return;
            }
            self.burst = None;
            if self.settling.takes(at, now.steady) {
                self.held = Held::Taken;
                self.burst = Some(Burst::new(at, now.steady));
                return;
            }
        }
        let button = || self.drawn_aloud.at(at).copied().map(Hit::Aloud);
        let bar_link = || {
            (!self.covered())
                .then(|| self.drawn_bar_links.at(at).cloned().map(Hit::Number))
                .flatten()
        };
        if mouse.kind == MouseEventKind::Down(MouseButton::Left)
            && let Some(hit) = self.drawn.at(at).or_else(button).or_else(bar_link)
        {
            self.burst = Some(Burst::new(at, now.steady));
            self.hit(hit, now);
            self.held = Held::Taken;
            return;
        }
        let wheel = match mouse.kind {
            MouseEventKind::ScrollDown => Some(1),
            MouseEventKind::ScrollUp => Some(-1),
            _ => None,
        };
        if let Some(by) = wheel
            && let Some(Hit::Menu(menu, Choice::Skill(_))) = self.drawn.at(at)
        {
            self.sidebar.scroll_menu(menu, by);
            return;
        }
        if !down && self.held == Held::Taken {
            match mouse.kind {
                MouseEventKind::Drag(_) => return,
                MouseEventKind::Up(_) => {
                    self.held = Held::Nothing;
                    return;
                }
                _ => self.held = Held::Nothing,
            }
        }
        let off = !self.drawn.boxed().is_some_and(|area| area.contains(at));
        if let Some(Over::Picker(picker)) = &mut self.over {
            match (mouse.kind, wheel) {
                (_, Some(by)) => picker.scroll(by),
                (MouseEventKind::Down(_), _) if off => {
                    self.give(self.pane.side(), None, now.system);
                    self.held = Held::Taken;
                }
                _ => {}
            }
            return;
        }
        match &mut self.over {
            Some(Over::Ask(ask)) => {
                if let ask::Mouse::Copied(excerpt) = ask.mouse(mouse) {
                    self.copy_excerpt(excerpt);
                }
                return;
            }
            Some(Over::Issue(issue)) => {
                if let Some(by) = wheel {
                    issue.scroll(by);
                }
                return;
            }
            Some(Over::ReviewPost(post)) => {
                if let Some(by) = wheel {
                    post.scroll(by);
                }
                return;
            }
            Some(
                Over::Ack(_)
                | Over::PastReviews(_)
                | Over::Picker(_)
                | Over::Forwards(_)
                | Over::Update(_)
                | Over::Dictation(..),
            ) => {
                return;
            }
            Some(Over::Brief(briefing)) => {
                if down && briefing.clicked() {
                    self.give(self.pane.side(), None, now.system);
                    self.held = Held::Taken;
                }
                return;
            }
            None => {}
        }
        match self.sidebar.floating() {
            Some(Floating::Waiting(_)) => {
                let scrolls = matches!(
                    mouse.kind,
                    MouseEventKind::ScrollUp
                        | MouseEventKind::ScrollDown
                        | MouseEventKind::ScrollLeft
                        | MouseEventKind::ScrollRight
                );
                if scrolls || (down && off) {
                    let left = self.sidebar.leave_floating_waiting().left();
                    assert!(left, "a waiting floating menu was left");
                } else {
                    return;
                }
            }
            Some(Floating::Menu(_)) => {
                if down && off {
                    self.sidebar.close_menu();
                    self.held = Held::Taken;
                }
                return;
            }
            None => {}
        }
        if self.log.is_some() {
            if down {
                self.held = Held::Taken;
            }
            return;
        }
        let layout = self.layout();
        let (sidebar, right, bar) = (layout.sidebar, layout.views, layout.bar);
        if matches!(self.held, Held::Edge { .. }) && self.resize(mouse, now.system) {
            return;
        }
        if matches!(self.holder(), Holder::DiffPanel(_)) {
            if layout.diff.contains(at)
                && let Some(open) = &mut self.diff_panel
            {
                open.panel.mouse(mouse, at);
            }
            if down {
                self.held = Held::Taken;
            }
            return;
        }
        let held =
            matches!(self.held, Held::Session | Held::WorktreeSelecting) || self.home_pressed();
        if !held && !self.sidebar.pressed() && bar.contains(at) {
            if down {
                self.held = Held::Taken;
            }
            return;
        }
        let over_session = mouse.column >= right.x;
        if held || (over_session && !self.sidebar.pressed()) {
            let of_a_press = matches!(mouse.kind, MouseEventKind::Drag(_) | MouseEventKind::Up(_));
            if of_a_press && self.last_press != LastPress::Session {
                return;
            }
            match self.pane.right() {
                Some(Right::Home(_)) => {
                    if !self.select_home(mouse, now.system) && down {
                        self.enter_insert(now.system);
                    }
                    return;
                }
                Some(Right::Making(_)) => {
                    if down {
                        self.enter_insert(now.system);
                    }
                    return;
                }
                Some(Right::Worktree(_)) => {
                    if self.select_worktree(mouse, now.system) {
                        return;
                    }
                    match mouse.kind {
                        MouseEventKind::Down(_) => {
                            self.held = Held::Session;
                            self.last_press = LastPress::Session;
                            self.enter_insert(now.system);
                        }
                        MouseEventKind::Up(_) => self.held = Held::Nothing,
                        _ => {}
                    }
                    self.session_mouse(mouse, now.system);
                    return;
                }
                None => return,
            }
        }
        if self.pane.collapsed() {
            if down {
                self.give(SplitSide::Sidebar(SidebarSide::Pinned), None, now.system);
                self.burst = Some(Burst::new(at, now.steady));
            }
            return;
        }
        if mouse.kind == MouseEventKind::Down(MouseButton::Left)
            && sidebar::edge(sidebar) == Some(mouse.column)
        {
            self.held = Held::Edge { dragged: false };
            return;
        }
        let asked = self.sidebar.mouse(mouse, now.system);
        self.follow(asked, now);
        self.assert_flash_peek_invariant();
    }

    fn hit(&mut self, hit: Hit, now: Moment) {
        match hit {
            Hit::Keys(keyed, key) => {
                let asked = self.sidebar.keys_clicked(keyed, &key, now);
                self.follow(asked, now);
            }
            Hit::Menu(menu, choice) if self.over.is_none() => {
                let asked = self.sidebar.chose(menu, choice, now);
                self.follow(asked, now);
            }
            Hit::Picker(number, pick) => {
                if let Some(Over::Picker(picker)) = &mut self.over
                    && picker.number() == number
                {
                    let did = picker.click(pick);
                    self.picked(did, now);
                }
            }
            Hit::Number(link) => {
                let asked = self.sidebar.number_clicked(link);
                self.follow(asked, now);
            }
            Hit::Menu(..) => {}
            Hit::Aloud(button) => {
                if let Some(aloud) = &mut self.aloud {
                    aloud.press(button);
                }
            }
        }
    }

    fn session_mouse(&mut self, mouse: MouseEvent, now: SystemTime) {
        let at = self.session_cell(mouse);
        let width = self.areas().1.width;
        let navigated = self.pane.with_viewed_mut(|right| {
            right
                .mouse(mouse, at, width)
                .map(|worktree| (right.machine().clone(), worktree))
        });
        if let Some(Some((on, worktree))) = navigated {
            self.go_worktree(&on, worktree, None, now);
        }
    }

    fn session_cell(&self, mouse: MouseEvent) -> attached::Spot {
        let (_, right, _) = self.areas();
        let column = mouse
            .column
            .saturating_sub(right.x)
            .min(right.width.saturating_sub(1));
        let row = mouse
            .row
            .saturating_sub(right.y)
            .min(right.height.saturating_sub(1));
        attached::Spot { row, column }
    }

    fn select(&mut self, mouse: MouseEvent, now: SystemTime) -> bool {
        match self.pane.right() {
            Some(Right::Worktree(_)) => self.select_worktree(mouse, now),
            Some(Right::Home(_)) => self.select_home(mouse, now),
            Some(Right::Making(_)) | None => false,
        }
    }

    fn select_worktree(&mut self, mouse: MouseEvent, now: SystemTime) -> bool {
        enum Selected {
            Started,
            Dragged,
            Finished(Option<Excerpt>),
            Ignored,
        }
        let at = self.session_cell(mouse);
        let held = self.held;
        let outcome = self
            .pane
            .with_viewed_mut(|own| match (mouse.kind, held) {
                (MouseEventKind::Down(_), _) if own.selects(mouse, at) => {
                    own.select_from(at);
                    Selected::Started
                }
                (MouseEventKind::Down(_), _) => {
                    let _ = own.unselect();
                    Selected::Ignored
                }
                (MouseEventKind::Drag(_), Held::WorktreeSelecting) => {
                    own.select_to(at);
                    Selected::Dragged
                }
                (MouseEventKind::Up(_), Held::WorktreeSelecting) => {
                    Selected::Finished(own.selected())
                }
                (
                    _,
                    Held::Nothing
                    | Held::Session
                    | Held::WorktreeSelecting
                    | Held::Edge { .. }
                    | Held::Taken,
                ) => Selected::Ignored,
            })
            .unwrap_or(Selected::Ignored);
        match outcome {
            Selected::Started => {
                self.held = Held::WorktreeSelecting;
                self.last_press = LastPress::Session;
                self.enter_insert(now);
                true
            }
            Selected::Dragged => true,
            Selected::Finished(excerpt) => {
                self.held = Held::Nothing;
                if let Some(excerpt) = excerpt {
                    self.clip_after(Clip::Excerpt(excerpt));
                }
                true
            }
            Selected::Ignored => false,
        }
    }

    fn select_home(&mut self, mouse: MouseEvent, now: SystemTime) -> bool {
        let Some(Right::Home(shown)) = self.pane.right() else {
            return false;
        };
        assert!(
            !matches!(self.held, Held::Session | Held::WorktreeSelecting),
            "worktree captures never coexist with a home view"
        );
        match self.homes.shown_mut(shown).mouse(mouse) {
            ask::Mouse::Ignored => false,
            ask::Mouse::Started => {
                self.last_press = LastPress::Session;
                self.enter_insert(now);
                true
            }
            ask::Mouse::Active => true,
            ask::Mouse::Copied(excerpt) => {
                self.copy_excerpt(excerpt);
                true
            }
        }
    }

    fn resize(&mut self, mouse: MouseEvent, wall: SystemTime) -> bool {
        let sidebar = self.areas().0;
        if let MouseEventKind::Drag(_) = mouse.kind {
            let terminal = self.frame.width;
            self.width
                .drag(mouse.column.saturating_sub(sidebar.x), terminal);
            self.held = Held::Edge { dragged: true };
            self.sync_areas(wall);
            return true;
        }
        self.let_go_edge();
        matches!(mouse.kind, MouseEventKind::Up(_))
    }

    fn let_go_chrome(&mut self) {
        self.let_go_edge();
        if self.held == Held::Taken {
            self.held = Held::Nothing;
        }
        self.sidebar.let_go();
        self.let_go_ask();
    }

    fn cancel_capture(&mut self) -> bool {
        self.let_go_edge();
        self.held = Held::Nothing;
        self.sidebar.let_go();
        self.let_go_ask();
        self.pane.with_viewed_mut(Viewed::let_go).unwrap_or(false)
    }

    fn let_go_edge(&mut self) {
        let Held::Edge { dragged } = self.held else {
            return;
        };
        self.held = Held::Nothing;
        if dragged {
            self.effects.keep_width = true;
        }
    }

    fn follow(&mut self, asked: Asked, now: Moment) {
        let wall = now.system;
        match asked {
            Asked::Nothing => {}
            Asked::OpenWorktree { on, project } => self.open_worktree(on, project.id(), wall),
            Asked::NewWorktreeIn { on } => self.open_new_worktree_in(on, wall),
            Asked::SleepView { on, view } => {
                self.queue_effect(Effect::SleepView { on, view });
            }
            Asked::WakeView { on, view } => {
                self.queue_effect(Effect::WakeView { on, view });
            }
            Asked::Take => {
                assert!(
                    self.sidebar.flash().is_none(),
                    "Asked::Take only runs after flash has closed"
                );
                let keep = self.pane.side().sidebar_browsing();
                self.give(SplitSide::Sidebar(keep), None, wall);
            }
            Asked::Log(command) => self.log_command(command, wall),
            Asked::Copy(link) => {
                self.clip_after(Clip::Link(link));
            }
            Asked::CopyText(excerpt) => {
                self.clip_after(Clip::Excerpt(excerpt));
            }
            Asked::Browse(link) => self.queue_effect(Effect::BrowseLink(link)),
            Asked::Show { on, place } => {
                let navigated = self.go(&on, &place, wall);
                let keep = self.pane.side().sidebar_browsing();
                self.give(SplitSide::Sidebar(keep), None, wall);
                assert_eq!(
                    self.pane.side(),
                    SplitSide::Sidebar(keep),
                    "Asked::Show preserves sidebar side"
                );
                assert_eq!(
                    self.mode(),
                    statusbar::Mode::Normal,
                    "Asked::Show keeps Normal mode"
                );
                if let Navigated::Shown = navigated {
                    self.sidebar.light_place(&on, &place, wall);
                }
            }
            Asked::Go { on, place } => match self.go(&on, &place, wall) {
                Navigated::Shown => self.enter_insert(wall),
                Navigated::Refused => {
                    if self.pane.side().is_flash_peek() {
                        let next = self.pane.side().session(ViewMode::Normal);
                        self.give(next, None, wall);
                        assert!(
                            self.pane.collapsed(),
                            "refused collapsed flash collapses the sidebar"
                        );
                    }
                }
            },
            Asked::Flash => self.open_flash(wall),
            Asked::FocusTile {
                on,
                worktree,
                view,
                mode,
            } => {
                let was_peeking = self.pane.side().is_peeking();
                self.go_worktree(&on, worktree, Some(view), wall);
                match mode {
                    flash::LandMode::Normal => self.enter_normal(wall),
                    flash::LandMode::Insert => self.enter_insert(wall),
                }
                assert!(
                    !self.pane.is_sidebar(),
                    "Asked::FocusTile leaves the sidebar"
                );
                if was_peeking {
                    assert!(
                        self.pane.collapsed(),
                        "Asked::FocusTile collapses a peeking sidebar"
                    );
                }
            }
            Asked::FlashCancelled => {
                if self.pane.side().is_flash_peek() {
                    let next = self.pane.side().session(ViewMode::Normal);
                    self.give(next, None, wall);
                    assert!(
                        self.pane.collapsed(),
                        "cancelling collapsed flash collapses the sidebar"
                    );
                }
            }
            Asked::Close { on, act, ticket } => self.project_act(on, act, ticket),
            Asked::Open {
                asking,
                on,
                placing,
                project,
                beside,
                opens,
            } => {
                self.project_open(asking, &on, project, beside, (opens, placing), wall);
            }
            Asked::Welcome {
                asking,
                on,
                worktree,
                view,
            } => {
                self.welcome(asking, &on, worktree, view, wall);
            }
            Asked::Review {
                asking,
                on,
                worktree,
                view,
            } => {
                self.review(asking, &on, worktree, view, wall);
            }
            Asked::ReviewCommand(command) => {
                let action = self
                    .pane
                    .with_viewed_mut(|viewed| viewed.review_command(command))
                    .unwrap_or(ReviewAction::None);
                let _ = self.handle_review_action(action, wall);
            }
            Asked::DiffPanel { on, worktree } => {
                self.toggle_diff_panel(on, worktree, wall);
            }
            Asked::Dashboard { on, worktree } => {
                self.open_dashboard(&on, worktree, wall);
            }
            Asked::Talk(asked) => self.open_talk(asked, wall),
            Asked::TalkHandsFree => match self.sidebar.talk() {
                Ok(at) => {
                    let root = PathBuf::from(at.as_str());
                    self.queue_effect(Effect::TalkHandsFree { root, free: None });
                }
                Err(why) => {
                    let why = format!("talk: {why}");
                    self.sidebar.notify(Level::Error, why);
                }
            },
            Asked::TalkSpeaks => match self.sidebar.talk() {
                Ok(at) => {
                    let root = PathBuf::from(at.as_str());
                    self.queue_effect(Effect::TalkSpeaks(root));
                }
                Err(why) => {
                    let why = format!("talk: {why}");
                    self.sidebar.notify(Level::Error, why);
                }
            },
            Asked::Arrange {
                asking,
                on,
                worktree,
                view,
                arranged,
            } => {
                self.arrange(asking, &on, worktree, view, arranged, wall);
            }
            Asked::OpenIn {
                asking,
                on,
                placing,
                worktree,
                opens,
            } => {
                self.go_worktree(&on, worktree, None, wall);
                self.with_shown(|right| right.open(opens, placing));
                self.give_opened(Opener::of(asking), wall);
            }
            Asked::NewWorktree {
                on,
                project,
                branch,
            } => {
                self.make_worktree(MakeWorktree::Branch {
                    on,
                    project,
                    branch,
                });
                self.enter_insert(wall);
            }
            Asked::NewWorktreeAt { on, folder, branch } => {
                self.make_worktree(MakeWorktree::BranchedAt { on, folder, branch });
                self.enter_insert(wall);
            }
            Asked::Rename { on, rename } => {
                self.rename(&on, rename);
            }
            Asked::Make {
                menu,
                on,
                cwd,
                name,
                agent,
            } => {
                let busy = |busy: &str| format!("menu: {}", worktrees::unopened(&cwd, &name, busy));
                if self.refuse_naming(Some(menu), busy) {
                    return;
                }
                self.naming_on(MakeWorktree::Pulled {
                    menu,
                    on,
                    cwd,
                    name,
                    agent,
                });
            }
            Asked::MakeAndStartFlow {
                menu,
                on,
                cwd,
                name,
                harness,
                start,
            } => {
                let busy = |busy: &str| format!("menu: {}", worktrees::unopened(&cwd, &name, busy));
                if self.refuse_naming(Some(menu), busy) {
                    return;
                }
                self.naming_on(MakeWorktree::AndStartFlow {
                    menu,
                    on,
                    cwd,
                    name,
                    harness,
                    start,
                });
            }
            Asked::StartFlow {
                on,
                worktree,
                harness,
                start,
                go,
            } => {
                if let Some(place) = go
                    && let Navigated::Shown = self.go(&on, &place, wall)
                {
                    self.enter_insert(wall);
                }
                self.start_flow(on, worktree, harness, start);
            }
            Asked::ControlFlow {
                on,
                worktree,
                control,
            } => {
                self.control_flow(on, worktree, control);
            }
            Asked::Pull {
                menu,
                on,
                work,
                wanted,
                worked,
                others,
            } => {
                let asking = pull::Asking {
                    on,
                    work,
                    wanted,
                    worked,
                    others,
                };
                self.queue_effect(Effect::Pull { menu, asking });
            }
            Asked::Making { menu, then } => {
                self.show_making(menu, MakingFocus::TakeRight, wall);
                match then {
                    MakingFirst::Pull(asking) => self.queue_effect(Effect::Pull { menu, asking }),
                    MakingFirst::ResolveIssue { on, dir, number } => {
                        self.queue_effect(Effect::ResolveIssue {
                            menu,
                            on,
                            dir,
                            number,
                        });
                    }
                }
            }
            Asked::ResolveIssue {
                menu,
                on,
                dir,
                number,
            } => {
                self.queue_effect(Effect::ResolveIssue {
                    menu,
                    on,
                    dir,
                    number,
                });
            }
            Asked::Prunes { menu, on, dir } => {
                self.queue_effect(Effect::Prunes { menu, on, dir });
            }
            Asked::Rebase {
                menu,
                on,
                dir,
                branch,
            } => {
                self.queue_effect(Effect::Rebase {
                    menu,
                    on,
                    dir,
                    branch,
                });
            }
            Asked::Prune {
                menu,
                on,
                dir,
                agreed,
            } => {
                self.queue_effect(Effect::Prune {
                    menu,
                    on,
                    dir,
                    agreed,
                });
            }
            Asked::Find {
                menu,
                on,
                dir,
                agent,
                ask,
            } => {
                self.queue_effect(Effect::FindSkills {
                    menu,
                    on,
                    dir,
                    agent,
                    ask,
                });
            }
            Asked::Printed {
                menu,
                on,
                terminal,
                ended,
                ..
            } => {
                let terminal = projected::route_terminal(&on, terminal);
                self.queue_effect(Effect::Printed {
                    menu,
                    on,
                    terminal,
                    ended,
                });
            }
            Asked::Checks { menu, on, page } => {
                self.queue_effect(Effect::Checks { menu, on, page });
            }
            Asked::ShowMaking { menu, focus } => self.show_making(menu, focus, wall),
            Asked::Shortcut(shortcut) => self.run_shortcut(shortcut, wall),
            Asked::Brief(brief) => {
                let number = self.next_brief();
                let harness = self.sidebar.kept_harness();
                let briefing = Briefing::pending(number, brief.title().to_owned(), harness);
                self.give(self.pane.side(), Some(Over::Brief(briefing)), wall);
                self.queue_effect(Effect::Brief {
                    number,
                    brief,
                    harness,
                });
            }
            Asked::Ask(context) => {
                let number = self.next_ask();
                let ask = Ask::new(number, &context, &self.dir);
                self.give(self.pane.side(), Some(Over::Ask(ask)), wall);
            }
            Asked::Forward => self.open_forwards(wall),
            Asked::Update => self.open_update(wall),
            Asked::FileIssue { on } => self.open_file_issue(on, wall),
            Asked::AckPull { on, page, dir } => self.open_ack(on, page, dir, wall),
            Asked::PostReviewComments { on, page, dir } => {
                self.open_review_post(on, page, dir, wall);
            }
            Asked::UnwatchReview { on, page } => {
                self.queue_effect(Effect::UnwatchReview { on, page });
            }
            Asked::OpenFindings { on, worktree } => {
                self.open_findings_for(&on, worktree, wall);
            }
            Asked::OpenFindingsShortcut { fallback } => {
                self.open_findings_shortcut(fallback, wall);
            }
            Asked::PastReviews => {
                self.open_past_reviews(wall);
            }
            Asked::OpenReview(saved) => self.open_saved_review(*saved, wall),
            Asked::Section(showing) => {
                self.effects.keep_section = true;
                if showing == Showing::Reviews {
                    self.ask_reviews(now.steady, true);
                }
                let keep = self.pane.side().sidebar_browsing();
                self.give(SplitSide::Sidebar(keep), None, wall);
            }
            Asked::Ssh(destination) => self.queue_effect(Effect::Ssh(destination)),
            Asked::Forget(destination) => self.queue_effect(Effect::Forget(destination)),
            Asked::Move { on, order, ticket } => {
                let queued = self.effects.has_room();
                let target = on.clone();
                self.queue_effect(Effect::Move { on, ticket, order });
                if queued {
                    self.retire_unconfigured_remote(&target);
                }
            }
            Asked::Quit => {
                assert!(!self.quit_asked, "lune follows nothing once asked to quit");
                self.quit_asked = true;
            }
        }
    }

    fn move_refused(
        &mut self,
        ticket: u64,
        order: &Reorder,
        refused: MoveRefused,
        wall: SystemTime,
    ) {
        match refused {
            MoveRefused::Full => {
                let why = format!("{} moves are on their way already", sidebar::MOVES_MAX);
                self.sidebar.unsent(ticket, order, &why, wall);
            }
            MoveRefused::Disconnected => {
                let why = "the moves have stopped: move it again";
                self.sidebar.unsent(ticket, order, why, wall);
            }
            MoveRefused::Draining => {
                let why = "previous moves for this machine are still finishing";
                self.sidebar.unsent(ticket, order, why, wall);
            }
            MoveRefused::AtCapacity => {
                let why = format!("lune moves on at most {MOVERS_MAX} machines at once");
                self.sidebar.unsent(ticket, order, &why, wall);
            }
        }
        self.pacing.mark_dirty();
    }

    fn rename(&mut self, on: &Machine, rename: Rename) {
        let queued = self.effects.has_room();
        self.queue_effect(Effect::Rename {
            on: on.clone(),
            rename,
        });
        if queued {
            self.retire_unconfigured_remote(on);
        }
    }

    fn rename_refused(&mut self, rename: &Rename, refused: RenameRefused) {
        let why = match refused {
            RenameRefused::Full => format!("{RENAMES_MAX} renames are on their way already"),
            RenameRefused::Disconnected => "the renames have stopped: rename it again".to_owned(),
            RenameRefused::Draining => {
                "previous renames for this machine are still finishing".to_owned()
            }
            RenameRefused::AtCapacity => {
                format!("lune renames on at most {RENAMERS_MAX} machines at once")
            }
        };
        let notice = unrenamed(rename, Unchanged::Refused(why));
        self.sidebar.notify(Level::Error, notice);
        self.pacing.mark_dirty();
    }

    fn start_flow(
        &mut self,
        on: Machine,
        worktree: WorktreeId,
        harness: FlowHarness,
        start: FlowStart,
    ) {
        self.queue_effect(Effect::StartFlow {
            on,
            worktree,
            harness,
            start,
        });
    }

    fn control_flow(&mut self, on: Machine, worktree: WorktreeId, control: FlowControl) {
        self.queue_effect(Effect::ControlFlow {
            on,
            worktree,
            control,
        });
    }

    fn check_flow_transitions(&mut self) -> Vec<(Machine, WorktreeId)> {
        let mut current = FlowStates::new();
        let mut transitions: Vec<((Machine, WorktreeId), FlowTransition)> = Vec::new();
        for (machine, worktree_id, name, flow) in self.projected.flow_worktrees() {
            let key = (machine, worktree_id);
            let next = FlowState::of(flow.status, flow.detail.as_deref());
            if let Some(previous) = self.flow_states.as_ref()
                && let Some(transition) = flow_transition(previous.get(&key), name, flow, &next)
            {
                transitions.push((key.clone(), transition));
            }
            current.insert(key, next);
        }
        self.flow_states = Some(current);
        let mut reviewed = Vec::new();
        for (key, transition) in transitions {
            match transition {
                FlowTransition::Paused {
                    name,
                    badge,
                    detail,
                } => {
                    self.desktop
                        .tell(Told::flow(format!("Flow paused — {name}: {badge}"), detail));
                }
                FlowTransition::ConfirmMerge { name, detail } => {
                    self.sidebar.notify(
                        Level::Warn,
                        format!("flow {name}: ready to merge, advance to land it"),
                    );
                    self.desktop
                        .tell(Told::flow(format!("Flow ready to merge — {name}"), detail));
                }
                FlowTransition::Merged { name } => {
                    self.sidebar
                        .notify(Level::Info, format!("flow {name}: merged"));
                }
                FlowTransition::ReadyToMerge { name } => {
                    self.sidebar
                        .notify(Level::Info, format!("flow {name}: ready to merge"));
                }
                FlowTransition::Reviewed { name } => {
                    self.last_reviewed_worktree = Some(key.clone());
                    reviewed.push(key);
                    self.sidebar.notify(
                        Level::Info,
                        format!("review {name}: findings ready (press o to open)"),
                    );
                }
            }
        }
        reviewed
    }

    fn check_watched_review_transitions(&mut self) -> Vec<(Machine, WorktreeId)> {
        let mut current = WatchedReviewStates::new();
        let mut newly_ready = Vec::new();
        for (machine, worktree_id, row) in self.sidebar.watched_reviews_ready() {
            let Some((head, step)) = row.ready_step() else {
                continue;
            };
            let key = (machine.clone(), row.pr.url().to_owned());
            let next = (head.clone(), step);
            if let Some(previous) = self.watched_review_ready.as_ref()
                && previous.get(&key) != Some(&next)
            {
                let notice = next.1.notice_text(&row.pr);
                self.sidebar.notify(Level::Info, notice.clone());
                self.desktop.tell(Told::flow(
                    notice,
                    format!("Open {} to edit and post", row.pr.url()),
                ));
                if let Some(worktree_id) = worktree_id {
                    self.last_reviewed_worktree = Some((machine.clone(), worktree_id));
                    newly_ready.push((machine, worktree_id));
                }
            }
            current.insert(key, next);
        }
        self.watched_review_ready = Some(current);
        newly_ready
    }

    fn project_act(&mut self, on: Machine, act: Act, ticket: u64) {
        self.queue_effect(Effect::Close { on, act, ticket });
    }

    fn locate_worktree_view(
        &self,
        on: &Machine,
        worktree: WorktreeId,
        view: Option<ViewKey>,
    ) -> Result<(WorktreeId, Option<ViewId>), String> {
        let Some(view) = view else {
            return Ok((worktree, None));
        };
        let Some((project, _)) = self.projected.holding(on, worktree) else {
            return Err(no_view(view));
        };
        let Some((found, target)) = view_location(project, view) else {
            return Err(no_view(view));
        };
        Ok((found, Some(target)))
    }

    fn welcome(
        &mut self,
        asking: sidebar::Held,
        on: &Machine,
        worktree: WorktreeId,
        view: Option<ViewKey>,
        now: SystemTime,
    ) {
        let (worktree, target) = match self.locate_worktree_view(on, worktree, view) {
            Ok(located) => located,
            Err(why) => return self.sidebar.notify(Level::Error, why),
        };
        self.go_worktree(on, worktree, target, now);
        self.with_shown(Viewed::welcome);
        self.give_opened(Opener::of(asking), now);
    }

    fn review(
        &mut self,
        asking: sidebar::Held,
        on: &Machine,
        worktree: WorktreeId,
        view: Option<ViewKey>,
        now: SystemTime,
    ) {
        let (worktree, target) = match self.locate_worktree_view(on, worktree, view) {
            Ok(located) => located,
            Err(why) => return self.sidebar.notify(Level::Error, why),
        };
        self.go_worktree(on, worktree, target, now);
        self.with_shown(Viewed::review);
        self.give_opened(Opener::of(asking), now);
    }

    fn worktree_git_status(
        &self,
        host: &Host,
        on: &Machine,
        worktree: WorktreeId,
    ) -> Option<GitStatus> {
        let (_, worktree_row) = self.projected.holding(on, worktree)?;
        let directory = worktree_row.folder.as_str();
        let statuses = match on {
            Machine::Local => host.git_statuses.as_slice(),
            Machine::Remote(destination) => {
                let spelled = destination.to_string();
                let found = host.remotes.iter().find(|r| r.destination == spelled)?;
                match &found.reached {
                    Some(luned::api::remote::Reached::Host(far)) => far.git_statuses.as_slice(),
                    _ => return None,
                }
            }
        };
        let raw = statuses.iter().find(|status| status.dir == directory)?;
        let Some(parsed) = GitStatus::of_api(raw) else {
            log::say(&format!(
                "luned sent an unreadable git status for {directory}"
            ));
            return None;
        };
        Some(parsed)
    }

    fn review_git_status(&self, host: &Host) -> Option<(Machine, WorktreeId, GitStatus)> {
        let right = self.viewed()?;
        if !right.has_review() {
            return None;
        }
        let status = self.worktree_git_status(host, right.machine(), right.worktree())?;
        Some((right.machine().clone(), right.worktree(), status))
    }

    fn diff_panel_git_status(&self, host: &Host) -> Option<GitStatus> {
        let open = self.diff_panel.as_ref()?;
        let on = open.source.machine();
        self.worktree_git_status(host, &on, open.worktree)
    }

    fn next_diff_panel_revision(&mut self) -> NonZeroU64 {
        let next = match self.diff_panel_revision {
            None => NonZeroU64::MIN,
            Some(previous) => previous
                .checked_add(1)
                .expect("diff panel revisions do not wrap"),
        };
        if let Some(previous) = self.diff_panel_revision {
            assert!(next > previous, "diff panel revisions strictly increase");
        }
        self.diff_panel_revision = Some(next);
        next
    }

    fn toggle_diff_panel(&mut self, on: Machine, worktree: WorktreeId, wall: SystemTime) {
        if self
            .diff_panel
            .as_ref()
            .is_some_and(|panel| panel.source.matches(&on) && panel.worktree == worktree)
        {
            self.close_diff_panel(wall);
        } else {
            self.open_diff_panel(on, worktree, wall);
        }
    }

    fn open_diff_panel(&mut self, on: Machine, worktree: WorktreeId, wall: SystemTime) {
        self.clear_window_moves();
        self.diff_panel = None;
        let (label, folder) = match self.projected.holding(&on, worktree) {
            Some((_, worktree_row)) => {
                (worktree_row.name.clone(), Some(worktree_row.folder.clone()))
            }
            None => (
                Said::new(format!("worktree {}", worktree.get()))
                    .expect("fallback worktree label is non-empty"),
                None,
            ),
        };
        let source = match (on, folder) {
            (Machine::Local, Some(directory)) => {
                self.queue_effect(Effect::WatchDiffPanel(PanelWatch::Watch {
                    directory: directory.clone(),
                    worktree,
                }));
                PanelSource::Local {
                    watched: Some(directory),
                }
            }
            (Machine::Local, None) => {
                self.queue_effect(Effect::WatchDiffPanel(PanelWatch::Unwatch));
                PanelSource::Local { watched: None }
            }
            (Machine::Remote(destination), _) => {
                self.queue_effect(Effect::WatchDiffPanel(PanelWatch::Unwatch));
                PanelSource::Remote(destination)
            }
        };
        let panel = DiffPanel::loading(label);
        self.diff_panel = Some(OpenDiffPanel {
            source,
            worktree,
            panel,
            flight: PanelFlight::Idle,
            git_status: ObservedGitStatus::Unseen,
        });
        self.let_go_chrome();
        let _ = self.sync_visual(VisualExit::KeepScroll);
        let overlay = self.overlay();
        self.sidebar
            .focus(self.pane.keys(self.over.as_ref(), overlay), wall);
        assert!(
            self.sidebar.floating().is_none(),
            "opening diff panel closes floating chrome"
        );
        self.sync_areas(wall);
        self.tell();
        let settled = self.fetch_diff_panel();
        if settled {
            assert!(
                self.diff_panel.is_some(),
                "diff panel stays open to display busy error"
            );
        }
        assert!(self.diff_panel.is_some(), "open_diff_panel opens the panel");
    }

    fn close_diff_panel(&mut self, wall: SystemTime) {
        self.clear_window_moves();
        if self.diff_panel.take().is_some() {
            self.queue_effect(Effect::WatchDiffPanel(PanelWatch::Unwatch));
            let overlay = self.overlay();
            self.sidebar
                .focus(self.pane.keys(self.over.as_ref(), overlay), wall);
            self.sync_areas(wall);
            self.tell();
        }
        assert!(
            self.diff_panel.is_none(),
            "close_diff_panel leaves no panel open"
        );
    }

    #[must_use]
    fn sync_diff_panel_after_daemon(
        &mut self,
        panel_status: Option<GitStatus>,
        wall: SystemTime,
    ) -> bool {
        let Some((on, worktree)) = self
            .diff_panel
            .as_ref()
            .map(|open| (open.source.machine(), open.worktree))
        else {
            return false;
        };
        let Some((_, worktree_row)) = self.projected.holding(&on, worktree) else {
            self.close_diff_panel(wall);
            return true;
        };
        let name = worktree_row.name.clone();
        let folder = worktree_row.folder.clone();
        let open = self
            .diff_panel
            .as_mut()
            .expect("diff panel stays open while its worktree exists");
        let mut dirty = open.panel.set_label(name);
        let mut rewatch = None;
        if let PanelSource::Local { watched } = &mut open.source
            && watched.as_ref() != Some(&folder)
        {
            *watched = Some(folder.clone());
            rewatch = Some(PanelWatch::Watch {
                directory: folder,
                worktree,
            });
        }
        let status_changed = match &mut open.git_status {
            ObservedGitStatus::Unseen => {
                open.git_status = ObservedGitStatus::Seen(panel_status);
                false
            }
            ObservedGitStatus::Seen(previous) => {
                if *previous == panel_status {
                    false
                } else {
                    *previous = panel_status;
                    true
                }
            }
        };
        if let Some(watch) = rewatch {
            self.queue_effect(Effect::WatchDiffPanel(watch));
        }
        if status_changed {
            dirty |= self.fetch_diff_panel();
        }
        dirty
    }

    #[must_use]
    fn fetch_diff_panel(&mut self) -> bool {
        let Some(open) = &mut self.diff_panel else {
            return false;
        };
        let (on, worktree) = (open.source.machine(), open.worktree);
        if let PanelFlight::InFlight { refetch, .. } = &mut open.flight {
            *refetch = true;
            return false;
        }
        assert!(
            matches!(open.flight, PanelFlight::Idle),
            "a duplicate diff panel fetch returns early above"
        );
        let revision = self.next_diff_panel_revision();
        let open = self
            .diff_panel
            .as_mut()
            .expect("diff panel stays open while scheduling fetch");
        open.flight = PanelFlight::InFlight {
            revision,
            refetch: false,
        };
        self.queue_effect(Effect::DiffPanel {
            on,
            worktree,
            revision,
        });
        false
    }

    fn review_sync_busy(&mut self, generation: NonZeroU64) {
        if matches!(
            self.review_sync.flight,
            ReviewSyncFlight::InFlight {
                generation: inflight_gen,
                ..
            } if inflight_gen == generation
        ) {
            self.review_sync.flight = ReviewSyncFlight::Idle;
        }
    }

    #[must_use]
    fn apply_review_findings_synced(
        &mut self,
        generation: NonZeroU64,
        target: &ReviewSyncTarget,
        force: bool,
        review: Option<ReviewSyncOutcome>,
        findings: Option<FindingsSyncOutcome>,
    ) -> bool {
        let (resync, saved_since) = match &self.review_sync.flight {
            ReviewSyncFlight::InFlight {
                generation: inflight_gen,
                resync,
                saved_since,
                ..
            } if *inflight_gen == generation => {
                let queued = (*resync, *saved_since);
                self.review_sync.flight = ReviewSyncFlight::Idle;
                queued
            }
            ReviewSyncFlight::Idle | ReviewSyncFlight::InFlight { .. } => {
                return false;
            }
        };
        let mut dirty = false;
        let mut stale_for_a_save = false;
        let mut pinned = None;
        let pending_select = self.pending_findings_select.take();
        let pending_jump = self.pending_diff_jump.take();
        let mut keep_select = None;
        let mut keep_jump = None;
        let mutations = &self.review_mutations;
        let mut fresh = |dir: &Path| {
            if mutations.has_pending_for(dir) {
                return false;
            }
            if saved_since {
                stale_for_a_save = true;
                return false;
            }
            true
        };
        let _ = self.pane.with_viewed_mut(|right| {
            let current_machine = right.machine().clone();
            let current_worktree = right.worktree();
            if current_machine != target.on || current_worktree != target.worktree {
                keep_select = pending_select;
                keep_jump = pending_jump;
                return;
            }
            if let Some(review_outcome) = review {
                match review_outcome {
                    ReviewSyncOutcome::Load {
                        dir,
                        head_oid,
                        outcome,
                    } => {
                        if fresh(&dir) {
                            dirty |=
                                right.apply_review_findings_sync(&dir, &head_oid, &outcome, force);
                        }
                    }
                    ReviewSyncOutcome::Unavailable(reason) => {
                        dirty |= right.set_review_findings_unavailable(&reason);
                    }
                }
            }
            if let Some(findings_outcome) = findings {
                match findings_outcome {
                    FindingsSyncOutcome::Pinned {
                        pr,
                        dir,
                        head_sha,
                        pin,
                        outcome,
                    } => {
                        if fresh(&dir) {
                            let worktree_head = right.review_head_oid().cloned();
                            if pin {
                                dirty |= right.apply_pinned_findings(
                                    &pr,
                                    worktree_head.as_ref(),
                                    &outcome,
                                );
                                pinned = Some((dir, head_sha));
                            } else {
                                dirty |= right.apply_pinned_findings_refresh(
                                    &dir,
                                    &head_sha,
                                    worktree_head.as_ref(),
                                    &outcome,
                                );
                            }
                        }
                    }
                    FindingsSyncOutcome::Synced {
                        target: sync_target,
                        outcome,
                    } => {
                        let applies = match &sync_target {
                            FindingsSyncTarget::Available { dir, .. } => fresh(dir),
                            FindingsSyncTarget::Unavailable(_) => true,
                        };
                        if applies {
                            dirty |=
                                right.apply_findings_sync(&sync_target, outcome.as_ref(), force);
                        }
                    }
                }
            }
            if let Some((sel_on, sel_wt, id)) = pending_select
                && sel_on == current_machine
                && sel_wt == current_worktree
            {
                if right.has_findings() {
                    dirty |= right.select_finding_in_findings(&id);
                } else {
                    keep_select = Some((sel_on, sel_wt, id));
                }
            }
            if let Some((jump_on, jump_wt, id)) = pending_jump
                && jump_on == current_machine
                && jump_wt == current_worktree
            {
                if right.has_review() && right.jump_review_to_finding(&id) {
                    dirty = true;
                } else if !right.has_review() || right.review_needs_load() {
                    keep_jump = Some((jump_on, jump_wt, id));
                }
            }
        });
        self.pending_findings_select = keep_select;
        self.pending_diff_jump = keep_jump;
        if let Some((dir, head_sha)) = pinned
            && self
                .pending_pinned_review
                .as_ref()
                .is_some_and(|(_, _, _, pin_dir, pin_sha)| *pin_dir == dir && *pin_sha == head_sha)
        {
            self.pending_pinned_review = None;
        }
        let resync = if stale_for_a_save {
            Some(resync.unwrap_or(false) || force)
        } else {
            resync
        };
        if let Some(queued_force) = resync {
            dirty |= self.sync_review_findings(queued_force);
        }
        dirty
    }

    #[must_use]
    fn sync_review_findings(&mut self, force: bool) -> bool {
        let state_dir = match self.state_folder.as_ref().map(state::Folder::root) {
            Some(Ok(root)) => root.to_path_buf(),
            Some(Err(unset)) => {
                log::say(&format!("review findings: {unset}"));
                return false;
            }
            None => return false,
        };
        let Some((current_machine, current_worktree, has_review, has_findings, diff_head)) =
            self.viewed().map(|right| {
                (
                    right.machine().clone(),
                    right.worktree(),
                    right.has_review(),
                    right.has_findings(),
                    right.review_head_oid().cloned(),
                )
            })
        else {
            return false;
        };
        if !has_review && !has_findings {
            return false;
        }

        let mut dirty = false;
        let mut pinned_findings = None;
        match &self.pending_pinned_review {
            Some((pin_on, pin_wt, pr, dir, head_sha))
                if *pin_on == current_machine && *pin_wt == current_worktree =>
            {
                if has_findings {
                    pinned_findings = Some(PinnedFindingsLoad {
                        pr: pr.clone(),
                        dir: dir.clone(),
                        head_sha: head_sha.clone(),
                        pin: true,
                    });
                }
            }
            Some(_) => self.pending_pinned_review = None,
            None => {}
        }

        let mut immediate_review_unavailable = None;
        let mut immediate_findings_unavailable = None;
        let mut pr = None;
        let mut want_review = false;
        let mut want_findings = pinned_findings.is_some();

        if current_machine == Machine::Local {
            let resolved_pr = self
                .projected
                .holding(&Machine::Local, current_worktree)
                .and_then(|(_, wt)| self.sidebar.pull_request_for(&Machine::Local, &wt.folder))
                .and_then(|pr| lune_protocol::github::GitHubPullPage::from_pull_page(pr).ok());
            if let Some(resolved_pr) = resolved_pr {
                pr = Some(resolved_pr.clone());
                if has_review {
                    match diff_head.as_ref() {
                        None => {
                            immediate_review_unavailable =
                                Some(FindingsUnavailableReason::NoReviewYet);
                        }
                        Some(head_oid) => {
                            match lune_domain::reviews::review_dir(
                                &state_dir,
                                &resolved_pr,
                                head_oid,
                            ) {
                                Ok(dir) => {
                                    want_review = self.viewed().is_some_and(|right| {
                                        right.review_needs_findings_sync(&dir, head_oid, force)
                                    });
                                }
                                Err(why) => {
                                    log::say(&format!("review findings: {why}"));
                                    immediate_review_unavailable =
                                        Some(FindingsUnavailableReason::Failed(why));
                                }
                            }
                        }
                    }
                }
                if has_findings && pinned_findings.is_none() {
                    let all_pinned = self.viewed().is_some_and(Viewed::all_findings_pinned);
                    if all_pinned {
                        let _ = self.pane.with_viewed_mut(|right| {
                            dirty |= right.update_findings_worktree_head(diff_head.as_ref());
                        });
                        if let Some((pin_pr, pin_dir, pin_sha)) = self
                            .viewed()
                            .and_then(|right| right.findings_pinned_refresh_source(force))
                        {
                            pinned_findings = Some(PinnedFindingsLoad {
                                pr: pin_pr,
                                dir: pin_dir,
                                head_sha: pin_sha,
                                pin: false,
                            });
                            want_findings = true;
                        }
                    } else {
                        let exact_dir = diff_head.as_ref().and_then(|head_oid| {
                            lune_domain::reviews::review_dir(&state_dir, &resolved_pr, head_oid)
                                .ok()
                        });
                        want_findings = self.viewed().is_some_and(|right| {
                            right.findings_needs_sync(
                                &resolved_pr,
                                exact_dir.as_deref(),
                                diff_head.as_ref(),
                                force,
                            )
                        });
                        if !want_findings {
                            let _ = self.pane.with_viewed_mut(|right| {
                                dirty |= right.update_findings_worktree_head(diff_head.as_ref());
                            });
                        }
                    }
                }
            } else {
                let has_review_flow = self
                    .projected
                    .flow_worktrees()
                    .into_iter()
                    .any(|(m, id, _, _)| m == Machine::Local && id == current_worktree);
                if has_review {
                    immediate_review_unavailable = Some(if has_review_flow {
                        FindingsUnavailableReason::PrUnknown
                    } else {
                        FindingsUnavailableReason::NoReviewYet
                    });
                }
                if has_findings && pinned_findings.is_none() {
                    let all_pinned = self.viewed().is_some_and(Viewed::all_findings_pinned);
                    if all_pinned {
                        if let Some((pin_pr, pin_dir, pin_sha)) = self
                            .viewed()
                            .and_then(|right| right.findings_pinned_refresh_source(force))
                        {
                            pinned_findings = Some(PinnedFindingsLoad {
                                pr: pin_pr,
                                dir: pin_dir,
                                head_sha: pin_sha,
                                pin: false,
                            });
                            want_findings = true;
                        }
                    } else {
                        immediate_findings_unavailable = Some(FindingsUnavailableReason::PrUnknown);
                    }
                }
            }
        } else {
            let reason = FindingsUnavailableReason::RemoteWorktree;
            if has_review {
                immediate_review_unavailable = Some(reason.clone());
            }
            if has_findings && pinned_findings.is_none() {
                immediate_findings_unavailable = Some(reason);
            }
        }

        let pending_select = self.pending_findings_select.take();
        let pending_jump = self.pending_diff_jump.take();
        let mut keep_select = None;
        let mut keep_jump = None;
        let _ = self.pane.with_viewed_mut(|right| {
            if let Some(reason) = immediate_review_unavailable {
                dirty |= right.set_review_findings_unavailable(&reason);
            }
            if let Some(reason) = immediate_findings_unavailable {
                dirty |= right.set_findings_unavailable(&reason);
            }
            if let Some((sel_on, sel_wt, id)) = pending_select
                && sel_on == current_machine
                && sel_wt == current_worktree
            {
                if right.has_findings() && right.select_finding_in_findings(&id) {
                    dirty = true;
                } else {
                    keep_select = Some((sel_on, sel_wt, id));
                }
            }
            if let Some((jump_on, jump_wt, id)) = pending_jump
                && jump_on == current_machine
                && jump_wt == current_worktree
            {
                if right.has_review() && right.jump_review_to_finding(&id) {
                    dirty = true;
                } else if !right.has_review() || right.review_needs_load() || want_review {
                    keep_jump = Some((jump_on, jump_wt, id));
                }
            }
        });
        self.pending_findings_select = keep_select;
        self.pending_diff_jump = keep_jump;

        if !want_review && !want_findings {
            return dirty;
        }

        let target = ReviewSyncTarget {
            on: current_machine,
            worktree: current_worktree,
            want_review,
            want_findings,
            pr,
            diff_head,
            pinned_findings,
        };
        match &mut self.review_sync.flight {
            ReviewSyncFlight::InFlight {
                target: inflight_target,
                resync,
                ..
            } if **inflight_target == target => {
                *resync = Some(resync.unwrap_or(false) || force);
            }
            ReviewSyncFlight::Idle | ReviewSyncFlight::InFlight { .. } => {
                let generation = self.review_sync.next_generation();
                self.review_sync.flight = ReviewSyncFlight::InFlight {
                    generation,
                    target: Box::new(target.clone()),
                    resync: None,
                    saved_since: false,
                };
                self.queue_effect(Effect::SyncReviewFindings {
                    generation,
                    state_dir,
                    target,
                    force,
                });
            }
        }
        dirty
    }

    fn open_findings_for(&mut self, on: &Machine, worktree: WorktreeId, wall: SystemTime) {
        if self
            .last_reviewed_worktree
            .as_ref()
            .is_some_and(|(m, wt)| m == on && *wt == worktree)
        {
            self.last_reviewed_worktree = None;
        }
        self.go_worktree(on, worktree, None, wall);
        self.with_shown(Viewed::findings);
        self.give(self.pane.side().session(ViewMode::Normal), None, wall);
        let _ = self.sync_review_findings(true);
    }

    fn open_dashboard(&mut self, on: &Machine, worktree: Option<WorktreeId>, wall: SystemTime) {
        let shown = self
            .viewed()
            .map(|right| (right.machine().clone(), right.worktree()));
        let open_on = |machine: &Machine| {
            self.projected
                .projects(machine)
                .iter()
                .flat_map(rows::Project::worktrees)
                .find(|it| !it.views.is_empty())
                .map(|it| (machine.clone(), it.id))
        };
        let held = worktree
            .map(|worktree| (on.clone(), worktree))
            .or(shown)
            .or_else(|| open_on(on))
            .or_else(|| open_on(&Machine::Local));
        let Some((on, worktree)) = held else {
            let why = "the dashboard opens in a worktree, and none is open";
            return self.sidebar.notify(Level::Info, why.to_owned());
        };
        self.go_worktree(&on, worktree, None, wall);
        self.with_shown(Viewed::dashboard);
        self.give(self.pane.side().session(ViewMode::Normal), None, wall);
        self.show_board(wall);
    }

    fn open_talk(&mut self, asked: talk::Asked, wall: SystemTime) {
        let at = match self.sidebar.talk() {
            Ok(at) => at.clone(),
            Err(why) => return self.sidebar.notify(Level::Error, format!("talk: {why}")),
        };
        let projects = self.projected.projects(&Machine::Local);
        match talk::found(projects, &at, asked) {
            talk::Found::Shown { worktree, view } => {
                self.go_worktree(&Machine::Local, worktree, Some(view), wall);
                self.enter_insert(wall);
                self.offer_fresh_talk(worktree, view);
            }
            talk::Found::Opens(held) => {
                self.make_worktree(MakeWorktree::Talk {
                    asked,
                    folder: at,
                    held,
                    at: wall,
                });
            }
        }
    }

    fn offer_fresh_talk(&mut self, worktree: WorktreeId, view: ViewId) {
        let Some(used) = self.work.context_of(&Machine::Local, worktree, view) else {
            return;
        };
        if used.get() < talk::FULL.get() {
            return;
        }
        let percent = statusbar::format_percent(used, false);
        self.sidebar.notify(
            Level::Info,
            format!(
                "talk: its session is {percent} full. Talk › New (Space k n) starts a fresh \
                 one, seeded with this one"
            ),
        );
    }

    fn open_findings_shortcut(
        &mut self,
        fallback: Option<(Machine, WorktreeId)>,
        wall: SystemTime,
    ) {
        let last_reviewed = self
            .last_reviewed_worktree
            .clone()
            .filter(|(on, wt)| self.projected.holding(on, *wt).is_some());
        if last_reviewed.is_none() {
            self.last_reviewed_worktree = None;
        }
        let target_is_reviewed = fallback.as_ref().is_some_and(|(on, wt)| {
            self.projected
                .flow_worktrees()
                .into_iter()
                .any(|(m, id, _, flow)| {
                    m == *on && id == *wt && flow.status == lune_domain::flows::FlowStatus::Reviewed
                })
        });
        let resolved = if target_is_reviewed || last_reviewed.is_none() {
            fallback
        } else {
            last_reviewed.or(fallback)
        };
        let Some((on, worktree)) = resolved else {
            self.sidebar.notify(
                Level::Info,
                "No reviewed worktree selected — open a worktree or press Space r h for past reviews"
                    .to_owned(),
            );
            return;
        };
        self.open_findings_for(&on, worktree, wall);
    }

    fn open_past_reviews(&mut self, wall: SystemTime) {
        let state_dir = match self.state_folder.as_ref().map(state::Folder::root) {
            Some(Ok(root)) => root.to_path_buf(),
            Some(Err(unset)) => {
                self.sidebar
                    .notify(Level::Error, format!("past reviews: {unset}"));
                return;
            }
            None => {
                self.sidebar.notify(
                    Level::Error,
                    "past reviews: no state folder configured".to_owned(),
                );
                return;
            }
        };
        let token = match self.past_reviews_token {
            None => NonZeroU64::MIN,
            Some(prev) => prev
                .checked_add(1)
                .expect("past reviews token does not wrap"),
        };
        self.past_reviews_token = Some(token);
        let current_pr = self.viewed().and_then(|right| {
            let (_, wt) = self.projected.holding(&Machine::Local, right.worktree())?;
            let pr = self.sidebar.pull_request_for(&Machine::Local, &wt.folder)?;
            GitHubPullPage::from_pull_page(pr).ok()
        });
        let picker = PastReviewsPicker::loading(token, current_pr);
        self.give(self.pane.side(), Some(Over::PastReviews(picker)), wall);
        self.queue_effect(Effect::ListPastReviews { token, state_dir });
    }

    fn open_saved_review(
        &mut self,
        saved: luned::flows::review_store::SavedReview,
        wall: SystemTime,
    ) {
        let matching_worktree = self
            .projected
            .projects(&Machine::Local)
            .iter()
            .flat_map(lune_domain::rows::Project::worktrees)
            .find_map(|wt| {
                let pr = self.sidebar.pull_request_for(&Machine::Local, &wt.folder)?;
                let page = GitHubPullPage::from_pull_page(pr).ok()?;
                (page == saved.pr).then_some(wt.id)
            });
        if let Some(worktree) = matching_worktree {
            self.pending_pinned_review = Some((
                Machine::Local,
                worktree,
                saved.pr,
                saved.dir,
                saved.head_sha,
            ));
            self.go_worktree(&Machine::Local, worktree, None, wall);
            self.with_shown(Viewed::findings);
            self.give(self.pane.side().session(ViewMode::Normal), None, wall);
            let _ = self.sync_review_findings(true);
        } else if let Some((on, worktree)) = self
            .viewed()
            .map(|right| (right.machine().clone(), right.worktree()))
        {
            self.pending_pinned_review = Some((on, worktree, saved.pr, saved.dir, saved.head_sha));
            self.with_shown(Viewed::findings);
            self.give(self.pane.side().session(ViewMode::Normal), None, wall);
            let _ = self.sync_review_findings(true);
        } else {
            self.sidebar.notify(
                Level::Warn,
                "Open a worktree first to view this saved review".to_owned(),
            );
        }
    }

    fn start_fix_for_findings(
        &mut self,
        pr: Option<GitHubPullPage>,
        reviewed_head: lune_domain::flows::GitOid,
        finding_ids: Vec<lune_domain::reviews::FindingId>,
    ) {
        let Some((on, worktree, worktree_pr)) = self.viewed().map(|right| {
            let on = right.machine().clone();
            let wt_id = right.worktree();
            let worktree_pr = self
                .projected
                .holding(&on, wt_id)
                .and_then(|(_, wt)| self.sidebar.pull_request_for(&on, &wt.folder))
                .and_then(|page| GitHubPullPage::from_pull_page(page).ok());
            (on, wt_id, worktree_pr)
        }) else {
            self.sidebar.notify(
                Level::Error,
                "fix: open a worktree for this pull request first".to_owned(),
            );
            return;
        };
        let resolved_pr = match (pr, worktree_pr) {
            (Some(requested), Some(current)) if requested != current => {
                self.sidebar.notify(
                    Level::Error,
                    format!(
                        "fix: current worktree is on {}{}, not {}{}; switch to that PR's worktree first",
                        current.repository(),
                        current.number(),
                        requested.repository(),
                        requested.number(),
                    ),
                );
                return;
            }
            (Some(requested), None) => {
                self.sidebar.notify(
                    Level::Error,
                    format!(
                        "fix: current worktree is not on pull request {}{}; switch to that PR's worktree first",
                        requested.repository(),
                        requested.number(),
                    ),
                );
                return;
            }
            (Some(requested), Some(_)) => requested,
            (None, Some(current)) => current,
            (None, None) => {
                self.sidebar.notify(
                    Level::Error,
                    "fix: could not determine pull request for this worktree".to_owned(),
                );
                return;
            }
        };
        let fix = match lune_domain::flows::ReviewFixContext::new(
            resolved_pr,
            reviewed_head,
            finding_ids,
        ) {
            Ok(fix) => fix,
            Err(why) => {
                self.sidebar.notify(Level::Error, format!("fix: {why}"));
                return;
            }
        };
        let harness = match FlowHarness::of(self.sidebar.kept_harness()) {
            Ok(harness) => harness,
            Err(why) => {
                self.sidebar.notify(Level::Error, format!("fix: {why}"));
                return;
            }
        };
        self.queue_effect(Effect::StartReviewFix {
            on,
            worktree,
            harness,
            fix,
        });
    }

    fn open_review_post_from_view(&mut self, pr: Option<GitHubPullPage>, now: SystemTime) {
        let target = self.viewed().and_then(|right| {
            let on = right.machine().clone();
            let wt_id = right.worktree();
            let (_, wt) = self.projected.holding(&on, wt_id)?;
            let page = pr.or_else(|| {
                let page = self.sidebar.pull_request_for(&on, &wt.folder)?;
                GitHubPullPage::from_pull_page(page).ok()
            })?;
            Some((on, page, wt.folder.clone()))
        });
        let Some((on, page, dir)) = target else {
            self.sidebar.notify(
                Level::Error,
                "post comments: could not determine pull request for this worktree".to_owned(),
            );
            return;
        };
        self.open_review_post(on, page, dir, now);
    }

    fn open_ack_from_view(&mut self, pr: Option<GitHubPullPage>, now: SystemTime) {
        let target = self.viewed().and_then(|right| {
            let on = right.machine().clone();
            let wt_id = right.worktree();
            let (_, wt) = self.projected.holding(&on, wt_id)?;
            let page = pr
                .map(GitHubPullPage::into_pull_page)
                .or_else(|| self.sidebar.pull_request_for(&on, &wt.folder))?;
            Some((on, page, wt.folder.clone()))
        });
        let Some((on, page, dir)) = target else {
            self.sidebar.notify(
                Level::Error,
                "ack: could not determine pull request for this worktree".to_owned(),
            );
            return;
        };
        self.open_ack(on, page, dir, now);
    }

    fn is_followup_in_flight(&self, target: &issue::FollowUpTarget) -> bool {
        self.filing_followups
            .values()
            .any(|active| active == target)
    }

    fn load_fileable_followup(
        &mut self,
        target: &issue::FollowUpTarget,
    ) -> Option<lune_domain::reviews::ReviewFinding> {
        use lune_domain::reviews::FollowUpBlocked;

        match luned::flows::review_store::load_review_dir(&target.review_dir, &target.head_sha) {
            luned::flows::review_store::LoadReviewOutcome::Loaded { report, .. } => {
                match report.check_finding_fileable(&target.finding_id) {
                    Ok(finding) => Some(finding.clone()),
                    Err(blocked) => {
                        let level = match &blocked {
                            FollowUpBlocked::NotFound => Level::Error,
                            FollowUpBlocked::PendingPost | FollowUpBlocked::WrongTag(_) => {
                                Level::Warn
                            }
                            FollowUpBlocked::AlreadyFiled(_)
                            | FollowUpBlocked::AlreadyPosted
                            | FollowUpBlocked::AlreadyFixed => Level::Info,
                        };
                        let needs_sync = !matches!(blocked, FollowUpBlocked::PendingPost);
                        self.sidebar
                            .notify(level, blocked.message(&target.finding_id));
                        if needs_sync {
                            let _ = self.sync_review_findings(true);
                        }
                        None
                    }
                }
            }
            luned::flows::review_store::LoadReviewOutcome::Absent => {
                self.sidebar.notify(
                    Level::Error,
                    "review.json no longer exists for this review".to_owned(),
                );
                let _ = self.sync_review_findings(true);
                None
            }
            luned::flows::review_store::LoadReviewOutcome::Failed(why) => {
                self.sidebar
                    .notify(Level::Error, format!("could not read review.json: {why}"));
                None
            }
        }
    }

    fn resolve_followup_repository(
        &self,
        pr: &GitHubPullPage,
        review_dir: &Path,
    ) -> Result<issue::Repository, &'static str> {
        let matching_pr_repo =
            self.projected
                .projects(&Machine::Local)
                .iter()
                .find_map(|project| {
                    project.worktrees().iter().find_map(|wt| {
                        let wt_pr = self.sidebar.pull_request_for(&Machine::Local, &wt.folder)?;
                        let gh_pr = GitHubPullPage::from_pull_page(wt_pr).ok()?;
                        (gh_pr == *pr).then(|| issue::Repository {
                            on: Machine::Local,
                            dir: wt.folder.clone(),
                            home: project.dir.as_str().to_owned(),
                            name: project.name.to_string(),
                        })
                    })
                });
        if let Some(repo) = matching_pr_repo {
            return Ok(repo);
        }
        let viewed_local = self.viewed().and_then(|right| {
            if *right.machine() != Machine::Local {
                return None;
            }
            let (project, wt) = self.projected.holding(&Machine::Local, right.worktree())?;
            Some(issue::Repository {
                on: Machine::Local,
                dir: wt.folder.clone(),
                home: project.dir.as_str().to_owned(),
                name: project.name.to_string(),
            })
        });
        if let Some(repo) = viewed_local {
            return Ok(repo);
        }
        let any_local = self
            .projected
            .projects(&Machine::Local)
            .iter()
            .find_map(|project| {
                project.worktrees().first().map(|wt| issue::Repository {
                    on: Machine::Local,
                    dir: wt.folder.clone(),
                    home: project.dir.as_str().to_owned(),
                    name: project.name.to_string(),
                })
            });
        if let Some(repo) = any_local {
            return Ok(repo);
        }
        let raw_dir = review_dir
            .to_str()
            .ok_or("file issue: review directory path is not valid UTF-8")?;
        let dir = Dir::parse(raw_dir)
            .map_err(|_| "file issue: could not resolve local working directory")?;
        Ok(issue::Repository {
            on: Machine::Local,
            dir,
            home: raw_dir.to_owned(),
            name: pr.repository().to_string(),
        })
    }

    fn open_followup_issue(
        &mut self,
        pr: Option<GitHubPullPage>,
        review_dir: PathBuf,
        head_sha: lune_domain::flows::GitOid,
        finding_id: &lune_domain::reviews::FindingId,
        now: SystemTime,
    ) {
        let resolved_pr = pr.or_else(|| {
            self.viewed().and_then(|right| {
                let on = right.machine();
                let (_, wt) = self.projected.holding(on, right.worktree())?;
                let page = self.sidebar.pull_request_for(on, &wt.folder)?;
                GitHubPullPage::from_pull_page(page).ok()
            })
        });
        let Some(pr) = resolved_pr else {
            self.sidebar.notify(
                Level::Error,
                "file issue: could not determine pull request for this worktree".to_owned(),
            );
            return;
        };
        let followup = issue::FollowUpTarget {
            review_dir,
            head_sha,
            finding_id: finding_id.clone(),
        };
        if self.is_followup_in_flight(&followup) {
            self.sidebar.notify(
                Level::Warn,
                format!("finding {finding_id} is already being filed"),
            );
            return;
        }
        let Some(fresh_finding) = self.load_fileable_followup(&followup) else {
            return;
        };
        let body = lune_domain::reviews::format_followup_issue_body(
            &pr,
            &followup.head_sha,
            &fresh_finding,
        );
        let draft = match DraftIssue::new(fresh_finding.summary().as_str(), &body, None) {
            Ok(draft) => draft,
            Err(why) => {
                self.sidebar
                    .notify(Level::Error, format!("file issue: {why}"));
                return;
            }
        };
        let repository = match self.resolve_followup_repository(&pr, &followup.review_dir) {
            Ok(repo) => repo,
            Err(why) => {
                self.sidebar.notify(Level::Error, why.to_owned());
                return;
            }
        };
        let number = self.next_issue();
        let picked = self.sidebar.kept_harness();
        let target_repo = OnGitHub::of(pr.repository().clone());
        let (on, dir) = (repository.on.clone(), repository.dir.clone());
        let modal = Issue::for_followup(number, repository, picked, target_repo, draft, followup);
        self.give(self.pane.side(), Some(Over::Issue(modal)), now);
        self.queue_effect(Effect::IssueRemotes { number, on, dir });
    }

    #[must_use]
    fn maybe_fetch_diff(&mut self, force: bool) -> bool {
        let Some(right) = self.viewed() else {
            return false;
        };
        if !right.has_review() {
            return false;
        }
        if !force && !right.review_needs_load() {
            return false;
        }
        self.fetch_diff()
    }

    #[must_use]
    fn fetch_diff(&mut self) -> bool {
        let Some((on, worktree)) = self
            .viewed()
            .map(|right| (right.machine().clone(), right.worktree()))
        else {
            return false;
        };
        if let FetchFlight::InFlight {
            on: inflight_on,
            worktree: inflight_worktree,
            refetch,
            ..
        } = &mut self.diff.flight
            && *inflight_on == on
            && *inflight_worktree == worktree
        {
            *refetch = true;
            return false;
        }
        let revision = self.diff.next_revision();
        assert!(
            !matches!(
                &self.diff.flight,
                FetchFlight::InFlight {
                    on: inflight_on,
                    worktree: inflight_worktree,
                    ..
                } if *inflight_on == on && *inflight_worktree == worktree
            ),
            "a duplicate diff fetch for the same worktree returns early above"
        );
        self.diff.flight = FetchFlight::InFlight {
            on: on.clone(),
            worktree,
            revision,
            refetch: false,
        };
        self.queue_effect(Effect::Diff {
            on,
            worktree,
            revision,
        });
        false
    }

    fn open_review_ask(
        &mut self,
        excerpt: &lune_diff::SelectionExcerpt,
        send_now: bool,
        now: SystemTime,
    ) {
        let Some(right) = self.viewed() else {
            return;
        };
        let on = right.machine().clone();
        let Some((_, worktree)) = self.projected.holding(&on, right.worktree()) else {
            self.sidebar.notify(
                Level::Error,
                "review: luned has not named this worktree's folder yet".to_owned(),
            );
            return;
        };
        let dir = worktree.folder.clone();
        let number = self.next_ask();
        let initial = send_now.then_some(EXPLAIN_PROMPT);
        let mut ask = Ask::reviewed(number, &on, &dir, excerpt, initial);
        let picked = self.sidebar.kept_harness();
        let pending = send_now
            .then(|| ask.prepare_turn(&mut self.ask_turns, Marked::default(), picked))
            .flatten();
        self.give(self.pane.side(), Some(Over::Ask(ask)), now);
        if let Some(pending) = pending {
            self.queue_effect(Effect::Ask(pending));
        }
    }

    fn arrange(
        &mut self,
        asking: sidebar::Held,
        on: &Machine,
        worktree: WorktreeId,
        view: Option<ViewKey>,
        arranged: Arranged,
        now: SystemTime,
    ) {
        let (worktree, target) = match self.locate_worktree_view(on, worktree, view) {
            Ok(located) => located,
            Err(why) => return self.sidebar.notify(Level::Error, why),
        };
        self.go_worktree(on, worktree, target, now);
        self.with_shown(|right| right.arrange(arranged));
        self.give_opened(Opener::of(asking), now);
    }

    fn project_open(
        &mut self,
        asking: sidebar::Held,
        on: &Machine,
        project: ProjectId,
        beside: ViewKey,
        (opens, placing): (Opens, Placing),
        now: SystemTime,
    ) {
        let Some(project) = self.projected.project(on, project) else {
            return self
                .sidebar
                .notify(Level::Error, "menu: luned keeps no such project".to_owned());
        };
        let Some((worktree, target)) = view_location(project, beside) else {
            return self.sidebar.notify(Level::Error, no_view(beside));
        };
        self.go_worktree(on, worktree, Some(target), now);
        self.with_shown(|right| right.open(opens, placing));
        self.give_opened(Opener::of(asking), now);
    }

    fn open_worktree(&mut self, on: Machine, project: ProjectId, now: SystemTime) {
        self.pickers += 1;
        let (listing, palette) = (self.sidebar.listing(), self.palette());
        let picker = Box::new(Picker::opening(
            self.pickers,
            listing,
            (on, project),
            palette,
        ));
        self.give(self.pane.side(), Some(Over::Picker(picker)), now);
    }

    fn open_new_worktree_in(&mut self, on: Machine, now: SystemTime) {
        self.pickers += 1;
        let (listing, palette) = (self.sidebar.listing(), self.palette());
        let picker = Box::new(Picker::new_worktree_in(self.pickers, listing, on, palette));
        self.give(self.pane.side(), Some(Over::Picker(picker)), now);
    }

    fn open_file_issue(&mut self, on: Machine, now: SystemTime) {
        self.pickers += 1;
        let (listing, palette) = (self.sidebar.listing(), self.palette());
        let picker = Box::new(Picker::file_issue(self.pickers, listing, on, palette));
        self.give(self.pane.side(), Some(Over::Picker(picker)), now);
    }

    fn open_issue(&mut self, repository: issue::Repository, now: SystemTime) {
        let number = self.next_issue();
        let picked = self.sidebar.kept_harness();
        let (on, dir) = (repository.on.clone(), repository.dir.clone());
        let issue = Issue::new(number, repository, picked, &self.unfiled);
        self.give(self.pane.side(), Some(Over::Issue(issue)), now);
        self.queue_effect(Effect::IssueRemotes { number, on, dir });
    }

    fn picked(&mut self, picked: Picked, now: Moment) {
        let wall = now.system;
        match picked {
            Picked::Nothing => {}
            Picked::Close => self.give(self.pane.side(), None, wall),
            Picked::KeepAgent(harness) => self.sidebar.keep_agent(harness),
            Picked::Go { on, place } => match self.go(&on, &place, wall) {
                Navigated::Shown => {
                    self.give(self.pane.side().session(ViewMode::Insert), None, wall);
                }
                Navigated::Refused => {
                    self.give(self.pane.side(), None, wall);
                }
            },
            Picked::Add {
                on,
                project,
                folder,
            } => {
                let project = project.id();
                self.make_worktree(MakeWorktree::Add {
                    on,
                    project,
                    folder,
                });
                self.give(self.pane.side().session(ViewMode::Insert), None, wall);
            }
            Picked::Make { on, folder } => {
                self.make_worktree(MakeWorktree::At { on, folder });
                self.give(self.pane.side().session(ViewMode::Insert), None, wall);
            }
            Picked::Clone { on, repository } => {
                if self.make_worktree(MakeWorktree::Clone {
                    on: on.clone(),
                    repository: repository.name_with_owner().clone(),
                }) {
                    let notice = match &on {
                        Machine::Local => format!(
                            "cloning {} into {}",
                            repository.name_with_owner(),
                            repository.target()
                        ),
                        Machine::Remote(destination) => format!(
                            "cloning {} into {} on {destination}",
                            repository.name_with_owner(),
                            repository.target()
                        ),
                    };
                    self.sidebar.notify(Level::Info, notice);
                }
                self.give(self.pane.side().session(ViewMode::Insert), None, wall);
            }
            Picked::Plan { on, session, scope } => {
                let plan = self.sidebar.plan(&on, &session, scope);
                if let Some(Over::Picker(picker)) = &mut self.over {
                    let did = picker.planned(plan);
                    self.picked(did, now);
                }
            }
            Picked::StartWait(start) => {
                if let Some(Over::Picker(open)) = &mut self.over
                    && let Some((menu, on, wants)) =
                        open.admit_wait(*start, || self.sidebar.reserve_wait())
                {
                    let asked = Sidebar::waiting_wants(menu, on, wants);
                    self.follow(asked, now);
                }
            }
            Picked::ReleaseWait(slot) => self.sidebar.release_wait(slot),
            Picked::KeepWaiting {
                slot,
                context,
                agent,
                wait,
            } => {
                let waiting = wait.into_waiting_menu(slot.menu(), context, agent);
                self.sidebar.keep_waiting(slot, waiting);
            }
            Picked::Act { on, act } => {
                let ticket = self.sidebar.ticket();
                self.project_act(on, act, ticket);
                self.give(self.pane.side().session(ViewMode::Insert), None, wall);
            }
            Picked::Shortcut(shortcut) => {
                self.give(self.pane.side(), None, wall);
                self.run_shortcut(shortcut, wall);
            }
            Picked::Menu {
                context,
                action,
                agent,
            } => {
                self.give(self.pane.side(), None, wall);
                let asked = self.sidebar.act_in_menu(&context, action, agent, wall);
                self.follow(asked, now);
            }
            Picked::Pull {
                context,
                work,
                pulls,
            } => {
                self.give(self.pane.side(), None, wall);
                let asked = self.sidebar.pull_in_menu(context, work, pulls);
                self.follow(asked, now);
            }
            Picked::Done { done, origin } => {
                self.give(self.pane.side(), None, wall);
                let asked = self.sidebar.chained(done, origin);
                self.follow(asked, now);
            }
            Picked::Issue(repository) => self.open_issue(repository, wall),
        }
    }

    fn converse(&mut self) {
        let picked = self.sidebar.kept_harness();
        let pending = if let Some(Over::Ask(ask)) = &mut self.over {
            ask.prepare_turn(&mut self.ask_turns, Marked::default(), picked)
        } else {
            None
        };
        if let Some(pending) = pending {
            self.queue_effect(Effect::Ask(pending));
        }
    }

    fn draft_issue(&mut self) {
        let drafting = if let Some(Over::Issue(issue)) = &mut self.over {
            issue.start_draft()
        } else {
            None
        };
        if let Some(drafting) = drafting {
            self.queue_effect(Effect::DraftIssue(drafting));
        }
    }

    fn file_issue(&mut self, now: SystemTime) {
        let open = self.over.take_if(|over| matches!(over, Over::Issue(_)));
        let Some(Over::Issue(issue)) = open else {
            return;
        };
        match issue.prepare(&mut self.unfiled) {
            Ok(prepared) => {
                if let Some(target) = prepared.followup().cloned() {
                    if self.is_followup_in_flight(&target) {
                        self.sidebar.notify(
                            Level::Warn,
                            format!("finding {} is already being filed", target.finding_id),
                        );
                        self.give(self.pane.side(), None, now);
                        return;
                    }
                    if self.load_fileable_followup(&target).is_none() {
                        self.give(self.pane.side(), None, now);
                        return;
                    }
                    self.filing_followups.insert(prepared.number(), target);
                }
                self.sidebar
                    .filing(prepared.number().get(), &prepared.to().to_string());
                self.queue_effect(Effect::FileIssue(prepared));
                self.give(self.pane.side(), None, now);
            }
            Err(issue) => {
                self.over = Some(Over::Issue(issue));
                self.give(self.pane.side(), None, now);
            }
        }
    }

    fn close_issue(&mut self, now: SystemTime) {
        self.give(self.pane.side(), None, now);
    }

    fn open_ack(&mut self, on: Machine, page: PullPage, dir: Dir, now: SystemTime) {
        if self.posting_acks.values().any(|(machine, posting_page)| {
            machine == &on
                && posting_page.same_repository(&page)
                && posting_page.number() == page.number()
        }) {
            let target = format!("{}{}", page.repository(), page.number());
            self.sidebar.notify(
                Level::Warn,
                format!("an ACK for {target} is already being posted"),
            );
            return;
        }
        let state_dir = (on == Machine::Local)
            .then(|| {
                self.state_folder
                    .as_ref()
                    .and_then(|folder| folder.root().ok())
                    .map(Path::to_path_buf)
            })
            .flatten();
        let number = self.next_ack();
        let (ack, inspecting) = Ack::new_with_state_dir(number, on, page, dir, state_dir);
        self.give(self.pane.side(), Some(Over::Ack(ack)), now);
        self.queue_effect(Effect::InspectAck(inspecting));
    }

    fn post_ack(&mut self) {
        let submitting = if let Some(Over::Ack(ack)) = &mut self.over {
            ack.start_post()
        } else {
            None
        };
        if let Some(submitting) = submitting {
            self.posting_acks.insert(
                submitting.number(),
                (submitting.on().clone(), submitting.page().clone()),
            );
            self.queue_effect(Effect::PostAck(submitting));
        }
    }

    fn open_review_post(&mut self, on: Machine, page: GitHubPullPage, dir: Dir, now: SystemTime) {
        let number = self.next_review_post();
        let (modal, inspecting) = ReviewPost::new(number, on, page, dir);
        self.give(self.pane.side(), Some(Over::ReviewPost(modal)), now);
        self.queue_effect(Effect::InspectReviewPost(inspecting));
    }

    fn take_dictation_target(&mut self) -> Option<Where> {
        let waiting_on_session = self.overlay() == PanelOverlay::None
            && matches!(
                (self.holder(), self.pane.side()),
                (
                    Holder::Sidebar(Holding::Afloat),
                    SplitSide::Session(_) | SplitSide::Collapsed(_)
                )
            )
            && self.sidebar.floating_waits();
        let on_session = (matches!(self.holder(), Holder::Terminal(_)) || waiting_on_session)
            && self.right_insert_target().is_some()
            && !self.is_focused_view_locked();
        match self.over.take() {
            None if on_session => {
                if waiting_on_session {
                    let left = self.sidebar.leave_floating_waiting().left();
                    assert!(left, "a waiting floating menu was left before dictation");
                }
                assert!(
                    matches!(self.holder(), Holder::Terminal(_)),
                    "session dictation starts with the terminal holding focus"
                );
                self.unsweep_ask();
                Some(Where::Session(self.sidebar.here_agent()))
            }
            Some(Over::Ask(ask)) => match IdleAsk::new(ask) {
                Ok(mut idle) => {
                    idle.as_mut().clear_selection();
                    Some(Where::Ask(idle))
                }
                Err(turning) => {
                    self.over = Some(Over::Ask(turning));
                    None
                }
            },
            Some(Over::Issue(issue)) if issue.accepts_dictation() => Some(Where::Issue(issue)),
            other => {
                self.over = other;
                None
            }
        }
    }

    fn dictate(&mut self, now: Moment) -> bool {
        let Some(under) = self.take_dictation_target() else {
            return false;
        };
        let stopping = self.dictation_stopping(&under);
        if stopping == dictation::Stopping::Sends {
            self.hush();
        }
        assert!(
            self.over.is_none(),
            "dictation takes any prior overlay before opening"
        );
        assert!(
            !self.sidebar.floating_waits(),
            "no waiting floating menu remains open once dictation starts"
        );
        let number = self.next_dictation();
        let dictation = match voiced::VOICE {
            Err(voiced::NoVoice) => Dictation::wrong(number, voiced::NoVoice::TEXT),
            Ok(voiced) if speech::fetched() => {
                let skills = self.nameable(number, &under);
                if let Skills::Failed(why) = &skills {
                    self.sidebar.notify(Level::Error, why.clone());
                }
                let speech = self.speech.get_or_insert_with(|| Speech::start(voiced));
                let listening = speech.listen(number, voiced::Ends::Asked, &self.events);
                Dictation::hearing(
                    number,
                    listening,
                    skills,
                    stopping,
                    self.releases,
                    now.steady,
                )
            }
            Ok(voiced) => {
                if let Some(fetch) = &self.fetching {
                    Dictation::fetching(number, fetch.got)
                } else {
                    match speech::fetch(voiced, &self.events) {
                        Ok(asking) => {
                            self.fetching = Some(Fetch {
                                _asking: asking,
                                got: 0,
                            });
                            Dictation::fetching(number, 0)
                        }
                        Err(busy) => Dictation::wrong(
                            number,
                            &format!("the speech model did not come: {busy}"),
                        ),
                    }
                }
            }
        };
        let over = Some(Over::Dictation(dictation, under));
        self.give(self.pane.side(), over, now.system);
        true
    }

    fn next_dictation(&mut self) -> NonZeroU64 {
        let next = match self.dictations {
            None => NonZeroU64::MIN,
            Some(prev) => prev.checked_add(1).expect("dictation numbers do not wrap"),
        };
        self.dictations = Some(next);
        next
    }

    fn aloud(&mut self, voiced: Voiced) -> &mut Aloud {
        let events = &self.events;
        self.aloud
            .get_or_insert_with(|| Aloud::new(voiced, events.clone()))
    }

    fn aloud_shown(&self) -> Option<aloud::Shown> {
        self.aloud.as_ref().and_then(Aloud::shown)
    }

    fn nameable(&self, number: NonZeroU64, under: &Where) -> Skills {
        let Where::Session(Some(agent)) = under else {
            return Skills::Found(Vec::new());
        };
        let Some(luned) = self.luned.as_ref() else {
            return Skills::Failed(NO_LUNED.to_owned());
        };
        let said = move |skills| Event::Nameable { number, skills };
        match skills::find(
            &agent.on,
            &agent.dir,
            agent.harness,
            luned.as_path(),
            &self.events,
            said,
        ) {
            Ok(()) => Skills::Finding,
            Err(busy) => Skills::Failed(busy.to_string()),
        }
    }

    #[must_use]
    fn read_aloud(&mut self) -> bool {
        if let Some(Over::Brief(briefing)) = &mut self.over
            && self.desktop.reads()
        {
            match briefing.read_aloud() {
                ReadAloud::Now(brief) => return self.read_brief(&brief),
                ReadAloud::OnceWritten => return true,
                ReadAloud::AskedBefore => {}
            }
        }
        let mut dirty = false;
        let voiced = match self.desktop.reader() {
            Reader::This(voiced) => Some(voiced),
            Reader::Another(holder) => {
                holder.selected(self.copies.excerpt().unwrap_or_default());
                None
            }
            Reader::Nobody(nobody) => {
                self.say_nobody(nobody);
                dirty = true;
                None
            }
        };
        if let Some(voiced) = voiced {
            let aloud = self
                .aloud
                .get_or_insert_with(|| Aloud::new(voiced, self.events.clone()));
            match aloud.key(self.copies.excerpt()) {
                Ok(()) => {}
                Err(aloud::Unread::Nothing(nothing)) => {
                    self.sidebar.notify(Level::Info, nothing.to_string());
                    dirty = true;
                }
                Err(aloud::Unread::Refused(why)) => {
                    self.sidebar.notify(Level::Error, why);
                    dirty = true;
                }
            }
        }
        dirty
    }

    #[must_use]
    fn read_for(
        &mut self,
        voiced: Voiced,
        from: u64,
        read: impl FnOnce(&mut Aloud) -> Result<(), aloud::Unread>,
    ) -> bool {
        assert!(
            self.desktop.reads_aloud(),
            "only the lune that holds the voice lock reads for another window"
        );
        match read(self.aloud(voiced)) {
            Ok(()) => false,
            Err(aloud::Unread::Nothing(_)) => {
                self.desktop.nothing_to_read(from);
                false
            }
            Err(aloud::Unread::Refused(why)) => {
                self.sidebar.notify(Level::Error, why);
                true
            }
        }
    }

    #[must_use]
    fn read_brief(&mut self, brief: &str) -> bool {
        let mut dirty = false;
        match self.desktop.reader() {
            Reader::This(voiced) => match self.aloud(voiced).brief(brief) {
                Ok(()) => {}
                Err(aloud::Unread::Nothing(nothing)) => {
                    self.sidebar.notify(Level::Info, nothing.to_string());
                    dirty = true;
                }
                Err(aloud::Unread::Refused(why)) => {
                    self.sidebar.notify(Level::Error, why);
                    dirty = true;
                }
            },
            Reader::Another(holder) => holder.brief(brief),
            Reader::Nobody(nobody) => {
                self.say_nobody(nobody);
                dirty = true;
            }
        }
        dirty
    }

    #[must_use]
    fn stop_aloud(&mut self) -> bool {
        let mut dirty = false;
        match self.desktop.reader() {
            Reader::This(voiced) => self.aloud(voiced).press(aloud::Button::Stop),
            Reader::Another(holder) => holder.stopped(),
            Reader::Nobody(nobody) => {
                self.say_nobody(nobody);
                dirty = true;
            }
        }
        dirty
    }

    fn hush(&mut self) {
        match self.desktop.reader() {
            Reader::This(_) => {
                if let Some(aloud) = &mut self.aloud
                    && aloud.shown().is_some()
                {
                    aloud.press(aloud::Button::Stop);
                }
            }
            Reader::Another(holder) => holder.stopped(),
            Reader::Nobody(_) => {}
        }
    }

    fn hands_free_turned(&mut self, folder: &talk::Folder, freed: io::Result<bool>, now: Moment) {
        let (level, said) = match freed {
            Ok(true) => {
                let _ = self.hands_free.talk.turn(self.desktop.reads_aloud());
                self.hands_free.looked = Some(now.steady);
                let said = match (voiced::VOICE, self.desktop.reads_aloud()) {
                    (Err(voiced::NoVoice), _) => format!(
                        "talk: hands-free is on, for a lune with a voice: {}",
                        voiced::NoVoice::TEXT
                    ),
                    (Ok(_), true) => "talk: hands-free is on: talk, and what you say goes to \
                        Talk when you stop. Its answers are read aloud. Say \"stop listening\" \
                        to turn it off"
                        .to_owned(),
                    (Ok(_), false) => "talk: hands-free is on: the lune that reads aloud \
                        listens. Say \"stop listening\" to turn it off"
                        .to_owned(),
                };
                (Level::Info, said)
            }
            Ok(false) => {
                let _ = self.hands_free.talk.turn(false);
                self.hands_free.ear = None;
                self.hands_free.looked = Some(now.steady);
                (Level::Info, "talk: hands-free is off".to_owned())
            }
            Err(error) => (
                Level::Error,
                format!(
                    "talk: hands-free stays as it was: {}: {error}",
                    folder.root().display()
                ),
            ),
        };
        self.notice_at(level, said, now);
    }

    fn hears_hands_free(&self, number: NonZeroU64) -> bool {
        self.hands_free
            .ear
            .as_ref()
            .is_some_and(|ear| ear.number == number)
    }

    #[must_use]
    fn hands_free_spoken(&mut self, spoken: Spoken, now: Moment) -> bool {
        let Spoken::Ended(ended) = spoken else {
            return false;
        };
        let ear = self
            .hands_free
            .ear
            .take()
            .expect("a hands-free ear heard it");
        let said = match ended {
            Ok(said) => said,
            Err(why) => {
                self.hands_free_off();
                let why = format!("talk: hands-free is off: {why}");
                self.notice_at(Level::Error, why, now);
                return true;
            }
        };
        match self.hands_free.talk.heard(&said, ear.mic) {
            hands_free::Heard::Nothing => false,
            hands_free::Heard::Hush => {
                self.hush();
                false
            }
            hands_free::Heard::Off => {
                self.hands_free_off();
                true
            }
            hands_free::Heard::Send(said) => {
                match self.sidebar.talk_agent() {
                    Some((key, _)) => self.queue_effect(Effect::TalkSend { key, said }),
                    None => {
                        self.hands_free.talk.sent(false, now.steady);
                        self.notice_at(Level::Error, UNSENT_TO_TALK.to_owned(), now);
                    }
                }
                true
            }
        }
    }

    fn hands_free_off(&mut self) {
        let _ = self.hands_free.talk.turn(false);
        self.hands_free.ear = None;
        if let Ok(at) = self.sidebar.talk() {
            let root = PathBuf::from(at.as_str());
            self.queue_effect(Effect::TalkHandsFree {
                root,
                free: Some(false),
            });
        }
    }

    #[must_use]
    fn sync_hands_free(&mut self, now: Moment) -> bool {
        let holds = self.desktop.reads_aloud();
        let mut dirty = false;
        let look = self
            .hands_free
            .looked
            .is_none_or(|looked| now.steady.saturating_duration_since(looked) >= HANDS_FREE_LOOK);
        if look {
            self.hands_free.looked = Some(now.steady);
            let free = self.sidebar.talk().ok().is_some_and(|at| {
                let folder = talk::Folder::at(PathBuf::from(at.as_str()));
                folder.hands_free().unwrap_or(false)
            });
            dirty |= self.hands_free.talk.turn(holds && free);
        } else if !holds {
            dirty |= self.hands_free.talk.turn(false);
        }
        let reading = self.aloud_shown().is_some();
        let status = self.sidebar.talk_agent().map(|(_, status)| status);
        let talking = Talking::of(status.as_ref());
        dirty |= self.hands_free.talk.seen(reading, talking, now.steady);
        let dictating = matches!(self.over, Some(Over::Dictation(..)));
        let wanted = if dictating {
            Mic::Closed
        } else {
            self.hands_free.talk.mic()
        };
        if self.hands_free.ear.as_ref().map(|ear| ear.mic) != Some(wanted) {
            self.hands_free.ear = None;
            if wanted != Mic::Closed {
                self.hands_free.ear = self.open_ear(wanted);
            }
        }
        dirty
    }

    fn open_ear(&mut self, mic: Mic) -> Option<Ear> {
        assert_ne!(mic, Mic::Closed, "only an open mic has an ear");
        let Reader::This(voiced) = self.desktop.reader() else {
            return None;
        };
        if !speech::fetched() {
            if self.fetching.is_none() {
                match speech::fetch(voiced, &self.events) {
                    Ok(asking) => {
                        self.fetching = Some(Fetch {
                            _asking: asking,
                            got: 0,
                        });
                        let said = "talk: hands-free listens once lune has fetched its speech \
                            model";
                        self.sidebar.notify(Level::Info, said.to_owned());
                    }
                    Err(busy) => {
                        let why = format!("talk: the speech model did not come: {busy}");
                        self.sidebar.notify(Level::Error, why);
                    }
                }
            }
            return None;
        }
        let number = self.next_dictation();
        let speech = self.speech.get_or_insert_with(|| Speech::start(voiced));
        let listening = speech.listen(number, voiced::Ends::Paused, &self.events);
        Some(Ear {
            number,
            mic,
            _listening: listening,
        })
    }

    fn dictation_stopping(&self, under: &Where) -> dictation::Stopping {
        if matches!(under, Where::Session(_)) && self.in_talk() {
            dictation::Stopping::Sends
        } else {
            dictation::Stopping::Writes
        }
    }

    fn in_talk(&self) -> bool {
        let Some(viewed) = self.viewed() else {
            return false;
        };
        let Ok(at) = self.sidebar.talk() else {
            return false;
        };
        let projects = self.projected.projects(&Machine::Local);
        *viewed.machine() == Machine::Local
            && projects.iter().any(|project| {
                project.dir == *at
                    && project
                        .worktrees()
                        .iter()
                        .any(|worktree| worktree.id == viewed.worktree())
            })
    }

    fn say_nobody(&mut self, nobody: desktop::Nobody) {
        match nobody {
            desktop::Nobody::Unreached => self.sidebar.say(Standing::NoReader),
            desktop::Nobody::Unavailable(why) => {
                self.sidebar.notify(Level::Info, why.text().to_owned());
            }
        }
    }

    fn hold_aloud(&mut self) {
        let here = matches!(
            &self.over,
            Some(Over::Dictation(dictation, _)) if dictation.hearing_now()
        );
        self.desktop.dictating(here);
        if let Some(aloud) = &mut self.aloud {
            aloud.hold(here || self.desktop.another_dictates());
        }
    }

    fn undictate(&mut self, dictated: Option<Dictated>, now: SystemTime) {
        let open = self
            .over
            .take_if(|over| matches!(over, Over::Dictation(..)));
        let Some(Over::Dictation(_, under)) = open else {
            return;
        };
        let side = self.pane.side();
        match under {
            Where::Session(agent) => {
                self.give(side, None, now);
                let Some(dictated) = dictated else {
                    return;
                };
                let here = self.sidebar.here_agent() == agent;
                let dictated = if here { dictated } else { dictated.moved() };
                let Dictated { written, sends, .. } = dictated;
                let harness = agent.map_or(agents::Harness::ClaudeCode, |agent| agent.harness);
                for paste in pastes(&written, harness) {
                    let _ = self.paste(&paste);
                }
                if sends {
                    let _ = self.key_to_session(
                        &PressedKey::press(KeyCode::Enter, KeyModifiers::NONE),
                        now,
                    );
                }
            }
            Where::Ask(ask) => {
                let mut ask = ask.into_inner();
                if let Some(dictated) = &dictated {
                    ask.dictated(&dictated.written.to_string());
                }
                self.give(side, Some(Over::Ask(ask)), now);
                if dictated.is_some_and(|dictated| dictated.sends) {
                    self.converse();
                }
            }
            Where::Issue(mut issue) => {
                if let Some(dictated) = &dictated {
                    issue.dictated(&dictated.written.to_string());
                }
                let sends = dictated.is_some_and(|dictated| dictated.sends) && issue.ready();
                self.give(side, Some(Over::Issue(issue)), now);
                if sends {
                    self.draft_issue();
                }
            }
        }
    }

    #[must_use]
    fn fetched(&mut self, fetched: &Fetched) -> bool {
        let mut dirty = false;
        match fetched {
            Fetched::Got(got) => {
                if let Some(fetch) = &mut self.fetching {
                    fetch.got = *got;
                }
            }
            Fetched::Ended(ended) => {
                self.fetching = None;
                let shown = matches!(self.over, Some(Over::Dictation(..)));
                if let (Err(why), false) = (ended, shown) {
                    self.sidebar.notify(
                        Level::Error,
                        format!("the speech model did not come: {why}"),
                    );
                    dirty = true;
                }
            }
        }
        if let Some(Over::Dictation(dictation, _)) = &mut self.over {
            dictation.fetched(fetched);
            dirty = true;
        }
        dirty
    }

    fn step(&mut self, direction: Direction, no_box: NoBox, now: SystemTime) {
        match (self.pane.side(), direction) {
            (SplitSide::Sidebar(_), Direction::Left) => {}
            (SplitSide::Sidebar(_), Direction::Right) => {
                self.enter_normal(now);
            }
            (SplitSide::Session(_) | SplitSide::Collapsed(_), Direction::Left) => {
                if self.home().is_some() || matches!(self.pane.right(), Some(Right::Making(_))) {
                    self.step_to_sidebar(no_box, now);
                } else {
                    self.step_asked(direction, now);
                }
            }
            (SplitSide::Sidebar(_), Direction::Up | Direction::Down)
            | (
                SplitSide::Session(_) | SplitSide::Collapsed(_),
                Direction::Right | Direction::Up | Direction::Down,
            ) => self.step_asked(direction, now),
        }
    }

    fn step_asked(&mut self, direction: Direction, now: SystemTime) {
        let target = self.pane.side().session(ViewMode::Normal);
        if self.pane.side() != target || self.sidebar.holding() != Holding::Nothing {
            self.enter_normal(now);
        }
        let _ = self.pane.with_viewed_mut(|right| right.step(direction));
    }

    fn step_to_sidebar(&mut self, no_box: NoBox, now: SystemTime) {
        self.give(SplitSide::Sidebar(SidebarSide::Pinned), None, now);
        assert_eq!(
            self.pane.side(),
            SplitSide::Sidebar(SidebarSide::Pinned),
            "stepping to the sidebar focuses the expanded sidebar"
        );
        let held = matches!(
            self.open_holder(no_box),
            OpenHolder::Sidebar(_)
                | OpenHolder::Log(Beneath::Sidebar)
                | OpenHolder::DiffPanel(Beneath::Sidebar)
        );
        assert!(held, "the sidebar holds the keys");
    }

    fn leave_insert_to_sidebar(&mut self, route: InsertRoute, now: Moment) {
        let side = self.pane.side();
        assert!(side.is_insert(), "only Insert is left for the sidebar");
        self.give(SplitSide::Sidebar(SidebarSide::Pinned), None, now.system);
        assert!(
            matches!(self.open_holder(NoBox(())), OpenHolder::Sidebar(_)),
            "Esc from Insert gives keys directly to the sidebar"
        );
        assert!(
            self.left_insert.is_none(),
            "a focus change forgets a left Insert"
        );
        if let InsertTarget::Terminal(view) = route.target {
            self.left_insert = Some(LeftInsert {
                view,
                side,
                at: now.steady,
            });
        }
    }

    #[must_use]
    fn esc_again(&mut self, left: &LeftInsert, key: &PressedKey, now: Moment) -> bool {
        if key.chord() != NORMAL || key.kind() != PressKind::Press {
            return false;
        }
        let Some(since) = now.steady.checked_duration_since(left.at) else {
            return false;
        };
        if since > ESC_AGAIN {
            return false;
        }
        if !matches!(self.holder(), Holder::Sidebar(Holding::Nothing)) {
            return false;
        }
        assert!(
            matches!(self.key_route(), KeyRoute::Normal),
            "an idle sidebar takes keys in Normal"
        );
        let target = InsertTarget::Terminal(left.view.clone());
        if self.pane.insert_target().as_ref() != Some(&target) {
            return false;
        }
        assert!(left.side.is_insert(), "a left Insert returns to Insert");
        self.give(left.side, None, now.system);
        let back = match self.key_route() {
            KeyRoute::Insert(route) => route.target == target,
            KeyRoute::Locked(view) => view == left.view,
            KeyRoute::Normal => false,
        };
        assert!(back, "Esc Esc returns to the view it left");
        let _ = self.key_to_session(key, now.system);
        assert!(self.left_insert.is_none(), "Esc Esc is no first Esc");
        true
    }

    #[must_use]
    fn cross(&mut self, across: Across, now: SystemTime) -> bool {
        let Some(no_box) = self.no_box() else {
            let _ = self.pane.with_viewed_mut(Viewed::crossed_edge);
            return false;
        };
        if !matches!(
            self.open_holder(no_box),
            OpenHolder::Terminal(_)
                | OpenHolder::Log(Beneath::Terminal)
                | OpenHolder::DiffPanel(Beneath::Terminal)
        ) {
            let _ = self.pane.with_viewed_mut(Viewed::crossed_edge);
            return false;
        }
        let Some(right) = self.viewed() else {
            return false;
        };
        let on = right.machine().clone();
        let (before, after) = self.projected.tabs_beside(&on, right.worktree());
        match (across, before, after) {
            (Across::Before, Some(beside), _) | (Across::After, _, Some(beside)) => {
                self.go_worktree(&on, beside, None, now);
                true
            }
            (Across::Before, None, _) => {
                self.step_to_sidebar(no_box, now);
                true
            }
            (Across::After, _, None) => {
                let _ = self.pane.with_viewed_mut(Viewed::stayed_at_edge);
                false
            }
        }
    }

    fn go(&mut self, machine: &Machine, place: &Place, now: SystemTime) -> Navigated {
        match self.go_project(machine, place, now) {
            Ok(()) => Navigated::Shown,
            Err(why) => {
                self.sidebar.notify(Level::Error, why);
                Navigated::Refused
            }
        }
    }

    fn go_project(
        &mut self,
        machine: &Machine,
        place: &Place,
        now: SystemTime,
    ) -> Result<(), String> {
        let listed = place.listed();
        let session = listed.name();
        let Some(project) = self.projected.project(machine, listed.project()) else {
            if let Machine::Remote(destination) = machine
                && !self.projected.reaches(machine)
            {
                return Err(format!("luned does not reach {destination} now"));
            }
            return Err(format!("{session} is no project luned keeps"));
        };
        let shows = |worktree| {
            self.viewed()
                .is_some_and(|right| right.machine() == machine && right.worktree() == worktree)
        };
        match place {
            Place::Session(_) => self.go_home(machine, project.id, now),
            Place::Worktree(place) => {
                let held = project.worktrees().iter().any(|it| it.id == place.worktree);
                if !held {
                    return Err(format!("{session} holds no such worktree"));
                }
                if !shows(place.worktree) {
                    self.go_worktree(machine, place.worktree, None, now);
                }
            }
            Place::View(place) => {
                let view_key = place.view();
                let (worktree, view) = view_location(project, view_key)
                    .ok_or_else(|| format!("luned lists no view {view_key} in {session}"))?;
                self.go_worktree(machine, worktree, Some(view), now);
            }
            Place::Sleeping(place) => {
                let held = project
                    .worktrees()
                    .iter()
                    .any(|it| it.id == place.worktree.worktree);
                if !held {
                    return Err(format!("{session} holds no such worktree"));
                }
                self.go_worktree(machine, place.worktree.worktree, Some(place.view), now);
            }
            Place::NonTerminal(place) => {
                let held = project
                    .worktrees()
                    .iter()
                    .find(|it| it.id == place.worktree.worktree)
                    .is_some_and(|it| {
                        matches!(
                            it.view(place.view),
                            Some(rows::View::NonTerminal { kind, .. }) if *kind == place.kind
                        )
                    });
                if !held {
                    return Err(format!("luned lists no view {} in {session}", place.view));
                }
                self.go_worktree(machine, place.worktree.worktree, Some(place.view), now);
            }
        }
        Ok(())
    }

    fn go_worktree(
        &mut self,
        on: &Machine,
        worktree: WorktreeId,
        terminal: Option<ViewId>,
        now: SystemTime,
    ) {
        self.clear_window_moves();
        let shown = if let Some(shown) = self.pane.with_viewed_mut(|right| right.go(on, worktree)) {
            shown
        } else {
            self.unshow_right();
            let (size, greeting) = (layout_size(self.areas().1), greeting(self.colours));
            let (folder, events) = (self.luned.clone(), &self.events);
            let (number, on) = (self.shown_number_dropped + 1, on.clone());
            let runs_in = self.runs_in;
            let (started, shown) = Viewed::start(
                number, folder, on, worktree, size, greeting, runs_in, events,
            );
            self.replace_right(Right::Worktree(started));
            shown
        };
        if let Err(why) = shown {
            self.sidebar.notify(Level::Error, lost_layout(&why));
        }
        self.with_shown(|right| {
            assert_eq!(right.machine(), on, "lune shows the machine it went to");
            assert_eq!(
                right.worktree(),
                worktree,
                "lune shows the worktree it went to"
            );
            if let Some(terminal) = terminal {
                right.focus_view(terminal);
            }
        });
        self.seat(now);
        self.record_usage(now);
        let _ = self.sync_tabs();
        let _ = self.sync_flash_tiles(self.layout().views);
    }

    fn with_shown<R>(&mut self, change: impl FnOnce(&mut Viewed) -> R) -> R {
        self.pane
            .with_viewed_mut(change)
            .expect("lune went to a worktree")
    }

    #[cfg(test)]
    fn shown(&mut self) -> &mut Viewed {
        self.viewed_mut().expect("lune went to a worktree")
    }

    fn leave_view(&mut self, now: SystemTime) {
        let (on, left) = match self.pane.right() {
            Some(Right::Worktree(right)) => (right.machine().clone(), Some(right.worktree())),
            Some(Right::Home(shown)) => (shown.on.clone(), None),
            Some(Right::Making(shown)) => (shown.on.clone(), None),
            None => return,
        };
        self.go_other_than(&on, left, now);
    }

    fn go_other_than(&mut self, on: &Machine, left: Option<WorktreeId>, now: SystemTime) {
        let held = |machine: &Machine| {
            let projects = self.projected.projects(machine).iter();
            let worktrees = projects.flat_map(rows::Project::worktrees);
            let open = worktrees.filter(|it| !it.views.is_empty());
            let others = open.filter(|it| machine != on || Some(it.id) != left);
            projects::last_used(others.map(|it| (it.id, it.used)))
        };
        let other = held(on).map(|id| (on.clone(), id));
        let other = other.or_else(|| held(&Machine::Local).map(|id| (Machine::Local, id)));
        match other {
            Some((machine, other)) => self.go_worktree(&machine, other, None, now),
            None => self.unview(now),
        }
    }

    fn unview(&mut self, now: SystemTime) {
        self.drop_shown();
        self.sidebar.unseat(now);
        self.give(SplitSide::Sidebar(SidebarSide::Pinned), None, now);
    }

    fn seat(&mut self, now: SystemTime) {
        let right = match self.pane.right() {
            None => return,
            Some(Right::Making(_)) => {
                self.sidebar.unseat(now);
                return;
            }
            Some(Right::Home(shown)) => {
                let (on, project) = (shown.on.clone(), shown.project);
                if self.projected.project(&on, project).is_some() {
                    self.sidebar.sit(
                        Seat {
                            on,
                            project,
                            at: Sitting::Home,
                        },
                        now,
                    );
                } else {
                    self.sidebar.unseat(now);
                }
                return;
            }
            Some(Right::Worktree(right)) => right,
        };
        let (on, worktree) = (right.machine().clone(), right.worktree());
        let Some((project, shown_worktree)) = self.projected.holding(&on, worktree) else {
            return;
        };
        let view = right
            .focused()
            .and_then(|focused| match shown_worktree.view(focused)? {
                rows::View::Terminal(terminal) => {
                    terminal.key().map(ViewKey::of).map(SeatedView::Terminal)
                }
                rows::View::NonTerminal { id, .. } => Some(SeatedView::NonTerminal(*id)),
            });
        let layout = match (right.arranged(), view) {
            (Some((arranged, version)), view) => SeatedLayout::Live {
                arranged,
                version,
                view,
            },
            (None, Some(view)) => {
                assert!(
                    !right.live(),
                    "a live worktree with a focused view has an arrangement"
                );
                SeatedLayout::Disconnected(view)
            }
            (None, None) => SeatedLayout::Unlaid,
        };
        let at = Sitting::Worktree { worktree, layout };
        self.sidebar.sit(
            Seat {
                on,
                project: project.id,
                at,
            },
            now,
        );
    }

    #[must_use]
    fn heeded(&mut self, heeded: Heeded, now: SystemTime) -> bool {
        let dirty = match heeded {
            Heeded::Quiet => return false,
            Heeded::Changed | Heeded::Followed => true,
            Heeded::Edged(across) => self.cross(across, now),
            Heeded::Sent(worktree) => {
                let Some(right) = self.viewed() else {
                    return false;
                };
                let on = right.machine().clone();
                self.go_worktree(&on, worktree, None, now);
                true
            }
            Heeded::Note(note) => {
                self.sidebar.notify(Level::Error, note);
                true
            }
            Heeded::Copy(excerpt) => {
                self.clip_after(Clip::Excerpt(excerpt));
                false
            }
            Heeded::Emptied => {
                self.leave_view(now);
                true
            }
            Heeded::Forgotten(why) => {
                self.leave_view(now);
                self.sidebar
                    .notify(Level::Error, format!("luned's layout: {why}"));
                true
            }
            Heeded::Lost(why) => {
                self.sidebar.notify(Level::Error, lost_layout(&why));
                true
            }
        };
        self.seat(now);
        self.record_usage(now);
        dirty | self.sync_tabs()
    }

    fn make_worktree(&mut self, make: MakeWorktree) -> bool {
        if self.refuse_naming(None, |busy| format!("menu: {busy}")) {
            return false;
        }
        self.naming_on(make);
        true
    }

    fn refuse_naming(&mut self, menu: Option<MenuId>, said: impl FnOnce(&str) -> String) -> bool {
        if self.naming == Naming::Idle {
            return false;
        }
        match menu {
            Some(menu) => self.sidebar.unmade(menu, said(NAMING)),
            None => self.sidebar.notify(Level::Info, said(NAMING)),
        }
        true
    }

    fn naming_on(&mut self, make: MakeWorktree) {
        assert_eq!(
            self.naming,
            Naming::Idle,
            "lune names one session at a time"
        );
        self.naming = Naming::Busy;
        self.queue_effect(Effect::Make(make));
    }

    fn make_refused(&mut self, menu: Option<MenuId>, why: String) {
        assert_eq!(
            self.naming,
            Naming::Busy,
            "a make refusal only follows an in-flight make"
        );
        self.naming = Naming::Idle;
        match menu {
            Some(menu) => self.sidebar.unmade(menu, why),
            None => self.sidebar.notify(Level::Error, why),
        }
        self.pacing.mark_dirty();
    }

    fn named(&mut self, made: Made, now: SystemTime) {
        assert_eq!(
            self.naming,
            Naming::Busy,
            "a session was named that `name` did not name"
        );
        self.naming = Naming::Idle;
        match made {
            Made::Worktree {
                on,
                made: Ok(Landing::Worktree(made)),
            } => {
                self.go_worktree(&on, made.worktree(), None, now);
                self.give_opened(Opener::LetGo, now);
            }
            Made::Worktree {
                on,
                made: Ok(Landing::Unopened(project)),
            } => {
                self.go_home(&on, project, now);
                self.give_opened(Opener::LetGo, now);
            }
            Made::Worktree { made: Err(why), .. } => {
                self.sidebar.notify(Level::Error, why);
            }
            Made::Pulled { menu, made } => self.pulled_made(menu, made, now),
        }
    }

    fn pulled_made(&mut self, menu: MenuId, made: Result<Pulled, String>, now: SystemTime) {
        let made = match made {
            Ok(made) => made,
            Err(why) => return self.sidebar.unmade(menu, format!("menu: {why}")),
        };
        let watched = self.pane.right().and_then(Right::making) == Some(menu);
        let of = self
            .sidebar
            .finish_making(menu)
            .expect("a pulled menu is a making");
        let Pulled { on, pulled } = made;
        if !watched {
            let (level, why) = match &pulled {
                worktrees::Pulled::Unopened { why, .. } => (Level::Error, format!(": {why}")),
                worktrees::Pulled::Went(_) | worktrees::Pulled::Opened { .. } => {
                    (Level::Info, String::new())
                }
            };
            return self
                .sidebar
                .notify(level, format!("menu: {of}'s worktree is ready{why}"));
        }
        let (worktree, focus, unrun) = match pulled {
            worktrees::Pulled::Went(worktree) => (worktree, None, None),
            worktrees::Pulled::Opened { worktree, view } => (worktree, Some(view), None),
            worktrees::Pulled::Unopened { worktree, why } => (worktree, None, Some(why)),
        };
        self.go_worktree(&on, worktree, focus, now);
        self.give_opened(Opener::LetGo, now);
        if let Some(why) = unrun {
            self.sidebar.notify(Level::Error, format!("menu: {why}"));
        }
    }

    fn give_opened(&mut self, opener: Opener, now: SystemTime) {
        assert!(self.pane.right().is_some(), "lune shows the view it opened");
        match opener {
            Opener::Holds => {
                self.enter_insert(now);
                let afloat = matches!(self.holder(), Holder::Sidebar(Holding::Afloat));
                assert!(
                    !afloat,
                    "the menu that opened the view holds the keys no longer"
                );
            }
            Opener::LetGo => self.let_new_view_hold(now),
        }
    }

    fn overlay(&self) -> PanelOverlay {
        if self.log.is_some() {
            PanelOverlay::Log
        } else if self.diff_panel.is_some() {
            PanelOverlay::DiffPanel
        } else {
            PanelOverlay::None
        }
    }

    fn no_box(&self) -> Option<NoBox> {
        self.over.is_none().then_some(NoBox(()))
    }

    fn open_holder(&self, _no_box: NoBox) -> OpenHolder {
        OpenHolder::of(self.pane.side(), self.overlay(), self.sidebar.holding())
    }

    fn holder(&self) -> Holder<'_> {
        Holder::of(
            self.pane.side(),
            self.over.as_ref(),
            self.overlay(),
            self.sidebar.holding(),
        )
    }

    fn room(&self) -> Room {
        match self.over {
            Some(_) => Room::Boxed,
            None => Room::Free,
        }
    }

    fn covered(&self) -> bool {
        if self.log.is_some() {
            return true;
        }
        match self.holder() {
            Holder::Box(_) | Holder::Log(_) | Holder::Sidebar(Holding::Afloat) => true,
            Holder::Terminal(_)
            | Holder::DiffPanel(_)
            | Holder::Sidebar(
                Holding::Nothing
                | Holding::Chord
                | Holding::Search
                | Holding::Flash
                | Holding::Reorder
                | Holding::Menu
                | Holding::Press,
            ) => false,
        }
    }

    fn tell(&mut self) {
        let reported = self.reported_focus();
        if reported == self.reported {
            return;
        }
        self.reported = reported;
        if self.focused {
            self.tell_focus(reported == Reported::Focused);
        }
    }

    fn layout(&self) -> Layout {
        let own = if self.pane.collapsed() {
            sidebar::COLLAPSED
        } else {
            self.width.columns()
        };
        let (sidebar, right, bar) = areas(self.frame, own);
        let (views, diff) = diff_panel::split_right(right, self.diff_panel.is_some());
        assert_eq!(
            views.width + diff.width,
            right.width,
            "views and diff partition right width"
        );
        assert_eq!(
            sidebar.width + views.width + diff.width,
            self.frame.width,
            "sidebar, views, and diff partition frame width"
        );
        Layout {
            sidebar,
            views,
            diff,
            right,
            bar,
        }
    }

    fn areas(&self) -> (Rect, Rect, Rect) {
        let layout = self.layout();
        (layout.sidebar, layout.views, layout.bar)
    }

    fn sync_overlay_focus(&mut self, wall: SystemTime) {
        self.clear_window_moves();
        let _ = self.sync_visual(VisualExit::KeepScroll);
        let overlay = self.overlay();
        self.sidebar
            .focus(self.pane.keys(self.over.as_ref(), overlay), wall);
        self.tell();
    }

    fn sync_areas(&mut self, wall: SystemTime) {
        let layout = self.layout();
        if self.pane.collapsed() {
            self.sidebar.collapse(layout.sidebar);
        } else {
            self.sidebar.place(layout.sidebar);
        }
        self.sync_right_and_overlay_areas(layout, wall);
    }

    fn sync_sidebar_and_areas(&mut self, wall: SystemTime) {
        let layout = self.layout();
        let display = if self.pane.collapsed() {
            SidebarDisplay::Collapsed {
                area: layout.sidebar,
            }
        } else {
            let overlay = self.overlay();
            SidebarDisplay::Expanded {
                area: layout.sidebar,
                keys: self.pane.keys(self.over.as_ref(), overlay),
            }
        };
        self.sidebar.sync_display(display, wall);
        self.sync_right_and_overlay_areas(layout, wall);
    }

    fn sync_right_and_overlay_areas(&mut self, layout: Layout, wall: SystemTime) {
        let size = window(layout.views);
        let _ = self
            .pane
            .with_viewed_mut(|right| right.resize(size.columns, size.lines));
        if let Some(open) = &mut self.diff_panel {
            open.panel.resize(layout.diff);
        }
        if self.log.is_some() && !log_window::fits(layout.right) {
            self.log = None;
            self.sidebar.notify(Level::Info, LOG_NO_ROOM.to_owned());
            self.sync_overlay_focus(wall);
        }
    }

    fn resize_frame(&mut self, frame: Rect, wall: SystemTime) {
        if frame == self.frame {
            return;
        }
        self.frame = frame;
        self.sync_areas(wall);
    }

    fn cancel_over(&mut self, previous: Option<Over>) {
        match previous {
            Some(Over::Brief(briefing)) if briefing.turning() => {
                self.effects.cancel_brief(briefing.number());
            }
            Some(Over::Ask(ask)) => {
                if let Some(turn) = ask.turning_turn() {
                    self.effects.cancel_ask(turn);
                }
            }
            Some(Over::Picker(picker)) => {
                if let Some((slot, waiting)) = picker.into_waiting() {
                    self.sidebar.keep_waiting(slot, waiting);
                }
            }
            Some(Over::Issue(issue)) => {
                if let Some(attempt) = issue.writing_attempt() {
                    self.effects.cancel_issue_draft(issue.number(), attempt);
                }
                issue.close(&mut self.unfiled);
            }
            Some(Over::Ack(ack)) => {
                if ack.checking() {
                    self.effects.cancel_ack_inspect(ack.number());
                }
            }
            Some(Over::ReviewPost(post)) => {
                if post.checking() {
                    self.effects.cancel_review_post_inspect(post.number());
                }
            }
            Some(Over::Dictation(_, Where::Issue(issue))) => {
                issue.close(&mut self.unfiled);
            }
            Some(
                Over::Brief(_)
                | Over::PastReviews(_)
                | Over::Forwards(_)
                | Over::Update(_)
                | Over::Dictation(..),
            )
            | None => {}
        }
    }

    fn assert_flash_peek_invariant(&self) {
        if self.pane.side().is_flash_peek() {
            assert_eq!(
                self.sidebar.holding(),
                Holding::Flash,
                "Peek::Flash only exists while flash holds the sidebar"
            );
        }
    }

    fn give(&mut self, side: SplitSide, over: Option<Over>, wall: SystemTime) {
        self.left_insert = None;
        self.clear_window_moves();
        let previous_side = self.pane.side();
        let side = if over.is_some() && side.is_flash_peek() {
            side.session(ViewMode::Normal)
        } else {
            side
        };
        let side = self.pane.set_side(side);
        let previous = mem::replace(&mut self.over, over);
        self.cancel_over(previous);
        let collapsed = self.pane.collapsed();
        if collapsed || self.over.is_some() {
            self.let_go_chrome();
        }
        let left_right_pane = side.is_sidebar() || self.over.is_some();
        if left_right_pane {
            let _ = self.pane.with_viewed_mut(Viewed::forget_step);
        }
        let on_exit = give_visual_exit(previous_side, side, self.over.is_some(), self.held);
        let _ = self.sync_visual(on_exit);
        self.sync_sidebar_and_areas(wall);
        assert!(
            self.sidebar.floating().is_none(),
            "a focus change closes what floats"
        );
        self.assert_flash_peek_invariant();
        self.hold_aloud();
        self.tell();
    }

    fn open_flash(&mut self, wall: SystemTime) {
        if self.overlay() != PanelOverlay::None || self.sidebar.pressed() {
            return;
        }
        let previous_side = self.pane.side();
        if !previous_side.is_sidebar() || self.over.is_some() {
            let target = SplitSide::Sidebar(previous_side.sidebar_browsing());
            self.give(target, None, wall);
        }
        let views = self.layout().views;
        let tiles = self.right_flash_tiles(views);
        if self.sidebar.open_flash(&tiles) {
            if previous_side.collapsed() {
                let side = self
                    .pane
                    .set_side(SplitSide::Sidebar(SidebarSide::Peek(Peek::Flash)));
                assert_eq!(
                    side,
                    SplitSide::Sidebar(SidebarSide::Peek(Peek::Flash)),
                    "collapsed flash remembers to collapse when cancelled"
                );
            }
            assert_eq!(self.sidebar.holding(), Holding::Flash);
            assert!(self.pane.is_sidebar(), "open_flash focuses the sidebar");
            self.assert_flash_peek_invariant();
            self.tell();
        } else if !previous_side.is_sidebar() {
            self.give(previous_side, None, wall);
        }
    }

    fn right_flash_tiles(&self, views: Rect) -> flash::RightTiles {
        let Some(Right::Worktree(shown)) = self.pane.right() else {
            return flash::RightTiles::empty();
        };
        let (_, drawn) = shown.drawn_tiles(views);
        let right_tiles: Vec<flash::RightTile> = drawn
            .into_iter()
            .map(|tile| flash::RightTile {
                machine: shown.machine().clone(),
                worktree: shown.worktree(),
                view: tile.view,
                title: tile.title,
            })
            .collect();
        flash::RightTiles::try_from_vec(right_tiles)
            .expect("drawn tiles stay within layout view bound")
    }

    fn sync_flash_tiles(&mut self, views: Rect) -> Option<(Machine, Rect, DrawnTiles)> {
        self.sidebar.flash()?;
        let Some(Right::Worktree(shown)) = self.pane.right() else {
            self.sidebar.sync_flash(&flash::RightTiles::empty());
            return None;
        };
        let machine = shown.machine().clone();
        let worktree = shown.worktree();
        let (tile_views, drawn) = shown.drawn_tiles(views);
        let right_tiles: Vec<flash::RightTile> = drawn
            .iter()
            .map(|tile| flash::RightTile {
                machine: machine.clone(),
                worktree,
                view: tile.view,
                title: tile.title.clone(),
            })
            .collect();
        let right_tiles = flash::RightTiles::try_from_vec(right_tiles)
            .expect("drawn tiles stay within layout view bound");
        self.sidebar.sync_flash(&right_tiles);
        Some((machine, tile_views, drawn))
    }

    fn enter_insert(&mut self, wall: SystemTime) {
        let enters = match self.holder() {
            Holder::Sidebar(_)
            | Holder::Terminal(ViewMode::Normal)
            | Holder::Log(Beneath::Sidebar)
            | Holder::DiffPanel(Beneath::Sidebar) => true,
            Holder::Terminal(ViewMode::Insert)
            | Holder::Box(_)
            | Holder::Log(Beneath::Terminal)
            | Holder::DiffPanel(Beneath::Terminal) => false,
        };
        if enters {
            let was_peeking = self.pane.side().is_peeking();
            let next = self.pane.side().session(ViewMode::Insert);
            self.give(next, None, wall);
            if !self.pane.is_sidebar_only() {
                assert!(!self.pane.is_sidebar(), "enter_insert leaves the sidebar");
                if self.pane.insert_target().is_some() {
                    assert!(
                        self.pane.side().is_insert(),
                        "enter_insert enters Insert on an insertable right pane"
                    );
                }
                if was_peeking {
                    assert!(
                        self.pane.collapsed(),
                        "enter_insert collapses a peeking sidebar"
                    );
                }
            }
        }
    }

    fn enter_normal(&mut self, wall: SystemTime) {
        let next = self.pane.side().session(ViewMode::Normal);
        self.give(next, None, wall);
        assert_eq!(
            self.mode(),
            statusbar::Mode::Normal,
            "enter_normal leaves App in Normal mode"
        );
    }

    #[must_use]
    fn focus_window(&mut self, focused: bool) -> bool {
        self.focused = focused;
        self.desktop.focus(focused);
        self.focus_alerts();
        let mut dirty = false;
        if !focused
            && let Some(Over::Dictation(dictation, _)) = &mut self.over
            && dictation.unfocused()
        {
            dirty = true;
        }
        if !focused {
            let hover_before = self.hover();
            let was_pressed = self.sidebar.pressed()
                || matches!(self.held, Held::Edge { .. })
                || self.ask_pressed();
            self.pointer = None;
            let unselected = self.cancel_capture();
            if was_pressed || unselected || self.hover() != hover_before {
                dirty = true;
            }
        }
        if self.reported == Reported::Focused {
            self.tell_focus(focused);
        }
        dirty
    }

    fn look(&self) -> moonlight::Look {
        self.appearance.look(self.colours.background())
    }

    fn answered(&mut self, answer: Answer) -> bool {
        let before = self.look();
        let mut dirty = false;
        match answer {
            Answer::Foreground(_) | Answer::Background(_) => self.colours.hear(answer),
            Answer::Turned(_) => {
                self.queue_effect(Effect::WriteTerminal(TerminalWrite::ThemeQuery));
            }
            Answer::Graphics => {
                dirty = matches!(self.ribbons, Ribbons::Unsupported);
                self.ribbons.enable();
            }
            Answer::Device | Answer::Kitty => {}
        }
        dirty || self.look() != before
    }

    fn failure(&self) -> Option<String> {
        self.gave_up.as_ref().map(|why| format!("lune: {why}"))
    }

    fn draw_due<W: io::Write>(
        &mut self,
        terminal: &mut Terminal<CrosstermBackend<W>>,
        now: Moment,
    ) -> io::Result<()> {
        match &self.pacing {
            Pacing::Unpainted => {}
            Pacing::Drawn {
                dirty: false,
                painted,
            } => {
                assert!(
                    now.steady >= painted.at.steady,
                    "steady clock does not move backward"
                );
                return Ok(());
            }
            Pacing::Drawn {
                dirty: true,
                painted,
            } => {
                assert!(
                    now.steady >= painted.at.steady,
                    "steady clock does not move backward"
                );
                if now.steady.saturating_duration_since(painted.at.steady) < FRAME_INTERVAL {
                    return Ok(());
                }
            }
        }
        let painted = self.draw_at(terminal, now)?;
        self.pacing = Pacing::Drawn {
            dirty: false,
            painted: Box::new(painted),
        };
        Ok(())
    }

    fn draw_at<W: io::Write>(
        &mut self,
        terminal: &mut Terminal<CrosstermBackend<W>>,
        now: Moment,
    ) -> io::Result<Painted> {
        assert!(
            !self.sidebar.aloud(self.aloud_shown()),
            "aloud state is synced before drawing"
        );
        whole(terminal, |terminal| self.frame_at(terminal, now))
    }

    fn frame_at<W: io::Write>(
        &mut self,
        terminal: &mut Terminal<CrosstermBackend<W>>,
        now: Moment,
    ) -> io::Result<Painted> {
        terminal.autoresize()?;
        let area = terminal.current_buffer_mut().area;
        self.resize_frame(area, now.system);
        let (painted, cursor_position, aloud_buttons) = {
            let mut frame = terminal.get_frame();
            self.paint_at(&mut frame, now)
        };
        terminal.apply_buffer_with_cursor(cursor_position)?;
        self.drawn_aloud = aloud_buttons;
        self.settling.drawn(&self.drawn_aloud, now.steady);
        self.paint_graphics(terminal.backend_mut())?;
        let cursor = self
            .viewed()
            .map_or(CursorStyle::User, Viewed::cursor_style);
        if self.cursor != Some(cursor) {
            execute!(terminal.backend_mut(), cursor_style(cursor))?;
            self.cursor = Some(cursor);
        }
        if let Some(title) = self.sidebar.own_title()
            && self.title.as_deref() != Some(title)
        {
            execute!(terminal.backend_mut(), SetTitle(title))?;
            self.title = Some(title.to_owned());
        }
        Ok(painted)
    }

    fn paint_graphics(&mut self, out: &mut impl io::Write) -> io::Result<()> {
        let Ribbons::Supported(kitty) = &mut self.ribbons else {
            return Ok(());
        };
        let pending = mem::take(&mut kitty.pending);
        let next_keys: Vec<(NonZeroU32, RibbonCacheKey)> = pending
            .iter()
            .map(|overlay| (overlay.image_id, overlay.key))
            .collect();
        if next_keys == kitty.shown {
            return Ok(());
        }
        let mut wrote = false;
        for &(old_id, _) in &kitty.shown {
            if !pending.iter().any(|overlay| overlay.image_id == old_id) {
                review::clear_kitty_ribbon(out, old_id)?;
                wrote = true;
            }
        }
        for overlay in &pending {
            let unchanged = kitty
                .shown
                .iter()
                .any(|&(id, key)| id == overlay.image_id && key == overlay.key);
            if !unchanged {
                review::clear_kitty_ribbon(out, overlay.image_id)?;
                review::emit_kitty_ribbon(out, overlay)?;
                wrote = true;
            }
        }
        if wrote {
            out.flush()?;
        }
        kitty.shown = next_keys;
        Ok(())
    }

    fn clear_graphics(&mut self, out: &mut impl io::Write) -> io::Result<()> {
        let Ribbons::Supported(kitty) = &mut self.ribbons else {
            return Ok(());
        };
        if kitty.shown.is_empty() {
            return Ok(());
        }
        for (id, _) in kitty.shown.drain(..) {
            review::clear_kitty_ribbon(out, id)?;
        }
        out.flush()
    }

    pub fn paint(&mut self, frame: &mut Frame<'_>) {
        let now = Moment::now();
        let _ = self.sync_aloud();
        self.resize_frame(frame.area(), now.system);
        let (painted, _, aloud_buttons) = self.paint_at(frame, now);
        self.drawn_aloud = aloud_buttons;
        self.settling.drawn(&self.drawn_aloud, now.steady);
        self.pacing = Pacing::Drawn {
            dirty: false,
            painted: Box::new(painted),
        };
    }

    fn paint_at(
        &mut self,
        frame: &mut Frame<'_>,
        now: Moment,
    ) -> (Painted, Option<Position>, Spots<aloud::Button>) {
        let mut cadence = Cadence::default();
        let frame_area = frame.area();
        assert_eq!(
            frame_area, self.frame,
            "the app's layout matches the frame it paints"
        );
        self.show_board(now.system);
        let layout = self.layout();
        let flash_tiles = self.sync_flash_tiles(layout.views);
        let (top_clean, bar) = attached::Clean::of_frame(frame).trim_bottom(layout.bar.height);
        assert_eq!(
            bar, layout.bar,
            "the painted status bar matches its laid-out area"
        );
        let ((sidebar, beside, sidebar_spinning), right_clean) =
            top_clean.paint_left(layout.sidebar.width, |buffer, sidebar| {
                assert_eq!(
                    sidebar, layout.sidebar,
                    "the painted sidebar matches the laid-out area"
                );
                let (drawn, sidebar_cadence) = self.sidebar.draw(buffer, sidebar, now.system);
                let spinning = sidebar_cadence.spinning();
                cadence.merge(sidebar_cadence);
                (sidebar, drawn, spinning)
            });
        let right = right_clean.area();
        assert_eq!(
            (sidebar, right),
            (layout.sidebar, layout.right),
            "the painted areas match the laid-out areas"
        );
        let (views_clean, diff_area) = right_clean.trim_right(layout.diff.width);
        let views = views_clean.area();
        assert_eq!(
            (views, diff_area),
            (layout.views, layout.diff),
            "the painted views and diff panel match their laid-out areas"
        );
        let covered = self.covered();
        let uncovered = |at: &Position| !covered && views.contains(*at);
        let spot = |at: Position| attached::Spot {
            row: at.y - views.y,
            column: at.x - views.x,
        };
        let hover = self.pointer.filter(uncovered).map(spot);
        let kitty_cell_px = self.ribbons.cell_px(frame_area, covered);
        let home_focus = self.home_focus();
        let mut views_clean = Some(views_clean);
        let (cursor, overlays) = self
            .pane
            .with_right_mut(|right| {
                let views_clean = views_clean.take().expect("draw uses views_clean once");
                match right {
                    Right::Worktree(shown) => shown.draw(views_clean, hover, kitty_cell_px),
                    Right::Home(shown) => {
                        let (buffer, views) = views_clean.into_buffer();
                        let home = self.homes.shown_mut(shown);
                        cadence.merge(home.draw(buffer, views, home_focus, now.system));
                        (None, Vec::new())
                    }
                    Right::Making(shown) => {
                        let (buffer, views) = views_clean.into_buffer();
                        match self.sidebar.making(shown.menu) {
                            Some(making) => {
                                let frame = SpinnerFrame::at(now.system);
                                cadence.merge(making.draw(buffer, views, frame));
                            }
                            None => draw_unshown(buffer, views),
                        }
                        (None, Vec::new())
                    }
                }
            })
            .unwrap_or_else(|| {
                let (buffer, views) = views_clean
                    .take()
                    .expect("draw uses views_clean once")
                    .into_buffer();
                draw_unshown(buffer, views);
                (None, Vec::new())
            });
        self.ribbons.set_pending(overlays);
        let buffer = frame.buffer_mut();
        if let Some(session) = self.sidebar.flash()
            && let Some((machine, tile_views, tiles)) = flash_tiles
        {
            for tile in tiles {
                let id = flash::TargetId::View(machine.clone(), tile.view);
                if let Some(badge) = session.label_of(&id) {
                    flash::draw_tile_badge(
                        buffer,
                        flash::TileBadgeArea {
                            views: tile_views,
                            outer: tile.outer,
                        },
                        &tile.title,
                        badge,
                        tile.focused,
                    );
                }
            }
        }
        if let Some(open) = &mut self.diff_panel {
            open.panel.draw(buffer, diff_area);
        }
        toasts::draw(buffer, right, self.sidebar.notices().toasts());
        let beside = match &mut self.log {
            Some(open) => {
                cadence.merge(
                    open.window
                        .draw(buffer, right, self.sidebar.notices(), now.system),
                );
                Drawn::Nothing
            }
            None => beside,
        };
        let drawn = match &mut self.over {
            Some(Over::Brief(briefing)) => {
                let reads = self.desktop.reads();
                cadence.merge(briefing.draw(buffer, right, now.system, reads));
                Drawn::Nothing
            }
            Some(Over::Ask(ask)) => {
                cadence.merge(ask.draw(buffer, right, now.system));
                Drawn::Nothing
            }
            Some(Over::Issue(issue)) => {
                cadence.merge(issue.draw(buffer, right, now.system));
                Drawn::Nothing
            }
            Some(Over::Ack(ack)) => {
                cadence.merge(ack.draw(buffer, right, now.system));
                Drawn::Nothing
            }
            Some(Over::ReviewPost(post)) => {
                cadence.merge(post.draw(buffer, right, now.system));
                Drawn::Nothing
            }
            Some(Over::PastReviews(picker)) => {
                picker.draw(buffer, right);
                Drawn::Nothing
            }
            Some(Over::Picker(picker)) => {
                let (drawn, picker_cadence) = picker.draw(buffer, right, now.system);
                cadence.merge(picker_cadence);
                drawn
            }
            Some(Over::Forwards(modal)) => {
                cadence.merge(modal.draw(buffer, right, now.system));
                Drawn::Nothing
            }
            Some(Over::Update(modal)) => {
                modal.draw(buffer, right);
                Drawn::Nothing
            }
            Some(Over::Dictation(dictation, under)) => {
                match under {
                    Where::Ask(ask) => cadence.merge(ask.as_mut().draw(buffer, right, now.system)),
                    Where::Issue(issue) => cadence.merge(issue.draw(buffer, right, now.system)),
                    Where::Session(_) => {}
                }
                cadence.merge(dictation.draw(buffer, right, now));
                Drawn::Nothing
            }
            None => match self.sidebar.floating() {
                Some(Floating::Menu(menu)) => {
                    let (drawn, menu_cadence) = menu.draw(buffer, right, now.system);
                    cadence.merge(menu_cadence);
                    drawn
                }
                Some(Floating::Waiting(menu)) => {
                    let (drawn, menu_cadence) = menu.draw(buffer, right, now.system);
                    cadence.merge(menu_cadence);
                    drawn
                }
                None => beside,
            },
        };
        let bar_snapshot = self.status_bar_snapshot(now.system);
        let bar_spinner = if sidebar_spinning {
            sidebar::frame(now.system)
        } else {
            SpinnerFrame::REST
        };
        let (bar_links, bar_cadence) =
            statusbar::draw(buffer, bar, &bar_snapshot, bar_spinner, now.system);
        cadence.merge(bar_cadence);
        let aloud_buttons = self.sidebar.aloud_buttons().clone();
        if let Some(pointer) = self.pointer {
            drawn.light(buffer, pointer);
            aloud_buttons.light(buffer, pointer);
            if !covered {
                bar_links.raise(buffer, pointer);
            }
        }
        let cursor_position = matches!(
            self.mode(),
            statusbar::Mode::Insert | statusbar::Mode::Locked
        )
        .then_some(cursor)
        .flatten();
        self.look().recolour(buffer);
        if let Some(cursor) = cursor_position {
            frame.set_cursor_position(cursor);
        }
        self.drawn = drawn;
        self.drawn_bar_links = bar_links;
        let painted = Painted {
            at: now,
            cadence,
            sidebar_view: self.sidebar.view(),
            status_bar: bar_snapshot,
        };
        (painted, cursor_position, aloud_buttons)
    }
}

fn give_visual_exit(
    previous_side: SplitSide,
    next_side: SplitSide,
    has_overlay: bool,
    held: Held,
) -> VisualExit {
    let entering_insert = !previous_side.is_insert() && next_side.is_insert() && !has_overlay;
    if entering_insert && held != Held::WorktreeSelecting {
        VisualExit::SnapToBottom
    } else {
        VisualExit::KeepScroll
    }
}

fn view_location(project: &rows::Project, view: ViewKey) -> Option<(WorktreeId, ViewId)> {
    project.view_of(view.key())
}

fn no_view(view: ViewKey) -> String {
    format!("menu: luned lists no view {}", view.key().id)
}

fn whole<W: io::Write, T>(
    terminal: &mut Terminal<CrosstermBackend<W>>,
    draw: impl FnOnce(&mut Terminal<CrosstermBackend<W>>) -> io::Result<T>,
) -> io::Result<T> {
    queue!(terminal.backend_mut(), BeginSynchronizedUpdate)?;
    let drawn = draw(terminal);
    let ended = execute!(terminal.backend_mut(), EndSynchronizedUpdate);
    match (drawn, ended) {
        (Ok(value), Ok(())) => Ok(value),
        (Err(error), _) | (Ok(_), Err(error)) => Err(error),
    }
}

fn pastes(written: &named::Written, harness: agents::Harness) -> Vec<String> {
    let spelled = |command: &skills::Name| agents::spelled(harness, command.as_name());
    let command = written
        .command
        .iter()
        .map(|command| format!("{} ", spelled(command)));
    let text = (!written.text.is_empty()).then(|| format!("{} ", written.text));
    command.chain(text).collect()
}

fn draw_unshown(buffer: &mut Buffer, area: Rect) {
    for y in area.top()..area.bottom() {
        for x in area.left()..area.right() {
            if let Some(cell) = buffer.cell_mut((x, y)) {
                cell.reset();
            }
        }
    }
    let dim = Style::new().add_modifier(Modifier::DIM);
    let hint = format!(
        "{} or {} on a project's row opens one.",
        menu::spelled(crate::actions::Action::Palette, Origin::Sidebar),
        menu::spelled(crate::actions::Action::OpenWorktree, Origin::Sidebar),
    );
    let lines = [UNSHOWN_HEADING, hint.as_str()];
    let rows = u16::try_from(lines.len()).expect("a few rows");
    let top = area.y + area.height.saturating_sub(rows) / 2;
    for (line, y) in lines.iter().zip(top..area.bottom()) {
        let width = u16::try_from(line.chars().count()).unwrap_or(u16::MAX);
        let x = area.x + area.width.saturating_sub(width) / 2;
        buffer.set_stringn(x, y, line, usize::from(area.width), dim);
    }
}

fn take_over_notice(summary: &luned::api::FlowSummary) -> Result<String, String> {
    let row = rows::FlowRow::of_api(summary)?;
    let what = flows::step_and_skill(row.step, &row.stage_label, row.stage_skills.as_ref());
    match row.status {
        flows::FlowStatus::Paused {
            taken_over: true, ..
        } => Ok(format!("ship: took over {what}")),
        flows::FlowStatus::StoppingForTakeOver => Ok(format!("ship: stopping {what} for takeover")),
        _ => Err("take over returned a flow that is not taken over".to_owned()),
    }
}

fn flow_transition(
    before: Option<&FlowState>,
    name: &str,
    flow: &rows::FlowRow,
    next: &FlowState,
) -> Option<FlowTransition> {
    match flow.status {
        flows::FlowStatus::Paused {
            taken_over,
            notice_dismissed: false,
            ..
        } => {
            if before == Some(next) {
                return None;
            }
            if matches!(before, Some(FlowState::Paused { .. })) && taken_over {
                return None;
            }
            Some(FlowTransition::Paused {
                name: name.to_owned(),
                badge: flow.badge.clone(),
                detail: flow
                    .detail
                    .clone()
                    .unwrap_or_else(|| "flow paused".to_owned()),
            })
        }
        flows::FlowStatus::Paused {
            notice_dismissed: true,
            ..
        }
        | flows::FlowStatus::Queued
        | flows::FlowStatus::Running
        | flows::FlowStatus::StoppingForTakeOver
        | flows::FlowStatus::WaitingInteractive => None,
        flows::FlowStatus::ConfirmMerge => {
            (!matches!(before, Some(FlowState::ConfirmMerge))).then(|| {
                FlowTransition::ConfirmMerge {
                    name: name.to_owned(),
                    detail: flow
                        .detail
                        .clone()
                        .unwrap_or_else(|| flow.stage_label.as_str().to_owned()),
                }
            })
        }
        flows::FlowStatus::Merged => {
            (!matches!(before, Some(FlowState::Merged))).then(|| FlowTransition::Merged {
                name: name.to_owned(),
            })
        }
        flows::FlowStatus::ReadyToMerge => {
            (!matches!(before, Some(FlowState::ReadyToMerge))).then(|| {
                FlowTransition::ReadyToMerge {
                    name: name.to_owned(),
                }
            })
        }
        flows::FlowStatus::Reviewed => {
            (!matches!(before, Some(FlowState::Reviewed))).then(|| FlowTransition::Reviewed {
                name: name.to_owned(),
            })
        }
    }
}

fn cursor_style(style: CursorStyle) -> SetCursorStyle {
    let CursorStyle::Shaped { shape, blinking } = style else {
        return SetCursorStyle::DefaultUserShape;
    };
    match (shape, blinking) {
        (viewed::Shape::Underline, true) => SetCursorStyle::BlinkingUnderScore,
        (viewed::Shape::Underline, false) => SetCursorStyle::SteadyUnderScore,
        (viewed::Shape::Bar, true) => SetCursorStyle::BlinkingBar,
        (viewed::Shape::Bar, false) => SetCursorStyle::SteadyBar,
        (viewed::Shape::Block, true) => SetCursorStyle::BlinkingBlock,
        (viewed::Shape::Block, false) => SetCursorStyle::SteadyBlock,
    }
}

fn talk_send(
    folder: PathBuf,
    key: TerminalKey,
    said: String,
    events: &Events,
) -> Result<(), String> {
    let slot = jobs::try_slot().map_err(|busy| busy.to_string())?;
    slot.run_due(events, Event::TalkSent, move |due| {
        due.pay(
            Luned::at(&folder, &Machine::Local, reach::ANSWER)
                .and_then(|mut luned| luned.typed(key, &said)),
        );
    });
    Ok(())
}

fn talk_speaks(folder: &talk::Folder) -> (Level, String) {
    match (folder.speak_otherwise(), voiced::VOICE) {
        (Ok(true), Ok(_)) => (
            Level::Info,
            "talk: Talk's answers are read aloud as they finish. A key in Talk, or Alt r, \
             stops the reading"
                .to_owned(),
        ),
        (Ok(true), Err(voiced::NoVoice)) => (
            Level::Warn,
            format!(
                "talk: Talk's answers are read aloud as they finish, by a lune with a voice: {}",
                voiced::NoVoice::TEXT
            ),
        ),
        (Ok(false), _) => (
            Level::Info,
            "talk: Talk's answers are no longer read aloud".to_owned(),
        ),
        (Err(error), _) => (
            Level::Error,
            format!(
                "talk: whether Talk speaks its answers stays as it was: {}: {error}",
                folder.root().display()
            ),
        ),
    }
}

#[cfg(test)]
mod tests {
    use std::cell::RefCell;
    use std::rc::Rc;

    use lune_domain::projects::Grouped;

    use lune_mux::screen::{
        CursorShape, Ending, Glyph, Grapheme, SCROLLBACK_BYTES_NONE, Screen, Size,
    };
    use ratatui::{TerminalOptions, Viewport};

    use super::*;
    use crate::notices::Notice;

    #[test]
    fn a_home_is_gone_only_from_a_machine_reached_whose_projects_read_and_hold_it_no_more() {
        use luned::api::projects::{Held, Kept};
        let host = |held: Held| luned::api::Host {
            projects: Some(luned::api::Projects { held: Some(held) }),
            ..luned::api::Host::default()
        };
        let none = Held::Kept(Kept {
            projects: Vec::new(),
            version: None,
        });
        let projected = Projected::adapted(&host(none)).unwrap();
        let project = ProjectId::of(3).unwrap();
        let named = |on: Machine| {
            let mut home = Home::new(HomeId::of(1), AskId::of(1), on, project);
            let _ = home.named(
                "lune",
                &lune_domain::projects::Dir::parse("/w/lune").unwrap(),
            );
            home
        };
        assert!(gone(&projected, &named(Machine::Local)));
        let far = Machine::Remote("nixos".parse().unwrap());
        assert!(
            !gone(&projected, &named(far)),
            "a machine not reached just now keeps its home"
        );
        let unnamed = Home::new(HomeId::of(1), AskId::of(1), Machine::Local, project);
        assert!(
            !gone(&projected, &unnamed),
            "a home never named has not gone"
        );
        let unkept = host(Held::Unkept("it changed since luned read it".to_owned()));
        let unread = [
            Projected::default(),
            Projected::adapted(&unkept).unwrap(),
            Projected::adapted(&luned::api::Host::default()).unwrap(),
        ];
        for unread in unread {
            assert!(
                !gone(&unread, &named(Machine::Local)),
                "no home is gone while luned's projects are unread"
            );
        }
    }

    #[test]
    fn a_rename_that_panics_says_the_rename_may_be_made_and_never_that_naming_failed() {
        let view = Rename::Terminal(ViewId::of(4).unwrap(), None);
        let panicked = doubted(RENAME_PANICKED, || -> Result<(), Unchanged> {
            panic!("dropped")
        });
        let said = unrenamed(&view, panicked.unwrap_err());
        let maybe = "menu: lune could not ask luned for the rename: asking panicked, so the terminal may be renamed";
        assert_eq!(said, maybe);
        assert!(!said.contains("name the session"), "{said}");
        let refused = doubted(RENAME_PANICKED, || {
            Err::<(), _>(Unchanged::Refused("taken".to_owned()))
        });
        assert_eq!(
            unrenamed(&view, refused.unwrap_err()),
            "menu: not renamed: taken"
        );
        assert_eq!(doubted(RENAME_PANICKED, || Ok(7)), Ok(7));
    }

    #[test]
    fn a_make_that_panics_says_it_may_be_made_and_never_that_naming_failed() {
        let panics = || -> Result<(), String> { panic!("dropped") };
        let worktree = |unchanged| worktrees::said_unmade(unchanged, "worktree");
        let said = unmade_caught(MAKE_PANICKED, worktree, panics).unwrap_err();
        let maybe = "lune could not ask luned for the worktree: asking panicked, so the worktree may be made";
        assert_eq!(said, maybe);
        let folder = Dir::parse("/w/cdk/issue-5").unwrap();
        let pull = |unchanged| worktrees::said_unopened(unchanged, &folder, "#5");
        let said = unmade_caught(PULL_PANICKED, pull, panics).unwrap_err();
        let maybe = "lune could not ask luned for the pull: asking panicked, so /w/cdk/issue-5, #5's worktree, may be opened";
        assert_eq!(said, maybe);
        let refused = || Err::<(), _>("no worktree made: taken".to_owned());
        assert_eq!(unmade_caught(MAKE_PANICKED, worktree, refused), refused());
        assert_eq!(unmade_caught(MAKE_PANICKED, worktree, || Ok(7)), Ok(7));
    }

    #[test]
    fn the_end_waits_for_the_changes_sent_and_says_so_only_once_it_is_slow() {
        let mut said = 0;
        let fast = jobs::try_slot().unwrap().run(|| {});
        wait_for(vec![fast], Duration::from_secs(60), || {
            said += 1;
        });
        assert_eq!(said, 0);
        let (go, gate) = mpsc::channel::<()>();
        let (done, ended) = mpsc::channel();
        let slow = jobs::try_slot().unwrap().run(move || {
            let _ = gate.recv();
            let _ = done.send(());
        });
        wait_for(vec![slow], Duration::ZERO, || {
            said += 1;
            let _ = go.send(());
        });
        assert_eq!(said, 1);
        assert_eq!(ended.try_recv(), Ok(()), "the end outlasts the slow change");
    }

    #[test]
    fn alt_equals_or_plus_grows_with_or_without_shift_and_alt_minus_shrinks() {
        let (alt, shifted) = (KeyModifiers::ALT, KeyModifiers::ALT | KeyModifiers::SHIFT);
        let grows = [('=', alt), ('+', alt), ('=', shifted), ('+', shifted)];
        for (key, modifiers) in grows {
            assert_eq!(
                resized((KeyCode::Char(key), modifiers)),
                Some(Growth::Grow),
                "{key}"
            );
        }
        assert_eq!(resized((KeyCode::Char('-'), alt)), Some(Growth::Shrink));
        let none = [
            ('=', KeyModifiers::NONE),
            ('-', shifted),
            ('=', KeyModifiers::CONTROL),
        ];
        for (key, modifiers) in none {
            assert_eq!(
                resized((KeyCode::Char(key), modifiers)),
                None,
                "{key} {modifiers:?}"
            );
        }
    }

    #[derive(Default)]
    struct Writes {
        written: Rc<RefCell<Vec<Vec<u8>>>>,
        writing: Vec<u8>,
    }

    impl io::Write for Writes {
        fn write(&mut self, bytes: &[u8]) -> io::Result<usize> {
            self.writing.extend_from_slice(bytes);
            Ok(bytes.len())
        }

        fn flush(&mut self) -> io::Result<()> {
            if !self.writing.is_empty() {
                self.written
                    .borrow_mut()
                    .push(std::mem::take(&mut self.writing));
            }
            Ok(())
        }
    }

    fn frame(terminal: &mut Terminal<CrosstermBackend<Writes>>, glyph: &str, cursor: Position) {
        whole(terminal, |terminal| {
            terminal.draw(|frame| {
                frame.buffer_mut()[(1, 1)].set_symbol(glyph);
                frame.set_cursor_position(cursor);
            })?;
            Ok(())
        })
        .unwrap();
    }

    #[test]
    fn what_is_dictated_is_pasted_and_a_command_on_its_own() {
        let written = |command: Option<&str>, text: &str| {
            let command = command.map(|name| skills::Name::new(name.to_owned()).expect("a name"));
            named::Written {
                command,
                text: text.to_owned(),
                only_first: Vec::new(),
            }
        };
        let pasted = |command: Option<&str>, text: &str| {
            pastes(&written(command, text), agents::Harness::ClaudeCode)
        };
        let pi = pastes(&written(Some("handoff"), "now"), agents::Harness::Pi);
        assert_eq!(pi, ["/skill:handoff ", "now "]);
        assert_eq!(
            pasted(Some("handoff"), "the next session fixes CI"),
            ["/handoff ", "the next session fixes CI "]
        );
        assert_eq!(pasted(Some("handoff"), ""), ["/handoff "]);
        assert_eq!(pasted(None, "hand this off"), ["hand this off "]);
    }

    fn emulated(columns: u16, rows: u16) -> Screen {
        let size = Size::new(columns, rows).unwrap();
        Screen::new(size, SCROLLBACK_BYTES_NONE).unwrap()
    }

    fn row(screen: &mut Screen, row: usize) -> String {
        let view = screen.drawn().unwrap().view().clone();
        let mut said = String::new();
        for cell in view.lines()[row].cells() {
            match &cell.glyph {
                Glyph::Blank => said.push(' '),
                Glyph::Narrow(grapheme) => said.extend(grapheme.chars().take(1)),
                Glyph::Wide(grapheme) => {
                    said.extend(grapheme.chars().take(1));
                    said.push(' ');
                }
            }
        }
        if view.lines()[row].ending() == Ending::WrapsWide {
            said.push(' ');
        }
        said
    }

    fn shown(screen: &mut Screen) -> Option<(u16, u16)> {
        let cursor = screen.drawn().unwrap().view().clone().cursor()?;
        Some((cursor.row, cursor.column))
    }

    fn glyph(screen: &mut Screen, row: usize, column: usize) -> Glyph {
        let view = screen.drawn().unwrap().view().clone();
        view.lines()[row].cells()[column].glyph.clone()
    }

    fn cursor_style_shown(screen: &mut Screen) -> (CursorShape, bool) {
        let cursor = screen.drawn().unwrap().view().clone().cursor().unwrap();
        (cursor.shape, cursor.blinking)
    }

    #[test]
    fn the_cursor_shows_only_where_a_frame_puts_it() {
        let viewport = Viewport::Fixed(Rect::new(0, 0, 20, 4));
        let writes = Writes::default();
        let written = Rc::clone(&writes.written);
        let backend = CrosstermBackend::new(writes);
        let mut terminal = Terminal::with_options(backend, TerminalOptions { viewport }).unwrap();
        let mut screen = emulated(20, 4);
        let right = Position::new(15, 3);
        frame(&mut terminal, "⠋", right);
        for write in written.take() {
            screen.write(&write).unwrap();
        }
        assert_eq!(shown(&mut screen), Some((3, 15)));
        frame(&mut terminal, "⠙", right);
        let writes = written.take();
        assert!(writes.len() > 1, "a frame goes out in more than one write");
        let mut held = false;
        for write in writes {
            screen.write(&write).unwrap();
            if screen.syncs() {
                held = true;
            } else {
                assert_eq!(shown(&mut screen), Some((3, 15)));
            }
        }
        assert!(held, "a frame is held until it is whole");
        assert_eq!(
            glyph(&mut screen, 1, 1),
            Glyph::Narrow(Grapheme::new("⠙".to_owned()).unwrap())
        );
    }

    #[test]
    fn putting_back_shows_a_frame_lune_ended_in() {
        let mut screen = emulated(20, 4);
        let mut ended = Vec::new();
        execute!(ended, SetCursorStyle::SteadyBar, BeginSynchronizedUpdate).unwrap();
        ended.extend_from_slice("⠙".as_bytes());
        screen.write(&ended).unwrap();
        assert!(screen.syncs(), "the frame is held");
        assert_eq!(cursor_style_shown(&mut screen), (CursorShape::Bar, false));
        let mut put = Vec::new();
        put_back(&mut put).unwrap();
        screen.write(&put).unwrap();
        assert!(!screen.syncs(), "the frame is shown");
        assert_eq!(
            glyph(&mut screen, 0, 0),
            Glyph::Narrow(Grapheme::new("⠙".to_owned()).unwrap())
        );
        let unset = cursor_style_shown(&mut emulated(20, 4));
        assert_eq!(cursor_style_shown(&mut screen), unset);
    }

    #[test]
    fn a_ticket_stopped_sends_no_more_and_the_last_ones_stopped_are_held() {
        let mut stopped = Stopped::default();
        assert!(!stopped.holds(1));
        stopped.stop(1);
        assert!(stopped.holds(1));
        assert!(!stopped.holds(2), "another ticket goes on");
        let last = u64::try_from(sidebar::MOVES_MAX).unwrap() + 1;
        for ticket in 2..=last {
            stopped.stop(ticket);
        }
        assert!(!stopped.holds(1), "the oldest goes once the most are held");
        assert!((2..=last).all(|ticket| stopped.holds(ticket)));
    }

    #[test]
    fn an_opened_app_holds_its_daemon_watch_task() {
        let dir = tempfile::tempdir().unwrap();
        let state = tempfile::tempdir().unwrap();
        let launch = Launch {
            folder: Ok(dir.path().to_owned()),
            dir: dir.path().to_owned(),
            columns: 120,
            rows: 40,
        };
        let (events, _inbox) = events();
        let arriving = Arriving {
            start: None,
            runs_in: None,
            news: News::within(dir.path()),
            unkept: None,
            colours: Colours::default(),
            theme: luned::theme::Setting::Read(luned::theme::Chosen::Auto),
            releases: false,
            graphics: Graphics::Plain,
            desktop: Desktop::unserved(&events),
        };
        let state_folder = state::Folder::at(state.path().to_owned());
        let (_app, runtime) = App::opened(launch, &state_folder, arriving, events);
        assert!(
            runtime.watch.is_some(),
            "App::opened holds an AbortOnDrop watch task"
        );
    }

    type Written = Rc<RefCell<Vec<Vec<u8>>>>;

    type TestTerminal = Terminal<CrosstermBackend<Writes>>;

    fn test_terminal(columns: u16, rows: u16) -> (TestTerminal, Written) {
        let viewport = Viewport::Fixed(Rect::new(0, 0, columns, rows));
        let writes = Writes::default();
        let written = Rc::clone(&writes.written);
        let backend = CrosstermBackend::new(writes);
        let terminal = Terminal::with_options(backend, TerminalOptions { viewport }).unwrap();
        (terminal, written)
    }

    fn test_app(columns: u16, rows: u16) -> (App, Inbox, tempfile::TempDir) {
        let state = tempfile::tempdir().unwrap();
        let launch = Launch {
            folder: Err(Said::new("none".to_owned()).unwrap()),
            dir: state.path().to_owned(),
            columns,
            rows,
        };
        let (mut app, inbox) = App::open(launch, state.path());
        app.sidebar.dismiss_every_notice();
        (app, inbox, state)
    }

    fn busy_host(views: u32, topic: &str) -> Host {
        use luned::api::{self, Harness, Status, agent::Status as Reported, projects};
        let made_at = Some(prost_types::Timestamp::default());
        let terminals: Vec<api::Terminal> = (1..=views)
            .map(|id| api::Terminal {
                id: u64::from(id),
                found: Some(api::terminal::Found::Key(api::TerminalKey { id, made_at })),
                folder: "/w/lune".to_owned(),
                command: Some("claude".to_owned()),
                ..api::Terminal::default()
            })
            .collect();
        let worktree = api::Worktree {
            id: 100,
            name: "main".to_owned(),
            folder: "/w/lune".to_owned(),
            seen: Some(api::worktree::Seen::Unread(())),
            terminals,
            tabs: Vec::new(),
            ..api::Worktree::default()
        };
        let project = api::Project {
            id: 1,
            name: "lune".to_owned(),
            dir: "/w/lune".to_owned(),
            missing: false,
            holds: Some(api::project::Holds::Clone(api::project::Clone {
                worktrees: vec![worktree],
                listing: None,
            })),
        };
        let kept = projects::Kept {
            projects: vec![project],
            version: None,
        };
        let agent = api::Agent {
            pid: views,
            harness: Some(Harness::ClaudeCode.into()),
            cwd: "/w/lune".to_owned(),
            status: Some(Reported::KnownStatus(Status::Busy.into())),
            status_since: None,
            terminal: Some(api::TerminalKey { id: views, made_at }),
            topic: Some(topic.to_owned()),
            ..api::Agent::default()
        };
        Host {
            projects: Some(api::Projects {
                held: Some(projects::Held::Kept(kept)),
            }),
            agents: vec![agent],
            ..Host::default()
        }
    }

    fn swept_host() -> Host {
        use lune_protocol::git::{Changes, GitStatus, Head};
        use lune_protocol::said::Said;
        let mut host = busy_host(2, "work");
        let name = Said::new("main".to_owned()).expect("a branch's name");
        let head = Head::Branch {
            name,
            upstream: None,
            changed: None,
        };
        let status = GitStatus::Checkout {
            repository: Said::new("/w/lune".to_owned()),
            head,
            changes: Changes::default(),
            stashes: 0,
        };
        host.git_statuses.push(status.to_api("/w/lune"));
        host
    }

    fn drew(app: &mut App, terminal: &mut TestTerminal, written: &Written, now: Moment) -> bool {
        let before = written.borrow().len();
        app.draw_due(terminal, now).unwrap();
        written.borrow().len() > before
    }

    fn painted_at(app: &App) -> Moment {
        let Pacing::Drawn { painted, .. } = &app.pacing else {
            panic!("the app has painted a frame");
        };
        painted.at
    }

    #[test]
    fn an_idle_app_with_a_busy_agent_off_screen_draws_no_frames() {
        let (mut terminal, written) = test_terminal(80, 8);
        let (mut app, _inbox, _state) = test_app(80, 8);
        let start = Instant::now();
        let system = SystemTime::UNIX_EPOCH + Duration::from_secs(160);
        let at = |offset| Moment {
            steady: start + offset,
            system: system + offset,
        };

        app.handle_at(
            Event::Daemon(Ok(busy_host(8, "step 1"))),
            at(Duration::ZERO),
        );
        app.tick(at(Duration::ZERO));
        assert!(drew(&mut app, &mut terminal, &written, at(Duration::ZERO)));
        written.borrow_mut().clear();

        assert_eq!(
            app.wait(at(Duration::ZERO)),
            TICK,
            "busy agent below the viewport does not spin"
        );

        for step in 1..=20 {
            let offset = Duration::from_millis(step * 100);
            app.tick(at(offset));
            assert!(!drew(&mut app, &mut terminal, &written, at(offset)));
        }
        assert!(written.borrow().is_empty(), "idle ticks drew no frames");

        let later = Duration::from_secs(3);
        app.handle_at(Event::Daemon(Ok(busy_host(8, "step 2"))), at(later));
        app.tick(at(later));
        assert!(!drew(&mut app, &mut terminal, &written, at(later)));
        assert!(
            written.borrow().is_empty(),
            "off-screen busy update drew no frames"
        );

        let collapsed_at = Duration::from_secs(4);
        app.go_worktree(
            &Machine::Local,
            WorktreeId::of(100).unwrap(),
            None,
            at(collapsed_at).system,
        );
        app.give(
            SplitSide::Collapsed(ViewMode::Insert),
            None,
            at(collapsed_at).system,
        );
        app.pacing.mark_dirty();
        assert!(drew(&mut app, &mut terminal, &written, at(collapsed_at)));
        written.borrow_mut().clear();

        assert_eq!(
            app.wait(at(collapsed_at)),
            TICK,
            "collapsed sidebar never spins"
        );
        for step in 1..=10 {
            let offset = collapsed_at + Duration::from_millis(step * 100);
            app.handle_at(Event::Daemon(Ok(busy_host(8, "step 2"))), at(offset));
            app.tick(at(offset));
            assert!(!drew(&mut app, &mut terminal, &written, at(offset)));
        }
        assert!(
            written.borrow().is_empty(),
            "collapsed busy agent drew no frames"
        );

        let renamed_at = collapsed_at + Duration::from_secs(2);
        app.handle_at(
            Event::Daemon(Ok(busy_host(8, "live topic"))),
            at(renamed_at),
        );
        app.tick(at(renamed_at));
        assert!(
            drew(&mut app, &mut terminal, &written, at(renamed_at)),
            "a live topic update on the shown worktree redraws its view tab"
        );
        written.borrow_mut().clear();
        assert_eq!(
            app.sidebar.notices().newest(),
            Some(lost_layout("luned has made no folder yet").as_str()),
            "a view no luned serves says why at once"
        );
        app.sidebar.dismiss_notice();

        let mut screen = emulated(80, 20);
        let mut title_row = |written: &Written| {
            for write in written.borrow_mut().drain(..) {
                screen.write(&write).unwrap();
            }
            row(&mut screen, 1)
                .chars()
                .take(usize::from(sidebar::COLUMNS))
                .collect::<String>()
        };
        let (mut tall, tall_written) = test_terminal(80, 20);
        let shown_at = Duration::from_secs(10);
        app.give(
            SplitSide::Sidebar(SidebarSide::Pinned),
            None,
            at(shown_at).system,
        );
        app.pacing.mark_dirty();
        assert!(drew(&mut app, &mut tall, &tall_written, at(shown_at)));
        assert!(title_row(&tall_written).contains("⠋1"));

        assert_eq!(
            app.wait(at(shown_at)),
            sidebar::SPIN,
            "on-screen busy agent spins"
        );
        let same_frame = shown_at + Duration::from_millis(50);
        app.tick(at(same_frame));
        assert!(!drew(&mut app, &mut tall, &tall_written, at(same_frame)));
        let next_frame = shown_at + sidebar::SPIN;
        app.tick(at(next_frame));
        assert!(drew(&mut app, &mut tall, &tall_written, at(next_frame)));
        assert!(!tall_written.borrow().is_empty());
        assert!(title_row(&tall_written).contains("⠙1"));
    }

    #[test]
    fn rapid_updates_draw_at_most_once_per_frame_interval() {
        let (mut terminal, written) = test_terminal(80, 12);
        let (mut app, _inbox, _state) = test_app(80, 12);
        let start = Instant::now();
        let system = SystemTime::UNIX_EPOCH + Duration::from_secs(160);
        let at = |offset| Moment {
            steady: start + offset,
            system: system + offset,
        };

        app.tick(at(Duration::ZERO));
        assert!(drew(&mut app, &mut terminal, &written, at(Duration::ZERO)));
        written.borrow_mut().clear();

        let mut draws = 0;
        for step in 1..=20 {
            let offset = Duration::from_millis(step * 4);
            let now = at(offset);
            app.handle_at(
                Event::Notice(Level::Info, Said::new(format!("line {step}")).unwrap()),
                now,
            );
            app.tick(now);
            if drew(&mut app, &mut terminal, &written, now) {
                draws += 1;
            } else if step < 4 {
                assert_eq!(app.wait(now), FRAME_INTERVAL.saturating_sub(offset));
            }
        }
        assert_eq!(draws, 5, "80 ms of 4 ms updates drew once per 16 ms frame");

        let trailing = Duration::from_millis(84);
        app.handle_at(
            Event::Notice(Level::Info, Said::new("final".to_owned()).unwrap()),
            at(trailing),
        );
        app.tick(at(trailing));
        assert!(!drew(&mut app, &mut terminal, &written, at(trailing)));
        assert_eq!(app.wait(at(trailing)), Duration::from_millis(12));

        let due = Duration::from_millis(96);
        app.tick(at(due));
        assert!(drew(&mut app, &mut terminal, &written, at(due)));
    }

    #[test]
    fn mouse_moved_and_key_release_draw_only_when_visible_state_changes() {
        let (mut terminal, written) = test_terminal(80, 20);
        let (mut app, _inbox, _state) = test_app(80, 20);
        let start = Instant::now();
        let system = SystemTime::UNIX_EPOCH + Duration::from_secs(160);
        let at = |offset| Moment {
            steady: start + offset,
            system: system + offset,
        };

        app.tick(at(Duration::ZERO));
        assert!(drew(&mut app, &mut terminal, &written, at(Duration::ZERO)));
        written.borrow_mut().clear();

        let mut step = 1u64;
        let send = |app: &mut App,
                    terminal: &mut TestTerminal,
                    written: &Written,
                    step: &mut u64,
                    event: Event|
         -> bool {
            let offset = Duration::from_secs(*step);
            *step += 1;
            let now = at(offset);
            app.handle_at(event, now);
            app.tick(now);
            drew(app, terminal, written, now)
        };

        let release = KeyEvent::new_with_kind(
            KeyCode::Char('j'),
            KeyModifiers::NONE,
            KeyEventKind::Release,
        );
        assert!(!send(
            &mut app,
            &mut terminal,
            &written,
            &mut step,
            Event::Input(Input::Key(release))
        ));
        assert!(
            !send(
                &mut app,
                &mut terminal,
                &written,
                &mut step,
                Event::Daemon(Err("none".to_owned())),
            ),
            "same error stays quiet"
        );
        assert!(send(
            &mut app,
            &mut terminal,
            &written,
            &mut step,
            Event::Daemon(Err("down".to_owned())),
        ));
        assert!(!send(
            &mut app,
            &mut terminal,
            &written,
            &mut step,
            Event::Daemon(Err("down".to_owned())),
        ));

        let question = KeyEvent::new(KeyCode::Char('?'), KeyModifiers::NONE);
        assert!(send(
            &mut app,
            &mut terminal,
            &written,
            &mut step,
            Event::Input(Input::Key(question))
        ));
        let spot = (0..20)
            .flat_map(|y| (0..80).map(move |x| Position::new(x, y)))
            .find(|pos| app.drawn.at(*pos).is_some())
            .expect("the legend draws a clickable spot");

        let moved = |x, y| {
            Event::Input(Input::Mouse(MouseEvent {
                kind: MouseEventKind::Moved,
                column: x,
                row: y,
                modifiers: KeyModifiers::NONE,
            }))
        };
        assert!(!send(
            &mut app,
            &mut terminal,
            &written,
            &mut step,
            moved(0, 0)
        ));
        assert!(!send(
            &mut app,
            &mut terminal,
            &written,
            &mut step,
            moved(1, 0)
        ));
        assert!(
            send(
                &mut app,
                &mut terminal,
                &written,
                &mut step,
                moved(spot.x, spot.y)
            ),
            "entering a spot draws its highlight"
        );
        assert!(
            !send(
                &mut app,
                &mut terminal,
                &written,
                &mut step,
                moved(spot.x + 1, spot.y)
            ),
            "staying on the same spot stays quiet"
        );
        assert!(
            send(&mut app, &mut terminal, &written, &mut step, moved(0, 0)),
            "leaving a spot clears its highlight"
        );
        assert!(send(
            &mut app,
            &mut terminal,
            &written,
            &mut step,
            Event::Input(Input::Resize(90, 24)),
        ));

        let (listening, _stop) = speech::Listening::new();
        let now = at(Duration::from_secs(step));
        let dictation = Dictation::hearing(
            NonZeroU64::MIN,
            listening,
            Skills::Found(Vec::new()),
            dictation::Stopping::Writes,
            true,
            now.steady,
        );
        app.over = Some(Over::Dictation(dictation, Where::Session(None)));
        app.pacing.mark_dirty();
        assert!(drew(&mut app, &mut terminal, &written, now));
        step += 1;

        let other_release = KeyEvent::new_with_kind(
            KeyCode::Char('x'),
            KeyModifiers::NONE,
            KeyEventKind::Release,
        );
        assert!(!send(
            &mut app,
            &mut terminal,
            &written,
            &mut step,
            Event::Input(Input::Key(other_release)),
        ));
        let hold_release =
            KeyEvent::new_with_kind(KeyCode::Char('r'), KeyModifiers::ALT, KeyEventKind::Release);
        assert!(send(
            &mut app,
            &mut terminal,
            &written,
            &mut step,
            Event::Input(Input::Key(hold_release)),
        ));
    }

    #[test]
    fn wall_clock_step_backward_dirties_and_wakes_immediately_when_spinner_is_shown() {
        let (mut terminal, written) = test_terminal(80, 20);
        let (mut app, _inbox, _state) = test_app(80, 20);
        let start = Instant::now();
        let system = SystemTime::UNIX_EPOCH + Duration::from_secs(160);
        let first = Moment {
            steady: start,
            system,
        };

        app.handle_at(Event::Daemon(Ok(busy_host(1, "work"))), first);
        app.tick(first);
        assert!(drew(&mut app, &mut terminal, &written, first));
        assert_eq!(app.wait(first), sidebar::SPIN);

        let stepped_back = Moment {
            steady: start + FRAME_INTERVAL,
            system: system - Duration::from_secs(5),
        };
        assert_eq!(app.wait(stepped_back), Duration::ZERO);
        app.tick(stepped_back);
        assert!(drew(&mut app, &mut terminal, &written, stepped_back));
    }

    #[test]
    fn public_paint_commits_complete_pacing_state_before_tick() {
        let (mut terminal, _written) = test_terminal(80, 20);
        let (mut app, _inbox, _state) = test_app(80, 20);
        let now = Moment::now();
        app.handle_at(Event::Daemon(Ok(busy_host(1, "work"))), now);
        terminal.draw(|frame| app.paint(frame)).unwrap();

        let later = Moment::now();
        assert!(app.wait(later) <= sidebar::SPIN);
        app.tick(later);
    }

    struct FailingAfterFlush {
        fail_on_flush: Rc<RefCell<Option<usize>>>,
        flushes: usize,
    }

    impl io::Write for FailingAfterFlush {
        fn write(&mut self, bytes: &[u8]) -> io::Result<usize> {
            Ok(bytes.len())
        }

        fn flush(&mut self) -> io::Result<()> {
            self.flushes += 1;
            if *self.fail_on_flush.borrow() == Some(self.flushes) {
                return Err(io::Error::other("broken pipe"));
            }
            Ok(())
        }
    }

    #[test]
    fn mid_frame_write_error_does_not_split_pacing_state() {
        let fail_on_flush = Rc::new(RefCell::new(Some(2)));
        let backend = CrosstermBackend::new(FailingAfterFlush {
            fail_on_flush: Rc::clone(&fail_on_flush),
            flushes: 0,
        });
        let viewport = Viewport::Fixed(Rect::new(0, 0, 80, 20));
        let mut terminal = Terminal::with_options(backend, TerminalOptions { viewport }).unwrap();
        let (mut app, _inbox, _state) = test_app(80, 20);
        let start = Instant::now();
        let system = SystemTime::UNIX_EPOCH + Duration::from_secs(160);
        let first = Moment {
            steady: start,
            system,
        };

        app.handle_at(Event::Daemon(Ok(busy_host(1, "work"))), first);
        app.tick(first);
        assert!(app.draw_due(&mut terminal, first).is_err());

        let retry = Moment {
            steady: start + Duration::from_millis(5),
            system,
        };
        assert_eq!(app.wait(retry), Duration::ZERO);
        app.tick(retry);

        *fail_on_flush.borrow_mut() = None;
        app.draw_due(&mut terminal, retry).unwrap();
        assert_eq!(app.wait(retry), sidebar::SPIN);
    }

    fn start_test_pull(
        app: &mut App,
        url: &str,
        pull: menu::Pull,
        origin: Origin,
        now: Moment,
    ) -> MenuId {
        let context = app.sidebar.row_context().with_origin(origin);
        let work = luned::links::Work::parse(url, None).expect("valid GitHub link");
        let pulls = menu::Pulls::of(pull, app.sidebar.kept_harness()).expect("supported harness");
        let Asked::Making { menu, then } = app.sidebar.pull_in_menu(context, work, pulls) else {
            panic!("a pull makes a worktree");
        };
        assert!(matches!(then, MakingFirst::Pull(_)), "{then:?}");
        app.follow(
            Asked::ShowMaking {
                menu,
                focus: MakingFocus::TakeRight,
            },
            now,
        );
        menu
    }

    fn float_sweep(app: &mut App, context: &menu::Context) {
        use crate::actions::Action;
        let agent = app.sidebar.agent_for(context);
        let asked =
            app.sidebar
                .act_in_menu(context, Action::DeleteMerged, agent, SystemTime::UNIX_EPOCH);
        assert!(matches!(asked, Asked::Prunes { .. }), "{asked:?}");
        assert!(app.sidebar.floating_waits());
    }

    fn press_key(
        app: &mut App,
        _terminal: &mut TestTerminal,
        code: KeyCode,
        modifiers: KeyModifiers,
        now: Moment,
    ) {
        let key = KeyEvent::new(code, modifiers);
        app.handle_at(Event::Input(Input::Key(key)), now);
    }

    fn home_prompt_text(app: &mut App, system: SystemTime) -> String {
        let area = Rect::new(0, 0, 50, 14);
        let mut buffer = Buffer::empty(area);
        let focus = app.home_focus();
        let Some(Right::Home(shown)) = app.pane.right() else {
            panic!("home is shown");
        };
        let _ = app
            .homes
            .shown_mut(shown)
            .draw(&mut buffer, area, focus, system);
        (0..area.height)
            .map(|y| {
                (0..area.width)
                    .map(|x| buffer[(x, y)].symbol())
                    .collect::<String>()
            })
            .collect()
    }

    fn told_error(app: &mut App, said: &str) {
        let toast = app.sidebar.notices().toasts().next();
        let toast = toast.map(|toast| (toast.level(), toast.text().to_owned()));
        assert!(
            matches!(&toast, Some((Level::Error, text)) if text.contains(said)),
            "{toast:?}"
        );
        app.sidebar.dismiss_every_notice();
    }

    fn right_text(app: &mut App, now: Moment) -> String {
        let buffer = painted_buffer(app, 80, 24, now);
        let (_, right, _) = app.areas();
        let lines = (right.top()..right.bottom()).map(|y| {
            let line: String = (right.left()..right.right())
                .map(|x| buffer[(x, y)].symbol())
                .collect();
            line.trim_end().to_owned()
        });
        lines.collect::<Vec<_>>().join("\n")
    }

    fn sidebar_text(app: &mut App, now: Moment) -> String {
        let buffer = painted_buffer(app, 80, 24, now);
        let (sidebar, _, _) = app.areas();
        let lines = (sidebar.top()..sidebar.bottom()).map(|y| {
            let line: String = (sidebar.left()..sidebar.right())
                .map(|x| buffer[(x, y)].symbol())
                .collect();
            line.trim_end().to_owned()
        });
        lines.collect::<Vec<_>>().join("\n")
    }

    fn making_shown(app: &App) -> Option<MenuId> {
        app.pane.right().and_then(Right::making)
    }

    fn opening(app: &mut App, menu: MenuId, url: &str) {
        let asked = opened(app, menu, url);
        assert!(
            matches!(asked, Asked::Make { menu: of, .. } if of == menu),
            "{asked:?}"
        );
    }

    fn opened(app: &mut App, menu: MenuId, url: &str) -> Asked {
        let link = pull::Link::parse(url).unwrap();
        let ready = pull::Ready {
            at: pull::At::Unopened,
            folder: Dir::parse("/w/lune/feat").unwrap(),
            branch: None,
            moved_off: false,
            head_sha: None,
            work: pull::Readied::Link(link),
        };
        let found = Ok(pull::Found {
            on: Machine::Local,
            ready,
        });
        app.sidebar.pulled(menu, found, Room::Free)
    }

    fn made(app: &mut App, _terminal: &mut TestTerminal, menu: MenuId, now: Moment) {
        app.naming = Naming::Busy;
        let pulled = worktrees::Pulled::Opened {
            worktree: WorktreeId::of(100).unwrap(),
            view: ViewId::of(2).unwrap(),
        };
        let made = Ok(Pulled {
            on: Machine::Local,
            pulled,
        });
        app.handle_at(Event::Named(Made::Pulled { menu, made }), now);
    }

    #[test]
    fn a_pasted_link_puts_focus_on_its_making_view_at_once_which_turns_into_its_terminal() {
        use crate::menu::Pull;

        let (mut terminal, _written) = test_terminal(80, 24);
        let (mut app, _inbox, _state) = test_app(80, 24);
        let start = Instant::now();
        let system = SystemTime::UNIX_EPOCH + Duration::from_secs(160);
        let mut tick = 0u64;
        let mut next = || {
            tick += 1;
            let offset = Duration::from_secs(tick);
            Moment {
                steady: start + offset,
                system: system + offset,
            }
        };

        let now = next();
        app.handle_at(Event::Daemon(Ok(busy_host(2, "work"))), now);
        app.go_home(&Machine::Local, ProjectId::of(1).unwrap(), now.system);
        app.give(SplitSide::Session(ViewMode::Insert), None, now.system);

        let url = "https://github.com/lorenzolfm/lune/issues/921";
        let menu = start_test_pull(&mut app, url, Pull::Agent, Origin::Views, next());
        assert_eq!(making_shown(&app), Some(menu));
        assert!(
            matches!(app.holder(), Holder::Terminal(_)),
            "the view holds the keys"
        );
        assert!(
            app.sidebar.floating().is_none(),
            "no box waits over the view"
        );
        let now = next();
        let shown = right_text(&mut app, now);
        assert!(shown.contains("Making a worktree of #921"), "{shown}");
        assert!(shown.contains("asking luned"), "{shown}");
        let listed = sidebar_text(&mut app, now);
        let row = listed.lines().find(|line| line.contains("#921"));
        let row = row.unwrap_or_else(|| panic!("no row of #921: {listed}"));
        assert!(row.contains("· being made"), "{row}");
        assert!(row.contains("▌"), "the row is where lune is: {row}");

        let fetching = lune_protocol::said::Said::new("fetching origin/main".to_owned()).unwrap();
        let now = next();
        app.handle_at(
            Event::Progress {
                menu,
                told: pull::Progress::doing(fetching),
            },
            now,
        );
        let shown = right_text(&mut app, now);
        assert!(shown.contains("✓ asking luned"), "{shown}");
        assert!(shown.contains("fetching origin/main"), "{shown}");

        let now = next();
        press_key(&mut app, &mut terminal, LEFT.0, LEFT.1, now);
        assert_eq!(app.pane.side(), SplitSide::Sidebar(SidebarSide::Pinned));
        assert_eq!(
            making_shown(&app),
            Some(menu),
            "the sidebar's keys leave the view be"
        );

        opening(&mut app, menu, url);
        let now = next();
        let shown = right_text(&mut app, now);
        assert!(shown.contains("✓ fetching origin/main"), "{shown}");
        assert!(shown.contains("⠋ opening the worktree"), "{shown}");

        let now = next();
        made(&mut app, &mut terminal, menu, now);
        let Some(Right::Worktree(viewed)) = app.pane.right() else {
            panic!("the made worktree is shown");
        };
        assert_eq!(viewed.worktree(), WorktreeId::of(100).unwrap());
        assert!(
            matches!(app.holder(), Holder::Terminal(_)),
            "its terminal holds the keys"
        );
        assert!(app.sidebar.making(menu).is_none());
        let listed = sidebar_text(&mut app, now);
        assert!(!listed.contains("#921"), "{listed}");
    }

    #[test]
    fn a_link_pasted_on_a_making_view_is_asked_of_in_the_sidebar_and_a_refused_opening_did_not_open()
     {
        use crate::menu::Pull;

        let (mut app, _inbox, _state) = test_app(80, 24);
        let start = Instant::now();
        let system = SystemTime::UNIX_EPOCH + Duration::from_secs(160);
        let mut tick = 0u64;
        let mut next = || {
            tick += 1;
            let offset = Duration::from_secs(tick);
            Moment {
                steady: start + offset,
                system: system + offset,
            }
        };

        let now = next();
        app.handle_at(Event::Daemon(Ok(busy_host(2, "work"))), now);
        app.go_home(&Machine::Local, ProjectId::of(1).unwrap(), now.system);
        app.give(SplitSide::Session(ViewMode::Insert), None, now.system);

        let url = "https://github.com/lorenzolfm/lune/issues/921";
        let menu = start_test_pull(&mut app, url, Pull::Agent, Origin::Views, next());
        assert!(matches!(app.holder(), Holder::Terminal(_)));

        let paste = |text: &str| Event::Input(Input::Paste(text.to_owned()));
        app.handle_at(paste("plain text"), next());
        assert!(
            matches!(app.holder(), Holder::Terminal(_)),
            "text that names no work leaves the keys on the view"
        );
        let other = "https://github.com/lorenzolfm/lune/issues/922";
        app.handle_at(paste(other), next());
        assert!(
            matches!(app.holder(), Holder::Sidebar(Holding::Menu)),
            "the sidebar asks what the pasted link is for"
        );
        assert_eq!(making_shown(&app), Some(menu), "the making stays shown");

        let asked = opened(&mut app, menu, url);
        app.naming = Naming::Busy;
        let now = next();
        app.follow(asked, now);
        told_error(&mut app, "lune names a session already");
        let shown = right_text(&mut app, now);
        assert!(
            shown.contains("The worktree of #921 did not open"),
            "{shown}"
        );
        assert!(shown.contains("lune names a session already"), "{shown}");
    }

    #[test]
    fn a_linear_link_pasted_on_a_making_view_moves_to_sidebar_and_warns() {
        use crate::menu::Pull;

        let (mut app, _inbox, _state) = test_app(80, 24);
        let start = Instant::now();
        let system = SystemTime::UNIX_EPOCH + Duration::from_secs(160);
        let mut tick = 0u64;
        let mut next = || {
            tick += 1;
            let offset = Duration::from_secs(tick);
            Moment {
                steady: start + offset,
                system: system + offset,
            }
        };

        let now = next();
        app.handle_at(Event::Daemon(Ok(busy_host(2, "work"))), now);
        app.go_home(&Machine::Local, ProjectId::of(1).unwrap(), now.system);
        app.give(SplitSide::Session(ViewMode::Insert), None, now.system);

        let url = "https://github.com/lorenzolfm/lune/issues/921";
        let menu = start_test_pull(&mut app, url, Pull::Agent, Origin::Views, next());
        assert!(matches!(app.holder(), Holder::Terminal(_)));

        let paste = |text: &str| Event::Input(Input::Paste(text.to_owned()));
        let linear = "https://linear.app/acme/issue/ENG-124/follow-up";
        app.handle_at(paste(linear), next());
        assert!(
            matches!(app.holder(), Holder::Sidebar(_)),
            "focus moves to the sidebar so the user can pick a project or worktree"
        );
        assert_eq!(making_shown(&app), Some(menu), "the making stays shown");
        let toasts: Vec<&str> = app.sidebar.notices().toasts().map(Notice::text).collect();
        assert!(
            toasts
                .iter()
                .any(|toast| toast.contains("acme/ENG-124: select a project or worktree first")),
            "{toasts:?}"
        );
    }

    #[test]
    fn a_link_whose_worktree_is_open_already_takes_its_making_view_there() {
        use crate::menu::Pull;

        let (mut app, _inbox, _state) = test_app(80, 24);
        let start = Instant::now();
        let system = SystemTime::UNIX_EPOCH + Duration::from_secs(160);
        let now = Moment {
            steady: start,
            system,
        };
        app.handle_at(Event::Daemon(Ok(busy_host(2, "work"))), now);
        app.go_home(&Machine::Local, ProjectId::of(1).unwrap(), now.system);
        app.give(SplitSide::Session(ViewMode::Insert), None, now.system);

        let url = "https://github.com/lorenzolfm/lune/pull/5";
        let menu = start_test_pull(&mut app, url, Pull::Worktree, Origin::Views, now);
        let ready = pull::Ready {
            at: pull::At::There(sidebar::TerminalPlace::new_in("lune", 1, 100, 2)),
            folder: Dir::parse("/w/lune").unwrap(),
            branch: None,
            moved_off: false,
            head_sha: None,
            work: pull::Readied::Link(pull::Link::parse(url).unwrap()),
        };
        let found = Ok(pull::Found {
            on: Machine::Local,
            ready,
        });
        app.handle_at(Event::Pulled { menu, found }, now);
        let Some(Right::Worktree(viewed)) = app.pane.right() else {
            panic!("the worktree that has it is shown");
        };
        assert_eq!(viewed.worktree(), WorktreeId::of(100).unwrap());
        assert!(app.sidebar.making(menu).is_none());
        assert!(
            matches!(app.holder(), Holder::Terminal(_)),
            "its view holds the keys"
        );
    }

    #[test]
    fn an_agent_for_a_worktree_open_behind_another_view_starts_there_without_taking_focus() {
        use crate::menu::Pull;

        let (mut terminal, _written) = test_terminal(80, 24);
        let (mut app, _inbox, _state) = test_app(80, 24);
        let now = Moment {
            steady: Instant::now(),
            system: SystemTime::UNIX_EPOCH + Duration::from_secs(160),
        };
        app.handle_at(Event::Daemon(Ok(busy_host(2, "work"))), now);
        app.go_home(&Machine::Local, ProjectId::of(1).unwrap(), now.system);
        app.give(SplitSide::Session(ViewMode::Insert), None, now.system);

        let url = "https://github.com/lorenzolfm/lune/issues/5";
        let menu = start_test_pull(&mut app, url, Pull::Agent, Origin::Views, now);
        app.go_home(&Machine::Local, ProjectId::of(1).unwrap(), now.system);
        let ready = pull::Ready {
            at: pull::At::There(sidebar::TerminalPlace::new_in("lune", 1, 100, 2)),
            folder: Dir::parse("/w/lune").unwrap(),
            branch: None,
            moved_off: false,
            head_sha: None,
            work: pull::Readied::Link(pull::Link::parse(url).unwrap()),
        };
        let found = Ok(pull::Found {
            on: Machine::Local,
            ready,
        });
        let asked = app.sidebar.pulled(menu, found, Room::Free);
        assert!(
            matches!(&asked, Asked::Make { menu: of, agent: Some(_), .. } if *of == menu),
            "{asked:?}"
        );
        assert!(
            matches!(app.pane.right(), Some(Right::Home(_))),
            "the view the user went to keeps the keys"
        );
        made(&mut app, &mut terminal, menu, now);
        assert!(matches!(app.pane.right(), Some(Right::Home(_))));
        let toasts: Vec<&str> = app.sidebar.notices().toasts().map(Notice::text).collect();
        assert!(
            toasts
                .iter()
                .any(|toast| toast.contains("#5's worktree is ready")),
            "{toasts:?}"
        );
    }

    #[test]
    fn a_menu_a_making_reopens_under_a_box_does_not_float_and_its_view_says_why() {
        use crate::actions::PALETTE;
        use crate::menu::Pull;

        let (mut terminal, _written) = test_terminal(80, 24);
        let (mut app, _inbox, _state) = test_app(80, 24);
        let start = Instant::now();
        let system = SystemTime::UNIX_EPOCH + Duration::from_secs(160);
        let mut tick = 0u64;
        let mut next = || {
            tick += 1;
            let offset = Duration::from_secs(tick);
            Moment {
                steady: start + offset,
                system: system + offset,
            }
        };

        let now = next();
        app.handle_at(Event::Daemon(Ok(busy_host(2, "work"))), now);
        app.go_home(&Machine::Local, ProjectId::of(1).unwrap(), now.system);
        app.give(SplitSide::Session(ViewMode::Insert), None, now.system);

        let url = "https://github.com/lorenzolfm/lune/issues/7";
        let menu = start_test_pull(&mut app, url, Pull::Agent, Origin::Views, next());
        let now = next();
        press_key(&mut app, &mut terminal, PALETTE.0, PALETTE.1, now);
        assert!(matches!(app.over, Some(Over::Picker(_))), "a box is open");

        let ready = pull::Ready {
            at: pull::At::Unopened,
            folder: Dir::parse("/w/lune/issue-7").unwrap(),
            branch: lune_protocol::said::Said::new("dev-docs".to_owned()),
            moved_off: true,
            head_sha: None,
            work: pull::Readied::Link(pull::Link::parse(url).unwrap()),
        };
        let found = Ok(pull::Found {
            on: Machine::Local,
            ready,
        });
        let now = next();
        app.handle_at(Event::Pulled { menu, found }, now);
        assert!(matches!(app.over, Some(Over::Picker(_))), "the box stays");
        assert!(
            app.sidebar.floating().is_none(),
            "nothing floats under the box"
        );
        assert!(matches!(app.holder(), Holder::Box(_)));
        assert_eq!(making_shown(&app), Some(menu), "the view stays to say why");
        assert!(
            matches!(app.sidebar.making(menu), Some(Shown::Unmade(_))),
            "the making failed in its view"
        );

        let now = next();
        press_key(
            &mut app,
            &mut terminal,
            KeyCode::Esc,
            KeyModifiers::NONE,
            now,
        );
        assert!(app.over.is_none(), "esc closes the box");
        told_error(&mut app, "so no agent starts there");
        let shown = right_text(&mut app, now);
        let words = shown.split_whitespace().collect::<Vec<_>>().join(" ");
        assert!(
            words.contains("so no agent starts there; w opens it once #7 is pasted again"),
            "{shown}"
        );
    }

    #[test]
    fn a_making_that_fails_says_why_until_left_and_one_left_is_made_behind_the_view() {
        use crate::menu::Pull;

        let (mut terminal, _written) = test_terminal(80, 24);
        let (mut app, _inbox, _state) = test_app(80, 24);
        let start = Instant::now();
        let system = SystemTime::UNIX_EPOCH + Duration::from_secs(160);
        let mut tick = 0u64;
        let mut next = || {
            tick += 1;
            let offset = Duration::from_secs(tick);
            Moment {
                steady: start + offset,
                system: system + offset,
            }
        };

        let now = next();
        app.handle_at(Event::Daemon(Ok(busy_host(2, "work"))), now);
        app.go_home(&Machine::Local, ProjectId::of(1).unwrap(), now.system);
        app.give(SplitSide::Session(ViewMode::Insert), None, now.system);

        let url = "https://github.com/lorenzolfm/lune/issues/7";
        let menu = start_test_pull(&mut app, url, Pull::Agent, Origin::Views, next());
        let failed = Err("gh: no issue".to_owned());
        let now = next();
        app.handle_at(
            Event::Pulled {
                menu,
                found: failed,
            },
            now,
        );
        assert_eq!(making_shown(&app), Some(menu), "the view stays to say why");
        told_error(&mut app, "lorenzolfm/lune#7: gh: no issue");
        let shown = right_text(&mut app, now);
        assert!(shown.contains("No worktree of #7 was made"), "{shown}");
        assert!(
            shown.contains("✗ lorenzolfm/lune#7: gh: no issue"),
            "{shown}"
        );
        let listed = sidebar_text(&mut app, now);
        assert!(listed.contains("#7 · not made"), "{listed}");

        let now = next();
        press_key(
            &mut app,
            &mut terminal,
            KeyCode::Esc,
            KeyModifiers::NONE,
            now,
        );
        assert_eq!(making_shown(&app), None);
        assert!(
            app.sidebar.making(menu).is_none(),
            "a failure left is forgotten"
        );
        let listed = sidebar_text(&mut app, now);
        assert!(!listed.contains("#7"), "{listed}");

        let url = "https://github.com/lorenzolfm/lune/issues/8";
        let menu = start_test_pull(&mut app, url, Pull::Agent, Origin::Views, next());
        let now = next();
        app.go_home(&Machine::Local, ProjectId::of(1).unwrap(), now.system);
        let listed = sidebar_text(&mut app, now);
        assert!(listed.contains("#8 · being made"), "{listed}");
        opening(&mut app, menu, url);
        made(&mut app, &mut terminal, menu, now);
        assert!(
            matches!(app.pane.right(), Some(Right::Home(_))),
            "a worktree made behind another view takes no focus"
        );
        let toasts: Vec<&str> = app.sidebar.notices().toasts().map(Notice::text).collect();
        assert!(
            toasts
                .iter()
                .any(|toast| toast.contains("#8's worktree is ready")),
            "{toasts:?}"
        );

        let url = "https://github.com/lorenzolfm/lune/issues/9";
        let menu = start_test_pull(&mut app, url, Pull::Agent, Origin::Views, next());
        let now = next();
        app.go_home(&Machine::Local, ProjectId::of(1).unwrap(), now.system);
        let failed = Err("it hung up".to_owned());
        app.handle_at(
            Event::Pulled {
                menu,
                found: failed,
            },
            now,
        );
        assert!(
            app.sidebar.making(menu).is_none(),
            "a failure not watched is said"
        );
        let toasts: Vec<&str> = app.sidebar.notices().toasts().map(Notice::text).collect();
        assert!(
            toasts
                .iter()
                .any(|toast| toast.contains("lorenzolfm/lune#9: it hung up")),
            "{toasts:?}"
        );
        let listed = sidebar_text(&mut app, now);
        assert!(!listed.contains("#9 · not made"), "{listed}");
    }

    #[test]
    fn waiting_floating_menus_keep_modifiers_protect_interactive_paste_and_allow_dictation() {
        use crossterm::event::ModifierKeyCode;

        let (mut terminal, written) = test_terminal(80, 24);
        let (mut app, _inbox, _state) = test_app(80, 24);
        let start = Instant::now();
        let system = SystemTime::UNIX_EPOCH + Duration::from_secs(160);
        let mut tick = 0u64;
        let mut next = || {
            tick += 1;
            let offset = Duration::from_secs(tick);
            Moment {
                steady: start + offset,
                system: system + offset,
            }
        };

        let now = next();
        app.handle_at(Event::Daemon(Ok(swept_host())), now);
        let worktree = WorktreeId::of(100).unwrap();
        app.go_worktree(&Machine::Local, worktree, None, now.system);
        app.give(SplitSide::Session(ViewMode::Insert), None, now.system);
        let swept = app.context();
        assert!(
            swept.fits(crate::actions::Action::DeleteMerged),
            "the worktree's clone can be swept: {swept:?}"
        );
        app.go_home(&Machine::Local, ProjectId::of(1).unwrap(), now.system);
        app.give(SplitSide::Session(ViewMode::Insert), None, now.system);
        let now = next();
        assert!(drew(&mut app, &mut terminal, &written, now));

        float_sweep(&mut app, &swept);
        app.pacing.mark_dirty();
        let now = next();
        assert!(drew(&mut app, &mut terminal, &written, now));
        written.borrow_mut().clear();

        let now = next();
        let repeat_enter =
            KeyEvent::new_with_kind(KeyCode::Enter, KeyModifiers::NONE, KeyEventKind::Repeat);
        app.handle_at(Event::Input(Input::Key(repeat_enter)), now);
        assert!(
            app.sidebar.floating_waits(),
            "a repeated key leaves a floating waiting menu open"
        );
        assert!(
            !drew(&mut app, &mut terminal, &written, now),
            "a repeated key does not dirty the frame"
        );

        let now = next();
        press_key(
            &mut app,
            &mut terminal,
            KeyCode::Modifier(ModifierKeyCode::LeftShift),
            KeyModifiers::NONE,
            now,
        );
        assert!(
            app.sidebar.floating_waits(),
            "a bare modifier leaves a floating waiting menu open"
        );
        assert!(
            !drew(&mut app, &mut terminal, &written, now),
            "a bare modifier does not dirty the frame"
        );

        assert!(
            matches!(app.take_dictation_target(), Some(Where::Session(_))),
            "dictation starts on Session while a waiting menu floats"
        );
        assert!(app.sidebar.floating().is_none());
        assert!(app.sidebar.turning());

        app.give(SplitSide::Collapsed(ViewMode::Insert), None, now.system);
        float_sweep(&mut app, &swept);
        assert!(
            matches!(app.take_dictation_target(), Some(Where::Session(_))),
            "dictation starts on Collapsed while a waiting menu floats"
        );
        assert!(app.sidebar.floating().is_none());

        app.give(SplitSide::Sidebar(SidebarSide::Pinned), None, now.system);
        float_sweep(&mut app, &swept);
        app.sidebar.notify(Level::Error, "keep me".to_owned());
        assert!(
            app.take_dictation_target().is_none(),
            "dictation does not start while the sidebar has focus"
        );
        assert!(app.sidebar.floating_waits());
        let now = next();
        press_key(
            &mut app,
            &mut terminal,
            dictation::KEY.0,
            dictation::KEY.1,
            now,
        );
        assert!(
            app.sidebar.floating_waits(),
            "pressing dictation key while sidebar has focus leaves waiting floating menu open"
        );
        let now = next();
        press_key(
            &mut app,
            &mut terminal,
            KeyCode::Char('x'),
            KeyModifiers::CONTROL,
            now,
        );
        assert!(
            app.sidebar.floating_waits(),
            "pressing an unbound modified key on sidebar leaves waiting floating menu open"
        );
        assert_eq!(
            app.sidebar.notices().toasts().next().map(Notice::text),
            Some("keep me"),
            "ignored modified keys on sidebar preserve an existing toast"
        );

        let now = next();
        app.handle_at(
            Event::Pruned {
                menu: MenuId::of(999),
                pruned: Err(Unpruned::InDoubt("boom".to_owned())),
            },
            now,
        );
        let before_step = app.sidebar.row_context();
        let now = next();
        press_key(
            &mut app,
            &mut terminal,
            KeyCode::Char('j'),
            KeyModifiers::NONE,
            now,
        );
        assert!(app.sidebar.floating().is_none());
        assert_ne!(app.sidebar.row_context(), before_step);
        assert!(
            app.sidebar
                .notices()
                .toasts()
                .any(|toast| toast.text().contains("boom")),
            "the toast survives the pass-through sidebar key"
        );

        float_sweep(&mut app, &swept);
        assert!(app.sidebar.floating_waits());
        let now = next();
        press_key(&mut app, &mut terminal, RIGHT.0, RIGHT.1, now);
        assert!(app.sidebar.floating().is_none());
        assert!(app.sidebar.turning());
        assert_eq!(app.pane.side(), SplitSide::Session(ViewMode::Normal));

        app.go_worktree(
            &Machine::Local,
            WorktreeId::of(100).unwrap(),
            None,
            now.system,
        );
        app.give(SplitSide::Session(ViewMode::Insert), None, now.system);
        let now = next();
        assert!(drew(&mut app, &mut terminal, &written, now));
        written.borrow_mut().clear();

        float_sweep(&mut app, &swept);
        app.pacing.mark_dirty();
        let now = next();
        assert!(drew(&mut app, &mut terminal, &written, now));
        written.borrow_mut().clear();

        let now = next();
        press_key(
            &mut app,
            &mut terminal,
            KeyCode::Char('a'),
            KeyModifiers::NONE,
            now,
        );
        assert!(app.sidebar.floating().is_none());
        assert!(
            drew(&mut app, &mut terminal, &written, now),
            "leaving a waiting menu still redraws when key_to_session is quiet"
        );

        app.sidebar.sit(
            Seat {
                on: Machine::Local,
                project: ProjectId::of(1).unwrap(),
                at: Sitting::Worktree {
                    worktree: WorktreeId::of(100).unwrap(),
                    layout: SeatedLayout::Disconnected(SeatedView::Terminal(ViewKey::terminal(1))),
                },
            },
            now.system,
        );
        let context = app.context();
        app.sidebar.float_menu(context);
        assert!(app.sidebar.floating().is_some());
        assert!(!app.sidebar.floating_waits());
        assert!(
            app.take_dictation_target().is_none(),
            "dictation does not dismiss an interactive floating menu"
        );
        assert!(app.sidebar.floating().is_some());

        let now = next();
        app.handle_at(Event::Input(Input::Paste("plain text".to_owned())), now);
        assert!(
            app.sidebar.floating().is_some(),
            "pasting while an interactive floating menu is open stays in the menu"
        );
    }

    fn filled(events: &Events) {
        for number in 0..EVENTS_MAX {
            events
                .0
                .try_send(Incoming::Event(Event::Notice(
                    Level::Info,
                    Said::new(number.to_string()).unwrap(),
                )))
                .unwrap();
        }
        assert!(matches!(
            events.0.try_send(Incoming::Event(Event::Folds)),
            Err(TrySendError::Full(Incoming::Event(Event::Folds)))
        ));
    }

    fn noticed(inbox: &mut Inbox) -> Vec<String> {
        let notice = |event| match event {
            Event::Notice(_, notice) => String::from(notice),
            _ => panic!("only notices were sent"),
        };
        iter::from_fn(|| inbox.try_next()).map(notice).collect()
    }

    #[test]
    fn a_worker_waits_on_a_full_queue_and_its_event_comes_after_the_rest() {
        let (events, heard) = events();
        let mut inbox = Inbox::new(heard);
        filled(&events);
        let worker = {
            let events = events.to_loop();
            thread::spawn(move || {
                events
                    .send(Event::Notice(
                        Level::Info,
                        Said::new("waited".to_owned()).unwrap(),
                    ))
                    .is_ok()
            })
        };
        lune_waits::never("a worker sends into a full queue", || {
            worker.is_finished().then_some(())
        });

        let first = inbox.try_next();
        assert!(matches!(first, Some(Event::Notice(_, notice)) if notice.as_str() == "0"));
        assert!(worker.join().unwrap());
        let rest = (1..EVENTS_MAX).map(|number| number.to_string());
        let sent: Vec<String> = rest.chain(["waited".to_owned()]).collect();
        assert_eq!(noticed(&mut inbox), sent);
    }

    #[test]
    fn what_the_app_copies_while_its_queue_is_full_is_copied_and_the_queue_kept() {
        let (mut terminal, written) = test_terminal(80, 8);
        let (mut app, mut inbox, _state) = test_app(80, 8);
        let kept = filled_beside_watchers(&app.events);

        let excerpt = Excerpt::of("copied while full".to_owned()).unwrap();
        app.follow(Asked::CopyText(excerpt), Moment::now());
        app.handle(Event::Notice(
            Level::Info,
            Said::new("handled".to_owned()).unwrap(),
        ));
        flush_terminal_effects(&mut app, &mut terminal);

        assert_eq!(osc52_texts(&written), ["copied while full"]);
        assert!(app.clip_pending.is_none());
        let notice = |event| match event {
            Event::Notice(_, notice) => Some(String::from(notice)),
            _ => None,
        };
        let noticed: Vec<String> = iter::from_fn(|| inbox.try_next())
            .filter_map(notice)
            .collect();
        assert_eq!(noticed, kept);
    }

    fn filled_beside_watchers(events: &Events) -> Vec<String> {
        let mut sent = Vec::new();
        for number in 0..EVENTS_MAX {
            match events.0.try_send(Incoming::Event(Event::Notice(
                Level::Info,
                Said::new(number.to_string()).unwrap(),
            ))) {
                Ok(()) => sent.push(number.to_string()),
                Err(TrySendError::Full(_)) => return sent,
                Err(TrySendError::Disconnected(_)) => panic!("the app holds its inbox"),
            }
        }
        assert!(matches!(
            events.0.try_send(Incoming::Event(Event::Folds)),
            Err(TrySendError::Full(Incoming::Event(Event::Folds)))
        ));
        sent
    }

    #[test]
    fn the_end_drains_a_full_queue_so_its_workers_end_and_keeps_what_was_filed() {
        let (events, heard) = events();
        let mut inbox = Inbox::new(heard);
        filled(&events);
        let filed = Event::Filed {
            number: IssueId::of(1),
            repository: issue::Repository {
                on: Machine::Local,
                dir: Dir::parse("/w/lune/main").unwrap(),
                home: "/w/lune".to_owned(),
                name: "lune".to_owned(),
            },
            to: OnGitHub::parse("lorenzolfm/lune").unwrap(),
            words: Said::new("the words".to_owned()).unwrap(),
            followup: None,
            filed: Err(Unfiled::Refused("gh is not logged in".to_owned())),
        };
        let worker = {
            let events = events.to_loop();
            thread::spawn(move || {
                for number in 0..EVENTS_MAX {
                    events
                        .send(Event::Notice(
                            Level::Info,
                            Said::new(number.to_string()).unwrap(),
                        ))
                        .unwrap();
                }
                events.send(filed).unwrap();
            })
        };

        inbox.drained_while(|| worker.join().unwrap());

        let kept = inbox.try_next();
        assert!(matches!(kept, Some(Event::Filed { words, .. }) if words.as_str() == "the words"));
        assert!(inbox.try_next().is_none());
    }

    #[test]
    #[should_panic(expected = "lune's loop never waits on its own events")]
    fn lune_s_loop_never_waits_to_send_itself_an_event() {
        let (events, _heard) = events();
        let worker = events.to_loop();
        let _looping = Looping::begun();
        let _ = worker.send(Event::Folds);
    }

    #[test]
    fn full_job_pool_refusals_do_not_call_to_loop_on_the_event_loop_thread() {
        let (events, heard) = events();
        let _looping = Looping::begun();

        let dir = Dir::parse("/tmp").expect("a directory");
        let luned = Path::new("/tmp");
        let menu = MenuId::of(1);
        jobs::with_full_pool(|| {
            assert!(hardware::fetch(luned, &Machine::Local, &events).is_err());
            assert!(prune::plan(menu, Machine::Local, dir.clone(), luned, &events).is_err());
            assert!(
                prune::delete(
                    menu,
                    Machine::Local,
                    dir.clone(),
                    std::collections::BTreeSet::new(),
                    luned,
                    &events,
                )
                .is_err()
            );
            assert!(
                rebase::start(
                    menu,
                    Machine::Local,
                    dir.clone(),
                    lune_protocol::said::Said::new("main".to_owned()).expect("a branch"),
                    luned,
                    &events,
                )
                .is_err()
            );
            assert!(
                skills::find(
                    &Machine::Local,
                    &dir,
                    agents::Harness::ClaudeCode,
                    luned,
                    &events,
                    move |skills| Event::Skills {
                        menu,
                        agent: agents::Harness::ClaudeCode,
                        ask: skills::AskId::first(),
                        skills,
                    },
                )
                .is_err()
            );
            assert!(
                pull::resolve_issue(
                    menu,
                    Machine::Local,
                    dir.clone(),
                    lune_protocol::github::IssueNumber::new(std::num::NonZeroU32::MIN),
                    luned,
                    &events,
                )
                .is_err()
            );
            let picker_refused = picker::ask(
                1,
                picker::Ask::List {
                    on: Machine::Local,
                    path: dir.clone(),
                },
                &Projected::default(),
                Some(luned),
                &events,
            );
            assert!(matches!(
                picker_refused,
                Some(picker::Heard::Listed { listed: Err(_), .. })
            ));
            let first_ask = skills::AskId::first();
            let skills_refused = picker::ask(
                1,
                picker::Ask::Skills {
                    on: Machine::Local,
                    dir: dir.clone(),
                    agent: agents::Harness::ClaudeCode,
                    ask: first_ask,
                },
                &Projected::default(),
                Some(luned),
                &events,
            );
            assert!(matches!(
                skills_refused,
                Some(picker::Heard::Skills {
                    agent: agents::Harness::ClaudeCode,
                    ask,
                    skills: Err(_),
                }) if ask == first_ask
            ));
            assert!(
                issue::list_remotes(
                    IssueId::of(1),
                    Machine::Local,
                    dir.clone(),
                    Path::new("/tmp"),
                    &events,
                )
                .is_err(),
                "refused issue::list_remotes reports Busy"
            );

            let mut image = images::Going::default();
            let destination: luned::Destination = "box".parse().expect("a destination");
            let press = KeyEvent::new(KeyCode::Char('v'), KeyModifiers::CONTROL);
            assert!(image.send(destination, press, &events).is_err());
        });

        assert!(
            heard.try_recv().is_err(),
            "synchronous refusals send no events to the loop channel"
        );
    }

    #[test]
    fn movers_refuse_at_capacity_and_while_draining_without_evicting_live_workers() {
        let (events, _heard) = events();
        let (release_tx, release_rx) = mpsc::channel::<()>();
        let (started_tx, started_rx) = mpsc::channel::<()>();
        let draining = Job::from_thread(thread::spawn(move || {
            let _ = started_tx.send(());
            let _ = release_rx.recv();
        }));
        started_rx.recv().unwrap();

        let mut movers = Movers::default();
        let busy_machine = Machine::Remote("host-0".parse().expect("a destination"));
        movers
            .slots
            .insert(busy_machine.clone(), MoverSlot::Draining(draining));

        let id = ProjectId::of(1).unwrap();
        let order = Reorder::Projects {
            seen: vec![id],
            wanted: vec![id],
        };
        let blocked = movers.send(
            Path::new("/tmp"),
            &busy_machine,
            &events,
            Move {
                ticket: 1,
                order: order.clone(),
            },
        );
        assert!(matches!(blocked, Err((_, MoveRefused::Draining))));

        for idx in 1..MOVERS_MAX {
            let machine = Machine::Remote(format!("host-{idx}").parse().expect("a destination"));
            let (tx, _rx) = mpsc::sync_channel::<Move>(1);
            let handle = thread::spawn(|| {});
            movers.slots.insert(
                machine,
                MoverSlot::Active(Mover {
                    moves: tx,
                    moving: handle,
                }),
            );
        }
        assert_eq!(movers.len(), MOVERS_MAX);

        let extra = Machine::Remote("host-extra".parse().expect("a destination"));
        let at_cap = movers.send(
            Path::new("/tmp"),
            &extra,
            &events,
            Move {
                ticket: 2,
                order: order.clone(),
            },
        );
        assert!(matches!(at_cap, Err((_, MoveRefused::AtCapacity))));
        assert_eq!(movers.len(), MOVERS_MAX);

        drop(release_tx);
        for job in movers.drain() {
            assert_eq!(job.wait(), Ok(()));
        }
        assert_eq!(movers.len(), 0);
    }

    #[test]
    fn movers_retire_forgotten_and_absent_remotes_to_free_capacity() {
        let mut movers = Movers::default();
        let active_idle = |movers: &mut Movers, machine: Machine| {
            let (tx, rx) = mpsc::sync_channel::<Move>(1);
            let handle = thread::spawn(move || while rx.recv().is_ok() {});
            movers.slots.insert(
                machine,
                MoverSlot::Active(Mover {
                    moves: tx,
                    moving: handle,
                }),
            );
        };

        active_idle(&mut movers, Machine::Local);
        let kept_dest: Destination = "host-kept".parse().expect("a destination");
        let forgotten_dest: Destination = "host-forgotten".parse().expect("a destination");
        let absent_dest: Destination = "host-absent".parse().expect("a destination");
        active_idle(&mut movers, Machine::Remote(kept_dest.clone()));
        active_idle(&mut movers, Machine::Remote(forgotten_dest.clone()));
        active_idle(&mut movers, Machine::Remote(absent_dest.clone()));
        assert_eq!(movers.len(), 4);

        movers.retire(&Machine::Remote(forgotten_dest));
        let configured = HashSet::from([kept_dest]);
        movers.retain_remotes(&configured);

        lune_waits::eventually("retired idle movers finish and reap", || {
            movers.reap_finished();
            (movers.len() == 2).then_some(())
        });
        assert!(matches!(
            movers.slots.get(&Machine::Local),
            Some(MoverSlot::Active(_))
        ));
        assert!(movers.has_remote());

        for job in movers.drain() {
            assert_eq!(job.wait(), Ok(()));
        }
        assert_eq!(movers.len(), 0);
    }

    #[test]
    fn a_panic_at_the_end_still_ends_lune_while_its_queue_is_held_open() {
        let (events, heard) = events();
        let ended = thread::spawn(move || {
            let mut inbox = Inbox::new(heard);
            let put_away = || inbox.drained_while(|| panic!("putting lune away panicked"));
            panic::catch_unwind(AssertUnwindSafe(put_away)).is_err()
        });

        lune_waits::eventually("the panic ends what drains the queue", || {
            ended.is_finished().then_some(())
        });
        assert!(ended.join().unwrap());
        drop(events);
    }

    struct JoinedWhenDropped(Option<JoinHandle<()>>);

    impl Drop for JoinedWhenDropped {
        fn drop(&mut self) {
            if let Some(worker) = self.0.take() {
                assert!(worker.join().is_ok(), "the worker ends once it is heard");
            }
        }
    }

    #[test]
    fn a_panic_in_the_loop_still_ends_lune_while_what_it_drops_waits_on_a_full_queue() {
        let (events, heard) = events();
        let sender = events.to_loop();
        let worker = thread::spawn(move || {
            for number in 0..=EVENTS_MAX {
                sender
                    .send(Event::Notice(
                        Level::Info,
                        Said::new(number.to_string()).unwrap(),
                    ))
                    .unwrap();
            }
        });
        let ended = thread::spawn(move || {
            let mut inbox = Inbox::new(heard);
            let app = JoinedWhenDropped(Some(worker));
            let looped = || inbox.looped(app, |_, _| panic!("lune's loop panicked"));
            panic::catch_unwind(AssertUnwindSafe(looped)).is_err()
        });

        lune_waits::eventually("the panic ends lune once what it drops is heard", || {
            ended.is_finished().then_some(())
        });
        assert!(ended.join().unwrap());
        drop(events);
    }

    #[test]
    fn a_loop_that_ends_gives_back_what_it_ran_on() {
        let (_events, heard) = events();
        let mut inbox = Inbox::new(heard);
        let (app, ran) = inbox.looped(7, |app, _| {
            *app += 1;
            "ended"
        });
        assert_eq!((app, ran), (8, "ended"));
    }

    fn flush_terminal_effects(app: &mut App, terminal: &mut TestTerminal) {
        for effect in app.take_effects() {
            if let Effect::WriteTerminal(write) = effect {
                terminal.backend_mut().write_all(write.as_bytes()).unwrap();
                terminal.backend_mut().flush().unwrap();
            }
        }
    }

    fn drain_copies(app: &mut App, terminal: &mut TestTerminal, now: Moment) {
        if let Some(clip) = app.clip_pending.take() {
            app.handle_at(Event::Copy(clip), now);
        }
        flush_terminal_effects(app, terminal);
    }

    fn home_ask_in_a_turn(app: &mut App) -> (AskId, ask::TurnId) {
        let Some(Right::Home(shown)) = app.pane.right() else {
            panic!("a home is shown");
        };
        let number = app.asks.expect("the shown home allocated an ask id");
        let turn = app
            .homes
            .shown_mut(shown)
            .ask_numbered(number)
            .expect("the shown home holds the newest ask")
            .in_a_turn(agents::Harness::ClaudeCode, None);
        (number, turn)
    }

    fn painted_buffer(app: &mut App, columns: u16, rows: u16, now: Moment) -> Buffer {
        let mut view = Terminal::new(ratatui::backend::TestBackend::new(columns, rows)).unwrap();
        view.draw(|frame| {
            let _ = app.paint_at(frame, now);
        })
        .unwrap();
        view.backend().buffer().clone()
    }

    fn find_text(buffer: &Buffer, needle: &str) -> (u16, u16) {
        let area = buffer.area;
        for y in area.top()..area.bottom() {
            let row: String = (area.left()..area.right())
                .map(|x| buffer[(x, y)].symbol())
                .collect();
            if let Some(byte) = row.find(needle) {
                let col = row[..byte].chars().count();
                return (u16::try_from(col).unwrap(), y);
            }
        }
        panic!("{needle:?} not found on terminal");
    }

    fn osc52_texts(written: &Written) -> Vec<String> {
        use base64::Engine as _;
        let bytes: Vec<u8> = written.borrow().iter().flatten().copied().collect();
        let raw = String::from_utf8_lossy(&bytes);
        raw.split("\x1b]52;c;")
            .skip(1)
            .filter_map(|part| part.split('\x07').next())
            .map(|encoded| {
                let decoded = base64::engine::general_purpose::STANDARD
                    .decode(encoded)
                    .unwrap();
                String::from_utf8(decoded).unwrap()
            })
            .collect()
    }

    fn mouse_input(kind: MouseEventKind, column: u16, row: u16) -> Event {
        Event::Input(Input::Mouse(MouseEvent {
            kind,
            column,
            row,
            modifiers: KeyModifiers::NONE,
        }))
    }

    #[test]
    fn dragging_in_the_overlay_ask_box_copies_via_osc52_and_focus_loss_cancels_active_drag() {
        let (mut terminal, written) = test_terminal(100, 24);
        let (mut app, _inbox, _state) = test_app(100, 24);
        let start = Instant::now();
        let system = SystemTime::UNIX_EPOCH + Duration::from_secs(160);
        let at = |ms| Moment {
            steady: start + Duration::from_millis(ms),
            system: system + Duration::from_millis(ms),
        };

        let mut ask = Ask::new(
            AskId::of(1),
            &menu::Context::of_machine(Machine::Local, Origin::Views),
            Path::new("/w"),
        );
        let turn = ask.in_a_turn(agents::Harness::ClaudeCode, None);
        ask.heard(
            turn,
            ask::Heard::Step(luned::asks::Step::Said("copy this answer".to_owned())),
        );
        ask.heard(turn, ask::Heard::Ended(Ok(())));
        app.give(
            SplitSide::Sidebar(SidebarSide::Pinned),
            Some(Over::Ask(ask)),
            system,
        );
        app.draw_due(&mut terminal, at(0)).unwrap();
        let initial = painted_buffer(&mut app, 100, 24, at(0));
        written.borrow_mut().clear();

        let (x, y) = find_text(&initial, "copy this answer");
        let left = MouseButton::Left;
        app.handle_at(mouse_input(MouseEventKind::Down(left), x, y), at(20));
        app.handle_at(mouse_input(MouseEventKind::Drag(left), x + 8, y), at(40));
        app.handle_at(mouse_input(MouseEventKind::Up(left), x + 8, y), at(60));
        drain_copies(&mut app, &mut terminal, at(60));
        app.draw_due(&mut terminal, at(80)).unwrap();
        let after_copy = painted_buffer(&mut app, 100, 24, at(80));

        assert_eq!(osc52_texts(&written), ["copy this"]);
        assert_eq!(app.copies.excerpt(), Some("copy this"));
        assert!(after_copy[(x, y)].modifier.contains(Modifier::REVERSED));
        let _ = find_text(&after_copy, "copied \"copy this\"");

        app.handle_at(mouse_input(MouseEventKind::Down(left), 1, 1), at(100));
        app.draw_due(&mut terminal, at(120)).unwrap();
        let after_click = painted_buffer(&mut app, 100, 24, at(120));
        assert!(
            !after_click[(x, y)].modifier.contains(Modifier::REVERSED),
            "clicking outside clears the ask highlight"
        );

        app.handle_at(mouse_input(MouseEventKind::Down(left), x, y), at(140));
        app.handle_at(mouse_input(MouseEventKind::Drag(left), x + 4, y), at(160));
        assert!(app.ask_pressed());
        app.handle_at(Event::Input(Input::FocusLost), at(180));
        assert!(!app.ask_pressed());
        written.borrow_mut().clear();
        app.handle_at(mouse_input(MouseEventKind::Up(left), x + 4, y), at(200));
        drain_copies(&mut app, &mut terminal, at(200));
        assert!(
            osc52_texts(&written).is_empty(),
            "a drag dropped by focus loss copies nothing"
        );
    }

    #[test]
    fn dragging_in_the_home_ask_box_copies_via_osc52_even_past_the_sidebar_edge() {
        let (mut terminal, written) = test_terminal(100, 24);
        let (mut app, _inbox, _state) = test_app(100, 24);
        let start = Instant::now();
        let system = SystemTime::UNIX_EPOCH + Duration::from_secs(160);
        let at = |ms| Moment {
            steady: start + Duration::from_millis(ms),
            system: system + Duration::from_millis(ms),
        };

        app.handle_at(Event::Daemon(Ok(busy_host(1, "work"))), at(0));
        let project = ProjectId::of(1).unwrap();
        app.go_home(&Machine::Local, project, system);
        app.give(SplitSide::Sidebar(SidebarSide::Pinned), None, system);
        let (number, turn) = home_ask_in_a_turn(&mut app);
        app.handle_at(
            Event::Heard {
                number,
                turn,
                heard: ask::Heard::Step(luned::asks::Step::Said("home box text".to_owned())),
            },
            at(20),
        );
        app.handle_at(
            Event::Heard {
                number,
                turn,
                heard: ask::Heard::Ended(Ok(())),
            },
            at(30),
        );
        app.draw_due(&mut terminal, at(40)).unwrap();
        let initial = painted_buffer(&mut app, 100, 24, at(40));
        written.borrow_mut().clear();

        let (x, y) = find_text(&initial, "home box text");
        let left = MouseButton::Left;
        app.handle_at(mouse_input(MouseEventKind::Down(left), x + 7, y), at(60));
        assert_eq!(
            app.pane.side(),
            SplitSide::Session(ViewMode::Insert),
            "pressing in the home ask box focuses it"
        );
        app.handle_at(mouse_input(MouseEventKind::Drag(left), 1, y), at(80));
        app.handle_at(mouse_input(MouseEventKind::Up(left), 1, y), at(100));
        drain_copies(&mut app, &mut terminal, at(100));
        app.draw_due(&mut terminal, at(120)).unwrap();
        let after_copy = painted_buffer(&mut app, 100, 24, at(120));

        assert_eq!(osc52_texts(&written), ["home box"]);
        assert_eq!(app.copies.excerpt(), Some("home box"));
        assert!(after_copy[(x, y)].modifier.contains(Modifier::REVERSED));
        let _ = find_text(&after_copy, "copied \"home box\"");
        assert_eq!(app.held, Held::Nothing);

        app.handle_at(mouse_input(MouseEventKind::Down(left), x, 0), at(140));
        app.handle_at(mouse_input(MouseEventKind::Up(left), x, 0), at(160));
        app.draw_due(&mut terminal, at(180)).unwrap();
        let after_click = painted_buffer(&mut app, 100, 24, at(180));
        assert!(
            !after_click[(x, y)].modifier.contains(Modifier::REVERSED),
            "clicking in the home lists clears the ask highlight"
        );

        app.handle_at(mouse_input(MouseEventKind::Down(left), x, y), at(200));
        app.handle_at(mouse_input(MouseEventKind::Drag(left), x + 4, y), at(220));
        assert!(app.ask_pressed());
        assert_eq!(app.held, Held::Nothing);
        app.go_worktree(&Machine::Local, WorktreeId::of(100).unwrap(), None, system);
        assert!(
            !app.ask_pressed(),
            "leaving home clears an active selection drag"
        );
        assert_eq!(app.held, Held::Nothing);
    }

    #[test]
    fn home_ask_drag_stays_in_sync_across_resize_right_click_overlay_and_view_switch() {
        let (mut terminal, _written) = test_terminal(100, 24);
        let (mut app, _inbox, _state) = test_app(100, 24);
        let start = Instant::now();
        let system = SystemTime::UNIX_EPOCH + Duration::from_secs(160);
        let at = |ms| Moment {
            steady: start + Duration::from_millis(ms),
            system: system + Duration::from_millis(ms),
        };

        app.handle_at(Event::Daemon(Ok(busy_host(1, "work"))), at(0));
        let project = ProjectId::of(1).unwrap();
        app.go_home(&Machine::Local, project, system);
        let (number, turn) = home_ask_in_a_turn(&mut app);
        app.handle_at(
            Event::Heard {
                number,
                turn,
                heard: ask::Heard::Step(luned::asks::Step::Said("sync drag text".to_owned())),
            },
            at(20),
        );
        app.handle_at(
            Event::Heard {
                number,
                turn,
                heard: ask::Heard::Ended(Ok(())),
            },
            at(30),
        );
        app.draw_due(&mut terminal, at(40)).unwrap();
        let initial = painted_buffer(&mut app, 100, 24, at(40));
        let (x, y) = find_text(&initial, "sync drag text");
        let left = MouseButton::Left;

        app.handle_at(mouse_input(MouseEventKind::Down(left), x, y), at(60));
        app.handle_at(mouse_input(MouseEventKind::Drag(left), x + 4, y), at(80));
        assert!(app.ask_pressed());
        app.handle_at(Event::Input(Input::Resize(100, 30)), at(90));
        let _ = painted_buffer(&mut app, 100, 30, at(100));
        assert!(!app.ask_pressed(), "resize clears active ask drag");
        app.handle_at(Event::Input(Input::FocusLost), at(120));
        assert_eq!(app.held, Held::Nothing);
        app.handle_at(mouse_input(MouseEventKind::Down(left), 2, 1), at(140));
        app.handle_at(mouse_input(MouseEventKind::Up(left), 2, 1), at(160));
        assert_eq!(
            app.pane.side(),
            SplitSide::Sidebar(SidebarSide::Pinned),
            "sidebar click after cancelled home drag is not swallowed"
        );

        app.handle_at(Event::Input(Input::Resize(100, 24)), at(170));
        let redrawn = painted_buffer(&mut app, 100, 24, at(180));
        let (x, y) = find_text(&redrawn, "sync drag text");
        app.handle_at(mouse_input(MouseEventKind::Down(left), x, y), at(200));
        app.handle_at(mouse_input(MouseEventKind::Drag(left), x + 4, y), at(220));
        assert!(app.ask_pressed());
        app.handle_at(
            mouse_input(MouseEventKind::Down(MouseButton::Right), x + 2, y),
            at(240),
        );
        assert!(
            !app.ask_pressed(),
            "right-click during left-drag clears the drag instead of stranding it"
        );
        app.handle_at(mouse_input(MouseEventKind::Up(left), x + 4, y), at(260));
        let after_right = painted_buffer(&mut app, 100, 24, at(280));
        assert!(!after_right[(x, y)].modifier.contains(Modifier::REVERSED));

        app.handle_at(mouse_input(MouseEventKind::Down(left), x, y), at(300));
        app.handle_at(mouse_input(MouseEventKind::Drag(left), x + 4, y), at(320));
        assert!(app.ask_pressed());
        app.give(
            SplitSide::Sidebar(SidebarSide::Pinned),
            Some(Over::Ask(Ask::new(
                AskId::of(99),
                &menu::Context::of_machine(Machine::Local, Origin::Views),
                Path::new("/w"),
            ))),
            system,
        );
        assert!(
            !app.home_pressed(),
            "opening an overlay cancels an active home drag"
        );
        app.give(SplitSide::Session(ViewMode::Insert), None, system);

        let restored = painted_buffer(&mut app, 100, 24, at(340));
        let (x, y) = find_text(&restored, "sync drag text");
        app.handle_at(mouse_input(MouseEventKind::Down(left), x, y), at(360));
        app.handle_at(mouse_input(MouseEventKind::Drag(left), x + 4, y), at(380));
        app.handle_at(mouse_input(MouseEventKind::Up(left), x + 4, y), at(400));
        drain_copies(&mut app, &mut terminal, at(400));
        let swept = painted_buffer(&mut app, 100, 24, at(420));
        assert!(swept[(x, y)].modifier.contains(Modifier::REVERSED));

        app.go_worktree(&Machine::Local, WorktreeId::of(100).unwrap(), None, system);
        app.go_home(&Machine::Local, project, system);
        let returned = painted_buffer(&mut app, 100, 24, at(440));
        assert!(
            !returned[(x, y)].modifier.contains(Modifier::REVERSED),
            "switching away via keyboard clears the kept home highlight"
        );
    }

    #[test]
    fn home_ask_drag_cancels_on_menu_note_sidebar_click_and_never_sets_held_session() {
        let (mut terminal, written) = test_terminal(100, 24);
        let (mut app, _inbox, _state) = test_app(100, 24);
        let start = Instant::now();
        let system = SystemTime::UNIX_EPOCH + Duration::from_secs(160);
        let at = |ms| Moment {
            steady: start + Duration::from_millis(ms),
            system: system + Duration::from_millis(ms),
        };

        app.handle_at(Event::Daemon(Ok(busy_host(1, "work"))), at(0));
        let project = ProjectId::of(1).unwrap();
        app.go_home(&Machine::Local, project, system);
        let (number, turn) = home_ask_in_a_turn(&mut app);
        app.handle_at(
            Event::Heard {
                number,
                turn,
                heard: ask::Heard::Step(luned::asks::Step::Said("capture sync text".to_owned())),
            },
            at(20),
        );
        app.handle_at(
            Event::Heard {
                number,
                turn,
                heard: ask::Heard::Ended(Ok(())),
            },
            at(30),
        );
        app.draw_due(&mut terminal, at(40)).unwrap();
        let initial = painted_buffer(&mut app, 100, 24, at(40));
        let (x, y) = find_text(&initial, "capture sync text");
        let left = MouseButton::Left;

        app.handle_at(
            mouse_input(MouseEventKind::Down(MouseButton::Right), x, y),
            at(60),
        );
        assert_eq!(app.held, Held::Nothing);
        app.handle_at(mouse_input(MouseEventKind::Down(left), x, 0), at(80));
        assert_eq!(app.held, Held::Nothing);

        app.handle_at(mouse_input(MouseEventKind::Down(left), x, y), at(100));
        app.handle_at(mouse_input(MouseEventKind::Drag(left), x + 6, y), at(120));
        assert!(app.ask_pressed());
        app.open_floating_menu();
        assert!(
            !app.ask_pressed(),
            "floating home menu note cancels an active home drag"
        );
        assert_eq!(app.held, Held::Nothing);
        app.handle_at(mouse_input(MouseEventKind::Down(left), x, y), at(140));
        assert_eq!(app.held, Held::Taken);
        app.handle_at(mouse_input(MouseEventKind::Up(left), x, y), at(160));
        assert_eq!(app.held, Held::Nothing);

        app.handle_at(mouse_input(MouseEventKind::Down(left), x, y), at(180));
        app.handle_at(mouse_input(MouseEventKind::Drag(left), x + 6, y), at(200));
        assert!(app.ask_pressed());
        app.handle_at(mouse_input(MouseEventKind::Down(left), 2, 1), at(220));
        assert!(!app.ask_pressed());
        assert_eq!(app.held, Held::Nothing);
        app.handle_at(mouse_input(MouseEventKind::Up(left), 2, 1), at(240));
        assert_eq!(
            app.pane.side(),
            SplitSide::Sidebar(SidebarSide::Pinned),
            "sidebar click after a missed home release focuses the sidebar instead of being swallowed"
        );
        assert_eq!(app.held, Held::Nothing);

        let mut ask = Ask::new(
            AskId::of(99),
            &menu::Context::of_machine(Machine::Local, Origin::Views),
            Path::new("/w"),
        );
        let turn = ask.in_a_turn(agents::Harness::ClaudeCode, None);
        ask.heard(
            turn,
            ask::Heard::Step(luned::asks::Step::Said("overlay burst text".to_owned())),
        );
        ask.heard(turn, ask::Heard::Ended(Ok(())));
        app.give(
            SplitSide::Sidebar(SidebarSide::Pinned),
            Some(Over::Ask(ask)),
            system,
        );
        let overlay = painted_buffer(&mut app, 100, 24, at(260));
        let (ox, oy) = find_text(&overlay, "overlay burst text");
        written.borrow_mut().clear();

        app.handle_at(mouse_input(MouseEventKind::Down(left), ox, oy), at(280));
        app.handle_at(mouse_input(MouseEventKind::Drag(left), ox + 7, oy), at(300));
        assert!(app.ask_pressed());
        app.burst = Some(Burst::new(Position::new(ox + 7, oy), at(300).steady));
        app.handle_at(mouse_input(MouseEventKind::Down(left), ox + 7, oy), at(320));
        assert!(
            !app.ask_pressed(),
            "burst capture cancels active overlay ask drag"
        );
        assert_eq!(app.held, Held::Taken);
        app.handle_at(mouse_input(MouseEventKind::Up(left), ox + 7, oy), at(340));
        assert_eq!(
            app.held,
            Held::Nothing,
            "Up after burst hit releases Held::Taken even while Over::Ask is open"
        );
        drain_copies(&mut app, &mut terminal, at(340));
        assert_eq!(osc52_texts(&written), Vec::<String>::new());
    }

    #[test]
    fn worktree_mouse_capture_survives_overlays_and_menu_but_clears_on_focus_loss_or_down() {
        let (mut terminal, _written) = test_terminal(100, 24);
        let (mut app, _inbox, _state) = test_app(100, 24);
        let start = Instant::now();
        let system = SystemTime::UNIX_EPOCH + Duration::from_secs(160);
        let at = |ms| Moment {
            steady: start + Duration::from_millis(ms),
            system: system + Duration::from_millis(ms),
        };

        app.handle_at(Event::Daemon(Ok(busy_host(1, "work"))), at(0));
        app.go_worktree(&Machine::Local, WorktreeId::of(100).unwrap(), None, system);
        app.draw_due(&mut terminal, at(20)).unwrap();
        let (_, right, _) = app.areas();
        let left = MouseButton::Left;

        app.handle_at(
            mouse_input(MouseEventKind::Down(left), right.x + 2, right.y + 2),
            at(40),
        );
        assert_eq!(app.held, Held::Session);
        app.give(
            SplitSide::Sidebar(SidebarSide::Pinned),
            Some(Over::Ask(Ask::new(
                AskId::of(1),
                &menu::Context::of_machine(Machine::Local, Origin::Views),
                Path::new("/w"),
            ))),
            system,
        );
        assert_eq!(
            app.held,
            Held::Session,
            "opening an overlay preserves worktree session capture for its matching Up"
        );
        app.handle_at(
            mouse_input(MouseEventKind::Up(left), right.x + 2, right.y + 2),
            at(60),
        );
        assert_eq!(
            app.held,
            Held::Nothing,
            "Up under an overlay finishes and clears Held::Session"
        );
        app.give(SplitSide::Session(ViewMode::Insert), None, system);

        app.handle_at(
            mouse_input(MouseEventKind::Down(left), right.x + 2, right.y + 2),
            at(80),
        );
        assert_eq!(app.held, Held::Session);
        app.open_floating_menu();
        assert_eq!(
            app.held,
            Held::Session,
            "opening the floating menu preserves worktree session capture"
        );
        app.handle_at(
            mouse_input(MouseEventKind::Up(left), right.x + 2, right.y + 2),
            at(100),
        );
        assert_eq!(
            app.held,
            Held::Nothing,
            "Up under the floating menu finishes and clears Held::Session"
        );
        app.give(SplitSide::Session(ViewMode::Insert), None, system);

        app.handle_at(
            mouse_input(MouseEventKind::Down(left), right.x + 2, right.y + 2),
            at(110),
        );
        assert_eq!(app.held, Held::Session);
        app.give(SplitSide::Collapsed(ViewMode::Insert), None, system);
        assert_eq!(
            app.held,
            Held::Session,
            "collapsing the sidebar preserves worktree session capture"
        );
        app.handle_at(
            mouse_input(MouseEventKind::Up(left), 0, right.y + 2),
            at(115),
        );
        assert_eq!(
            app.held,
            Held::Nothing,
            "Up over the collapsed strip finishes and clears Held::Session"
        );
        app.give(SplitSide::Session(ViewMode::Insert), None, system);

        app.handle_at(
            mouse_input(MouseEventKind::Down(left), right.x + 2, right.y + 2),
            at(120),
        );
        assert_eq!(app.held, Held::Session);
        app.handle_at(Event::Input(Input::FocusLost), at(140));
        assert_eq!(
            app.held,
            Held::Nothing,
            "FocusLost clears active worktree capture"
        );

        app.handle_at(
            mouse_input(MouseEventKind::Down(left), right.x + 2, right.y + 2),
            at(160),
        );
        assert_eq!(app.held, Held::Session);
        app.handle_at(mouse_input(MouseEventKind::Down(left), 2, 1), at(180));
        assert_eq!(
            app.held,
            Held::Nothing,
            "a new Down in the sidebar clears a stranded worktree capture"
        );
        app.handle_at(mouse_input(MouseEventKind::Up(left), 2, 1), at(200));
        assert_eq!(
            app.pane.side(),
            SplitSide::Sidebar(SidebarSide::Pinned),
            "the sidebar click focuses the sidebar instead of routing to the session"
        );
    }

    #[test]
    fn resize_and_collapse_update_layout_before_drawing() {
        let (mut terminal, _written) = test_terminal(80, 20);
        let (mut app, _inbox, _state) = test_app(80, 20);
        let start = Instant::now();
        let system = SystemTime::UNIX_EPOCH + Duration::from_secs(160);
        let at = |offset| Moment {
            steady: start + offset,
            system: system + offset,
        };

        app.handle_at(Event::Daemon(Ok(busy_host(8, "work"))), at(Duration::ZERO));
        let initial_view = app.sidebar.view();

        app.handle_at(
            Event::Input(Input::Resize(100, 8)),
            at(Duration::from_millis(10)),
        );
        let expected = areas(Rect::new(0, 0, 100, 8), app.width.columns());
        assert_eq!(app.frame, Rect::new(0, 0, 100, 8));
        assert_eq!(app.areas(), expected);
        assert_ne!(
            app.sidebar.view(),
            initial_view,
            "sidebar layout updates on Input::Resize before any draw"
        );

        let collapse_at = at(Duration::from_millis(20));
        app.go_worktree(
            &Machine::Local,
            WorktreeId::of(100).unwrap(),
            None,
            collapse_at.system,
        );
        app.give(
            SplitSide::Collapsed(ViewMode::Insert),
            None,
            collapse_at.system,
        );
        assert_eq!(
            app.areas(),
            areas(Rect::new(0, 0, 100, 8), sidebar::COLLAPSED),
            "collapsing updates areas before any draw"
        );

        app.handle_at(
            Event::Input(Input::Resize(80, 20)),
            at(Duration::from_millis(30)),
        );
        terminal.draw(|frame| app.paint(frame)).unwrap();
    }

    #[test]
    fn paint_and_draw_due_adapt_when_terminal_area_changes_without_resize_event() {
        let (mut terminal, _written) = test_terminal(100, 12);
        let (mut app, _inbox, _state) = test_app(80, 20);
        let first = Moment::now();

        app.handle_at(Event::Daemon(Ok(busy_host(1, "work"))), first);
        terminal.draw(|frame| app.paint(frame)).unwrap();
        assert_eq!(app.frame, Rect::new(0, 0, 100, 12));
        assert_eq!(
            app.areas(),
            areas(Rect::new(0, 0, 100, 12), app.width.columns())
        );

        let resized = Rect::new(0, 0, 92, 14);
        let (mut resized_terminal, resized_written) = test_terminal(resized.width, resized.height);
        let later = painted_at(&app) + sidebar::SPIN;
        app.tick(later);
        assert!(drew(
            &mut app,
            &mut resized_terminal,
            &resized_written,
            later
        ));
        assert_eq!(app.frame, resized);
        assert_eq!(app.areas(), areas(resized, app.width.columns()));
    }

    #[test]
    fn unview_while_collapsed_returns_to_expanded_sidebar_and_paints_cleanly() {
        let (mut terminal, _written) = test_terminal(80, 20);
        let (mut app, _inbox, _state) = test_app(80, 20);
        let now = Moment::now();

        app.handle_at(Event::Daemon(Ok(busy_host(1, "work"))), now);
        app.go_worktree(
            &Machine::Local,
            WorktreeId::of(100).unwrap(),
            None,
            now.system,
        );
        app.give(SplitSide::Collapsed(ViewMode::Insert), None, now.system);
        assert!(app.pane.collapsed());
        assert!(matches!(app.sidebar.view(), SidebarView::Collapsed { .. }));

        app.unview(now.system);
        assert!(app.pane.is_sidebar_only());
        assert!(!app.pane.collapsed());
        assert!(matches!(app.sidebar.view(), SidebarView::Expanded(_)));
        assert_eq!(
            app.areas(),
            areas(Rect::new(0, 0, 80, 20), app.width.columns())
        );
        terminal.draw(|frame| app.paint(frame)).unwrap();
    }

    #[test]
    fn public_paint_syncs_aloud_state_before_drawing() {
        let (mut terminal, _written) = test_terminal(80, 20);
        let (mut app, _inbox, _state) = test_app(80, 20);

        assert!(app.sidebar.aloud(Some(aloud::Shown::Fetching {
            got: 0,
            paused: false,
        })));
        assert_ne!(app.sidebar.aloud_buttons(), &crate::spots::Spots::default());

        terminal.draw(|frame| app.paint(frame)).unwrap();
        assert_eq!(app.sidebar.aloud_buttons(), &crate::spots::Spots::default());

        app.pacing.mark_dirty();
        let painted = painted_at(&app);
        app.draw_due(&mut terminal, painted + FRAME_INTERVAL)
            .unwrap();
    }

    #[test]
    fn aloud_buttons_match_painted_frame_and_settling_on_clicks() {
        let (mut terminal, _written) = test_terminal(80, 20);
        let (mut app, _inbox, _state) = test_app(80, 20);
        let start = Instant::now();
        let system = SystemTime::UNIX_EPOCH + Duration::from_secs(160);
        let at = |ms| Moment {
            steady: start + Duration::from_millis(ms),
            system: system + Duration::from_millis(ms),
        };
        let mouse = |kind, pos: Position| MouseEvent {
            kind,
            column: pos.x,
            row: pos.y,
            modifiers: KeyModifiers::NONE,
        };
        let down = |pos| mouse(MouseEventKind::Down(MouseButton::Left), pos);
        let up = |pos| mouse(MouseEventKind::Up(MouseButton::Left), pos);

        app.handle_at(Event::Daemon(Ok(busy_host(1, "work"))), at(0));
        app.tick(at(0));
        app.draw_due(&mut terminal, at(0)).unwrap();

        assert!(app.sidebar.aloud(Some(aloud::Shown::Fetching {
            got: 0,
            paused: false,
        })));
        let button = (0..20)
            .flat_map(|y| (0..80).map(move |x| Position::new(x, y)))
            .find(|pos| app.sidebar.aloud_buttons().at(*pos).is_some())
            .expect("fetching aloud lays out clickable buttons");

        app.pointer = Some(button);
        assert_eq!(
            app.hover().aloud,
            None,
            "undrawn aloud buttons do not highlight on hover"
        );
        app.mouse(down(button), at(500));
        assert_eq!(
            app.held,
            Held::Nothing,
            "undrawn aloud buttons must not intercept clicks before paint"
        );
        assert!(app.sidebar.pressed());
        app.mouse(up(button), at(510));

        app.frame_at(&mut terminal, at(1200)).unwrap();
        app.pointer = Some(button);
        assert!(
            app.hover().aloud.is_some(),
            "drawn aloud buttons highlight on hover"
        );

        app.mouse(down(button), at(1300));
        assert_eq!(
            app.held,
            Held::Taken,
            "newly drawn aloud buttons are absorbed during the settling window"
        );
        assert!(!app.sidebar.pressed());
        app.mouse(up(button), at(1310));

        assert!(app.sidebar.aloud(None));
        assert_eq!(app.sidebar.aloud_buttons(), &Spots::default());
        app.mouse(down(button), at(1900));
        assert_eq!(
            app.held,
            Held::Taken,
            "still-painted aloud buttons keep absorbing clicks until the frame redraws"
        );
        assert!(!app.sidebar.pressed());
        app.mouse(up(button), at(1910));

        app.frame_at(&mut terminal, at(2600)).unwrap();
        app.pointer = Some(button);
        assert_eq!(app.hover().aloud, None);

        app.mouse(down(button), at(2700));
        assert_eq!(
            app.held,
            Held::Taken,
            "cleared aloud buttons remain protected during the settling window"
        );
        assert!(!app.sidebar.pressed());
        app.mouse(up(button), at(2710));

        app.mouse(down(button), at(3300));
        assert_eq!(
            app.held,
            Held::Nothing,
            "after settling expires, clicks reach the sidebar"
        );
        assert!(app.sidebar.pressed());
        app.mouse(up(button), at(3310));
    }

    #[test]
    fn revive_view_event_navigates_focuses_or_notifies_and_ignores_key_repeat() {
        let (mut app, _inbox, _state) = test_app(80, 20);
        let now = Moment::now();

        let repeat = KeyEvent::new_with_kind(
            KeyCode::Char('t'),
            KeyModifiers::SUPER | KeyModifiers::SHIFT,
            KeyEventKind::Repeat,
        );
        assert!(
            !app.key(&repeat, now),
            "holding Super+Shift+T does not repeatedly revive views"
        );
        assert_eq!(app.reviving, Reviving::Idle);

        let worktree = WorktreeId::of(100).unwrap();
        let view = ViewId::of(200).unwrap();
        assert!(app.pane.right().is_none());
        assert_eq!(app.pane.side(), SplitSide::Sidebar(SidebarSide::Pinned));
        app.give(SplitSide::Session(ViewMode::Insert), None, now.system);
        assert_eq!(
            app.pane.side(),
            SplitSide::Sidebar(SidebarSide::Pinned),
            "an empty pane keeps focus on the sidebar"
        );
        assert_eq!(app.revive_machine(), Machine::Local);

        app.reviving = Reviving::Busy;
        let press = KeyEvent::new_with_kind(
            KeyCode::Char('t'),
            KeyModifiers::SUPER | KeyModifiers::SHIFT,
            KeyEventKind::Press,
        );
        let _ = app.take_effects();
        assert!(app.key(&press, now));
        assert!(
            app.take_effects().is_empty(),
            "pressing Super+Shift+T while reviving requests no second revive"
        );
        assert_eq!(app.reviving, Reviving::Busy);

        app.handle_at(
            Event::Revived {
                on: Machine::Local,
                revived: Err(Unchanged::Refused("nothing closed to revive".to_owned())),
            },
            now,
        );
        assert_eq!(app.reviving, Reviving::Idle);
        assert!(app.pane.right().is_none());
        assert!(
            !app.sidebar.unsay(Standing::Reviving),
            "the busy notice goes once the revive answers"
        );
        assert_eq!(
            app.sidebar.notices().newest(),
            Some("no view revived: nothing closed to revive"),
            "a refusal with the sidebar open is a sidebar notice"
        );
        app.sidebar.dismiss_notice();

        app.reviving = Reviving::Busy;
        app.handle_at(
            Event::Revived {
                on: Machine::Local,
                revived: Ok(worktrees::Revived { worktree, view }),
            },
            now,
        );
        assert_eq!(app.reviving, Reviving::Idle);
        assert_eq!(app.viewed().map(Viewed::worktree), Some(worktree));
        assert_eq!(app.pane.side(), SplitSide::Session(ViewMode::Insert));
        assert_eq!(
            app.sidebar.notices().newest(),
            Some(lost_layout("luned has made no folder yet").as_str()),
            "a view no luned serves says why at once"
        );
        app.sidebar.dismiss_notice();

        let toast = |app: &App| {
            let newest = app.sidebar.notices().toasts().next();
            newest.map(|toast| (toast.level(), toast.text().to_owned()))
        };
        app.give(SplitSide::Collapsed(ViewMode::Insert), None, now.system);
        app.reviving = Reviving::Busy;
        assert!(app.key(&press, now));
        assert_eq!(
            app.sidebar
                .notices()
                .toasts()
                .next()
                .and_then(Notice::standing),
            Some(Standing::Reviving),
            "second press while collapsed toasts the busy note"
        );
        assert!(app.sidebar.floating().is_none(), "no note floats");
        app.handle_at(
            Event::Revived {
                on: Machine::Local,
                revived: Err(Unchanged::Refused("nothing closed to revive".to_owned())),
            },
            now,
        );
        assert_eq!(app.reviving, Reviving::Idle);
        let refused = "no view revived: nothing closed to revive";
        assert_eq!(
            toast(&app),
            Some((Level::Warn, refused.to_owned())),
            "the refusal toasts"
        );
        assert!(
            !app.sidebar.unsay(Standing::Reviving),
            "the busy toast goes once the revive comes back"
        );
        app.sidebar.dismiss_notice();
        assert_eq!(toast(&app), None, "a refusal waits in the toasts for x");

        app.give(SplitSide::Collapsed(ViewMode::Insert), None, now.system);
        app.reviving = Reviving::Busy;
        assert!(app.key(&press, now));
        assert_eq!(
            app.sidebar
                .notices()
                .toasts()
                .next()
                .and_then(Notice::standing),
            Some(Standing::Reviving)
        );
        app.handle_at(
            Event::Revived {
                on: Machine::Local,
                revived: Ok(worktrees::Revived { worktree, view }),
            },
            now,
        );
        assert_eq!(app.reviving, Reviving::Idle);
        assert_eq!(
            toast(&app),
            None,
            "successful revive takes the busy toast away"
        );
        assert!(
            matches!(app.holder(), Holder::Terminal(_)),
            "revived view regains terminal focus when collapsed"
        );
        assert_eq!(app.pane.side(), SplitSide::Collapsed(ViewMode::Insert));
    }

    #[test]
    fn a_worktree_view_s_titles_follow_its_agy_agent_from_auto_title_to_live_topics() {
        use luned::api::{self, Harness, NameSource, Status, agent::Status as Reported, projects};

        let (mut terminal, written) = test_terminal(80, 20);
        let (mut app, _inbox, _state) = test_app(80, 20);
        let start = Instant::now();
        let system = SystemTime::UNIX_EPOCH + Duration::from_secs(160);
        let at = |offset| Moment {
            steady: start + offset,
            system: system + offset,
        };
        let worktree_id = WorktreeId::of(100).unwrap();
        let view_id = ViewId::of(1).unwrap();

        let host_with = |topic: Option<&str>| {
            let made_at = Some(prost_types::Timestamp::default());
            let term = api::Terminal {
                id: 1,
                found: Some(api::terminal::Found::Key(api::TerminalKey {
                    id: 1,
                    made_at,
                })),
                folder: "/w/lune".to_owned(),
                command: Some("agy".to_owned()),
                ..api::Terminal::default()
            };
            let worktree = api::Worktree {
                id: 100,
                name: "main".to_owned(),
                folder: "/w/lune".to_owned(),
                seen: Some(api::worktree::Seen::Unread(())),
                terminals: vec![term],
                tabs: Vec::new(),
                ..api::Worktree::default()
            };
            let project = api::Project {
                id: 1,
                name: "lune".to_owned(),
                dir: "/w/lune".to_owned(),
                missing: false,
                holds: Some(api::project::Holds::Clone(api::project::Clone {
                    worktrees: vec![worktree],
                    listing: None,
                })),
            };
            let kept = projects::Kept {
                projects: vec![project],
                version: None,
            };
            let agent = api::Agent {
                pid: 42,
                harness: Some(Harness::Antigravity.into()),
                cwd: "/w/lune".to_owned(),
                status: Some(Reported::KnownStatus(Status::Idle.into())),
                terminal: Some(api::TerminalKey { id: 1, made_at }),
                name: Some(api::Name {
                    text: "Initial agy title".to_owned(),
                    source: Some(NameSource::Auto.into()),
                }),
                topic: topic.map(str::to_owned),
                ..api::Agent::default()
            };
            Host {
                projects: Some(api::Projects {
                    held: Some(projects::Held::Kept(kept)),
                }),
                agents: vec![agent],
                ..Host::default()
            }
        };

        app.handle_at(Event::Daemon(Ok(host_with(None))), at(Duration::ZERO));
        app.go_worktree(
            &Machine::Local,
            worktree_id,
            None,
            at(Duration::ZERO).system,
        );
        app.give(
            SplitSide::Collapsed(ViewMode::Insert),
            None,
            at(Duration::ZERO).system,
        );
        assert_eq!(
            app.sidebar
                .view_titles(&Machine::Local, worktree_id)
                .and_then(|titles| titles.get(&view_id))
                .map(String::as_str),
            Some("Initial agy title")
        );
        app.tick(at(Duration::ZERO));
        assert!(drew(&mut app, &mut terminal, &written, at(Duration::ZERO)));
        written.borrow_mut().clear();

        let first = Duration::from_secs(1);
        app.handle_at(
            Event::Daemon(Ok(host_with(Some("Session folds")))),
            at(first),
        );
        assert_eq!(
            app.sidebar
                .view_titles(&Machine::Local, worktree_id)
                .and_then(|titles| titles.get(&view_id))
                .map(String::as_str),
            Some("Session folds")
        );
        app.tick(at(first));
        assert!(drew(&mut app, &mut terminal, &written, at(first)));
        written.borrow_mut().clear();

        let second = Duration::from_secs(2);
        app.handle_at(
            Event::Daemon(Ok(host_with(Some("View tab titles")))),
            at(second),
        );
        assert_eq!(
            app.sidebar
                .view_titles(&Machine::Local, worktree_id)
                .and_then(|titles| titles.get(&view_id))
                .map(String::as_str),
            Some("View tab titles")
        );
        app.tick(at(second));
        assert!(drew(&mut app, &mut terminal, &written, at(second)));
    }

    #[test]
    fn status_bar_updates_on_telemetry_changes_and_blocks_clicks_from_session() {
        let (mut terminal, written) = test_terminal(120, 12);
        let (mut app, _inbox, _state) = test_app(120, 12);
        let start = Instant::now();
        let system = SystemTime::UNIX_EPOCH + Duration::from_secs(1_800_000_007);
        let at = |offset| Moment {
            steady: start + offset,
            system: system + offset,
        };

        let make_host = |used_permille: u32| {
            let mut host = busy_host(1, "Work on status bar");
            host.agents[0].telemetry = Some(luned::api::AgentTelemetry {
                model: Some("Opus 4.7".to_owned()),
                effort: Some("high".to_owned()),
                context: Some(luned::api::ContextWindow {
                    used_permille: 19,
                    window_tokens: Some(1_000_000),
                    used_tokens: Some(19_000),
                }),
                usage: Some(luned::api::AgentUsage {
                    windows: vec![luned::api::UsageWindow {
                        label: "5h".to_owned(),
                        used_permille,
                        resets_at: None,
                    }],
                    session_cost_micro_usd: None,
                }),
            });
            host
        };

        app.handle_at(Event::Daemon(Ok(make_host(350))), at(Duration::ZERO));
        app.go_worktree(
            &Machine::Local,
            WorktreeId::of(100).unwrap(),
            None,
            at(Duration::ZERO).system,
        );
        app.give(
            SplitSide::Collapsed(ViewMode::Insert),
            None,
            at(Duration::ZERO).system,
        );
        app.tick(at(Duration::ZERO));
        assert!(drew(&mut app, &mut terminal, &written, at(Duration::ZERO)));

        let mut screen = emulated(120, 12);
        let mut bottom_row = |written: &Written| -> String {
            for write in written.borrow_mut().drain(..) {
                screen.write(&write).unwrap();
            }
            row(&mut screen, 11)
        };
        let initial_bar = bottom_row(&written);
        assert!(
            initial_bar.contains(&format!(
                "{} ⠋1 › {} lune › {} main",
                statusbar::mode_shown("INSERT"),
                crate::icons::PROJECT,
                crate::icons::WORKTREE
            )),
            "{initial_bar}"
        );
        assert!(initial_bar.contains("5h 35%"), "{initial_bar}");

        let later = Duration::from_secs(1);
        app.handle_at(Event::Daemon(Ok(make_host(420))), at(later));
        app.tick(at(later));
        assert!(
            drew(&mut app, &mut terminal, &written, at(later)),
            "usage telemetry update redraws the status bar"
        );
        let updated_bar = bottom_row(&written);
        assert!(updated_bar.contains("5h 42%"), "{updated_bar}");

        let (_, _, bar) = app.areas();
        assert_eq!(bar.height, statusbar::ROWS);
        let click_at = later + Duration::from_millis(50);
        app.handle_at(
            Event::Input(Input::Mouse(MouseEvent {
                kind: MouseEventKind::Down(MouseButton::Left),
                column: bar.x + 2,
                row: bar.y,
                modifiers: KeyModifiers::NONE,
            })),
            at(click_at),
        );
        assert_eq!(
            app.held,
            Held::Taken,
            "clicking the status bar must not capture session or expand collapsed sidebar"
        );
        assert!(app.pane.collapsed());
    }

    #[test]
    fn space_opens_interactive_menu_on_normal_views_and_alt_a_does_nothing() {
        let (mut terminal, _written) = test_terminal(80, 24);
        let (mut app, _inbox, _state) = test_app(80, 24);
        let start = Instant::now();
        let system = SystemTime::UNIX_EPOCH + Duration::from_secs(160);
        let at = |ms| Moment {
            steady: start + Duration::from_millis(ms),
            system: system + Duration::from_millis(ms),
        };

        app.handle_at(Event::Daemon(Ok(busy_host(2, "work"))), at(0));

        app.go_home(&Machine::Local, ProjectId::of(1).unwrap(), system);
        app.give(SplitSide::Session(ViewMode::Insert), None, system);
        press_key(
            &mut app,
            &mut terminal,
            KeyCode::Char('a'),
            KeyModifiers::ALT,
            at(5),
        );
        assert!(
            app.sidebar.floating().is_none(),
            "Alt a does nothing in Insert"
        );
        press_key(&mut app, &mut terminal, NORMAL.0, NORMAL.1, at(8));
        assert_eq!(app.mode(), statusbar::Mode::Normal);
        assert_eq!(app.pane.side(), SplitSide::Sidebar(SidebarSide::Pinned));
        press_key(&mut app, &mut terminal, RIGHT.0, RIGHT.1, at(9));
        assert_eq!(app.pane.side(), SplitSide::Session(ViewMode::Normal));
        press_key(&mut app, &mut terminal, LEADER.0, LEADER.1, at(10));
        assert!(
            matches!(app.sidebar.floating(), Some(Floating::Menu(_))),
            "Space opens an interactive menu on project home in Normal"
        );
        press_key(
            &mut app,
            &mut terminal,
            KeyCode::Esc,
            KeyModifiers::NONE,
            at(20),
        );
        assert!(app.sidebar.floating().is_none());

        app.go_worktree(&Machine::Local, WorktreeId::of(100).unwrap(), None, system);
        let shown_number = app.viewed().unwrap().number();
        let make_laid = |found: luned::api::show_response::view::Found| {
            use luned::api::{show_request, show_response};
            luned::Laid::heard(show_response::Laid {
                worktree: 100,
                size: Some(show_request::Size {
                    columns: 40,
                    rows: 22,
                }),
                views: vec![show_response::View {
                    id: 1,
                    rect: Some(show_response::Rect {
                        column: 0,
                        row: 0,
                        columns: 40,
                        rows: 22,
                    }),
                    found: Some(found),
                    phone_size: None,
                }],
                shown: Some(show_response::laid::Shown::Tiled(1)),
                version: None,
                tabs: Vec::new(),
            })
            .unwrap()
        };
        app.handle_at(
            Event::Shown(
                shown_number,
                luned::Heard::Laid {
                    laid: make_laid(luned::api::show_response::view::Found::Welcome(())),
                    heard: luned::Echoed::Unnumbered,
                },
            ),
            at(25),
        );
        app.give(SplitSide::Session(ViewMode::Insert), None, system);
        assert_eq!(app.mode(), statusbar::Mode::Normal);
        press_key(&mut app, &mut terminal, LEADER.0, LEADER.1, at(30));
        assert!(
            matches!(app.sidebar.floating(), Some(Floating::Menu(_))),
            "Space opens an interactive menu on welcome view"
        );
        press_key(
            &mut app,
            &mut terminal,
            KeyCode::Esc,
            KeyModifiers::NONE,
            at(40),
        );

        app.handle_at(
            Event::Shown(
                shown_number,
                luned::Heard::Laid {
                    laid: make_laid(luned::api::show_response::view::Found::Review(())),
                    heard: luned::Echoed::Unnumbered,
                },
            ),
            at(45),
        );
        assert_eq!(app.mode(), statusbar::Mode::Normal);
        press_key(&mut app, &mut terminal, LEADER.0, LEADER.1, at(50));
        assert!(
            matches!(app.sidebar.floating(), Some(Floating::Menu(_))),
            "Space opens an interactive menu on review view"
        );
        press_key(
            &mut app,
            &mut terminal,
            KeyCode::Esc,
            KeyModifiers::NONE,
            at(60),
        );

        app.give(SplitSide::Sidebar(SidebarSide::Pinned), None, system);
        press_key(
            &mut app,
            &mut terminal,
            KeyCode::Char('a'),
            KeyModifiers::ALT,
            at(65),
        );
        assert_eq!(
            app.sidebar.holding(),
            Holding::Nothing,
            "Alt a does nothing in the sidebar"
        );
        press_key(
            &mut app,
            &mut terminal,
            KeyCode::Char(menu::SIDEBAR_MENU),
            KeyModifiers::NONE,
            at(70),
        );
        assert_eq!(
            app.sidebar.holding(),
            Holding::Menu,
            "Space opens docked menu when sidebar is focused"
        );
        press_key(
            &mut app,
            &mut terminal,
            KeyCode::Esc,
            KeyModifiers::NONE,
            at(80),
        );
        assert_eq!(
            app.sidebar.holding(),
            Holding::Nothing,
            "Esc closes docked sidebar menu"
        );
    }

    fn subscriptions_shown(snapshot: &statusbar::Snapshot) -> Vec<(agents::Harness, Vec<String>)> {
        snapshot
            .subscriptions
            .iter()
            .map(|subscription| {
                let labels = subscription
                    .windows()
                    .iter()
                    .map(|window| window.label.as_str().to_owned())
                    .collect();
                (subscription.harness(), labels)
            })
            .collect()
    }

    #[test]
    fn status_bar_shows_an_agent_its_own_harness_first_and_never_another_s_as_its_own() {
        use luned::api::{self, Harness};

        let (mut app, _inbox, _state) = test_app(160, 12);
        let start = Instant::now();
        let system = SystemTime::UNIX_EPOCH + Duration::from_secs(1_800_000_007);
        let at = |offset| Moment {
            steady: start + offset,
            system: system + offset,
        };
        let windowed = |label: &str, used_permille: u32| api::AgentTelemetry {
            usage: Some(api::AgentUsage {
                windows: vec![api::UsageWindow {
                    label: label.to_owned(),
                    used_permille,
                    resets_at: None,
                }],
                session_cost_micro_usd: None,
            }),
            ..api::AgentTelemetry::default()
        };
        let make_host = |sibling: bool, own: bool| {
            let mut host = busy_host(3, "Work on status bar");
            let made_at = Some(prost_types::Timestamp::default());
            let mut focused = host.agents[0].clone();
            focused.pid = 1;
            focused.terminal = Some(api::TerminalKey { id: 1, made_at });
            focused.telemetry = Some(api::AgentTelemetry {
                model: Some("Fable 5.2".to_owned()),
                ..if own {
                    windowed("7d", 640)
                } else {
                    api::AgentTelemetry::default()
                }
            });
            let mut other = host.agents[0].clone();
            other.pid = 2;
            other.harness = Some(Harness::Antigravity.into());
            other.terminal = Some(api::TerminalKey { id: 2, made_at });
            other.telemetry = Some(windowed("5h", 350));
            host.agents[0].telemetry = Some(windowed("7d", 630));
            if !sibling {
                host.agents.clear();
            }
            host.agents.extend([focused, other]);
            host
        };

        let on_view = |focused| RightTarget::Worktree {
            on: Machine::Local,
            worktree: WorktreeId::of(100).unwrap(),
            focused: Some(focused),
        };
        let on_agent = on_view(viewed::FocusedView::Terminal {
            id: ViewId::of(1).unwrap(),
            key: None,
        });
        let heard = subscriptions::Heard::default();
        let bar_on = |app: &App, target: &RightTarget, wall| {
            app.sidebar
                .status_bar(target, &heard, None, statusbar::BarFocus::default(), wall)
        };
        let claude = || (agents::Harness::ClaudeCode, vec!["7d".to_owned()]);
        let agy = || (agents::Harness::Antigravity, vec!["5h".to_owned()]);

        app.handle_at(
            Event::Daemon(Ok(make_host(true, false))),
            at(Duration::ZERO),
        );
        let wall = at(Duration::ZERO).system;
        let bar = bar_on(&app, &on_agent, wall);
        let view = bar.view.as_ref().unwrap();
        assert_eq!(view.harness, Some(agents::Harness::ClaudeCode));
        let model = view.telemetry.as_ref().unwrap().model().unwrap();
        assert_eq!(model.as_str(), "Fable 5.2");
        assert_eq!(
            subscriptions_shown(&bar),
            [claude(), agy()],
            "the agent's account comes first, the others after it"
        );

        let later = Duration::from_secs(1);
        app.handle_at(Event::Daemon(Ok(make_host(false, false))), at(later));
        let wall = at(later).system;
        let bar = bar_on(&app, &on_agent, wall);
        assert!(bar.view.is_some());
        assert_eq!(
            subscriptions_shown(&bar),
            [agy()],
            "another harness's limits show under its own name, not this agent's"
        );
        let on_welcome = on_view(viewed::FocusedView::Welcome);
        assert_eq!(
            subscriptions_shown(&bar_on(&app, &on_welcome, wall)),
            [agy()]
        );

        let latest = Duration::from_secs(2);
        app.handle_at(Event::Daemon(Ok(make_host(true, true))), at(latest));
        let wall = at(latest).system;
        let bar = bar_on(&app, &on_agent, wall);
        let own = bar.view.as_ref().unwrap().telemetry.as_ref().unwrap();
        assert_eq!(own.usage().unwrap().windows()[0].label.as_str(), "7d");
        assert_eq!(
            subscriptions_shown(&bar),
            [agy()],
            "the agent's own limits are not shown twice"
        );
        assert_eq!(
            subscriptions_shown(&bar_on(&app, &on_welcome, wall)),
            [claude(), agy()]
        );
    }

    #[test]
    fn status_bar_shows_a_subscription_past_a_harness_whose_windows_have_all_reset() {
        use luned::api::{self, Harness};

        let (mut app, _inbox, _state) = test_app(160, 12);
        let now = Moment {
            steady: Instant::now(),
            system: SystemTime::UNIX_EPOCH + Duration::from_secs(1_800_000_007),
        };
        let wall = now.system;
        let windowed = |label: &str, resets_at: SystemTime| api::AgentTelemetry {
            usage: Some(api::AgentUsage {
                windows: vec![api::UsageWindow {
                    label: label.to_owned(),
                    used_permille: 350,
                    resets_at: Some(resets_at.into()),
                }],
                session_cost_micro_usd: None,
            }),
            ..api::AgentTelemetry::default()
        };
        let mut host = busy_host(3, "Work on status bar");
        let made_at = Some(prost_types::Timestamp::default());
        let mut other = host.agents[0].clone();
        other.pid = 2;
        other.harness = Some(Harness::Antigravity.into());
        other.terminal = Some(api::TerminalKey { id: 2, made_at });
        other.telemetry = Some(windowed("5h", wall + Duration::from_mins(90)));
        host.agents[0].telemetry = Some(windowed("7d", wall));
        host.agents.push(other);
        app.handle_at(Event::Daemon(Ok(host)), now);

        let on_welcome = RightTarget::Worktree {
            on: Machine::Local,
            worktree: WorktreeId::of(100).unwrap(),
            focused: Some(viewed::FocusedView::Welcome),
        };
        let bar = app.sidebar.status_bar(
            &on_welcome,
            &subscriptions::Heard::default(),
            None,
            statusbar::BarFocus::default(),
            wall,
        );
        assert_eq!(
            subscriptions_shown(&bar),
            [(agents::Harness::Antigravity, vec!["5h".to_owned()])]
        );

        let harnesses = |wall| -> Vec<agents::Harness> {
            app.sidebar
                .live_subscriptions(&Machine::Local, wall)
                .iter()
                .map(subscriptions::Subscription::harness)
                .collect()
        };
        let before = wall - Duration::from_secs(1);
        assert_eq!(
            harnesses(before),
            [agents::Harness::ClaudeCode, agents::Harness::Antigravity]
        );
        assert_eq!(
            harnesses(wall),
            [agents::Harness::Antigravity],
            "a usage whose windows have all reset is not heard"
        );
    }

    #[test]
    fn status_bar_on_another_machine_shows_this_one_s_harnesses_it_does_not_run() {
        use luned::api::{self, Harness};

        let (mut app, _inbox, _state) = test_app(160, 12);
        let now = Moment {
            steady: Instant::now(),
            system: SystemTime::UNIX_EPOCH + Duration::from_secs(1_800_000_007),
        };
        let wall = now.system;
        let windowed = |label: &str, used_permille| api::AgentTelemetry {
            usage: Some(api::AgentUsage {
                windows: vec![api::UsageWindow {
                    label: label.to_owned(),
                    used_permille,
                    resets_at: Some((wall + Duration::from_mins(90)).into()),
                }],
                session_cost_micro_usd: None,
            }),
            ..api::AgentTelemetry::default()
        };
        let mut host = busy_host(1, "Work on status bar");
        let mut far_agent = host.agents[0].clone();
        far_agent.harness = Some(Harness::Codex.into());
        far_agent.telemetry = Some(windowed("5h", 120));
        let far = api::remote::Host {
            agents: vec![far_agent],
            ..api::remote::Host::default()
        };
        host.agents[0].telemetry = Some(windowed("7d", 640));
        host.remotes.push(api::Remote {
            destination: "box.example".to_owned(),
            reached: Some(api::remote::Reached::Host(far)),
        });
        app.handle_at(Event::Daemon(Ok(host)), now);

        let remote = Machine::Remote("box.example".parse().unwrap());
        let shown: Vec<(agents::Harness, u16)> = app
            .sidebar
            .live_subscriptions(&remote, wall)
            .iter()
            .map(|subscription| {
                let window = &subscription.windows()[0];
                (subscription.harness(), window.used_permille.get())
            })
            .collect();
        assert_eq!(
            shown,
            [
                (agents::Harness::ClaudeCode, 640),
                (agents::Harness::Codex, 120)
            ],
            "this machine's Claude is live, not frozen at what was last heard"
        );
    }

    #[test]
    fn status_bar_keeps_a_subscription_heard_once_its_agents_have_gone() {
        use luned::api;

        let (mut app, _inbox, _state) = test_app(160, 12);
        let start = Instant::now();
        let system = SystemTime::UNIX_EPOCH + Duration::from_secs(1_800_000_007);
        let at = |offset| Moment {
            steady: start + offset,
            system: system + offset,
        };
        let resets_at = system + Duration::from_mins(90);
        let mut host = busy_host(1, "Work on status bar");
        host.agents[0].harness = Some(api::Harness::Codex.into());
        host.agents[0].telemetry = Some(api::AgentTelemetry {
            usage: Some(api::AgentUsage {
                windows: vec![api::UsageWindow {
                    label: "5h".to_owned(),
                    used_permille: 120,
                    resets_at: Some(resets_at.into()),
                }],
                session_cost_micro_usd: Some(9_000),
            }),
            ..api::AgentTelemetry::default()
        });
        app.handle_at(Event::Daemon(Ok(host)), at(Duration::ZERO));
        let mut gone = busy_host(1, "Work on status bar");
        gone.agents.clear();
        app.handle_at(Event::Daemon(Ok(gone)), at(Duration::from_secs(1)));

        let codex = (agents::Harness::Codex, vec!["5h".to_owned()]);
        let shown = |offset| subscriptions_shown(&app.status_bar_snapshot(at(offset).system));
        assert_eq!(shown(Duration::from_secs(1)), [codex]);
        assert_eq!(
            shown(Duration::from_mins(90)),
            [],
            "what was heard goes once its windows reset"
        );
    }

    #[test]
    fn the_tray_s_click_before_luned_answers_goes_once_it_does() {
        let (mut app, _inbox, _state) = test_app(80, 8);
        let worktree = WorktreeId::of(100).unwrap();
        let going = peers::Goes {
            on: Machine::Local,
            project: lune_domain::projects::ProjectId::of(1).unwrap(),
            worktree,
            view: None,
        };
        let now = Moment::now();
        app.handle_at(Event::Goes(going.clone()), now);
        assert!(app.viewed().is_none(), "nothing is listed to go to yet");
        assert_eq!(app.unheard_goes, Some(going));
        app.handle_at(Event::Daemon(Ok(busy_host(2, "fix"))), now);
        assert_eq!(app.unheard_goes, None);
        assert_eq!(app.viewed().map(Viewed::worktree), Some(worktree));
    }

    #[cfg(feature = "voice")]
    #[test]
    fn hearing_a_voice_peer_clears_no_reader_and_leaves_other_toasts() {
        let (mut app, _inbox, state) = test_app(80, 20);
        let now = Moment::now();
        let voiced = voiced::VOICE.expect("voice feature is enabled");

        app.handle_at(
            Event::Notice(Level::Error, Said::new("kept".to_owned()).unwrap()),
            now,
        );
        app.handle_at(Event::Standing(Standing::NoReader), now);
        assert_eq!(
            app.sidebar
                .notices()
                .toasts()
                .next()
                .and_then(Notice::standing),
            Some(Standing::NoReader)
        );

        let socket = state.path().join(peers::VOICE_SOCKET);
        app.handle_at(
            Event::VoicePeers(peers::VoiceHeard::Peering(voiced, socket)),
            now,
        );
        assert_eq!(app.sidebar.notices().newest(), Some("kept"));
        assert!(!app.sidebar.unsay(Standing::NoReader));
    }

    #[cfg(feature = "voice")]
    #[test]
    fn only_hearing_dictation_holds_aloud_and_releases_when_it_ends_wrong() {
        let (mut app, _inbox, state) = test_app(80, 20);
        let now = Moment::now();
        let voiced = voiced::VOICE.expect("voice feature is enabled");

        let socket = state.path().join(peers::VOICE_SOCKET);
        let (holder_events, holder_heard) = events();
        peers::listening_voice(voiced, &socket, &holder_events).expect("voice holder listens");
        let mut peers = peers::VoicePeers::default();

        app.handle_at(
            Event::VoicePeers(peers::VoiceHeard::Peering(voiced, socket)),
            now,
        );

        let drain_peer = |peers: &mut peers::VoicePeers| {
            while let Ok(event) = holder_heard.try_recv() {
                if let Event::VoicePeers(peers::VoiceHeard::Peer(_, number, peered)) = event {
                    peers.heard(number, peered);
                }
            }
        };

        lune_waits::eventually("peer connects to voice holder", || {
            let event = holder_heard.try_recv().ok()?;
            if let Event::VoicePeers(peers::VoiceHeard::Peer(_, number, peered)) = event {
                let came = matches!(peered, peers::VoicePeered::Came(_));
                peers.heard(number, peered);
                return came.then_some(());
            }
            None
        });

        app.give(
            SplitSide::Session(ViewMode::Insert),
            Some(Over::Dictation(
                Dictation::fetching(NonZeroU64::MIN, 0),
                Where::Session(None),
            )),
            now.system,
        );
        app.give(
            SplitSide::Session(ViewMode::Insert),
            Some(Over::Dictation(
                Dictation::wrong(NonZeroU64::MIN, "no mic"),
                Where::Session(None),
            )),
            now.system,
        );
        lune_waits::never("non-hearing dictation holds playback", || {
            drain_peer(&mut peers);
            peers.dictating().then_some(())
        });

        let (listening, _stop) = speech::Listening::new();
        let hearing = Dictation::hearing(
            NonZeroU64::MIN,
            listening,
            Skills::Found(Vec::new()),
            dictation::Stopping::Writes,
            false,
            now.steady,
        );
        app.give(
            SplitSide::Session(ViewMode::Insert),
            Some(Over::Dictation(hearing, Where::Session(None))),
            now.system,
        );
        lune_waits::eventually("holder learns peer is dictating", || {
            drain_peer(&mut peers);
            peers.dictating().then_some(())
        });

        app.handle_at(
            Event::Spoken {
                number: NonZeroU64::MIN,
                spoken: Spoken::Ended(Err("no microphone".to_owned())),
            },
            now,
        );
        let Some(Over::Dictation(dictation, _)) = &app.over else {
            panic!("wrong dictation box should remain open");
        };
        assert!(!dictation.hearing_now());
        lune_waits::eventually("holder learns peer stopped dictating", || {
            drain_peer(&mut peers);
            (!peers.dictating()).then_some(())
        });
    }

    #[cfg(not(feature = "voice"))]
    #[test]
    fn a_voiceless_lune_opens_dictation_wrong_and_leaves_voice_unclaimed() {
        let (mut app, _inbox, state) = test_app(80, 20);
        let now = Moment::now();

        let going = peers::Goes {
            on: Machine::Local,
            project: lune_domain::projects::ProjectId::of(1).unwrap(),
            worktree: WorktreeId::of(100).unwrap(),
            view: None,
        };
        app.handle_at(Event::Goes(going), now);
        app.handle_at(Event::Daemon(Ok(busy_host(1, "work"))), now);
        app.give(SplitSide::Session(ViewMode::Insert), None, now.system);
        assert!(app.dictate(now));
        let Some(Over::Dictation(dictation, _)) = &app.over else {
            panic!("dictation box did not open");
        };
        assert_eq!(dictation.number(), NonZeroU64::MIN);
        assert!(!dictation.turning());
        assert!(!dictation.hearing_now());
        assert!(app.speech.is_none());
        assert!(app.fetching.is_none());
        assert!(app.aloud.is_none());

        let folder = luned::folder::make(&state.path().join("lune")).unwrap();
        let lock = std::fs::File::create(folder.path().join("alerts.lock")).unwrap();
        app.handle_at(
            Event::Peers(peers::Heard::Holding(peers::Held::Folder(lock, folder))),
            now,
        );
        assert!(app.desktop.holds_lock());
        assert!(!app.desktop.reads_aloud());
        assert!(!app.desktop.reads());
        assert_eq!(app.aloud_shown(), None);
        assert!(app.read_aloud());
        assert!(app.stop_aloud());
    }

    fn painted_text(buffer: &Buffer) -> Vec<String> {
        let area = buffer.area;
        (area.top()..area.bottom())
            .map(|y| {
                (area.left()..area.right())
                    .map(|x| buffer[(x, y)].symbol())
                    .collect()
            })
            .collect()
    }

    fn noticed_at(
        app: &mut App,
        _terminal: &mut TestTerminal,
        level: Level,
        said: &str,
        now: Moment,
    ) {
        app.handle_at(
            Event::Notice(level, Said::new(said.to_owned()).unwrap()),
            now,
        );
    }

    #[test]
    fn notices_toast_over_the_views_top_right_corner_and_fade_by_level() {
        let (mut terminal, _written) = test_terminal(100, 24);
        let (mut app, _inbox, _state) = test_app(100, 24);
        let logged = app.sidebar.notices().log().len();
        let now = Moment::now();
        noticed_at(&mut app, &mut terminal, Level::Error, "width: denied", now);
        noticed_at(
            &mut app,
            &mut terminal,
            Level::Info,
            "nothing needs you",
            now,
        );
        let (sidebar, right, _) = app.areas();

        let buffer = painted_buffer(&mut app, 100, 24, now);
        let (info_x, info_y) = find_text(&buffer, "─ info ");
        let (error_x, error_y) = find_text(&buffer, "─ error ");
        assert_eq!(info_y, right.y, "the newest toast is on top");
        assert!(error_y > info_y, "older toasts stack below");
        let (said_x, _) = find_text(&buffer, "width: denied");
        assert!(said_x > sidebar.right(), "no notice shows in the sidebar");
        assert!(
            info_x > right.x + right.width / 2 && error_x > right.x + right.width / 2,
            "toasts sit in the right half of the views"
        );

        app.tick(now + Level::Info.shows() - Duration::from_millis(1));
        let text = painted_text(&painted_buffer(&mut app, 100, 24, now)).join("\n");
        assert!(text.contains("nothing needs you"), "{text}");
        let faded = now + Level::Info.shows();
        app.tick(faded);
        let text = painted_text(&painted_buffer(&mut app, 100, 24, faded)).join("\n");
        assert!(!text.contains("nothing needs you"), "info fades: {text}");
        assert!(
            text.contains("width: denied"),
            "an error shows longer: {text}"
        );
        let faded = now + Level::Error.shows();
        app.tick(faded);
        let text = painted_text(&painted_buffer(&mut app, 100, 24, faded)).join("\n");
        assert!(
            !text.contains("width: denied"),
            "an error fades too: {text}"
        );
        assert_eq!(app.sidebar.notices().log().len(), logged + 2);
    }

    #[test]
    fn the_log_opens_filters_yanks_and_closes_from_its_commands() {
        let (mut terminal, _written) = test_terminal(100, 24);
        let (mut app, _inbox, _state) = test_app(100, 24);
        let logged = app.sidebar.notices().log().len();
        let now = Moment::now();
        noticed_at(&mut app, &mut terminal, Level::Warn, "folds: unread", now);
        noticed_at(&mut app, &mut terminal, Level::Error, "width: denied", now);
        noticed_at(
            &mut app,
            &mut terminal,
            Level::Info,
            "nothing needs you",
            now,
        );
        let later = now + Level::Info.shows();
        app.tick(later);
        let toasts: Vec<&str> = app.sidebar.notices().toasts().map(Notice::text).collect();
        assert_eq!(toasts, ["width: denied", "folds: unread"]);

        app.follow(Asked::Log(LogCommand::Open), later);
        let text = painted_text(&painted_buffer(&mut app, 100, 24, later)).join("\n");
        let counted = format!("{} notices", logged + 3);
        for said in [
            "nothing needs you",
            "width: denied",
            "folds: unread",
            counted.as_str(),
        ] {
            assert!(text.contains(said), "the log shows {said:?}: {text}");
        }
        let yanked = |app: &mut App| match app.clip_pending.take() {
            Some(Clip::Excerpt(excerpt)) => excerpt.to_string(),
            other => panic!("nothing yanked: {other:?}"),
        };
        press_key(
            &mut app,
            &mut terminal,
            KeyCode::Char('y'),
            KeyModifiers::NONE,
            later,
        );
        let entry = yanked(&mut app);
        assert!(entry.ends_with(" info nothing needs you"), "{entry}");
        assert!(!entry.contains('\n'), "{entry}");

        press_key(
            &mut app,
            &mut terminal,
            KeyCode::Char('e'),
            KeyModifiers::NONE,
            later,
        );
        let text = painted_text(&painted_buffer(&mut app, 100, 24, later)).join("\n");
        assert!(text.contains("Log · errors"), "{text}");
        assert!(!text.contains("nothing needs you"), "{text}");
        app.follow(Asked::Log(LogCommand::Yank), later);
        assert!(yanked(&mut app).ends_with(" error width: denied"));

        press_key(
            &mut app,
            &mut terminal,
            KeyCode::Esc,
            KeyModifiers::NONE,
            later,
        );
        assert!(app.log.is_none(), "Esc closes the log");
        app.follow(Asked::Log(LogCommand::Yank), later);
        let whole: Vec<String> = yanked(&mut app).lines().map(str::to_owned).collect();
        assert_eq!(whole.len(), logged + 3, "{whole:?}");
        assert!(whole[0].ends_with(" info nothing needs you"), "{whole:?}");
        assert!(whole[2].ends_with(" warn folds: unread"), "{whole:?}");

        app.follow(Asked::Log(LogCommand::Open), later);
        assert!(app.log.is_some());
        app.follow(Asked::Log(LogCommand::Close), later);
        assert!(app.log.is_none(), "Log: close closes it");

        app.follow(Asked::Log(LogCommand::Dismiss), later);
        let toasts: Vec<&str> = app.sidebar.notices().toasts().map(Notice::text).collect();
        assert_eq!(toasts, ["folds: unread"], "dismiss takes the newest toast");
    }

    #[test]
    fn the_log_opens_only_where_it_fits_and_closes_when_the_views_shrink_past_it() {
        let (mut app, _inbox, _state) = test_app(100, 24);
        let now = Moment::now();
        let newest = |app: &App| {
            let toast = app.sidebar.notices().toasts().next();
            toast.map(|toast| (toast.level(), toast.text().to_owned()))
        };

        app.follow(Asked::Log(LogCommand::Open), now);
        assert!(app.log.is_some());
        let resize = Event::Input(Input::Resize(40, 24));
        app.handle_at(resize, now);
        assert!(app.log.is_none(), "a log with no room closes");
        assert!(!matches!(app.holder(), Holder::Log(_)));
        assert_eq!(newest(&app), Some((Level::Info, LOG_NO_ROOM.to_owned())));

        app.sidebar.dismiss_every_notice();
        app.follow(Asked::Log(LogCommand::Open), now);
        assert!(app.log.is_none(), "no log opens where it cannot show");
        assert_eq!(newest(&app), Some((Level::Info, LOG_NO_ROOM.to_owned())));
        let text = painted_text(&painted_buffer(&mut app, 40, 24, now)).join("\n");
        assert!(text.contains("─ info "), "the toast says why: {text}");
    }

    #[test]
    fn the_open_log_holds_paste_and_focus_rather_than_the_view_beneath() {
        let (mut terminal, _written) = test_terminal(80, 24);
        let (mut app, _inbox, _state) = test_app(80, 24);
        let now = Moment::now();
        app.handle_at(Event::Daemon(Ok(busy_host(2, "work"))), now);
        app.go_home(&Machine::Local, ProjectId::of(1).unwrap(), now.system);
        app.give(SplitSide::Session(ViewMode::Insert), None, now.system);
        assert!(matches!(app.holder(), Holder::Terminal(_)));
        let paste = |app: &mut App, _terminal: &mut TestTerminal, said: &str| {
            let input = Event::Input(Input::Paste(said.to_owned()));
            app.handle_at(input, now);
        };

        app.follow(Asked::Log(LogCommand::Open), now);
        paste(&mut app, &mut terminal, "hidden");
        assert!(matches!(app.holder(), Holder::Log(Beneath::Terminal)));
        assert_eq!(app.reported, Reported::Unfocused, "the view is not focused");
        assert!(
            !home_prompt_text(&mut app, now.system).contains("hidden"),
            "a paste lands nowhere under the log"
        );
        press_key(&mut app, &mut terminal, LEFT.0, LEFT.1, now);
        assert!(matches!(app.holder(), Holder::Log(Beneath::Sidebar)));
        press_key(&mut app, &mut terminal, RIGHT.0, RIGHT.1, now);
        assert!(matches!(app.holder(), Holder::Log(Beneath::Terminal)));

        press_key(
            &mut app,
            &mut terminal,
            KeyCode::Esc,
            KeyModifiers::NONE,
            now,
        );
        assert!(matches!(app.holder(), Holder::Terminal(ViewMode::Normal)));
        press_key(
            &mut app,
            &mut terminal,
            KeyCode::Char('i'),
            KeyModifiers::NONE,
            now,
        );
        paste(&mut app, &mut terminal, "shown");
        assert!(matches!(app.holder(), Holder::Terminal(ViewMode::Insert)));
        assert_eq!(app.reported, Reported::Focused);
        let prompt = home_prompt_text(&mut app, now.system);
        assert!(
            prompt.contains("shown") && !prompt.contains("hidden"),
            "{prompt}"
        );
    }

    #[test]
    fn take_over_notice_names_the_step_and_skill() {
        let summary =
            |step_number, stage_label: &str, stage_skill: Option<&str>| luned::api::FlowSummary {
                worktree: 1,
                flow_name: "default".to_owned(),
                mode: luned::api::FlowMode::Unattended.into(),
                harness: luned::api::Harness::ClaudeCode.into(),
                step_number,
                step_total: 5,
                stage_label: stage_label.to_owned(),
                badge: "paused".to_owned(),
                badge_kind: luned::api::FlowBadgeKind::Paused.into(),
                pause_reason: Some(luned::api::FlowPauseReason::UserPaused.into()),
                detail: Some("paused".to_owned()),
                active_view: None,
                resume_session: None,
                controls: vec![luned::api::FlowControl::Resume.into()],
                past_steps: Vec::new(),
                stage_skill: stage_skill.map(str::to_owned),
                stage_skills: stage_skill
                    .map(|skill| vec![skill.to_owned()])
                    .unwrap_or_default(),
                taken_over: true,
                notice_dismissed: false,
                status: None,
                step_limits: None,
                stopping_for_take_over: false,
                landing: false,
                since_secs: None,
            };
        assert_eq!(
            take_over_notice(&summary(
                3,
                "illegal-states",
                Some("make-illegal-states-unrepresentable")
            ))
            .as_deref(),
            Ok("ship: took over step 3/5 illegal-states \
                 (skill make-illegal-states-unrepresentable)")
        );
        assert_eq!(
            take_over_notice(&summary(1, "implement", None)).as_deref(),
            Ok("ship: took over step 1/5 implement")
        );

        let mut stopping = summary(2, "tigerstyle", Some("tigerstyle"));
        stopping.badge = "2/5 takeover".to_owned();
        stopping.badge_kind = luned::api::FlowBadgeKind::Running.into();
        stopping.pause_reason = None;
        stopping.taken_over = false;
        stopping.stopping_for_take_over = true;
        assert_eq!(
            take_over_notice(&stopping).as_deref(),
            Ok("ship: stopping step 2/5 tigerstyle (skill tigerstyle) for takeover")
        );

        let mut plain_running = stopping;
        plain_running.stopping_for_take_over = false;
        assert!(take_over_notice(&plain_running).is_err());

        let mut not_taken = summary(1, "implement", None);
        not_taken.taken_over = false;
        assert!(take_over_notice(&not_taken).is_err());

        let mut multi = summary(2, "review", None);
        multi.stage_skills = vec![
            "thermo-nuclear-review".to_owned(),
            "tigerstyle".to_owned(),
            "make-illegal-states-unrepresentable".to_owned(),
        ];
        assert_eq!(
            take_over_notice(&multi).as_deref(),
            Ok(
                "ship: took over step 2/5 review (skills thermo-nuclear-review, tigerstyle, \
                 make-illegal-states-unrepresentable)"
            )
        );

        let blank_skill = summary(2, "illegal-states", Some(" "));
        assert!(take_over_notice(&blank_skill).is_err());

        let control_label = summary(2, "\x07", None);
        assert!(take_over_notice(&control_label).is_err());
    }

    #[test]
    fn a_flow_started_past_the_limit_says_it_is_queued_and_why() {
        let started = |status| luned::api::FlowSummary {
            worktree: 1,
            flow_name: "default".to_owned(),
            mode: luned::api::FlowMode::Unattended.into(),
            harness: luned::api::Harness::ClaudeCode.into(),
            step_number: 1,
            step_total: 2,
            stage_label: "review".to_owned(),
            badge: "queued".to_owned(),
            badge_kind: luned::api::FlowBadgeKind::Running.into(),
            detail: Some(
                "#2 in the queue: this machine runs 4 flows, at its limit of 4".to_owned(),
            ),
            status: Some(status),
            ..luned::api::FlowSummary::default()
        };
        assert_eq!(
            queued_note(&started(luned::api::flow_summary::Status::Queued(()))).as_deref(),
            Some("flow queued, #2 in the queue: this machine runs 4 flows, at its limit of 4")
        );
        assert_eq!(
            queued_note(&started(luned::api::flow_summary::Status::Running(()))),
            None
        );
    }

    #[test]
    fn flow_transition_suppresses_dismissed_pauses_and_alerts_on_re_pause() {
        let row = |status: flows::FlowStatus, detail: Option<&str>| rows::FlowRow {
            flow_name: flows::FlowLabel::parse("flow name", "default").unwrap(),
            mode: FlowMode::Unattended,
            step: flows::StepAt::of(1, 5).unwrap(),
            stage_label: flows::FlowLabel::parse("stage label", "implement").unwrap(),
            stage_skills: None,
            badge: "step failed".to_owned(),
            status,
            detail: detail.map(str::to_owned),
            active_view: None,
            resume_session: None,
            controls: Vec::new(),
            step_limits: None,
            landing: false,
            since: None,
        };
        let paused = |taken_over: bool, notice_dismissed: bool| flows::FlowStatus::Paused {
            reason: flows::PauseReason::StepFailed,
            taken_over,
            notice_dismissed,
        };
        let running_state = FlowState::of(flows::FlowStatus::Running, None);
        let shown_row = row(paused(false, false), Some("step failed"));
        let shown_state = FlowState::of(shown_row.status, shown_row.detail.as_deref());
        let dismissed_row = row(paused(false, true), Some("step failed"));
        let dismissed_state = FlowState::of(dismissed_row.status, dismissed_row.detail.as_deref());

        assert_eq!(
            flow_transition(Some(&running_state), "feat", &shown_row, &shown_state),
            Some(FlowTransition::Paused {
                name: "feat".to_owned(),
                badge: "step failed".to_owned(),
                detail: "step failed".to_owned(),
            })
        );
        assert_eq!(
            flow_transition(Some(&shown_state), "feat", &shown_row, &shown_state),
            None
        );
        assert_eq!(
            flow_transition(None, "feat", &dismissed_row, &dismissed_state),
            None
        );
        assert_eq!(
            flow_transition(Some(&shown_state), "feat", &dismissed_row, &dismissed_state),
            None
        );
        assert_eq!(
            flow_transition(Some(&dismissed_state), "feat", &shown_row, &shown_state),
            Some(FlowTransition::Paused {
                name: "feat".to_owned(),
                badge: "step failed".to_owned(),
                detail: "step failed".to_owned(),
            }),
            "a fresh pause after a dismissed pause alerts even when its detail matches"
        );
        let taken_row = row(paused(true, false), Some("you took over"));
        let taken_state = FlowState::of(taken_row.status, taken_row.detail.as_deref());
        assert_eq!(
            flow_transition(Some(&shown_state), "feat", &taken_row, &taken_state),
            None
        );
        let another_row = row(paused(false, false), Some("another failure"));
        let another_state = FlowState::of(another_row.status, another_row.detail.as_deref());
        assert_eq!(
            flow_transition(Some(&shown_state), "feat", &another_row, &another_state),
            Some(FlowTransition::Paused {
                name: "feat".to_owned(),
                badge: "step failed".to_owned(),
                detail: "another failure".to_owned(),
            })
        );
    }

    #[test]
    fn unfocused_app_or_non_terminal_holder_drops_pane_copies() {
        let (mut app, _inbox, _state) = test_app(80, 24);
        let now = Moment::now();
        app.handle_at(Event::Daemon(Ok(busy_host(2, "work"))), now);
        app.go_home(&Machine::Local, ProjectId::of(1).unwrap(), now.system);
        app.give(SplitSide::Session(ViewMode::Insert), None, now.system);
        assert!(matches!(app.holder(), Holder::Terminal(_)));

        let excerpt = Excerpt::of("from pane".to_owned()).unwrap();
        assert!(matches!(
            app.heed_seen_copy(Heeded::Copy(excerpt.clone())),
            Heeded::Copy(ref kept) if &**kept == "from pane"
        ));

        let _ = app.focus_window(false);
        assert!(matches!(
            app.heed_seen_copy(Heeded::Copy(excerpt.clone())),
            Heeded::Quiet
        ));

        let _ = app.focus_window(true);
        assert!(matches!(
            app.heed_seen_copy(Heeded::Copy(excerpt.clone())),
            Heeded::Copy(ref kept) if &**kept == "from pane"
        ));

        app.give(SplitSide::Sidebar(SidebarSide::Pinned), None, now.system);
        assert!(matches!(
            app.heed_seen_copy(Heeded::Copy(excerpt.clone())),
            Heeded::Quiet
        ));

        app.give(SplitSide::Session(ViewMode::Insert), None, now.system);
        app.follow(Asked::Log(LogCommand::Open), now);
        assert!(matches!(app.holder(), Holder::Log(Beneath::Terminal)));
        assert!(matches!(
            app.heed_seen_copy(Heeded::Copy(excerpt.clone())),
            Heeded::Quiet
        ));

        app.follow(Asked::Log(LogCommand::Close), now);
        assert!(matches!(app.holder(), Holder::Terminal(_)));
        assert!(matches!(
            app.heed_seen_copy(Heeded::Copy(excerpt)),
            Heeded::Copy(ref kept) if &**kept == "from pane"
        ));
    }

    fn test_brief(session: &str) -> brief::Brief {
        let session = lune_domain::names::SessionName::parse(session).unwrap();
        let note = brief::Note {
            on: Machine::Local,
            session: session.clone(),
            view: ViewKey::terminal(1).key(),
            name: "claude".to_owned(),
            status: "idle".to_owned(),
            since: None,
            branch: None,
            cwd: "/w/lune".to_owned(),
            transcript: brief::Transcript::Unnamed,
        };
        brief::Brief::new(brief::Over::Session(Machine::Local, session), vec![note]).unwrap()
    }

    fn test_issue_repository() -> issue::Repository {
        issue::Repository {
            on: Machine::Local,
            dir: Dir::parse("/w/lune").unwrap(),
            home: "/w/lune".to_owned(),
            name: "lune".to_owned(),
        }
    }

    fn test_remote(name: &str, repo: &str) -> luned::issues::Remote {
        luned::issues::Remote {
            name: Said::new(name.to_owned()).unwrap(),
            on: OnGitHub::parse(repo).unwrap(),
        }
    }

    fn test_listed_remotes(name: &str, repo: &str) -> ListedRemotes {
        ListedRemotes::Found {
            remotes: luned::issues::NonEmptyRemotes::try_new(vec![test_remote(name, repo)])
                .unwrap(),
            gh_user: None,
        }
    }

    fn test_draft() -> DraftIssue {
        DraftIssue::new("Broken routing", "Details here.", None).unwrap()
    }

    fn two_project_host() -> Host {
        use luned::api::{self, projects};
        let project = |id: u64, name: &str, dir: &str, worktree_id: u64| api::Project {
            id,
            name: name.to_owned(),
            dir: dir.to_owned(),
            missing: false,
            holds: Some(api::project::Holds::Clone(api::project::Clone {
                worktrees: vec![api::Worktree {
                    id: worktree_id,
                    name: "main".to_owned(),
                    folder: dir.to_owned(),
                    seen: Some(api::worktree::Seen::Unread(())),
                    terminals: Vec::new(),
                    tabs: Vec::new(),
                    ..api::Worktree::default()
                }],
                listing: None,
            })),
        };
        Host {
            projects: Some(api::Projects {
                held: Some(projects::Held::Kept(projects::Kept {
                    projects: vec![
                        project(1, "lune", "/w/lune", 100),
                        project(2, "mux", "/w/mux", 200),
                    ],
                    version: None,
                })),
            }),
            ..Host::default()
        }
    }

    #[test]
    fn a_light_terminal_paints_the_frame_in_light_moonlight() {
        let mut app = App::new(100, 24);
        let now = Moment::now();
        app.handle_at(Event::Daemon(Ok(busy_host(2, "work"))), now);
        let dark = painted_buffer(&mut app, 100, 24, now);
        let worn = |buffer: &Buffer| -> HashSet<ratatui::style::Color> {
            buffer
                .content()
                .iter()
                .flat_map(|cell| [cell.fg, cell.bg])
                .filter(|colour| matches!(colour, ratatui::style::Color::Rgb(..)))
                .collect()
        };
        let dark_worn = worn(&dark);
        assert!(dark_worn.contains(&moonlight::TEXT));
        assert!(
            dark_worn
                .iter()
                .all(|colour| moonlight::all().contains(colour))
        );

        let white = answers::Rgb {
            r: 0xff,
            g: 0xff,
            b: 0xff,
        };
        assert!(
            app.answered(Answer::Background(white)),
            "a light background repaints the frame"
        );
        assert!(!app.answered(Answer::Background(white)));
        let light = painted_buffer(&mut app, 100, 24, now);
        let light_colours = lune_protocol::moonlight::LIGHT
            .all()
            .map(moonlight::colour_of);
        let light_worn = worn(&light);
        assert!(light_worn.contains(&moonlight::colour_of(lune_protocol::moonlight::LIGHT.text)));
        assert!(
            light_worn
                .iter()
                .all(|colour| light_colours.contains(colour)),
            "{light_worn:?}"
        );
        for (dark_cell, light_cell) in dark.content().iter().zip(light.content()) {
            assert_eq!(dark_cell.symbol(), light_cell.symbol());
            assert_eq!(dark_cell.modifier, light_cell.modifier);
        }

        assert!(app.answered(Answer::Background(answers::Rgb {
            r: 0x1c,
            g: 0x1b,
            b: 0x29,
        })));
        assert_eq!(painted_buffer(&mut app, 100, 24, now), dark);
    }

    #[test]
    fn no_color_paints_no_moonlight_colour() {
        let mut app = App::new(100, 24);
        let now = Moment::now();
        app.handle_at(Event::Daemon(Ok(busy_host(2, "work"))), now);
        app.appearance = moonlight::Appearance::Colourless;
        let buffer = painted_buffer(&mut app, 100, 24, now);
        assert!(
            buffer
                .content()
                .iter()
                .all(|cell| !matches!(cell.fg, ratatui::style::Color::Rgb(..))
                    && !matches!(cell.bg, ratatui::style::Color::Rgb(..))),
            "NO_COLOR leaves lune's own colours off"
        );
        assert!(
            buffer
                .content()
                .iter()
                .any(|cell| cell.modifier.contains(Modifier::REVERSED)),
            "NO_COLOR keeps the lit rows in reverse"
        );
    }

    #[test]
    fn headless_app_handles_events_and_records_effects_without_terminal_watcher_or_thread() {
        let mut app = App::new(80, 24);
        assert!(app.take_effects().is_empty());

        app.handle(Event::Daemon(Ok(busy_host(2, "work"))));
        assert!(
            app.take_effects().is_empty(),
            "receiving a local daemon host with no review pane emits no IO effects"
        );

        app.handle(Event::Answered(Answer::Turned(answers::Theme::Dark)));
        let effects = app.take_effects();
        assert!(
            matches!(
                effects.as_slice(),
                [Effect::WriteTerminal(write)] if write.as_bytes() == answers::TURNED
            ),
            "theme turn emits terminal query bytes through the effects sink: {effects:?}"
        );

        let excerpt = Excerpt::of("headless copy".to_owned()).unwrap();
        app.follow(Asked::CopyText(excerpt), Moment::now());
        app.handle(Event::Notice(
            Level::Info,
            Said::new("flush".to_owned()).unwrap(),
        ));
        let effects = app.take_effects();
        let written: Vec<&[u8]> = effects
            .iter()
            .filter_map(|effect| match effect {
                Effect::WriteTerminal(write) => Some(write.as_bytes()),
                _ => None,
            })
            .collect();
        assert_eq!(written.len(), 1, "copy emits one OSC 52 write: {effects:?}");
        assert!(
            written[0].starts_with(b"\x1b]52;c;"),
            "copy emits OSC 52 bytes"
        );
        assert_eq!(app.copies.excerpt(), Some("headless copy"));

        let menu = MenuId::of(7);
        let dir = Dir::parse("/w/lune").unwrap();
        app.follow(
            Asked::Prunes {
                menu,
                on: Machine::Local,
                dir: dir.clone(),
            },
            Moment::now(),
        );
        app.follow(
            Asked::Close {
                on: Machine::Local,
                act: Act::View(ViewKey::terminal(1)),
                ticket: 42,
            },
            Moment::now(),
        );
        let effects = app.take_effects();
        assert_eq!(effects.len(), 2, "{effects:?}");
        assert!(
            matches!(
                &effects[0],
                Effect::Prunes { menu: id, on: Machine::Local, dir: d } if *id == menu && *d == dir
            ),
            "{effects:?}"
        );
        assert!(
            matches!(
                &effects[1],
                Effect::Close {
                    on: Machine::Local,
                    ticket: 42,
                    ..
                }
            ),
            "{effects:?}"
        );
    }

    #[test]
    fn numbered_overlay_replies_route_to_their_request_and_drop_stale_numbers() {
        let mut app = App::new(100, 24);
        let now = Moment::now();
        app.handle_at(Event::Daemon(Ok(two_project_host())), now);
        let _ = app.take_effects();

        app.follow(Asked::Brief(test_brief("lune")), now);
        let first_brief = match app.take_effects().as_slice() {
            [Effect::Brief { number, .. }] => *number,
            other => panic!("expected Effect::Brief, got {other:?}"),
        };
        app.handle_at(
            Event::Briefed {
                number: BriefId::of(99),
                written: brief::Written::ok(None, "stale brief".to_owned()),
            },
            now,
        );
        assert!(
            matches!(&app.over, Some(Over::Brief(briefing)) if briefing.turning()),
            "stale Briefed reply is dropped"
        );

        app.follow(Asked::Brief(test_brief("mux")), now);
        let effects = app.take_effects();
        let second_brief = match effects.as_slice() {
            [Effect::CancelBrief(canceled), Effect::Brief { number, .. }]
                if *canceled == first_brief =>
            {
                *number
            }
            other => panic!("expected CancelBrief({first_brief:?}) then new Brief, got {other:?}"),
        };
        assert_ne!(first_brief, second_brief);

        app.handle_at(
            Event::Briefed {
                number: first_brief,
                written: brief::Written::ok(None, "from superseded brief".to_owned()),
            },
            now,
        );
        assert!(
            matches!(&app.over, Some(Over::Brief(briefing)) if briefing.turning()),
            "reply for superseded brief number is dropped"
        );

        app.handle_at(
            Event::Briefed {
                number: second_brief,
                written: brief::Written::ok(None, "current brief text".to_owned()),
            },
            now,
        );
        assert!(
            matches!(&app.over, Some(Over::Brief(briefing)) if !briefing.turning()),
            "matching Briefed reply completes the active brief"
        );
        let screen = painted_text(&painted_buffer(&mut app, 100, 24, now)).join("\n");
        assert!(screen.contains("current brief text"), "{screen}");
        assert!(!screen.contains("superseded"), "{screen}");

        app.open_issue(test_issue_repository(), now.system);
        let issue_number = match app.take_effects().as_slice() {
            [Effect::IssueRemotes { number, .. }] => *number,
            other => panic!("expected Effect::IssueRemotes, got {other:?}"),
        };
        app.handle_at(
            Event::Remotes {
                number: IssueId::of(99),
                remotes: Ok(test_listed_remotes("origin", "me/stale")),
            },
            now,
        );
        assert!(
            matches!(&app.over, Some(Over::Issue(issue)) if issue.turning()),
            "stale Remotes reply is dropped"
        );

        app.handle_at(
            Event::Remotes {
                number: issue_number,
                remotes: Ok(test_listed_remotes("origin", "lorenzolfm/lune")),
            },
            now,
        );
        assert!(
            matches!(&app.over, Some(Over::Issue(issue)) if !issue.turning()),
            "matching Remotes reply populates the active Issue overlay"
        );

        app.handle_at(Event::Input(Input::Paste("broken routing".to_owned())), now);
        app.handle_at(
            Event::Input(Input::Key(KeyEvent::new(
                KeyCode::Enter,
                KeyModifiers::NONE,
            ))),
            now,
        );
        assert!(
            matches!(&app.over, Some(Over::Issue(issue)) if issue.writing()),
            "first Enter starts drafting instead of filing"
        );
        let attempt = match app.take_effects().as_slice() {
            [Effect::DraftIssue(drafting)]
                if drafting.number() == issue_number
                    && drafting.words() == "broken routing"
                    && *drafting.to() == OnGitHub::parse("lorenzolfm/lune").unwrap() =>
            {
                drafting.attempt()
            }
            other => panic!("Enter emits DraftIssue through the effects sink: {other:?}"),
        };
        app.handle_at(
            Event::Drafted {
                number: issue_number,
                attempt,
                drafted: Ok(test_draft()),
            },
            now,
        );
        assert!(
            matches!(&app.over, Some(Over::Issue(issue)) if !issue.writing()),
            "matching Drafted reply opens review"
        );
        app.handle_at(
            Event::Input(Input::Key(KeyEvent::new(
                KeyCode::Enter,
                KeyModifiers::NONE,
            ))),
            now,
        );
        assert!(app.over.is_none(), "filing closes the Issue overlay");
        let effects = app.take_effects();
        assert!(
            matches!(
                effects.as_slice(),
                [Effect::FileIssue(prepared)]
                    if prepared.number() == issue_number
                        && prepared.words() == "broken routing"
                        && *prepared.to() == OnGitHub::parse("lorenzolfm/lune").unwrap()
            ),
            "Enter in review emits FileIssue through the effects sink: {effects:?}"
        );

        let open_projects = || {
            let (code, modifiers) = crate::actions::PROJECTS;
            Event::Input(Input::Key(KeyEvent::new(code, modifiers)))
        };
        app.handle_at(open_projects(), now);
        let first_picker = match &app.over {
            Some(Over::Picker(picker)) => picker.number(),
            other => panic!("expected Picker overlay, got {other:?}"),
        };
        let _ = app.take_effects();

        app.handle_at(
            Event::Input(Input::Key(KeyEvent::new(KeyCode::Esc, KeyModifiers::NONE))),
            now,
        );
        assert!(app.over.is_none());
        app.handle_at(open_projects(), now);
        let second_picker = match &app.over {
            Some(Over::Picker(picker)) => picker.number(),
            other => panic!("expected second Picker overlay, got {other:?}"),
        };
        assert_ne!(first_picker, second_picker);
        let picker_asks: Vec<(u64, u64)> = app
            .take_effects()
            .into_iter()
            .filter_map(|effect| match effect {
                Effect::Picker {
                    number,
                    ask: picker::Ask::Repositories { ask, .. },
                } => Some((number, ask)),
                _ => None,
            })
            .collect();
        let &(asked_picker, repo_ask) = picker_asks
            .first()
            .expect("Projects picker emits a Repositories ask");
        assert_eq!(asked_picker, second_picker);

        let _ = painted_buffer(&mut app, 100, 24, now);
        app.pacing = Pacing::Drawn {
            dirty: false,
            painted: Box::new(Painted {
                at: now,
                cadence: Cadence::default(),
                sidebar_view: app.sidebar.view(),
                status_bar: app.status_bar_snapshot(now.system),
            }),
        };

        let stale_found = picker::Heard::Repositories {
            on: Machine::Local,
            ask: repo_ask,
            found: Err("stale repositories error".to_owned()),
        };
        app.handle_at(
            Event::Picker {
                number: first_picker,
                heard: stale_found,
            },
            now,
        );
        assert!(
            app.pacing.clean().is_some(),
            "stale Picker reply is dropped without dirtying"
        );

        let current_found = picker::Heard::Repositories {
            on: Machine::Local,
            ask: repo_ask,
            found: Err("fresh repositories error".to_owned()),
        };
        app.handle_at(
            Event::Picker {
                number: second_picker,
                heard: current_found,
            },
            now,
        );
        assert!(
            app.pacing.clean().is_none(),
            "matching Picker reply reaches the active picker and marks dirty"
        );
    }

    #[test]
    fn ask_and_work_replies_route_between_overlay_and_homes_and_drop_stale_numbers() {
        let mut app = App::new(100, 24);
        let now = Moment::now();
        app.handle_at(Event::Daemon(Ok(two_project_host())), now);
        let _ = app.take_effects();

        app.go_home(&Machine::Local, ProjectId::of(1).unwrap(), now.system);
        app.give(SplitSide::Session(ViewMode::Insert), None, now.system);
        let work_1 = match app.take_effects().as_slice() {
            [
                Effect::Work {
                    number, project, ..
                },
            ] if *project == ProjectId::of(1).unwrap() => *number,
            other => panic!("expected Work effect for project 1, got {other:?}"),
        };
        app.handle_at(Event::Input(Input::Paste("question one".to_owned())), now);
        app.handle_at(
            Event::Input(Input::Key(KeyEvent::new(
                KeyCode::Enter,
                KeyModifiers::NONE,
            ))),
            now,
        );
        let (ask_1, turn_1) = match app.take_effects().as_slice() {
            [Effect::Ask(pending)] => (pending.number(), pending.turn()),
            other => panic!("expected Ask effect for home 1, got {other:?}"),
        };
        assert!(app.home().unwrap().turning());

        app.go_home(&Machine::Local, ProjectId::of(2).unwrap(), now.system);
        let work_2 = match app.take_effects().as_slice() {
            [
                Effect::Work {
                    number, project, ..
                },
            ] if *project == ProjectId::of(2).unwrap() => *number,
            other => panic!("expected Work effect for project 2, got {other:?}"),
        };
        assert_ne!(work_1, work_2);
        app.handle_at(Event::Input(Input::Paste("question two".to_owned())), now);
        app.handle_at(
            Event::Input(Input::Key(KeyEvent::new(
                KeyCode::Enter,
                KeyModifiers::NONE,
            ))),
            now,
        );
        let (ask_2, turn_2) = match app.take_effects().as_slice() {
            [Effect::Ask(pending)] => (pending.number(), pending.turn()),
            other => panic!("expected Ask effect for home 2, got {other:?}"),
        };
        assert_ne!(ask_1, ask_2);
        assert_ne!(turn_1, turn_2);

        let context = menu::Context::of_machine(Machine::Local, Origin::Views);
        app.follow(Asked::Ask(Box::new(context)), now);
        app.handle_at(
            Event::Input(Input::Paste("overlay question".to_owned())),
            now,
        );
        app.handle_at(
            Event::Input(Input::Key(KeyEvent::new(
                KeyCode::Enter,
                KeyModifiers::NONE,
            ))),
            now,
        );
        let (ask_over, turn_over) = match app.take_effects().as_slice() {
            [Effect::Ask(pending)] => (pending.number(), pending.turn()),
            other => panic!("expected Ask effect for overlay, got {other:?}"),
        };
        assert!(ask_over != ask_1 && ask_over != ask_2);

        app.handle_at(
            Event::Heard {
                number: AskId::of(99),
                turn: turn_over,
                heard: ask::Heard::Ended(Ok(())),
            },
            now,
        );
        app.handle_at(
            Event::Heard {
                number: ask_over,
                turn: turn_1,
                heard: ask::Heard::Ended(Ok(())),
            },
            now,
        );
        assert!(matches!(&app.over, Some(Over::Ask(ask)) if ask.turning()));
        assert!(app.home().unwrap().turning());

        app.handle_at(
            Event::Heard {
                number: ask_1,
                turn: turn_1,
                heard: ask::Heard::Step(luned::asks::Step::Said("home 1 reply".to_owned())),
            },
            now,
        );
        app.handle_at(
            Event::Heard {
                number: ask_1,
                turn: turn_1,
                heard: ask::Heard::Ended(Ok(())),
            },
            now,
        );
        assert!(
            matches!(&app.over, Some(Over::Ask(ask)) if ask.turning()),
            "background home reply does not touch the overlay Ask"
        );
        assert!(
            app.home().unwrap().turning(),
            "background home 1 reply does not touch shown home 2"
        );

        app.handle_at(
            Event::Heard {
                number: ask_over,
                turn: turn_over,
                heard: ask::Heard::Step(luned::asks::Step::Said("overlay reply".to_owned())),
            },
            now,
        );
        app.handle_at(
            Event::Heard {
                number: ask_over,
                turn: turn_over,
                heard: ask::Heard::Ended(Ok(())),
            },
            now,
        );
        assert!(
            matches!(&app.over, Some(Over::Ask(ask)) if !ask.turning()),
            "overlay Ask received its matching reply"
        );
        assert!(
            app.home().unwrap().turning(),
            "overlay Ask reply does not touch shown home 2"
        );

        app.handle_at(
            Event::Input(Input::Key(KeyEvent::new(KeyCode::Esc, KeyModifiers::NONE))),
            now,
        );
        assert!(app.over.is_none());
        app.handle_at(
            Event::Heard {
                number: ask_2,
                turn: turn_2,
                heard: ask::Heard::Step(luned::asks::Step::Said("home 2 reply".to_owned())),
            },
            now,
        );
        app.handle_at(
            Event::Heard {
                number: ask_2,
                turn: turn_2,
                heard: ask::Heard::Ended(Ok(())),
            },
            now,
        );
        assert!(!app.home().unwrap().turning());
        assert!(home_prompt_text(&mut app, now.system).contains("home 2 reply"));

        assert!(app.home().unwrap().fetching());
        app.handle_at(
            Event::Work {
                number: HomeId::of(99),
                listed: Err("stale work error".to_owned()),
            },
            now,
        );
        assert!(
            app.home().unwrap().fetching(),
            "stale Work reply does not complete home 2's fetch"
        );
        app.handle_at(
            Event::Work {
                number: work_2,
                listed: Err("no gh".to_owned()),
            },
            now,
        );
        assert!(
            !app.home().unwrap().fetching(),
            "matching Work reply completes home 2's fetch"
        );

        app.go_home(&Machine::Local, ProjectId::of(1).unwrap(), now.system);
        assert!(!app.home().unwrap().turning());
        assert!(home_prompt_text(&mut app, now.system).contains("home 1 reply"));
    }

    #[test]
    fn overlay_focus_captures_input_reports_unfocused_and_restores_on_close() {
        let mut app = App::new(100, 24);
        let now = Moment::now();
        app.handle_at(Event::Daemon(Ok(busy_host(2, "work"))), now);
        app.go_home(&Machine::Local, ProjectId::of(1).unwrap(), now.system);
        app.give(SplitSide::Session(ViewMode::Insert), None, now.system);
        let _ = app.take_effects();

        assert!(matches!(app.holder(), Holder::Terminal(_)));
        assert_eq!(app.reported, Reported::Focused);

        app.handle_at(
            Event::Input(Input::Key(KeyEvent::new(NORMAL.0, NORMAL.1))),
            now,
        );
        assert_eq!(app.pane.side(), SplitSide::Sidebar(SidebarSide::Pinned));
        app.handle_at(
            Event::Input(Input::Key(KeyEvent::new(RIGHT.0, RIGHT.1))),
            now,
        );
        app.handle_at(
            Event::Input(Input::Key(KeyEvent::new(LEADER.0, LEADER.1))),
            now,
        );
        assert!(matches!(app.holder(), Holder::Sidebar(Holding::Afloat)));
        assert_eq!(app.reported, Reported::Unfocused);

        let context = menu::Context::of_machine(Machine::Local, Origin::Views);
        app.follow(Asked::Ask(Box::new(context)), now);
        assert!(
            app.sidebar.floating().is_none(),
            "opening an overlay closes any floating menu"
        );
        assert!(matches!(app.holder(), Holder::Box(Over::Ask(_))));
        assert_eq!(app.reported, Reported::Unfocused);

        app.handle_at(Event::Input(Input::Paste("inside ask".to_owned())), now);
        app.handle_at(Event::Input(Input::Key(KeyEvent::new(LEFT.0, LEFT.1))), now);
        assert_eq!(app.pane.side(), SplitSide::Session(ViewMode::Normal));
        assert!(matches!(app.holder(), Holder::Box(Over::Ask(_))));
        assert!(
            !home_prompt_text(&mut app, now.system).contains("inside ask"),
            "paste into Ask overlay never leaks to the home beneath"
        );

        app.handle_at(
            Event::Input(Input::Key(KeyEvent::new(
                KeyCode::Enter,
                KeyModifiers::NONE,
            ))),
            now,
        );
        let ask_turn = match app.take_effects().as_slice() {
            [Effect::Ask(pending)] => pending.turn(),
            other => panic!("expected Effect::Ask, got {other:?}"),
        };

        app.follow(Asked::Brief(test_brief("lune")), now);
        let effects = app.take_effects();
        let brief_number = match effects.as_slice() {
            [Effect::CancelAsk(canceled), Effect::Brief { number, .. }]
                if *canceled == ask_turn =>
            {
                *number
            }
            other => panic!("expected CancelAsk({ask_turn:?}) then Brief, got {other:?}"),
        };
        assert!(matches!(app.holder(), Holder::Box(Over::Brief(_))));
        assert_eq!(app.reported, Reported::Unfocused);

        app.handle_at(
            Event::Input(Input::Key(KeyEvent::new(KeyCode::Esc, KeyModifiers::NONE))),
            now,
        );
        assert!(app.over.is_none());
        assert!(matches!(app.holder(), Holder::Terminal(ViewMode::Normal)));
        assert_eq!(app.reported, Reported::Unfocused);
        assert!(
            matches!(
                app.take_effects().as_slice(),
                [Effect::CancelBrief(canceled)] if *canceled == brief_number
            ),
            "closing a turning Brief cancels it"
        );

        app.handle_at(
            Event::Input(Input::Key(KeyEvent::new(
                KeyCode::Char('i'),
                KeyModifiers::NONE,
            ))),
            now,
        );
        assert!(matches!(app.holder(), Holder::Terminal(ViewMode::Insert)));
        assert_eq!(app.reported, Reported::Focused);
        app.handle_at(Event::Input(Input::Paste("after close".to_owned())), now);
        assert!(home_prompt_text(&mut app, now.system).contains("after close"));

        app.give(SplitSide::Sidebar(SidebarSide::Pinned), None, now.system);
        assert_eq!(
            app.pane.keys(app.over.as_ref(), app.overlay()),
            Keys::Sidebar
        );
        app.open_picker(List::Worktrees, now.system);
        assert!(matches!(app.holder(), Holder::Box(Over::Picker(_))));
        assert_eq!(app.pane.keys(app.over.as_ref(), app.overlay()), Keys::Lent);
        assert_eq!(app.reported, Reported::Unfocused);
        app.handle_at(
            Event::Input(Input::Key(KeyEvent::new(KeyCode::Esc, KeyModifiers::NONE))),
            now,
        );
        assert!(matches!(app.holder(), Holder::Sidebar(Holding::Nothing)));
        assert_eq!(
            app.pane.keys(app.over.as_ref(), app.overlay()),
            Keys::Sidebar
        );

        app.give(SplitSide::Session(ViewMode::Insert), None, now.system);
        app.give(
            SplitSide::Session(ViewMode::Insert),
            Some(Over::Dictation(
                Dictation::wrong(NonZeroU64::MIN, "no mic"),
                Where::Session(None),
            )),
            now.system,
        );
        assert!(matches!(app.holder(), Holder::Box(Over::Dictation(..))));
        assert_eq!(
            app.reported,
            Reported::Focused,
            "session dictation keeps the underlying terminal reported as focused"
        );

        let wrapped = Issue::new(
            IssueId::of(7),
            test_issue_repository(),
            agents::Harness::ClaudeCode,
            &app.unfiled,
        );
        app.give(
            SplitSide::Session(ViewMode::Insert),
            Some(Over::Dictation(
                Dictation::wrong(NonZeroU64::MIN, "no mic"),
                Where::Issue(wrapped),
            )),
            now.system,
        );
        assert_eq!(app.reported, Reported::Unfocused);

        app.handle_at(
            Event::Remotes {
                number: IssueId::of(8),
                remotes: Ok(test_listed_remotes("origin", "me/wrong")),
            },
            now,
        );
        assert!(
            matches!(
                &app.over,
                Some(Over::Dictation(_, Where::Issue(issue))) if issue.turning()
            ),
            "stale Remotes reply is dropped when Issue is wrapped by Dictation"
        );

        app.handle_at(
            Event::Remotes {
                number: IssueId::of(7),
                remotes: Ok(test_listed_remotes("origin", "lorenzolfm/lune")),
            },
            now,
        );
        assert!(
            matches!(
                &app.over,
                Some(Over::Dictation(_, Where::Issue(issue))) if !issue.turning()
            ),
            "matching Remotes reply reaches Issue wrapped by Dictation"
        );
    }

    #[test]
    fn shown_and_diff_replies_route_to_current_view_and_drop_stale_numbers() {
        let mut app = App::new(100, 24);
        let now = Moment::now();
        app.handle_at(Event::Daemon(Ok(busy_host(2, "work"))), now);
        let worktree = WorktreeId::of(100).unwrap();

        app.go_worktree(&Machine::Local, worktree, None, now.system);
        let first_viewed = app.viewed().unwrap().number();
        app.go_home(&Machine::Local, ProjectId::of(1).unwrap(), now.system);
        app.go_worktree(&Machine::Local, worktree, None, now.system);
        let second_viewed = app.viewed().unwrap().number();
        assert!(second_viewed > first_viewed);
        app.sidebar.dismiss_every_notice();

        app.handle_at(
            Event::Shown(first_viewed, luned::Heard::Lost("stale layout".to_owned())),
            now,
        );
        assert!(
            app.sidebar.notices().toasts().next().is_none(),
            "stale Shown number is dropped"
        );

        app.handle_at(
            Event::Shown(
                second_viewed,
                luned::Heard::Lost("current layout".to_owned()),
            ),
            now,
        );
        assert_eq!(
            app.sidebar.notices().newest(),
            Some(lost_layout("current layout").as_str()),
            "matching Shown number routes to the current Viewed"
        );
        app.sidebar.dismiss_notice();

        let _ = app.take_effects();
        let laid = {
            use luned::api::{show_request, show_response};
            luned::Laid::heard(show_response::Laid {
                worktree: worktree.get(),
                size: Some(show_request::Size {
                    columns: 60,
                    rows: 20,
                }),
                views: vec![show_response::View {
                    id: 10,
                    rect: Some(show_response::Rect {
                        column: 0,
                        row: 0,
                        columns: 60,
                        rows: 20,
                    }),
                    found: Some(show_response::view::Found::Review(())),
                    phone_size: None,
                }],
                shown: Some(show_response::laid::Shown::Tiled(10)),
                version: None,
                tabs: Vec::new(),
            })
            .unwrap()
        };
        app.handle_at(
            Event::Shown(
                second_viewed,
                luned::Heard::Laid {
                    laid,
                    heard: luned::Echoed::Unnumbered,
                },
            ),
            now,
        );
        let rev1 = match app.take_effects().as_slice() {
            [
                Effect::Diff {
                    worktree: wt,
                    revision,
                    ..
                },
            ] if *wt == worktree => *revision,
            other => panic!("expected first Diff effect from review layout, got {other:?}"),
        };
        assert!(!app.fetch_diff());
        assert!(
            app.take_effects().is_empty(),
            "in-flight diff fetch coalesces a second request into refetch"
        );

        let stale_rev = rev1.checked_add(1).unwrap();
        app.handle_at(
            Event::DiffLoaded {
                on: Machine::Local,
                worktree,
                revision: stale_rev,
                loaded: Err("stale diff".to_owned()),
            },
            now,
        );
        assert!(
            matches!(
                app.diff.flight,
                FetchFlight::InFlight { revision, refetch: true, .. } if revision == rev1
            ),
            "stale DiffLoaded revision does not clear the in-flight fetch"
        );
        assert!(app.take_effects().is_empty());

        app.handle_at(
            Event::DiffLoaded {
                on: Machine::Local,
                worktree,
                revision: rev1,
                loaded: Err("first diff".to_owned()),
            },
            now,
        );
        assert!(
            matches!(
                app.take_effects().as_slice(),
                [Effect::Diff { worktree: wt, revision, .. }]
                    if *wt == worktree && *revision == stale_rev
            ),
            "matching DiffLoaded clears flight and dispatches the coalesced refetch"
        );
    }

    #[test]
    fn forgetting_a_home_with_a_turning_ask_cancels_its_background_ask() {
        let mut app = App::new(100, 24);
        let now = Moment::now();
        app.handle_at(Event::Daemon(Ok(two_project_host())), now);
        let _ = app.take_effects();

        app.go_home(&Machine::Local, ProjectId::of(2).unwrap(), now.system);
        app.give(SplitSide::Session(ViewMode::Insert), None, now.system);
        let _ = app.take_effects();
        app.handle_at(Event::Input(Input::Paste("background ask".to_owned())), now);
        app.handle_at(
            Event::Input(Input::Key(KeyEvent::new(
                KeyCode::Enter,
                KeyModifiers::NONE,
            ))),
            now,
        );
        let ask_turn = match app.take_effects().as_slice() {
            [Effect::Ask(pending)] => pending.turn(),
            other => panic!("expected Effect::Ask, got {other:?}"),
        };
        app.go_home(&Machine::Local, ProjectId::of(1).unwrap(), now.system);
        let _ = app.take_effects();

        app.handle_at(Event::Daemon(Ok(busy_host(1, "work"))), now);
        let effects = app.take_effects();
        assert!(
            effects
                .iter()
                .any(|effect| matches!(effect, Effect::CancelAsk(turn) if *turn == ask_turn)),
            "forgetting a turning home must emit Effect::CancelAsk({ask_turn:?}): {effects:?}"
        );
    }

    #[test]
    fn effects_queue_caps_at_effects_max_and_retire_remotes_fires_once() {
        let mut app = App::new(100, 24);
        let now = Moment::now();
        app.handle_at(Event::Daemon(Ok(two_project_host())), now);
        let _ = app.take_effects();

        for _ in 0..EFFECTS_MAX {
            app.queue_effect(Effect::RaiseWindow(None));
        }
        app.make_worktree(MakeWorktree::Add {
            on: Machine::Local,
            project: ProjectId::of(1).unwrap(),
            folder: Dir::parse("/w/lune-2").unwrap(),
        });
        assert_eq!(
            app.naming,
            Naming::Idle,
            "refused Make at EFFECTS_MAX rolls back Naming::Busy"
        );

        let mut issue = Issue::new(
            IssueId::of(11),
            test_issue_repository(),
            agents::Harness::ClaudeCode,
            &app.unfiled,
        );
        issue.listed(Ok(test_listed_remotes("origin", "lorenzolfm/lune")));
        issue.paste("preserve me on overflow");
        let attempt = issue.start_draft().unwrap().attempt();
        assert!(issue.drafted(attempt, Ok(test_draft())));
        app.give(
            SplitSide::Session(ViewMode::Insert),
            Some(Over::Issue(issue)),
            now.system,
        );
        app.file_issue(now.system);
        let mut restored = Issue::new(
            IssueId::of(12),
            test_issue_repository(),
            agents::Harness::ClaudeCode,
            &app.unfiled,
        );
        restored.listed(Ok(test_listed_remotes("origin", "lorenzolfm/lune")));
        let attempt = restored.start_draft().unwrap().attempt();
        assert!(restored.drafted(attempt, Ok(test_draft())));
        let prepared = restored
            .prepare(&mut app.unfiled)
            .expect("refused FileIssue at EFFECTS_MAX re-keeps the draft words");
        assert_eq!(prepared.words(), "preserve me on overflow");

        let cancelled = ask::TurnId::of(42);
        app.effects.cancel_ask(cancelled);
        let taken = app.take_effects();
        assert_eq!(taken.len(), EFFECTS_MAX + 1);
        assert!(
            matches!(taken.first(), Some(Effect::CancelAsk(turn)) if *turn == cancelled),
            "coalesced cancellations drain first and are never evicted: {:?}",
            taken.first()
        );
        assert!(app.effects.is_empty());

        app.follow(Asked::Brief(test_brief("lune")), now);
        app.give(SplitSide::Session(ViewMode::Insert), None, now.system);
        assert!(
            app.take_effects().is_empty(),
            "cancelling an unstarted queued Brief drops it instead of emitting CancelBrief"
        );

        let mut with_remote = two_project_host();
        with_remote.remotes.push(luned::api::Remote {
            destination: "box.example".to_owned(),
            reached: None,
        });
        app.handle_at(Event::Daemon(Ok(with_remote)), now);
        assert!(app.take_effects().is_empty());

        app.handle_at(Event::Daemon(Ok(two_project_host())), now);
        let first = app.take_effects();
        assert!(
            matches!(first.as_slice(), [Effect::RetireRemotes(configured)] if configured.is_empty()),
            "removed configured remote triggers one RetireRemotes: {first:?}"
        );

        app.handle_at(Event::Daemon(Ok(two_project_host())), now);
        assert!(
            app.take_effects().is_empty(),
            "subsequent Daemon ticks emit no redundant RetireRemotes"
        );
    }

    #[test]
    fn runtime_perform_rolls_back_state_on_busy_refusals_and_propagates_terminal_errors() {
        struct BrokenWriter;
        impl io::Write for BrokenWriter {
            fn write(&mut self, _buf: &[u8]) -> io::Result<usize> {
                Err(io::Error::new(io::ErrorKind::BrokenPipe, "broken pipe"))
            }
            fn flush(&mut self) -> io::Result<()> {
                Ok(())
            }
        }

        let mut app = App::new(100, 24);
        let (events, _inbox) = events();
        let mut runtime = Runner::new(
            RuntimeFolder::new(PathBuf::from("/tmp/luned-test")),
            events,
            None,
            Vec::new(),
        );
        let mut out = Vec::new();
        let now = Moment::now();

        app.handle_at(Event::Daemon(Ok(two_project_host())), now);
        let _ = app.take_effects();

        jobs::with_full_pool(|| {
            app.revive_view();
            assert_eq!(app.reviving, Reviving::Busy);
            runtime.perform(&mut app, &mut out, now).unwrap();
            assert_eq!(app.reviving, Reviving::Idle);

            app.make_worktree(MakeWorktree::Add {
                on: Machine::Local,
                project: ProjectId::of(1).unwrap(),
                folder: Dir::parse("/w/lune-2").unwrap(),
            });
            assert_eq!(app.naming, Naming::Busy);
            runtime.perform(&mut app, &mut out, now).unwrap();
            assert_eq!(app.naming, Naming::Idle);

            app.follow(Asked::Brief(test_brief("lune")), now);
            assert!(matches!(&app.over, Some(Over::Brief(b)) if b.turning()));
            runtime.perform(&mut app, &mut out, now).unwrap();
            assert!(matches!(&app.over, Some(Over::Brief(b)) if !b.turning()));

            let context = menu::Context::of_machine(Machine::Local, Origin::Views);
            app.follow(Asked::Ask(Box::new(context)), now);
            app.handle_at(Event::Input(Input::Paste("busy ask".to_owned())), now);
            app.handle_at(
                Event::Input(Input::Key(KeyEvent::new(
                    KeyCode::Enter,
                    KeyModifiers::NONE,
                ))),
                now,
            );
            assert!(matches!(&app.over, Some(Over::Ask(ask)) if ask.turning()));
            runtime.perform(&mut app, &mut out, now).unwrap();
            assert!(matches!(&app.over, Some(Over::Ask(ask)) if !ask.turning()));

            app.open_issue(test_issue_repository(), now.system);
            runtime.perform(&mut app, &mut out, now).unwrap();
            assert!(matches!(&app.over, Some(Over::Issue(issue)) if !issue.turning()));

            let mut issue = Issue::new(
                IssueId::of(9),
                test_issue_repository(),
                agents::Harness::ClaudeCode,
                &app.unfiled,
            );
            issue.listed(Ok(test_listed_remotes("origin", "lorenzolfm/lune")));
            issue.paste("keep me on refusal");
            let attempt = issue.start_draft().unwrap().attempt();
            assert!(issue.drafted(attempt, Ok(test_draft())));
            app.give(
                SplitSide::Session(ViewMode::Insert),
                Some(Over::Issue(issue)),
                now.system,
            );
            app.file_issue(now.system);
            runtime.perform(&mut app, &mut out, now).unwrap();
            let mut restored = Issue::new(
                IssueId::of(10),
                test_issue_repository(),
                agents::Harness::ClaudeCode,
                &app.unfiled,
            );
            restored.listed(Ok(test_listed_remotes("origin", "lorenzolfm/lune")));
            let attempt = restored.start_draft().unwrap().attempt();
            assert!(restored.drafted(attempt, Ok(test_draft())));
            let prepared = restored
                .prepare(&mut app.unfiled)
                .expect("refused FileIssue re-keeps the draft words");
            assert_eq!(prepared.words(), "keep me on refusal");

            app.go_home(&Machine::Local, ProjectId::of(1).unwrap(), now.system);
            assert!(app.home().unwrap().fetching());
            runtime.perform(&mut app, &mut out, now).unwrap();
            assert!(!app.home().unwrap().fetching());

            let worktree = WorktreeId::of(100).unwrap();
            let revision = NonZeroU64::MIN;
            app.diff.flight = FetchFlight::InFlight {
                on: Machine::Local,
                worktree,
                revision,
                refetch: false,
            };
            app.queue_effect(Effect::Diff {
                on: Machine::Local,
                worktree,
                revision,
            });
            runtime.perform(&mut app, &mut out, now).unwrap();
            assert!(matches!(app.diff.flight, FetchFlight::Idle));

            app.queue_effect(Effect::Close {
                on: Machine::Local,
                act: Act::View(ViewKey::terminal(1)),
                ticket: 1,
            });
            app.start_flow(
                Machine::Local,
                worktree,
                FlowHarness::ClaudeCode,
                FlowStart::Ship {
                    mode: lune_domain::flows::FlowMode::Unattended,
                    prompt: None,
                    skills: lune_domain::flows::ShipReviewSkills::Default,
                },
            );
            app.control_flow(Machine::Local, worktree, FlowControl::Pause);
            runtime.perform(&mut app, &mut out, now).unwrap();
            assert!(app.effects.is_empty());
        });

        let (unconnected_events, _inbox) = self::events();
        let mut unconnected = Runner::new(None, unconnected_events, None, Vec::new());
        app.revive_view();
        assert_eq!(app.reviving, Reviving::Busy);
        unconnected.perform(&mut app, &mut out, now).unwrap();
        assert_eq!(app.reviving, Reviving::Idle);
        app.make_worktree(MakeWorktree::Add {
            on: Machine::Local,
            project: ProjectId::of(1).unwrap(),
            folder: Dir::parse("/w/lune-3").unwrap(),
        });
        assert_eq!(app.naming, Naming::Busy);
        unconnected.perform(&mut app, &mut out, now).unwrap();
        assert_eq!(app.naming, Naming::Idle);

        app.queue_effect(Effect::WriteTerminal(TerminalWrite::ThemeQuery));
        let mut broken = BrokenWriter;
        let err = runtime
            .perform(&mut app, &mut broken, now)
            .expect_err("terminal write error must propagate");
        assert_eq!(err.kind(), io::ErrorKind::BrokenPipe);
    }

    #[test]
    fn multi_turn_ask_assigns_distinct_turns_and_ignores_stale_events() {
        let mut app = App::new(100, 24);
        let now = Moment::now();
        app.handle_at(Event::Daemon(Ok(two_project_host())), now);
        let _ = app.take_effects();

        let context = menu::Context::of_machine(Machine::Local, Origin::Views);
        app.follow(Asked::Ask(Box::new(context)), now);
        let _ = app.take_effects();

        app.handle_at(Event::Input(Input::Paste("first question".to_owned())), now);
        app.handle_at(
            Event::Input(Input::Key(KeyEvent::new(
                KeyCode::Enter,
                KeyModifiers::NONE,
            ))),
            now,
        );
        let (ask_id, turn1) = match app.take_effects().as_slice() {
            [Effect::Ask(pending)] => (pending.number(), pending.turn()),
            other => panic!("expected Turn 1 Effect::Ask, got {other:?}"),
        };
        app.handle_at(
            Event::Heard {
                number: ask_id,
                turn: turn1,
                heard: ask::Heard::Ended(Ok(())),
            },
            now,
        );
        assert!(matches!(&app.over, Some(Over::Ask(ask)) if !ask.turning()));

        app.handle_at(
            Event::Input(Input::Paste("second question".to_owned())),
            now,
        );
        app.handle_at(
            Event::Input(Input::Key(KeyEvent::new(
                KeyCode::Enter,
                KeyModifiers::NONE,
            ))),
            now,
        );
        let (ask_id_2, turn2) = match app.take_effects().as_slice() {
            [Effect::Ask(pending)] => (pending.number(), pending.turn()),
            other => panic!("expected Turn 2 Effect::Ask, got {other:?}"),
        };
        assert_eq!(ask_id_2, ask_id);
        assert_ne!(turn2, turn1);

        app.handle_at(
            Event::Heard {
                number: ask_id,
                turn: turn1,
                heard: ask::Heard::Ended(Err("late from turn 1".to_owned())),
            },
            now,
        );
        assert!(
            matches!(&app.over, Some(Over::Ask(ask)) if ask.turning_turn() == Some(turn2)),
            "late Event::Heard from Turn 1 must not terminate Turn 2"
        );

        app.handle_at(
            Event::Heard {
                number: ask_id,
                turn: turn2,
                heard: ask::Heard::Ended(Ok(())),
            },
            now,
        );
        assert!(matches!(&app.over, Some(Over::Ask(ask)) if !ask.turning()));
    }

    #[test]
    fn palette_from_a_view_runs_unread_and_pr_actions_without_moving_focus_to_the_sidebar() {
        use lune_protocol::github::{PullPage, PullRequest, State};

        use crate::actions::PALETTE;
        use crate::sidebar::{RightTarget, Seat, SeatedLayout, Sitting};

        lune_protocol::stamp!();
        let (mut terminal, _written) = test_terminal(100, 30);
        let (mut app, _inbox, _state) = test_app(100, 30);
        let now = Moment::now();

        let mut host = busy_host(2, "work");
        let pull_request = PullRequest {
            page: PullPage::parse("https://github.com/lorenzolfm/lune/pull/567").unwrap(),
            state: State::Open {
                draft: false,
                checks: None,
                mergeability: None,
            },
            stale: false,
        };
        host.pull_requests.push(pull_request.to_api("/w/lune"));
        app.handle_at(Event::Daemon(Ok(host)), now);
        let worktree = WorktreeId::of(100).unwrap();
        app.go_worktree(&Machine::Local, worktree, None, now.system);
        app.sidebar.sit(
            Seat {
                on: Machine::Local,
                project: ProjectId::of(1).unwrap(),
                at: Sitting::Worktree {
                    worktree,
                    layout: SeatedLayout::Live {
                        arranged: Grouped::Tabs,
                        version: None,
                        view: Some(SeatedView::Terminal(ViewKey::terminal(1))),
                    },
                },
            },
            now.system,
        );
        app.give(SplitSide::Session(ViewMode::Insert), None, now.system);
        assert_eq!(app.pane.side(), SplitSide::Session(ViewMode::Insert));
        assert!(app.context().view_row().is_some());

        let open_palette = |app: &mut App, terminal: &mut TestTerminal| {
            press_key(app, terminal, PALETTE.0, PALETTE.1, now);
            assert!(matches!(app.over, Some(Over::Picker(_))));
        };
        let type_word = |app: &mut App, terminal: &mut TestTerminal, word: &str| {
            for c in word.chars() {
                press_key(app, terminal, KeyCode::Char(c), KeyModifiers::NONE, now);
            }
        };

        open_palette(&mut app, &mut terminal);
        type_word(&mut app, &mut terminal, "unread");
        press_key(
            &mut app,
            &mut terminal,
            KeyCode::Enter,
            KeyModifiers::NONE,
            now,
        );
        type_word(&mut app, &mut terminal, "unread");
        press_key(
            &mut app,
            &mut terminal,
            KeyCode::Enter,
            KeyModifiers::NONE,
            now,
        );
        assert!(app.over.is_none(), "running Unread closes the palette");
        assert_eq!(
            app.pane.side(),
            SplitSide::Session(ViewMode::Insert),
            "running Unread from a view keeps keys in the views"
        );
        let status = app.sidebar.status_bar(
            &RightTarget::None,
            &subscriptions::Heard::default(),
            None,
            statusbar::BarFocus::View {
                mode: statusbar::Mode::Normal,
                collapsed: true,
            },
            now.system,
        );
        assert_eq!(
            status.tallies.unread, 1,
            "the focused view is marked unread"
        );

        open_palette(&mut app, &mut terminal);
        type_word(&mut app, &mut terminal, "git");
        press_key(
            &mut app,
            &mut terminal,
            KeyCode::Enter,
            KeyModifiers::NONE,
            now,
        );
        type_word(&mut app, &mut terminal, "yank pr");
        press_key(
            &mut app,
            &mut terminal,
            KeyCode::Enter,
            KeyModifiers::NONE,
            now,
        );
        assert!(app.over.is_none());
        assert_eq!(
            app.pane.side(),
            SplitSide::Session(ViewMode::Insert),
            "running Yank PR link from a view keeps keys in the views"
        );
        match app.clip_pending.take() {
            Some(Clip::Link(link)) => {
                assert_eq!(link.url(), "https://github.com/lorenzolfm/lune/pull/567");
            }
            other => panic!("expected PR link copied: {other:?}"),
        }
    }

    #[test]
    fn unplaced_palette_runs_quit_from_an_empty_app() {
        use crate::actions::PALETTE;

        let (mut terminal, _written) = test_terminal(100, 30);
        let (mut app, _inbox, _state) = test_app(100, 30);
        let now = Moment::now();
        assert!(app.pane.right().is_none());
        assert_eq!(
            app.context(),
            menu::Context::of_machine(Machine::Local, Origin::Sidebar)
        );

        press_key(&mut app, &mut terminal, PALETTE.0, PALETTE.1, now);
        assert!(matches!(app.over, Some(Over::Picker(_))));
        for c in "quit".chars() {
            press_key(
                &mut app,
                &mut terminal,
                KeyCode::Char(c),
                KeyModifiers::NONE,
                now,
            );
        }
        press_key(
            &mut app,
            &mut terminal,
            KeyCode::Enter,
            KeyModifiers::NONE,
            now,
        );
        assert!(app.quit_asked, "Quit runs from an unplaced palette");
    }

    #[test]
    fn retire_remotes_handles_unconfigured_renames_batched_readds_and_drain_order() {
        let mut app = App::new(100, 24);
        let now = Moment::now();
        let dest: Destination = "box.example".parse().unwrap();
        let remote = Machine::Remote(dest.clone());

        let mut with_remote = two_project_host();
        with_remote.remotes.push(luned::api::Remote {
            destination: dest.to_string(),
            reached: None,
        });
        app.handle_at(Event::Daemon(Ok(with_remote.clone())), now);
        assert!(app.take_effects().is_empty());

        app.handle_at(Event::Daemon(Ok(two_project_host())), now);
        app.handle_at(Event::Daemon(Ok(with_remote.clone())), now);
        let readded = app.take_effects();
        assert!(
            matches!(readded.as_slice(), [Effect::RetireRemotes(configured)] if configured.contains(&dest)),
            "a batched re-add refreshes pending RetireRemotes instead of keeping a stale set: {readded:?}"
        );

        let rename = Rename::Project(
            ProjectId::of(1).unwrap(),
            lune_domain::projects::ProjectName::parse("renamed").unwrap(),
        );
        app.rename(&remote, rename.clone());
        app.handle_at(Event::Daemon(Ok(two_project_host())), now);
        let ordered = app.take_effects();
        assert!(
            matches!(
                ordered.as_slice(),
                [Effect::Rename { on, .. }, Effect::RetireRemotes(configured)]
                    if *on == remote && !configured.contains(&dest)
            ),
            "queued Rename drains before RetireRemotes: {ordered:?}"
        );

        app.rename(&remote, rename);
        let stale = app.take_effects();
        assert!(
            matches!(
                stale.as_slice(),
                [Effect::Rename { on, .. }, Effect::RetireRemotes(configured)]
                    if *on == remote && !configured.contains(&dest)
            ),
            "sending a rename to an already-removed remote schedules RetireRemotes after it: {stale:?}"
        );
    }

    #[test]
    fn runner_without_luned_refuses_daemon_effects_and_clears_diff_refetch() {
        let mut app = App::new(100, 24);
        let (events, _inbox) = events();
        let mut runtime = Runner::new(None, events, None, Vec::new());
        let mut out = Vec::new();
        let now = Moment::now();

        app.handle_at(Event::Daemon(Ok(two_project_host())), now);
        let _ = app.take_effects();

        app.follow(Asked::Brief(test_brief("lune")), now);
        assert!(matches!(&app.over, Some(Over::Brief(b)) if b.turning()));
        runtime.perform(&mut app, &mut out, now).unwrap();
        assert!(matches!(&app.over, Some(Over::Brief(b)) if !b.turning()));

        app.open_picker(List::Projects, now.system);
        app.ask_picker();
        runtime.perform(&mut app, &mut out, now).unwrap();
        let mut buffer = Buffer::empty(Rect::new(0, 0, 100, 24));
        let Some(Over::Picker(picker)) = &app.over else {
            panic!("projects picker stays open after NO_LUNED refusal");
        };
        let (_, cadence) = picker.draw(&mut buffer, Rect::new(0, 0, 100, 24), now.system);
        assert!(
            !cadence.spinning(),
            "projects picker stops spinning when luned is absent"
        );
        app.give(SplitSide::Sidebar(SidebarSide::Pinned), None, now.system);

        let rev = app.diff.next_revision();
        let worktree = WorktreeId::of(100).unwrap();
        app.diff.flight = FetchFlight::InFlight {
            on: Machine::Local,
            worktree,
            revision: rev,
            refetch: true,
        };
        app.queue_effect(Effect::Diff {
            on: Machine::Local,
            worktree,
            revision: rev,
        });
        runtime.perform(&mut app, &mut out, now).unwrap();
        assert!(matches!(app.diff.flight, FetchFlight::Idle));
        assert_eq!(
            app.diff.last_revision,
            Some(rev),
            "perform_diff refusal clears refetch and does not queue a redundant retry pass"
        );

        let due = alerts::Due {
            number: 1,
            key: alerts::Key {
                on: Machine::Local,
                pid: 42,
            },
            want: alerts::Want::Done,
            message: None,
            label: "lune".to_owned(),
            transcript: Some(
                luned::transcripts::SessionId::parse("00000000-0000-0000-0000-000000000001")
                    .unwrap(),
            ),
            again: false,
        };
        let fallback = alerts::read(due, None, &runtime.events);
        assert!(
            matches!(fallback, Some(read) if read.number == 1),
            "alerts::read falls back to an unread alert when luned is absent"
        );
    }

    #[test]
    fn effects_max_overflow_rolls_back_picker_alert_and_clip() {
        let mut app = App::new(100, 24);
        let now = Moment::now();
        app.handle_at(Event::Daemon(Ok(two_project_host())), now);
        let _ = app.take_effects();

        app.open_picker(List::Projects, now.system);
        for _ in 0..EFFECTS_MAX {
            app.queue_effect(Effect::RaiseWindow(None));
        }
        assert!(!app.effects.has_room());

        app.ask_picker();
        let mut buffer = Buffer::empty(Rect::new(0, 0, 100, 24));
        let Some(Over::Picker(picker)) = &app.over else {
            panic!("projects picker stays open after overflow refusal");
        };
        let (_, cadence) = picker.draw(&mut buffer, Rect::new(0, 0, 100, 24), now.system);
        assert!(
            !cadence.spinning(),
            "picker stops spinning when EFFECTS_MAX refuses its ask"
        );

        let excerpt = Excerpt::of("not copied".to_owned()).unwrap();
        assert!(
            !app.clip(Clip::Excerpt(excerpt)),
            "clip refuses without marking dirty when effects queue is full"
        );
        assert!(
            app.copies.excerpt().is_none(),
            "refused clip does not mutate Copies::excerpt"
        );

        let place = crate::sidebar::TerminalPlace::new_in("lune", 1, 100, 1);
        let mut seated = crate::picker::Seated {
            place,
            label: "claude".to_owned(),
            mark: crate::sidebar::Mark::Busy,
            status: "busy".to_owned(),
            since: None,
            dir: "/w/lune".to_owned(),
            pid: 77,
            transcript: Some(
                luned::transcripts::SessionId::parse("00000000-0000-0000-0000-000000000002")
                    .unwrap(),
            ),
            doing: alerts::Doing::Busy,
        };
        let mut alerts = Alerts::new(false);
        let _ = alerts.heard(
            vec![(
                Machine::Local,
                alerts::Reach::Heard {
                    agents: vec![seated.clone()],
                    listed: vec![ProjectId::of(1).unwrap()],
                    unlisted: Vec::new(),
                },
            )],
            now.steady,
        );
        seated.mark = crate::sidebar::Mark::Waiting;
        seated.status = "waiting".to_owned();
        seated.doing = alerts::Doing::Waiting {
            wait: alerts::Wait::Input,
            message: None,
            since: None,
        };
        let acts = alerts.heard(
            vec![(
                Machine::Local,
                alerts::Reach::Heard {
                    agents: vec![seated],
                    listed: vec![ProjectId::of(1).unwrap()],
                    unlisted: Vec::new(),
                },
            )],
            now.steady,
        );
        assert_eq!(acts, Vec::new());
        let acts = alerts.ticked(now.steady + alerts::HELD);
        assert_eq!(acts.len(), 1);
        app.alerts = alerts;
        app.alert(acts);
        let again = app.alerts.again();
        assert_eq!(
            again.len(),
            1,
            "refused ReadAlert falls back to Event::Alerted so Alerts transitions from Reading to Shown"
        );
    }

    #[test]
    fn diff_panel_opens_from_worktree_row_narrows_views_owns_keys_and_closes_on_key_or_esc() {
        let (mut terminal, _written) = test_terminal(120, 24);
        let (mut app, _inbox, _state) = test_app(120, 24);
        let now = Moment::now();
        app.handle_at(Event::Daemon(Ok(busy_host(2, "work"))), now);
        app.give(SplitSide::Sidebar(SidebarSide::Pinned), None, now.system);
        assert!(matches!(app.holder(), Holder::Sidebar(_)));

        press_key(
            &mut app,
            &mut terminal,
            KeyCode::Char('j'),
            KeyModifiers::NONE,
            now,
        );
        let views_before = app.layout().views.width;
        assert!(app.layout().diff.is_empty());

        press_key(
            &mut app,
            &mut terminal,
            KeyCode::Char(crate::actions::DIFF_PANEL),
            KeyModifiers::SHIFT,
            now,
        );
        assert!(app.diff_panel.is_some());
        assert!(matches!(app.holder(), Holder::DiffPanel(Beneath::Sidebar)));
        let layout = app.layout();
        assert!(layout.views.width < views_before);
        assert!(layout.diff.width > 0);
        assert_eq!(layout.views.width + layout.diff.width, views_before);

        let worktree = app.diff_panel.as_ref().unwrap().worktree;
        let revision = app.diff_panel_revision.unwrap_or(NonZeroU64::MIN);
        let raw = b"diff --git a/src/one.rs b/src/one.rs\n\
--- a/src/one.rs\n\
+++ b/src/one.rs\n\
@@ -1,2 +1,3 @@ fn one()\n\
 fn one() {\n\
-    old();\n\
+    new_one();\n\
+    extra();\n\
 }\n\
diff --git a/src/two.rs b/src/two.rs\n\
--- a/src/two.rs\n\
+++ b/src/two.rs\n\
@@ -1,1 +1,2 @@\n\
 fn two() {}\n\
+fn added() {}\n";
        let read = lune_protocol::diff::ReadDiff::new(
            lune_protocol::said::Said::new("main".to_owned()).unwrap(),
            lune_protocol::said::Said::new("work".to_owned()).unwrap(),
            raw.to_vec(),
            false,
            Vec::new(),
        )
        .unwrap();
        let loaded = Arc::new(LoadedDiff::of_diff(&read));
        app.handle_at(
            Event::DiffPanelLoaded {
                on: Machine::Local,
                worktree,
                revision,
                loaded: Ok(loaded),
            },
            now,
        );

        let painted = painted_text(&painted_buffer(&mut app, 120, 24, now)).join("\n");
        assert!(painted.contains("src/one.rs"), "{painted}");
        assert!(painted.contains("src/two.rs"), "{painted}");
        assert!(painted.contains("+2 -1"), "{painted}");

        let before_sidebar = app.sidebar.row_context();
        press_key(
            &mut app,
            &mut terminal,
            KeyCode::Char('n'),
            KeyModifiers::NONE,
            now,
        );
        assert_eq!(
            app.diff_panel.as_ref().unwrap().panel.cursor_location(),
            Some(("src/two.rs".to_owned(), None, None))
        );
        assert_eq!(
            app.sidebar.row_context(),
            before_sidebar,
            "diff panel owns keys while open"
        );

        press_key(
            &mut app,
            &mut terminal,
            KeyCode::Char(crate::actions::DIFF_PANEL),
            KeyModifiers::SHIFT,
            now,
        );
        assert!(app.diff_panel.is_none());
        assert_eq!(app.layout().views.width, views_before);
        assert!(matches!(app.holder(), Holder::Sidebar(_)));

        press_key(
            &mut app,
            &mut terminal,
            KeyCode::Char(crate::actions::DIFF_PANEL),
            KeyModifiers::SHIFT,
            now,
        );
        assert!(app.diff_panel.is_some());
        press_key(
            &mut app,
            &mut terminal,
            KeyCode::Esc,
            KeyModifiers::NONE,
            now,
        );
        assert!(app.diff_panel.is_none());
        assert_eq!(app.layout().views.width, views_before);
    }

    #[test]
    fn diff_panel_reads_and_watches_its_worktree_through_effects() {
        let (mut app, _inbox, _state) = test_app(120, 24);
        let now = Moment::now();
        app.handle_at(Event::Daemon(Ok(busy_host(2, "work"))), now);
        let on = Machine::Local;
        let worktree = WorktreeId::of(100).unwrap();
        let folder = app
            .projected
            .holding(&on, worktree)
            .unwrap()
            .1
            .folder
            .clone();
        let _ = app.take_effects();

        app.toggle_diff_panel(on.clone(), worktree, now.system);
        let effects = app.take_effects();
        let revision = app.diff_panel_revision.expect("opening fetches a revision");
        assert!(
            matches!(
                effects.as_slice(),
                [
                    Effect::WatchDiffPanel(PanelWatch::Watch { directory, worktree: watched }),
                    Effect::DiffPanel { worktree: read, revision: asked, .. },
                ] if *directory == folder && *watched == worktree && *read == worktree && *asked == revision
            ),
            "opening the panel watches and reads its worktree through effects: {effects:?}"
        );
        assert!(
            !app.fetch_diff_panel(),
            "a change while the read is in flight waits for it"
        );
        assert!(app.take_effects().is_empty());

        app.diff_panel_refused(on.clone(), worktree, revision, "busy".to_owned(), now);
        assert!(
            matches!(
                app.diff_panel.as_ref().map(|open| &open.flight),
                Some(PanelFlight::Idle)
            ),
            "a refused read settles the flight"
        );
        assert!(
            app.take_effects().is_empty(),
            "a refused read drops its queued refetch"
        );

        app.diff_panel_unwatched(&folder, worktree);
        assert!(matches!(
            app.diff_panel.as_ref().map(|open| &open.source),
            Some(PanelSource::Local { watched: None })
        ));

        app.toggle_diff_panel(on, worktree, now.system);
        assert!(app.diff_panel.is_none());
        let effects = app.take_effects();
        assert!(
            matches!(
                effects.as_slice(),
                [Effect::WatchDiffPanel(PanelWatch::Unwatch)]
            ),
            "closing the panel stops its watch: {effects:?}"
        );
    }

    #[test]
    fn diff_panel_opens_and_toggles_from_command_palette() {
        let (mut terminal, _written) = test_terminal(120, 24);
        let (mut app, _inbox, _state) = test_app(120, 24);
        let now = Moment::now();
        app.handle_at(Event::Daemon(Ok(busy_host(2, "work"))), now);
        app.give(SplitSide::Sidebar(SidebarSide::Pinned), None, now.system);
        press_key(
            &mut app,
            &mut terminal,
            KeyCode::Char('j'),
            KeyModifiers::NONE,
            now,
        );

        let run_palette_diff_panel = |app: &mut App, terminal: &mut TestTerminal| {
            press_key(
                app,
                terminal,
                crate::actions::PALETTE.0,
                crate::actions::PALETTE.1,
                now,
            );
            for ch in "review".chars() {
                press_key(app, terminal, KeyCode::Char(ch), KeyModifiers::NONE, now);
            }
            press_key(app, terminal, KeyCode::Enter, KeyModifiers::NONE, now);
            for ch in "diff panel".chars() {
                press_key(app, terminal, KeyCode::Char(ch), KeyModifiers::NONE, now);
            }
            press_key(app, terminal, KeyCode::Enter, KeyModifiers::NONE, now);
        };

        run_palette_diff_panel(&mut app, &mut terminal);
        assert!(app.diff_panel.is_some());
        assert!(matches!(app.holder(), Holder::DiffPanel(Beneath::Sidebar)));

        run_palette_diff_panel(&mut app, &mut terminal);
        assert!(app.diff_panel.is_none());
        assert!(matches!(app.holder(), Holder::Sidebar(_)));
    }

    #[test]
    fn diff_panel_closes_when_its_worktree_disappears_from_daemon() {
        let (mut app, _inbox, _state) = test_app(120, 24);
        let now = Moment::now();
        app.handle_at(Event::Daemon(Ok(busy_host(2, "work"))), now);
        let views_before = app.layout().views.width;
        app.follow(
            Asked::DiffPanel {
                on: Machine::Local,
                worktree: WorktreeId::of(1).unwrap(),
            },
            now,
        );
        assert!(app.diff_panel.is_some());
        assert!(app.layout().views.width < views_before);

        app.handle_at(Event::Daemon(Ok(Host::default())), now);
        assert!(app.diff_panel.is_none());
        assert_eq!(app.layout().views.width, views_before);
    }

    #[test]
    fn reopening_diff_panel_advances_revision_and_ignores_stale_previous_fetch() {
        let (mut app, _inbox, _state) = test_app(120, 24);
        let now = Moment::now();
        app.handle_at(Event::Daemon(Ok(busy_host(2, "work"))), now);
        let worktree = WorktreeId::of(1).unwrap();
        app.follow(
            Asked::DiffPanel {
                on: Machine::Local,
                worktree,
            },
            now,
        );
        let first_revision = app.diff_panel_revision.unwrap();

        app.close_diff_panel(now.system);
        app.follow(
            Asked::DiffPanel {
                on: Machine::Local,
                worktree,
            },
            now,
        );
        let second_revision = app.diff_panel_revision.unwrap();
        assert!(second_revision > first_revision);

        let make_loaded = |file: &str| {
            let raw = format!(
                "diff --git a/{file} b/{file}\n\
                 --- a/{file}\n\
                 +++ b/{file}\n\
                 @@ -1,1 +1,2 @@\n\
                  fn keep() {{}}\n\
                 +fn added() {{}}\n"
            );
            let read = lune_protocol::diff::ReadDiff::new(
                lune_protocol::said::Said::new("main".to_owned()).unwrap(),
                lune_protocol::said::Said::new("work".to_owned()).unwrap(),
                raw.into_bytes(),
                false,
                Vec::new(),
            )
            .unwrap();
            Arc::new(LoadedDiff::of_diff(&read))
        };

        app.handle_at(
            Event::DiffPanelLoaded {
                on: Machine::Local,
                worktree,
                revision: first_revision,
                loaded: Ok(make_loaded("src/stale.rs")),
            },
            now,
        );
        let still_loading = painted_text(&painted_buffer(&mut app, 120, 24, now)).join("\n");
        assert!(!still_loading.contains("src/stale.rs"), "{still_loading}");

        app.handle_at(
            Event::DiffPanelLoaded {
                on: Machine::Local,
                worktree,
                revision: second_revision,
                loaded: Ok(make_loaded("src/fresh.rs")),
            },
            now,
        );
        let loaded = painted_text(&painted_buffer(&mut app, 120, 24, now)).join("\n");
        assert!(loaded.contains("src/fresh.rs"), "{loaded}");

        app.handle_at(
            Event::DiffPanelLoaded {
                on: Machine::Local,
                worktree,
                revision: first_revision,
                loaded: Ok(make_loaded("src/stale.rs")),
            },
            now,
        );
        let after_late_stale = painted_text(&painted_buffer(&mut app, 120, 24, now)).join("\n");
        assert!(
            after_late_stale.contains("src/fresh.rs"),
            "{after_late_stale}"
        );
        assert!(
            !after_late_stale.contains("src/stale.rs"),
            "{after_late_stale}"
        );
    }

    #[test]
    fn menu_chord_while_diff_panel_is_open_floats_menu_so_keys_and_mouse_agree() {
        let (mut terminal, _written) = test_terminal(120, 24);
        let (mut app, _inbox, _state) = test_app(120, 24);
        let now = Moment::now();
        app.handle_at(Event::Daemon(Ok(busy_host(2, "work"))), now);
        app.give(SplitSide::Sidebar(SidebarSide::Pinned), None, now.system);
        press_key(
            &mut app,
            &mut terminal,
            KeyCode::Char('j'),
            KeyModifiers::NONE,
            now,
        );
        press_key(
            &mut app,
            &mut terminal,
            KeyCode::Char(crate::actions::DIFF_PANEL),
            KeyModifiers::SHIFT,
            now,
        );
        assert!(matches!(app.holder(), Holder::DiffPanel(Beneath::Sidebar)));

        press_key(&mut app, &mut terminal, LEADER.0, LEADER.1, now);
        assert!(
            app.sidebar.floating().is_some(),
            "Space over open diff panel floats the commands menu"
        );
        assert!(matches!(app.holder(), Holder::Sidebar(Holding::Afloat)));

        let worktree = WorktreeId::of(100).unwrap();
        app.open_diff_panel(Machine::Local, worktree, now.system);
        assert!(app.sidebar.floating().is_none());
        assert!(matches!(app.holder(), Holder::DiffPanel(Beneath::Sidebar)));
    }

    #[test]
    fn diff_panel_baselines_git_status_without_spurious_refetch_and_refreshes_label() {
        let (mut app, _inbox, _state) = test_app(120, 24);
        let now = Moment::now();
        let mut host = busy_host(2, "work");
        host.git_statuses.push(GitStatus::Outside.to_api("/w/lune"));
        app.handle_at(Event::Daemon(Ok(host.clone())), now);

        let worktree = WorktreeId::of(100).unwrap();
        app.follow(
            Asked::DiffPanel {
                on: Machine::Local,
                worktree,
            },
            now,
        );
        let open = app.diff_panel.as_ref().unwrap();
        assert_eq!(open.git_status, ObservedGitStatus::Unseen);
        assert_eq!(open.panel.label(), "main");
        assert!(matches!(
            open.flight,
            PanelFlight::InFlight { refetch: false, .. }
        ));

        app.handle_at(Event::Daemon(Ok(host.clone())), now);
        let open = app.diff_panel.as_ref().unwrap();
        assert_eq!(
            open.git_status,
            ObservedGitStatus::Seen(Some(GitStatus::Outside))
        );
        assert!(
            matches!(open.flight, PanelFlight::InFlight { refetch: false, .. }),
            "first daemon snapshot baselines git status without scheduling a duplicate refetch"
        );

        let mut updated = host;
        let Some(luned::api::projects::Held::Kept(kept)) =
            updated.projects.as_mut().and_then(|p| p.held.as_mut())
        else {
            panic!("busy_host keeps projects");
        };
        let Some(luned::api::project::Holds::Clone(clone)) = kept.projects[0].holds.as_mut() else {
            panic!("busy_host holds a clone project");
        };
        clone.worktrees[0].name = "renamed".to_owned();
        updated.git_statuses = vec![
            GitStatus::NoCheckout {
                repository: Said::new("lune".to_owned()).unwrap(),
            }
            .to_api("/w/lune"),
        ];
        app.handle_at(Event::Daemon(Ok(updated)), now);
        let open = app.diff_panel.as_ref().unwrap();
        assert_eq!(open.panel.label(), "renamed");
        assert!(
            matches!(open.flight, PanelFlight::InFlight { refetch: true, .. }),
            "subsequent git status change schedules a refetch"
        );
    }

    #[test]
    fn step_left_from_home_and_leave_with_diff_panel_open_keep_holder_consistent() {
        let (mut app, _inbox, _state) = test_app(120, 24);
        let now = Moment::now();
        app.handle_at(Event::Daemon(Ok(busy_host(2, "work"))), now);
        app.go_home(&Machine::Local, ProjectId::of(1).unwrap(), now.system);
        app.give(SplitSide::Session(ViewMode::Insert), None, now.system);
        assert!(app.home().is_some());

        app.open_diff_panel(Machine::Local, WorktreeId::of(100).unwrap(), now.system);
        assert!(matches!(app.holder(), Holder::DiffPanel(Beneath::Terminal)));

        let no_box = app.no_box().unwrap();
        app.step(Direction::Left, no_box, now.system);
        assert!(matches!(app.holder(), Holder::DiffPanel(Beneath::Sidebar)));

        app.enter_insert(now.system);
        assert!(matches!(app.holder(), Holder::DiffPanel(Beneath::Terminal)));
    }

    #[test]
    fn dictation_over_waiting_floating_menu_with_diff_panel_open_does_not_panic() {
        let (mut app, _inbox, _state) = test_app(120, 24);
        let now = Moment::now();
        app.handle_at(Event::Daemon(Ok(swept_host())), now);
        let worktree = WorktreeId::of(100).unwrap();
        app.go_worktree(&Machine::Local, worktree, None, now.system);
        app.give(SplitSide::Session(ViewMode::Insert), None, now.system);
        let swept = app.context();

        app.open_diff_panel(Machine::Local, worktree, now.system);
        assert!(matches!(app.holder(), Holder::DiffPanel(Beneath::Terminal)));

        float_sweep(&mut app, &swept);
        assert!(app.sidebar.floating_waits());
        assert!(matches!(app.holder(), Holder::Sidebar(Holding::Afloat)));

        assert!(
            app.take_dictation_target().is_none(),
            "dictation does not start while diff panel sits beneath a waiting floating menu"
        );
        assert!(app.sidebar.floating_waits());
        assert!(app.diff_panel.is_some());
    }

    #[test]
    fn log_window_restores_sidebar_focus_when_closed_by_key_command_or_resize() {
        let (mut terminal, _written) = test_terminal(120, 24);
        let (mut app, _inbox, _state) = test_app(120, 24);
        let now = Moment::now();
        app.handle_at(Event::Daemon(Ok(busy_host(2, "work"))), now);
        app.give(SplitSide::Sidebar(SidebarSide::Pinned), None, now.system);
        let sidebar_focused = app.sidebar.view();

        app.follow(Asked::Log(LogCommand::Open), now);
        assert!(matches!(app.holder(), Holder::Log(Beneath::Sidebar)));
        assert_ne!(
            app.sidebar.view(),
            sidebar_focused,
            "opening log lends sidebar focus"
        );

        press_key(
            &mut app,
            &mut terminal,
            KeyCode::Esc,
            KeyModifiers::NONE,
            now,
        );
        assert!(app.log.is_none());
        assert_eq!(
            app.sidebar.view(),
            sidebar_focused,
            "closing log via Esc restores sidebar focus"
        );

        app.follow(Asked::Log(LogCommand::Open), now);
        assert_ne!(app.sidebar.view(), sidebar_focused);
        app.follow(Asked::Log(LogCommand::Close), now);
        assert!(app.log.is_none());
        assert_eq!(
            app.sidebar.view(),
            sidebar_focused,
            "closing log via command restores sidebar focus"
        );

        app.follow(Asked::Log(LogCommand::Open), now);
        assert_ne!(app.sidebar.view(), sidebar_focused);
        app.handle_at(Event::Input(Input::Resize(40, 24)), now);
        assert!(app.log.is_none());
        app.handle_at(Event::Input(Input::Resize(120, 24)), now);
        app.sidebar.dismiss_every_notice();
        assert_eq!(
            app.sidebar.view(),
            sidebar_focused,
            "auto-closing log on resize restores sidebar focus"
        );
    }

    #[test]
    fn flash_labels_tiled_views_on_right_and_focuses_tile_in_normal_when_hidden_from_sidebar() {
        let (mut terminal, _written) = test_terminal(120, 24);
        let (mut app, _inbox, _state) = test_app(120, 24);
        let now = Moment::now();
        app.handle_at(Event::Daemon(Ok(busy_host(2, "work"))), now);
        let worktree = WorktreeId::of(100).unwrap();
        app.go_worktree(&Machine::Local, worktree, None, now.system);
        let shown_number = app.viewed().unwrap().number();
        app.handle_at(
            Event::Shown(
                shown_number,
                luned::Heard::Laid {
                    laid: terminal_laid_for(100, &[(1, 1), (2, 2)], 1),
                    heard: luned::Echoed::Unnumbered,
                },
            ),
            now,
        );
        app.give(SplitSide::Sidebar(SidebarSide::Pinned), None, now.system);
        press_key(
            &mut app,
            &mut terminal,
            KeyCode::Char('s'),
            KeyModifiers::NONE,
            now,
        );
        assert_eq!(app.sidebar.holding(), Holding::Flash);

        let tile_one = flash::TargetId::View(Machine::Local, ViewId::of(1).unwrap());
        let tile_two = flash::TargetId::View(Machine::Local, ViewId::of(2).unwrap());
        let Some(flash::Badge::One(two_key)) = app.sidebar.flash().unwrap().label_of(&tile_two)
        else {
            panic!("second right-side tile gets a single-letter label");
        };
        assert!(app.sidebar.flash().unwrap().label_of(&tile_one).is_some());

        let buffer = painted_buffer(&mut app, 120, 24, now);
        let views_rect = app.layout().views;
        let has_yellow_badge = (views_rect.left()..views_rect.right()).any(|x| {
            (views_rect.top()..views_rect.bottom())
                .any(|y| buffer.cell((x, y)).unwrap().bg == crate::moonlight::YELLOW)
        });
        assert!(has_yellow_badge, "right-side tiles paint flash badges");

        press_key(
            &mut app,
            &mut terminal,
            KeyCode::Char(two_key.as_char()),
            KeyModifiers::NONE,
            now,
        );
        assert_eq!(app.sidebar.holding(), Holding::Nothing);
        assert_eq!(
            app.pane.side(),
            SplitSide::Sidebar(SidebarSide::Pinned),
            "plain label on a visible sidebar view row keeps focus in the sidebar"
        );
        assert_eq!(app.mode(), statusbar::Mode::Normal);

        press_key(
            &mut app,
            &mut terminal,
            KeyCode::Char('h'),
            KeyModifiers::NONE,
            now,
        );
        press_key(
            &mut app,
            &mut terminal,
            KeyCode::Char('s'),
            KeyModifiers::NONE,
            now,
        );
        let Some(flash::Badge::One(tile_two_key)) =
            app.sidebar.flash().unwrap().label_of(&tile_two)
        else {
            panic!("folded view shown as a right tile keeps a single-letter label");
        };
        press_key(
            &mut app,
            &mut terminal,
            KeyCode::Char(tile_two_key.as_char()),
            KeyModifiers::NONE,
            now,
        );
        assert_eq!(app.sidebar.holding(), Holding::Nothing);
        assert_eq!(
            app.pane.side(),
            SplitSide::Session(ViewMode::Normal),
            "plain label on a right-side tile focuses that tile in Normal, not Insert"
        );
        assert_eq!(app.mode(), statusbar::Mode::Normal);

        press_key(
            &mut app,
            &mut terminal,
            KeyCode::Char('s'),
            KeyModifiers::NONE,
            now,
        );
        let Some(flash::Badge::One(tile_one_key)) =
            app.sidebar.flash().unwrap().label_of(&tile_one)
        else {
            panic!("first folded right tile gets a single-letter label");
        };
        press_key(
            &mut app,
            &mut terminal,
            KeyCode::Char(tile_one_key.as_char().to_ascii_uppercase()),
            KeyModifiers::SHIFT,
            now,
        );
        assert_eq!(
            app.pane.side(),
            SplitSide::Session(ViewMode::Insert),
            "Shift label on a right-side tile enters Insert"
        );
        assert_eq!(app.mode(), statusbar::Mode::Insert);
    }

    #[test]
    fn collapsed_sidebar_expands_during_flash_and_collapses_after() {
        let (mut terminal, _written) = test_terminal(100, 20);
        let (mut app, _inbox, _state) = test_app(100, 20);
        let now = Moment::now();
        app.handle_at(Event::Daemon(Ok(busy_host(2, "work"))), now);
        let worktree = WorktreeId::of(100).unwrap();
        app.go_worktree(&Machine::Local, worktree, None, now.system);
        let shown_number = app.viewed().unwrap().number();
        app.handle_at(
            Event::Shown(
                shown_number,
                luned::Heard::Laid {
                    laid: terminal_laid_for(100, &[(1, 1), (2, 2)], 1),
                    heard: luned::Echoed::Unnumbered,
                },
            ),
            now,
        );
        app.give(SplitSide::Collapsed(ViewMode::Insert), None, now.system);
        assert!(app.pane.collapsed());

        app.open_flash(now.system);
        assert!(!app.pane.collapsed(), "flash expands a collapsed sidebar");
        assert_eq!(app.sidebar.holding(), Holding::Flash);
        terminal.draw(|frame| app.paint(frame)).unwrap();

        press_key(
            &mut app,
            &mut terminal,
            KeyCode::Esc,
            KeyModifiers::NONE,
            now,
        );
        assert!(app.pane.collapsed(), "Esc collapses the sidebar back");
        assert_eq!(app.sidebar.holding(), Holding::Nothing);

        app.open_flash(now.system);
        assert!(!app.pane.collapsed());
        let flash::ViewStage::Typing { labels } = app.sidebar.flash().unwrap().view().stage else {
            panic!("flash starts in typing stage");
        };
        let flash::Label::One(key_char) = labels.first().expect("at least one flash label").1
        else {
            panic!("first target gets a single-letter label");
        };
        press_key(
            &mut app,
            &mut terminal,
            KeyCode::Char(key_char.as_char().to_ascii_uppercase()),
            KeyModifiers::SHIFT,
            now,
        );
        assert_eq!(
            app.pane.side(),
            SplitSide::Collapsed(ViewMode::Insert),
            "Shift label enters Insert and collapses the sidebar back"
        );
        assert_eq!(app.mode(), statusbar::Mode::Insert);

        app.open_flash(now.system);
        assert!(!app.pane.collapsed());
        let flash::ViewStage::Typing { labels } = app.sidebar.flash().unwrap().view().stage else {
            panic!("flash starts in typing stage");
        };
        let flash::Label::One(key_char) = labels.first().expect("at least one flash label").1
        else {
            panic!("first target gets a single-letter label");
        };
        press_key(
            &mut app,
            &mut terminal,
            KeyCode::Char(key_char.as_char()),
            KeyModifiers::NONE,
            now,
        );
        assert!(
            !app.pane.collapsed(),
            "plain label keeps the sidebar open while focus stays in it"
        );
        assert_eq!(
            app.pane.side(),
            SplitSide::Sidebar(SidebarSide::Peek(Peek::Browsing))
        );
        assert_eq!(app.mode(), statusbar::Mode::Normal);

        press_key(
            &mut app,
            &mut terminal,
            KeyCode::Enter,
            KeyModifiers::NONE,
            now,
        );
        assert_eq!(
            app.pane.side(),
            SplitSide::Collapsed(ViewMode::Insert),
            "leaving the sidebar after a collapsed plain flash collapses it again"
        );
        assert_eq!(app.mode(), statusbar::Mode::Insert);
    }

    #[test]
    fn flash_plain_label_then_dd_closes_view_and_leaves_sidebar_ready_for_next_flash() {
        let (mut terminal, _written) = test_terminal(120, 24);
        let (mut app, _inbox, _state) = test_app(120, 24);
        let now = Moment::now();
        app.handle_at(Event::Daemon(Ok(three_worktree_host())), now);
        let main_worktree = WorktreeId::of(100).unwrap();
        let feat_worktree = WorktreeId::of(200).unwrap();
        app.go_worktree(&Machine::Local, main_worktree, None, now.system);
        let shown = app.viewed().unwrap().number();
        app.handle_at(
            Event::Shown(
                shown,
                luned::Heard::Laid {
                    laid: terminal_laid_for(100, &[(1, 1)], 1),
                    heard: luned::Echoed::Unnumbered,
                },
            ),
            now,
        );

        for start_collapsed in [false, true] {
            if start_collapsed {
                app.give(SplitSide::Collapsed(ViewMode::Normal), None, now.system);
            } else {
                app.give(SplitSide::Sidebar(SidebarSide::Pinned), None, now.system);
            }
            let _ = app.take_effects();

            press_key(
                &mut app,
                &mut terminal,
                KeyCode::Char('s'),
                KeyModifiers::NONE,
                now,
            );
            assert_eq!(app.sidebar.holding(), Holding::Flash);
            let target = flash::TargetId::View(Machine::Local, ViewId::of(3).unwrap());
            let Some(flash::Badge::One(label)) = app.sidebar.flash().unwrap().label_of(&target)
            else {
                panic!("target view gets a single-letter label");
            };
            press_key(
                &mut app,
                &mut terminal,
                KeyCode::Char(label.as_char()),
                KeyModifiers::NONE,
                now,
            );
            assert_eq!(app.sidebar.holding(), Holding::Nothing);
            assert_eq!(app.viewed().map(Viewed::worktree), Some(feat_worktree));
            assert_eq!(app.mode(), statusbar::Mode::Normal);
            assert!(app.pane.is_sidebar());
            assert!(!app.pane.collapsed());
            assert!(
                matches!(
                    app.sidebar.lit_place(),
                    Some(Place::View(view)) if view.view() == ViewKey::terminal(3)
                ),
                "plain flash label lights the chosen view row: {:?}",
                app.sidebar.lit_place()
            );

            press_key(
                &mut app,
                &mut terminal,
                KeyCode::Char('d'),
                KeyModifiers::NONE,
                now,
            );
            press_key(
                &mut app,
                &mut terminal,
                KeyCode::Char('d'),
                KeyModifiers::NONE,
                now,
            );
            let effects = app.take_effects();
            assert!(
                effects.iter().any(|effect| matches!(
                    effect,
                    Effect::Close {
                        on: Machine::Local,
                        act: Act::View(view),
                        ..
                    } if *view == ViewKey::terminal(3)
                )),
                "s <label> d d closes the labelled view: {effects:?}"
            );
            assert!(
                app.pane.is_sidebar(),
                "d d after plain flash leaves focus in the sidebar"
            );
            assert_eq!(app.mode(), statusbar::Mode::Normal);

            press_key(
                &mut app,
                &mut terminal,
                KeyCode::Char('s'),
                KeyModifiers::NONE,
                now,
            );
            assert_eq!(
                app.sidebar.holding(),
                Holding::Flash,
                "sidebar is immediately ready for the next s"
            );
            press_key(
                &mut app,
                &mut terminal,
                KeyCode::Esc,
                KeyModifiers::NONE,
                now,
            );
            assert_eq!(app.sidebar.holding(), Holding::Nothing);
            assert!(
                app.pane.is_sidebar(),
                "Esc on a second s from sidebar stays in the sidebar"
            );

            if start_collapsed {
                press_key(&mut app, &mut terminal, RIGHT.0, RIGHT.1, now);
                assert_eq!(
                    app.pane.side(),
                    SplitSide::Collapsed(ViewMode::Normal),
                    "leaving the sidebar with Ctrl l collapses it again"
                );
            }
        }
    }

    #[test]
    fn flash_tile_label_and_folded_project_from_open_and_collapsed_sidebar() {
        let (mut terminal, _written) = test_terminal(120, 24);
        let (mut app, _inbox, _state) = test_app(120, 24);
        let now = Moment::now();
        app.handle_at(Event::Daemon(Ok(busy_host(2, "work"))), now);
        let worktree = WorktreeId::of(100).unwrap();
        app.go_worktree(&Machine::Local, worktree, None, now.system);
        let shown = app.viewed().unwrap().number();
        app.handle_at(
            Event::Shown(
                shown,
                luned::Heard::Laid {
                    laid: terminal_laid_for(100, &[(1, 1), (2, 2)], 1),
                    heard: luned::Echoed::Unnumbered,
                },
            ),
            now,
        );
        app.give(SplitSide::Session(ViewMode::Insert), None, now.system);
        app.give(SplitSide::Sidebar(SidebarSide::Pinned), None, now.system);
        press_key(
            &mut app,
            &mut terminal,
            KeyCode::Char('h'),
            KeyModifiers::NONE,
            now,
        );

        let tile_one = flash::TargetId::View(Machine::Local, ViewId::of(1).unwrap());
        let tile_two = flash::TargetId::View(Machine::Local, ViewId::of(2).unwrap());

        app.give(SplitSide::Collapsed(ViewMode::Normal), None, now.system);
        press_key(
            &mut app,
            &mut terminal,
            KeyCode::Char('s'),
            KeyModifiers::NONE,
            now,
        );
        let Some(flash::Badge::One(two_key)) = app.sidebar.flash().unwrap().label_of(&tile_two)
        else {
            panic!("second right-side tile gets a single-letter label while worktree is folded");
        };
        press_key(
            &mut app,
            &mut terminal,
            KeyCode::Char(two_key.as_char()),
            KeyModifiers::NONE,
            now,
        );
        assert_eq!(
            app.pane.side(),
            SplitSide::Collapsed(ViewMode::Normal),
            "plain tile label from collapsed sidebar focuses tile in Normal and collapses sidebar"
        );
        assert_eq!(app.mode(), statusbar::Mode::Normal);

        press_key(
            &mut app,
            &mut terminal,
            KeyCode::Char('s'),
            KeyModifiers::NONE,
            now,
        );
        let Some(flash::Badge::One(one_key)) = app.sidebar.flash().unwrap().label_of(&tile_one)
        else {
            panic!("first right-side tile gets a single-letter label while worktree is folded");
        };
        press_key(
            &mut app,
            &mut terminal,
            KeyCode::Char(one_key.as_char().to_ascii_uppercase()),
            KeyModifiers::SHIFT,
            now,
        );
        assert_eq!(
            app.pane.side(),
            SplitSide::Collapsed(ViewMode::Insert),
            "Shift tile label from collapsed sidebar enters Insert and collapses sidebar"
        );
        assert_eq!(app.mode(), statusbar::Mode::Insert);

        app.give(SplitSide::Sidebar(SidebarSide::Pinned), None, now.system);
        press_key(
            &mut app,
            &mut terminal,
            KeyCode::Char('h'),
            KeyModifiers::NONE,
            now,
        );
        let project_target = flash::TargetId::Project(Machine::Local, ProjectId::of(1).unwrap());
        press_key(
            &mut app,
            &mut terminal,
            KeyCode::Char('s'),
            KeyModifiers::NONE,
            now,
        );
        let Some(flash::Badge::One(project_key)) =
            app.sidebar.flash().unwrap().label_of(&project_target)
        else {
            panic!("folded project gets a single-letter label from open sidebar");
        };
        press_key(
            &mut app,
            &mut terminal,
            KeyCode::Char(project_key.as_char()),
            KeyModifiers::NONE,
            now,
        );
        assert_eq!(
            app.pane.side(),
            SplitSide::Sidebar(SidebarSide::Pinned),
            "plain label on folded project from open sidebar unfolds and stops in sidebar"
        );
        press_key(
            &mut app,
            &mut terminal,
            KeyCode::Char('h'),
            KeyModifiers::NONE,
            now,
        );
        app.give(SplitSide::Collapsed(ViewMode::Normal), None, now.system);
        press_key(
            &mut app,
            &mut terminal,
            KeyCode::Char('s'),
            KeyModifiers::NONE,
            now,
        );
        let Some(flash::Badge::One(project_key)) =
            app.sidebar.flash().unwrap().label_of(&project_target)
        else {
            panic!("folded project gets a single-letter label from collapsed sidebar");
        };
        press_key(
            &mut app,
            &mut terminal,
            KeyCode::Char(project_key.as_char()),
            KeyModifiers::NONE,
            now,
        );
        assert_eq!(
            app.pane.side(),
            SplitSide::Sidebar(SidebarSide::Peek(Peek::Browsing)),
            "plain label on folded project from collapsed sidebar unfolds and stays in sidebar"
        );
        assert!(!app.pane.collapsed());
        press_key(
            &mut app,
            &mut terminal,
            KeyCode::Char('h'),
            KeyModifiers::NONE,
            now,
        );
        app.give(SplitSide::Collapsed(ViewMode::Normal), None, now.system);
        press_key(
            &mut app,
            &mut terminal,
            KeyCode::Char('s'),
            KeyModifiers::NONE,
            now,
        );
        let Some(flash::Badge::One(project_key)) =
            app.sidebar.flash().unwrap().label_of(&project_target)
        else {
            panic!("folded project gets a single-letter label from collapsed sidebar for Shift");
        };
        press_key(
            &mut app,
            &mut terminal,
            KeyCode::Char(project_key.as_char().to_ascii_uppercase()),
            KeyModifiers::SHIFT,
            now,
        );
        assert_eq!(
            app.pane.side(),
            SplitSide::Sidebar(SidebarSide::Peek(Peek::Browsing)),
            "Shift label on folded project from collapsed sidebar unfolds and stays in sidebar"
        );
        assert!(!app.pane.collapsed());
        press_key(&mut app, &mut terminal, RIGHT.0, RIGHT.1, now);
        assert_eq!(
            app.pane.side(),
            SplitSide::Collapsed(ViewMode::Normal),
            "leaving sidebar after folded project plain flash collapses it again"
        );
    }

    #[test]
    fn unview_during_collapsed_flash_handles_esc_and_picker_without_panicking() {
        let (mut terminal, _written) = test_terminal(100, 20);
        let (mut app, _inbox, _state) = test_app(100, 20);
        let now = Moment::now();
        app.handle_at(Event::Daemon(Ok(busy_host(2, "work"))), now);
        app.go_worktree(
            &Machine::Local,
            WorktreeId::of(100).unwrap(),
            None,
            now.system,
        );
        app.give(SplitSide::Collapsed(ViewMode::Normal), None, now.system);

        app.open_flash(now.system);
        assert_eq!(
            app.pane.side(),
            SplitSide::Sidebar(SidebarSide::Peek(Peek::Flash))
        );
        assert_eq!(app.sidebar.holding(), Holding::Flash);

        app.unview(now.system);
        assert!(app.pane.is_sidebar_only());
        assert_eq!(app.pane.side(), SplitSide::Sidebar(SidebarSide::Pinned));

        press_key(
            &mut app,
            &mut terminal,
            KeyCode::Esc,
            KeyModifiers::NONE,
            now,
        );
        assert_eq!(app.sidebar.holding(), Holding::Nothing);
        assert_eq!(app.pane.side(), SplitSide::Sidebar(SidebarSide::Pinned));

        app.go_worktree(
            &Machine::Local,
            WorktreeId::of(100).unwrap(),
            None,
            now.system,
        );
        app.give(SplitSide::Collapsed(ViewMode::Normal), None, now.system);
        app.open_flash(now.system);
        app.unview(now.system);
        app.open_picker(List::Worktrees, now.system);
        assert!(matches!(app.over, Some(Over::Picker(_))));
        assert_eq!(app.pane.side(), SplitSide::Sidebar(SidebarSide::Pinned));
    }

    #[test]
    fn pasting_in_flight_pull_during_collapsed_flash_closes_flash_and_focuses_making() {
        let (mut app, _inbox, _state) = test_app(100, 20);
        let now = Moment::now();
        app.handle_at(Event::Daemon(Ok(busy_host(2, "work"))), now);
        let url = "https://github.com/owner/repo/pull/42";
        let menu = start_test_pull(&mut app, url, menu::Pull::Review, Origin::Sidebar, now);
        app.go_worktree(
            &Machine::Local,
            WorktreeId::of(100).unwrap(),
            None,
            now.system,
        );
        app.give(SplitSide::Collapsed(ViewMode::Normal), None, now.system);

        app.open_flash(now.system);
        assert_eq!(app.sidebar.holding(), Holding::Flash);
        assert_eq!(
            app.pane.side(),
            SplitSide::Sidebar(SidebarSide::Peek(Peek::Flash))
        );

        app.handle_at(Event::Input(Input::Paste(url.to_owned())), now);
        assert_eq!(
            app.sidebar.holding(),
            Holding::Nothing,
            "pasting an already-making link exits flash"
        );
        assert_eq!(
            making_shown(&app),
            Some(menu),
            "pasting an already-making link shows its making view"
        );
        assert_eq!(
            app.pane.side(),
            SplitSide::Collapsed(ViewMode::Normal),
            "TakeRight leaves the peeking sidebar and collapses it"
        );
    }

    #[test]
    fn left_click_in_sidebar_during_collapsed_flash_promotes_peek_to_browsing() {
        let (mut terminal, _written) = test_terminal(100, 20);
        let (mut app, _inbox, _state) = test_app(100, 20);
        let now = Moment::now();
        app.handle_at(Event::Daemon(Ok(busy_host(2, "work"))), now);
        app.go_worktree(
            &Machine::Local,
            WorktreeId::of(100).unwrap(),
            None,
            now.system,
        );
        app.give(SplitSide::Collapsed(ViewMode::Normal), None, now.system);
        app.open_flash(now.system);
        terminal.draw(|frame| app.paint(frame)).unwrap();
        assert_eq!(
            app.pane.side(),
            SplitSide::Sidebar(SidebarSide::Peek(Peek::Flash))
        );

        let down = MouseEvent {
            kind: MouseEventKind::Down(MouseButton::Left),
            column: 1,
            row: 18,
            modifiers: KeyModifiers::NONE,
        };
        app.handle_at(Event::Input(Input::Mouse(down)), now);
        assert_eq!(app.sidebar.holding(), Holding::Press);
        assert_eq!(
            app.pane.side(),
            SplitSide::Sidebar(SidebarSide::Peek(Peek::Browsing))
        );
    }

    #[test]
    fn non_left_click_in_sidebar_during_collapsed_flash_closes_flash_and_promotes_peek_to_browsing()
    {
        let (mut terminal, _written) = test_terminal(100, 20);
        let (mut app, _inbox, _state) = test_app(100, 20);
        let now = Moment::now();
        app.handle_at(Event::Daemon(Ok(busy_host(2, "work"))), now);
        app.go_worktree(
            &Machine::Local,
            WorktreeId::of(100).unwrap(),
            None,
            now.system,
        );

        for button in [MouseButton::Right, MouseButton::Middle] {
            app.give(SplitSide::Collapsed(ViewMode::Normal), None, now.system);
            app.open_flash(now.system);
            terminal.draw(|frame| app.paint(frame)).unwrap();
            assert_eq!(app.sidebar.holding(), Holding::Flash);
            assert_eq!(
                app.pane.side(),
                SplitSide::Sidebar(SidebarSide::Peek(Peek::Flash))
            );

            let down = MouseEvent {
                kind: MouseEventKind::Down(button),
                column: 1,
                row: 18,
                modifiers: KeyModifiers::NONE,
            };
            app.handle_at(Event::Input(Input::Mouse(down)), now);
            assert_eq!(app.sidebar.holding(), Holding::Nothing);
            assert!(app.sidebar.flash().is_none());
            assert_eq!(
                app.pane.side(),
                SplitSide::Sidebar(SidebarSide::Peek(Peek::Browsing))
            );

            press_key(&mut app, &mut terminal, RIGHT.0, RIGHT.1, now);
            assert_eq!(
                app.pane.side(),
                SplitSide::Collapsed(ViewMode::Normal),
                "leaving sidebar after {button:?}-click collapses peeking sidebar again"
            );
        }
    }

    #[test]
    fn pasting_a_link_during_collapsed_flash_exits_flash_without_panicking() {
        let (mut terminal, _written) = test_terminal(100, 20);
        let (mut app, _inbox, _state) = test_app(100, 20);
        let now = Moment::now();
        app.handle_at(Event::Daemon(Ok(busy_host(2, "work"))), now);
        app.go_worktree(
            &Machine::Local,
            WorktreeId::of(100).unwrap(),
            None,
            now.system,
        );
        app.give(SplitSide::Collapsed(ViewMode::Insert), None, now.system);
        assert!(app.pane.collapsed());

        app.open_flash(now.system);
        assert_eq!(app.sidebar.holding(), Holding::Flash);
        assert_eq!(
            app.pane.side(),
            SplitSide::Sidebar(SidebarSide::Peek(Peek::Flash))
        );

        app.handle_at(
            Event::Input(Input::Paste(
                "https://github.com/owner/repo/pull/42".to_owned(),
            )),
            now,
        );
        assert_ne!(app.sidebar.holding(), Holding::Flash);
        assert_eq!(
            app.pane.side(),
            SplitSide::Sidebar(SidebarSide::Peek(Peek::Browsing))
        );
        terminal.draw(|frame| app.paint(frame)).unwrap();
    }

    #[test]
    fn opening_flash_from_session_focuses_sidebar_and_keeps_it_open() {
        let (mut terminal, _written) = test_terminal(100, 20);
        let (mut app, _inbox, _state) = test_app(100, 20);
        let now = Moment::now();
        app.handle_at(Event::Daemon(Ok(busy_host(2, "work"))), now);
        app.go_worktree(
            &Machine::Local,
            WorktreeId::of(100).unwrap(),
            None,
            now.system,
        );

        app.give(SplitSide::Session(ViewMode::Insert), None, now.system);
        app.open_flash(now.system);
        assert_eq!(app.sidebar.holding(), Holding::Flash);
        assert_eq!(app.pane.side(), SplitSide::Sidebar(SidebarSide::Pinned));
        press_key(
            &mut app,
            &mut terminal,
            KeyCode::Esc,
            KeyModifiers::NONE,
            now,
        );
        assert_eq!(app.sidebar.holding(), Holding::Nothing);
        assert_eq!(app.pane.side(), SplitSide::Sidebar(SidebarSide::Pinned));
    }

    #[test]
    fn leaving_collapsed_flash_restores_collapsed_sidebar() {
        let (mut app, _inbox, _state) = test_app(100, 20);
        let now = Moment::now();
        app.handle_at(Event::Daemon(Ok(busy_host(2, "work"))), now);
        app.go_worktree(
            &Machine::Local,
            WorktreeId::of(100).unwrap(),
            None,
            now.system,
        );

        app.give(SplitSide::Collapsed(ViewMode::Insert), None, now.system);
        app.open_flash(now.system);
        assert!(!app.pane.collapsed());
        app.enter_insert(now.system);
        assert!(
            app.pane.collapsed(),
            "leave collapses back after collapsed flash"
        );
        assert_eq!(app.sidebar.holding(), Holding::Nothing);
    }

    #[test]
    fn closing_picker_opened_during_collapsed_flash_restores_collapsed_sidebar() {
        let (mut terminal, _written) = test_terminal(100, 20);
        let (mut app, _inbox, _state) = test_app(100, 20);
        let now = Moment::now();
        app.handle_at(Event::Daemon(Ok(busy_host(2, "work"))), now);
        app.go_worktree(
            &Machine::Local,
            WorktreeId::of(100).unwrap(),
            None,
            now.system,
        );

        app.give(SplitSide::Collapsed(ViewMode::Insert), None, now.system);
        app.open_flash(now.system);
        assert!(!app.pane.collapsed());
        app.open_picker(List::Worktrees, now.system);
        press_key(
            &mut app,
            &mut terminal,
            KeyCode::Esc,
            KeyModifiers::NONE,
            now,
        );
        assert!(
            app.pane.collapsed(),
            "closing picker opened during collapsed flash restores collapse"
        );
    }

    #[test]
    fn event_shown_syncs_flash_tiles_before_paint() {
        let (mut app, _inbox, _state) = test_app(120, 24);
        let now = Moment::now();
        app.handle_at(Event::Daemon(Ok(busy_host(2, "work"))), now);
        let worktree = WorktreeId::of(100).unwrap();
        app.go_worktree(&Machine::Local, worktree, None, now.system);
        let shown_number = app.viewed().unwrap().number();

        app.give(SplitSide::Sidebar(SidebarSide::Pinned), None, now.system);
        app.open_flash(now.system);
        assert_eq!(app.sidebar.holding(), Holding::Flash);

        let tile_one = flash::TargetId::View(Machine::Local, ViewId::of(98).unwrap());
        let tile_two = flash::TargetId::View(Machine::Local, ViewId::of(99).unwrap());
        assert!(app.sidebar.flash().unwrap().label_of(&tile_one).is_none());
        assert!(app.sidebar.flash().unwrap().label_of(&tile_two).is_none());

        let laid = {
            use luned::api::{show_request, show_response};
            luned::Laid::heard(show_response::Laid {
                worktree: worktree.get(),
                size: Some(show_request::Size {
                    columns: 80,
                    rows: 22,
                }),
                views: vec![
                    show_response::View {
                        id: 98,
                        rect: Some(show_response::Rect {
                            column: 0,
                            row: 0,
                            columns: 40,
                            rows: 22,
                        }),
                        found: Some(show_response::view::Found::Welcome(())),
                        phone_size: None,
                    },
                    show_response::View {
                        id: 99,
                        rect: Some(show_response::Rect {
                            column: 40,
                            row: 0,
                            columns: 40,
                            rows: 22,
                        }),
                        found: Some(show_response::view::Found::Welcome(())),
                        phone_size: None,
                    },
                ],
                shown: Some(show_response::laid::Shown::Tiled(98)),
                version: None,
                tabs: Vec::new(),
            })
            .unwrap()
        };
        app.handle_at(
            Event::Shown(
                shown_number,
                luned::Heard::Laid {
                    laid,
                    heard: luned::Echoed::Unnumbered,
                },
            ),
            now,
        );
        assert!(
            app.sidebar.flash().unwrap().label_of(&tile_one).is_some()
                && app.sidebar.flash().unwrap().label_of(&tile_two).is_some(),
            "Event::Shown syncs flash tiles immediately without waiting for paint"
        );

        let other_worktree = WorktreeId::of(200).unwrap();
        app.go_worktree(&Machine::Local, other_worktree, None, now.system);
        assert!(
            app.sidebar.flash().unwrap().label_of(&tile_one).is_none()
                && app.sidebar.flash().unwrap().label_of(&tile_two).is_none(),
            "go_worktree clears stale flash tiles immediately without waiting for paint"
        );
    }

    fn terminal_laid(views: &[(u64, u32)], focused: u64) -> luned::Laid {
        terminal_laid_for(100, views, focused)
    }

    fn terminal_laid_for(worktree: u64, views: &[(u64, u32)], focused: u64) -> luned::Laid {
        use luned::api::{show_request, show_response};
        let columns = u32::try_from(views.len() * 40).unwrap();
        let views = views
            .iter()
            .enumerate()
            .map(|(index, &(view_id, terminal_id))| show_response::View {
                id: view_id,
                rect: Some(show_response::Rect {
                    column: u32::try_from(index * 40).unwrap(),
                    row: 0,
                    columns: 40,
                    rows: 22,
                }),
                found: Some(show_response::view::Found::Key(
                    luned::api::TerminalKey::from(TerminalKey {
                        id: std::num::NonZeroU32::new(terminal_id).unwrap(),
                        made: lune_domain::mux::OwnMade::from_nanos(1),
                    }),
                )),
                phone_size: None,
            })
            .collect();
        luned::Laid::heard(show_response::Laid {
            worktree,
            size: Some(show_request::Size { columns, rows: 22 }),
            views,
            shown: Some(show_response::laid::Shown::Tiled(focused)),
            version: None,
            tabs: Vec::new(),
        })
        .unwrap()
    }

    fn painted_bar_row(app: &mut App, columns: u16, rows: u16, now: Moment) -> String {
        let buffer = painted_buffer(app, columns, rows, now);
        (0..columns)
            .map(|x| buffer[(x, rows - 1)].symbol())
            .collect()
    }

    #[test]
    fn insert_passes_ctrl_space_and_ctrl_a_b_h_j_k_l_q_to_terminal_and_esc_enters_normal() {
        let (mut terminal, _written) = test_terminal(120, 24);
        let (mut app, _inbox, _state) = test_app(120, 24);
        let now = Moment::now();
        app.handle_at(Event::Daemon(Ok(busy_host(2, "work"))), now);
        assert_eq!(app.mode(), statusbar::Mode::Normal);
        assert!(
            painted_bar_row(&mut app, 120, 24, now).contains(&statusbar::mode_shown("NORMAL")),
            "sidebar shows NORMAL"
        );

        let worktree = WorktreeId::of(100).unwrap();
        app.go_worktree(&Machine::Local, worktree, None, now.system);
        let shown_number = app.viewed().unwrap().number();
        app.handle_at(
            Event::Shown(
                shown_number,
                luned::Heard::Laid {
                    laid: terminal_laid(&[(1, 11)], 1),
                    heard: luned::Echoed::Unnumbered,
                },
            ),
            now,
        );
        app.give(SplitSide::Session(ViewMode::Insert), None, now.system);
        assert_eq!(app.mode(), statusbar::Mode::Insert);
        assert!(
            painted_bar_row(&mut app, 120, 24, now).contains(&statusbar::mode_shown("INSERT")),
            "terminal Insert shows INSERT"
        );
        let _ = app.shown().take_unsent_keys();

        let forwarded = [
            (KeyCode::Char(' '), KeyModifiers::CONTROL),
            (KeyCode::Char('a'), KeyModifiers::CONTROL),
            (KeyCode::Char('b'), KeyModifiers::CONTROL),
            (KeyCode::Char('g'), KeyModifiers::CONTROL),
            (KeyCode::Char('h'), KeyModifiers::CONTROL),
            (KeyCode::Char('j'), KeyModifiers::CONTROL),
            (KeyCode::Char('k'), KeyModifiers::CONTROL),
            (KeyCode::Char('l'), KeyModifiers::CONTROL),
            (KeyCode::Char('q'), KeyModifiers::CONTROL),
            (KeyCode::Char('a'), KeyModifiers::ALT),
            (KeyCode::Char('='), KeyModifiers::ALT),
            (KeyCode::Char('-'), KeyModifiers::ALT),
        ];
        for (code, modifiers) in forwarded {
            press_key(&mut app, &mut terminal, code, modifiers, now);
            assert_eq!(
                app.mode(),
                statusbar::Mode::Insert,
                "{code:?} {modifiers:?} keeps Insert"
            );
            assert!(app.over.is_none());
            assert!(app.sidebar.floating().is_none());
            assert!(!app.pane.collapsed());
            let expected = crate::attached::key_said(&KeyEvent::new(code, modifiers)).unwrap();
            assert_eq!(
                app.shown().take_unsent_keys(),
                vec![expected],
                "{code:?} {modifiers:?} reaches the terminal program"
            );
        }

        press_key(&mut app, &mut terminal, NORMAL.0, NORMAL.1, now);
        assert_eq!(app.mode(), statusbar::Mode::Normal);
        assert_eq!(app.pane.side(), SplitSide::Sidebar(SidebarSide::Pinned));
        assert_eq!(app.shown().take_unsent_keys(), []);
        assert!(
            painted_bar_row(&mut app, 120, 24, now).contains(&statusbar::mode_shown("NORMAL")),
            "Esc shows NORMAL"
        );

        press_key(&mut app, &mut terminal, RIGHT.0, RIGHT.1, now);
        assert_eq!(app.pane.side(), SplitSide::Session(ViewMode::Normal));
        press_key(
            &mut app,
            &mut terminal,
            KeyCode::Char('i'),
            KeyModifiers::NONE,
            now,
        );
        assert_eq!(app.mode(), statusbar::Mode::Insert);
        press_key(&mut app, &mut terminal, LOCK.0, LOCK.1, now);
        assert_eq!(app.mode(), statusbar::Mode::Locked);
        assert_eq!(app.shown().take_unsent_keys(), []);
        assert!(
            painted_bar_row(&mut app, 120, 24, now)
                .contains(&format!("{} (Alt l)", statusbar::mode_shown("LOCKED"))),
            "Alt l shows LOCKED (Alt l)"
        );
    }

    #[test]
    fn locked_view_passes_ctrl_space_esc_alt_chords_and_ctrl_v_and_alt_l_unlocks() {
        let (mut terminal, _written) = test_terminal(120, 24);
        let (mut app, _inbox, _state) = test_app(120, 24);
        let now = Moment::now();
        app.handle_at(Event::Daemon(Ok(busy_host(2, "work"))), now);
        let worktree = WorktreeId::of(100).unwrap();
        app.go_worktree(&Machine::Local, worktree, None, now.system);
        let shown_number = app.viewed().unwrap().number();
        app.handle_at(
            Event::Shown(
                shown_number,
                luned::Heard::Laid {
                    laid: terminal_laid(&[(1, 11)], 1),
                    heard: luned::Echoed::Unnumbered,
                },
            ),
            now,
        );
        app.give(SplitSide::Session(ViewMode::Insert), None, now.system);
        press_key(&mut app, &mut terminal, LOCK.0, LOCK.1, now);
        assert_eq!(app.mode(), statusbar::Mode::Locked);
        let _ = app.shown().take_unsent_keys();

        for (code, modifiers) in [
            NORMAL,
            NORMAL,
            (KeyCode::Char(' '), KeyModifiers::CONTROL),
            dictation::KEY,
            aloud::KEY,
            aloud::STOPS,
            (KeyCode::Char('a'), KeyModifiers::ALT),
            GROW,
            SHRINK,
            images::KEY,
            (KeyCode::Char('a'), KeyModifiers::CONTROL),
            (KeyCode::Char('b'), KeyModifiers::CONTROL),
            (KeyCode::Char('g'), KeyModifiers::CONTROL),
            (KeyCode::Char('h'), KeyModifiers::CONTROL),
            (KeyCode::Char('q'), KeyModifiers::CONTROL),
        ] {
            press_key(&mut app, &mut terminal, code, modifiers, now);
            assert_eq!(
                app.mode(),
                statusbar::Mode::Locked,
                "{code:?} {modifiers:?} stays Locked"
            );
            assert!(app.over.is_none());
            assert!(app.sidebar.floating().is_none());
            let keys = app.shown().take_unsent_keys();
            assert_eq!(
                keys.len(),
                1,
                "{code:?} {modifiers:?} reaches the locked terminal"
            );
        }

        press_key(
            &mut app,
            &mut terminal,
            crate::actions::PALETTE.0,
            crate::actions::PALETTE.1,
            now,
        );
        assert!(matches!(app.over, Some(Over::Picker(_))));
        assert_eq!(app.shown().take_unsent_keys(), []);
        press_key(
            &mut app,
            &mut terminal,
            KeyCode::Esc,
            KeyModifiers::NONE,
            now,
        );
        assert!(app.over.is_none());
        assert_eq!(app.mode(), statusbar::Mode::Locked);

        press_key(&mut app, &mut terminal, LOCK.0, LOCK.1, now);
        assert_eq!(app.mode(), statusbar::Mode::Insert);
        assert_eq!(app.shown().take_unsent_keys(), []);
    }

    #[test]
    fn esc_esc_sends_one_esc_to_the_view_left_and_returns_to_insert() {
        let (mut terminal, _written) = test_terminal(120, 24);
        let (mut app, _inbox, _state) = test_app(120, 24);
        let start = Moment::now();
        app.handle_at(Event::Daemon(Ok(busy_host(2, "work"))), start);
        let worktree = WorktreeId::of(100).unwrap();
        app.go_worktree(&Machine::Local, worktree, None, start.system);
        let shown_number = app.viewed().unwrap().number();
        app.handle_at(
            Event::Shown(
                shown_number,
                luned::Heard::Laid {
                    laid: terminal_laid(&[(1, 11), (2, 12)], 2),
                    heard: luned::Echoed::Unnumbered,
                },
            ),
            start,
        );
        app.give(SplitSide::Session(ViewMode::Insert), None, start.system);
        let view = match app.pane.insert_target() {
            Some(InsertTarget::Terminal(view)) => view,
            other => panic!("a terminal view takes Insert, got {other:?}"),
        };
        let _ = app.shown().take_unsent_keys();
        let esc = crate::attached::key_said(&KeyEvent::new(NORMAL.0, NORMAL.1)).unwrap();
        let soon = start + ESC_AGAIN / 2;
        let late = start + ESC_AGAIN + Duration::from_millis(1);

        press_key(&mut app, &mut terminal, NORMAL.0, NORMAL.1, start);
        assert_eq!(app.pane.side(), SplitSide::Sidebar(SidebarSide::Pinned));
        assert_eq!(app.mode(), statusbar::Mode::Normal);
        assert_eq!(
            app.shown().take_unsent_keys(),
            [],
            "the first Esc stays in lune"
        );
        press_key(&mut app, &mut terminal, NORMAL.0, NORMAL.1, soon);
        assert_eq!(
            app.shown().take_unsent_keys(),
            vec![esc.clone()],
            "Esc Esc sends the program one Esc"
        );
        assert_eq!(app.pane.side(), SplitSide::Session(ViewMode::Insert));
        assert_eq!(app.mode(), statusbar::Mode::Insert);
        assert_eq!(
            app.pane.insert_target(),
            Some(InsertTarget::Terminal(view.clone())),
            "Esc Esc returns to the view it left"
        );
        assert!(
            painted_bar_row(&mut app, 120, 24, soon).contains(&statusbar::mode_shown("INSERT")),
            "Esc Esc shows INSERT again"
        );

        press_key(&mut app, &mut terminal, NORMAL.0, NORMAL.1, soon);
        assert_eq!(
            app.mode(),
            statusbar::Mode::Normal,
            "a third Esc is a first Esc again"
        );
        assert_eq!(app.shown().take_unsent_keys(), []);
        press_key(&mut app, &mut terminal, NORMAL.0, NORMAL.1, soon);
        assert_eq!(app.mode(), statusbar::Mode::Insert);
        assert_eq!(app.shown().take_unsent_keys(), vec![esc.clone()]);

        press_key(&mut app, &mut terminal, NORMAL.0, NORMAL.1, start);
        app.handle_at(
            Event::Input(Input::Key(KeyEvent::new_with_kind(
                NORMAL.0,
                NORMAL.1,
                KeyEventKind::Release,
            ))),
            start,
        );
        press_key(&mut app, &mut terminal, NORMAL.0, NORMAL.1, soon);
        assert_eq!(
            app.shown().take_unsent_keys(),
            vec![esc.clone()],
            "the first Esc's release does not part the two presses"
        );
        assert_eq!(app.mode(), statusbar::Mode::Insert);

        app.give(SplitSide::Collapsed(ViewMode::Insert), None, start.system);
        press_key(&mut app, &mut terminal, NORMAL.0, NORMAL.1, start);
        assert_eq!(app.pane.side(), SplitSide::Sidebar(SidebarSide::Pinned));
        press_key(&mut app, &mut terminal, NORMAL.0, NORMAL.1, soon);
        assert_eq!(
            app.pane.side(),
            SplitSide::Collapsed(ViewMode::Insert),
            "Esc Esc on a collapsed view collapses the sidebar again"
        );
        assert_eq!(app.shown().take_unsent_keys(), vec![esc]);

        app.give(SplitSide::Session(ViewMode::Insert), None, start.system);
        press_key(&mut app, &mut terminal, NORMAL.0, NORMAL.1, start);
        press_key(&mut app, &mut terminal, NORMAL.0, NORMAL.1, late);
        assert_eq!(
            app.shown().take_unsent_keys(),
            [],
            "a late Esc sends nothing"
        );
        assert_eq!(
            app.pane.side(),
            SplitSide::Sidebar(SidebarSide::Pinned),
            "Esc in idle sidebar stays in Normal"
        );
        assert_eq!(app.mode(), statusbar::Mode::Normal);

        let between = [
            Input::Key(KeyEvent::new(KeyCode::F(12), KeyModifiers::NONE)),
            Input::Key(KeyEvent::new(KeyCode::Esc, KeyModifiers::SHIFT)),
            Input::Key(KeyEvent::new_with_kind(
                NORMAL.0,
                NORMAL.1,
                KeyEventKind::Repeat,
            )),
            Input::FocusLost,
            Input::Mouse(MouseEvent {
                kind: MouseEventKind::ScrollDown,
                column: 0,
                row: 0,
                modifiers: KeyModifiers::NONE,
            }),
        ];
        for input in between {
            app.give(SplitSide::Session(ViewMode::Insert), None, start.system);
            press_key(&mut app, &mut terminal, NORMAL.0, NORMAL.1, start);
            let said = format!("{input:?}");
            app.handle_at(Event::Input(input), start);
            press_key(&mut app, &mut terminal, NORMAL.0, NORMAL.1, soon);
            assert_eq!(
                app.shown().take_unsent_keys(),
                [],
                "{said} between the two presses sends nothing"
            );
            assert_eq!(
                app.mode(),
                statusbar::Mode::Normal,
                "{said} stays in Normal"
            );
            assert!(app.pane.is_sidebar(), "{said} keeps the sidebar");
        }

        app.give(SplitSide::Session(ViewMode::Insert), None, start.system);
        press_key(&mut app, &mut terminal, NORMAL.0, NORMAL.1, start);
        app.handle_at(
            Event::Input(Input::Key(KeyEvent::new_with_kind(
                NORMAL.0,
                NORMAL.1,
                KeyEventKind::Repeat,
            ))),
            soon,
        );
        assert_eq!(
            app.shown().take_unsent_keys(),
            [],
            "a held Esc sends nothing"
        );
        assert_eq!(
            app.mode(),
            statusbar::Mode::Normal,
            "a held Esc stays in Normal"
        );

        app.give(SplitSide::Sidebar(SidebarSide::Pinned), None, start.system);
        press_key(&mut app, &mut terminal, WINDOW.0, WINDOW.1, start);
        assert_eq!(app.window_move(), WindowMove::Pending);
        press_key(&mut app, &mut terminal, NORMAL.0, NORMAL.1, start);
        assert_eq!(app.window_move(), WindowMove::Idle);
        press_key(&mut app, &mut terminal, NORMAL.0, NORMAL.1, soon);
        assert_eq!(
            app.shown().take_unsent_keys(),
            [],
            "Esc after an Esc that cancelled a chord sends nothing"
        );
        assert_eq!(app.pane.side(), SplitSide::Sidebar(SidebarSide::Pinned));
    }

    #[test]
    fn esc_on_turning_home_stops_turn_in_insert_and_on_idle_home_enters_normal() {
        let (mut terminal, _written) = test_terminal(120, 24);
        let (mut app, _inbox, _state) = test_app(120, 24);
        let now = Moment::now();
        app.handle_at(Event::Daemon(Ok(busy_host(2, "work"))), now);
        app.go_home(&Machine::Local, ProjectId::of(1).unwrap(), now.system);
        app.give(SplitSide::Session(ViewMode::Insert), None, now.system);
        let _ = app.take_effects();

        press_key(
            &mut app,
            &mut terminal,
            KeyCode::Char('h'),
            KeyModifiers::NONE,
            now,
        );
        press_key(
            &mut app,
            &mut terminal,
            KeyCode::Enter,
            KeyModifiers::NONE,
            now,
        );
        let turn = match app.take_effects().as_slice() {
            [Effect::Ask(pending)] => pending.turn(),
            other => panic!("expected Effect::Ask, got {other:?}"),
        };
        assert!(app.home().unwrap().turning());
        assert_eq!(app.mode(), statusbar::Mode::Insert);

        for event in [
            KeyEvent::new_with_kind(NORMAL.0, NORMAL.1, KeyEventKind::Repeat),
            KeyEvent::new(KeyCode::Esc, KeyModifiers::SHIFT),
            KeyEvent::new_with_kind(KeyCode::Esc, KeyModifiers::SHIFT, KeyEventKind::Repeat),
        ] {
            app.handle_at(Event::Input(Input::Key(event)), now);
            assert!(
                app.take_effects().is_empty(),
                "{event:?} does not cancel a home turn"
            );
            assert!(app.home().unwrap().turning());
            assert_eq!(app.mode(), statusbar::Mode::Insert);
        }

        press_key(&mut app, &mut terminal, NORMAL.0, NORMAL.1, now);
        assert!(
            matches!(
                app.take_effects().as_slice(),
                [Effect::CancelAsk(canceled)] if *canceled == turn
            ),
            "Esc stops a running home turn instead of leaving Insert"
        );
        assert!(!app.home().unwrap().turning());
        assert_eq!(app.mode(), statusbar::Mode::Insert);

        for event in [
            KeyEvent::new_with_kind(NORMAL.0, NORMAL.1, KeyEventKind::Repeat),
            KeyEvent::new(KeyCode::Esc, KeyModifiers::SHIFT),
        ] {
            app.handle_at(Event::Input(Input::Key(event)), now);
            assert_eq!(
                app.mode(),
                statusbar::Mode::Insert,
                "{event:?} after stopping a home turn stays in Insert"
            );
        }

        press_key(&mut app, &mut terminal, NORMAL.0, NORMAL.1, now);
        assert_eq!(
            app.mode(),
            statusbar::Mode::Normal,
            "Esc on an idle home enters Normal"
        );
        assert_eq!(
            app.pane.side(),
            SplitSide::Sidebar(SidebarSide::Pinned),
            "Esc on an idle home moves focus to the sidebar"
        );
        press_key(&mut app, &mut terminal, NORMAL.0, NORMAL.1, now);
        assert_eq!(
            app.mode(),
            statusbar::Mode::Normal,
            "Esc Esc on an idle home stays in Normal"
        );
        assert_eq!(app.pane.side(), SplitSide::Sidebar(SidebarSide::Pinned));
        assert!(
            app.take_effects().is_empty(),
            "Esc Esc on a home asks nothing"
        );
        let sidebar_prompt = home_prompt_text(&mut app, now.system);
        assert!(
            !sidebar_prompt.contains("<i> - Insert") && !sidebar_prompt.contains("› _"),
            "sidebar focus hides Home's cursor and Normal-on-Home hints: {sidebar_prompt}"
        );

        press_key(&mut app, &mut terminal, RIGHT.0, RIGHT.1, now);
        assert_eq!(app.pane.side(), SplitSide::Session(ViewMode::Normal));
        let prompt = home_prompt_text(&mut app, now.system);
        assert!(
            prompt.contains("<i> - Insert, <SPACE> - Menu"),
            "Normal mode on Home advertises Normal hints: {prompt}"
        );
        assert!(
            !prompt.contains("› _"),
            "Normal mode on Home hides the active prompt cursor: {prompt}"
        );
    }

    #[test]
    fn locked_state_persists_per_view_when_focus_leaves_and_returns() {
        let (mut terminal, _written) = test_terminal(120, 24);
        let (mut app, _inbox, _state) = test_app(120, 24);
        let now = Moment::now();
        app.handle_at(Event::Daemon(Ok(busy_host(2, "work"))), now);
        let worktree = WorktreeId::of(100).unwrap();
        app.go_worktree(&Machine::Local, worktree, None, now.system);
        let shown_number = app.viewed().unwrap().number();
        let focus = |app: &mut App, view: u64| {
            app.handle_at(
                Event::Shown(
                    shown_number,
                    luned::Heard::Laid {
                        laid: terminal_laid(&[(1, 11), (2, 12)], view),
                        heard: luned::Echoed::Unnumbered,
                    },
                ),
                now,
            );
        };
        focus(&mut app, 1);
        app.give(SplitSide::Session(ViewMode::Insert), None, now.system);

        press_key(&mut app, &mut terminal, LOCK.0, LOCK.1, now);
        assert_eq!(app.mode(), statusbar::Mode::Locked);

        focus(&mut app, 2);
        assert_eq!(app.mode(), statusbar::Mode::Insert);

        press_key(&mut app, &mut terminal, NORMAL.0, NORMAL.1, now);
        assert_eq!(app.mode(), statusbar::Mode::Normal);
        focus(&mut app, 1);
        assert_eq!(
            app.mode(),
            statusbar::Mode::Normal,
            "moving onto a locked view in Normal stays in Normal"
        );

        for enter_key in [KeyCode::Char('i'), KeyCode::Char('a'), KeyCode::Enter] {
            app.give(SplitSide::Session(ViewMode::Normal), None, now.system);
            press_key(&mut app, &mut terminal, enter_key, KeyModifiers::NONE, now);
            assert_eq!(
                app.mode(),
                statusbar::Mode::Locked,
                "{enter_key:?} on a locked view enters Locked"
            );
        }

        app.give(SplitSide::Sidebar(SidebarSide::Pinned), None, now.system);
        assert_eq!(app.mode(), statusbar::Mode::Normal);
        app.go_home(&Machine::Local, ProjectId::of(1).unwrap(), now.system);
        app.go_worktree(&Machine::Local, worktree, None, now.system);
        let reopened = app.viewed().unwrap().number();
        app.handle_at(
            Event::Shown(
                reopened,
                luned::Heard::Laid {
                    laid: terminal_laid(&[(1, 11), (2, 12)], 1),
                    heard: luned::Echoed::Unnumbered,
                },
            ),
            now,
        );
        app.enter_insert(now.system);
        assert_eq!(
            app.mode(),
            statusbar::Mode::Locked,
            "a view stays locked after leaving its worktree and returning"
        );

        app.give(SplitSide::Session(ViewMode::Normal), None, now.system);
        let right = app.layout().views;
        app.handle_at(
            Event::Input(Input::Mouse(MouseEvent {
                kind: MouseEventKind::Down(MouseButton::Left),
                column: right.x + 2,
                row: right.y + 2,
                modifiers: KeyModifiers::NONE,
            })),
            now,
        );
        assert_eq!(
            app.mode(),
            statusbar::Mode::Locked,
            "clicking a locked terminal lands in Locked"
        );
    }

    #[test]
    fn normal_mode_ctrl_w_and_ctrl_hjkl_stay_in_normal_and_esc_only_cancels_pending() {
        let (mut terminal, _written) = test_terminal(120, 24);
        let (mut app, _inbox, _state) = test_app(120, 24);
        let now = Moment::now();
        app.handle_at(Event::Daemon(Ok(busy_host(2, "work"))), now);
        app.go_home(&Machine::Local, ProjectId::of(1).unwrap(), now.system);
        app.give(SplitSide::Session(ViewMode::Insert), None, now.system);

        press_key(&mut app, &mut terminal, NORMAL.0, NORMAL.1, now);
        assert_eq!(app.pane.side(), SplitSide::Sidebar(SidebarSide::Pinned));
        assert_eq!(app.mode(), statusbar::Mode::Normal);

        press_key(&mut app, &mut terminal, WINDOW.0, WINDOW.1, now);
        press_key(
            &mut app,
            &mut terminal,
            KeyCode::Char('l'),
            KeyModifiers::NONE,
            now,
        );
        assert_eq!(app.pane.side(), SplitSide::Session(ViewMode::Normal));

        press_key(
            &mut app,
            &mut terminal,
            KeyCode::Esc,
            KeyModifiers::NONE,
            now,
        );
        assert_eq!(
            app.pane.side(),
            SplitSide::Session(ViewMode::Normal),
            "Esc in Normal with nothing pending stays in Normal"
        );

        press_key(&mut app, &mut terminal, WINDOW.0, WINDOW.1, now);
        assert_eq!(app.window_move(), WindowMove::Pending);
        app.handle_at(
            Event::Input(Input::Key(KeyEvent::new_with_kind(
                WINDOW.0,
                WINDOW.1,
                KeyEventKind::Repeat,
            ))),
            now,
        );
        assert_eq!(
            app.window_move(),
            WindowMove::Pending,
            "repeating Ctrl w keeps window move pending"
        );
        press_key(
            &mut app,
            &mut terminal,
            KeyCode::Esc,
            KeyModifiers::NONE,
            now,
        );
        assert_eq!(app.window_move(), WindowMove::Idle);
        press_key(
            &mut app,
            &mut terminal,
            KeyCode::Char('h'),
            KeyModifiers::NONE,
            now,
        );
        assert_eq!(
            app.pane.side(),
            SplitSide::Session(ViewMode::Normal),
            "Esc cancelled pending Ctrl w so h does not move"
        );

        press_key(&mut app, &mut terminal, WINDOW.0, WINDOW.1, now);
        press_key(
            &mut app,
            &mut terminal,
            KeyCode::Char('h'),
            KeyModifiers::NONE,
            now,
        );
        assert_eq!(app.pane.side(), SplitSide::Sidebar(SidebarSide::Pinned));
        assert_eq!(app.mode(), statusbar::Mode::Normal);

        press_key(
            &mut app,
            &mut terminal,
            KeyCode::Esc,
            KeyModifiers::NONE,
            now,
        );
        assert_eq!(
            app.pane.side(),
            SplitSide::Sidebar(SidebarSide::Pinned),
            "Esc in idle sidebar stays in Normal"
        );

        press_key(&mut app, &mut terminal, WINDOW.0, WINDOW.1, now);
        press_key(
            &mut app,
            &mut terminal,
            KeyCode::Char('l'),
            KeyModifiers::NONE,
            now,
        );
        assert_eq!(
            app.pane.side(),
            SplitSide::Session(ViewMode::Normal),
            "Ctrl w l from sidebar lands in Normal on view"
        );

        press_key(&mut app, &mut terminal, LEFT.0, LEFT.1, now);
        assert_eq!(app.pane.side(), SplitSide::Sidebar(SidebarSide::Pinned));
        press_key(&mut app, &mut terminal, RIGHT.0, RIGHT.1, now);
        assert_eq!(
            app.pane.side(),
            SplitSide::Session(ViewMode::Normal),
            "Ctrl l from sidebar lands in Normal on view"
        );

        for enter_key in [KeyCode::Char('i'), KeyCode::Char('a'), KeyCode::Enter] {
            app.give(SplitSide::Session(ViewMode::Normal), None, now.system);
            press_key(&mut app, &mut terminal, enter_key, KeyModifiers::NONE, now);
            assert_eq!(app.pane.side(), SplitSide::Session(ViewMode::Insert));
        }
    }

    #[test]
    fn space_leader_opens_which_key_in_normal_view_log_and_diff_panel_and_runs_moved_actions() {
        let (mut terminal, _written) = test_terminal(120, 24);
        let (mut app, _inbox, _state) = test_app(120, 24);
        let now = Moment::now();
        app.handle_at(Event::Daemon(Ok(busy_host(2, "work"))), now);
        let worktree = WorktreeId::of(100).unwrap();
        app.go_worktree(&Machine::Local, worktree, None, now.system);
        let shown_number = app.viewed().unwrap().number();
        app.handle_at(
            Event::Shown(
                shown_number,
                luned::Heard::Laid {
                    laid: terminal_laid(&[(1, 11)], 1),
                    heard: luned::Echoed::Unnumbered,
                },
            ),
            now,
        );
        app.give(SplitSide::Session(ViewMode::Normal), None, now.system);

        press_key(&mut app, &mut terminal, LEADER.0, LEADER.1, now);
        assert!(matches!(app.sidebar.floating(), Some(Floating::Menu(_))));
        press_key(
            &mut app,
            &mut terminal,
            KeyCode::Char('l'),
            KeyModifiers::NONE,
            now,
        );
        press_key(
            &mut app,
            &mut terminal,
            KeyCode::Char('c'),
            KeyModifiers::NONE,
            now,
        );
        assert!(
            app.pane.collapsed(),
            "Space l c collapses the sidebar from Normal"
        );

        press_key(&mut app, &mut terminal, LEADER.0, LEADER.1, now);
        press_key(
            &mut app,
            &mut terminal,
            KeyCode::Char('c'),
            KeyModifiers::NONE,
            now,
        );
        press_key(
            &mut app,
            &mut terminal,
            KeyCode::Char('s'),
            KeyModifiers::NONE,
            now,
        );
        assert!(
            matches!(app.over, Some(Over::Picker(_))),
            "Space c s opens the agents picker"
        );
        press_key(
            &mut app,
            &mut terminal,
            KeyCode::Esc,
            KeyModifiers::NONE,
            now,
        );
        assert!(app.over.is_none());

        app.give(SplitSide::Session(ViewMode::Normal), None, now.system);
        app.follow(Asked::Log(LogCommand::Open), now);
        assert!(matches!(app.holder(), Holder::Log(_)));
        assert_eq!(app.mode(), statusbar::Mode::Normal);
        press_key(
            &mut app,
            &mut terminal,
            KeyCode::Char('a'),
            KeyModifiers::ALT,
            now,
        );
        assert!(app.sidebar.floating().is_none());
        press_key(&mut app, &mut terminal, LEADER.0, LEADER.1, now);
        assert!(
            matches!(app.sidebar.floating(), Some(Floating::Menu(_))),
            "Space opens the which-key tree from the log window"
        );
        press_key(
            &mut app,
            &mut terminal,
            KeyCode::Esc,
            KeyModifiers::NONE,
            now,
        );
        assert!(matches!(app.holder(), Holder::Log(_)));
        press_key(
            &mut app,
            &mut terminal,
            KeyCode::Esc,
            KeyModifiers::NONE,
            now,
        );
        assert!(!matches!(app.holder(), Holder::Log(_)));

        app.open_diff_panel(Machine::Local, worktree, now.system);
        assert!(matches!(app.holder(), Holder::DiffPanel(_)));
        assert_eq!(app.mode(), statusbar::Mode::Normal);
        press_key(
            &mut app,
            &mut terminal,
            KeyCode::Char('a'),
            KeyModifiers::ALT,
            now,
        );
        assert!(app.sidebar.floating().is_none());
        press_key(&mut app, &mut terminal, LEADER.0, LEADER.1, now);
        assert!(
            matches!(app.sidebar.floating(), Some(Floating::Menu(_))),
            "Space opens the which-key tree from the diff panel"
        );
    }

    #[test]
    fn window_move_clears_across_async_mode_changes_and_aloud_chord() {
        let (mut terminal, _written) = test_terminal(120, 24);
        let (mut app, _inbox, _state) = test_app(120, 24);
        let now = Moment::now();
        app.handle_at(Event::Daemon(Ok(busy_host(2, "work"))), now);
        let worktree = WorktreeId::of(100).unwrap();
        app.go_worktree(&Machine::Local, worktree, None, now.system);
        let shown_number = app.viewed().unwrap().number();

        let welcome_laid = {
            use luned::api::{show_request, show_response};
            luned::Laid::heard(show_response::Laid {
                worktree: 100,
                size: Some(show_request::Size {
                    columns: 40,
                    rows: 22,
                }),
                views: vec![show_response::View {
                    id: 1,
                    rect: Some(show_response::Rect {
                        column: 0,
                        row: 0,
                        columns: 40,
                        rows: 22,
                    }),
                    found: Some(show_response::view::Found::Welcome(())),
                    phone_size: None,
                }],
                shown: Some(show_response::laid::Shown::Tiled(1)),
                version: None,
                tabs: Vec::new(),
            })
            .unwrap()
        };
        app.handle_at(
            Event::Shown(
                shown_number,
                luned::Heard::Laid {
                    laid: welcome_laid,
                    heard: luned::Echoed::Unnumbered,
                },
            ),
            now,
        );
        app.give(SplitSide::Session(ViewMode::Insert), None, now.system);
        assert_eq!(app.mode(), statusbar::Mode::Normal);
        assert_eq!(
            app.pane.side(),
            SplitSide::Session(ViewMode::Normal),
            "Welcome normalizes ViewMode::Insert to Normal"
        );
        assert_eq!(
            app.reported,
            Reported::Unfocused,
            "Welcome in Normal never reports terminal focus"
        );

        press_key(&mut app, &mut terminal, WINDOW.0, WINDOW.1, now);
        assert_eq!(app.window_move(), WindowMove::Pending);
        app.handle_at(
            Event::Shown(
                shown_number,
                luned::Heard::Laid {
                    laid: terminal_laid(&[(2, 22)], 2),
                    heard: luned::Echoed::Unnumbered,
                },
            ),
            now,
        );
        assert_eq!(
            app.mode(),
            statusbar::Mode::Normal,
            "arriving terminal stays in Normal rather than silently entering Insert"
        );
        assert_eq!(app.window_move(), WindowMove::Idle);
        app.enter_insert(now.system);
        assert_eq!(app.mode(), statusbar::Mode::Insert);
        let _ = app.shown().take_unsent_keys();
        press_key(
            &mut app,
            &mut terminal,
            KeyCode::Char('x'),
            KeyModifiers::NONE,
            now,
        );
        assert_eq!(app.shown().take_unsent_keys().len(), 1);

        app.follow(Asked::Log(LogCommand::Open), now);
        assert_eq!(app.mode(), statusbar::Mode::Normal);
        press_key(&mut app, &mut terminal, WINDOW.0, WINDOW.1, now);
        assert_eq!(app.window_move(), WindowMove::Pending);
        app.handle_at(Event::Input(Input::Resize(10, 5)), now);
        assert!(app.log.is_none());
        assert_eq!(app.mode(), statusbar::Mode::Insert);
        assert_eq!(app.window_move(), WindowMove::Idle);
        press_key(
            &mut app,
            &mut terminal,
            KeyCode::Char('y'),
            KeyModifiers::NONE,
            now,
        );
        assert_eq!(app.shown().take_unsent_keys().len(), 1);

        app.handle_at(Event::Input(Input::Resize(120, 24)), now);
        press_key(&mut app, &mut terminal, NORMAL.0, NORMAL.1, now);
        assert_eq!(app.mode(), statusbar::Mode::Normal);
        assert_eq!(app.pane.side(), SplitSide::Sidebar(SidebarSide::Pinned));
        press_key(&mut app, &mut terminal, RIGHT.0, RIGHT.1, now);
        assert_eq!(app.pane.side(), SplitSide::Session(ViewMode::Normal));
        press_key(&mut app, &mut terminal, WINDOW.0, WINDOW.1, now);
        assert_eq!(app.window_move(), WindowMove::Pending);
        press_key(&mut app, &mut terminal, aloud::KEY.0, aloud::KEY.1, now);
        assert_eq!(
            app.window_move(),
            WindowMove::Idle,
            "Alt u cancels pending Ctrl w instead of leaving it armed"
        );
        press_key(
            &mut app,
            &mut terminal,
            KeyCode::Char('h'),
            KeyModifiers::NONE,
            now,
        );
        assert_eq!(
            app.pane.side(),
            SplitSide::Session(ViewMode::Normal),
            "h after Alt u does not move focus"
        );
    }

    #[test]
    fn dismissing_waiting_floating_menu_over_locked_view_routes_key_to_locked_mode() {
        let (mut terminal, _written) = test_terminal(120, 24);
        let (mut app, _inbox, _state) = test_app(120, 24);
        let now = Moment::now();
        app.handle_at(Event::Daemon(Ok(swept_host())), now);
        let worktree = WorktreeId::of(100).unwrap();
        app.go_worktree(&Machine::Local, worktree, None, now.system);
        let shown_number = app.viewed().unwrap().number();
        app.handle_at(
            Event::Shown(
                shown_number,
                luned::Heard::Laid {
                    laid: terminal_laid(&[(1, 11)], 1),
                    heard: luned::Echoed::Unnumbered,
                },
            ),
            now,
        );
        app.give(SplitSide::Session(ViewMode::Insert), None, now.system);
        let swept = app.context();

        press_key(&mut app, &mut terminal, LOCK.0, LOCK.1, now);
        assert_eq!(app.mode(), statusbar::Mode::Locked);
        let _ = app.shown().take_unsent_keys();

        float_sweep(&mut app, &swept);
        press_key(&mut app, &mut terminal, LEFT.0, LEFT.1, now);
        assert!(app.sidebar.floating().is_none());
        assert_eq!(
            app.mode(),
            statusbar::Mode::Locked,
            "Ctrl h after dismissing waiting menu stays in Locked"
        );
        assert_eq!(
            app.pane.side(),
            SplitSide::Session(ViewMode::Insert),
            "Ctrl h does not step to sidebar from Locked"
        );
        assert_eq!(
            app.shown().take_unsent_keys().len(),
            1,
            "Ctrl h reaches the locked terminal after dismissing waiting menu"
        );

        for (code, modifiers, label) in [
            (dictation::KEY.0, dictation::KEY.1, "Alt r"),
            (aloud::KEY.0, aloud::KEY.1, "Alt u"),
        ] {
            float_sweep(&mut app, &swept);
            press_key(&mut app, &mut terminal, code, modifiers, now);
            assert!(
                app.sidebar.floating().is_none(),
                "{label} dismisses waiting floating menu over locked view"
            );
            assert!(
                app.over.is_none(),
                "{label} does not open dictation over a locked view"
            );
            assert_eq!(app.mode(), statusbar::Mode::Locked);
            assert_eq!(
                app.shown().take_unsent_keys().len(),
                1,
                "{label} reaches the locked terminal after dismissing waiting menu"
            );
        }

        float_sweep(&mut app, &swept);
        press_key(&mut app, &mut terminal, LOCK.0, LOCK.1, now);
        assert!(app.sidebar.floating().is_none());
        assert_eq!(
            app.mode(),
            statusbar::Mode::Insert,
            "Alt l after dismissing waiting menu unlocks the locked view"
        );
    }

    #[test]
    fn toggle_lock_warns_when_locked_views_limit_is_full() {
        let (mut terminal, _written) = test_terminal(120, 24);
        let (mut app, _inbox, _state) = test_app(120, 24);
        let now = Moment::now();
        app.handle_at(Event::Daemon(Ok(busy_host(2, "work"))), now);
        let worktree = WorktreeId::of(100).unwrap();
        app.go_worktree(&Machine::Local, worktree, None, now.system);
        let shown_number = app.viewed().unwrap().number();
        app.handle_at(
            Event::Shown(
                shown_number,
                luned::Heard::Laid {
                    laid: terminal_laid(&[(1, 11)], 1),
                    heard: luned::Echoed::Unnumbered,
                },
            ),
            now,
        );
        app.give(SplitSide::Session(ViewMode::Insert), None, now.system);

        let remote: Destination = "remote.example".parse().unwrap();
        app.configured_remotes.insert(remote.clone());
        for index in 1..=LOCKED_VIEWS_MAX {
            let id = u64::try_from(index).unwrap();
            assert_eq!(
                app.locked.try_lock(LockedView {
                    on: Machine::Remote(remote.clone()),
                    worktree,
                    view: ViewId::of(id).unwrap(),
                }),
                LockOutcome::Locked
            );
        }
        assert_eq!(app.locked.len(), LOCKED_VIEWS_MAX);

        press_key(&mut app, &mut terminal, LOCK.0, LOCK.1, now);
        assert_eq!(app.mode(), statusbar::Mode::Insert);
        assert_eq!(app.locked.len(), LOCKED_VIEWS_MAX);
        assert_eq!(
            app.sidebar.notices().newest(),
            Some("locked view limit reached; unlock one first")
        );
    }

    #[test]
    fn sidebar_press_in_insert_or_locked_never_arms_window_move_or_runs_normal_chords() {
        let (mut terminal, _written) = test_terminal(120, 24);
        let (mut app, _inbox, _state) = test_app(120, 24);
        let now = Moment::now();
        app.handle_at(Event::Daemon(Ok(busy_host(2, "work"))), now);
        let worktree = WorktreeId::of(100).unwrap();
        app.go_worktree(&Machine::Local, worktree, None, now.system);
        let shown_number = app.viewed().unwrap().number();
        app.handle_at(
            Event::Shown(
                shown_number,
                luned::Heard::Laid {
                    laid: terminal_laid(&[(1, 11)], 1),
                    heard: luned::Echoed::Unnumbered,
                },
            ),
            now,
        );
        app.give(SplitSide::Session(ViewMode::Insert), None, now.system);
        let _ = painted_buffer(&mut app, 120, 24, now);

        for locked in [false, true] {
            if locked {
                press_key(&mut app, &mut terminal, LOCK.0, LOCK.1, now);
                assert_eq!(app.mode(), statusbar::Mode::Locked);
            } else {
                assert_eq!(app.mode(), statusbar::Mode::Insert);
            }
            let expected_mode = app.mode();
            let (sidebar_area, _, _) = app.areas();
            app.handle_at(
                mouse_input(
                    MouseEventKind::Down(MouseButton::Left),
                    sidebar_area.x + 2,
                    sidebar_area.y + 3,
                ),
                now,
            );
            assert!(app.sidebar.pressed());
            assert_eq!(app.pane.side(), SplitSide::Session(ViewMode::Insert));
            assert_eq!(app.mode(), expected_mode);

            for (code, modifiers) in [WINDOW, LEFT, GROW, aloud::STOPS] {
                press_key(&mut app, &mut terminal, code, modifiers, now);
                assert_eq!(
                    app.window_move(),
                    WindowMove::Idle,
                    "sidebar press never arms window_move in {expected_mode:?}"
                );
                assert_eq!(
                    app.pane.side(),
                    SplitSide::Session(ViewMode::Insert),
                    "sidebar press never moves pane in {expected_mode:?}"
                );
                assert!(app.sidebar.pressed());
            }

            press_key(
                &mut app,
                &mut terminal,
                KeyCode::Esc,
                KeyModifiers::NONE,
                now,
            );
            assert!(
                !app.sidebar.pressed(),
                "Esc cancels active sidebar pointer press"
            );
            assert_eq!(app.mode(), expected_mode);
        }
    }

    #[test]
    fn prune_locked_reclaims_forgotten_remotes_and_preserves_locks_on_unread_hosts() {
        let (mut terminal, _written) = test_terminal(120, 24);
        let (mut app, _inbox, _state) = test_app(120, 24);
        let now = Moment::now();
        app.handle_at(Event::Daemon(Ok(busy_host(2, "work"))), now);
        let worktree = WorktreeId::of(100).unwrap();
        let kept_remote: Destination = "kept.example".parse().unwrap();
        let forgotten_remote: Destination = "forgotten.example".parse().unwrap();
        app.configured_remotes.insert(kept_remote.clone());

        let local_view = LockedView {
            on: Machine::Local,
            worktree,
            view: ViewId::of(1).unwrap(),
        };
        let kept_remote_view = LockedView {
            on: Machine::Remote(kept_remote),
            worktree,
            view: ViewId::of(2).unwrap(),
        };
        let forgotten_remote_view = LockedView {
            on: Machine::Remote(forgotten_remote),
            worktree,
            view: ViewId::of(3).unwrap(),
        };
        assert_eq!(app.locked.try_lock(local_view.clone()), LockOutcome::Locked);
        assert_eq!(
            app.locked.try_lock(kept_remote_view.clone()),
            LockOutcome::Locked
        );
        assert_eq!(
            app.locked.try_lock(forgotten_remote_view.clone()),
            LockOutcome::Locked
        );

        app.prune_locked();
        assert!(
            app.locked.contains(&kept_remote_view),
            "temporarily unreachable configured remote keeps its locked view"
        );
        assert!(
            !app.locked.contains(&forgotten_remote_view),
            "forgotten remote has its locked views reclaimed"
        );

        app.projected = Projected::default();
        assert_eq!(app.locked.try_lock(local_view.clone()), LockOutcome::Locked);
        app.prune_locked();
        assert!(
            app.locked.contains(&local_view),
            "Holding::Unread preserves non-focused local locks"
        );

        app.go_worktree(&Machine::Local, worktree, None, now.system);
        let shown_number = app.viewed().unwrap().number();
        app.handle_at(
            Event::Shown(
                shown_number,
                luned::Heard::Laid {
                    laid: terminal_laid(&[(1, 11)], 1),
                    heard: luned::Echoed::Unnumbered,
                },
            ),
            now,
        );
        app.give(SplitSide::Session(ViewMode::Insert), None, now.system);
        assert_eq!(app.mode(), statusbar::Mode::Locked);
        assert!(
            app.take_dictation_target().is_none(),
            "take_dictation_target refuses a locked terminal view"
        );
        press_key(&mut app, &mut terminal, LOCK.0, LOCK.1, now);
        assert_eq!(app.mode(), statusbar::Mode::Insert);
        assert!(
            matches!(app.take_dictation_target(), Some(Where::Session(_))),
            "take_dictation_target accepts an unlocked terminal view"
        );
    }

    #[test]
    fn forwards_modal_tracks_remote_removals_on_the_same_daemon_update() {
        let (mut terminal, _written) = test_terminal(120, 24);
        let (mut app, _inbox, _state) = test_app(120, 24);
        let now = Moment::now();

        let host_with_remotes = |destinations: &[&str]| {
            let mut host = busy_host(2, "work");
            host.remotes = destinations
                .iter()
                .map(|destination| luned::api::Remote {
                    destination: (*destination).to_owned(),
                    reached: None,
                })
                .collect();
            host
        };

        app.handle_at(
            Event::Daemon(Ok(host_with_remotes(&["vps.example", "box.example"]))),
            now,
        );
        app.open_forwards(now.system);
        assert!(matches!(
            &app.over,
            Some(Over::Forwards(modal)) if modal.destination().as_str() == "vps.example"
        ));
        let _ = app.take_effects();

        app.handle_at(Event::Daemon(Ok(host_with_remotes(&["box.example"]))), now);
        assert!(matches!(
            &app.over,
            Some(Over::Forwards(modal)) if modal.destination().as_str() == "box.example"
        ));
        let effects = app.take_effects();
        assert!(
            effects.iter().any(|effect| matches!(
                effect,
                Effect::FetchPorts { on, .. } if on.as_str() == "box.example"
            )),
            "switching away from removed remote queues FetchPorts for remaining remote: {effects:?}"
        );

        app.draw_at(&mut terminal, now).unwrap();
        app.pacing = Pacing::Drawn {
            dirty: false,
            painted: Box::new(Painted {
                at: now,
                cadence: Cadence::default(),
                sidebar_view: app.sidebar.view(),
                status_bar: app.status_bar_snapshot(now.system),
            }),
        };
        assert!(app.pacing.clean().is_some());
        app.handle_at(Event::Daemon(Ok(host_with_remotes(&[]))), now);
        assert!(
            app.over.is_none(),
            "removing last remote closes forwards modal"
        );
        assert!(
            app.pacing.clean().is_none(),
            "closing forwards modal marks frame dirty"
        );
    }

    fn visual_test_frame(
        terminal_id: u32,
        rows: &[&str],
        cursor: Option<(u16, u16)>,
        scrollback: luned::mux::own::frames::Scrollback,
    ) -> luned::mux::own::frames::Frame {
        use luned::mux::own::frames::{
            Cursor, CursorShape, Ending, Frame, Glyph, Grapheme, Line, Rows, Shows, Side, Size,
            Style,
        };
        let columns = rows
            .iter()
            .map(|row| {
                row.chars()
                    .map(|ch| if ch.is_ascii() { 1u16 } else { 2u16 })
                    .sum::<u16>()
            })
            .max()
            .unwrap_or(1)
            .max(1);
        let width_side = Side::new(columns).unwrap();
        let height_side = Side::new(u16::try_from(rows.len()).unwrap()).unwrap();
        let frame_lines: Vec<Line> = rows
            .iter()
            .map(|text| {
                let mut glyphs = Vec::new();
                let mut col = 0u16;
                for ch in text.chars() {
                    let wide = !ch.is_ascii();
                    let w = if wide { 2 } else { 1 };
                    let shows = if ch == ' ' {
                        Shows::Blank
                    } else {
                        let grapheme = Grapheme::new(ch.to_string()).unwrap();
                        if wide {
                            Shows::Wide(grapheme)
                        } else {
                            Shows::Narrow(grapheme)
                        }
                    };
                    glyphs.push(Glyph {
                        shows,
                        style: Style::PLAIN,
                    });
                    col += w;
                }
                while col < columns {
                    glyphs.push(Glyph {
                        shows: Shows::Blank,
                        style: Style::PLAIN,
                    });
                    col += 1;
                }
                Line::new(glyphs, Ending::Here, width_side).unwrap()
            })
            .collect();
        let cursor = cursor.map(|(row, column)| Cursor {
            row,
            column,
            shape: CursorShape::Block,
            blinking: false,
        });
        let terminal = TerminalKey {
            id: NonZeroU32::new(terminal_id).unwrap(),
            made: lune_domain::mux::OwnMade::from_nanos(1),
        };
        Frame::new(
            terminal,
            Size {
                columns: width_side,
                rows: height_side,
            },
            Rows::Whole(frame_lines),
            cursor,
            false,
        )
        .unwrap()
        .with_scrollback(scrollback)
    }

    fn take_copied_excerpt(app: &mut App) -> Option<String> {
        match app.clip_pending.take() {
            Some(Clip::Excerpt(excerpt)) => Some(excerpt.to_string()),
            other => {
                assert!(other.is_none(), "expected Clip::Excerpt, got {other:?}");
                None
            }
        }
    }

    #[test]
    fn visual_keys_move_select_yank_match_mouse_drag_and_show_visual_in_status_bar() {
        use luned::mux::own::frames::Scrollback;

        let (mut terminal, _written) = test_terminal(120, 24);
        let (mut app, _inbox, _state) = test_app(120, 24);
        let now = Moment::now();
        app.handle_at(Event::Daemon(Ok(busy_host(2, "work"))), now);
        let worktree = WorktreeId::of(100).unwrap();
        app.go_worktree(&Machine::Local, worktree, None, now.system);
        let shown_number = app.viewed().unwrap().number();
        app.handle_at(
            Event::Shown(
                shown_number,
                luned::Heard::Laid {
                    laid: terminal_laid(&[(1, 11)], 1),
                    heard: luned::Echoed::Unnumbered,
                },
            ),
            now,
        );
        let screen_rows = [
            "alpha beta  gamma",
            "delta 日eps zeta ",
            "theta iota  kappa",
            "lambda mu   nu   ",
        ];
        app.viewed_mut()
            .unwrap()
            .apply_test_frame(visual_test_frame(
                11,
                &screen_rows,
                Some((0, 0)),
                Scrollback::ZERO,
            ))
            .unwrap();
        app.give(SplitSide::Session(ViewMode::Insert), None, now.system);
        assert_eq!(app.mode(), statusbar::Mode::Insert);

        press_key(&mut app, &mut terminal, NORMAL.0, NORMAL.1, now);
        assert_eq!(app.mode(), statusbar::Mode::Normal);
        assert_eq!(app.pane.side(), SplitSide::Sidebar(SidebarSide::Pinned));
        assert!(painted_bar_row(&mut app, 120, 24, now).contains(&statusbar::mode_shown("NORMAL")));
        press_key(&mut app, &mut terminal, RIGHT.0, RIGHT.1, now);
        assert_eq!(app.pane.side(), SplitSide::Session(ViewMode::Normal));

        press_key(
            &mut app,
            &mut terminal,
            KeyCode::Char('w'),
            KeyModifiers::NONE,
            now,
        );
        press_key(
            &mut app,
            &mut terminal,
            KeyCode::Char('v'),
            KeyModifiers::NONE,
            now,
        );
        assert_eq!(app.mode(), statusbar::Mode::Visual);
        assert!(
            painted_bar_row(&mut app, 120, 24, now).contains(&statusbar::mode_shown("VISUAL")),
            "status bar shows VISUAL while selecting"
        );

        press_key(
            &mut app,
            &mut terminal,
            KeyCode::Char('j'),
            KeyModifiers::NONE,
            now,
        );
        press_key(
            &mut app,
            &mut terminal,
            KeyCode::Char('l'),
            KeyModifiers::NONE,
            now,
        );
        press_key(
            &mut app,
            &mut terminal,
            KeyCode::Char('l'),
            KeyModifiers::NONE,
            now,
        );
        press_key(
            &mut app,
            &mut terminal,
            KeyCode::Char('y'),
            KeyModifiers::NONE,
            now,
        );
        assert_eq!(
            app.mode(),
            statusbar::Mode::Normal,
            "y returns from Visual to Normal"
        );
        assert!(painted_bar_row(&mut app, 120, 24, now).contains(&statusbar::mode_shown("NORMAL")));

        let visual_copied = take_copied_excerpt(&mut app).expect("y copied selection");
        assert_eq!(visual_copied, "beta  gamma\ndelta 日ep");

        let views = app.layout().views;
        let inner_x = views.x + 1;
        let inner_y = views.y + 2;
        let mouse_event = |kind, col, row| {
            Event::Input(Input::Mouse(MouseEvent {
                kind,
                column: inner_x + col,
                row: inner_y + row,
                modifiers: KeyModifiers::NONE,
            }))
        };
        app.handle_at(
            mouse_event(MouseEventKind::Down(MouseButton::Left), 6, 0),
            now,
        );
        app.handle_at(
            mouse_event(MouseEventKind::Drag(MouseButton::Left), 9, 1),
            now,
        );
        app.handle_at(
            mouse_event(MouseEventKind::Up(MouseButton::Left), 9, 1),
            now,
        );
        let mouse_copied = take_copied_excerpt(&mut app).expect("mouse drag copied selection");
        assert_eq!(
            visual_copied, mouse_copied,
            "Visual y copies the exact same text as a mouse drag over the same cells"
        );

        press_key(&mut app, &mut terminal, NORMAL.0, NORMAL.1, now);
        press_key(&mut app, &mut terminal, RIGHT.0, RIGHT.1, now);
        press_key(
            &mut app,
            &mut terminal,
            KeyCode::Char('g'),
            KeyModifiers::NONE,
            now,
        );
        press_key(
            &mut app,
            &mut terminal,
            KeyCode::Char('g'),
            KeyModifiers::NONE,
            now,
        );
        press_key(
            &mut app,
            &mut terminal,
            KeyCode::Char('V'),
            KeyModifiers::SHIFT,
            now,
        );
        assert_eq!(app.mode(), statusbar::Mode::Visual);
        press_key(
            &mut app,
            &mut terminal,
            KeyCode::Char('j'),
            KeyModifiers::NONE,
            now,
        );
        press_key(
            &mut app,
            &mut terminal,
            KeyCode::Char('y'),
            KeyModifiers::NONE,
            now,
        );
        assert_eq!(app.mode(), statusbar::Mode::Normal);
        assert_eq!(
            take_copied_excerpt(&mut app).as_deref(),
            Some("alpha beta  gamma\ndelta 日eps zeta")
        );

        press_key(
            &mut app,
            &mut terminal,
            KeyCode::Char('v'),
            KeyModifiers::NONE,
            now,
        );
        assert_eq!(app.mode(), statusbar::Mode::Visual);
        press_key(&mut app, &mut terminal, LEADER.0, LEADER.1, now);
        assert!(matches!(app.sidebar.floating(), Some(Floating::Menu(_))));
        assert_eq!(app.mode(), statusbar::Mode::Normal);
        press_key(
            &mut app,
            &mut terminal,
            KeyCode::Esc,
            KeyModifiers::NONE,
            now,
        );
        assert!(app.sidebar.floating().is_none());
        assert_eq!(
            app.mode(),
            statusbar::Mode::Visual,
            "closing floating menu restores Visual selection"
        );
        press_key(
            &mut app,
            &mut terminal,
            KeyCode::Esc,
            KeyModifiers::NONE,
            now,
        );
        assert_eq!(
            app.mode(),
            statusbar::Mode::Normal,
            "Esc leaves Visual back to Normal"
        );

        for leave_key in [KeyCode::Char('i'), KeyCode::Char('a'), KeyCode::Enter] {
            press_key(
                &mut app,
                &mut terminal,
                KeyCode::Char('v'),
                KeyModifiers::NONE,
                now,
            );
            assert_eq!(app.mode(), statusbar::Mode::Visual);
            press_key(&mut app, &mut terminal, leave_key, KeyModifiers::NONE, now);
            assert_eq!(
                app.mode(),
                statusbar::Mode::Insert,
                "{leave_key:?} leaves Visual to Insert"
            );
            press_key(&mut app, &mut terminal, NORMAL.0, NORMAL.1, now);
            assert_eq!(app.mode(), statusbar::Mode::Normal);
            assert_eq!(app.pane.side(), SplitSide::Sidebar(SidebarSide::Pinned));
            press_key(&mut app, &mut terminal, RIGHT.0, RIGHT.1, now);
            assert_eq!(app.pane.side(), SplitSide::Session(ViewMode::Normal));
        }
    }

    #[test]
    fn ctrl_space_moves_focus_to_sidebar_on_left_view_opens_collapsed_and_keeps_other_normal_paths()
    {
        let (mut terminal, _written) = test_terminal(120, 24);
        let (mut app, _inbox, _state) = test_app(120, 24);
        let now = Moment::now();
        app.handle_at(Event::Daemon(Ok(busy_host(2, "work"))), now);
        let worktree = WorktreeId::of(100).unwrap();
        app.go_worktree(&Machine::Local, worktree, None, now.system);
        let shown_number = app.viewed().unwrap().number();
        app.handle_at(
            Event::Shown(
                shown_number,
                luned::Heard::Laid {
                    laid: terminal_laid(&[(1, 1), (2, 2)], 2),
                    heard: luned::Echoed::Unnumbered,
                },
            ),
            now,
        );
        app.give(SplitSide::Session(ViewMode::Insert), None, now.system);
        assert_eq!(app.mode(), statusbar::Mode::Insert);
        press_key(&mut app, &mut terminal, NORMAL.0, NORMAL.1, now);
        let left_view_context = app.sidebar.row_context();
        assert_eq!(
            left_view_context
                .view_row()
                .map(|row| row.view().key().id.get()),
            Some(2),
            "Ctrl Space lands on the row of view 2"
        );
        press_key(
            &mut app,
            &mut terminal,
            KeyCode::Char('k'),
            KeyModifiers::NONE,
            now,
        );
        assert_ne!(
            app.sidebar.row_context(),
            left_view_context,
            "sidebar starts on a different row before returning to Insert"
        );
        app.give(SplitSide::Session(ViewMode::Insert), None, now.system);
        assert_eq!(app.mode(), statusbar::Mode::Insert);

        app.handle_at(
            Event::Input(Input::Key(KeyEvent::new_with_kind(
                NORMAL.0,
                NORMAL.1,
                KeyEventKind::Repeat,
            ))),
            now,
        );
        assert_eq!(
            app.mode(),
            statusbar::Mode::Insert,
            "repeated Ctrl Space in Insert stays in Insert"
        );
        assert_eq!(app.pane.side(), SplitSide::Session(ViewMode::Insert));

        press_key(&mut app, &mut terminal, NORMAL.0, NORMAL.1, now);
        assert_eq!(app.mode(), statusbar::Mode::Normal);
        assert_eq!(app.pane.side(), SplitSide::Sidebar(SidebarSide::Pinned));
        assert!(!app.pane.collapsed());
        assert_eq!(
            app.sidebar.row_context(),
            left_view_context,
            "Ctrl Space lands in the sidebar on the row of the view you left"
        );
        assert_eq!(
            app.viewed().and_then(Viewed::focused),
            Some(ViewId::of(2).unwrap()),
            "the view you left stays shown on the right"
        );

        press_key(&mut app, &mut terminal, RIGHT.0, RIGHT.1, now);
        assert_eq!(
            app.pane.side(),
            SplitSide::Session(ViewMode::Normal),
            "Ctrl l returns straight back to the view in Normal"
        );
        assert_eq!(
            app.viewed().and_then(Viewed::focused),
            Some(ViewId::of(2).unwrap())
        );

        press_key(&mut app, &mut terminal, NORMAL.0, NORMAL.1, now);
        assert_eq!(
            app.pane.side(),
            SplitSide::Session(ViewMode::Normal),
            "Ctrl Space in Normal on a terminal view leaves focus on the view"
        );

        app.give(SplitSide::Session(ViewMode::Insert), None, now.system);
        press_key(&mut app, &mut terminal, NORMAL.0, NORMAL.1, now);
        assert_eq!(app.pane.side(), SplitSide::Sidebar(SidebarSide::Pinned));
        press_key(&mut app, &mut terminal, WINDOW.0, WINDOW.1, now);
        press_key(
            &mut app,
            &mut terminal,
            KeyCode::Char('l'),
            KeyModifiers::NONE,
            now,
        );
        assert_eq!(
            app.pane.side(),
            SplitSide::Session(ViewMode::Normal),
            "Ctrl w l returns straight back to the view in Normal"
        );

        app.give(SplitSide::Session(ViewMode::Insert), None, now.system);
        press_key(&mut app, &mut terminal, NORMAL.0, NORMAL.1, now);
        assert_eq!(app.pane.side(), SplitSide::Sidebar(SidebarSide::Pinned));
        assert_eq!(app.sidebar.row_context(), left_view_context);
        press_key(
            &mut app,
            &mut terminal,
            KeyCode::Char('i'),
            KeyModifiers::NONE,
            now,
        );
        assert_eq!(
            app.pane.side(),
            SplitSide::Session(ViewMode::Insert),
            "i on the lit row returns straight back in Insert"
        );
        assert_eq!(
            app.viewed().and_then(Viewed::focused),
            Some(ViewId::of(2).unwrap())
        );

        press_key(&mut app, &mut terminal, NORMAL.0, NORMAL.1, now);
        press_key(
            &mut app,
            &mut terminal,
            KeyCode::Char('k'),
            KeyModifiers::NONE,
            now,
        );
        assert_ne!(
            app.sidebar.row_context(),
            left_view_context,
            "sidebar moves off the view row before collapsing"
        );
        app.give(SplitSide::Collapsed(ViewMode::Insert), None, now.system);
        assert!(app.pane.collapsed());
        press_key(&mut app, &mut terminal, NORMAL.0, NORMAL.1, now);
        assert_eq!(app.mode(), statusbar::Mode::Normal);
        assert_eq!(app.pane.side(), SplitSide::Sidebar(SidebarSide::Pinned));
        assert!(
            !app.pane.collapsed(),
            "Ctrl Space opens the sidebar when collapsed"
        );
        assert!(matches!(app.sidebar.view(), SidebarView::Expanded(_)));
        assert_eq!(
            app.sidebar.row_context(),
            left_view_context,
            "opening from collapsed still lands on the row of the view you left"
        );
        assert_eq!(
            app.viewed().and_then(Viewed::focused),
            Some(ViewId::of(2).unwrap())
        );

        press_key(&mut app, &mut terminal, GROW.0, GROW.1, now);
        assert_eq!(
            app.pane.side(),
            SplitSide::Session(ViewMode::Normal),
            "resizing a view from the sidebar still focuses that view in Normal"
        );
        press_key(&mut app, &mut terminal, LEFT.0, LEFT.1, now);
        assert_eq!(
            app.pane.side(),
            SplitSide::Session(ViewMode::Normal),
            "moving between views with Ctrl h keeps focus on the right view in Normal"
        );
    }

    fn talk_host(talk: &str, context: u32) -> Host {
        use luned::api::{self, projects};
        let mut host = busy_host(1, "work");
        let made_at = Some(prost_types::Timestamp::default());
        let Some(api::Projects {
            held: Some(projects::Held::Kept(kept)),
        }) = &mut host.projects
        else {
            panic!("busy_host keeps its projects");
        };
        kept.projects.push(api::Project {
            id: 2,
            name: "Talk".to_owned(),
            dir: talk.to_owned(),
            missing: false,
            holds: Some(api::project::Holds::Folder(api::Worktree {
                id: 300,
                name: "Talk".to_owned(),
                folder: talk.to_owned(),
                seen: Some(api::worktree::Seen::Unread(())),
                terminals: vec![api::Terminal {
                    id: 30,
                    found: Some(api::terminal::Found::Key(api::TerminalKey {
                        id: 30,
                        made_at,
                    })),
                    folder: talk.to_owned(),
                    command: Some("claude".to_owned()),
                    ..api::Terminal::default()
                }],
                ..api::Worktree::default()
            })),
        });
        host.agents.push(api::Agent {
            pid: 30,
            harness: Some(api::Harness::ClaudeCode.into()),
            cwd: talk.to_owned(),
            status: Some(api::agent::Status::KnownStatus(api::Status::Idle.into())),
            terminal: Some(api::TerminalKey { id: 30, made_at }),
            topic: Some("the morning brief".to_owned()),
            telemetry: Some(api::AgentTelemetry {
                context: Some(api::ContextWindow {
                    used_permille: context,
                    ..api::ContextWindow::default()
                }),
                ..api::AgentTelemetry::default()
            }),
            ..api::Agent::default()
        });
        host
    }

    #[test]
    fn the_menu_goes_to_talks_one_session_and_offers_a_fresh_one_when_full() {
        use crate::actions::Action;

        const TALK: &str = "/s/lune/Talk";
        let (mut app, _inbox, _state) = test_app(120, 30);
        let now = Moment::now();
        app.sidebar.talk_at(Dir::parse(TALK).unwrap());
        app.handle_at(Event::Daemon(Ok(talk_host(TALK, 820))), now);

        let talk = WorktreeId::of(300).unwrap();
        let context = app.sidebar.worktree_context();
        let agent = app.sidebar.agent_for(&context);
        let asked = app
            .sidebar
            .act_in_menu(&context, Action::TalkOpen, agent, now.system);
        assert_eq!(asked, Asked::Talk(talk::Asked::Open));
        let _ = app.take_effects();
        app.follow(asked, now);
        assert_eq!(app.viewed().map(Viewed::worktree), Some(talk));
        assert!(
            !app.take_effects()
                .iter()
                .any(|effect| matches!(effect, Effect::Make(_))),
            "a Talk that runs is gone to, not opened again"
        );
        let offered = app.sidebar.notices().newest().unwrap_or_default();
        assert!(offered.contains("82% full"), "{offered}");
        assert!(offered.contains("Space k n"), "{offered}");

        let context = app.sidebar.worktree_context();
        let agent = app.sidebar.agent_for(&context);
        let asked = app
            .sidebar
            .act_in_menu(&context, Action::TalkNew, agent, now.system);
        assert_eq!(asked, Asked::Talk(talk::Asked::Fresh));
        app.follow(asked, now);
        let effects = app.take_effects();
        let made = effects.iter().find_map(|effect| match effect {
            Effect::Make(MakeWorktree::Talk {
                asked,
                folder,
                held,
                ..
            }) => Some((*asked, folder.as_str().to_owned(), held.clone())),
            _ => None,
        });
        let key = TerminalKey::of(&luned::api::TerminalKey {
            id: 30,
            made_at: Some(prost_types::Timestamp::default()),
        })
        .unwrap();
        assert_eq!(
            made,
            Some((
                talk::Asked::Fresh,
                TALK.to_owned(),
                Some(talk::Held {
                    worktree: talk,
                    closing: vec![key],
                })
            )),
            "Talk › New opens a fresh session and closes the last: {effects:?}"
        );
    }

    fn opened_talk(app: &mut App, at: &str, now: Moment) {
        use crate::actions::Action;

        app.sidebar.talk_at(Dir::parse(at).unwrap());
        app.handle_at(Event::Daemon(Ok(talk_host(at, 100))), now);
        let context = app.sidebar.worktree_context();
        let agent = app.sidebar.agent_for(&context);
        let asked = app
            .sidebar
            .act_in_menu(&context, Action::TalkOpen, agent, now.system);
        app.follow(asked, now);
        assert_eq!(
            app.viewed().map(Viewed::worktree),
            Some(WorktreeId::of(300).unwrap())
        );
    }

    #[test]
    fn dictation_sends_in_talk_and_writes_elsewhere() {
        let (mut app, _inbox, _state) = test_app(120, 30);
        let now = Moment::now();
        opened_talk(&mut app, "/s/lune/Talk", now);
        assert!(app.in_talk());
        let session = Where::Session(None);
        assert_eq!(app.dictation_stopping(&session), dictation::Stopping::Sends);

        let work = WorktreeId::of(100).unwrap();
        app.go_worktree(&Machine::Local, work, None, now.system);
        app.enter_insert(now.system);
        assert_eq!(app.viewed().map(Viewed::worktree), Some(work));
        assert!(!app.in_talk());
        assert_eq!(
            app.dictation_stopping(&session),
            dictation::Stopping::Writes
        );
    }

    #[test]
    fn talk_speaks_its_answers_from_the_menu_and_keeps_it() {
        use crate::actions::Action;

        let (mut app, _inbox, state) = test_app(120, 30);
        let now = Moment::now();
        let root = state.path().join("Talk");
        app.sidebar
            .talk_at(Dir::parse(root.to_str().unwrap()).unwrap());
        app.handle_at(Event::Daemon(Ok(busy_host(1, "work"))), now);
        let (events, _heard) = events();
        let mut runner = Runner::new(None, events, None, Vec::new());
        let mut out = Vec::new();
        for (speaks, said) in [
            (true, "read aloud as they finish"),
            (false, "no longer read aloud"),
        ] {
            let context = app.sidebar.worktree_context();
            let agent = app.sidebar.agent_for(&context);
            let asked = app
                .sidebar
                .act_in_menu(&context, Action::TalkSpeaks, agent, now.system);
            assert_eq!(asked, Asked::TalkSpeaks);
            app.follow(asked, now);
            runner.perform(&mut app, &mut out, now).unwrap();
            assert_eq!(talk::Folder::at(root.clone()).speaks().unwrap(), speaks);
            let told = app.sidebar.notices().newest().unwrap_or_default();
            assert!(told.contains(said), "{told}");
        }
    }

    #[test]
    fn hands_free_turns_on_from_the_menu_with_speak_answers_and_keeps_it() {
        use crate::actions::Action;

        let (mut app, _inbox, state) = test_app(120, 30);
        let now = Moment::now();
        let root = state.path().join("Talk");
        app.sidebar
            .talk_at(Dir::parse(root.to_str().unwrap()).unwrap());
        app.handle_at(Event::Daemon(Ok(busy_host(1, "work"))), now);
        let (events, _heard) = events();
        let mut runner = Runner::new(None, events, None, Vec::new());
        let mut out = Vec::new();
        for (free, said) in [(true, "hands-free is on"), (false, "hands-free is off")] {
            let context = app.sidebar.worktree_context();
            let agent = app.sidebar.agent_for(&context);
            let asked = app
                .sidebar
                .act_in_menu(&context, Action::TalkHandsFree, agent, now.system);
            assert_eq!(asked, Asked::TalkHandsFree);
            app.follow(asked, now);
            runner.perform(&mut app, &mut out, now).unwrap();
            let folder = talk::Folder::at(root.clone());
            assert_eq!(folder.hands_free().unwrap(), free);
            assert!(folder.speaks().unwrap(), "hands-free speaks its answers");
            let told = app.sidebar.notices().newest().unwrap_or_default();
            assert!(told.contains(said), "{told}");
        }
        assert!(
            !app.hands_free.talk.on(),
            "a lune that does not hold the voice does not listen"
        );
    }

    #[test]
    fn talk_s_claude_code_session_is_found_by_its_folder() {
        let (mut app, _inbox, _state) = test_app(120, 30);
        let now = Moment::now();
        assert_eq!(app.sidebar.talk_agent(), None);
        app.sidebar.talk_at(Dir::parse("/s/lune/Talk").unwrap());
        app.handle_at(Event::Daemon(Ok(talk_host("/s/lune/Talk", 100))), now);
        let (key, status) = app.sidebar.talk_agent().expect("Talk's agent is seen");
        assert_eq!(key.id.get(), 30);
        assert_eq!(status, lune_protocol::agent_status::AgentStatus::Idle);
        app.sidebar
            .talk_at(Dir::parse("/s/lune/Elsewhere").unwrap());
        assert_eq!(app.sidebar.talk_agent(), None);
    }

    fn hands_free_listening(app: &mut App, mic: Mic) -> NonZeroU64 {
        assert!(app.hands_free.talk.turn(true));
        if mic == Mic::Controls {
            assert!(
                app.hands_free
                    .talk
                    .seen(true, Talking::Ended, Instant::now())
            );
        }
        assert_eq!(app.hands_free.talk.mic(), mic);
        let number = app.next_dictation();
        let (listening, _stop) = Listening::new();
        app.hands_free.ear = Some(Ear {
            number,
            mic,
            _listening: listening,
        });
        number
    }

    #[test]
    fn what_hands_free_hears_is_typed_into_talk_and_it_thinks_until_sent() {
        let (mut app, _inbox, _state) = test_app(120, 30);
        let now = Moment::now();
        app.sidebar.talk_at(Dir::parse("/s/lune/Talk").unwrap());
        app.handle_at(Event::Daemon(Ok(talk_host("/s/lune/Talk", 100))), now);
        let _ = app.take_effects();
        let number = hands_free_listening(&mut app, Mic::Turn);
        let words = Spoken::Words("What needs".to_owned());
        app.handle_at(
            Event::Spoken {
                number,
                spoken: words,
            },
            now,
        );
        assert!(
            app.take_effects().is_empty(),
            "words go on until they pause"
        );

        let said = Spoken::Ended(Ok("What needs me today?".to_owned()));
        app.handle_at(
            Event::Spoken {
                number,
                spoken: said,
            },
            now,
        );
        let effects = app.take_effects();
        assert!(
            matches!(
                effects.as_slice(),
                [Effect::TalkSend { key, said }] if key.id.get() == 30 && said == "What needs me today?"
            ),
            "{effects:?}"
        );
        assert!(
            app.hands_free.ear.is_none(),
            "the mic is closed while Talk thinks"
        );
        assert_eq!(app.hands_free.talk.mark(), Some(hands_free::Mark::Thinking));
        app.handle_at(Event::TalkSent(Ok(())), now);
        assert_eq!(app.hands_free.talk.mic(), Mic::Closed);
        assert_eq!(
            app.status_bar_snapshot(now.system).talk,
            Some(hands_free::Mark::Thinking)
        );
    }

    #[test]
    fn hands_free_with_no_talk_session_types_nothing_and_listens_on() {
        let (mut app, _inbox, _state) = test_app(120, 30);
        let now = Moment::now();
        app.sidebar.talk_at(Dir::parse("/s/lune/Talk").unwrap());
        let number = hands_free_listening(&mut app, Mic::Turn);
        let said = Spoken::Ended(Ok("Brief me.".to_owned()));
        app.handle_at(
            Event::Spoken {
                number,
                spoken: said,
            },
            now,
        );
        assert!(app.take_effects().is_empty());
        let told = app.sidebar.notices().newest().unwrap_or_default();
        assert!(told.contains("open Talk"), "{told}");
        assert_eq!(app.hands_free.talk.mic(), Mic::Turn);
    }

    #[test]
    fn hands_free_drops_what_it_hears_while_reading_and_stops_when_told() {
        let (mut app, _inbox, state) = test_app(120, 30);
        let now = Moment::now();
        let root = state.path().join("Talk");
        app.sidebar
            .talk_at(Dir::parse(root.to_str().unwrap()).unwrap());
        app.handle_at(Event::Daemon(Ok(busy_host(1, "work"))), now);
        let _ = app.take_effects();
        let number = hands_free_listening(&mut app, Mic::Controls);
        let echo = Spoken::Ended(Ok("Two pull requests need you.".to_owned()));
        app.handle_at(
            Event::Spoken {
                number,
                spoken: echo,
            },
            now,
        );
        assert!(
            app.take_effects().is_empty(),
            "its own reading is never sent"
        );
        assert!(app.hands_free.talk.on());

        let number = hands_free_listening_again(&mut app, Mic::Controls);
        let off = Spoken::Ended(Ok("Stop listening.".to_owned()));
        app.handle_at(
            Event::Spoken {
                number,
                spoken: off,
            },
            now,
        );
        assert!(!app.hands_free.talk.on());
        assert!(app.hands_free.ear.is_none());
        let effects = app.take_effects();
        assert!(
            matches!(
                effects.as_slice(),
                [Effect::TalkHandsFree { root: off, free: Some(false) }] if *off == root
            ),
            "{effects:?}"
        );
    }

    fn hands_free_listening_again(app: &mut App, mic: Mic) -> NonZeroU64 {
        let number = app.next_dictation();
        let (listening, _stop) = Listening::new();
        app.hands_free.ear = Some(Ear {
            number,
            mic,
            _listening: listening,
        });
        number
    }

    #[cfg(feature = "voice")]
    #[test]
    fn a_key_in_talk_stops_the_reading_and_a_key_elsewhere_does_not() {
        let (mut app, _inbox, state) = test_app(120, 30);
        let now = Moment::now();
        let voiced = voiced::VOICE.expect("voice feature is enabled");
        let socket = state.path().join(peers::VOICE_SOCKET);
        let (holder_events, holder_heard) = events();
        peers::listening_voice(voiced, &socket, &holder_events).expect("voice holder listens");
        app.handle_at(
            Event::VoicePeers(peers::VoiceHeard::Peering(voiced, socket)),
            now,
        );
        let mut peers = peers::VoicePeers::default();
        let stopped = |peers: &mut peers::VoicePeers| {
            let mut stopped = false;
            while let Ok(event) = holder_heard.try_recv() {
                match event {
                    Event::VoicePeers(peers::VoiceHeard::Peer(_, number, peered)) => {
                        peers.heard(number, peered);
                    }
                    Event::StopAloud(_) => stopped = true,
                    _ => {}
                }
            }
            stopped
        };
        lune_waits::eventually("the peer reaches the voice holder", || {
            let _ = stopped(&mut peers);
            matches!(app.desktop.reader(), Reader::Another(_)).then_some(())
        });

        opened_talk(&mut app, "/s/lune/Talk", now);
        let typed = KeyEvent::new(KeyCode::Char('n'), KeyModifiers::NONE);
        app.handle_at(Event::Input(Input::Key(typed)), now);
        lune_waits::eventually("a key in Talk stops the reading", || {
            stopped(&mut peers).then_some(())
        });

        let work = WorktreeId::of(100).unwrap();
        app.go_worktree(&Machine::Local, work, None, now.system);
        app.enter_insert(now.system);
        app.handle_at(Event::Input(Input::Key(typed)), now);
        lune_waits::never("a key elsewhere reads on", || {
            stopped(&mut peers).then_some(())
        });
    }

    #[test]
    fn talk_with_no_project_yet_is_made_in_its_folder() {
        use crate::actions::Action;

        const TALK: &str = "/s/lune/Talk";
        let (mut app, _inbox, _state) = test_app(120, 30);
        let now = Moment::now();
        app.sidebar.talk_at(Dir::parse(TALK).unwrap());
        app.handle_at(Event::Daemon(Ok(busy_host(1, "work"))), now);
        let context = app.sidebar.worktree_context();
        let agent = app.sidebar.agent_for(&context);
        let asked = app
            .sidebar
            .act_in_menu(&context, Action::TalkOpen, agent, now.system);
        app.follow(asked, now);
        let effects = app.take_effects();
        assert!(
            effects.iter().any(|effect| matches!(
                effect,
                Effect::Make(MakeWorktree::Talk {
                    asked: talk::Asked::Open,
                    held: None,
                    folder,
                    ..
                }) if folder.as_str() == TALK
            )),
            "{effects:?}"
        );
    }

    #[test]
    fn the_dashboard_opens_from_the_menu_shows_who_waits_and_enter_jumps_there() {
        use crate::actions::Action;
        use luned::api::{self, show_request, show_response};

        let (mut terminal, _written) = test_terminal(140, 30);
        let (mut app, _inbox, _state) = test_app(140, 30);
        let now = Moment::now();
        let mut host = busy_host(2, "work");
        let made_at = Some(prost_types::Timestamp::default());
        let Some(api::Projects {
            held: Some(api::projects::Held::Kept(kept)),
        }) = &mut host.projects
        else {
            panic!("busy_host keeps its projects");
        };
        let Some(api::project::Holds::Clone(clone)) = &mut kept.projects[0].holds else {
            panic!("busy_host's project is a clone");
        };
        clone.worktrees.push(api::Worktree {
            id: 200,
            name: "issue-7".to_owned(),
            folder: "/w/lune-issue-7".to_owned(),
            seen: Some(api::worktree::Seen::Unread(())),
            terminals: vec![api::Terminal {
                id: 3,
                found: Some(api::terminal::Found::Key(api::TerminalKey {
                    id: 3,
                    made_at,
                })),
                folder: "/w/lune-issue-7".to_owned(),
                command: Some("claude".to_owned()),
                ..api::Terminal::default()
            }],
            ..api::Worktree::default()
        });
        host.agents.push(api::Agent {
            pid: 7,
            harness: Some(api::Harness::ClaudeCode.into()),
            cwd: "/w/lune-issue-7".to_owned(),
            status: Some(api::agent::Status::KnownStatus(api::Status::Waiting.into())),
            terminal: Some(api::TerminalKey { id: 3, made_at }),
            topic: Some("asks first".to_owned()),
            ..api::Agent::default()
        });
        app.handle_at(Event::Daemon(Ok(host)), now);
        let worktree = WorktreeId::of(100).unwrap();
        app.go_worktree(&Machine::Local, worktree, None, now.system);

        let context = app.sidebar.worktree_context();
        let agent = app.sidebar.agent_for(&context);
        let asked = app
            .sidebar
            .act_in_menu(&context, Action::Dashboard, agent, now.system);
        assert_eq!(
            asked,
            Asked::Dashboard {
                on: Machine::Local,
                worktree: Some(worktree),
            }
        );
        app.follow(asked, now);
        assert_eq!(app.viewed().map(Viewed::worktree), Some(worktree));

        let shown_number = app.viewed().unwrap().number();
        let laid = luned::Laid::heard(show_response::Laid {
            worktree: 100,
            size: Some(show_request::Size {
                columns: 100,
                rows: 28,
            }),
            views: vec![show_response::View {
                id: 9,
                rect: Some(show_response::Rect {
                    column: 0,
                    row: 0,
                    columns: 100,
                    rows: 28,
                }),
                found: Some(show_response::view::Found::Dashboard(())),
                phone_size: None,
            }],
            shown: Some(show_response::laid::Shown::Tiled(9)),
            version: None,
            tabs: Vec::new(),
        })
        .unwrap();
        app.handle_at(
            Event::Shown(
                shown_number,
                luned::Heard::Laid {
                    laid,
                    heard: luned::Echoed::Unnumbered,
                },
            ),
            now,
        );
        app.give(SplitSide::Session(ViewMode::Normal), None, now.system);
        assert!(app.viewed().is_some_and(Viewed::showing_dashboard));
        let shown = painted_text(&painted_buffer(&mut app, 140, 30, now)).join("\n");
        assert!(shown.contains("Needs you (1)"), "{shown}");
        assert!(
            shown.contains("● asks first · lune/issue-7 · blocked (input)"),
            "{shown}"
        );
        assert!(shown.contains("● work · lune/main · working"), "{shown}");
        assert!(shown.contains("hardware not read yet"), "{shown}");
        let _ = app.take_effects();
        app.tick(now);
        let effects = app.take_effects();
        assert!(
            effects
                .iter()
                .any(|effect| matches!(effect, Effect::Hardware { on: Machine::Local })),
            "the dashboard reads this machine's hardware: {effects:?}"
        );
        let permille = |value| lune_protocol::telemetry::UsedPermille::try_new(value).unwrap();
        let used = luned::hardware::Use {
            cpu: permille(430),
            memory: permille(610),
            disk: Some(permille(300)),
        };
        app.handle_at(
            Event::Hardware {
                on: Machine::Local,
                used: Ok(used),
            },
            now,
        );
        let shown = painted_text(&painted_buffer(&mut app, 140, 30, now)).join("\n");
        let gauge = |label: &str| {
            let line = shown.lines().find(|line| line.contains(label));
            let line = line.unwrap_or_else(|| panic!("no {label} gauge: {shown}"));
            let read = line.split_once(label).expect("the label is on its line").1;
            read.split_whitespace()
                .nth(1)
                .unwrap_or_default()
                .to_owned()
        };
        assert_eq!(gauge(" cpu "), "43%");
        assert_eq!(gauge(" mem "), "61%");
        assert_eq!(gauge(" disk "), "30%");

        press_key(
            &mut app,
            &mut terminal,
            KeyCode::Enter,
            KeyModifiers::NONE,
            now,
        );
        assert_eq!(
            app.viewed().map(Viewed::worktree),
            WorktreeId::of(200),
            "Enter on the waiting agent goes to its worktree"
        );
    }

    #[test]
    fn ctrl_space_in_review_diff_panel_and_log_stays_in_place_for_space_leader() {
        use luned::api::{show_request, show_response};

        let (mut terminal, _written) = test_terminal(120, 24);
        let (mut app, _inbox, _state) = test_app(120, 24);
        let now = Moment::now();
        app.handle_at(Event::Daemon(Ok(busy_host(2, "work"))), now);
        let worktree = WorktreeId::of(100).unwrap();
        app.go_worktree(&Machine::Local, worktree, None, now.system);
        let shown_number = app.viewed().unwrap().number();
        let review_laid = luned::Laid::heard(show_response::Laid {
            worktree: 100,
            size: Some(show_request::Size {
                columns: 40,
                rows: 22,
            }),
            views: vec![show_response::View {
                id: 1,
                rect: Some(show_response::Rect {
                    column: 0,
                    row: 0,
                    columns: 40,
                    rows: 22,
                }),
                found: Some(show_response::view::Found::Review(())),
                phone_size: None,
            }],
            shown: Some(show_response::laid::Shown::Tiled(1)),
            version: None,
            tabs: Vec::new(),
        })
        .unwrap();
        app.handle_at(
            Event::Shown(
                shown_number,
                luned::Heard::Laid {
                    laid: review_laid,
                    heard: luned::Echoed::Unnumbered,
                },
            ),
            now,
        );
        app.give(SplitSide::Session(ViewMode::Normal), None, now.system);
        assert_eq!(app.mode(), statusbar::Mode::Normal);

        press_key(&mut app, &mut terminal, NORMAL.0, NORMAL.1, now);
        assert_eq!(
            app.pane.side(),
            SplitSide::Session(ViewMode::Normal),
            "Ctrl Space in a review view leaves focus on the review view"
        );
        press_key(&mut app, &mut terminal, LEADER.0, LEADER.1, now);
        assert!(
            matches!(app.sidebar.floating(), Some(Floating::Menu(_))),
            "Space opens the floating which-key menu in the review view"
        );
        press_key(
            &mut app,
            &mut terminal,
            KeyCode::Esc,
            KeyModifiers::NONE,
            now,
        );

        app.follow(Asked::Log(LogCommand::Open), now);
        assert!(matches!(app.holder(), Holder::Log(Beneath::Terminal)));
        press_key(&mut app, &mut terminal, LEADER.0, LEADER.1, now);
        assert!(matches!(app.sidebar.floating(), Some(Floating::Menu(_))));
        press_key(
            &mut app,
            &mut terminal,
            KeyCode::Esc,
            KeyModifiers::NONE,
            now,
        );
        assert!(
            matches!(app.holder(), Holder::Log(Beneath::Terminal)),
            "Esc closes the floating menu and leaves focus in the log window"
        );
        press_key(&mut app, &mut terminal, NORMAL.0, NORMAL.1, now);
        assert!(
            matches!(app.holder(), Holder::Terminal(ViewMode::Normal)),
            "Esc in the log window closes it back to the view, not the sidebar"
        );

        app.open_diff_panel(Machine::Local, worktree, now.system);
        assert!(matches!(app.holder(), Holder::DiffPanel(Beneath::Terminal)));
        press_key(&mut app, &mut terminal, LEADER.0, LEADER.1, now);
        assert!(matches!(app.sidebar.floating(), Some(Floating::Menu(_))));
        press_key(
            &mut app,
            &mut terminal,
            KeyCode::Esc,
            KeyModifiers::NONE,
            now,
        );
        assert!(
            matches!(app.holder(), Holder::DiffPanel(Beneath::Terminal)),
            "Esc closes the floating menu and leaves focus in the diff panel"
        );
        press_key(&mut app, &mut terminal, NORMAL.0, NORMAL.1, now);
        assert!(
            matches!(app.holder(), Holder::Terminal(ViewMode::Normal)),
            "Esc in the diff panel closes it back to the view, not the sidebar"
        );
    }

    #[test]
    fn ctrl_space_from_home_unlaid_and_external_fold_lands_on_seated_or_ancestor_row() {
        let (mut terminal, _written) = test_terminal(120, 24);
        let (mut app, _inbox, state) = test_app(120, 24);
        let now = Moment::now();
        app.handle_at(Event::Daemon(Ok(busy_host(2, "work"))), now);
        let project = ProjectId::of(1).unwrap();
        let worktree = WorktreeId::of(100).unwrap();

        app.go_worktree(&Machine::Local, worktree, None, now.system);
        let shown_number = app.viewed().unwrap().number();
        app.handle_at(
            Event::Shown(
                shown_number,
                luned::Heard::Laid {
                    laid: terminal_laid(&[(1, 1), (2, 2)], 2),
                    heard: luned::Echoed::Unnumbered,
                },
            ),
            now,
        );
        app.give(SplitSide::Session(ViewMode::Insert), None, now.system);
        press_key(&mut app, &mut terminal, NORMAL.0, NORMAL.1, now);
        let view2_context = app.sidebar.row_context();
        assert_eq!(
            view2_context
                .view_row()
                .map(|row| row.view().key().id.get()),
            Some(2),
            "sidebar cursor starts on view 2 before moving to Home"
        );

        app.go_home(&Machine::Local, project, now.system);
        app.give(SplitSide::Session(ViewMode::Insert), None, now.system);
        assert_eq!(app.mode(), statusbar::Mode::Insert);
        press_key(&mut app, &mut terminal, NORMAL.0, NORMAL.1, now);
        assert_eq!(app.pane.side(), SplitSide::Sidebar(SidebarSide::Pinned));
        assert_eq!(
            app.sidebar.row_context().project().map(|row| row.id()),
            Some(project),
            "Ctrl Space from Home lands on the project's row"
        );
        assert!(
            app.sidebar.row_context().view_row().is_none(),
            "Ctrl Space from Home does not stay on the previously lit view row"
        );
        press_key(
            &mut app,
            &mut terminal,
            KeyCode::Char('i'),
            KeyModifiers::NONE,
            now,
        );
        assert_eq!(app.mode(), statusbar::Mode::Insert);
        assert!(
            app.home().is_some(),
            "i from the landed project row returns to Home in Insert"
        );

        app.go_worktree(&Machine::Local, worktree, None, now.system);
        app.give(SplitSide::Session(ViewMode::Insert), None, now.system);
        assert_eq!(app.mode(), statusbar::Mode::Insert);
        press_key(&mut app, &mut terminal, NORMAL.0, NORMAL.1, now);
        assert_eq!(app.pane.side(), SplitSide::Sidebar(SidebarSide::Pinned));
        assert_eq!(
            app.sidebar.row_context().project().map(|row| row.id()),
            Some(project),
            "Ctrl Space from an unlaid worktree lands within that project"
        );

        let shown_number = app.viewed().unwrap().number();
        app.handle_at(
            Event::Shown(
                shown_number,
                luned::Heard::Laid {
                    laid: terminal_laid(&[(1, 1), (2, 2)], 2),
                    heard: luned::Echoed::Unnumbered,
                },
            ),
            now,
        );
        app.give(SplitSide::Session(ViewMode::Insert), None, now.system);
        let folded_project = state
            .path()
            .join("folded")
            .join(format!("project-{:016x}", project.get()));
        std::fs::write(&folded_project, b"").unwrap();
        app.handle_at(Event::Folds, now);
        press_key(&mut app, &mut terminal, NORMAL.0, NORMAL.1, now);
        assert_eq!(app.pane.side(), SplitSide::Sidebar(SidebarSide::Pinned));
        assert_eq!(
            app.sidebar.row_context().project().map(|row| row.id()),
            Some(project),
            "after another lune folds the project on disk, Ctrl Space lands on the visible project row"
        );
        assert!(app.sidebar.row_context().view_row().is_none());
    }

    #[test]
    fn pane_downgrades_insert_on_review_and_ignores_collapse_on_sidebar_only() {
        use luned::api::{show_request, show_response};

        let (mut app, _inbox, _state) = test_app(120, 24);
        let now = Moment::now();
        assert!(app.pane.is_sidebar_only());
        app.toggle_collapse(now.system);
        assert!(app.pane.is_sidebar_only());
        assert!(!app.pane.collapsed());
        assert_eq!(app.pane.side(), SplitSide::Sidebar(SidebarSide::Pinned));
        assert!(matches!(app.sidebar.view(), SidebarView::Expanded(_)));

        app.handle_at(Event::Daemon(Ok(busy_host(2, "work"))), now);
        let worktree = WorktreeId::of(100).unwrap();
        app.go_worktree(&Machine::Local, worktree, None, now.system);
        let shown_number = app.viewed().unwrap().number();
        app.handle_at(
            Event::Shown(
                shown_number,
                luned::Heard::Laid {
                    laid: terminal_laid(&[(1, 1)], 1),
                    heard: luned::Echoed::Unnumbered,
                },
            ),
            now,
        );
        app.give(SplitSide::Session(ViewMode::Insert), None, now.system);
        assert_eq!(app.pane.side(), SplitSide::Session(ViewMode::Insert));
        assert_eq!(app.mode(), statusbar::Mode::Insert);

        let review_laid = luned::Laid::heard(show_response::Laid {
            worktree: 100,
            size: Some(show_request::Size {
                columns: 40,
                rows: 22,
            }),
            views: vec![show_response::View {
                id: 1,
                rect: Some(show_response::Rect {
                    column: 0,
                    row: 0,
                    columns: 40,
                    rows: 22,
                }),
                found: Some(show_response::view::Found::Review(())),
                phone_size: None,
            }],
            shown: Some(show_response::laid::Shown::Tiled(1)),
            version: None,
            tabs: Vec::new(),
        })
        .unwrap();
        app.handle_at(
            Event::Shown(
                shown_number,
                luned::Heard::Laid {
                    laid: review_laid,
                    heard: luned::Echoed::Unnumbered,
                },
            ),
            now,
        );
        assert_eq!(
            app.pane.side(),
            SplitSide::Session(ViewMode::Normal),
            "Pane immediately downgrades Insert to Normal when Laid switches focus to Review"
        );
        assert_eq!(app.mode(), statusbar::Mode::Normal);
    }

    #[test]
    fn visual_search_and_text_flash_move_cursor_and_preserve_view_flash_on_lowercase_s() {
        use luned::mux::own::frames::Scrollback;

        let (mut terminal, _written) = test_terminal(120, 24);
        let (mut app, _inbox, _state) = test_app(120, 24);
        let now = Moment::now();
        app.handle_at(Event::Daemon(Ok(busy_host(2, "work"))), now);
        let worktree = WorktreeId::of(100).unwrap();
        app.go_worktree(&Machine::Local, worktree, None, now.system);
        let shown_number = app.viewed().unwrap().number();
        app.handle_at(
            Event::Shown(
                shown_number,
                luned::Heard::Laid {
                    laid: terminal_laid(&[(1, 11)], 1),
                    heard: luned::Echoed::Unnumbered,
                },
            ),
            now,
        );
        let screen_rows = [
            "one needle first ",
            "two middle space ",
            "three needle last",
            "four tail word   ",
        ];
        app.viewed_mut()
            .unwrap()
            .apply_test_frame(visual_test_frame(
                11,
                &screen_rows,
                Some((0, 0)),
                Scrollback::ZERO,
            ))
            .unwrap();
        app.give(SplitSide::Session(ViewMode::Normal), None, now.system);
        assert_eq!(app.mode(), statusbar::Mode::Normal);

        press_key(
            &mut app,
            &mut terminal,
            KeyCode::Char('/'),
            KeyModifiers::NONE,
            now,
        );
        assert!(app.viewed().unwrap().visual_typing());
        for ch in "isx".chars() {
            press_key(
                &mut app,
                &mut terminal,
                KeyCode::Char(ch),
                KeyModifiers::NONE,
                now,
            );
        }
        assert_eq!(
            app.mode(),
            statusbar::Mode::Normal,
            "typing i and s into / search does not leave Normal or open view flash"
        );
        assert_ne!(app.sidebar.holding(), Holding::Flash);
        for _ in 0..3 {
            press_key(
                &mut app,
                &mut terminal,
                KeyCode::Backspace,
                KeyModifiers::NONE,
                now,
            );
        }
        for ch in "needle".chars() {
            press_key(
                &mut app,
                &mut terminal,
                KeyCode::Char(ch),
                KeyModifiers::NONE,
                now,
            );
        }
        press_key(
            &mut app,
            &mut terminal,
            KeyCode::Enter,
            KeyModifiers::NONE,
            now,
        );
        assert!(!app.viewed().unwrap().visual_typing());

        press_key(
            &mut app,
            &mut terminal,
            KeyCode::Char('v'),
            KeyModifiers::NONE,
            now,
        );
        press_key(
            &mut app,
            &mut terminal,
            KeyCode::Char('n'),
            KeyModifiers::NONE,
            now,
        );
        press_key(
            &mut app,
            &mut terminal,
            KeyCode::Char('y'),
            KeyModifiers::NONE,
            now,
        );
        assert_eq!(
            take_copied_excerpt(&mut app).as_deref(),
            Some("needle first\ntwo middle space\nthree n")
        );

        press_key(
            &mut app,
            &mut terminal,
            KeyCode::Char('N'),
            KeyModifiers::SHIFT,
            now,
        );
        press_key(
            &mut app,
            &mut terminal,
            KeyCode::Char('v'),
            KeyModifiers::NONE,
            now,
        );
        press_key(
            &mut app,
            &mut terminal,
            KeyCode::Char('l'),
            KeyModifiers::NONE,
            now,
        );
        press_key(
            &mut app,
            &mut terminal,
            KeyCode::Char('y'),
            KeyModifiers::NONE,
            now,
        );
        assert_eq!(take_copied_excerpt(&mut app).as_deref(), Some("ne"));

        press_key(
            &mut app,
            &mut terminal,
            KeyCode::Char('g'),
            KeyModifiers::NONE,
            now,
        );
        assert!(app.viewed().unwrap().visual_pending_go());
        press_key(
            &mut app,
            &mut terminal,
            KeyCode::Char('i'),
            KeyModifiers::NONE,
            now,
        );
        assert!(!app.viewed().unwrap().visual_pending_go());
        assert_eq!(
            app.mode(),
            statusbar::Mode::Normal,
            "non-g after pending g cancels pending g instead of entering Insert"
        );

        press_key(
            &mut app,
            &mut terminal,
            KeyCode::Char(crate::visual::TEXT_FLASH_KEY),
            KeyModifiers::SHIFT,
            now,
        );
        assert!(app.viewed().unwrap().visual_typing());
        press_key(
            &mut app,
            &mut terminal,
            KeyCode::Char('t'),
            KeyModifiers::NONE,
            now,
        );
        press_key(
            &mut app,
            &mut terminal,
            KeyCode::Char('a'),
            KeyModifiers::NONE,
            now,
        );
        let buffer = painted_buffer(&mut app, 120, 24, now);
        let views = app.layout().views;
        let target_cell = &buffer[(views.x + 1 + 5, views.y + 2 + 3)];
        assert_eq!(
            target_cell.style().bg,
            Some(crate::moonlight::YELLOW),
            "S text flash paints label badge on matched screen cell"
        );
        let label_char = target_cell.symbol().chars().next().expect("label char");
        press_key(
            &mut app,
            &mut terminal,
            KeyCode::Char(label_char),
            KeyModifiers::NONE,
            now,
        );
        assert!(!app.viewed().unwrap().visual_typing());
        press_key(
            &mut app,
            &mut terminal,
            KeyCode::Char('v'),
            KeyModifiers::NONE,
            now,
        );
        press_key(
            &mut app,
            &mut terminal,
            KeyCode::Char('l'),
            KeyModifiers::NONE,
            now,
        );
        press_key(
            &mut app,
            &mut terminal,
            KeyCode::Char('l'),
            KeyModifiers::NONE,
            now,
        );
        press_key(
            &mut app,
            &mut terminal,
            KeyCode::Char('l'),
            KeyModifiers::NONE,
            now,
        );
        press_key(
            &mut app,
            &mut terminal,
            KeyCode::Char('y'),
            KeyModifiers::NONE,
            now,
        );
        assert_eq!(
            take_copied_excerpt(&mut app).as_deref(),
            Some("tail"),
            "S jumped cursor directly to the labelled match"
        );

        press_key(
            &mut app,
            &mut terminal,
            KeyCode::Char('g'),
            KeyModifiers::NONE,
            now,
        );
        press_key(
            &mut app,
            &mut terminal,
            KeyCode::Char('g'),
            KeyModifiers::NONE,
            now,
        );
        press_key(
            &mut app,
            &mut terminal,
            KeyCode::Char('v'),
            KeyModifiers::NONE,
            now,
        );
        assert_eq!(app.mode(), statusbar::Mode::Visual);
        press_key(
            &mut app,
            &mut terminal,
            KeyCode::Char(crate::visual::TEXT_FLASH_KEY),
            KeyModifiers::SHIFT,
            now,
        );
        assert_eq!(
            app.mode(),
            statusbar::Mode::Visual,
            "S from Visual keeps VISUAL status bar"
        );
        press_key(
            &mut app,
            &mut terminal,
            KeyCode::Char('s'),
            KeyModifiers::NONE,
            now,
        );
        press_key(
            &mut app,
            &mut terminal,
            KeyCode::Char('p'),
            KeyModifiers::NONE,
            now,
        );
        let buffer = painted_buffer(&mut app, 120, 24, now);
        let space_cell = &buffer[(views.x + 1 + 11, views.y + 2 + 1)];
        assert_eq!(space_cell.style().bg, Some(crate::moonlight::YELLOW));
        let space_label = space_cell.symbol().chars().next().expect("label char");
        press_key(
            &mut app,
            &mut terminal,
            KeyCode::Char(space_label),
            KeyModifiers::NONE,
            now,
        );
        press_key(
            &mut app,
            &mut terminal,
            KeyCode::Char('y'),
            KeyModifiers::NONE,
            now,
        );
        assert_eq!(app.mode(), statusbar::Mode::Normal);
        assert_eq!(
            take_copied_excerpt(&mut app).as_deref(),
            Some("one needle first\ntwo middle s"),
            "S inside Visual extends selection to the picked match"
        );

        press_key(
            &mut app,
            &mut terminal,
            KeyCode::Char('s'),
            KeyModifiers::NONE,
            now,
        );
        assert_eq!(
            app.sidebar.holding(),
            Holding::Flash,
            "lowercase s still opens view flash from Normal on a terminal view"
        );
        press_key(
            &mut app,
            &mut terminal,
            KeyCode::Esc,
            KeyModifiers::NONE,
            now,
        );
        assert_ne!(app.sidebar.holding(), Holding::Flash);
    }

    #[test]
    fn give_visual_exit_snaps_only_when_entering_insert_without_overlay_or_drag() {
        assert_eq!(
            give_visual_exit(
                SplitSide::Session(ViewMode::Normal),
                SplitSide::Session(ViewMode::Insert),
                false,
                Held::Nothing,
            ),
            VisualExit::SnapToBottom,
            "returning from Normal to Insert snaps scrollback to bottom"
        );
        assert_eq!(
            give_visual_exit(
                SplitSide::Sidebar(SidebarSide::Pinned),
                SplitSide::Session(ViewMode::Insert),
                false,
                Held::Nothing,
            ),
            VisualExit::SnapToBottom,
            "entering Insert from Sidebar snaps scrollback to bottom"
        );
        assert_eq!(
            give_visual_exit(
                SplitSide::Session(ViewMode::Normal),
                SplitSide::Session(ViewMode::Insert),
                false,
                Held::WorktreeSelecting,
            ),
            VisualExit::KeepScroll,
            "mouse-drag selection keeps scrollback position"
        );
        assert_eq!(
            give_visual_exit(
                SplitSide::Session(ViewMode::Insert),
                SplitSide::Session(ViewMode::Insert),
                true,
                Held::Nothing,
            ),
            VisualExit::KeepScroll,
            "opening an overlay over Insert (picker, dictation, brief, ask) keeps scrollback"
        );
        assert_eq!(
            give_visual_exit(
                SplitSide::Session(ViewMode::Insert),
                SplitSide::Session(ViewMode::Insert),
                false,
                Held::Nothing,
            ),
            VisualExit::KeepScroll,
            "closing an overlay back into Insert keeps scrollback"
        );
        assert_eq!(
            give_visual_exit(
                SplitSide::Session(ViewMode::Insert),
                SplitSide::Collapsed(ViewMode::Insert),
                false,
                Held::Nothing,
            ),
            VisualExit::KeepScroll,
            "toggling sidebar collapse while in Insert keeps scrollback"
        );
    }

    #[test]
    fn palette_close_and_waiting_actions_stay_in_the_palette_box_and_tuck_on_leave() {
        use lune_domain::projects::Dir;
        use lune_protocol::github::PullNumber;
        use lune_protocol::said::Said;
        use luned::prunes;
        use luned::rebases::{Came, Rebased};

        use crate::actions::PALETTE;
        use crate::sidebar::{Seat, SeatedLayout, Sitting};

        lune_protocol::stamp!();
        let (mut terminal, _written) = test_terminal(100, 30);
        let (mut app, _inbox, _state) = test_app(100, 30);
        let now = Moment::now();

        let host = swept_host();
        app.handle_at(Event::Daemon(Ok(host)), now);
        let worktree = WorktreeId::of(100).unwrap();
        app.go_worktree(&Machine::Local, worktree, None, now.system);
        app.sidebar.sit(
            Seat {
                on: Machine::Local,
                project: ProjectId::of(1).unwrap(),
                at: Sitting::Worktree {
                    worktree,
                    layout: SeatedLayout::Live {
                        arranged: Grouped::Tabs,
                        version: None,
                        view: Some(SeatedView::Terminal(ViewKey::terminal(2))),
                    },
                },
            },
            now.system,
        );
        app.give(SplitSide::Session(ViewMode::Insert), None, now.system);

        let open_palette = |app: &mut App, terminal: &mut TestTerminal| {
            press_key(app, terminal, PALETTE.0, PALETTE.1, now);
            assert!(matches!(app.over, Some(Over::Picker(_))));
            let _ = app.take_effects();
        };
        let type_word = |app: &mut App, terminal: &mut TestTerminal, word: &str| {
            for c in word.chars() {
                press_key(app, terminal, KeyCode::Char(c), KeyModifiers::NONE, now);
            }
        };
        let picker_text = |app: &App| -> String {
            let Some(Over::Picker(picker)) = &app.over else {
                panic!("expected Picker overlay");
            };
            let area = Rect::new(0, 0, 100, 30);
            let mut buffer = Buffer::empty(area);
            let _ = picker.draw(&mut buffer, area, now.system);
            (0..area.height)
                .map(|y| {
                    (0..area.width)
                        .map(|x| buffer[(x, y)].symbol())
                        .collect::<String>()
                })
                .collect::<Vec<_>>()
                .join("\n")
        };

        open_palette(&mut app, &mut terminal);
        type_word(&mut app, &mut terminal, "terminal");
        press_key(
            &mut app,
            &mut terminal,
            KeyCode::Enter,
            KeyModifiers::NONE,
            now,
        );
        type_word(&mut app, &mut terminal, "close");
        press_key(
            &mut app,
            &mut terminal,
            KeyCode::Enter,
            KeyModifiers::NONE,
            now,
        );
        assert!(matches!(app.over, Some(Over::Picker(_))));
        assert!(
            app.sidebar.floating().is_none() && app.sidebar.holding() == Holding::Nothing,
            "Close view stays in the palette box instead of opening a menu"
        );
        assert!(
            picker_text(&app).contains("Close the view? 1 agent, 1 busy"),
            "{}",
            picker_text(&app)
        );
        press_key(
            &mut app,
            &mut terminal,
            KeyCode::Backspace,
            KeyModifiers::NONE,
            now,
        );
        assert!(matches!(app.over, Some(Over::Picker(_))));
        let back_text = picker_text(&app);
        assert!(
            !back_text.contains("Close the view?"),
            "Backspace leaves the confirmation: {back_text}"
        );
        assert!(
            back_text.contains("close_"),
            "Backspace returns to the palette list with query kept: {back_text}"
        );
        press_key(
            &mut app,
            &mut terminal,
            KeyCode::Enter,
            KeyModifiers::NONE,
            now,
        );
        assert!(picker_text(&app).contains("Close the view? 1 agent, 1 busy"));
        press_key(
            &mut app,
            &mut terminal,
            KeyCode::Char('y'),
            KeyModifiers::NONE,
            now,
        );
        assert!(app.over.is_none(), "confirming Close closes the palette");
        assert!(
            app.take_effects()
                .iter()
                .any(|effect| matches!(effect, Effect::Close { .. })),
            "confirming Close queues Effect::Close"
        );

        open_palette(&mut app, &mut terminal);
        type_word(&mut app, &mut terminal, "worktree");
        press_key(
            &mut app,
            &mut terminal,
            KeyCode::Enter,
            KeyModifiers::NONE,
            now,
        );
        type_word(&mut app, &mut terminal, "delete merged");
        press_key(
            &mut app,
            &mut terminal,
            KeyCode::Enter,
            KeyModifiers::NONE,
            now,
        );
        assert!(matches!(app.over, Some(Over::Picker(_))));
        assert!(app.sidebar.floating().is_none());
        let sweep_menu = app
            .take_effects()
            .into_iter()
            .find_map(|effect| match effect {
                Effect::Prunes { menu, .. } => Some(menu),
                _ => None,
            })
            .expect("Delete merged queues Effect::Prunes");
        let plan = prunes::Plan {
            repository: "/w/lune".to_owned(),
            goes: vec![prunes::Goes {
                folder: Dir::parse("/w/lune-old").unwrap(),
                branch: prunes::ShortBranch::parse("old").unwrap(),
                head: lune_domain::flows::GitOid::parse("abcabcabcabcabcabcabcabcabcabcabcabcabca")
                    .unwrap(),
                number: PullNumber::of(7).unwrap(),
                bytes: Some(1024),
                pushed: prunes::Pushed::Nowhere,
            }],
            kept: Vec::new(),
            unasked: Vec::new(),
        };
        app.handle_at(
            Event::Prunes {
                menu: sweep_menu,
                plan: Ok(plan),
            },
            now,
        );
        assert!(picker_text(&app).contains("Delete 1 merged worktree?"));
        press_key(
            &mut app,
            &mut terminal,
            KeyCode::Char('y'),
            KeyModifiers::NONE,
            now,
        );
        let delete_menu = app
            .take_effects()
            .into_iter()
            .find_map(|effect| match effect {
                Effect::Prune { menu, .. } => Some(menu),
                _ => None,
            })
            .expect("confirming Swept queues Effect::Prune");
        assert!(picker_text(&app).contains("Deleting 1 merged worktree…"));
        press_key(&mut app, &mut terminal, PALETTE.0, PALETTE.1, now);
        assert!(app.over.is_none());
        assert!(
            app.sidebar.turning(),
            "closing the palette while Pruning tucks the wait into sidebar.working"
        );
        app.handle_at(
            Event::Pruned {
                menu: delete_menu,
                pruned: Ok(prunes::Pruned::Went(Vec::new())),
            },
            now,
        );

        open_palette(&mut app, &mut terminal);
        type_word(&mut app, &mut terminal, "git");
        press_key(
            &mut app,
            &mut terminal,
            KeyCode::Enter,
            KeyModifiers::NONE,
            now,
        );
        type_word(&mut app, &mut terminal, "rebase");
        press_key(
            &mut app,
            &mut terminal,
            KeyCode::Enter,
            KeyModifiers::NONE,
            now,
        );
        assert!(matches!(app.over, Some(Over::Picker(_))));
        assert!(app.sidebar.floating().is_none());
        let rebase_menu = app
            .take_effects()
            .into_iter()
            .find_map(|effect| match effect {
                Effect::Rebase { menu, .. } => Some(menu),
                _ => None,
            })
            .expect("Rebase queues Effect::Rebase");
        assert!(picker_text(&app).contains("Rebasing "));
        press_key(
            &mut app,
            &mut terminal,
            KeyCode::Backspace,
            KeyModifiers::NONE,
            now,
        );
        assert!(matches!(app.over, Some(Over::Picker(_))));
        assert!(picker_text(&app).contains("rebase_"));
        app.handle_at(
            Event::Rebased {
                menu: rebase_menu,
                rebased: Ok(Rebased {
                    branch: Said::new("main".to_owned()).unwrap(),
                    onto: Said::new("origin/main".to_owned()).unwrap(),
                    came: Came::Already,
                }),
            },
            now,
        );
        assert!(
            matches!(app.over, Some(Over::Picker(_))),
            "a tucked Rebase finishing does not close the open palette"
        );
    }

    #[test]
    fn palette_refuses_new_waits_when_working_is_full_and_recovers_after_one_finishes() {
        use lune_protocol::said::Said;
        use luned::rebases::{Came, Rebased};

        use crate::actions::PALETTE;
        use crate::sidebar::{Seat, SeatedLayout, Sitting, WORKING_MAX};

        lune_protocol::stamp!();
        let (mut terminal, _written) = test_terminal(100, 30);
        let (mut app, _inbox, _state) = test_app(100, 30);
        let now = Moment::now();

        let host = swept_host();
        app.handle_at(Event::Daemon(Ok(host)), now);
        let worktree = WorktreeId::of(100).unwrap();
        app.go_worktree(&Machine::Local, worktree, None, now.system);
        app.sidebar.sit(
            Seat {
                on: Machine::Local,
                project: ProjectId::of(1).unwrap(),
                at: Sitting::Worktree {
                    worktree,
                    layout: SeatedLayout::Live {
                        arranged: Grouped::Tabs,
                        version: None,
                        view: Some(SeatedView::Terminal(ViewKey::terminal(2))),
                    },
                },
            },
            now.system,
        );
        app.give(SplitSide::Session(ViewMode::Insert), None, now.system);

        press_key(&mut app, &mut terminal, PALETTE.0, PALETTE.1, now);
        for c in "git".chars() {
            press_key(
                &mut app,
                &mut terminal,
                KeyCode::Char(c),
                KeyModifiers::NONE,
                now,
            );
        }
        press_key(
            &mut app,
            &mut terminal,
            KeyCode::Enter,
            KeyModifiers::NONE,
            now,
        );
        for c in "rebase".chars() {
            press_key(
                &mut app,
                &mut terminal,
                KeyCode::Char(c),
                KeyModifiers::NONE,
                now,
            );
        }
        let _ = app.take_effects();

        let mut first_menu = None;
        for _ in 0..WORKING_MAX {
            press_key(
                &mut app,
                &mut terminal,
                KeyCode::Enter,
                KeyModifiers::NONE,
                now,
            );
            let menu = app
                .take_effects()
                .into_iter()
                .find_map(|effect| match effect {
                    Effect::Rebase { menu, .. } => Some(menu),
                    _ => None,
                })
                .expect("Rebase queues Effect::Rebase while below WORKING_MAX");
            first_menu.get_or_insert(menu);
            press_key(
                &mut app,
                &mut terminal,
                KeyCode::Backspace,
                KeyModifiers::NONE,
                now,
            );
        }

        press_key(
            &mut app,
            &mut terminal,
            KeyCode::Enter,
            KeyModifiers::NONE,
            now,
        );
        assert!(
            app.take_effects()
                .iter()
                .all(|effect| !matches!(effect, Effect::Rebase { .. })),
            "Rebase past WORKING_MAX does not queue another Effect::Rebase"
        );
        let Some(Over::Picker(picker)) = &app.over else {
            panic!("palette stays open with the refusal");
        };
        let area = Rect::new(0, 0, 100, 30);
        let mut buffer = Buffer::empty(area);
        let _ = picker.draw(&mut buffer, area, now.system);
        let shown = (0..area.height)
            .map(|y| {
                (0..area.width)
                    .map(|x| buffer[(x, y)].symbol())
                    .collect::<String>()
            })
            .collect::<Vec<_>>()
            .join("\n");
        assert!(
            shown.contains(&format!("{WORKING_MAX} tasks are already running")),
            "{shown}"
        );

        let menu_context = app.context();
        let agent = agents::Picked::ByYou(agents::Harness::ClaudeCode);
        assert_eq!(
            app.sidebar.act_in_menu(
                &menu_context,
                crate::actions::Action::Rebase,
                agent,
                now.system
            ),
            Asked::Nothing,
            "sidebar menu also refuses a waiting task at WORKING_MAX"
        );
        assert!(
            app.sidebar.floating().is_none(),
            "refused sidebar menu wait does not open a floating waiting menu"
        );

        app.handle_at(
            Event::Rebased {
                menu: first_menu.unwrap(),
                rebased: Ok(Rebased {
                    branch: Said::new("main".to_owned()).unwrap(),
                    onto: Said::new("origin/main".to_owned()).unwrap(),
                    came: Came::Already,
                }),
            },
            now,
        );
        press_key(
            &mut app,
            &mut terminal,
            KeyCode::Enter,
            KeyModifiers::NONE,
            now,
        );
        assert!(
            app.take_effects()
                .iter()
                .any(|effect| matches!(effect, Effect::Rebase { .. })),
            "Rebase is admitted again once a tucked wait finishes"
        );
    }

    #[test]
    fn stale_draft_reply_does_not_drop_active_retry_handle() {
        let (events, _rx) = crate::host::events();
        let mut runner = Runner::new(None, events.clone(), None, Vec::new());
        let number = IssueId::of(1);
        let first = issue::DraftId::of(1);
        let second = issue::DraftId::of(2);

        let slot = crate::jobs::try_slot().unwrap();
        let asking = brief::Asking::on_slot_due(
            slot,
            &events,
            move |drafted: Result<(), String>| Event::Drafted {
                number,
                attempt: second,
                drafted: drafted.and_then(|()| Err("unused".to_owned())),
            },
            |wanted, due| {
                let _ = wanted.wait_for(Duration::from_secs(5));
                due.forgone();
            },
        );
        runner.issue_draft = Some((number, second, asking));

        runner.on_event(&Event::Drafted {
            number,
            attempt: first,
            drafted: Err("stale".to_owned()),
        });
        assert!(
            matches!(
                runner.issue_draft,
                Some((held_number, held_attempt, _)) if held_number == number && held_attempt == second
            ),
            "stale attempt reply must not drop the live retry handle"
        );

        runner.on_event(&Event::Drafted {
            number,
            attempt: second,
            drafted: Ok(test_draft()),
        });
        assert!(
            runner.issue_draft.is_none(),
            "matching attempt reply clears the held draft handle"
        );
    }

    #[test]
    fn dismissing_issue_overlay_via_give_cancels_draft_and_syncs_kept_words() {
        let mut app = App::new(100, 24);
        let now = Moment::now();
        let repo = test_issue_repository();
        app.unfiled.keep(
            IssueId::of(1),
            repo.clone(),
            OnGitHub::parse("lorenzolfm/lune").unwrap(),
            Said::new("initial words".to_owned()).unwrap(),
        );
        let mut issue = Issue::new(
            IssueId::of(2),
            repo.clone(),
            agents::Harness::ClaudeCode,
            &app.unfiled,
        );
        issue.listed(Ok(test_listed_remotes("origin", "lorenzolfm/lune")));
        issue.dictated("edited");
        let attempt = issue.start_draft().unwrap().attempt();
        app.give(
            SplitSide::Sidebar(SidebarSide::Pinned),
            Some(Over::Issue(issue)),
            now.system,
        );

        app.give(SplitSide::Sidebar(SidebarSide::Pinned), None, now.system);

        let effects = app.take_effects();
        assert!(
            effects.iter().any(|effect| matches!(
                effect,
                Effect::CancelDraftIssue(id, a) if *id == IssueId::of(2) && *a == attempt
            )),
            "dismissing via give must cancel active draft: {effects:?}"
        );
        let mut reopened = Issue::new(
            IssueId::of(3),
            repo,
            agents::Harness::ClaudeCode,
            &app.unfiled,
        );
        reopened.listed(Ok(test_listed_remotes("origin", "lorenzolfm/lune")));
        let drafting = reopened.start_draft().unwrap();
        assert_eq!(drafting.words(), "initial words edited");
    }

    fn three_worktree_host() -> Host {
        use luned::api::{self, projects};
        let made_at = Some(prost_types::Timestamp::default());
        let terminal = |id: u32, folder: &str| api::Terminal {
            id: u64::from(id),
            found: Some(api::terminal::Found::Key(api::TerminalKey { id, made_at })),
            folder: folder.to_owned(),
            command: Some("fish".to_owned()),
            ..api::Terminal::default()
        };
        let worktree =
            |id: u64, name: &str, folder: &str, terminals: Vec<api::Terminal>| api::Worktree {
                id,
                name: name.to_owned(),
                folder: folder.to_owned(),
                seen: Some(api::worktree::Seen::Unread(())),
                terminals,
                tabs: Vec::new(),
                ..api::Worktree::default()
            };
        let project = api::Project {
            id: 1,
            name: "lune".to_owned(),
            dir: "/w/lune".to_owned(),
            missing: false,
            holds: Some(api::project::Holds::Clone(api::project::Clone {
                worktrees: vec![
                    worktree(
                        100,
                        "main",
                        "/w/lune/main",
                        vec![terminal(1, "/w/lune/main")],
                    ),
                    worktree(
                        200,
                        "feat",
                        "/w/lune/feat",
                        vec![terminal(2, "/w/lune/feat"), terminal(3, "/w/lune/feat")],
                    ),
                    worktree(300, "empty", "/w/lune/empty", Vec::new()),
                ],
                listing: None,
            })),
        };
        Host {
            projects: Some(api::Projects {
                held: Some(projects::Held::Kept(projects::Kept {
                    projects: vec![project],
                    version: None,
                })),
            }),
            ..Host::default()
        }
    }

    fn sidebar_row_y(app: &mut App, now: Moment, needle: &str) -> u16 {
        let buffer = painted_buffer(app, 120, 24, now);
        let sidebar = app.layout().sidebar;
        (sidebar.y..sidebar.bottom())
            .find(|&y| {
                let row: String = (sidebar.x..sidebar.right())
                    .map(|x| buffer[(x, y)].symbol())
                    .collect();
                row.contains(needle)
            })
            .unwrap_or_else(|| panic!("row containing {needle:?} not drawn in sidebar"))
    }

    #[test]
    fn sidebar_click_shows_row_and_keeps_focus_in_sidebar_normal() {
        let (mut terminal, _written) = test_terminal(120, 24);
        let (mut app, _inbox, _state) = test_app(120, 24);
        let now = Moment::now();
        app.handle_at(Event::Daemon(Ok(three_worktree_host())), now);
        let main_worktree = WorktreeId::of(100).unwrap();
        let feat_worktree = WorktreeId::of(200).unwrap();
        let empty_worktree = WorktreeId::of(300).unwrap();
        app.go_worktree(&Machine::Local, main_worktree, None, now.system);
        let main_shown = app.viewed().unwrap().number();
        app.handle_at(
            Event::Shown(
                main_shown,
                luned::Heard::Laid {
                    laid: terminal_laid_for(100, &[(1, 1)], 1),
                    heard: luned::Echoed::Unnumbered,
                },
            ),
            now,
        );
        app.give(SplitSide::Session(ViewMode::Insert), None, now.system);
        app.give(SplitSide::Sidebar(SidebarSide::Pinned), None, now.system);
        assert_eq!(app.pane.side(), SplitSide::Sidebar(SidebarSide::Pinned));
        assert_eq!(app.mode(), statusbar::Mode::Normal);

        press_key(
            &mut app,
            &mut terminal,
            KeyCode::Char('s'),
            KeyModifiers::NONE,
            now,
        );
        let feat_view_2 = flash::TargetId::View(Machine::Local, ViewId::of(2).unwrap());
        let Some(flash::Badge::One(view_2_key)) =
            app.sidebar.flash().unwrap().label_of(&feat_view_2)
        else {
            panic!("feat first view gets a single-letter label");
        };
        press_key(
            &mut app,
            &mut terminal,
            KeyCode::Char(view_2_key.as_char()),
            KeyModifiers::NONE,
            now,
        );
        assert_eq!(
            app.viewed().map(Viewed::worktree),
            Some(feat_worktree),
            "plain flash label on feat view row shows feat on the right"
        );
        assert_eq!(
            app.pane.side(),
            SplitSide::Sidebar(SidebarSide::Pinned),
            "plain flash label on view row keeps focus in the sidebar"
        );
        assert_eq!(app.mode(), statusbar::Mode::Normal);
        let lit_after_first_view_flash = app.sidebar.lit_place().cloned();
        assert!(
            matches!(
                lit_after_first_view_flash,
                Some(Place::View(ref view)) if view.view() == ViewKey::terminal(2)
            ),
            "sidebar highlight stays on feat's first view row: {lit_after_first_view_flash:?}"
        );

        let feat_shown = app.viewed().unwrap().number();
        app.handle_at(
            Event::Shown(
                feat_shown,
                luned::Heard::Laid {
                    laid: terminal_laid_for(200, &[(2, 2), (3, 3)], 2),
                    heard: luned::Echoed::Unnumbered,
                },
            ),
            now,
        );
        assert_eq!(app.pane.side(), SplitSide::Sidebar(SidebarSide::Pinned));
        assert_eq!(app.mode(), statusbar::Mode::Normal);
        assert_eq!(app.sidebar.lit_place().cloned(), lit_after_first_view_flash);

        press_key(
            &mut app,
            &mut terminal,
            KeyCode::Char('s'),
            KeyModifiers::NONE,
            now,
        );
        let empty_target = flash::TargetId::Worktree(Machine::Local, empty_worktree);
        let Some(flash::Badge::One(empty_key)) =
            app.sidebar.flash().unwrap().label_of(&empty_target)
        else {
            panic!("empty worktree row gets a single-letter label");
        };
        press_key(
            &mut app,
            &mut terminal,
            KeyCode::Char(empty_key.as_char()),
            KeyModifiers::NONE,
            now,
        );
        assert_eq!(
            app.viewed().map(Viewed::worktree),
            Some(empty_worktree),
            "plain flash label on empty worktree row shows empty on the right"
        );
        assert_eq!(app.pane.side(), SplitSide::Sidebar(SidebarSide::Pinned));
        assert_eq!(app.mode(), statusbar::Mode::Normal);
        assert!(
            matches!(
                app.sidebar.lit_place(),
                Some(Place::Worktree(worktree)) if worktree.worktree == empty_worktree
            ),
            "sidebar highlight stays on the worktree row: {:?}",
            app.sidebar.lit_place()
        );

        app.go_worktree(&Machine::Local, main_worktree, None, now.system);
        let main_shown = app.viewed().unwrap().number();
        app.handle_at(
            Event::Shown(
                main_shown,
                luned::Heard::Laid {
                    laid: terminal_laid_for(100, &[(1, 1)], 1),
                    heard: luned::Echoed::Unnumbered,
                },
            ),
            now,
        );
        app.give(SplitSide::Session(ViewMode::Insert), None, now.system);
        assert_eq!(app.mode(), statusbar::Mode::Insert);

        let feat_y = sidebar_row_y(&mut app, now, "feat");
        let click_x = app.layout().sidebar.x + 8;
        let view_3_y = feat_y + 2;
        app.handle_at(
            Event::Input(Input::Mouse(MouseEvent {
                kind: MouseEventKind::Down(MouseButton::Left),
                column: click_x,
                row: view_3_y,
                modifiers: KeyModifiers::NONE,
            })),
            now,
        );
        app.handle_at(
            Event::Input(Input::Mouse(MouseEvent {
                kind: MouseEventKind::Up(MouseButton::Left),
                column: click_x,
                row: view_3_y,
                modifiers: KeyModifiers::NONE,
            })),
            now,
        );
        assert_eq!(
            app.viewed().map(Viewed::worktree),
            Some(feat_worktree),
            "clicking feat view row shows feat on the right"
        );
        assert_eq!(
            app.pane.side(),
            SplitSide::Sidebar(SidebarSide::Pinned),
            "clicking a sidebar view row from Insert moves focus to sidebar in Normal"
        );
        assert_eq!(app.mode(), statusbar::Mode::Normal);
        assert!(
            matches!(
                app.sidebar.lit_place(),
                Some(Place::View(view)) if view.view() == ViewKey::terminal(3)
            ),
            "clicking a view row lights the clicked view row: {:?}",
            app.sidebar.lit_place()
        );

        app.give(SplitSide::Session(ViewMode::Insert), None, now.system);
        let empty_y = sidebar_row_y(&mut app, now, "empty");
        app.handle_at(
            Event::Input(Input::Mouse(MouseEvent {
                kind: MouseEventKind::Down(MouseButton::Left),
                column: click_x,
                row: empty_y,
                modifiers: KeyModifiers::NONE,
            })),
            now,
        );
        app.handle_at(
            Event::Input(Input::Mouse(MouseEvent {
                kind: MouseEventKind::Up(MouseButton::Left),
                column: click_x,
                row: empty_y,
                modifiers: KeyModifiers::NONE,
            })),
            now,
        );
        assert_eq!(app.viewed().map(Viewed::worktree), Some(empty_worktree));
        assert_eq!(app.pane.side(), SplitSide::Sidebar(SidebarSide::Pinned));
        assert_eq!(app.mode(), statusbar::Mode::Normal);
        assert!(
            matches!(
                app.sidebar.lit_place(),
                Some(Place::Worktree(worktree)) if worktree.worktree == empty_worktree
            ),
            "clicking a worktree row lights the clicked worktree row: {:?}",
            app.sidebar.lit_place()
        );
    }

    #[test]
    fn sidebar_enter_i_and_a_show_row_and_enter_insert_or_locked() {
        let (mut terminal, _written) = test_terminal(120, 24);
        let (mut app, _inbox, _state) = test_app(120, 24);
        let now = Moment::now();
        app.handle_at(Event::Daemon(Ok(three_worktree_host())), now);
        let main_worktree = WorktreeId::of(100).unwrap();
        let feat_worktree = WorktreeId::of(200).unwrap();

        for enter_key in [KeyCode::Enter, KeyCode::Char('i'), KeyCode::Char('a')] {
            app.go_worktree(&Machine::Local, main_worktree, None, now.system);
            let shown = app.viewed().unwrap().number();
            app.handle_at(
                Event::Shown(
                    shown,
                    luned::Heard::Laid {
                        laid: terminal_laid_for(100, &[(1, 1)], 1),
                        heard: luned::Echoed::Unnumbered,
                    },
                ),
                now,
            );
            app.give(SplitSide::Session(ViewMode::Insert), None, now.system);
            app.give(SplitSide::Sidebar(SidebarSide::Pinned), None, now.system);
            press_key(
                &mut app,
                &mut terminal,
                KeyCode::Char('j'),
                KeyModifiers::NONE,
                now,
            );
            press_key(&mut app, &mut terminal, enter_key, KeyModifiers::NONE, now);
            assert_eq!(
                app.viewed().map(Viewed::worktree),
                Some(feat_worktree),
                "{enter_key:?} on feat row shows feat on the right"
            );
            assert_eq!(
                app.pane.side(),
                SplitSide::Session(ViewMode::Insert),
                "{enter_key:?} moves focus into the view"
            );
            assert_eq!(app.mode(), statusbar::Mode::Insert);
        }

        app.give(SplitSide::Sidebar(SidebarSide::Pinned), None, now.system);
        press_key(
            &mut app,
            &mut terminal,
            KeyCode::Char('s'),
            KeyModifiers::NONE,
            now,
        );
        let main_view = flash::TargetId::View(Machine::Local, ViewId::of(1).unwrap());
        let Some(flash::Badge::One(main_key)) = app.sidebar.flash().unwrap().label_of(&main_view)
        else {
            panic!("unlocked view row gets a single-letter label");
        };
        press_key(
            &mut app,
            &mut terminal,
            KeyCode::Char(main_key.as_char().to_ascii_uppercase()),
            KeyModifiers::SHIFT,
            now,
        );
        assert_eq!(app.viewed().map(Viewed::worktree), Some(main_worktree));
        assert_eq!(
            app.pane.side(),
            SplitSide::Session(ViewMode::Insert),
            "Shift flash label on unlocked view row enters Insert from open sidebar"
        );
        assert_eq!(app.mode(), statusbar::Mode::Insert);

        app.go_worktree(&Machine::Local, feat_worktree, None, now.system);
        let feat_shown = app.viewed().unwrap().number();
        app.handle_at(
            Event::Shown(
                feat_shown,
                luned::Heard::Laid {
                    laid: terminal_laid_for(200, &[(2, 2), (3, 3)], 2),
                    heard: luned::Echoed::Unnumbered,
                },
            ),
            now,
        );
        press_key(&mut app, &mut terminal, LOCK.0, LOCK.1, now);
        assert_eq!(app.mode(), statusbar::Mode::Locked);

        for enter_key in [KeyCode::Enter, KeyCode::Char('i'), KeyCode::Char('a')] {
            app.give(SplitSide::Sidebar(SidebarSide::Pinned), None, now.system);
            assert_eq!(app.mode(), statusbar::Mode::Normal);
            press_key(&mut app, &mut terminal, enter_key, KeyModifiers::NONE, now);
            assert_eq!(
                app.pane.side(),
                SplitSide::Session(ViewMode::Insert),
                "{enter_key:?} on locked view row focuses the view"
            );
            assert_eq!(
                app.mode(),
                statusbar::Mode::Locked,
                "{enter_key:?} on a locked view row enters Locked"
            );
        }

        app.give(SplitSide::Sidebar(SidebarSide::Pinned), None, now.system);
        press_key(
            &mut app,
            &mut terminal,
            KeyCode::Char('s'),
            KeyModifiers::NONE,
            now,
        );
        let locked_view = flash::TargetId::View(Machine::Local, ViewId::of(2).unwrap());
        let Some(flash::Badge::One(locked_key)) =
            app.sidebar.flash().unwrap().label_of(&locked_view)
        else {
            panic!("locked view gets a single-letter label");
        };
        press_key(
            &mut app,
            &mut terminal,
            KeyCode::Char(locked_key.as_char().to_ascii_uppercase()),
            KeyModifiers::SHIFT,
            now,
        );
        assert_eq!(
            app.pane.side(),
            SplitSide::Session(ViewMode::Insert),
            "Shift flash label on locked view row focuses the view"
        );
        assert_eq!(
            app.mode(),
            statusbar::Mode::Locked,
            "Shift flash label on locked view row enters Locked"
        );

        app.give(SplitSide::Sidebar(SidebarSide::Pinned), None, now.system);
        let right = app.layout().views;
        app.handle_at(
            Event::Input(Input::Mouse(MouseEvent {
                kind: MouseEventKind::Down(MouseButton::Left),
                column: right.x + 2,
                row: right.y + 2,
                modifiers: KeyModifiers::NONE,
            })),
            now,
        );
        assert_eq!(
            app.mode(),
            statusbar::Mode::Locked,
            "clicking the locked terminal itself still enters Locked"
        );
    }

    #[test]
    fn clicking_unfolded_worktree_row_lights_its_focused_view_once_laid() {
        let (mut terminal, _written) = test_terminal(120, 24);
        let (mut app, _inbox, _state) = test_app(120, 24);
        let now = Moment::now();
        app.handle_at(Event::Daemon(Ok(three_worktree_host())), now);
        let main_worktree = WorktreeId::of(100).unwrap();
        let feat_worktree = WorktreeId::of(200).unwrap();
        app.go_worktree(&Machine::Local, main_worktree, None, now.system);
        let shown = app.viewed().unwrap().number();
        app.handle_at(
            Event::Shown(
                shown,
                luned::Heard::Laid {
                    laid: terminal_laid_for(100, &[(1, 1)], 1),
                    heard: luned::Echoed::Unnumbered,
                },
            ),
            now,
        );
        app.give(SplitSide::Session(ViewMode::Insert), None, now.system);

        let feat_y = sidebar_row_y(&mut app, now, "feat");
        let click_x = app.layout().sidebar.x + 8;
        app.handle_at(
            Event::Input(Input::Mouse(MouseEvent {
                kind: MouseEventKind::Down(MouseButton::Left),
                column: click_x,
                row: feat_y,
                modifiers: KeyModifiers::NONE,
            })),
            now,
        );
        app.handle_at(
            Event::Input(Input::Mouse(MouseEvent {
                kind: MouseEventKind::Up(MouseButton::Left),
                column: click_x,
                row: feat_y,
                modifiers: KeyModifiers::NONE,
            })),
            now,
        );
        assert_eq!(app.viewed().map(Viewed::worktree), Some(feat_worktree));
        assert_eq!(app.pane.side(), SplitSide::Sidebar(SidebarSide::Pinned));
        assert_eq!(app.mode(), statusbar::Mode::Normal);

        let feat_shown = app.viewed().unwrap().number();
        app.handle_at(
            Event::Shown(
                feat_shown,
                luned::Heard::Laid {
                    laid: terminal_laid_for(200, &[(2, 2), (3, 3)], 3),
                    heard: luned::Echoed::Unnumbered,
                },
            ),
            now,
        );
        assert_eq!(app.pane.side(), SplitSide::Sidebar(SidebarSide::Pinned));
        assert!(
            matches!(
                app.sidebar.lit_place(),
                Some(Place::View(view)) if view.view() == ViewKey::terminal(3)
            ),
            "sidebar lights the worktree's focused view once laid: {:?}",
            app.sidebar.lit_place()
        );

        press_key(
            &mut app,
            &mut terminal,
            KeyCode::Char('i'),
            KeyModifiers::NONE,
            now,
        );
        assert_eq!(app.pane.side(), SplitSide::Session(ViewMode::Insert));
        assert_eq!(
            app.viewed().and_then(Viewed::focused),
            Some(ViewId::of(3).unwrap())
        );
    }

    #[test]
    fn asked_show_failure_keeps_sidebar_normal_without_lighting_failed_place() {
        let (mut app, _inbox, _state) = test_app(120, 24);
        let now = Moment::now();
        app.handle_at(Event::Daemon(Ok(three_worktree_host())), now);
        let main_worktree = WorktreeId::of(100).unwrap();
        app.go_worktree(&Machine::Local, main_worktree, None, now.system);
        let shown = app.viewed().unwrap().number();
        app.handle_at(
            Event::Shown(
                shown,
                luned::Heard::Laid {
                    laid: terminal_laid_for(100, &[(1, 1)], 1),
                    heard: luned::Echoed::Unnumbered,
                },
            ),
            now,
        );
        app.give(SplitSide::Session(ViewMode::Insert), None, now.system);
        let empty_y = sidebar_row_y(&mut app, now, "empty");
        let click_x = app.layout().sidebar.x + 8;

        app.projected = Projected::default();

        app.handle_at(
            Event::Input(Input::Mouse(MouseEvent {
                kind: MouseEventKind::Down(MouseButton::Left),
                column: click_x,
                row: empty_y,
                modifiers: KeyModifiers::NONE,
            })),
            now,
        );
        app.handle_at(
            Event::Input(Input::Mouse(MouseEvent {
                kind: MouseEventKind::Up(MouseButton::Left),
                column: click_x,
                row: empty_y,
                modifiers: KeyModifiers::NONE,
            })),
            now,
        );

        assert_eq!(app.viewed().map(Viewed::worktree), Some(main_worktree));
        assert_eq!(app.pane.side(), SplitSide::Sidebar(SidebarSide::Pinned));
        assert_eq!(app.mode(), statusbar::Mode::Normal);
        assert!(
            matches!(
                app.sidebar.lit_place(),
                Some(Place::View(view)) if view.view() == ViewKey::terminal(1)
            ),
            "failed Asked::Show from Insert does not light the failed row: {:?}",
            app.sidebar.lit_place()
        );

        app.handle_at(
            Event::Input(Input::Mouse(MouseEvent {
                kind: MouseEventKind::Down(MouseButton::Left),
                column: click_x,
                row: empty_y,
                modifiers: KeyModifiers::NONE,
            })),
            now,
        );
        app.handle_at(
            Event::Input(Input::Mouse(MouseEvent {
                kind: MouseEventKind::Up(MouseButton::Left),
                column: click_x,
                row: empty_y,
                modifiers: KeyModifiers::NONE,
            })),
            now,
        );

        assert_eq!(app.viewed().map(Viewed::worktree), Some(main_worktree));
        assert_eq!(app.pane.side(), SplitSide::Sidebar(SidebarSide::Pinned));
        assert_eq!(app.mode(), statusbar::Mode::Normal);
        assert!(
            matches!(
                app.sidebar.lit_place(),
                Some(Place::View(view)) if view.view() == ViewKey::terminal(1)
            ),
            "failed Asked::Show from sidebar Normal does not light the failed row: {:?}",
            app.sidebar.lit_place()
        );
    }

    #[test]
    fn asked_go_failure_stays_in_sidebar_normal_instead_of_entering_insert_on_previous_view() {
        let (mut terminal, _written) = test_terminal(120, 24);
        let (mut app, _inbox, _state) = test_app(120, 24);
        let now = Moment::now();
        app.handle_at(Event::Daemon(Ok(three_worktree_host())), now);
        let main_worktree = WorktreeId::of(100).unwrap();
        app.go_worktree(&Machine::Local, main_worktree, None, now.system);
        let shown = app.viewed().unwrap().number();
        app.handle_at(
            Event::Shown(
                shown,
                luned::Heard::Laid {
                    laid: terminal_laid_for(100, &[(1, 1)], 1),
                    heard: luned::Echoed::Unnumbered,
                },
            ),
            now,
        );
        app.give(SplitSide::Sidebar(SidebarSide::Pinned), None, now.system);
        press_key(
            &mut app,
            &mut terminal,
            KeyCode::Char('j'),
            KeyModifiers::NONE,
            now,
        );
        app.projected = Projected::default();

        for key in [KeyCode::Enter, KeyCode::Char('i'), KeyCode::Char('a')] {
            press_key(&mut app, &mut terminal, key, KeyModifiers::NONE, now);
            assert_eq!(app.viewed().map(Viewed::worktree), Some(main_worktree));
            assert_eq!(
                app.pane.side(),
                SplitSide::Sidebar(SidebarSide::Pinned),
                "failed {key:?} keeps focus in sidebar"
            );
            assert_eq!(
                app.mode(),
                statusbar::Mode::Normal,
                "failed {key:?} does not enter Insert on the previous terminal"
            );
        }
    }

    #[test]
    fn sidebar_click_keeps_making_row_in_sidebar_while_enter_takes_right() {
        let (mut terminal, _written) = test_terminal(120, 24);
        let (mut app, _inbox, _state) = test_app(120, 24);
        let now = Moment::now();
        app.handle_at(Event::Daemon(Ok(three_worktree_host())), now);
        let main_worktree = WorktreeId::of(100).unwrap();
        app.go_worktree(&Machine::Local, main_worktree, None, now.system);
        let shown = app.viewed().unwrap().number();
        app.handle_at(
            Event::Shown(
                shown,
                luned::Heard::Laid {
                    laid: terminal_laid_for(100, &[(1, 1)], 1),
                    heard: luned::Echoed::Unnumbered,
                },
            ),
            now,
        );
        app.give(SplitSide::Sidebar(SidebarSide::Pinned), None, now.system);

        let menu = start_test_pull(
            &mut app,
            "https://github.com/lorenzolfm/lune/pull/5",
            menu::Pull::Worktree,
            Origin::Sidebar,
            now,
        );
        assert_eq!(app.pane.right().and_then(Right::making), Some(menu));

        app.go_worktree(&Machine::Local, main_worktree, None, now.system);
        app.give(SplitSide::Sidebar(SidebarSide::Pinned), None, now.system);

        let making_y = sidebar_row_y(&mut app, now, "!5");
        let click_x = app.layout().sidebar.x + 8;
        app.handle_at(
            Event::Input(Input::Mouse(MouseEvent {
                kind: MouseEventKind::Down(MouseButton::Left),
                column: click_x,
                row: making_y,
                modifiers: KeyModifiers::NONE,
            })),
            now,
        );
        app.handle_at(
            Event::Input(Input::Mouse(MouseEvent {
                kind: MouseEventKind::Up(MouseButton::Left),
                column: click_x,
                row: making_y,
                modifiers: KeyModifiers::NONE,
            })),
            now,
        );
        assert_eq!(app.pane.right().and_then(Right::making), Some(menu));
        assert_eq!(app.pane.side(), SplitSide::Sidebar(SidebarSide::Pinned));
        assert_eq!(app.mode(), statusbar::Mode::Normal);

        app.go_worktree(&Machine::Local, main_worktree, None, now.system);
        app.give(SplitSide::Sidebar(SidebarSide::Pinned), None, now.system);
        press_key(
            &mut app,
            &mut terminal,
            KeyCode::Char('G'),
            KeyModifiers::NONE,
            now,
        );
        press_key(
            &mut app,
            &mut terminal,
            KeyCode::Char('i'),
            KeyModifiers::NONE,
            now,
        );
        assert_eq!(app.viewed().map(Viewed::worktree), Some(main_worktree));
        assert_eq!(app.pane.side(), SplitSide::Sidebar(SidebarSide::Pinned));

        press_key(
            &mut app,
            &mut terminal,
            KeyCode::Enter,
            KeyModifiers::NONE,
            now,
        );
        assert_eq!(app.pane.right().and_then(Right::making), Some(menu));
        assert_eq!(app.pane.side(), SplitSide::Session(ViewMode::Normal));
        assert_eq!(app.mode(), statusbar::Mode::Normal);
    }

    #[test]
    fn search_click_on_folded_seated_rows_unfolds_and_lights_while_enter_goes_to_insert() {
        use luned::api::{self, projects};
        let made_at = Some(prost_types::Timestamp::default());
        let terminal_row = |id: u32, folder: &str, command: &str| api::Terminal {
            id: u64::from(id),
            found: Some(api::terminal::Found::Key(api::TerminalKey { id, made_at })),
            folder: folder.to_owned(),
            command: Some(command.to_owned()),
            ..api::Terminal::default()
        };
        let worktree_row =
            |id: u64, name: &str, folder: &str, terminals: Vec<api::Terminal>| api::Worktree {
                id,
                name: name.to_owned(),
                folder: folder.to_owned(),
                seen: Some(api::worktree::Seen::Unread(())),
                terminals,
                tabs: Vec::new(),
                ..api::Worktree::default()
            };
        let host = Host {
            projects: Some(api::Projects {
                held: Some(projects::Held::Kept(projects::Kept {
                    projects: vec![
                        api::Project {
                            id: 1,
                            name: "lune".to_owned(),
                            dir: "/w/lune".to_owned(),
                            missing: false,
                            holds: Some(api::project::Holds::Clone(api::project::Clone {
                                worktrees: vec![
                                    worktree_row(
                                        100,
                                        "main",
                                        "/w/lune/main",
                                        vec![terminal_row(1, "/w/lune/main", "fish")],
                                    ),
                                    worktree_row(
                                        200,
                                        "feat",
                                        "/w/lune/feat",
                                        vec![
                                            terminal_row(2, "/w/lune/feat", "alpha"),
                                            terminal_row(3, "/w/lune/feat", "beta"),
                                        ],
                                    ),
                                ],
                                listing: None,
                            })),
                        },
                        api::Project {
                            id: 2,
                            name: "other".to_owned(),
                            dir: "/w/other".to_owned(),
                            missing: false,
                            holds: Some(api::project::Holds::Clone(api::project::Clone {
                                worktrees: vec![worktree_row(
                                    400,
                                    "feat-exact",
                                    "/w/other/feat-exact",
                                    vec![terminal_row(4, "/w/other/feat-exact", "zsh")],
                                )],
                                listing: None,
                            })),
                        },
                    ],
                    version: None,
                })),
            }),
            ..Host::default()
        };

        let (mut terminal, _written) = test_terminal(120, 24);
        let (mut app, _inbox, _state) = test_app(120, 24);
        let now = Moment::now();
        app.handle_at(Event::Daemon(Ok(host)), now);

        let main_worktree = WorktreeId::of(100).unwrap();
        let feat_worktree = WorktreeId::of(200).unwrap();

        app.go_worktree(&Machine::Local, feat_worktree, None, now.system);
        let feat_shown = app.viewed().unwrap().number();
        app.handle_at(
            Event::Shown(
                feat_shown,
                luned::Heard::Laid {
                    laid: terminal_laid_for(200, &[(2, 2), (3, 3)], 2),
                    heard: luned::Echoed::Unnumbered,
                },
            ),
            now,
        );
        app.give(SplitSide::Sidebar(SidebarSide::Pinned), None, now.system);
        press_key(
            &mut app,
            &mut terminal,
            KeyCode::Char('h'),
            KeyModifiers::NONE,
            now,
        );
        for key in [
            KeyCode::Char('/'),
            KeyCode::Char('b'),
            KeyCode::Char('e'),
            KeyCode::Char('t'),
            KeyCode::Char('a'),
            KeyCode::Enter,
        ] {
            press_key(&mut app, &mut terminal, key, KeyModifiers::NONE, now);
        }
        assert_eq!(
            app.pane.side(),
            SplitSide::Session(ViewMode::Insert),
            "Enter on beta in search moves focus into the view in Insert"
        );
        assert_eq!(app.mode(), statusbar::Mode::Insert);
        app.handle_at(
            Event::Shown(
                feat_shown,
                luned::Heard::Laid {
                    laid: terminal_laid_for(200, &[(2, 2), (3, 3)], 3),
                    heard: luned::Echoed::Unnumbered,
                },
            ),
            now,
        );
        assert_eq!(
            app.viewed().and_then(Viewed::focused),
            Some(ViewId::of(3).unwrap())
        );

        app.go_worktree(&Machine::Local, main_worktree, None, now.system);
        let main_shown = app.viewed().unwrap().number();
        app.handle_at(
            Event::Shown(
                main_shown,
                luned::Heard::Laid {
                    laid: terminal_laid_for(100, &[(1, 1)], 1),
                    heard: luned::Echoed::Unnumbered,
                },
            ),
            now,
        );
        app.give(SplitSide::Sidebar(SidebarSide::Pinned), None, now.system);
        press_key(
            &mut app,
            &mut terminal,
            KeyCode::Char('k'),
            KeyModifiers::NONE,
            now,
        );
        press_key(
            &mut app,
            &mut terminal,
            KeyCode::Char('h'),
            KeyModifiers::NONE,
            now,
        );
        for key in [
            KeyCode::Char('/'),
            KeyCode::Char('f'),
            KeyCode::Char('e'),
            KeyCode::Char('a'),
            KeyCode::Char('t'),
        ] {
            press_key(&mut app, &mut terminal, key, KeyModifiers::NONE, now);
        }
        press_key(
            &mut app,
            &mut terminal,
            KeyCode::End,
            KeyModifiers::NONE,
            now,
        );
        assert!(
            matches!(
                app.sidebar.lit_place(),
                Some(Place::View(view)) if view.view() == ViewKey::terminal(4)
            ),
            "search highlight sits on other before clicking lune/feat: {:?}",
            app.sidebar.lit_place()
        );
        let feat_y = sidebar_row_y(&mut app, now, "feat");
        let click_x = app.layout().sidebar.x + 8;
        app.handle_at(
            Event::Input(Input::Mouse(MouseEvent {
                kind: MouseEventKind::Down(MouseButton::Left),
                column: click_x,
                row: feat_y,
                modifiers: KeyModifiers::NONE,
            })),
            now,
        );
        app.handle_at(
            Event::Input(Input::Mouse(MouseEvent {
                kind: MouseEventKind::Up(MouseButton::Left),
                column: click_x,
                row: feat_y,
                modifiers: KeyModifiers::NONE,
            })),
            now,
        );
        assert_eq!(app.viewed().map(Viewed::worktree), Some(feat_worktree));
        assert_eq!(app.pane.side(), SplitSide::Sidebar(SidebarSide::Pinned));
        assert_eq!(app.mode(), statusbar::Mode::Normal);
        assert!(
            matches!(
                app.sidebar.lit_place(),
                Some(Place::View(view)) if view.worktree().worktree == feat_worktree
            ),
            "clicking feat under folded seated project unfolds it and lights inside feat: {:?}",
            app.sidebar.lit_place()
        );
    }

    #[test]
    fn ack_overlay_handles_moved_head_posts_utack_and_yanks_posted_link() {
        let mut app = App::new(100, 24);
        let now = Moment::now();
        let page = PullPage::parse("https://github.com/owner/repo/pull/42").unwrap();
        let dir = Dir::parse("/tmp/worktree").unwrap();
        let local =
            lune_domain::flows::GitOid::parse("aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa").unwrap();
        let remote =
            lune_domain::flows::GitOid::parse("bbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbb").unwrap();

        app.open_ack(Machine::Local, page.clone(), dir, now.system);
        let effects = app.take_effects();
        assert!(
            matches!(effects.as_slice(), [Effect::InspectAck(_)]),
            "opening ACK overlay queues InspectAck: {effects:?}"
        );
        let ack_id = match &app.over {
            Some(Over::Ack(ack)) => ack.number(),
            other => panic!("expected Over::Ack, got {other:?}"),
        };

        let moved = luned::ack::MovedHead::compare(remote.clone(), local).unwrap_err();
        app.apply_at(
            Event::AckInspected {
                number: ack_id,
                inspected: Ok(CheckedWorktree::Moved(moved)),
                prefill: None,
            },
            now,
        );
        let buffer = painted_buffer(&mut app, 100, 24, now);
        let screen: String = (0..24)
            .map(|y| {
                (0..100)
                    .map(|x| buffer[(x, y)].symbol())
                    .collect::<String>()
            })
            .collect::<Vec<_>>()
            .join("\n");
        assert!(
            screen.contains("You reviewed one commit and would ACK another"),
            "{screen}"
        );

        let press = |code: KeyCode| Input::Key(KeyEvent::new(code, KeyModifiers::NONE));
        assert!(app.input(press(KeyCode::Char('y')), now));
        assert!(app.input(press(KeyCode::Tab), now));
        for ch in "lgtm".chars() {
            assert!(app.input(press(KeyCode::Char(ch)), now));
        }
        assert!(app.input(press(KeyCode::Enter), now));

        let effects = app.take_effects();
        match effects.as_slice() {
            [Effect::PostAck(submitting)] => {
                assert_eq!(submitting.kind(), AckKind::UtAck);
                assert_eq!(
                    submitting.body(),
                    "lgtm\n\nutACK bbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbb"
                );
            }
            other => panic!("expected PostAck effect, got {other:?}"),
        }

        let review_url = "https://github.com/owner/repo/pull/42#pullrequestreview-999";
        app.apply_at(
            Event::AckPosted {
                number: ack_id,
                page: page.clone(),
                kind: AckKind::UtAck,
                posted: Ok(ReviewLink::parse_for_pull(review_url, &page).unwrap()),
            },
            now,
        );
        assert!(app.input(press(KeyCode::Char('y')), now));
        match app.clip_pending.take() {
            Some(Clip::Excerpt(excerpt)) => assert_eq!(&*excerpt, review_url),
            other => panic!("expected yanked review link, got {other:?}"),
        }
    }

    #[test]
    fn ack_overlay_refuses_second_open_while_post_is_in_flight() {
        let mut app = App::new(100, 24);
        let now = Moment::now();
        let page = PullPage::parse("https://github.com/owner/repo/pull/42").unwrap();
        let dir = Dir::parse("/tmp/worktree").unwrap();
        let sha =
            lune_domain::flows::GitOid::parse("aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa").unwrap();

        app.open_ack(Machine::Local, page.clone(), dir.clone(), now.system);
        let _ = app.take_effects();
        let ack_id = match &app.over {
            Some(Over::Ack(ack)) => ack.number(),
            other => panic!("expected Over::Ack, got {other:?}"),
        };
        app.apply_at(
            Event::AckInspected {
                number: ack_id,
                inspected: Ok(CheckedWorktree::Matched(sha)),
                prefill: None,
            },
            now,
        );
        let press = |code: KeyCode| Input::Key(KeyEvent::new(code, KeyModifiers::NONE));
        assert!(app.input(press(KeyCode::Enter), now));
        assert!(matches!(
            app.take_effects().as_slice(),
            [Effect::PostAck(_)]
        ));

        assert!(app.input(press(KeyCode::Esc), now));
        assert!(app.over.is_none());

        app.open_ack(Machine::Local, page.clone(), dir.clone(), now.system);
        assert!(app.over.is_none());
        assert!(app.take_effects().is_empty());

        let review_url = "https://github.com/owner/repo/pull/42#pullrequestreview-999";
        app.apply_at(
            Event::AckPosted {
                number: ack_id,
                page: page.clone(),
                kind: AckKind::Ack,
                posted: Ok(ReviewLink::parse_for_pull(review_url, &page).unwrap()),
            },
            now,
        );

        app.open_ack(Machine::Local, page, dir, now.system);
        assert!(matches!(app.over, Some(Over::Ack(_))));
        assert!(matches!(
            app.take_effects().as_slice(),
            [Effect::InspectAck(_)]
        ));
    }

    fn drain_review_effects(app: &mut App, now: Moment) {
        loop {
            let effects = app.take_effects();
            let mut ran = false;
            for effect in effects {
                match effect {
                    Effect::SyncReviewFindings {
                        generation,
                        target,
                        state_dir,
                        force,
                    } => {
                        ran = true;
                        let (review, findings) = run_review_findings_sync(&state_dir, &target);
                        app.handle_at(
                            Event::ReviewFindingsSynced {
                                generation,
                                target: Box::new(target),
                                force,
                                review: review.map(Box::new),
                                findings: findings.map(Box::new),
                            },
                            now,
                        );
                    }
                    Effect::ListPastReviews { token, state_dir } => {
                        ran = true;
                        let listed = luned::flows::review_store::list_reviews(&state_dir);
                        app.handle_at(Event::PastReviewsListed { token, listed }, now);
                    }
                    Effect::MutateReview { id, mutation } => {
                        ran = true;
                        let dir = mutation.dir.clone();
                        let result = crate::review_findings::execute_review_mutation(&mutation);
                        app.handle_at(Event::ReviewMutated { id, dir, result }, now);
                    }
                    _ => {}
                }
            }
            if !ran {
                break;
            }
        }
    }

    #[test]
    fn pr_review_view_loads_findings_saves_edits_and_surfaces_invalid_json() {
        let (mut terminal, written) = test_terminal(120, 30);
        let (mut app, _inbox, state) = test_app(120, 30);
        let now = Moment::now();

        let head_sha = "0123456789abcdef0123456789abcdef01234567";
        let pr_url = "https://github.com/lorenzolfm/lune/pull/42";
        let review_dir = state
            .path()
            .join("reviews/lorenzolfm/lune/42")
            .join(head_sha);
        std::fs::create_dir_all(&review_dir).unwrap();
        std::fs::write(
            review_dir.join("findings.md"),
            "# Review Findings\n\nFixes retry shift overflow.\n\n## Comments\n- f1\n",
        )
        .unwrap();
        std::fs::write(
            review_dir.join("review.json"),
            format!(
                r#"{{
  "head_sha": "{head_sha}",
  "summary": "Fixes retry shift overflow.",
  "findings": [
    {{
      "id": "f1",
      "tag": "comment",
      "skill": "thermo-nuclear",
      "path": "src/lib.rs",
      "line": 2,
      "side": "RIGHT",
      "summary": "Magic value",
      "body": "initial comment draft"
    }}
  ]
}}"#
            ),
        )
        .unwrap();

        let mut host = busy_host(2, "work");
        let pr = lune_protocol::github::PullRequest {
            page: lune_protocol::github::PullPage::parse(pr_url).unwrap(),
            state: lune_protocol::github::State::Open {
                draft: false,
                checks: None,
                mergeability: None,
            },
            stale: false,
        };
        host.pull_requests.push(pr.to_api("/w/lune"));
        app.handle_at(Event::Daemon(Ok(host)), now);

        let worktree = WorktreeId::of(100).unwrap();
        app.go_worktree(&Machine::Local, worktree, None, now.system);
        let viewed_num = app.viewed().unwrap().number();
        let laid = {
            use luned::api::{show_request, show_response};
            luned::Laid::heard(show_response::Laid {
                worktree: worktree.get(),
                size: Some(show_request::Size {
                    columns: 88,
                    rows: 26,
                }),
                views: vec![show_response::View {
                    id: 10,
                    rect: Some(show_response::Rect {
                        column: 0,
                        row: 0,
                        columns: 88,
                        rows: 26,
                    }),
                    found: Some(show_response::view::Found::Review(())),
                    phone_size: None,
                }],
                shown: Some(show_response::laid::Shown::Tiled(10)),
                version: None,
                tabs: Vec::new(),
            })
            .unwrap()
        };
        app.handle_at(
            Event::Shown(
                viewed_num,
                luned::Heard::Laid {
                    laid,
                    heard: luned::Echoed::Unnumbered,
                },
            ),
            now,
        );
        app.give(SplitSide::Session(ViewMode::Normal), None, now.system);

        let patch = "\
diff --git a/src/lib.rs b/src/lib.rs
--- a/src/lib.rs
+++ b/src/lib.rs
@@ -1,3 +1,3 @@
 fn main() {
-    let x = 1;
+    let x = 2;
 }
";
        let diff = lune_protocol::diff::ReadDiff::new(
            lune_protocol::said::Said::new("main".to_owned()).unwrap(),
            lune_protocol::said::Said::new("pr-42".to_owned()).unwrap(),
            patch.as_bytes().to_vec(),
            false,
            Vec::new(),
        )
        .unwrap()
        .with_head_oid(Some(lune_domain::flows::GitOid::parse(head_sha).unwrap()));
        let rev = NonZeroU64::new(1).unwrap();
        app.handle_at(
            Event::DiffLoaded {
                on: Machine::Local,
                worktree,
                revision: rev,
                loaded: Ok(Arc::new(LoadedDiff::of_diff(&diff))),
            },
            now,
        );
        drain_review_effects(&mut app, now);

        let drawn_text = || -> String {
            let bytes: Vec<u8> = written.take().into_iter().flatten().collect();
            String::from_utf8_lossy(&bytes).into_owned()
        };

        app.draw_at(&mut terminal, now).unwrap();
        let screen = drawn_text();
        assert!(
            screen.contains("initial comment draft"),
            "review view shows PR comment draft:\n{screen}"
        );

        assert!(app.context().fits(crate::actions::Action::ReviewFindings));
        app.handle_at(
            Event::Input(Input::Key(KeyEvent::new(
                KeyCode::Char(')'),
                KeyModifiers::SHIFT,
            ))),
            now,
        );
        assert!(
            app.context()
                .fits(crate::actions::Action::ReviewEditFinding)
        );
        assert!(
            app.context()
                .fits(crate::actions::Action::ReviewPickFinding)
        );
        assert!(
            app.context()
                .fits(crate::actions::Action::ReviewActOnFindings)
        );

        app.handle_at(
            Event::Input(Input::Key(KeyEvent::from(KeyCode::Char('i')))),
            now,
        );
        app.handle_at(
            Event::Input(Input::Key(KeyEvent::from(KeyCode::Enter))),
            now,
        );
        app.handle_at(Event::Input(Input::Paste("extra detail".to_owned())), now);
        app.handle_at(
            Event::Input(Input::Key(KeyEvent::new(
                KeyCode::Char('s'),
                KeyModifiers::CONTROL,
            ))),
            now,
        );
        drain_review_effects(&mut app, now);
        let saved = lune_domain::reviews::ReviewReport::parse(
            &std::fs::read_to_string(review_dir.join("review.json")).unwrap(),
        )
        .unwrap();
        assert_eq!(
            saved.findings()[0].body_str(),
            Some("initial comment draft\nextra detail")
        );
        assert!(saved.findings()[0].is_edited());
        let saved_md = std::fs::read_to_string(review_dir.join("findings.md")).unwrap();
        assert!(saved_md.contains("extra detail"));

        assert!(
            app.context()
                .fits(crate::actions::Action::ReviewNextFinding)
        );
        std::fs::write(
            review_dir.join("review.json"),
            format!(r#"{{"head_sha":"{head_sha}","summary":"Fixes retry shift overflow.","findings":[]}}"#),
        )
        .unwrap();
        let page = GitHubPullPage::parse(pr_url).unwrap();
        let review_url = luned::review_post::ReviewLink::parse_for_pull(
            "https://github.com/lorenzolfm/lune/pull/42#pullrequestreview-7",
            &page,
        )
        .unwrap();
        app.handle_at(
            Event::ReviewPostSubmitted {
                number: ReviewPostId::of(1),
                page: page.clone(),
                outcome: Ok(ReviewPostOutcome::Posted(
                    luned::review_post::PostedReview::new(
                        page,
                        lune_domain::flows::GitOid::parse(head_sha).unwrap(),
                        review_url,
                        luned::review_post::PostedCount::of(1).unwrap(),
                        None,
                    ),
                )),
            },
            now,
        );
        drain_review_effects(&mut app, now);
        assert!(
            !app.context()
                .fits(crate::actions::Action::ReviewNextFinding),
            "a finished post reloads the review view from review.json"
        );

        std::fs::write(review_dir.join("review.json"), "{ broken").unwrap();
        app.handle_at(
            Event::Input(Input::Key(KeyEvent::from(KeyCode::Char('r')))),
            now,
        );
        drain_review_effects(&mut app, now);
        app.draw_at(&mut terminal, now).unwrap();
        let err_screen = drawn_text();
        assert!(
            err_screen.contains("review.json error:"),
            "corrupted review.json shows inline error:\n{err_screen}"
        );
    }

    #[test]
    fn closed_review_post_modal_still_notifies_save_warning_and_head_moved() {
        let mut app = App::new(100, 24);
        let now = Moment::now();
        let page = GitHubPullPage::parse("https://github.com/acme/widget/pull/42").unwrap();
        let sha_a =
            lune_domain::flows::GitOid::parse("0123456789abcdef0123456789abcdef01234567").unwrap();
        let sha_b =
            lune_domain::flows::GitOid::parse("fedcba9876543210fedcba9876543210fedcba98").unwrap();

        app.handle_at(
            Event::ReviewPostSubmitted {
                number: ReviewPostId::of(1),
                page: page.clone(),
                outcome: Ok(ReviewPostOutcome::HeadMoved(
                    luned::review_post::MovedHead::new(sha_a.clone(), sha_b).unwrap(),
                )),
            },
            now,
        );
        let warnings: Vec<String> = app
            .sidebar
            .notices()
            .log()
            .filter(|notice| notice.level() == Level::Warn)
            .map(|notice| notice.text().to_owned())
            .collect();
        assert!(
            warnings.iter().any(|text| text.contains("PR head moved")),
            "expected HeadMoved warning when modal is closed: {warnings:?}"
        );

        let url = luned::review_post::ReviewLink::parse_for_pull(
            "https://github.com/acme/widget/pull/42#pullrequestreview-12",
            &page,
        )
        .unwrap();
        app.handle_at(
            Event::ReviewPostSubmitted {
                number: ReviewPostId::of(2),
                page: page.clone(),
                outcome: Ok(ReviewPostOutcome::Posted(
                    luned::review_post::PostedReview::new(
                        page,
                        sha_a,
                        url,
                        luned::review_post::PostedCount::of(1).unwrap(),
                        Some(
                            luned::review_post::SaveWarning::parse(
                                "review.json could not be updated",
                            )
                            .unwrap(),
                        ),
                    ),
                )),
            },
            now,
        );
        let warnings: Vec<String> = app
            .sidebar
            .notices()
            .log()
            .filter(|notice| notice.level() == Level::Warn)
            .map(|notice| notice.text().to_owned())
            .collect();
        assert!(
            warnings
                .iter()
                .any(|text| text.contains("review.json could not be updated")),
            "expected save_warning notification: {warnings:?}"
        );

        let (events, heard) = events();
        let mut inbox = Inbox::new(heard);
        let page2 = GitHubPullPage::parse("https://github.com/acme/widget/pull/42").unwrap();
        let url2 = luned::review_post::ReviewLink::parse_for_pull(
            "https://github.com/acme/widget/pull/42#pullrequestreview-15",
            &page2,
        )
        .unwrap();
        let submitted = Event::ReviewPostSubmitted {
            number: ReviewPostId::of(3),
            page: page2.clone(),
            outcome: Ok(ReviewPostOutcome::Posted(
                luned::review_post::PostedReview::new(
                    page2.clone(),
                    lune_domain::flows::GitOid::parse("0123456789abcdef0123456789abcdef01234567")
                        .unwrap(),
                    url2,
                    luned::review_post::PostedCount::of(1).unwrap(),
                    None,
                ),
            )),
        };
        events.0.send(Incoming::Event(submitted)).unwrap();
        inbox.drained_while(|| {});
        let kept = inbox.try_next();
        let Some(Event::ReviewPostSubmitted { page, outcome, .. }) = kept else {
            panic!("expected ReviewPostSubmitted to survive quit drain");
        };
        let said = review_post::on_quit(&page, &outcome);
        assert!(said.contains("pullrequestreview-15"), "{said}");
    }

    #[test]
    fn diff_view_shows_head_moved_banner_and_sidebar_o_opens_findings_after_review_toast() {
        let (mut terminal, written) = test_terminal(150, 26);
        let (mut app, _inbox, state_root) = test_app(150, 26);
        let now = Moment::now();
        let pr_url = "https://github.com/lorenzolfm/lune/pull/42";
        let reviewed_sha = "1111111111111111111111111111111111111111";
        let newer_sha = "2222222222222222222222222222222222222222";
        let review_dir = state_root
            .path()
            .join("reviews/lorenzolfm/lune/42")
            .join(reviewed_sha);
        std::fs::create_dir_all(&review_dir).unwrap();
        let json = format!(
            r#"{{"head_sha":"{reviewed_sha}","mode":"own-pr","summary":"Own PR summary","findings":[{{"id":"f1","tag":"fix","skill":"thermo-nuclear","path":"src/lib.rs","line":2,"side":"RIGHT","summary":"Check x","body":"Use checked_add"}}]}}"#
        );
        std::fs::write(review_dir.join("review.json"), json).unwrap();
        std::fs::write(
            review_dir.join("findings.md"),
            "# Review Findings\n\nOwn PR summary\n",
        )
        .unwrap();

        let wt_id = WorktreeId::of(100).unwrap();
        let pr = lune_protocol::github::PullRequest {
            page: lune_protocol::github::PullPage::parse(pr_url).unwrap(),
            state: lune_protocol::github::State::Open {
                draft: false,
                checks: None,
                mergeability: None,
            },
            stale: false,
        };

        let make_flow = |status: luned::api::flow_summary::Status,
                         badge: &str,
                         badge_kind: luned::api::FlowBadgeKind,
                         step_number: u32| {
            luned::api::FlowSummary {
                worktree: wt_id.get(),
                flow_name: "review".to_owned(),
                status: Some(status),
                stage_label: "triage".to_owned(),
                step_number,
                step_total: 3,
                mode: luned::api::FlowMode::Unattended.into(),
                harness: luned::api::Harness::ClaudeCode.into(),
                badge: badge.to_owned(),
                badge_kind: badge_kind.into(),
                ..luned::api::FlowSummary::default()
            }
        };

        let set_flow = |host: &mut luned::api::Host, flow: luned::api::FlowSummary| {
            let Some(luned::api::projects::Held::Kept(kept)) =
                host.projects.as_mut().and_then(|p| p.held.as_mut())
            else {
                panic!("expected kept projects");
            };
            let Some(luned::api::project::Holds::Clone(clone)) = kept.projects[0].holds.as_mut()
            else {
                panic!("expected clone project");
            };
            clone.worktrees[0].flow = Some(flow);
        };

        let mut running_host = busy_host(2, "work");
        running_host.pull_requests.push(pr.to_api("/w/lune"));
        set_flow(
            &mut running_host,
            make_flow(
                luned::api::flow_summary::Status::Running(()),
                "review",
                luned::api::FlowBadgeKind::Running,
                2,
            ),
        );
        app.handle_at(Event::Daemon(Ok(running_host)), now);

        let mut reviewed_host = busy_host(2, "work");
        reviewed_host.pull_requests.push(pr.to_api("/w/lune"));
        set_flow(
            &mut reviewed_host,
            make_flow(
                luned::api::flow_summary::Status::Reviewed(()),
                "reviewed",
                luned::api::FlowBadgeKind::Merged,
                3,
            ),
        );
        app.handle_at(Event::Daemon(Ok(reviewed_host)), now);

        assert_eq!(app.last_reviewed_worktree, Some((Machine::Local, wt_id)));
        let notices: Vec<String> = app
            .sidebar
            .notices()
            .log()
            .map(|notice| notice.text().to_owned())
            .collect();
        assert!(
            notices
                .iter()
                .any(|text| text.contains("findings ready (press o to open)")),
            "expected findings ready toast: {notices:?}"
        );

        app.handle_at(
            Event::Input(Input::Key(KeyEvent::from(KeyCode::Char('o')))),
            now,
        );
        assert!(
            app.last_reviewed_worktree.is_none(),
            "pressing o consumes the latest reviewed shortcut target"
        );
        assert!(
            !app.pane.side().is_sidebar(),
            "pressing o moves focus to the right pane"
        );

        let viewed_num = app.viewed().unwrap().number();
        let laid = {
            use luned::api::{show_request, show_response};
            luned::Laid::heard(show_response::Laid {
                worktree: wt_id.get(),
                size: Some(show_request::Size {
                    columns: 88,
                    rows: 26,
                }),
                views: vec![show_response::View {
                    id: 10,
                    rect: Some(show_response::Rect {
                        column: 0,
                        row: 0,
                        columns: 88,
                        rows: 26,
                    }),
                    found: Some(show_response::view::Found::Review(())),
                    phone_size: None,
                }],
                shown: Some(show_response::laid::Shown::Tiled(10)),
                version: None,
                tabs: Vec::new(),
            })
            .unwrap()
        };
        app.handle_at(
            Event::Shown(
                viewed_num,
                luned::Heard::Laid {
                    laid,
                    heard: luned::Echoed::Unnumbered,
                },
            ),
            now,
        );
        let patch = "\
diff --git a/src/lib.rs b/src/lib.rs
--- a/src/lib.rs
+++ b/src/lib.rs
@@ -1,3 +1,3 @@
 fn main() {
-    let x = 1;
+    let x = 2;
 }
";
        let diff = lune_protocol::diff::ReadDiff::new(
            lune_protocol::said::Said::new("main".to_owned()).unwrap(),
            lune_protocol::said::Said::new("pr-42".to_owned()).unwrap(),
            patch.as_bytes().to_vec(),
            false,
            Vec::new(),
        )
        .unwrap()
        .with_head_oid(Some(lune_domain::flows::GitOid::parse(newer_sha).unwrap()));
        app.handle_at(
            Event::DiffLoaded {
                on: Machine::Local,
                worktree: wt_id,
                revision: NonZeroU64::new(1).unwrap(),
                loaded: Ok(Arc::new(LoadedDiff::of_diff(&diff))),
            },
            now,
        );
        drain_review_effects(&mut app, now);
        app.draw_at(&mut terminal, now).unwrap();
        let bytes: Vec<u8> = written.take().into_iter().flatten().collect();
        let screen = String::from_utf8_lossy(&bytes);
        assert!(
            screen.contains("1111111") && screen.contains("2222222"),
            "diff view should explain HEAD moved past reviewed commit:\n{screen}"
        );
    }

    #[test]
    fn watched_review_ready_emits_reply_and_ack_notices_and_prefills_ack_modal() {
        let (mut app, _inbox, state) = test_app(120, 30);
        let now = Moment::now();
        let sha_a = "a".repeat(40);
        let sha_b = "b".repeat(40);
        let pr_url = "https://github.com/cashubtc/cdk/pull/2736";

        let make_host = |seq: u64, watched: Vec<luned::api::WatchedReview>| luned::api::Host {
            version: Some(luned::api::Version { pid: 1, seq }),
            watched_reviews: watched,
            ..luned::api::Host::default()
        };

        app.handle_at(Event::Daemon(Ok(make_host(1, Vec::new()))), now);
        assert!(app.sidebar.notices().newest().is_none());

        app.handle_at(
            Event::Daemon(Ok(make_host(
                2,
                vec![luned::api::WatchedReview {
                    pr_url: pr_url.to_owned(),
                    last_reviewed_head: sha_a.clone(),
                    worktree_dir: Some("/w/cdk/pr-2736".to_owned()),
                    state: luned::api::WatchedReviewState::Ready.into(),
                    ready_step: Some(luned::api::WatchedReviewStep {
                        head_sha: sha_a,
                        kind: Some(luned::api::watched_review_step::Kind::Reply(
                            luned::api::watched_review_step::ReplyStep {
                                reply_count: 3,
                                comment_count: 0,
                            },
                        )),
                    }),
                }],
            ))),
            now,
        );
        assert_eq!(
            app.sidebar.notices().newest(),
            Some("3 replies drafted on cashubtc/cdk#2736")
        );

        app.handle_at(
            Event::Daemon(Ok(make_host(
                3,
                vec![luned::api::WatchedReview {
                    pr_url: pr_url.to_owned(),
                    last_reviewed_head: sha_b.clone(),
                    worktree_dir: Some("/w/cdk/pr-2736".to_owned()),
                    state: luned::api::WatchedReviewState::Ready.into(),
                    ready_step: Some(luned::api::WatchedReviewStep {
                        head_sha: sha_b.clone(),
                        kind: Some(luned::api::watched_review_step::Kind::Ack(())),
                    }),
                }],
            ))),
            now,
        );
        assert_eq!(
            app.sidebar.notices().newest(),
            Some("ready to ACK cashubtc/cdk#2736")
        );

        let gh_pr = GitHubPullPage::parse(pr_url).unwrap();
        let head = lune_domain::flows::GitOid::parse(&sha_b).unwrap();
        let folder = lune_domain::reviews::review_dir(state.path(), &gh_pr, &head).unwrap();
        std::fs::create_dir_all(&folder).unwrap();
        std::fs::write(
            folder.join(lune_domain::reviews::REVIEW_JSON_FILE),
            format!(
                r#"{{"head_sha":"{sha_b}","next_step":"ack","findings":[],"draft_ack":{{"kind":"utack","note":"reviewed cleanly"}}}}"#
            ),
        )
        .unwrap();

        let page = PullPage::parse(pr_url).unwrap();
        let dir = Dir::parse("/w/cdk/pr-2736").unwrap();
        app.open_ack(Machine::Local, page, dir, now.system);
        let effects = app.take_effects();
        let (ack_id, prefill) = match effects.as_slice() {
            [Effect::InspectAck(inspecting)] => {
                (inspecting.number(), inspecting.load_prefill_for_test())
            }
            other => panic!("expected InspectAck, got {other:?}"),
        };
        app.handle_at(
            Event::AckInspected {
                number: ack_id,
                inspected: Ok(luned::ack::CheckedWorktree::Matched(head)),
                prefill,
            },
            now,
        );
        app.post_ack();
        let posted_ack_id = match app.take_effects().as_slice() {
            [Effect::PostAck(submitting)] => {
                assert_eq!(submitting.kind(), AckKind::UtAck);
                assert!(
                    submitting.body().contains("reviewed cleanly")
                        && submitting.body().contains(&format!("utACK {sha_b}")),
                    "unexpected prefilled ACK body: {}",
                    submitting.body()
                );
                submitting.number()
            }
            other => panic!("expected PostAck, got {other:?}"),
        };
        app.handle_at(
            Event::AckPosted {
                number: posted_ack_id,
                page: PullPage::parse(pr_url).unwrap(),
                kind: AckKind::UtAck,
                posted: Err(luned::ack::Unposted::Refused(
                    "cancelled in test".to_owned(),
                )),
            },
            now,
        );
        app.over = None;

        let sha_c = lune_domain::flows::GitOid::parse(&"c".repeat(40)).unwrap();
        let page2 = PullPage::parse(pr_url).unwrap();
        let dir2 = Dir::parse("/w/cdk/pr-2736").unwrap();
        app.open_ack(Machine::Local, page2, dir2, now.system);
        let (ack_id2, prefill2) = match app.take_effects().as_slice() {
            [Effect::InspectAck(inspecting)] => {
                (inspecting.number(), inspecting.load_prefill_for_test())
            }
            other => panic!("expected InspectAck, got {other:?}"),
        };
        app.handle_at(
            Event::AckInspected {
                number: ack_id2,
                inspected: Ok(luned::ack::CheckedWorktree::Matched(sha_c.clone())),
                prefill: prefill2,
            },
            now,
        );
        app.post_ack();
        match app.take_effects().as_slice() {
            [Effect::PostAck(submitting)] => {
                assert_eq!(submitting.kind(), AckKind::Ack);
                assert!(
                    !submitting.body().contains("reviewed cleanly"),
                    "stale draft ACK note leaked onto newer commit: {}",
                    submitting.body()
                );
                assert!(submitting.body().contains(&format!("ACK {sha_c}")));
            }
            other => panic!("expected PostAck, got {other:?}"),
        }
    }

    const ON_A_REVIEW_PR: &str = "https://github.com/lorenzolfm/lune/pull/42";

    fn review_json(head_sha: &str) -> String {
        format!(
            r#"{{"head_sha":"{head_sha}","summary":"Summary.","findings":[{{"id":"f1","tag":"comment","skill":"s","path":"src/lib.rs","line":2,"side":"RIGHT","summary":"Check","body":"initial body"}}]}}"#
        )
    }

    fn save_review_at(state: &Path, head_sha: &str) -> PathBuf {
        let review_dir = state.join("reviews/lorenzolfm/lune/42").join(head_sha);
        std::fs::create_dir_all(&review_dir).unwrap();
        std::fs::write(review_dir.join("review.json"), review_json(head_sha)).unwrap();
        review_dir
    }

    fn app_on_a_review(
        head_sha: &str,
        found: luned::api::show_response::view::Found,
    ) -> (App, Inbox, tempfile::TempDir, PathBuf) {
        let (mut app, inbox, state) = test_app(120, 30);
        let now = Moment::now();
        let review_dir = save_review_at(state.path(), head_sha);

        let mut host = busy_host(2, "work");
        let pr = lune_protocol::github::PullRequest {
            page: lune_protocol::github::PullPage::parse(ON_A_REVIEW_PR).unwrap(),
            state: lune_protocol::github::State::Open {
                draft: false,
                checks: None,
                mergeability: None,
            },
            stale: false,
        };
        host.pull_requests.push(pr.to_api("/w/lune"));
        app.handle_at(Event::Daemon(Ok(host)), now);

        let worktree = WorktreeId::of(100).unwrap();
        app.go_worktree(&Machine::Local, worktree, None, now.system);
        let viewed_num = app.viewed().unwrap().number();
        let laid = {
            use luned::api::{show_request, show_response};
            luned::Laid::heard(show_response::Laid {
                worktree: worktree.get(),
                size: Some(show_request::Size {
                    columns: 88,
                    rows: 26,
                }),
                views: vec![show_response::View {
                    id: 10,
                    rect: Some(show_response::Rect {
                        column: 0,
                        row: 0,
                        columns: 88,
                        rows: 26,
                    }),
                    found: Some(found),
                    phone_size: None,
                }],
                shown: Some(show_response::laid::Shown::Tiled(10)),
                version: None,
                tabs: Vec::new(),
            })
            .unwrap()
        };
        app.handle_at(
            Event::Shown(
                viewed_num,
                luned::Heard::Laid {
                    laid,
                    heard: luned::Echoed::Unnumbered,
                },
            ),
            now,
        );
        app.give(SplitSide::Session(ViewMode::Normal), None, now.system);

        let patch = "diff --git a/src/lib.rs b/src/lib.rs\n--- a/src/lib.rs\n+++ b/src/lib.rs\n@@ -1,3 +1,3 @@\n fn main() {\n-    let x = 1;\n+    let x = 2;\n }\n";
        let diff = lune_protocol::diff::ReadDiff::new(
            lune_protocol::said::Said::new("main".to_owned()).unwrap(),
            lune_protocol::said::Said::new("pr-42".to_owned()).unwrap(),
            patch.as_bytes().to_vec(),
            false,
            Vec::new(),
        )
        .unwrap()
        .with_head_oid(Some(lune_domain::flows::GitOid::parse(head_sha).unwrap()));
        app.handle_at(
            Event::DiffLoaded {
                on: Machine::Local,
                worktree,
                revision: NonZeroU64::new(1).unwrap(),
                loaded: Ok(Arc::new(LoadedDiff::of_diff(&diff))),
            },
            now,
        );
        drain_review_effects(&mut app, now);
        (app, inbox, state, review_dir)
    }

    fn take_review_mutations(app: &mut App) -> Vec<(NonZeroU64, Box<ReviewMutation>)> {
        app.take_effects()
            .into_iter()
            .filter_map(|effect| match effect {
                Effect::MutateReview { id, mutation } => Some((id, mutation)),
                _ => None,
            })
            .collect()
    }

    #[test]
    fn a_sync_that_read_before_a_save_finished_does_not_undo_it() {
        let head_sha = "0123456789abcdef0123456789abcdef01234567";
        let (mut app, _inbox, _state, review_dir) =
            app_on_a_review(head_sha, luned::api::show_response::view::Found::Review(()));
        let now = Moment::now();
        app.handle_at(
            Event::Input(Input::Key(KeyEvent::new(
                KeyCode::Char(')'),
                KeyModifiers::SHIFT,
            ))),
            now,
        );
        let _ = app.take_effects();

        let _ = app.sync_review_findings(true);
        let (generation, target, state_dir, force) = app
            .take_effects()
            .into_iter()
            .find_map(|effect| match effect {
                Effect::SyncReviewFindings {
                    generation,
                    target,
                    state_dir,
                    force,
                } => Some((generation, target, state_dir, force)),
                _ => None,
            })
            .expect("a forced sync goes to a worker");
        let (read_before, findings_before) = run_review_findings_sync(&state_dir, &target);

        app.handle_at(
            Event::Input(Input::Key(KeyEvent::from(KeyCode::Char('x')))),
            now,
        );
        let mut saves = take_review_mutations(&mut app);
        assert_eq!(saves.len(), 1);
        let (id, save) = saves.remove(0);
        let read_revision = save.expected_revision;
        let written = crate::review_findings::execute_review_mutation(&save);
        assert!(matches!(
            written,
            Ok(luned::flows::review_store::UpdateOutcome::Saved { .. })
        ));
        app.handle_at(
            Event::ReviewMutated {
                id,
                dir: review_dir.clone(),
                result: written,
            },
            now,
        );

        app.handle_at(
            Event::ReviewFindingsSynced {
                generation,
                target: Box::new(target),
                force,
                review: read_before.map(Box::new),
                findings: findings_before.map(Box::new),
            },
            now,
        );
        assert!(
            app.take_effects()
                .iter()
                .any(|effect| matches!(effect, Effect::SyncReviewFindings { .. })),
            "a sync held back by a save reads the review again"
        );

        app.handle_at(
            Event::Input(Input::Key(KeyEvent::from(KeyCode::Char('x')))),
            now,
        );
        let mut saves = take_review_mutations(&mut app);
        assert_eq!(saves.len(), 1);
        let (_, next) = saves.remove(0);
        assert_eq!(
            next.expected_revision,
            read_revision + 1,
            "the pane keeps the revision the save wrote, not the one the sync read"
        );
        assert!(matches!(
            crate::review_findings::execute_review_mutation(&next),
            Ok(luned::flows::review_store::UpdateOutcome::Saved { .. })
        ));
    }

    #[test]
    fn a_pinned_review_survives_a_sync_that_replaces_its_load() {
        let latest_sha = "0123456789abcdef0123456789abcdef01234567";
        let older_sha = "89abcdef0123456789abcdef0123456789abcdef";
        let (mut app, _inbox, state, _) = app_on_a_review(
            latest_sha,
            luned::api::show_response::view::Found::Findings(()),
        );
        let now = Moment::now();
        let older_dir = save_review_at(state.path(), older_sha);
        let worktree = WorktreeId::of(100).unwrap();
        app.pending_pinned_review = Some((
            Machine::Local,
            worktree,
            GitHubPullPage::of(PullPage::parse(ON_A_REVIEW_PR).unwrap()).unwrap(),
            older_dir,
            lune_domain::flows::GitOid::parse(older_sha).unwrap(),
        ));

        let _ = app.sync_review_findings(true);
        let _ = app.sync_review_findings(true);
        drain_review_effects(&mut app, now);

        let shown = app
            .viewed()
            .and_then(|right| right.findings_pinned_refresh_source(true))
            .map(|(_, _, head_sha)| head_sha);
        assert_eq!(
            shown,
            Some(lune_domain::flows::GitOid::parse(older_sha).unwrap()),
            "the findings view pins the review that was opened"
        );
        assert!(app.pending_pinned_review.is_none());
    }

    #[test]
    fn review_store_work_goes_to_a_worker_while_review_lock_is_held() {
        let (mut app, _inbox, state) = test_app(120, 30);
        let now = Moment::now();

        let head_sha = "0123456789abcdef0123456789abcdef01234567";
        let pr_url = "https://github.com/lorenzolfm/lune/pull/42";
        let review_dir = state
            .path()
            .join("reviews/lorenzolfm/lune/42")
            .join(head_sha);
        std::fs::create_dir_all(&review_dir).unwrap();
        std::fs::write(
            review_dir.join("findings.md"),
            "# Review Findings\n\nSummary.\n",
        )
        .unwrap();
        std::fs::write(
            review_dir.join("review.json"),
            format!(
                r#"{{"head_sha":"{head_sha}","summary":"Summary.","findings":[{{"id":"f1","tag":"comment","skill":"s","path":"src/lib.rs","line":2,"side":"RIGHT","summary":"Check","body":"initial body"}}]}}"#
            ),
        )
        .unwrap();

        let mut host = busy_host(2, "work");
        let pr = lune_protocol::github::PullRequest {
            page: lune_protocol::github::PullPage::parse(pr_url).unwrap(),
            state: lune_protocol::github::State::Open {
                draft: false,
                checks: None,
                mergeability: None,
            },
            stale: false,
        };
        host.pull_requests.push(pr.to_api("/w/lune"));
        app.handle_at(Event::Daemon(Ok(host.clone())), now);

        let worktree = WorktreeId::of(100).unwrap();
        app.go_worktree(&Machine::Local, worktree, None, now.system);
        let viewed_num = app.viewed().unwrap().number();
        let laid = {
            use luned::api::{show_request, show_response};
            luned::Laid::heard(show_response::Laid {
                worktree: worktree.get(),
                size: Some(show_request::Size {
                    columns: 88,
                    rows: 26,
                }),
                views: vec![show_response::View {
                    id: 10,
                    rect: Some(show_response::Rect {
                        column: 0,
                        row: 0,
                        columns: 88,
                        rows: 26,
                    }),
                    found: Some(show_response::view::Found::Review(())),
                    phone_size: None,
                }],
                shown: Some(show_response::laid::Shown::Tiled(10)),
                version: None,
                tabs: Vec::new(),
            })
            .unwrap()
        };
        app.handle_at(
            Event::Shown(
                viewed_num,
                luned::Heard::Laid {
                    laid,
                    heard: luned::Echoed::Unnumbered,
                },
            ),
            now,
        );
        app.give(SplitSide::Session(ViewMode::Normal), None, now.system);

        let patch = "diff --git a/src/lib.rs b/src/lib.rs\n--- a/src/lib.rs\n+++ b/src/lib.rs\n@@ -1,3 +1,3 @@\n fn main() {\n-    let x = 1;\n+    let x = 2;\n }\n";
        let diff = lune_protocol::diff::ReadDiff::new(
            lune_protocol::said::Said::new("main".to_owned()).unwrap(),
            lune_protocol::said::Said::new("pr-42".to_owned()).unwrap(),
            patch.as_bytes().to_vec(),
            false,
            Vec::new(),
        )
        .unwrap()
        .with_head_oid(Some(lune_domain::flows::GitOid::parse(head_sha).unwrap()));
        app.handle_at(
            Event::DiffLoaded {
                on: Machine::Local,
                worktree,
                revision: NonZeroU64::new(1).unwrap(),
                loaded: Ok(Arc::new(LoadedDiff::of_diff(&diff))),
            },
            now,
        );
        drain_review_effects(&mut app, now);

        let lock_path = review_dir.join(lune_domain::reviews::REVIEW_LOCK_FILE);
        let (locked_tx, locked_rx) = std::sync::mpsc::channel();
        let (release_tx, release_rx) = std::sync::mpsc::channel();
        let holder = std::thread::spawn(move || {
            let file = std::fs::OpenOptions::new()
                .create(true)
                .read(true)
                .write(true)
                .truncate(false)
                .open(&lock_path)
                .unwrap();
            file.lock().unwrap();
            locked_tx.send(()).unwrap();
            let _ = release_rx.recv();
            drop(file);
        });
        locked_rx.recv().unwrap();

        app.open_past_reviews(now.system);
        assert!(
            matches!(&app.over, Some(Over::PastReviews(picker)) if picker.is_loading()),
            "the past reviews picker opens loading while review.lock is held"
        );
        assert!(
            app.take_effects()
                .iter()
                .any(|e| matches!(e, Effect::ListPastReviews { .. })),
            "expected Effect::ListPastReviews"
        );
        app.over = None;

        let page = PullPage::parse(pr_url).unwrap();
        let dir = Dir::parse("/w/lune").unwrap();
        app.open_ack(Machine::Local, page, dir, now.system);
        assert!(
            matches!(&app.over, Some(Over::Ack(ack)) if ack.checking()),
            "the ACK modal opens checking while review.lock is held"
        );
        assert!(
            app.take_effects()
                .iter()
                .any(|e| matches!(e, Effect::InspectAck(_))),
            "expected Effect::InspectAck"
        );
        app.over = None;

        app.handle_at(
            Event::Input(Input::Key(KeyEvent::new(
                KeyCode::Char(')'),
                KeyModifiers::SHIFT,
            ))),
            now,
        );
        let _ = app.take_effects();
        app.handle_at(
            Event::Input(Input::Key(KeyEvent::from(KeyCode::Char('x')))),
            now,
        );
        assert!(
            app.take_effects()
                .iter()
                .any(|e| matches!(e, Effect::MutateReview { .. })),
            "expected Effect::MutateReview"
        );

        let _ = release_tx.send(());
        holder.join().unwrap();
    }

    #[test]
    fn rapid_review_mutations_execute_in_order_and_conflict_keeps_draft_editor_open() {
        let (mut terminal, written) = test_terminal(120, 30);
        let (mut app, _inbox, state) = test_app(120, 30);
        let now = Moment::now();

        let head_sha = "0123456789abcdef0123456789abcdef01234567";
        let pr_url = "https://github.com/lorenzolfm/lune/pull/42";
        let review_dir = state
            .path()
            .join("reviews/lorenzolfm/lune/42")
            .join(head_sha);
        std::fs::create_dir_all(&review_dir).unwrap();
        std::fs::write(
            review_dir.join("findings.md"),
            "# Review Findings\n\nTwo findings.\n",
        )
        .unwrap();
        std::fs::write(
            review_dir.join("review.json"),
            format!(
                r#"{{
  "head_sha": "{head_sha}",
  "summary": "Two findings.",
  "findings": [
    {{"id": "f1", "tag": "comment", "skill": "s", "path": "src/lib.rs", "line": 2, "side": "RIGHT", "summary": "First", "body": "body1"}},
    {{"id": "f2", "tag": "comment", "skill": "s", "path": "src/lib.rs", "line": 3, "side": "RIGHT", "summary": "Second", "body": "body2"}}
  ]
}}"#
            ),
        )
        .unwrap();

        let mut host = busy_host(2, "work");
        let pr = lune_protocol::github::PullRequest {
            page: lune_protocol::github::PullPage::parse(pr_url).unwrap(),
            state: lune_protocol::github::State::Open {
                draft: false,
                checks: None,
                mergeability: None,
            },
            stale: false,
        };
        host.pull_requests.push(pr.to_api("/w/lune"));
        app.handle_at(Event::Daemon(Ok(host)), now);

        let worktree = WorktreeId::of(100).unwrap();
        app.go_worktree(&Machine::Local, worktree, None, now.system);
        let viewed_num = app.viewed().unwrap().number();
        let laid = {
            use luned::api::{show_request, show_response};
            luned::Laid::heard(show_response::Laid {
                worktree: worktree.get(),
                size: Some(show_request::Size {
                    columns: 88,
                    rows: 26,
                }),
                views: vec![show_response::View {
                    id: 10,
                    rect: Some(show_response::Rect {
                        column: 0,
                        row: 0,
                        columns: 88,
                        rows: 26,
                    }),
                    found: Some(show_response::view::Found::Review(())),
                    phone_size: None,
                }],
                shown: Some(show_response::laid::Shown::Tiled(10)),
                version: None,
                tabs: Vec::new(),
            })
            .unwrap()
        };
        app.handle_at(
            Event::Shown(
                viewed_num,
                luned::Heard::Laid {
                    laid,
                    heard: luned::Echoed::Unnumbered,
                },
            ),
            now,
        );
        app.give(SplitSide::Session(ViewMode::Normal), None, now.system);

        let patch = "diff --git a/src/lib.rs b/src/lib.rs\n--- a/src/lib.rs\n+++ b/src/lib.rs\n@@ -1,3 +1,3 @@\n fn main() {\n-    let x = 1;\n+    let x = 2;\n }\n";
        let diff = lune_protocol::diff::ReadDiff::new(
            lune_protocol::said::Said::new("main".to_owned()).unwrap(),
            lune_protocol::said::Said::new("pr-42".to_owned()).unwrap(),
            patch.as_bytes().to_vec(),
            false,
            Vec::new(),
        )
        .unwrap()
        .with_head_oid(Some(lune_domain::flows::GitOid::parse(head_sha).unwrap()));
        app.handle_at(
            Event::DiffLoaded {
                on: Machine::Local,
                worktree,
                revision: NonZeroU64::new(1).unwrap(),
                loaded: Ok(Arc::new(LoadedDiff::of_diff(&diff))),
            },
            now,
        );
        drain_review_effects(&mut app, now);

        app.handle_at(
            Event::Input(Input::Key(KeyEvent::new(
                KeyCode::Char(')'),
                KeyModifiers::SHIFT,
            ))),
            now,
        );
        let _ = app.take_effects();

        app.handle_at(
            Event::Input(Input::Key(KeyEvent::from(KeyCode::Char('x')))),
            now,
        );
        app.handle_at(
            Event::Input(Input::Key(KeyEvent::from(KeyCode::Char('j')))),
            now,
        );
        app.handle_at(
            Event::Input(Input::Key(KeyEvent::from(KeyCode::Char('x')))),
            now,
        );
        app.handle_at(
            Event::Input(Input::Key(KeyEvent::from(KeyCode::Char('i')))),
            now,
        );
        app.handle_at(
            Event::Input(Input::Key(KeyEvent::from(KeyCode::Enter))),
            now,
        );
        app.handle_at(Event::Input(Input::Paste("second edit".to_owned())), now);
        app.handle_at(
            Event::Input(Input::Key(KeyEvent::new(
                KeyCode::Char('s'),
                KeyModifiers::CONTROL,
            ))),
            now,
        );

        let initial_effects = app.take_effects();
        let initial_mutations: Vec<_> = initial_effects
            .into_iter()
            .filter_map(|e| match e {
                Effect::MutateReview { id, mutation } => Some((id, mutation)),
                _ => None,
            })
            .collect();
        assert_eq!(
            initial_mutations.len(),
            1,
            "mutations for the same dir must be serialized one at a time"
        );

        let mut executed = 0usize;
        let (id1, mut1) = initial_mutations.into_iter().next().unwrap();
        let dir1 = mut1.dir.clone();
        let res1 = crate::review_findings::execute_review_mutation(&mut1);
        executed += 1;
        app.handle_at(
            Event::ReviewMutated {
                id: id1,
                dir: dir1,
                result: res1,
            },
            now,
        );
        loop {
            let next_muts: Vec<_> = app
                .take_effects()
                .into_iter()
                .filter_map(|e| match e {
                    Effect::MutateReview { id, mutation } => Some((id, mutation)),
                    _ => None,
                })
                .collect();
            if next_muts.is_empty() {
                break;
            }
            assert_eq!(next_muts.len(), 1);
            let (id, mutation) = next_muts.into_iter().next().unwrap();
            let dir = mutation.dir.clone();
            let result = crate::review_findings::execute_review_mutation(&mutation);
            executed += 1;
            app.handle_at(Event::ReviewMutated { id, dir, result }, now);
        }
        assert_eq!(executed, 3, "all 3 queued mutations must execute in order");

        let saved = lune_domain::reviews::ReviewReport::parse(
            &std::fs::read_to_string(review_dir.join("review.json")).unwrap(),
        )
        .unwrap();
        assert!(
            !saved.findings()[0].is_picked(),
            "f1 pick toggle must be persisted (comment findings start picked)"
        );
        assert!(
            !saved.findings()[1].is_picked(),
            "f2 pick toggle must be persisted"
        );
        assert_eq!(
            saved.findings()[1].body_str(),
            Some("body2\nsecond edit"),
            "f2 draft edit must be preserved"
        );

        app.handle_at(
            Event::Input(Input::Key(KeyEvent::from(KeyCode::Char('i')))),
            now,
        );
        app.handle_at(
            Event::Input(Input::Key(KeyEvent::from(KeyCode::Enter))),
            now,
        );
        app.handle_at(Event::Input(Input::Paste("unsaved local".to_owned())), now);

        let f1_id = saved.findings()[0].id().clone();
        let external = luned::flows::review_store::update_review_dir(
            &review_dir,
            saved.head_sha(),
            saved.revision(),
            |report| {
                crate::review_findings::ReviewMutationOp::EditFindingDraft {
                    id: f1_id.clone(),
                    draft: "externally updated f1".to_owned(),
                }
                .apply(report)
            },
        )
        .unwrap();
        assert!(matches!(
            external,
            luned::flows::review_store::UpdateOutcome::Saved { .. }
        ));

        app.handle_at(
            Event::Input(Input::Key(KeyEvent::new(
                KeyCode::Char('s'),
                KeyModifiers::CONTROL,
            ))),
            now,
        );
        drain_review_effects(&mut app, now);

        app.draw_at(&mut terminal, now).unwrap();
        let bytes: Vec<u8> = written.take().into_iter().flatten().collect();
        let screen = String::from_utf8_lossy(&bytes);
        assert!(
            screen.contains("changed on disk"),
            "conflict message must appear in open DraftEditor:\n{screen}"
        );
        assert!(
            screen.contains("unsaved local"),
            "DraftEditor must remain open with the user's unsaved text:\n{screen}"
        );
        app.handle_at(
            Event::Input(Input::Key(KeyEvent::new(
                KeyCode::Char('s'),
                KeyModifiers::CONTROL,
            ))),
            now,
        );
        drain_review_effects(&mut app, now);
        let after_retry = lune_domain::reviews::ReviewReport::parse(
            &std::fs::read_to_string(review_dir.join("review.json")).unwrap(),
        )
        .unwrap();
        assert_eq!(
            after_retry.findings()[0].body_str(),
            Some("externally updated f1"),
            "external update must be preserved after reload"
        );
        assert_eq!(
            after_retry.findings()[1].body_str(),
            Some("body2\nsecond edit\nunsaved local"),
            "retry save after conflict must succeed"
        );
    }

    #[test]
    fn review_sync_coalesces_inflight_and_discards_stale_or_closed_results() {
        let (mut app, _inbox, state) = test_app(120, 30);
        let now = Moment::now();

        let head_sha = "0123456789abcdef0123456789abcdef01234567";
        let pr_url = "https://github.com/lorenzolfm/lune/pull/42";
        let review_dir = state
            .path()
            .join("reviews/lorenzolfm/lune/42")
            .join(head_sha);
        std::fs::create_dir_all(&review_dir).unwrap();
        std::fs::write(
            review_dir.join("review.json"),
            format!(r#"{{"head_sha":"{head_sha}","summary":"ok","findings":[]}}"#),
        )
        .unwrap();

        let mut host = busy_host(2, "work");
        let pr = lune_protocol::github::PullRequest {
            page: lune_protocol::github::PullPage::parse(pr_url).unwrap(),
            state: lune_protocol::github::State::Open {
                draft: false,
                checks: None,
                mergeability: None,
            },
            stale: false,
        };
        host.pull_requests.push(pr.to_api("/w/lune"));
        app.handle_at(Event::Daemon(Ok(host.clone())), now);

        let worktree = WorktreeId::of(100).unwrap();
        app.go_worktree(&Machine::Local, worktree, None, now.system);
        let viewed_num = app.viewed().unwrap().number();
        let laid = {
            use luned::api::{show_request, show_response};
            luned::Laid::heard(show_response::Laid {
                worktree: worktree.get(),
                size: Some(show_request::Size {
                    columns: 88,
                    rows: 26,
                }),
                views: vec![show_response::View {
                    id: 10,
                    rect: Some(show_response::Rect {
                        column: 0,
                        row: 0,
                        columns: 88,
                        rows: 26,
                    }),
                    found: Some(show_response::view::Found::Review(())),
                    phone_size: None,
                }],
                shown: Some(show_response::laid::Shown::Tiled(10)),
                version: None,
                tabs: Vec::new(),
            })
            .unwrap()
        };
        app.handle_at(
            Event::Shown(
                viewed_num,
                luned::Heard::Laid {
                    laid,
                    heard: luned::Echoed::Unnumbered,
                },
            ),
            now,
        );
        let patch = "diff --git a/src/lib.rs b/src/lib.rs\n--- a/src/lib.rs\n+++ b/src/lib.rs\n@@ -1,3 +1,3 @@\n fn main() {\n-    let x = 1;\n+    let x = 2;\n }\n";
        let diff = lune_protocol::diff::ReadDiff::new(
            lune_protocol::said::Said::new("main".to_owned()).unwrap(),
            lune_protocol::said::Said::new("pr-42".to_owned()).unwrap(),
            patch.as_bytes().to_vec(),
            false,
            Vec::new(),
        )
        .unwrap()
        .with_head_oid(Some(lune_domain::flows::GitOid::parse(head_sha).unwrap()));
        app.handle_at(
            Event::DiffLoaded {
                on: Machine::Local,
                worktree,
                revision: NonZeroU64::new(1).unwrap(),
                loaded: Ok(Arc::new(LoadedDiff::of_diff(&diff))),
            },
            now,
        );
        app.handle_at(Event::Daemon(Ok(host.clone())), now);
        let _ = app.sync_review_findings(true);
        app.handle_at(Event::Daemon(Ok(host)), now);

        let syncs: Vec<_> = app
            .take_effects()
            .into_iter()
            .filter_map(|e| match e {
                Effect::SyncReviewFindings {
                    generation,
                    target,
                    state_dir,
                    force,
                } => Some((generation, target, state_dir, force)),
                _ => None,
            })
            .collect();
        assert_eq!(
            syncs.len(),
            1,
            "overlapping sync triggers must coalesce to a single in-flight worker"
        );
        let (generation, target, state_dir, force) = syncs.into_iter().next().unwrap();

        let stale_gen = NonZeroU64::new(generation.get() + 99).unwrap();
        app.handle_at(
            Event::ReviewFindingsSynced {
                generation: stale_gen,
                target: Box::new(target.clone()),
                force,
                review: None,
                findings: None,
            },
            now,
        );
        assert!(
            app.take_effects()
                .iter()
                .all(|e| !matches!(e, Effect::SyncReviewFindings { .. })),
            "stale generation result must not trigger queued follow-up"
        );

        let (review, findings) = run_review_findings_sync(&state_dir, &target);
        app.handle_at(
            Event::ReviewFindingsSynced {
                generation,
                target: Box::new(target),
                force,
                review: review.map(Box::new),
                findings: findings.map(Box::new),
            },
            now,
        );
        let followups: Vec<_> = app
            .take_effects()
            .into_iter()
            .filter(|e| matches!(e, Effect::SyncReviewFindings { .. }))
            .collect();
        assert_eq!(
            followups.len(),
            1,
            "queued refresh must emit one coalesced follow-up sync"
        );

        app.open_past_reviews(now.system);
        match &app.over {
            Some(Over::PastReviews(picker)) => {
                assert!(picker.is_loading(), "picker should start in loading state");
            }
            other => panic!("expected Over::PastReviews, got {other:?}"),
        }
        let token = app
            .take_effects()
            .into_iter()
            .find_map(|e| match e {
                Effect::ListPastReviews { token, .. } => Some(token),
                _ => None,
            })
            .expect("expected Effect::ListPastReviews");
        app.over = None;
        app.handle_at(
            Event::PastReviewsListed {
                token,
                listed: Ok(Vec::new()),
            },
            now,
        );
        assert!(
            app.over.is_none(),
            "closing past reviews modal before completion must discard result"
        );
    }

    #[test]
    fn findings_view_files_followup_with_confirmation_records_url_and_blocks_duplicates() {
        let (mut app, _inbox, state_root) = test_app(140, 28);
        let now = Moment::now();
        let pr_url = "https://github.com/lorenzolfm/lune/pull/42";
        let reviewed_sha = "1111111111111111111111111111111111111111";
        let review_dir = state_root
            .path()
            .join("reviews/lorenzolfm/lune/42")
            .join(reviewed_sha);
        std::fs::create_dir_all(&review_dir).unwrap();
        let json = format!(
            r#"{{"head_sha":"{reviewed_sha}","mode":"own-pr","summary":"Adds backoff","findings":[
                {{"id":"f1","tag":"fix","skill":"thermo-nuclear","path":"src/lib.rs","line":4,"side":"RIGHT","summary":"Check shift","body":"Use checked_shl"}},
                {{"id":"f2","tag":"follow-up","skill":"illegal-states","path":"src/client.rs","start_line":10,"line":14,"side":"RIGHT","summary":"Add jitter to backoff","body":"Use bounded jitter between retries."}},
                {{"id":"f3","tag":"follow-up","skill":"thermo-nuclear","path":"src/retry.rs","line":28,"side":"RIGHT","summary":"Expose retry metrics","body":"Emit retry counter."}}
            ]}}"#
        );
        std::fs::write(review_dir.join("review.json"), json).unwrap();
        std::fs::write(
            review_dir.join("findings.md"),
            "# Review Findings\n\nAdds backoff\n",
        )
        .unwrap();

        let wt_id = WorktreeId::of(100).unwrap();
        let pr = lune_protocol::github::PullRequest {
            page: lune_protocol::github::PullPage::parse(pr_url).unwrap(),
            state: lune_protocol::github::State::Open {
                draft: false,
                checks: None,
                mergeability: None,
            },
            stale: false,
        };
        let mut host = busy_host(2, "work");
        host.pull_requests.push(pr.to_api("/w/lune"));
        app.handle_at(Event::Daemon(Ok(host)), now);

        app.open_findings_for(&Machine::Local, wt_id, now.system);
        let viewed_num = app.viewed().unwrap().number();
        let laid = {
            use luned::api::{show_request, show_response};
            luned::Laid::heard(show_response::Laid {
                worktree: wt_id.get(),
                size: Some(show_request::Size {
                    columns: 100,
                    rows: 28,
                }),
                views: vec![show_response::View {
                    id: 10,
                    rect: Some(show_response::Rect {
                        column: 0,
                        row: 0,
                        columns: 100,
                        rows: 28,
                    }),
                    found: Some(show_response::view::Found::Findings(())),
                    phone_size: None,
                }],
                shown: Some(show_response::laid::Shown::Tiled(10)),
                version: None,
                tabs: Vec::new(),
            })
            .unwrap()
        };
        app.handle_at(
            Event::Shown(
                viewed_num,
                luned::Heard::Laid {
                    laid,
                    heard: luned::Echoed::Unnumbered,
                },
            ),
            now,
        );
        app.give(app.pane.side().session(ViewMode::Normal), None, now.system);
        let _ = app.sync_review_findings(true);
        drain_review_effects(&mut app, now);

        app.handle_at(
            Event::Input(Input::Key(KeyEvent::from(KeyCode::Char('j')))),
            now,
        );
        app.handle_at(
            Event::Input(Input::Key(KeyEvent::from(KeyCode::Char('f')))),
            now,
        );
        assert!(
            matches!(app.over, Some(Over::Issue(_))),
            "pressing f on a follow-up finding opens confirmation modal"
        );
        let modal_screen = painted_text(&painted_buffer(&mut app, 140, 28, now)).join("\n");
        assert!(
            modal_screen.contains("File follow-up issue"),
            "{modal_screen}"
        );
        assert!(
            modal_screen.contains("Add jitter to backoff"),
            "{modal_screen}"
        );
        assert!(
            modal_screen.contains("src/client.rs:10-14"),
            "{modal_screen}"
        );
        assert!(
            modal_screen.contains("https://github.com/lorenzolfm/lune/pull/42"),
            "{modal_screen}"
        );
        assert!(
            !app.take_effects()
                .iter()
                .any(|effect| matches!(effect, Effect::FileIssue(_))),
            "opening confirmation modal must not create any issue"
        );

        app.handle_at(Event::Input(Input::Key(KeyEvent::from(KeyCode::Esc))), now);
        assert!(app.over.is_none());
        assert!(app.take_effects().is_empty());

        app.handle_at(
            Event::Input(Input::Key(KeyEvent::from(KeyCode::Char('f')))),
            now,
        );
        let _ = app.take_effects();
        app.handle_at(
            Event::Input(Input::Key(KeyEvent::from(KeyCode::Enter))),
            now,
        );
        assert!(app.over.is_none());
        let Some(prepared) = app
            .take_effects()
            .into_iter()
            .find_map(|effect| match effect {
                Effect::FileIssue(prepared) => Some(prepared),
                _ => None,
            })
        else {
            panic!("confirming with Enter must emit Effect::FileIssue");
        };
        assert_eq!(prepared.to(), &OnGitHub::parse("lorenzolfm/lune").unwrap());
        assert_eq!(prepared.draft().title(), "Add jitter to backoff");
        assert!(
            prepared
                .draft()
                .body()
                .contains("Use bounded jitter between retries.")
        );
        assert!(prepared.draft().body().contains("src/client.rs:10-14"));
        assert!(prepared.draft().body().contains(pr_url));
        let followup_target = prepared.followup().cloned().expect("followup target");
        assert_eq!(followup_target.finding_id.as_str(), "f2");

        app.handle_at(
            Event::Input(Input::Key(KeyEvent::from(KeyCode::Char('f')))),
            now,
        );
        assert!(
            app.over.is_none(),
            "in-flight follow-up finding must not reopen modal"
        );
        assert!(app.take_effects().is_empty());

        let issue_url = "https://github.com/lorenzolfm/lune/issues/360";
        let filed = luned::issues::Filed::page(issue_url, prepared.draft().title()).unwrap();
        app.handle_at(
            Event::Filed {
                number: prepared.number(),
                repository: test_issue_repository(),
                to: prepared.to().clone(),
                words: Said::new(prepared.words().to_owned()).unwrap(),
                followup: Some(followup_target),
                filed: Ok(filed),
            },
            now,
        );
        drain_review_effects(&mut app, now);

        let saved_report = lune_domain::reviews::ReviewReport::parse(
            &std::fs::read_to_string(review_dir.join("review.json")).unwrap(),
        )
        .unwrap();
        let f2_id = lune_domain::reviews::FindingId::parse("f2").unwrap();
        assert_eq!(
            saved_report
                .finding(&f2_id)
                .unwrap()
                .issue_url()
                .map(lune_domain::reviews::IssueLink::url),
            Some(issue_url)
        );
        let saved_md = std::fs::read_to_string(review_dir.join("findings.md")).unwrap();
        assert!(saved_md.contains("[filed: #360]"), "{saved_md}");
        assert!(saved_md.contains(issue_url), "{saved_md}");

        let after_screen = painted_text(&painted_buffer(&mut app, 140, 28, now)).join("\n");
        assert!(after_screen.contains("[filed: #360]"), "{after_screen}");
        assert!(after_screen.contains(issue_url), "{after_screen}");

        let _ = app.take_effects();
        app.handle_at(
            Event::Input(Input::Key(KeyEvent::from(KeyCode::Char('f')))),
            now,
        );
        assert!(
            app.over.is_none(),
            "already-filed finding must not reopen modal"
        );
        assert!(
            !app.take_effects()
                .iter()
                .any(|effect| matches!(effect, Effect::FileIssue(_)))
        );

        app.handle_at(
            Event::Input(Input::Key(KeyEvent::from(KeyCode::Char('j')))),
            now,
        );
        app.handle_at(
            Event::Input(Input::Key(KeyEvent::from(KeyCode::Char('f')))),
            now,
        );
        assert!(
            matches!(app.over, Some(Over::Issue(_))),
            "second unfiled follow-up finding should still open confirmation modal"
        );
        let _ = app.take_effects();

        app.handle_at(
            Event::Input(Input::Key(KeyEvent::from(KeyCode::Enter))),
            now,
        );
        let Some(f3_prepared) = app
            .take_effects()
            .into_iter()
            .find_map(|effect| match effect {
                Effect::FileIssue(prepared) => Some(prepared),
                _ => None,
            })
        else {
            panic!("confirming f3 must emit Effect::FileIssue");
        };
        let f3_target = f3_prepared.followup().cloned().expect("f3 followup target");
        app.handle_at(
            Event::Filed {
                number: f3_prepared.number(),
                repository: test_issue_repository(),
                to: f3_prepared.to().clone(),
                words: Said::new(f3_prepared.words().to_owned()).unwrap(),
                followup: Some(f3_target),
                filed: Err(Unfiled::Refused("gh not logged in".to_owned())),
            },
            now,
        );
        let failed_screen = painted_text(&painted_buffer(&mut app, 140, 28, now)).join("\n");
        assert!(
            !failed_screen.contains("i has your words"),
            "follow-up refusal must not promise words in i: {failed_screen}"
        );
        assert!(
            failed_screen.contains("press f on f3"),
            "follow-up refusal should tell user to retry with f: {failed_screen}"
        );

        app.handle_at(
            Event::Input(Input::Key(KeyEvent::from(KeyCode::Char('f')))),
            now,
        );
        assert!(matches!(app.over, Some(Over::Issue(_))));
        let _ = app.take_effects();
        let fixed_json = format!(
            r#"{{"head_sha":"{reviewed_sha}","mode":"own-pr","summary":"Adds backoff","findings":[
                {{"id":"f1","tag":"fix","skill":"thermo-nuclear","path":"src/lib.rs","line":4,"side":"RIGHT","summary":"Check shift","body":"Use checked_shl"}},
                {{"id":"f2","tag":"follow-up","skill":"illegal-states","path":"src/client.rs","start_line":10,"line":14,"side":"RIGHT","summary":"Add jitter to backoff","body":"Use bounded jitter between retries.","issue_url":"{issue_url}"}},
                {{"id":"f3","tag":"follow-up","skill":"thermo-nuclear","path":"src/retry.rs","line":28,"side":"RIGHT","summary":"Expose retry metrics","body":"Emit retry counter.","fixed_sha":"2222222222222222222222222222222222222222"}}
            ]}}"#
        );
        std::fs::write(review_dir.join("review.json"), fixed_json).unwrap();
        app.handle_at(
            Event::Input(Input::Key(KeyEvent::from(KeyCode::Enter))),
            now,
        );
        assert!(app.over.is_none());
        assert!(
            !app.take_effects()
                .iter()
                .any(|effect| matches!(effect, Effect::FileIssue(_))),
            "stale modal must not file an issue after disk finding became fixed"
        );
    }
}
